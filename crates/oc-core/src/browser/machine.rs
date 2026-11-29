//! `machine.ts` (2.2.7): the browser plugin's attachments as a pure state machine. The driver in
//! [`super::Browsers`] feeds it one event at a time and performs the effects it returns, in order.
//!
//! Each session has at most one attachment. Attaching first grants the session the browser rules
//! (a permission sync); only once that write settled does the desktop receive `attached` and may commands
//! run. Detaching (or a move, a deletion, the plugin's disposal) revokes them. A sync is never interleaved
//! with another one of the same session: a grant waits for a revoke still in flight, and a grant that
//! settles after its attachment closed is revoked again.

use std::time::Duration;

use indexmap::IndexMap;
use serde_json::{Value, json};

use super::BrowserResult;

/// How long one permission sync (`session.get` and, when needed, `session.update`) may take.
pub const PERMISSION_SYNC_TIMEOUT: Duration = Duration::from_secs(10);

/// The one permission sync in flight for a session: grant (`allow`) or revoke the browser rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionSync {
    pub attempt: u64,
    pub allow: bool,
}

/// One session's attachment.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionState {
    /// The desktop called `attach` as `attempt`; its grant runs after any revoke in flight (`sync`).
    Attaching { attempt: u64, connection_id: String, sync: PermissionSync },
    /// The session allows the browser and the desktop received `attached`; commands run.
    Attached { attempt: u64, connection_id: String, browser_state: Value, pending: Vec<(String, Value)> },
    /// No attachment; `sync` settles, then a revoke follows unless the session was deleted.
    Revoking { sync: PermissionSync, deleted: bool },
}

/// Every attachment of the plugin. Once `disposed`, only revokes still draining remain.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionState {
    pub disposed: bool,
    pub next_attempt: u64,
    pub sessions: IndexMap<String, SessionState>,
}

impl Default for ConnectionState {
    fn default() -> Self {
        ConnectionState { disposed: false, next_attempt: 1, sessions: IndexMap::new() }
    }
}

/// How an `attach` call ends: its result, or `unavailable` when the grant failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Closed,
    Replaced,
    Unavailable,
}

/// A failed browser request: the message the tool returns and, for a desktop failure, its code
/// (`Browser.FailureCode`), readable apart from the message so the server acts on it without parsing text.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub message: String,
    pub code: Option<String>,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Failure { message: message.into(), code: None }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure::new(message)
    }
}

/// How a permission sync ended.
#[derive(Debug, Clone, PartialEq)]
pub enum SyncResult {
    Synced,
    Failed(String),
    TimedOut,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// `attempt` is the state's `next_attempt`, read when the driver registered the attachment's handle.
    AttachStarted {
        session: String,
        attempt: u64,
        connection: String,
    },
    /// The `attach` call ended on the desktop's side (disconnect or interrupt).
    AttachClosed {
        session: String,
        attempt: u64,
    },
    Permissions {
        session: String,
        attempt: u64,
        result: SyncResult,
    },
    StateUpdated {
        session: String,
        connection: String,
        state: Value,
    },
    RequestStarted {
        session: String,
        connection: String,
        request: String,
        command: Value,
    },
    RequestSettled {
        session: String,
        connection: String,
        request: String,
        outcome: Result<BrowserResult, Failure>,
    },
    RequestTimedOut {
        session: String,
        connection: String,
        request: String,
    },
    /// The tool call that started the request was interrupted.
    RequestCancelled {
        session: String,
        connection: String,
        request: String,
    },
    SessionMoved {
        session: String,
    },
    SessionDeleted {
        session: String,
    },
    Disposed,
}

impl Event {
    fn session(&self) -> &str {
        match self {
            Event::AttachStarted { session, .. }
            | Event::AttachClosed { session, .. }
            | Event::Permissions { session, .. }
            | Event::StateUpdated { session, .. }
            | Event::RequestStarted { session, .. }
            | Event::RequestSettled { session, .. }
            | Event::RequestTimedOut { session, .. }
            | Event::RequestCancelled { session, .. }
            | Event::SessionMoved { session }
            | Event::SessionDeleted { session } => session,
            Event::Disposed => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    SyncPermissions {
        session: String,
        attempt: u64,
        allow: bool,
    },
    /// Disposes the attachment's tunnels and ends its `attach` call with `outcome`.
    CloseAttachment {
        attempt: u64,
        outcome: Outcome,
    },
    /// A `rpc.experimental.browser.control` event.
    EmitControl(Value),
    SettleRequest {
        request: String,
        settlement: Result<BrowserResult, Failure>,
    },
    Warn {
        message: String,
        error: Option<String>,
    },
    /// The disposed plugin has no revoke left in flight.
    NotifyDrained,
}

struct Step {
    entry: Option<SessionState>,
    next_attempt: u64,
    effects: Vec<Effect>,
}

/// `transitionConnection`: applies `event` to `state` and returns the effects to perform, in order.
pub fn transition(state: &mut ConnectionState, event: Event) -> Vec<Effect> {
    if event == Event::Disposed {
        return dispose(state);
    }
    // A request whose attachment closed or was replaced after the tool picked it was never sent.
    if let Event::RequestStarted { session, connection, request, .. } = &event
        && !is_attached_connection(state, session, connection)
    {
        return vec![Effect::SettleRequest { request: request.clone(), settlement: Err(disconnected_before_dispatch().into()) }];
    }
    let session = event.session().to_string();
    let entry = state.sessions.get(&session).cloned();
    let step = if state.disposed {
        match entry {
            Some(SessionState::Revoking { sync, deleted }) => transition_revoking(sync, deleted, &event, state.next_attempt),
            _ => None,
        }
    } else {
        transition_session(entry, &event, state.next_attempt)
    };
    let Some(step) = step else { return vec![] };
    match step.entry {
        Some(entry) => {
            state.sessions.insert(session, entry);
        }
        None => {
            state.sessions.shift_remove(&session);
        }
    }
    state.next_attempt = step.next_attempt;
    let mut effects = step.effects;
    if state.disposed && state.sessions.is_empty() {
        effects.push(Effect::NotifyDrained);
    }
    effects
}

fn transition_session(entry: Option<SessionState>, event: &Event, next: u64) -> Option<Step> {
    if let Event::AttachStarted { session, attempt, connection } = event {
        return attach(entry, session, *attempt, connection, next);
    }
    match entry? {
        SessionState::Revoking { sync, deleted } => transition_revoking(sync, deleted, event, next),
        SessionState::Attaching { attempt, connection_id, sync } => transition_attaching(attempt, connection_id, sync, event, next),
        SessionState::Attached { attempt, connection_id, browser_state, pending } => {
            transition_attached(attempt, connection_id, browser_state, pending, event, next)
        }
    }
}

fn attach(entry: Option<SessionState>, session: &str, attempt: u64, connection: &str, next: u64) -> Option<Step> {
    if attempt != next {
        return None;
    }
    let attaching = |sync| SessionState::Attaching { attempt, connection_id: connection.to_string(), sync };
    match entry {
        // A sync already in flight finishes first; the grant waits for it, so two writes never interleave.
        Some(SessionState::Attaching { attempt: previous, sync, .. }) => Some(Step {
            entry: Some(attaching(sync)),
            next_attempt: next + 1,
            effects: vec![Effect::CloseAttachment { attempt: previous, outcome: Outcome::Replaced }],
        }),
        Some(SessionState::Revoking { sync, .. }) => Some(Step { entry: Some(attaching(sync)), next_attempt: next + 1, effects: vec![] }),
        other => {
            let sync = PermissionSync { attempt: next + 1, allow: true };
            let mut effects = Vec::new();
            if let Some(SessionState::Attached { attempt: previous, pending, .. }) = &other {
                effects.extend(fail_pending(pending));
                effects.push(Effect::CloseAttachment { attempt: *previous, outcome: Outcome::Replaced });
            }
            effects.push(Effect::SyncPermissions { session: session.to_string(), attempt: sync.attempt, allow: true });
            Some(Step { entry: Some(attaching(sync)), next_attempt: next + 2, effects })
        }
    }
}

fn transition_attaching(attempt: u64, connection_id: String, sync: PermissionSync, event: &Event, next: u64) -> Option<Step> {
    match event {
        Event::Permissions { session, attempt: synced, result } => {
            if *synced != sync.attempt {
                return None;
            }
            let mut effects = sync_warning(result, sync);
            // The revoke that ran before this attachment settled; now grant.
            if !sync.allow {
                let sync = PermissionSync { attempt: next, allow: true };
                effects.push(Effect::SyncPermissions { session: session.clone(), attempt: sync.attempt, allow: true });
                return Some(Step {
                    entry: Some(SessionState::Attaching { attempt, connection_id, sync }),
                    next_attempt: next + 1,
                    effects,
                });
            }
            if *result == SyncResult::Synced {
                let control = json!({ "type": "attached", "connectionID": connection_id, "version": super::VERSION });
                return Some(Step {
                    entry: Some(SessionState::Attached {
                        attempt,
                        connection_id,
                        browser_state: json!({ "tabs": [], "focusedTabID": null }),
                        pending: Vec::new(),
                    }),
                    next_attempt: next,
                    effects: vec![Effect::EmitControl(control)],
                });
            }
            // A grant that timed out may still have written its rules; revoke them.
            let revoke = PermissionSync { attempt: next, allow: false };
            effects.push(Effect::CloseAttachment { attempt, outcome: Outcome::Unavailable });
            effects.push(Effect::SyncPermissions { session: session.clone(), attempt: revoke.attempt, allow: false });
            Some(Step { entry: Some(SessionState::Revoking { sync: revoke, deleted: false }), next_attempt: next + 1, effects })
        }
        Event::AttachClosed { attempt: closed, .. } if *closed == attempt => closing(attempt, sync, false, next),
        Event::SessionMoved { .. } => closing(attempt, sync, false, next),
        Event::SessionDeleted { .. } => closing(attempt, sync, true, next),
        _ => None,
    }
}

fn closing(attempt: u64, sync: PermissionSync, deleted: bool, next: u64) -> Option<Step> {
    Some(Step {
        entry: Some(SessionState::Revoking { sync, deleted }),
        next_attempt: next,
        effects: vec![Effect::CloseAttachment { attempt, outcome: Outcome::Closed }],
    })
}

fn transition_attached(
    attempt: u64,
    connection_id: String,
    browser_state: Value,
    mut pending: Vec<(String, Value)>,
    event: &Event,
    next: u64,
) -> Option<Step> {
    let session_of = |s: &str| s.to_string();
    match event {
        Event::StateUpdated { connection, state, .. } => {
            if *connection != connection_id || *state == browser_state {
                return None;
            }
            Some(Step {
                entry: Some(SessionState::Attached { attempt, connection_id, browser_state: state.clone(), pending }),
                next_attempt: next,
                effects: vec![],
            })
        }
        Event::RequestStarted { request, command, .. } => {
            if pending.iter().any(|(id, _)| id == request) {
                return None;
            }
            pending.push((request.clone(), command.clone()));
            let control = json!({ "type": "command", "connectionID": connection_id, "requestID": request });
            Some(Step {
                entry: Some(SessionState::Attached { attempt, connection_id, browser_state, pending }),
                next_attempt: next,
                effects: vec![Effect::EmitControl(control)],
            })
        }
        Event::RequestSettled { connection, request, .. }
        | Event::RequestTimedOut { connection, request, .. }
        | Event::RequestCancelled { connection, request, .. } => {
            if *connection != connection_id {
                return None;
            }
            let index = pending.iter().position(|(id, _)| id == request)?;
            let (_, command) = pending.remove(index);
            let effects = settle_request(&connection_id, event, &command);
            Some(Step {
                entry: Some(SessionState::Attached { attempt, connection_id, browser_state, pending }),
                next_attempt: next,
                effects,
            })
        }
        Event::SessionDeleted { .. } => {
            let mut effects = fail_pending(&pending);
            effects.push(Effect::CloseAttachment { attempt, outcome: Outcome::Closed });
            Some(Step { entry: None, next_attempt: next, effects })
        }
        Event::AttachClosed { session, attempt: closed } if *closed == attempt => {
            Some(revoke_attached(attempt, &pending, &session_of(session), next))
        }
        Event::SessionMoved { session } => Some(revoke_attached(attempt, &pending, session, next)),
        _ => None,
    }
}

fn transition_revoking(sync: PermissionSync, deleted: bool, event: &Event, next: u64) -> Option<Step> {
    match event {
        Event::SessionDeleted { .. } => {
            if deleted {
                return None;
            }
            Some(Step { entry: Some(SessionState::Revoking { sync, deleted: true }), next_attempt: next, effects: vec![] })
        }
        Event::Permissions { session, attempt, result } => {
            if *attempt != sync.attempt {
                return None;
            }
            let mut effects = sync_warning(result, sync);
            // A grant settled after its attachment closed, or timed out and may still have written: revoke it.
            if sync.allow && !deleted {
                let revoke = PermissionSync { attempt: next, allow: false };
                effects.push(Effect::SyncPermissions { session: session.clone(), attempt: revoke.attempt, allow: false });
                return Some(Step {
                    entry: Some(SessionState::Revoking { sync: revoke, deleted: false }),
                    next_attempt: next + 1,
                    effects,
                });
            }
            Some(Step { entry: None, next_attempt: next, effects })
        }
        _ => None,
    }
}

fn dispose(state: &mut ConnectionState) -> Vec<Effect> {
    if state.disposed {
        return vec![];
    }
    let mut effects = Vec::new();
    let mut sessions = IndexMap::new();
    let mut next = state.next_attempt;
    for (session, entry) in std::mem::take(&mut state.sessions) {
        match entry {
            SessionState::Revoking { .. } => {
                sessions.insert(session, entry);
            }
            SessionState::Attaching { attempt, sync, .. } => {
                sessions.insert(session, SessionState::Revoking { sync, deleted: false });
                effects.push(Effect::CloseAttachment { attempt, outcome: Outcome::Closed });
            }
            SessionState::Attached { attempt, pending, .. } => {
                let step = revoke_attached(attempt, &pending, &session, next);
                if let Some(entry) = step.entry {
                    sessions.insert(session, entry);
                }
                effects.extend(step.effects);
                next = step.next_attempt;
            }
        }
    }
    if sessions.is_empty() {
        effects.push(Effect::NotifyDrained);
    }
    *state = ConnectionState { disposed: true, next_attempt: next, sessions };
    effects
}

fn revoke_attached(attempt: u64, pending: &[(String, Value)], session: &str, next: u64) -> Step {
    let sync = PermissionSync { attempt: next, allow: false };
    let mut effects = fail_pending(pending);
    effects.push(Effect::CloseAttachment { attempt, outcome: Outcome::Closed });
    effects.push(Effect::SyncPermissions { session: session.to_string(), attempt: sync.attempt, allow: false });
    Step { entry: Some(SessionState::Revoking { sync, deleted: false }), next_attempt: next + 1, effects }
}

fn settle_request(connection: &str, event: &Event, command: &Value) -> Vec<Effect> {
    let (request, settlement) = match event {
        Event::RequestSettled { request, outcome, .. } => (request, Some(outcome.clone())),
        Event::RequestTimedOut { request, .. } | Event::RequestCancelled { request, .. } => (request, None),
        _ => return vec![],
    };
    let cancel = Effect::EmitControl(json!({ "type": "cancel", "connectionID": connection, "requestID": request }));
    match event {
        // The interrupted caller no longer waits; only the desktop needs to stop.
        Event::RequestCancelled { .. } => vec![cancel],
        Event::RequestTimedOut { .. } => {
            let action = command["action"]["type"].as_str().unwrap_or_default();
            vec![Effect::SettleRequest { request: request.clone(), settlement: Err(timed_out(action).into()) }, cancel]
        }
        _ => vec![Effect::SettleRequest { request: request.clone(), settlement: settlement.unwrap_or_else(|| Err(Failure::new(String::new()))) }],
    }
}

fn fail_pending(pending: &[(String, Value)]) -> Vec<Effect> {
    pending
        .iter()
        .map(|(request, _)| Effect::SettleRequest { request: request.clone(), settlement: Err(disconnected_after_dispatch().into()) })
        .collect()
}

fn sync_warning(result: &SyncResult, sync: PermissionSync) -> Vec<Effect> {
    let action = if sync.allow { "grant" } else { "revoke" };
    match result {
        SyncResult::Synced => vec![],
        SyncResult::Failed(error) => {
            vec![Effect::Warn { message: format!("Browser permission {action} failed"), error: Some(error.clone()) }]
        }
        SyncResult::TimedOut => vec![Effect::Warn {
            message: format!("Browser permission {action} timed out after {} ms", PERMISSION_SYNC_TIMEOUT.as_millis()),
            error: None,
        }],
    }
}

/// `reconcileBrowserPermissions`: the session's rules with exactly one set of browser allows (`allow`) or none,
/// every other rule kept in order. `None` when they already are, so a replace writes nothing.
pub fn reconcile(current: &[oc_schema::types::PermissionRule], allow: bool) -> Option<Vec<oc_schema::types::PermissionRule>> {
    use oc_schema::types::Effect as Rule;
    let mut next: Vec<_> = current.iter().filter(|rule| !is_grant(rule)).cloned().collect();
    if allow {
        next.extend(super::access(Rule::Allow));
    }
    let unchanged = next.len() == current.len()
        && next.iter().zip(current).all(|(a, b)| a.action == b.action && a.resource == b.resource && a.effect == b.effect);
    (!unchanged).then_some(next)
}

/// `isGrant`: one of the allows an attachment grants. A grant that holds only the browser allow, as some versions
/// wrote it, is recognised too, so a revoke or the startup sweep removes it. A user rule of the same shape cannot be
/// told apart from it.
pub fn is_grant(rule: &oc_schema::types::PermissionRule) -> bool {
    rule.effect == oc_schema::types::Effect::Allow
        && super::access(oc_schema::types::Effect::Allow).iter().any(|a| a.action == rule.action && a.resource == rule.resource)
}

/// `selectBrowserRule`: the rule that decides `browser` on `operation`, picked as core's `Permission.evaluate` picks
/// it: the last rule whose action and resource patterns both match. `None` when none matches.
pub fn select_browser_rule<'a>(
    rules: &'a [oc_schema::types::PermissionRule],
    operation: &str,
) -> Option<&'a oc_schema::types::PermissionRule> {
    rules.iter().rev().find(|rule| crate::wildcard::matches("browser", &rule.action) && crate::wildcard::matches(operation, &rule.resource))
}

/// `hasSession`: whether the session has an attachment or a permission sync in flight, either of which owns its
/// browser rules.
pub fn has_session(state: &ConnectionState, session: &str) -> bool {
    state.sessions.contains_key(session)
}

pub fn is_attached_connection(state: &ConnectionState, session: &str, connection: &str) -> bool {
    !state.disposed
        && matches!(state.sessions.get(session), Some(SessionState::Attached { connection_id, .. }) if connection_id == connection)
}

/// The attempt of the session's attachment with `connection`, attaching or attached.
pub fn select_attachment(state: &ConnectionState, session: &str, connection: &str) -> Option<u64> {
    if state.disposed {
        return None;
    }
    match state.sessions.get(session)? {
        SessionState::Attaching { attempt, connection_id, .. } | SessionState::Attached { attempt, connection_id, .. }
            if connection_id == connection =>
        {
            Some(*attempt)
        }
        _ => None,
    }
}

pub fn select_pending_command(state: &ConnectionState, session: &str, connection: &str, request: &str) -> Option<Value> {
    if state.disposed {
        return None;
    }
    match state.sessions.get(session)? {
        SessionState::Attached { connection_id, pending, .. } if connection_id == connection => {
            pending.iter().find(|(id, _)| id == request).map(|(_, command)| command.clone())
        }
        _ => None,
    }
}

/// `selectConnection`: the session's attached connection and its tabs, or the error a tool call returns while it has
/// none. Reads nothing about its tabs, so it may answer before the call is authorized.
pub fn select_connection(state: &ConnectionState, session: &str) -> Result<(String, Vec<Value>), String> {
    let entry = if state.disposed { None } else { state.sessions.get(session) };
    match entry {
        None | Some(SessionState::Revoking { .. }) => Err("No browser is attached to this session. It attaches when the session is open in the OpenCode desktop app. No action ran. Continue without the browser; retry only after it attaches.".into()),
        Some(SessionState::Attaching { .. }) => {
            Err("The desktop browser is still connecting to this session. No action ran. Retry only after it attaches.".into())
        }
        Some(SessionState::Attached { connection_id, browser_state, .. }) => {
            Ok((connection_id.clone(), browser_state["tabs"].as_array().cloned().unwrap_or_default()))
        }
    }
}

/// `selectTarget`: the attachment and tab a browser tool call targets, or the error the tool returns. The error for an
/// unknown tab lists the session's tabs, so this runs only once the call is authorized.
pub fn select_target(state: &ConnectionState, session: &str, action: &Value) -> Result<(String, Option<Value>), String> {
    let (connection_id, tabs) = select_connection(state, session)?;
    let tab = match action.get("tabID") {
        None => None,
        Some(id) => match tabs.iter().find(|t| t["id"] == *id) {
            Some(tab) => Some(tab.clone()),
            None => return Err(tab_unavailable(id.as_str().unwrap_or_default(), &tabs)),
        },
    };
    Ok((connection_id, tab))
}

/// Lists the session's open tabs, bounded, so the next call can use one directly.
fn tab_unavailable(tab_id: &str, tabs: &[Value]) -> String {
    let listed: Vec<String> = tabs
        .iter()
        .take(10)
        .map(|tab| {
            let url = tab["url"].as_str().unwrap_or_default();
            let units: Vec<u16> = url.encode_utf16().collect();
            let shown = if units.len() > 100 { format!("{}…", String::from_utf16_lossy(&units[..100])) } else { url.to_string() };
            format!("{} ({shown})", tab["id"].as_str().unwrap_or_default())
        })
        .collect();
    let more = if tabs.len() > listed.len() {
        format!(", and {} more from browser.tabs.list({{}})", tabs.len() - listed.len())
    } else {
        String::new()
    };
    let open = if listed.is_empty() {
        "This session has no open tabs. Open one with browser.tabs.open({ url })".to_string()
    } else {
        format!("Open tabs: {}{more}. Use one of these IDs", listed.join(", "))
    };
    format!(
        "[browser.tab_unavailable] No open tab in this session has the ID {tab_id}; it was closed or came from another session. {open}. Never use a request ID, file ID, or element ref as a tabID."
    )
}

fn disconnected_before_dispatch() -> String {
    "[browser.disconnected] The desktop app disconnected before this action was sent; no action ran. Call browser.tabs.list({}) to check whether it has reconnected before you try again.".into()
}

pub fn disconnected_after_dispatch() -> String {
    "[browser.disconnected] The desktop app disconnected while this action ran; the action may already have run. Once browser.tabs.list({}) succeeds again, inspect the tab with browser.snapshot({tabID}) before you repeat a click, submission, upload, or evaluation.".into()
}

fn timed_out(action: &str) -> String {
    format!(
        "[browser.timeout] browser.{action} did not finish within {} seconds; its outcome is unknown. Check the desktop connection, call browser.tabs.list({{}}), and inspect the tab or browser.files.list({{tabID}}) for completed work. Do not blindly repeat a mutating action or start another recording.",
        super::REQUEST_TIMEOUT.as_secs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_schema::types::{Effect as Rule, PermissionRule};

    fn attach(state: &mut ConnectionState, session: &str, connection: &str) -> (u64, Vec<Effect>) {
        let attempt = state.next_attempt;
        let effects = transition(state, Event::AttachStarted { session: session.into(), attempt, connection: connection.into() });
        (attempt, effects)
    }

    fn synced(state: &mut ConnectionState, session: &str, attempt: u64) -> Vec<Effect> {
        transition(state, Event::Permissions { session: session.into(), attempt, result: SyncResult::Synced })
    }

    fn sync_attempt(effects: &[Effect]) -> u64 {
        effects
            .iter()
            .find_map(|e| match e {
                Effect::SyncPermissions { attempt, .. } => Some(*attempt),
                _ => None,
            })
            .expect("a permission sync")
    }

    #[test]
    fn grant_then_attached_then_revoke_on_close() {
        let mut state = ConnectionState::default();
        let (attempt, effects) = attach(&mut state, "ses_1", "c1");
        assert_eq!(effects, vec![Effect::SyncPermissions { session: "ses_1".into(), attempt: 2, allow: true }]);
        assert_eq!(
            synced(&mut state, "ses_1", 2),
            vec![Effect::EmitControl(json!({"type": "attached", "connectionID": "c1", "version": 4}))]
        );
        let effects = transition(&mut state, Event::AttachClosed { session: "ses_1".into(), attempt });
        assert_eq!(
            effects,
            vec![
                Effect::CloseAttachment { attempt, outcome: Outcome::Closed },
                Effect::SyncPermissions { session: "ses_1".into(), attempt: 3, allow: false },
            ]
        );
        assert!(synced(&mut state, "ses_1", 3).is_empty());
        assert!(state.sessions.is_empty());
    }

    #[test]
    fn a_replacement_grants_again_without_revoking_first() {
        let mut state = ConnectionState::default();
        let (first, effects) = attach(&mut state, "ses_1", "c1");
        synced(&mut state, "ses_1", sync_attempt(&effects));
        let (_, effects) = attach(&mut state, "ses_1", "c2");
        assert_eq!(effects[0], Effect::CloseAttachment { attempt: first, outcome: Outcome::Replaced });
        assert!(matches!(effects[1], Effect::SyncPermissions { allow: true, .. }));
        // The old attachment's own close afterwards changes nothing.
        assert!(transition(&mut state, Event::AttachClosed { session: "ses_1".into(), attempt: first }).is_empty());
    }

    #[test]
    fn an_attach_during_a_revoke_waits_for_it() {
        let mut state = ConnectionState::default();
        let (first, effects) = attach(&mut state, "ses_1", "c1");
        synced(&mut state, "ses_1", sync_attempt(&effects));
        let revoke = sync_attempt(&transition(&mut state, Event::AttachClosed { session: "ses_1".into(), attempt: first }));
        let (_, effects) = attach(&mut state, "ses_1", "c2");
        assert!(effects.is_empty());
        let effects = synced(&mut state, "ses_1", revoke);
        assert!(matches!(effects[..], [Effect::SyncPermissions { allow: true, .. }]));
        let effects = synced(&mut state, "ses_1", sync_attempt(&effects));
        assert!(matches!(effects[..], [Effect::EmitControl(_)]));
    }

    #[test]
    fn a_failed_grant_ends_the_attach_and_revokes() {
        let mut state = ConnectionState::default();
        let (attempt, effects) = attach(&mut state, "ses_1", "c1");
        let effects = transition(
            &mut state,
            Event::Permissions { session: "ses_1".into(), attempt: sync_attempt(&effects), result: SyncResult::TimedOut },
        );
        assert!(matches!(&effects[0], Effect::Warn { message, .. } if message == "Browser permission grant timed out after 10000 ms"));
        assert_eq!(effects[1], Effect::CloseAttachment { attempt, outcome: Outcome::Unavailable });
        assert!(matches!(effects[2], Effect::SyncPermissions { allow: false, .. }));
    }

    #[test]
    fn requests_settle_time_out_and_fail_on_disposal() {
        let mut state = ConnectionState::default();
        let (_, effects) = attach(&mut state, "ses_1", "c1");
        synced(&mut state, "ses_1", sync_attempt(&effects));
        let command = json!({"action": {"type": "tabs.list"}, "files": []});
        let start = |request: &str| Event::RequestStarted {
            session: "ses_1".into(),
            connection: "c1".into(),
            request: request.into(),
            command: command.clone(),
        };
        assert_eq!(
            transition(&mut state, start("r1")),
            vec![Effect::EmitControl(json!({"type": "command", "connectionID": "c1", "requestID": "r1"}))]
        );
        assert_eq!(select_pending_command(&state, "ses_1", "c1", "r1"), Some(command.clone()));
        let effects =
            transition(&mut state, Event::RequestTimedOut { session: "ses_1".into(), connection: "c1".into(), request: "r1".into() });
        assert!(
            matches!(&effects[0], Effect::SettleRequest { settlement: Err(m), .. } if m.message.starts_with("[browser.timeout] browser.tabs.list did not finish within 60 seconds"))
        );
        assert_eq!(effects[1], Effect::EmitControl(json!({"type": "cancel", "connectionID": "c1", "requestID": "r1"})));
        transition(&mut state, start("r2"));
        let effects = transition(&mut state, Event::Disposed);
        assert_eq!(effects[0], Effect::SettleRequest { request: "r2".into(), settlement: Err(disconnected_after_dispatch().into()) });
        assert!(matches!(effects[1], Effect::CloseAttachment { outcome: Outcome::Closed, .. }));
        let revoke = sync_attempt(&effects);
        // A request started after the attachment went away was never sent.
        assert!(
            matches!(&transition(&mut state, start("r3"))[..], [Effect::SettleRequest { settlement: Err(m), .. }] if m.message.contains("before this action was sent"))
        );
        assert_eq!(synced(&mut state, "ses_1", revoke), vec![Effect::NotifyDrained]);
    }

    #[test]
    fn targets() {
        let mut state = ConnectionState::default();
        let action = json!({"type": "snapshot", "tabID": "tab_1"});
        assert!(select_target(&state, "ses_1", &action).unwrap_err().starts_with("No browser is attached to this session."));
        let (_, effects) = attach(&mut state, "ses_1", "c1");
        assert!(select_target(&state, "ses_1", &action).unwrap_err().contains("still connecting"));
        synced(&mut state, "ses_1", sync_attempt(&effects));
        assert!(select_target(&state, "ses_1", &action).unwrap_err().starts_with("[browser.tab_unavailable]"));
        let tab = json!({"id": "tab_1", "generation": 2});
        transition(
            &mut state,
            Event::StateUpdated { session: "ses_1".into(), connection: "c1".into(), state: json!({"tabs": [tab], "focusedTabID": null}) },
        );
        assert_eq!(select_target(&state, "ses_1", &action), Ok(("c1".into(), Some(tab))));
    }

    #[test]
    fn reconcile_keeps_one_set_of_allows() {
        let rule = |action: &str, resource: &str, effect: Rule| PermissionRule { action: action.into(), resource: resource.into(), effect };
        let allows = vec![rule("browser", "*", Rule::Allow), rule("skill", "browser", Rule::Allow)];
        assert_eq!(reconcile(&allows, true), None);
        assert_eq!(reconcile(&allows, false), Some(vec![]));
        let mixed = vec![rule("browser", "*", Rule::Allow), rule("read", "*", Rule::Deny), rule("browser", "*", Rule::Deny)];
        assert_eq!(
            reconcile(&mixed, true),
            Some(vec![rule("read", "*", Rule::Deny), rule("browser", "*", Rule::Deny), allows[0].clone(), allows[1].clone()])
        );
        assert_eq!(reconcile(&[], false), None);
    }

    #[test]
    fn a_grant_that_allowed_the_browser_alone_is_revoked_and_replaced_in_full() {
        let rule = |action: &str, resource: &str, effect: Rule| PermissionRule { action: action.into(), resource: resource.into(), effect };
        let user = rule("bash", "*", Rule::Ask);
        let allows = vec![rule("browser", "*", Rule::Allow), rule("skill", "browser", Rule::Allow)];
        let partial = vec![user.clone(), allows[0].clone()];
        assert_eq!(reconcile(&partial, false), Some(vec![user.clone()]));
        assert_eq!(reconcile(&partial, true), Some(vec![user.clone(), allows[0].clone(), allows[1].clone()]));
        // Browser denies are not browser allows.
        assert_eq!(reconcile(&[rule("browser", "*", Rule::Deny)], false), None);
    }

    #[test]
    fn select_browser_rule_picks_the_last_matching_rule() {
        let rule = |action: &str, effect: Rule, resource: &str| PermissionRule { action: action.into(), resource: resource.into(), effect };
        let effect = |rules: &[PermissionRule], operation: &str| select_browser_rule(rules, operation).map(|r| r.effect.clone());
        assert_eq!(effect(&[rule("browser", Rule::Deny, "*")], "tabs.list"), Some(Rule::Deny));
        assert_eq!(effect(&[rule("*", Rule::Deny, "*"), rule("read", Rule::Allow, "*")], "tabs.list"), Some(Rule::Deny));
        assert_eq!(effect(&[rule("brow*", Rule::Deny, "*")], "tabs.list"), Some(Rule::Deny));
        assert_eq!(effect(&[rule("browser", Rule::Deny, "*"), rule("*", Rule::Ask, "*")], "tabs.list"), Some(Rule::Ask));
        let partial = [rule("browser", Rule::Deny, "*"), rule("browser", Rule::Allow, "tabs.list")];
        assert_eq!(effect(&partial, "tabs.list"), Some(Rule::Allow));
        assert_eq!(effect(&partial, "evaluate"), Some(Rule::Deny));
        assert_eq!(effect(&[], "tabs.list"), None);
        // Resource patterns name operations.
        assert_eq!(effect(&[rule("browser", Rule::Deny, "files.*")], "files.upload"), Some(Rule::Deny));
        assert_eq!(effect(&[rule("browser", Rule::Deny, "files.*")], "tabs.list"), None);
        assert_eq!(effect(&[rule("browser", Rule::Deny, "https://bank.example/*")], "tabs.list"), None);
        // Other actions and literal regex characters do not match.
        assert_eq!(effect(&[rule("browsers", Rule::Deny, "*"), rule("b.owser", Rule::Deny, "*")], "tabs.list"), None);
    }

    #[test]
    fn a_closed_or_foreign_tab_id_fails_with_the_open_tabs_at_most_ten() {
        let closed = "tab_99999999-0000-4000-8000-000000000000";
        let tab = |n: usize| json!({"id": format!("tab_00000000-0000-4000-8000-{n:012}"), "url": "https://example.com/", "generation": 1});
        let target = |tabs: Vec<Value>| {
            let mut state = ConnectionState::default();
            let (_, effects) = attach(&mut state, "ses_1", "c1");
            synced(&mut state, "ses_1", sync_attempt(&effects));
            transition(
                &mut state,
                Event::StateUpdated { session: "ses_1".into(), connection: "c1".into(), state: json!({"tabs": tabs, "focusedTabID": null}) },
            );
            select_target(&state, "ses_1", &json!({"type": "reload", "tabID": closed})).unwrap_err()
        };
        assert_eq!(
            target(vec![]),
            format!("[browser.tab_unavailable] No open tab in this session has the ID {closed}; it was closed or came from another session. This session has no open tabs. Open one with browser.tabs.open({{ url }}). Never use a request ID, file ID, or element ref as a tabID.")
        );
        assert!(target(vec![tab(1)]).contains(&format!("Open tabs: {} (https://example.com/). Use one of these IDs.", tab(1)["id"].as_str().unwrap())));
        let many: Vec<Value> = (1..=12).map(tab).collect();
        let message = target(many.clone());
        assert!(message.contains(&format!("{} (https://example.com/), and 2 more from browser.tabs.list({{}}). Use one of these IDs.", many[9]["id"].as_str().unwrap())));
        assert!(!message.contains(many[10]["id"].as_str().unwrap()));
        let long = json!({"id": "tab_00000000-0000-4000-8000-000000000001", "url": format!("https://example.com/{}", "a".repeat(200)), "generation": 1});
        assert!(target(vec![long]).contains(&format!("(https://example.com/{}…)", "a".repeat(80))));
    }

    #[test]
    fn a_session_with_an_attachment_or_a_sync_in_flight_owns_its_rules() {
        let mut state = ConnectionState::default();
        assert!(!has_session(&state, "ses_1"));
        attach(&mut state, "ses_1", "c1");
        assert!(has_session(&state, "ses_1"));
        assert!(select_connection(&state, "ses_1").unwrap_err().starts_with("The desktop browser is still connecting"));
    }
}
