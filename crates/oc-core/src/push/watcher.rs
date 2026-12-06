//! `PushWatcher` (2.4.3 `core/src/push/watcher.ts`): turns bus events into phone notifications, and clears them once
//! they are stale.
//!
//! - A top-level session's turn that ran a model step and succeeded or failed: `Finished` or `Failed`, with the last
//!   500 characters of the newest assistant message's text. A succeeded turn is held while a direct subagent still
//!   runs (its report starts another turn); other background work is counted instead.
//! - A question form (`metadata.kind` `question`) and a permission request, also from subagents, under the top-level
//!   session.
//! - Cleared by: the permission's reply or the form's answer or cancellation; the end of the asking session's
//!   execution for permissions it still waits on; a new user prompt or a later view (5 s after the turn went idle) for
//!   a finished turn; archiving or deleting the session for everything sent for it.
//!
//! Nothing is built while no phone is registered.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;

use indexmap::IndexSet;
use serde_json::{json, Map, Value};

use super::sender::Notification;
use super::Push;
use crate::app::App;
use oc_schema::types::SessionInfo;

/// A client with the session already open reports the view the moment the turn ends, whether or not anyone is
/// looking. Only a later view counts as the user having seen it.
const VIEWED_AFTER: u64 = 5_000;

/// The last characters of a finished turn's text that go out.
const TEXT_CHARS: usize = 500;

const EVENTS: [&str; 13] = [
    "form.created",
    "permission.asked",
    "permission.replied",
    "form.replied",
    "form.cancelled",
    "session.inbox.enqueued",
    "session.viewed",
    "session.deleted",
    "session.archived",
    "session.step.started",
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
];

/// A notification whose push hooks still run. Nothing has been sent for it yet, so the sender can't clear it; a clear
/// marks it instead, and a marked one isn't sent when its hook returns.
struct Hooking {
    notification: Notification,
    cleared: AtomicBool,
}

/// The notifications whose hooks still run, shared with their tasks.
#[derive(Clone, Default)]
pub(crate) struct Hooks(Arc<Mutex<Vec<Arc<Hooking>>>>);

impl Hooks {
    fn clear(&self, push: &Push, ids: &[String], time: u64) {
        for entry in self.0.lock().iter() {
            if ids.contains(&entry.notification.id) {
                entry.cleared.store(true, Ordering::SeqCst);
            }
        }
        push.sender.clear(ids, time);
    }

    fn clear_session(&self, push: &Push, session_id: &str, time: u64) {
        for entry in self.0.lock().iter() {
            if entry.notification.session_id == session_id {
                entry.cleared.store(true, Ordering::SeqCst);
            }
        }
        push.sender.clear_session(session_id, time);
    }

    /// `sendThroughHooks` (2.4.5, #67460): lets the `push.send` hooks of the session's location edit or drop the
    /// notification, when that location runs one, then sends it. A hook runs on its own task, so a slow one doesn't
    /// hold up other notifications; a clear that comes while it runs stops the send. Without a hook the send stays
    /// inline, so a clear that follows still finds what was sent.
    fn send(&self, push: &Arc<Push>, app: &App, location: &str, notification: Notification) {
        let plugins = app.plugins.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return push.sender.send(&notification) };
        if !plugins.has_hook(location, "push.send", None) {
            return push.sender.send(&notification);
        }
        let entry = Arc::new(Hooking { notification, cleared: AtomicBool::new(false) });
        self.0.lock().push(entry.clone());
        let (hooks, push, location) = (self.clone(), push.clone(), location.to_string());
        handle.spawn(async move {
            let mut event = super::sender::notification_json(&entry.notification);
            event.insert("skip".into(), json!(false));
            match plugins.trigger(&location, "push.send", Value::Object(event)).await {
                Ok(event) if event.get("skip").and_then(Value::as_bool) != Some(true) && !entry.cleared.load(Ordering::SeqCst) => {
                    push.sender.send(&hooked(&entry.notification, &event));
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "Failed to notify phones"),
            }
            hooks.0.lock().retain(|item| !Arc::ptr_eq(item, &entry));
        });
    }
}

/// Only the title, body, attention and data are a hook's to change; whatever it writes to the others is ignored.
pub(crate) fn hooked(notification: &Notification, event: &Value) -> Notification {
    Notification {
        title: event.get("title").and_then(Value::as_str).map(String::from).unwrap_or_default(),
        body: event.get("body").and_then(Value::as_str).map(String::from).unwrap_or_default(),
        attention: event.get("attention").and_then(Value::as_bool).unwrap_or(false),
        data: event.get("data").and_then(Value::as_object).cloned().unwrap_or_default(),
        ..notification.clone()
    }
}

#[derive(Default)]
struct State {
    hooks: Hooks,
    /// Sessions whose current execution ran a model step.
    stepped: HashSet<String>,
    /// Permission requests each session waits on. An interrupted request gets no reply, so the end of the session's
    /// execution clears its notification instead.
    asking: HashMap<String, IndexSet<String>>,
}

fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(oc_tools::util::js::is_js_whitespace)
}

/// Starts the watcher on the app's bus. It stops when the app or the push service is gone.
pub fn watch(push: &Arc<Push>, app: &Arc<App>) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
    let mut rx = app.bus.subscribe();
    let (push, app): (Weak<Push>, Weak<App>) = (Arc::downgrade(push), Arc::downgrade(app));
    handle.spawn(async move {
        let mut state = State::default();
        loop {
            let event = match rx.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            if !EVENTS.contains(&event.kind.as_str()) {
                continue;
            }
            let (Some(push), Some(app)) = (push.upgrade(), app.upgrade()) else { break };
            state.handle(&push, &app, &event.kind, &event.id, event.created, &event.data);
        }
    });
}

impl State {
    fn handle(&mut self, push: &Arc<Push>, app: &App, kind: &str, id: &str, created: u64, data: &Value) {
        let hooks = self.hooks.clone();
        let session_id = str_of(data, "sessionID").unwrap_or_default().to_string();
        match kind {
            "form.created" => {
                if let Err(error) = question(push, &hooks, app, data.get("form").unwrap_or(&Value::Null), created) {
                    tracing::warn!(%error, "Failed to notify phones");
                }
            }
            "permission.asked" => match permission(push, &hooks, app, data, created) {
                Ok(true) => {
                    let request = str_of(data, "id").unwrap_or_default().to_string();
                    self.asking.entry(session_id).or_default().insert(request);
                }
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, "Failed to notify phones"),
            },
            "permission.replied" => {
                let request = str_of(data, "requestID").unwrap_or_default().to_string();
                if let Some(asking) = self.asking.get_mut(&session_id) {
                    asking.shift_remove(&request);
                }
                hooks.clear(push, &[request], created);
            }
            "form.replied" | "form.cancelled" => hooks.clear(push, &[str_of(data, "id").unwrap_or_default().to_string()], created),
            "session.inbox.enqueued" => {
                if data.get("item").and_then(|item| str_of(item, "type")) == Some("user") {
                    hooks.clear(push, &[session_id], created);
                }
            }
            "session.viewed" => {
                let idle = data.get("idle").and_then(Value::as_u64).unwrap_or(0);
                if created.saturating_sub(idle) < VIEWED_AFTER {
                    return;
                }
                hooks.clear(push, &[session_id], created);
            }
            "session.archived" => hooks.clear_session(push, &session_id, created),
            "session.deleted" => {
                self.stepped.remove(&session_id);
                self.asking.remove(&session_id);
                // `PushList` drops the session's bells.
                if let Err(error) = push.list.forget_session(&session_id) {
                    tracing::warn!(%error, "Failed to drop push bells for a deleted session");
                }
                hooks.clear_session(push, &session_id, created);
            }
            "session.step.started" => {
                self.stepped.insert(session_id);
            }
            "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" => {
                let ran = self.stepped.remove(&session_id);
                let unanswered: Vec<String> = self.asking.remove(&session_id).map(|set| set.into_iter().collect()).unwrap_or_default();
                hooks.clear(push, &unanswered, created);
                if kind == "session.execution.interrupted" || (kind == "session.execution.succeeded" && !ran) {
                    return;
                }
                let failed = kind == "session.execution.failed";
                let error = if failed { data.get("error").cloned() } else { None };
                let idle_message_id = oc_schema::id::message_from_event(id);
                if let Err(error) = finished(push, &hooks, app, &session_id, !failed, ran, created, &idle_message_id, error) {
                    tracing::warn!(%error, "Failed to notify phones");
                }
            }
            _ => {}
        }
    }
}

fn title(session: &SessionInfo) -> String {
    session.title.clone().filter(|title| !title.is_empty()).unwrap_or_else(|| "OpenCode".to_string())
}

fn top_level(app: &App, session_id: &str) -> anyhow::Result<SessionInfo> {
    let mut session = app.sessions.get(session_id)?;
    let mut seen = HashSet::new();
    while let Some(parent) = session.parent_id.clone() {
        if !seen.insert(parent.clone()) {
            break;
        }
        session = app.sessions.get(&parent)?;
    }
    Ok(session)
}

/// The text parts of the session's newest assistant message, and its ID.
fn last_assistant(app: &App, session_id: &str) -> anyhow::Result<Option<(String, String)>> {
    let rows: Vec<(i64, String, String, String)> = app.db.with(|c| {
        let mut s = c.prepare(
            "SELECT seq, id, type, data FROM session_message WHERE session_id = ? AND type = 'assistant' ORDER BY seq DESC LIMIT 1",
        )?;
        let mut rows: Vec<(i64, String, String, String)> =
            s.query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        oc_storage::stored::restore(c, &mut rows)?;
        Ok(rows)
    })?;
    let Some((_, id, kind, data)) = rows.into_iter().next() else { return Ok(None) };
    let oc_schema::Message::Assistant(message) = oc_schema::Message::from_row(&id, &kind, &data)? else { return Ok(None) };
    let text = message
        .content
        .iter()
        .filter_map(|part| match part {
            oc_schema::message::AssistantContent::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Some((message.id, text)))
}

#[allow(clippy::too_many_arguments)]
fn finished(
    push: &Arc<Push>,
    hooks: &Hooks,
    app: &App,
    session_id: &str,
    succeeded: bool,
    ran: bool,
    time: u64,
    idle_message_id: &str,
    error: Option<Value>,
) -> anyhow::Result<()> {
    if !push.list.has_devices()? {
        return Ok(());
    }
    let session = app.sessions.get(session_id)?;
    if session.parent_id.is_some() {
        return Ok(());
    }
    // A running subagent's report starts another turn, so this one isn't the last. Running shells don't hold the push,
    // or a session with a dev server running would never send one.
    let (active, running) = push.running(app);
    let running = crate::job::outstanding_from(app, running, session_id, &active);
    if succeeded && running.iter().any(|job| str_of(job, "kind") == Some("subagent") && str_of(job, "sessionID") == Some(session_id)) {
        return Ok(());
    }
    let mut background = Map::new();
    for job in &running {
        let kind = str_of(job, "kind").unwrap_or_default();
        let count = background.get(kind).and_then(Value::as_u64).unwrap_or(0);
        background.insert(kind.to_string(), json!(count + 1));
    }
    // The newest assistant message is the turn's last step, so it is only read when this turn ran one.
    let last = if ran { last_assistant(app, session_id)? } else { None };
    let text = last.as_ref().map(|(_, text)| js_trim(text)).unwrap_or_default();
    let chars: Vec<char> = text.chars().collect();
    let text: String = chars[chars.len().saturating_sub(TEXT_CHARS)..].iter().collect();

    let mut data = Map::new();
    data.insert("outcome".into(), json!(if succeeded { "succeeded" } else { "failed" }));
    if let Some((message_id, _)) = &last {
        data.insert("messageID".into(), json!(message_id));
    }
    data.insert("idleMessageID".into(), json!(idle_message_id));
    if !text.is_empty() {
        data.insert("text".into(), json!(text));
    }
    if let Some(error) = &error {
        let mut out = Map::new();
        out.insert("type".into(), error.get("type").cloned().unwrap_or(Value::Null));
        if let Some(message) = str_of(error, "message").filter(|message| !message.is_empty()) {
            out.insert("message".into(), json!(message));
        }
        for key in ["status", "retryAfterMs"] {
            if let Some(value) = error.get(key).filter(|value| !value.is_null()) {
                out.insert(key.into(), value.clone());
            }
        }
        data.insert("error".into(), Value::Object(out));
    }
    if !running.is_empty() {
        data.insert("background".into(), Value::Object(background));
    }
    hooks.send(push, app, &session.location.directory, Notification {
        id: session_id.to_string(),
        kind: "turn",
        session_id: session_id.to_string(),
        directory: session.location.directory.clone(),
        time,
        title: title(&session),
        body: if succeeded { "Finished" } else { "Failed" }.to_string(),
        data,
        attention: false,
    });
    Ok(())
}

fn question(push: &Arc<Push>, hooks: &Hooks, app: &App, form: &Value, time: u64) -> anyhow::Result<()> {
    let kind = form.get("metadata").and_then(|metadata| str_of(metadata, "kind"));
    if kind != Some("question") {
        return Ok(());
    }
    let Some(session_id) = str_of(form, "sessionID").filter(|id| id.starts_with("ses")) else { return Ok(()) };
    if !push.list.has_devices()? {
        return Ok(());
    }
    let session = top_level(app, session_id)?;
    let fields = form.get("fields").and_then(Value::as_array).cloned().unwrap_or_default();
    let Some(field) = fields.first() else { anyhow::bail!("a question form without fields") };
    let field_type = str_of(field, "type").unwrap_or_default();
    let choices = matches!(field_type, "string" | "multiselect");
    let options = if choices { field.get("options").and_then(Value::as_array).cloned().unwrap_or_default() } else { vec![] };
    let tool = form.get("metadata").and_then(|metadata| metadata.get("tool")).and_then(|tool| {
        let (message_id, id) = (str_of(tool, "messageID")?, str_of(tool, "id")?);
        Some(json!({ "type": "tool", "messageID": message_id, "id": id }))
    });
    let truthy = |key: &str| str_of(field, key).filter(|text| !text.is_empty());
    let body = truthy("description").or_else(|| truthy("title")).or_else(|| str_of(form, "title")).unwrap_or_default();

    let mut first = Map::new();
    first.insert("key".into(), field.get("key").cloned().unwrap_or(Value::Null));
    first.insert("type".into(), json!(field_type));
    if let Some(title) = truthy("title") {
        first.insert("title".into(), json!(title));
    }
    if let Some(description) = truthy("description") {
        first.insert("description".into(), json!(description));
    }
    if choices && field.get("custom").and_then(Value::as_bool) == Some(true) {
        first.insert("custom".into(), json!(true));
    }
    if !options.is_empty() {
        let options: Vec<Value> = options
            .iter()
            .map(|option| {
                let mut out = Map::new();
                out.insert("label".into(), option.get("label").cloned().unwrap_or(Value::Null));
                if option.get("value") != option.get("label") {
                    if let Some(value) = option.get("value") {
                        out.insert("value".into(), value.clone());
                    }
                }
                if let Some(description) = str_of(option, "description").filter(|text| !text.is_empty()) {
                    out.insert("description".into(), json!(description));
                }
                Value::Object(out)
            })
            .collect();
        first.insert("options".into(), Value::Array(options));
    }

    let form_id = str_of(form, "id").unwrap_or_default();
    let mut data = Map::new();
    data.insert("formID".into(), json!(form_id));
    data.insert("replySessionID".into(), json!(session_id));
    data.insert("kind".into(), json!("question"));
    data.insert("fieldCount".into(), json!(fields.len()));
    if choices && fields.len() == 1 {
        data.insert("inlineReply".into(), json!(true));
    }
    if let Some(tool) = tool {
        data.insert("source".into(), tool);
    }
    data.insert("fields".into(), json!([Value::Object(first)]));
    hooks.send(push, app, &session.location.directory, Notification {
        id: form_id.to_string(),
        kind: "form",
        session_id: session.id.clone(),
        directory: session.location.directory.clone(),
        time,
        title: title(&session),
        body: body.to_string(),
        data,
        attention: true,
    });
    Ok(())
}

/// Sends a permission request; whether it was built (a phone is registered), so the watcher tracks it.
fn permission(push: &Arc<Push>, hooks: &Hooks, app: &App, request: &Value, time: u64) -> anyhow::Result<bool> {
    if !push.list.has_devices()? {
        return Ok(false);
    }
    let asking = str_of(request, "sessionID").unwrap_or_default();
    let session = top_level(app, asking)?;
    let id = str_of(request, "id").unwrap_or_default();
    let action = str_of(request, "action").unwrap_or_default();
    let save = request.get("save").and_then(Value::as_array).filter(|save| !save.is_empty());
    let mut data = Map::new();
    data.insert("requestID".into(), json!(id));
    data.insert("replySessionID".into(), json!(asking));
    data.insert("action".into(), json!(action));
    data.insert("resources".into(), request.get("resources").cloned().unwrap_or_else(|| json!([])));
    if let Some(save) = save {
        data.insert("save".into(), Value::Array(save.clone()));
    }
    data.insert("decisions".into(), if save.is_some() { json!(["once", "always", "reject"]) } else { json!(["once", "reject"]) });
    for key in ["message", "source"] {
        if let Some(value) = request.get(key).filter(|value| !value.is_null()) {
            data.insert(key.into(), value.clone());
        }
    }
    hooks.send(push, app, &session.location.directory, Notification {
        id: id.to_string(),
        kind: "permission",
        session_id: session.id.clone(),
        directory: session.location.directory.clone(),
        time,
        title: title(&session),
        body: format!("Needs permission: {action}"),
        data,
        attention: true,
    });
    Ok(true)
}
