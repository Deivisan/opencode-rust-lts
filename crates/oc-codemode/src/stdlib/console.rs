//! Captured console: every method appends one formatted line to the logs. Port of `stdlib/console.ts`.

use std::collections::{HashMap, HashSet};

use crate::data::quote_units;
use crate::interp::coerce::{coerce_to_string, obj_to_string};
use crate::interp::function::{method, methods, Method, NResult};
use crate::interp::references::is_opaque;
use crate::interp::Rt;
use crate::object::{get, Obj, ObjKind};
use crate::value::{PropKey, Value};

const METHODS: [&str; 7] = ["log", "info", "debug", "warn", "error", "dir", "table"];

/// What `console.count`, `group` and `time` remember between calls (2.4.3, psychoscript 0.3.0).
#[derive(Default)]
pub struct ConsoleState {
    counts: HashMap<String, u64>,
    /// Each running timer's start, in milliseconds since the epoch (`Date.now()`).
    timers: HashMap<String, f64>,
    /// Two spaces per open group, put before every line of every later message.
    indent: String,
}

/// Appends one message, each of its lines indented for the open groups, after its prefix.
fn push(rt: &Rt, prefix: &str, message: &str) -> NResult {
    let indent = rt.console.borrow().indent.clone();
    rt.logs.borrow_mut().push(format!("{prefix}{}", indent_lines(message, &indent)));
    NResult::ok(Value::Undefined)
}

/// `message.replace(/^/gm, indent)`: the indent at the start and after every line terminator.
fn indent_lines(message: &str, indent: &str) -> String {
    if indent.is_empty() {
        return message.to_string();
    }
    let mut out = String::with_capacity(message.len() + indent.len());
    out.push_str(indent);
    for c in message.chars() {
        out.push(c);
        if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            out.push_str(indent);
        }
    }
    out
}

/// A count or timer label: `default`, or the value's built-in string form.
fn label(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Undefined) => "default".into(),
        Some(v) => coerce_to_string(v).to_rust(),
    }
}

fn format_args(args: &[Value]) -> String {
    args.iter().map(format_value).collect::<Vec<_>>().join(" ")
}

/// As Node shows a `console.time` duration.
fn format_duration(ms: f64) -> String {
    if ms < 1000.0 { format!("{ms:.3}ms") } else { format!("{:.3}s", ms / 1000.0) }
}

/// A timer's elapsed time, or a warning when there is no such timer.
fn elapsed(rt: &Rt, name: &str, method: &str) -> Option<String> {
    let start = rt.console.borrow().timers.get(name).copied();
    match start {
        Some(start) => Some(format_duration(crate::stdlib::date::now() - start)),
        None => {
            push(rt, "[warn] ", &format!("No such label '{name}' for console.{method}()"));
            None
        }
    }
}

fn group(rt: &Rt, args: &[Value]) -> NResult {
    if !args.is_empty() {
        push(rt, "", &format_args(args));
    }
    rt.console.borrow_mut().indent.push_str("  ");
    NResult::ok(Value::Undefined)
}

pub fn console_global(rt: &Rt) -> Value {
    let console = Obj::ordinary(&rt.builtins.object);
    let mut table: Vec<Method> = METHODS
        .iter()
        .map(|&name| method(name, 0, move |rt, _, _, args| push(rt, prefix_of(name), &format_console_message(name, &args))))
        .collect();
    table.extend([
        method("assert", 0, |rt, _, _, args| {
            if args.first().is_some_and(|v| v.truthy()) {
                return NResult::ok(Value::Undefined);
            }
            let rest = args.get(1..).unwrap_or_default();
            let separator = if matches!(rest.first(), Some(Value::String(_))) { ": " } else { " " };
            let message = if rest.is_empty() {
                "Assertion failed".to_string()
            } else {
                format!("Assertion failed{separator}{}", format_args(rest))
            };
            push(rt, "[error] ", &message)
        }),
        method("count", 0, |rt, _, _, args| {
            let name = label(args.first());
            let count = {
                let mut state = rt.console.borrow_mut();
                let count = state.counts.entry(name.clone()).or_insert(0);
                *count += 1;
                *count
            };
            push(rt, "", &format!("{name}: {count}"))
        }),
        method("countReset", 0, |rt, _, _, args| {
            let name = label(args.first());
            let known = rt.console.borrow_mut().counts.get_mut(&name).map(|count| *count = 0).is_some();
            if !known {
                return push(rt, "[warn] ", &format!("Count for '{name}' does not exist"));
            }
            NResult::ok(Value::Undefined)
        }),
        method("group", 0, |rt, _, _, args| group(rt, &args)),
        method("groupCollapsed", 0, |rt, _, _, args| group(rt, &args)),
        method("groupEnd", 0, |rt, _, _, _| {
            let mut state = rt.console.borrow_mut();
            let keep = state.indent.len().saturating_sub(2);
            state.indent.truncate(keep);
            NResult::ok(Value::Undefined)
        }),
        method("trace", 0, |rt, _, _, args| {
            let message = if args.is_empty() { "Trace".to_string() } else { format!("Trace: {}", format_args(&args)) };
            push(rt, "[error] ", &message)
        }),
        method("time", 0, |rt, _, _, args| {
            let name = label(args.first());
            if rt.console.borrow().timers.contains_key(&name) {
                return push(rt, "[warn] ", &format!("Label '{name}' already exists for console.time()"));
            }
            rt.console.borrow_mut().timers.insert(name, crate::stdlib::date::now());
            NResult::ok(Value::Undefined)
        }),
        method("timeLog", 0, |rt, _, _, args| {
            let name = label(args.first());
            let Some(time) = elapsed(rt, &name, "timeLog") else { return NResult::ok(Value::Undefined) };
            let mut parts = vec![format!("{name}: {time}")];
            parts.extend(args.iter().skip(1).map(format_value));
            push(rt, "", &parts.join(" "))
        }),
        method("timeEnd", 0, |rt, _, _, args| {
            let name = label(args.first());
            let Some(time) = elapsed(rt, &name, "timeEnd") else { return NResult::ok(Value::Undefined) };
            rt.console.borrow_mut().timers.remove(&name);
            push(rt, "", &format!("{name}: {time}"))
        }),
    ]);
    methods(&rt.builtins.function, &console, table);
    Value::Object(console)
}

const MAX_CONSOLE_DEPTH: usize = 32;

fn prefix_of(name: &str) -> &'static str {
    match name {
        "warn" => "[warn] ",
        "error" => "[error] ",
        "debug" => "[debug] ",
        _ => "",
    }
}

fn format_console_message(name: &str, args: &[Value]) -> String {
    if name == "dir" {
        return if args.is_empty() { "undefined".into() } else { format_value(&args[0]) };
    }
    if name == "table" {
        return format_console_table(args.first().cloned().unwrap_or_default(), args.get(1).cloned().unwrap_or_default());
    }
    format_args(args)
}

/// One value as `console.log` shows it.
pub fn format_value(value: &Value) -> String {
    match value {
        Value::Undefined => "undefined".into(),
        Value::String(s) => s.to_rust(),
        other => format_console_value(other, &mut HashSet::new(), 0),
    }
}

fn json_string(s: &crate::value::JsStr) -> String {
    let mut out = String::new();
    quote_units(s.units(), &mut out);
    out
}

fn format_console_value(value: &Value, seen: &mut HashSet<usize>, depth: usize) -> String {
    let o = match value {
        Value::Null => return "null".into(),
        // 2.4.3: a nested `undefined` shows as itself.
        Value::Undefined => return "undefined".into(),
        Value::String(s) => return json_string(s),
        Value::Tool(_) => return "[opaque reference]".into(),
        // 2.4.3: a BigInt shows as its literal.
        Value::BigInt(n) => return format!("{n}n"),
        Value::Object(o) => o.clone(),
        other => return coerce_to_string(other).to_rust(),
    };
    if depth > MAX_CONSOLE_DEPTH {
        return "...".into();
    }
    if !seen.insert(o.addr()) {
        return "[Circular]".into();
    }
    let out = inspect(&o, &mut |v: &Value, seen: &mut HashSet<usize>| format_console_value(v, seen, depth + 1), seen);
    seen.remove(&o.addr());
    out
}

fn inspect(o: &Obj, item: &mut dyn FnMut(&Value, &mut HashSet<usize>) -> String, seen: &mut HashSet<usize>) -> String {
    match o.kind() {
        ObjKind::Array(a) => {
            let items = a.borrow().items.clone();
            let parts: Vec<String> = items.iter().map(|v| v.as_ref().map(|v| item(v, seen)).unwrap_or_default()).collect();
            format!("[{}]", parts.join(","))
        }
        ObjKind::Error(..) => obj_to_string(o).to_rust(),
        ObjKind::Promise(_) => "[Promise (await it to get its value)]".into(),
        ObjKind::Function(_) if class_info(o).is_some() => {
            let name = own_name(o);
            let name = if name.is_empty() { "(anonymous)".to_string() } else { name };
            let parent = match (class_info(o), o.proto()) {
                (Some(true), Some(p)) if p.is_callable() => own_name(&p),
                _ => String::new(),
            };
            if parent.is_empty() { format!("[class {name}]") } else { format!("[class {name} extends {parent}]") }
        }
        ObjKind::Function(_) | ObjKind::Generator(_) | ObjKind::Iterator(_) => "[opaque reference]".into(),
        ObjKind::Map(m) => {
            let entries: Vec<(Value, Value)> = m.borrow().iter().cloned().collect();
            let parts: Vec<String> = entries.iter().map(|(k, v)| format!("[{},{}]", item(k, seen), item(v, seen))).collect();
            format!("Map({}) [{}]", entries.len(), parts.join(","))
        }
        ObjKind::Set(s) => {
            let values: Vec<Value> = s.borrow().iter().map(|(k, _)| k.clone()).collect();
            let parts: Vec<String> = values.iter().map(|v| item(v, seen)).collect();
            format!("Set({}) [{}]", values.len(), parts.join(","))
        }
        ObjKind::WeakMap(_) => "WeakMap { <items unknown> }".into(),
        ObjKind::WeakSet(_) => "WeakSet { <items unknown> }".into(),
        ObjKind::Headers(h) => {
            let mut map = serde_json::Map::new();
            for (k, v) in h.borrow().combined() {
                map.insert(k, serde_json::Value::String(v));
            }
            format!("Headers {}", crate::data::stringify(&serde_json::Value::Object(map), ""))
        }
        ObjKind::Bytes(b) if b.node => crate::stdlib::buffer::inspect(&b.to_vec()),
        ObjKind::Bytes(b) => {
            let bytes = b.to_vec();
            format!("Uint8Array({}) [{}]", bytes.len(), bytes.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","))
        }
        ObjKind::Date(_) | ObjKind::RegExp(_) | ObjKind::URLSearchParams(_) | ObjKind::URL(_) => obj_to_string(o).to_rust(),
        ObjKind::Ordinary | ObjKind::Arguments => {
            // A program accessor shows as `[Getter]`, `[Setter]` or `[Getter/Setter]`; display never calls it.
            let list = crate::object::shown_entries(o);
            let parts: Vec<String> = list
                .iter()
                .map(|(k, v)| {
                    let shown = match v {
                        Ok(v) => item(v, seen),
                        Err(label) => label.to_string(),
                    };
                    format!("{}:{}", json_string(k), shown)
                })
                .collect();
            let shown = format!("{{{}}}", parts.join(","));
            match instance_class_name(o) {
                Some(name) => format!("{name} {shown}"),
                None => shown,
            }
        }
    }
}

/// `Some(derived)` for a class constructor.
fn class_info(o: &Obj) -> Option<bool> {
    o.closure().and_then(|c| c.class.borrow().as_ref().map(|i| i.derived))
}

/// A function's own `name` when it is a string, without running program code.
fn own_name(o: &Obj) -> String {
    match crate::object::own(o, &PropKey::str("name")) {
        Some(crate::object::Slot::Data { value: Value::String(s), .. }) => s.to_rust(),
        _ => String::new(),
    }
}

/// The class an instance was made by, read from its prototype's own `constructor` without running program code.
fn instance_class_name(o: &Obj) -> Option<String> {
    let proto = o.proto()?;
    let Some(crate::object::Slot::Data { value: Value::Object(ctor), .. }) =
        crate::object::own(&proto, &PropKey::str("constructor"))
    else {
        return None;
    };
    class_info(&ctor)?;
    let name = own_name(&ctor);
    (!name.is_empty()).then_some(name)
}

fn format_console_table(value: Value, columns_argument: Value) -> String {
    if value.is_undefined() {
        return "undefined".into();
    }
    // 2.4.3: an opaque value is shown as `console.log` shows it; one inside the data is a cell like any other.
    if is_opaque(&value) {
        return format_value(&value);
    }
    let columns: Option<Vec<String>> = match &columns_argument {
        Value::Object(o) if o.is_array() => Some(o.array_values().iter().map(|v| coerce_to_string(v).to_rust()).collect()),
        _ => None,
    };
    let rows = table_rows(&value, columns.as_deref());
    let keys: Vec<String> = match &columns {
        Some(c) => c.clone(),
        None => {
            let mut keys: Vec<String> = Vec::new();
            for (_, values) in &rows {
                for (k, _) in values {
                    if !keys.contains(k) {
                        keys.push(k.clone());
                    }
                }
            }
            keys
        }
    };
    let mut lines = vec![std::iter::once("(index)".to_string()).chain(keys.iter().cloned()).collect::<Vec<_>>().join("\t")];
    for (index, values) in rows {
        let mut cells = vec![index];
        for key in &keys {
            let v = values.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).unwrap_or_default();
            cells.push(match &v {
                Value::Undefined => String::new(),
                Value::String(s) => s.to_rust(),
                other => format_console_value(other, &mut HashSet::new(), 0),
            });
        }
        lines.push(cells.join("\t"));
    }
    lines.join("\n")
}

type Row = (String, Vec<(String, Value)>);

fn table_rows(data: &Value, columns: Option<&[String]>) -> Vec<Row> {
    match data {
        Value::Object(o) if o.is_array() => {
            o.array_values().iter().enumerate().map(|(i, item)| (i.to_string(), table_values(item, columns))).collect()
        }
        Value::Object(o) => crate::object::shown_entries(o)
            .into_iter()
            .map(|(k, v)| (k.to_rust(), table_values(&shown(v), columns)))
            .collect(),
        other => vec![("0".into(), vec![("Value".into(), other.clone())])],
    }
}

/// A displayed value: a program accessor's label in place of its value.
fn shown(value: Result<Value, &'static str>) -> Value {
    value.unwrap_or_else(Value::str)
}

/// A column of a row, read through the chain without calling a program getter.
fn shown_property(o: &crate::object::Obj, column: &str) -> Value {
    let key = PropKey::str(column);
    match crate::object::lookup(o, &key) {
        Some(slot) if slot.is_program_accessor() => Value::str(slot.accessor_label()),
        _ => get(o, &key).unwrap_or_default(),
    }
}

fn table_values(value: &Value, columns: Option<&[String]>) -> Vec<(String, Value)> {
    match value {
        Value::Object(o) if !o.is_array() => {
            let mut out: Vec<(String, Value)> = match columns {
                Some(cols) => cols.iter().map(|c| (c.clone(), shown_property(o, c))).collect(),
                None => crate::object::shown_entries(o).into_iter().map(|(k, v)| (k.to_rust(), shown(v))).collect(),
            };
            // Object.fromEntries semantics: integer-like keys first.
            let (mut ints, rest): (Vec<_>, Vec<_>) =
                out.drain(..).partition(|(k, _)| crate::object::parse_array_index(&crate::value::JsStr::from(k.as_str())).is_some());
            ints.sort_by_key(|(k, _)| k.parse::<u64>().unwrap_or(0));
            let mut dedup: Vec<(String, Value)> = Vec::new();
            for (k, v) in ints.into_iter().chain(rest) {
                if let Some(e) = dedup.iter_mut().find(|(x, _)| *x == k) {
                    e.1 = v;
                } else {
                    dedup.push((k, v));
                }
            }
            dedup
        }
        other => vec![("Value".into(), other.clone())],
    }
}
