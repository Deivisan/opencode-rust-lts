//! The JSON Schema a Code Mode script passes to `agent()`, `w.ask()` or `llm()` (`codemode/agents.ts` `output`,
//! `compile` and `check`, 2.4.5 #67874). Upstream imports the schema with Effect's Draft 2020-12 importer
//! (`SchemaRepresentation.fromJsonSchemaDocument`, `patterns: "ignore"`) and decodes answers with every error
//! collected. This module follows what that importer accepts, rejects and reports, message for message:
//!
//! - A non-object root is wrapped as `{ value }`, with `$schema`, `$id`, `$defs` and `definitions` kept at the root so
//!   `#/$defs/...` references still resolve; the answer is unwrapped before the script gets it.
//! - `pattern` (and `patternProperties`, which then also skips `additionalProperties`) is shown to the model but not
//!   enforced. `format` and unknown keywords are ignored.
//! - `contains`, active `if`, `dependentRequired`, `dependentSchemas`, `unevaluatedItems`, `unevaluatedProperties`,
//!   `$dynamicRef`, `not` (other than `{ not: {} }`), objects or arrays in `const`/`enum`, references other than
//!   `#/$defs/<name>[/<pointer>]`, a `$ref` under a nested `$id`, and a typed `additionalProperties` next to
//!   `properties` are refused when the schema is compiled.
//! - A closed object (`additionalProperties: false` with properties) drops other keys; one without properties refuses
//!   any key. Checks (lengths, bounds, counts) run once the value's structure matches.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value};

/// A schema a script passed, ready to send to a model and to check its answer against (`CodeModeAgents.Output`).
#[derive(Clone)]
pub struct Output {
    /// Sent to the model. Its root is always an object; another root is wrapped as `{ value }`.
    pub json: Value,
    /// True when `json` wraps the script's schema in `{ value }`.
    pub wrapped: bool,
    compiled: Arc<Compiled>,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Output").field("json", &self.json).field("wrapped", &self.wrapped).finish()
    }
}

struct Compiled {
    root: Node,
    defs: HashMap<String, Node>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    String,
    Number,
    Integer,
    Boolean,
    Null,
    Object,
    Array,
}

impl Kind {
    fn parse(name: &str) -> Option<Kind> {
        Some(match name {
            "string" => Kind::String,
            "number" => Kind::Number,
            "integer" => Kind::Integer,
            "boolean" => Kind::Boolean,
            "null" => Kind::Null,
            "object" => Kind::Object,
            "array" => Kind::Array,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Kind::String => "string",
            Kind::Number | Kind::Integer => "number",
            Kind::Boolean => "boolean",
            Kind::Null => "null",
            Kind::Object => "object",
            Kind::Array => "array",
        }
    }

    /// Whether a value of JSON kind `of` has this type (`integer` is a number with an integer check).
    fn admits(self, of: Kind) -> bool {
        self == of || (self == Kind::Integer && of == Kind::Number)
    }
}

fn kind_of(value: &Value) -> Kind {
    match value {
        Value::Null => Kind::Null,
        Value::Bool(_) => Kind::Boolean,
        Value::Number(_) => Kind::Number,
        Value::String(_) => Kind::String,
        Value::Array(_) => Kind::Array,
        Value::Object(_) => Kind::Object,
    }
}

#[derive(Clone, Debug)]
enum Additional {
    /// Absent, `true` or `{}`: other keys are kept.
    Open,
    /// `false` next to properties: other keys are dropped.
    Strip,
    /// `false` without properties, or a schema without properties: every other key is checked against it.
    Record(Box<Node>),
}

#[derive(Clone, Debug, Default)]
struct Checks {
    min_length: Option<u64>,
    max_length: Option<u64>,
    minimum: Option<f64>,
    exclusive_minimum: Option<f64>,
    maximum: Option<f64>,
    exclusive_maximum: Option<f64>,
    multiple_of: Vec<f64>,
    min_items: Option<u64>,
    max_items: Option<u64>,
    unique: bool,
    min_properties: Option<u64>,
    max_properties: Option<u64>,
}

#[derive(Clone, Debug)]
struct Typed {
    /// `None` when the schema names no type: its keywords apply to values of their own kind, and others pass.
    kinds: Option<Vec<Kind>>,
    checks: Checks,
    prefix: Vec<Node>,
    /// `None` for `items: false` after `prefixItems`.
    items: Option<Box<Node>>,
    properties: Vec<(String, Node)>,
    required: Vec<String>,
    additional: Additional,
    property_names: Option<Box<Node>>,
}

impl Typed {
    fn any() -> Typed {
        Typed {
            kinds: None,
            checks: Checks::default(),
            prefix: Vec::new(),
            items: Some(Box::new(Node::Any)),
            properties: Vec::new(),
            required: Vec::new(),
            additional: Additional::Open,
            property_names: None,
        }
    }

    fn has_kind(&self, kind: Kind) -> bool {
        self.kinds.as_ref().is_none_or(|kinds| kinds.iter().any(|k| k.admits(kind)))
    }
}

#[derive(Clone, Debug)]
enum Node {
    Any,
    Never,
    Ref(String),
    Literals(Vec<Value>),
    Union { members: Vec<Node>, one_of: bool },
    Typed(Box<Typed>),
}

/// `CodeModeAgents.output`: normalizes a script's schema, wrapping a non-object root as `{ value }`.
pub fn output(schema: &Value) -> Result<Output, String> {
    let Value::Object(map) = schema else { return Err("schema must be a JSON Schema object.".into()) };
    if map.get("type").and_then(Value::as_str) == Some("object") {
        return compile(schema.clone(), false);
    }
    let mut value = map.clone();
    let mut wrapper = Map::new();
    if let Some(v) = value.shift_remove("$schema") {
        wrapper.insert("$schema".into(), v);
    }
    if let Some(v) = value.shift_remove("$id") {
        wrapper.insert("$id".into(), v);
    }
    let defs = value.shift_remove("$defs");
    let definitions = value.shift_remove("definitions");
    wrapper.insert("type".into(), "object".into());
    let mut properties = Map::new();
    properties.insert("value".into(), Value::Object(value));
    wrapper.insert("properties".into(), Value::Object(properties));
    wrapper.insert("required".into(), Value::Array(vec!["value".into()]));
    wrapper.insert("additionalProperties".into(), Value::Bool(false));
    if let Some(v) = defs {
        wrapper.insert("$defs".into(), v);
    }
    if let Some(v) = definitions {
        wrapper.insert("definitions".into(), v);
    }
    compile(Value::Object(wrapper), true)
}

/// `CodeModeAgents.compile`: checks that `json` is a JSON Schema this runtime can validate against.
pub fn compile(json: Value, wrapped: bool) -> Result<Output, String> {
    let mut compiler = Compiler { document: &json, defs: HashMap::new(), compiling: Vec::new() };
    let root = compiler.node(&json, &mut vec![Seg::Key("schema".into())], false).map_err(|(message, path)| {
        let at: String = path.iter().map(Seg::bracket).collect();
        format!("schema is not a JSON Schema this runtime can validate against: Error: {message}\n  at {at}")
    })?;
    let defs = compiler.defs.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect();
    Ok(Output { compiled: Arc::new(Compiled { root, defs }), json, wrapped })
}

/// `CodeModeAgents.check`: the checked (and unwrapped) value, or the lines that say what to fix.
pub fn check(output: &Output, value: &Value) -> Result<Value, String> {
    let mut issues = Vec::new();
    let decoded = decode(&output.compiled, &output.compiled.root, value, &mut Vec::new(), &mut issues);
    match decoded {
        Some(decoded) if issues.is_empty() => Ok(match (output.wrapped, decoded) {
            (true, Value::Object(mut map)) => map.shift_remove("value").unwrap_or(Value::Null),
            (_, decoded) => decoded,
        }),
        _ => {
            let skip = usize::from(output.wrapped);
            let mut lines: Vec<String> = issues
                .iter()
                .take(8)
                .map(|(path, message)| {
                    let shown = format_path(path.get(skip.min(path.len())..).unwrap_or(&[]));
                    format!("- {}: {message}", if shown.is_empty() { "root".to_string() } else { shown })
                })
                .collect();
            if issues.len() > 8 {
                lines.push(format!("- ...and {} more", issues.len() - 8));
            }
            Err(lines.join("\n"))
        }
    }
}

#[derive(Clone, Debug)]
enum Seg {
    Key(String),
    Index(usize),
}

impl Seg {
    fn bracket(&self) -> String {
        match self {
            Seg::Key(k) => format!("[{}]", serde_json::to_string(k).unwrap_or_default()),
            Seg::Index(i) => format!("[{i}]"),
        }
    }
}

fn format_path(path: &[Seg]) -> String {
    path.iter().fold(String::new(), |text, seg| match seg {
        Seg::Index(i) => format!("{text}[{i}]"),
        Seg::Key(k) if text.is_empty() => k.clone(),
        Seg::Key(k) => format!("{text}.{k}"),
    })
}

type CompileError = (String, Vec<Seg>);

struct Compiler<'a> {
    document: &'a Value,
    /// Definitions by their escaped key; `None` while one is being compiled.
    defs: HashMap<String, Option<Node>>,
    compiling: Vec<String>,
}

const UNSUPPORTED: [&str; 6] =
    ["contains", "dependentRequired", "dependentSchemas", "unevaluatedItems", "unevaluatedProperties", "$dynamicRef"];

fn unsupported(keyword: &str) -> String {
    format!("Cannot import JSON Schema keyword \"{keyword}\": Effect has no equivalent constraint.")
}

fn with(path: &[Seg], segs: &[Seg]) -> Vec<Seg> {
    let mut out = path.to_vec();
    out.extend_from_slice(segs);
    out
}

fn key(k: &str) -> Seg {
    Seg::Key(k.into())
}

/// JavaScript's own-key order: array-index keys first, ascending, then the rest as written.
fn js_order<'a, T>(entries: impl IntoIterator<Item = (&'a String, T)>) -> Vec<(&'a String, T)> {
    let index = |k: &str| -> Option<u32> {
        if k == "0" || (!k.starts_with('0') && !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit())) {
            k.parse::<u32>().ok().filter(|n| *n != u32::MAX)
        } else {
            None
        }
    };
    let (mut indices, rest): (Vec<_>, Vec<_>) = entries.into_iter().partition(|(k, _)| index(k).is_some());
    indices.sort_by_key(|(k, _)| index(k));
    indices.extend(rest);
    indices
}

fn primitive(v: &Value) -> bool {
    !matches!(v, Value::Array(_) | Value::Object(_))
}

impl<'a> Compiler<'a> {
    fn node(&mut self, schema: &Value, path: &mut Vec<Seg>, nested_id: bool) -> Result<Node, CompileError> {
        let map = match schema {
            Value::Bool(true) => return Ok(Node::Any),
            Value::Bool(false) => return Ok(Node::Never),
            Value::Object(map) => map,
            _ => return Ok(Node::Any),
        };
        // A resource below the root that names its own `$id`: references under it can't use the root definitions.
        let nested_id = nested_id || (path.len() > 1 && map.contains_key("$id"));
        for keyword in UNSUPPORTED {
            if map.contains_key(keyword) {
                return Err((unsupported(keyword), with(path, &[key(keyword)])));
            }
        }
        if map.contains_key("if") && (map.contains_key("then") || map.contains_key("else")) {
            return Err((unsupported("if"), with(path, &[key("if")])));
        }
        let mut node = Node::Any;
        if let Some(not) = map.get("not") {
            let empty = matches!(not, Value::Bool(true)) || not.as_object().is_some_and(|m| m.is_empty());
            if !empty {
                return Err((unsupported("not"), with(path, &[key("not")])));
            }
            node = Node::Never;
        }
        if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
            let at = with(path, &[key("$ref")]);
            if nested_id {
                return Err(("Cannot resolve $ref under a nested \"$id\". Resolve or flatten it first.".into(), at));
            }
            let target = self.reference(reference, &at)?;
            node = self.meet_node(node, Node::Ref(target), path)?;
        }
        if let Some(c) = map.get("const") {
            if !primitive(c) {
                return Err(("Only primitive values are supported in \"const\" and \"enum\".".into(), with(path, &[key("const")])));
            }
            node = self.meet_node(node, Node::Literals(vec![c.clone()]), path)?;
        }
        if let Some(Value::Array(values)) = map.get("enum") {
            if let Some(i) = values.iter().position(|v| !primitive(v)) {
                return Err((
                    "Only primitive values are supported in \"const\" and \"enum\".".into(),
                    with(path, &[key("enum"), Seg::Index(i)]),
                ));
            }
            let literal = if values.is_empty() { Node::Never } else { Node::Literals(values.clone()) };
            node = self.meet_node(node, literal, path)?;
        }
        let typed = self.typed(map, path, nested_id)?;
        node = self.meet_node(node, typed, path)?;
        if let Some(Value::Array(all)) = map.get("allOf") {
            for (i, member) in all.iter().enumerate() {
                path.extend([key("allOf"), Seg::Index(i)]);
                let member = self.node(member, path, nested_id);
                path.truncate(path.len() - 2);
                node = self.meet_node(node, member?, path)?;
            }
        }
        for (keyword, one_of) in [("anyOf", false), ("oneOf", true)] {
            if let Some(Value::Array(any)) = map.get(keyword) {
                let mut members = Vec::new();
                for (i, member) in any.iter().enumerate() {
                    path.extend([key(keyword), Seg::Index(i)]);
                    let member = self.node(member, path, nested_id);
                    path.truncate(path.len() - 2);
                    members.push(member?);
                }
                let union = if members.is_empty() { Node::Never } else { Node::Union { members, one_of } };
                node = self.meet_node(node, union, path)?;
            }
        }
        Ok(node)
    }

    /// The definition key a `$ref` names, compiling the definition (or the pointer below it) on first use.
    fn reference(&mut self, reference: &str, at: &[Seg]) -> Result<String, CompileError> {
        let unsupported_ref = || (format!("Unsupported $ref \"{reference}\". Use \"#/$defs/Name\"."), at.to_vec());
        let Some(pointer) = reference.strip_prefix("#/$defs/") else { return Err(unsupported_ref()) };
        if pointer.is_empty() {
            return Err(unsupported_ref());
        }
        let tokens: Vec<String> = pointer.split('/').map(|t| t.replace("~1", "/").replace("~0", "~")).collect();
        let name = &tokens[0];
        let defs = self.document.get("$defs").and_then(Value::as_object);
        let Some(mut target) = defs.and_then(|d| d.get(name)) else {
            return Err((format!("Missing definition \"{name}\" for $ref \"{reference}\"."), at.to_vec()));
        };
        for token in &tokens[1..] {
            let next = match target {
                Value::Object(m) => m.get(token),
                Value::Array(a) => token.parse::<usize>().ok().and_then(|i| a.get(i)),
                _ => None,
            };
            target = match next {
                Some(next) => next,
                None => return Err((format!("Missing definition \"{pointer}\" for $ref \"{reference}\"."), at.to_vec())),
            };
        }
        let def_key = pointer.to_string();
        if !self.defs.contains_key(&def_key) {
            self.defs.insert(def_key.clone(), None);
            self.compiling.push(def_key.clone());
            let mut def_path = vec![key("schema"), key("$defs")];
            def_path.extend(tokens.iter().map(|t| key(t)));
            let compiled = self.node(target, &mut def_path, false);
            self.compiling.pop();
            self.defs.insert(def_key.clone(), Some(compiled?));
        }
        Ok(def_key)
    }

    fn typed(&mut self, map: &Map<String, Value>, path: &mut Vec<Seg>, nested_id: bool) -> Result<Node, CompileError> {
        let mut typed = Typed::any();
        match map.get("type") {
            Some(Value::String(name)) => typed.kinds = Kind::parse(name).map(|k| vec![k]),
            Some(Value::Array(names)) => {
                if names.is_empty() {
                    return Ok(Node::Never);
                }
                let kinds: Vec<Kind> = names.iter().filter_map(|n| n.as_str().and_then(Kind::parse)).collect();
                typed.kinds = (!kinds.is_empty()).then_some(kinds);
            }
            _ => {}
        }
        let count = |k: &str| map.get(k).and_then(Value::as_f64).filter(|n| *n >= 0.0).map(|n| n as u64);
        let number = |k: &str| map.get(k).and_then(Value::as_f64);
        let checks = &mut typed.checks;
        checks.min_length = count("minLength").filter(|n| *n > 0);
        checks.max_length = count("maxLength");
        checks.minimum = number("minimum");
        checks.exclusive_minimum = number("exclusiveMinimum");
        checks.maximum = number("maximum");
        checks.exclusive_maximum = number("exclusiveMaximum");
        checks.multiple_of = number("multipleOf").filter(|n| *n > 0.0).into_iter().collect();
        checks.min_items = count("minItems").filter(|n| *n > 0);
        checks.max_items = count("maxItems");
        checks.unique = map.get("uniqueItems") == Some(&Value::Bool(true));
        checks.min_properties = count("minProperties").filter(|n| *n > 0);
        checks.max_properties = count("maxProperties");
        if let Some(Value::Array(prefix)) = map.get("prefixItems") {
            for (i, item) in prefix.iter().enumerate() {
                path.extend([key("prefixItems"), Seg::Index(i)]);
                let item = self.node(item, path, nested_id);
                path.truncate(path.len() - 2);
                typed.prefix.push(item?);
            }
        }
        if let Some(items) = map.get("items") {
            typed.items = match items {
                Value::Bool(false) => None,
                items => {
                    path.push(key("items"));
                    let item = self.node(items, path, nested_id);
                    path.pop();
                    Some(Box::new(item?))
                }
            };
        }
        if let Some(Value::Object(properties)) = map.get("properties") {
            for (name, schema) in js_order(properties) {
                path.extend([key("properties"), key(name)]);
                let property = self.node(schema, path, nested_id);
                path.truncate(path.len() - 2);
                typed.properties.push((name.clone(), property?));
            }
        }
        if let Some(Value::Array(required)) = map.get("required") {
            typed.required = required.iter().filter_map(|r| r.as_str().map(String::from)).collect();
        }
        let patterned = map.contains_key("patternProperties");
        let has_properties = map.get("properties").and_then(Value::as_object).is_some_and(|p| !p.is_empty());
        typed.additional = match map.get("additionalProperties") {
            _ if patterned => Additional::Open,
            None | Some(Value::Bool(true)) => Additional::Open,
            Some(Value::Object(m)) if m.is_empty() => Additional::Open,
            Some(Value::Bool(false)) if has_properties => Additional::Strip,
            Some(Value::Bool(false)) => Additional::Record(Box::new(Node::Never)),
            Some(schema) => {
                if has_properties {
                    return Err((
                        "Cannot combine typed \"additionalProperties\" with other property schemas: Effect index signatures also check excluded keys.".into(),
                        path.clone(),
                    ));
                }
                path.push(key("additionalProperties"));
                let node = self.node(schema, path, nested_id);
                path.pop();
                Additional::Record(Box::new(node?))
            }
        };
        if let Some(names) = map.get("propertyNames") {
            path.push(key("propertyNames"));
            let node = self.node(names, path, nested_id);
            path.pop();
            typed.property_names = Some(Box::new(node?));
        }
        Ok(Node::Typed(Box::new(typed)))
    }

    fn meet_node(&mut self, a: Node, b: Node, _path: &[Seg]) -> Result<Node, CompileError> {
        Ok(self.meet(a, b).unwrap_or(Node::Never))
    }

    /// The intersection of two nodes, `None` when nothing can satisfy both.
    fn meet(&self, a: Node, b: Node) -> Option<Node> {
        match (a, b) {
            (Node::Any, x) | (x, Node::Any) => Some(simplify(x)),
            (Node::Never, _) | (_, Node::Never) => None,
            (Node::Typed(t), x) | (x, Node::Typed(t)) if is_trivial(&t) => Some(x),
            (Node::Ref(r), x) | (x, Node::Ref(r)) => {
                let resolved = self.defs.get(&r).cloned().flatten();
                match resolved {
                    // A definition still being compiled (a self reference) is kept as the reference.
                    None => Some(Node::Ref(r)),
                    Some(target) => self.meet(target, x),
                }
            }
            (Node::Union { members, one_of }, x) | (x, Node::Union { members, one_of }) => {
                let members: Vec<Node> = members.into_iter().filter_map(|m| self.meet(m, x.clone())).collect();
                if members.is_empty() { None } else { Some(Node::Union { members, one_of }) }
            }
            (Node::Literals(a), Node::Literals(b)) => {
                let common: Vec<Value> = a.into_iter().filter(|v| b.contains(v)).collect();
                (!common.is_empty()).then_some(Node::Literals(common))
            }
            (Node::Literals(values), Node::Typed(t)) | (Node::Typed(t), Node::Literals(values)) => {
                let kept: Vec<Value> = values.into_iter().filter(|v| t.has_kind(kind_of(v)) && literal_passes(&t, v)).collect();
                (!kept.is_empty()).then_some(Node::Literals(kept))
            }
            (Node::Typed(a), Node::Typed(b)) => meet_typed(*a, *b).map(|t| Node::Typed(Box::new(t))),
        }
    }
}

fn is_trivial(t: &Typed) -> bool {
    t.kinds.is_none()
        && t.prefix.is_empty()
        && matches!(t.items.as_deref(), Some(Node::Any))
        && t.properties.is_empty()
        && t.required.is_empty()
        && matches!(t.additional, Additional::Open)
        && t.property_names.is_none()
        && t.checks.min_length.is_none()
        && t.checks.max_length.is_none()
        && t.checks.minimum.is_none()
        && t.checks.exclusive_minimum.is_none()
        && t.checks.maximum.is_none()
        && t.checks.exclusive_maximum.is_none()
        && t.checks.multiple_of.is_empty()
        && t.checks.min_items.is_none()
        && t.checks.max_items.is_none()
        && !t.checks.unique
        && t.checks.min_properties.is_none()
        && t.checks.max_properties.is_none()
}

fn simplify(node: Node) -> Node {
    match node {
        Node::Typed(t) if is_trivial(&t) => Node::Any,
        other => other,
    }
}

fn literal_passes(t: &Typed, v: &Value) -> bool {
    let mut issues = Vec::new();
    run_checks(t, v, &mut Vec::new(), &mut issues);
    issues.is_empty()
}

fn meet_typed(a: Typed, b: Typed) -> Option<Typed> {
    let kinds = match (a.kinds, b.kinds) {
        (None, k) | (k, None) => k,
        (Some(x), Some(y)) => {
            let mut out = Vec::new();
            for k in &x {
                for j in &y {
                    let met = if k == j || k.admits(*j) {
                        Some(*k)
                    } else if j.admits(*k) {
                        Some(*j)
                    } else {
                        None
                    };
                    if let Some(m) = met.filter(|m| !out.contains(m)) {
                        out.push(m);
                    }
                }
            }
            if out.is_empty() {
                return None;
            }
            Some(out)
        }
    };
    let pick = |x: Option<u64>, y: Option<u64>, max: bool| match (x, y) {
        (Some(x), Some(y)) => Some(if max { x.max(y) } else { x.min(y) }),
        (x, y) => x.or(y),
    };
    let pickf = |x: Option<f64>, y: Option<f64>, max: bool| match (x, y) {
        (Some(x), Some(y)) => Some(if max { x.max(y) } else { x.min(y) }),
        (x, y) => x.or(y),
    };
    let checks = Checks {
        min_length: pick(a.checks.min_length, b.checks.min_length, true),
        max_length: pick(a.checks.max_length, b.checks.max_length, false),
        minimum: pickf(a.checks.minimum, b.checks.minimum, true),
        exclusive_minimum: pickf(a.checks.exclusive_minimum, b.checks.exclusive_minimum, true),
        maximum: pickf(a.checks.maximum, b.checks.maximum, false),
        exclusive_maximum: pickf(a.checks.exclusive_maximum, b.checks.exclusive_maximum, false),
        multiple_of: a.checks.multiple_of.into_iter().chain(b.checks.multiple_of).collect(),
        min_items: pick(a.checks.min_items, b.checks.min_items, true),
        max_items: pick(a.checks.max_items, b.checks.max_items, false),
        unique: a.checks.unique || b.checks.unique,
        min_properties: pick(a.checks.min_properties, b.checks.min_properties, true),
        max_properties: pick(a.checks.max_properties, b.checks.max_properties, false),
    };
    let mut properties = a.properties;
    for (name, node) in b.properties {
        match properties.iter_mut().find(|(n, _)| *n == name) {
            Some((_, existing)) => {
                let merged = Compiler { document: &Value::Null, defs: HashMap::new(), compiling: Vec::new() }
                    .meet(existing.clone(), node)
                    .unwrap_or(Node::Never);
                *existing = merged;
            }
            None => properties.push((name, node)),
        }
    }
    let mut required = a.required;
    for r in b.required {
        if !required.contains(&r) {
            required.push(r);
        }
    }
    let additional = match (a.additional, b.additional) {
        (Additional::Open, x) | (x, Additional::Open) => x,
        (Additional::Strip, x) | (x, Additional::Strip) => x,
        (x, _) => x,
    };
    let prefix = if a.prefix.len() >= b.prefix.len() { a.prefix } else { b.prefix };
    let items = match (a.items, b.items) {
        (None, _) | (_, None) => None,
        (Some(x), Some(y)) => Some(if matches!(*x, Node::Any) { y } else { x }),
    };
    Some(Typed {
        kinds,
        checks,
        prefix,
        items,
        properties,
        required,
        additional,
        property_names: a.property_names.or(b.property_names),
    })
}

type Issues = Vec<(Vec<Seg>, String)>;

fn literal_text(v: &Value) -> String {
    match v {
        Value::Number(n) => oc_tools::util::js::json_number(n),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// How a node reads in an `Expected ...` line when no member of a union fits.
fn label(node: &Node, out: &mut Vec<String>) {
    match node {
        Node::Any => out.push("unknown".into()),
        Node::Never => out.push("never".into()),
        Node::Ref(r) => out.push(r.clone()),
        Node::Literals(values) => out.extend(values.iter().map(literal_text)),
        Node::Union { members, .. } => {
            for m in members {
                label(m, out);
            }
        }
        Node::Typed(t) => match &t.kinds {
            None => out.push("unknown".into()),
            Some(kinds) => {
                for kind in kinds {
                    if *kind == Kind::Object {
                        let sentinels = sentinels(t);
                        if !sentinels.is_empty() {
                            let fields: Vec<String> = sentinels
                                .iter()
                                .map(|(name, value, required)| {
                                    format!(
                                        "readonly {}{}: {}",
                                        serde_json::to_string(name).unwrap_or_default(),
                                        if *required { "" } else { "?" },
                                        literal_text(value)
                                    )
                                })
                                .collect();
                            out.push(format!("{{ {}, ... }}", fields.join(", ")));
                            continue;
                        }
                    }
                    out.push(kind.label().to_string());
                }
            }
        },
    }
}

/// Properties with a single literal value, which tell union members apart: `(key, literal, required)`.
fn sentinels(t: &Typed) -> Vec<(String, Value, bool)> {
    t.properties
        .iter()
        .filter_map(|(name, node)| match node {
            Node::Literals(values) if values.len() == 1 => Some((name.clone(), values[0].clone(), t.required.contains(name))),
            _ => None,
        })
        .collect()
}

fn resolve<'a>(compiled: &'a Compiled, node: &'a Node) -> &'a Node {
    let mut current = node;
    for _ in 0..64 {
        match current {
            Node::Ref(r) => match compiled.defs.get(r) {
                Some(next) => current = next,
                None => return &Node::Any,
            },
            _ => return current,
        }
    }
    current
}

/// Whether a union member is worth trying for this value: its type fits, and its sentinels don't rule it out.
fn candidate(compiled: &Compiled, node: &Node, value: &Value) -> bool {
    match resolve(compiled, node) {
        Node::Any => true,
        Node::Never => false,
        Node::Ref(_) => true,
        Node::Literals(values) => values.contains(value),
        Node::Union { members, .. } => members.iter().any(|m| candidate(compiled, m, value)),
        Node::Typed(t) => {
            if !t.has_kind(kind_of(value)) {
                return false;
            }
            let Value::Object(map) = value else { return true };
            if t.kinds.as_ref().is_some_and(|k| !k.contains(&Kind::Object)) {
                return true;
            }
            sentinels(t).iter().all(|(name, literal, required)| match map.get(name) {
                Some(v) => v == literal,
                None => !required,
            })
        }
    }
}

/// `Expected a | b`: each member's label once, in order, as Effect's formatter prints a union.
fn expected(labels: Vec<String>) -> String {
    let mut seen: Vec<String> = Vec::new();
    for label in labels {
        if !seen.contains(&label) {
            seen.push(label);
        }
    }
    format!("Expected {}", seen.join(" | "))
}

fn decode(compiled: &Compiled, node: &Node, value: &Value, path: &mut Vec<Seg>, issues: &mut Issues) -> Option<Value> {
    match node {
        Node::Any => Some(value.clone()),
        Node::Never => {
            issues.push((path.clone(), "Expected never".into()));
            None
        }
        Node::Ref(r) => {
            let Some(target) = compiled.defs.get(r) else { return Some(value.clone()) };
            if !candidate(compiled, target, value) {
                issues.push((path.clone(), format!("Expected {r}")));
                return None;
            }
            decode(compiled, target, value, path, issues)
        }
        Node::Literals(values) => {
            if values.contains(value) {
                return Some(value.clone());
            }
            let mut labels = Vec::new();
            label(node, &mut labels);
            issues.push((path.clone(), expected(labels)));
            None
        }
        Node::Union { members, one_of } => {
            let candidates: Vec<&Node> = members.iter().filter(|m| candidate(compiled, m, value)).collect();
            if candidates.is_empty() {
                let mut labels = Vec::new();
                label(node, &mut labels);
                issues.push((path.clone(), expected(labels)));
                return None;
            }
            let mut failures = Vec::new();
            let mut matched: Option<Value> = None;
            let mut matches = 0;
            for member in candidates {
                let mut attempt = Vec::new();
                let decoded = decode(compiled, member, value, &mut path.clone(), &mut attempt);
                match decoded {
                    Some(decoded) if attempt.is_empty() => {
                        if !one_of {
                            return Some(decoded);
                        }
                        matches += 1;
                        matched.get_or_insert(decoded);
                    }
                    _ => failures.extend(attempt),
                }
            }
            match matches {
                0 => {
                    issues.extend(failures);
                    None
                }
                1 => matched,
                _ => {
                    issues.push((path.clone(), "Expected exactly one member to match".into()));
                    None
                }
            }
        }
        Node::Typed(t) => decode_typed(compiled, t, value, path, issues),
    }
}

fn safe_integer(n: f64) -> bool {
    n.is_finite() && n.trunc() == n && n.abs() <= 9_007_199_254_740_991.0
}

fn as_f64(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// Effect's `Number.remainder`: the remainder at the precision of the operands' decimals.
fn remainder(dividend: f64, divisor: f64) -> f64 {
    let decimals = |n: f64| oc_tools::util::js::number(n).split_once('.').map(|(_, d)| d.len()).unwrap_or(0);
    let count = decimals(dividend).max(decimals(divisor)).min(20);
    let scale = |n: f64| -> Option<i128> { format!("{n:.count$}").replace('.', "").parse::<i128>().ok() };
    match (scale(dividend), scale(divisor)) {
        (Some(a), Some(b)) if b != 0 => (a % b) as f64 / 10f64.powi(count as i32),
        _ => dividend % divisor,
    }
}

fn entries(n: u64) -> &'static str {
    if n == 1 { "entry" } else { "entries" }
}

/// The checks a value of the right structure must pass, each failure its own line.
fn run_checks(t: &Typed, value: &Value, path: &mut [Seg], issues: &mut Issues) {
    let c = &t.checks;
    let mut fail = |message: String| issues.push((path.to_vec(), message));
    match value {
        Value::String(s) => {
            if let Some(min) = c.min_length {
                if min == 1 {
                    if s.is_empty() {
                        fail("Expected a value with a length of at least 1".into());
                    }
                } else if (s.chars().count() as u64) < min {
                    fail(format!("Expected a string with at least {min} code points"));
                }
            }
            if let Some(max) = c.max_length
                && s.chars().count() as u64 > max
            {
                fail(format!("Expected a string with at most {max} code points"));
            }
        }
        Value::Number(_) => {
            let n = as_f64(value);
            let int = t.kinds.as_ref().is_some_and(|k| k.contains(&Kind::Integer) && !k.contains(&Kind::Number));
            if int && !safe_integer(n) {
                fail("Expected an integer".into());
            }
            let num = oc_tools::util::js::number;
            if let Some(m) = c.minimum
                && n < m
            {
                fail(format!("Expected a value greater than or equal to {}", num(m)));
            }
            if let Some(m) = c.exclusive_minimum
                && n <= m
            {
                fail(format!("Expected a value greater than {}", num(m)));
            }
            if let Some(m) = c.maximum
                && n > m
            {
                fail(format!("Expected a value less than or equal to {}", num(m)));
            }
            if let Some(m) = c.exclusive_maximum
                && n >= m
            {
                fail(format!("Expected a value less than {}", num(m)));
            }
            for m in &c.multiple_of {
                if remainder(n, *m) != 0.0 {
                    fail(format!("Expected a value that is a multiple of {}", num(*m)));
                }
            }
        }
        Value::Array(items) => {
            if let Some(min) = c.min_items
                && (items.len() as u64) < min
            {
                fail(format!("Expected a value with a length of at least {min}"));
            }
            if let Some(max) = c.max_items
                && items.len() as u64 > max
            {
                fail(format!("Expected a value with a length of at most {max}"));
            }
            if c.unique && items.iter().enumerate().any(|(i, a)| items[..i].contains(a)) {
                fail("Expected an array with unique items".into());
            }
        }
        Value::Object(map) => {
            if let Some(min) = c.min_properties
                && (map.len() as u64) < min
            {
                fail(format!("Expected a value with at least {min} {}", entries(min)));
            }
            if let Some(max) = c.max_properties
                && map.len() as u64 > max
            {
                fail(format!("Expected a value with at most {max} {}", entries(max)));
            }
        }
        _ => {}
    }
}

fn decode_typed(compiled: &Compiled, t: &Typed, value: &Value, path: &mut Vec<Seg>, issues: &mut Issues) -> Option<Value> {
    if !t.has_kind(kind_of(value)) {
        let mut labels = Vec::new();
        label(&Node::Typed(Box::new(t.clone())), &mut labels);
        issues.push((path.clone(), expected(labels)));
        return None;
    }
    let before = issues.len();
    let decoded = match value {
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                path.push(Seg::Index(i));
                let node = match t.prefix.get(i) {
                    Some(node) => Some(node),
                    None => t.items.as_deref(),
                };
                match node {
                    Some(node) => {
                        if let Some(decoded) = decode(compiled, node, item, path, issues) {
                            out.push(decoded);
                        }
                    }
                    None => issues.push((path.clone(), "Expected no excess property".into())),
                }
                path.pop();
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let mut out = Map::new();
            let mut known: Vec<&str> = Vec::new();
            for (name, node) in &t.properties {
                known.push(name);
                path.push(Seg::Key(name.clone()));
                match map.get(name) {
                    Some(v) => {
                        if let Some(decoded) = decode(compiled, node, v, path, issues) {
                            out.insert(name.clone(), decoded);
                        }
                    }
                    None if t.required.contains(name) => issues.push((path.clone(), "Missing key".into())),
                    None => {}
                }
                path.pop();
            }
            for name in &t.required {
                if known.contains(&name.as_str()) {
                    continue;
                }
                known.push(name);
                path.push(Seg::Key(name.clone()));
                match map.get(name) {
                    Some(v) => {
                        out.insert(name.clone(), v.clone());
                    }
                    None => issues.push((path.clone(), "Missing key".into())),
                }
                path.pop();
            }
            for (name, v) in js_order(map.iter()) {
                if known.contains(&name.as_str()) {
                    continue;
                }
                match &t.additional {
                    Additional::Open => {
                        out.insert(name.clone(), v.clone());
                    }
                    Additional::Strip => {}
                    Additional::Record(node) => {
                        path.push(Seg::Key(name.clone()));
                        if let Some(decoded) = decode(compiled, node, v, path, issues) {
                            out.insert(name.clone(), decoded);
                        }
                        path.pop();
                    }
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    };
    if issues.len() > before {
        return None;
    }
    if let (Some(names), Value::Object(map)) = (&t.property_names, &decoded) {
        for name in map.keys() {
            path.push(Seg::Key(name.clone()));
            decode(compiled, names, &Value::String(name.clone()), path, issues);
            path.pop();
        }
    }
    run_checks(t, &decoded, path, issues);
    if issues.len() > before { None } else { Some(decoded) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wraps_a_non_object_root_and_keeps_root_keywords() {
        let out = output(&json!({"$schema": "s", "type": "array", "items": {"$ref": "#/$defs/a"}, "$defs": {"a": {"type": "string"}}})).unwrap();
        assert!(out.wrapped);
        assert_eq!(
            out.json,
            json!({"$schema": "s", "type": "object", "properties": {"value": {"type": "array", "items": {"$ref": "#/$defs/a"}}}, "required": ["value"], "additionalProperties": false, "$defs": {"a": {"type": "string"}}})
        );
        assert_eq!(check(&out, &json!({"value": ["x"]})).unwrap(), json!(["x"]));
        // A value of the wrong type for a `$ref` names the definition, as Effect's identifier does.
        assert_eq!(check(&out, &json!({"value": [1]})).unwrap_err(), "- [0]: Expected a");
    }

    #[test]
    fn remainder_follows_decimals() {
        assert_eq!(remainder(0.3, 0.1), 0.0);
        assert!(remainder(0.35, 0.1) != 0.0);
        assert_eq!(remainder(4.0, 2.0), 0.0);
    }
}
