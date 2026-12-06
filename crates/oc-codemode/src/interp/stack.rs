//! The program's call stack as V8 prints it in an error's `stack` (psychoscript 0.2.1, upstream #64939).
//!
//! Each running program function (and the program body) has an entry holding the site it is at: the call, `new` or
//! `await` it last reached. An error made by `new Error()` takes the `    at` lines of every entry, innermost first,
//! at most 10, like V8's `Error.stackTraceLimit`. A task (an async body, a generator) keeps its own entries while it
//! is suspended and puts them back on top of whatever runs it when it resumes, so an async function resumed by a job
//! shows only its own frames, as upstream's VM does.

use std::cell::{Cell, RefCell};

use crate::ast::Loc;
use crate::interp::errors::{locate, source_location, Thrown};
use crate::object::{Obj, ObjKind, Slot, own};
use crate::value::{PropKey, Value};

pub struct Entry {
    id: u64,
    /// The running function; `None` for the program body (a bare `at <program>:l:c`).
    func: Option<Obj>,
    /// A frame with a fixed name: a class's `<instance_members_initializer>` or `<static_initializer>`.
    label: Option<&'static str>,
    site: Cell<Option<Loc>>,
}

thread_local! {
    static STACK: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static NEXT: Cell<u64> = const { Cell::new(0) };
}

/// Removes its entry when the frame ends (or its suspended future is dropped).
pub struct Guard(u64);

impl Drop for Guard {
    fn drop(&mut self) {
        let id = self.0;
        STACK.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(at) = s.iter().rposition(|e| e.id == id) {
                s.remove(at);
            }
        });
    }
}

/// Pushes the entry of a frame that starts running.
pub fn enter(func: Option<Obj>) -> Guard {
    push(func, None)
}

/// Pushes the entry of a frame with a fixed name.
pub fn enter_named(label: &'static str) -> Guard {
    push(None, Some(label))
}

fn push(func: Option<Obj>, label: Option<&'static str>) -> Guard {
    let id = NEXT.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    STACK.with(|s| s.borrow_mut().push(Entry { id, func, label, site: Cell::new(None) }));
    Guard(id)
}

/// The innermost frame is now at `site`.
pub fn mark(site: Loc) {
    STACK.with(|s| {
        if let Some(top) = s.borrow().last() {
            top.site.set(Some(site));
        }
    });
}

/// Where the innermost frame is.
pub fn current_site() -> Option<Loc> {
    STACK.with(|s| s.borrow().last().and_then(|e| e.site.get()))
}

pub fn depth() -> usize {
    STACK.with(|s| s.borrow().len())
}

/// Takes the entries above `base` (a task suspending).
pub fn split_off(base: usize) -> Vec<Entry> {
    STACK.with(|s| {
        let mut s = s.borrow_mut();
        if base >= s.len() { Vec::new() } else { s.split_off(base) }
    })
}

/// Puts a resumed task's entries back on top.
pub fn restore(entries: Vec<Entry>) {
    if !entries.is_empty() {
        STACK.with(|s| s.borrow_mut().extend(entries));
    }
}

pub fn clear() {
    STACK.with(|s| s.borrow_mut().clear());
}

/// One V8-style `stack` line: `at name (<program>:line:col)`, or `at <program>:line:col` at top level.
pub fn frame_line(site: Loc, name: Option<&str>) -> String {
    async_frame_line(site, name, false)
}

/// A `stack` line, with `async` after `at` for a frame awaiting the one above it (psychoscript 0.6.0). A function's
/// name is the program's to set: one line, at most 200 UTF-16 units, so it cannot make lines of its own.
pub fn async_frame_line(site: Loc, name: Option<&str>, asynchronous: bool) -> String {
    let location = source_location(site);
    let at = format!("<program>:{}:{}", location.line, location.column);
    let prefix = if asynchronous { "async " } else { "" };
    match name {
        None => format!("\n    at {prefix}{at}"),
        Some(name) => {
            let units: Vec<u16> = name.encode_utf16().take(200).collect();
            let label: String = String::from_utf16_lossy(&units)
                .chars()
                .map(|c| if matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}') { ' ' } else { c })
                .collect();
            format!("\n    at {prefix}{label} ({at})")
        }
    }
}

/// A function's `name` as display reads it: a data property (own or inherited), program getters not run.
fn shown_name(func: &Obj) -> String {
    let key = PropKey::str("name");
    let mut current = Some(func.clone());
    while let Some(obj) = current {
        if let Some(slot) = own(&obj, &key) {
            return match slot {
                Slot::Data { value: Value::String(s), .. } if !s.is_empty() => s.to_rust(),
                _ => "<anonymous>".into(),
            };
        }
        current = obj.proto();
    }
    "<anonymous>".into()
}

/// The name a frame shows: `None` for the program body.
fn entry_name(entry: &Entry) -> Option<String> {
    entry.label.map(str::to_string).or_else(|| entry.func.as_ref().map(shown_name))
}

/// The name of the frame a suspended task's entries start with: `Some(None)` for the program body, `None` for a
/// task with no program frame of its own (internal work, such as an argument crossing).
pub fn task_frame_name(entries: &[Entry]) -> Option<Option<String>> {
    entries.first().map(entry_name)
}

/// `Vm.stackTrace(top)` (psychoscript 0.6.0): the program frames as `stack` lines, innermost first, the innermost at
/// `top` where a failure is located; then, as V8's async stack traces, `at async` lines for the async functions (and
/// the program) awaiting the one the stack started in, each at its `await`. At most 10 lines in all.
pub fn failure_trace(top: Loc) -> String {
    stack_trace(Some(top), 0)
}

/// `failure_trace` for a failure the caller raises once the innermost frame has returned (a derived constructor's
/// result, checked where it was called).
pub fn caller_trace(top: Loc) -> String {
    stack_trace(Some(top), 1)
}

fn stack_trace(top: Option<Loc>, skip: usize) -> String {
    let (mut out, mut shown) = STACK.with(|s| {
        let s = s.borrow();
        let mut out = String::new();
        let mut shown = 0;
        for entry in s.iter().rev().skip(skip) {
            if shown == 10 {
                break;
            }
            let site = if shown == 0 && top.is_some() { top } else { entry.site.get() };
            let Some(site) = site else { continue };
            out.push_str(&frame_line(site, entry_name(entry).as_deref()));
            shown += 1;
        }
        (out, shown)
    });
    let rt = super::rt();
    let root = rt.runner.root_task();
    rt.runner.async_trace(root, &mut out, &mut shown);
    match top {
        Some(top) if shown == 0 => frame_line(top, None),
        _ => out,
    }
}

/// `traceFailure`: gives a located failure the program's stack at its location, from `trace`, the first time the
/// run sees it thrown. An Error with no stack lines, such as one a host function threw, gets them as its `stack`.
pub fn trace_failure(error: &Thrown, trace: impl FnOnce(Loc) -> String) {
    match error {
        Thrown::Pending(p) => {
            let node = *p.node.borrow();
            if let Some(node) = node
                && p.trace.borrow().is_none()
            {
                *p.trace.borrow_mut() = Some(trace(node));
            }
        }
        Thrown::ToolRuntime(e) => {
            if let Some(node) = e.node.get()
                && e.trace.borrow().is_none()
            {
                *e.trace.borrow_mut() = Some(trace(node));
            }
        }
        Thrown::Value(t) => {
            let Some(node) = t.node.get() else { return };
            if let Value::Object(o) = &t.value
                && let ObjKind::Error(_, pending) = o.kind()
            {
                let empty = pending.borrow().as_deref() == Some("");
                if empty {
                    *pending.borrow_mut() = Some(trace(node));
                }
                return;
            }
            if t.trace.borrow().is_none() {
                *t.trace.borrow_mut() = Some(trace(node));
            }
        }
        _ => {}
    }
}

/// A failure as the run first sees it thrown in the innermost frame (upstream `unwind`): located where that frame is
/// when it has no location yet, and given the program's stack there.
pub fn seen_thrown(error: Thrown) -> Thrown {
    if matches!(error, Thrown::Interrupt | Thrown::ShortCircuit | Thrown::GeneratorReturn(_)) {
        return error;
    }
    let error = locate(error, current_site());
    trace_failure(&error, failure_trace);
    error
}

/// A rejection an `await` at `site` rethrows: a failure located inside the awaited expression gets the stack of the
/// awaiting frame, one from elsewhere (a promise rejected in another function and awaited here) only its own line.
pub fn seen_awaited(error: Thrown, site: Loc) -> Thrown {
    if matches!(error, Thrown::Interrupt | Thrown::ShortCircuit | Thrown::GeneratorReturn(_)) {
        return error;
    }
    let error = locate(error, Some(site));
    trace_failure(&error, |top| {
        if top.start < site.end && site.start < top.end { failure_trace(top) } else { frame_line(top, None) }
    });
    error
}

/// The program frames as `stack` lines, innermost first, then the async frames awaiting them: at most 10 in all.
pub fn trace() -> String {
    stack_trace(None, 0)
}
