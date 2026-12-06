//! The built-in `opencode.browser` plugin (`packages/plugin-browser`, 2.2): the desktop app's browser
//! attaches to a session over the `experimental.browser` RPC, and the `browser.*` Code Mode tools drive
//! it through a command/result round trip.
//!
//! - `connection.ts` → [`Browsers`], the driver of `machine.ts` → [`machine`] (2.2.7): one attachment per
//!   session and location. `attach` stays pending for the attachment's lifetime and answers `closed` or
//!   `replaced`; while it is attached the session carries exactly one set of `allow` rules for the browser
//!   tools and the `browser` skill, which every agent denies (`location::browser_denies`). The grant is
//!   written before the desktop hears `attached`, and detaching removes every such rule. `state` stores the
//!   desktop's tab inventory, `command` hands out a pending request, `result` completes it. Control events
//!   (`rpc.experimental.browser.control`) announce the attachment, each request ID and cancellations;
//!   arguments and results never go on the event feed.
//! - `tools.ts` → [`tools`]: the 45 operations of `Browser.Operations` as Code Mode tools, with the
//!   definitions upstream's tool runtime exports (`assets/browser/schemas.json`, regenerated with
//!   `scripts/browser-schemas.ts`), URL normalization, result validation and capture export.
//! - `files.ts` → [`files`] (with `workspace.ts`), `preview-path.ts` → [`preview`], `tunnel.ts` → [`tunnel`] (TCP
//!   relays for the desktop's proxy).
//! - 2.4.1: every call is checked against the agent's own rules first ([`Browsers::refuse`]), then asserted as the
//!   `browser` permission with its operation as the resource; the `permission.evaluate` hook ([`evaluate`]) applies
//!   those rules over the attachment's grant. The grant's owner (host, process, location) is stored as
//!   `grant:<sessionID>` in the plugin's storage until its revoke succeeds, so a location's next start revokes the
//!   grants a crashed server left behind ([`Browsers::reconcile_stale_grants`]), and a subagent's session drops the
//!   grant it copied from its parent when its prompt is admitted ([`Browsers::prompted`]).
//!
//! - 2.4.5, `browser_stream_tunnel` (off in a release build, chosen when an attachment starts): the `attached`
//!   control offers `capabilities: ["tunnel.ws.v1"]`, `tunnel.ticket` issues a single-use upgrade ticket for the
//!   attachment ([`gateway`]), the server's WebSocket route hands the upgraded socket to the attachment, which runs
//!   the server half of the stream multiplexer over it ([`stream_mux`], frames in [`stream_wire`]) and from then on
//!   lives as long as that socket. `tunnel.grant` lets the attachment reach a private preview host, and every stream
//!   and legacy `tunnel.open` goes through the attachment's egress policy ([`egress`]).
//!
//! `proxy.ts` is the desktop's own HTTP/CONNECT listener in front of the tunnels; the server never loads it.

pub mod egress;
pub mod files;
pub mod gateway;
pub mod machine;
pub mod preview;
pub mod schema;
pub mod stream_mux;
pub mod stream_wire;
pub mod tools;
pub mod tunnel;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use base64::Engine;
use oc_schema::types::{Effect, LocationRef, PermissionRule};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::bus::Bus;
use crate::session::Sessions;
use machine::{ConnectionState, Effect as MachineEffect, Event, Failure, Outcome, SyncResult};

pub const PLUGIN_ID: &str = "opencode.browser";
pub const RPC_ID: &str = "experimental.browser";
/// The control event's bus type (`rpc.<id>.<event>`).
pub const CONTROL: &str = "rpc.experimental.browser.control";
pub const MAX_FILE_BYTES: usize = 5 * 1024 * 1024;
pub const TUNNEL_CHUNK_BYTES: usize = 64 * 1024;
const VERSION: u64 = 4;
/// How long a browser request waits for the desktop's result.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The generated schemas: every operation's definition and every RPC method's input.
pub(crate) static SCHEMAS: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("../../../../assets/browser/schemas.json")).expect("browser schemas parse"));

/// The JSON Schema document (definitions under `$defs`) of an RPC method's input, for the server's
/// Effect-compatible input check (`oc_server::validate::schema_issue`).
pub fn input_schema(method: &str) -> Option<&'static Value> {
    SCHEMAS["rpc"].get(method)
}

/// A failed RPC call: the failure `type`, its message and the declared error's data.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcFailure {
    pub kind: String,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcFailure {
    fn system(kind: &str, message: impl Into<String>) -> Self {
        RpcFailure { kind: kind.into(), message: message.into(), data: None }
    }

    /// `call.error("unavailable", message, {})`.
    fn unavailable(message: impl Into<String>) -> Self {
        RpcFailure { kind: "unavailable".into(), message: message.into(), data: Some(json!({})) }
    }

    fn rpc_unavailable() -> Self {
        Self::system("rpc.unavailable", format!("RPC is unavailable: {RPC_ID}"))
    }
}

/// `Browser.Result`: the desktop's JSON value and its files.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserResult {
    pub value: Value,
    pub files: Vec<files::File>,
}

/// One `attach` call's handle: its tunnels and how it ended. With the stream tunnel on, also its egress policy and
/// the multiplexer of the WebSocket that owns it once upgraded.
struct Handle {
    end: watch::Sender<Option<Outcome>>,
    tunnels: tunnel::Tunnels,
    session: String,
    connection: String,
    attempt: u64,
    /// Chosen once when the attachment starts, so its capabilities, tickets, grants and egress stay coherent.
    stream_enabled: bool,
    /// Set exactly when `stream_enabled`; applies to the WebSocket streams and the legacy tunnels alike.
    policy: Option<Arc<egress::Policy>>,
    stream: Mutex<Option<Arc<stream_mux::ServerMux>>>,
    stream_attached: AtomicBool,
    disposed: AtomicBool,
}

impl Handle {
    fn new(session: &str, connection: &str, attempt: u64, policy: Option<Arc<egress::Policy>>) -> Self {
        Handle {
            end: watch::channel(None).0,
            tunnels: tunnel::Tunnels::with_policy(policy.clone()),
            session: session.to_string(),
            connection: connection.to_string(),
            attempt,
            stream_enabled: policy.is_some(),
            policy,
            stream: Mutex::new(None),
            stream_attached: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
        }
    }

    fn finish(&self, outcome: Outcome) {
        self.disposed.store(true, Ordering::SeqCst);
        let (code, reason) = match outcome {
            Outcome::Replaced => (gateway::CLOSE_ATTACHMENT_REPLACED, "replaced"),
            _ => (gateway::CLOSE_ATTACHMENT_CLOSED, "closed"),
        };
        if let Some(stream) = self.stream.lock().take() {
            stream.close(code, reason);
        }
        self.tunnels.dispose();
        self.end.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(outcome);
            true
        });
    }

    async fn ended(&self) -> Outcome {
        let mut rx = self.end.subscribe();
        loop {
            if let Some(outcome) = *rx.borrow_and_update() {
                return outcome;
            }
            if rx.changed().await.is_err() {
                return Outcome::Closed;
            }
        }
    }
}

/// The plugin instance of one location (`BrowserConnection.make`): the machine's state, the handles of its
/// `attach` calls by attempt and the waiting requests.
struct Instance {
    key: String,
    location: LocationRef,
    /// The location's RPC service closed (`Rpc.close`): every call fails `rpc.unavailable`.
    closed: CancellationToken,
    /// The machine; effects run while it is held, so controls reach the bus in transition order.
    machine: Mutex<ConnectionState>,
    attachments: Mutex<HashMap<u64, Arc<Handle>>>,
    requests: Mutex<HashMap<String, oneshot::Sender<Result<BrowserResult, Failure>>>>,
}

/// Whether `browser_stream_tunnel` is on at a location (by its key).
pub type StreamFlagFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The rules that decide a browser call (`rulesFor`): the agent's rules from config and its definition, then the
/// session's own without the attachment's grant. `None` when the session does not exist.
pub type RulesFn = Arc<dyn Fn(&str, Option<&str>) -> Option<Vec<PermissionRule>> + Send + Sync>;

/// The browser attachments of every location.
pub struct Browsers {
    bus: Bus,
    sessions: Sessions,
    instances: Mutex<HashMap<String, Arc<Instance>>>,
    timeout: Mutex<Duration>,
    watching: std::sync::Once,
    /// The server's cache directory, under which each session's exports live.
    cache: std::path::PathBuf,
    rules: std::sync::OnceLock<RulesFn>,
    /// The stream tunnel's tickets, reserved ports, pins and limits (one per process).
    gateway: Arc<gateway::Gateway>,
    stream_flag: std::sync::OnceLock<StreamFlagFn>,
    me: Weak<Browsers>,
}

impl Browsers {
    pub fn new(bus: Bus, version: &str, cache: std::path::PathBuf) -> Arc<Browsers> {
        Arc::new_cyclic(|me| Browsers {
            sessions: Sessions::new(bus.clone(), version.to_string()),
            bus,
            instances: Mutex::new(HashMap::new()),
            timeout: Mutex::new(REQUEST_TIMEOUT),
            watching: std::sync::Once::new(),
            cache,
            rules: std::sync::OnceLock::new(),
            gateway: gateway::Gateway::new(),
            stream_flag: std::sync::OnceLock::new(),
            me: me.clone(),
        })
    }

    /// Installs how `browser_stream_tunnel` is read at a location. Without it the stream tunnel stays off.
    pub fn set_stream_flag(&self, flag: StreamFlagFn) {
        let _ = self.stream_flag.set(flag);
    }

    /// The stream tunnel's gateway: the server consumes tickets and reserves its own ports through it.
    pub fn gateway(&self) -> &Arc<gateway::Gateway> {
        &self.gateway
    }

    fn stream_enabled(&self, key: &str) -> bool {
        self.stream_flag.get().is_some_and(|flag| flag(key))
    }

    /// Installs how the rules of a browser call are read (the app's agents and sessions).
    pub fn set_rules(&self, rules: RulesFn) {
        let _ = self.rules.set(rules);
    }

    /// `refuse`: fails a call that config, the agent's definition or the session's own rules deny. It reads rules only
    /// and never prompts, so it runs before the tool reads a file, looks up a tab or says whether a desktop is
    /// attached: a denied call reveals nothing but the denial.
    pub(crate) fn refuse(&self, ctx: &oc_tools::ToolContext, operations: &[&str]) -> Result<(), oc_tools::ToolError> {
        let Some(rules) = self.rules.get() else { return Ok(()) };
        let Some(rules) = rules(&ctx.session_id, Some(&ctx.agent)) else {
            return Err(oc_tools::ToolError::new(format!("Session not found: {}", ctx.session_id)));
        };
        match denial(&rules, operations) {
            Some(message) => Err(oc_tools::ToolError::new(message)),
            None => Ok(()),
        }
    }

    /// `authorize`: the permission check for one call, with its operations as the resources, once a desktop is
    /// attached. `Ok(Err(message))` when none is: the call is not asserted then.
    pub(crate) async fn authorize(
        &self,
        key: &str,
        ctx: &oc_tools::ToolContext,
        resources: Vec<String>,
    ) -> Result<Result<(), String>, oc_tools::ToolError> {
        let instance = self.instances.lock().get(key).cloned();
        let selected = match &instance {
            Some(instance) => machine::select_connection(&instance.machine.lock(), &ctx.session_id),
            None => machine::select_connection(&ConnectionState::default(), &ctx.session_id),
        };
        if let Err(message) = selected {
            return Ok(Err(message));
        }
        let request = ctx.permission("browser", resources, None, None);
        ctx.host.ask_permission(request).await.map_err(files::permission_error)?;
        Ok(Ok(()))
    }

    /// The `browser` permission's evaluation hook: over an attachment's grant, which core resolves to allow, the
    /// rules from config, the agent's definition and the session itself refuse a call one of them denies. An ask rule
    /// is not applied in an attached session, and no matching rule leaves the call allowed.
    pub fn evaluate(&self, event: &mut Value) {
        if event.get("action").and_then(Value::as_str) != Some("browser") || event.get("effect").and_then(Value::as_str) == Some("deny") {
            return;
        }
        let session = event.get("sessionID").and_then(Value::as_str).unwrap_or_default().to_string();
        let agent = event.get("agent").and_then(Value::as_str).map(String::from);
        let rules = self.rules.get().and_then(|rules| rules(&session, agent.as_deref()));
        if rules.is_none() {
            tracing::warn!(session, "Browser permission evaluation failed");
        }
        apply_rules(event, rules);
    }

    /// The plugin's storage key for `key` (`plugin:<hex of the plugin ID>:<key>`).
    fn storage_key(key: &str) -> String {
        static NAMESPACE: LazyLock<String> = LazyLock::new(|| {
            let hex: String = PLUGIN_ID.encode_utf16().map(|unit| format!("{unit:04x}")).collect();
            format!("plugin:{hex}:")
        });
        format!("{}{key}", *NAMESPACE)
    }

    /// `reconcileStaleGrants`: a crash or SIGKILL skips the revokes, so a session keeps its grant with no attachment
    /// behind it. Revokes the grants this location's servers recorded, except those of a process that still runs:
    /// several servers can share one database, and another one's attachment may be live.
    pub fn reconcile_stale_grants(self: &Arc<Self>, location: &LocationRef) {
        self.watching.call_once(|| self.watch_sessions());
        let db = self.bus.db();
        let prefix = Self::storage_key(GRANT_PREFIX);
        let mut after: Option<String> = None;
        loop {
            let Ok((entries, next)) = db.kv_scan(&prefix, after.as_deref(), None) else { return };
            for (key, value) in entries {
                let Some(owner) = GrantOwner::decode(&value) else { continue };
                if owner.directory != location.directory || owner.workspace_id != location.workspace_id || owner.running() {
                    continue;
                }
                let session = &key[prefix.len()..];
                let _ = write_permissions(&self.sessions, session, false);
                let _ = db.kv_remove(&key);
            }
            match next {
                Some(next) => after = Some(next),
                None => return,
            }
        }
    }

    /// The `session.prompt` hook: a child session copies its parent's permissions, browser grant included, but not the
    /// attachment. The grant is revoked while the child's prompt is admitted, so no step of the child lists browser
    /// tools. The machine's lock keeps an attachment of the child's own from starting meanwhile; one that already
    /// exists keeps its grant.
    pub fn prompted(&self, session_id: &str) {
        let Ok(session) = self.sessions.get(session_id) else { return };
        if session.parent_id.is_none() || !session.permissions.as_deref().unwrap_or(&[]).iter().any(machine::is_grant) {
            return;
        }
        let key = crate::location::canonical_directory(&session.location.directory);
        let instance = self.instances.lock().get(&key).cloned();
        let revoke = || {
            if let Err(error) = write_permissions(&self.sessions, session_id, false) {
                tracing::warn!(error, "Browser permission revoke failed");
            }
        };
        match instance {
            Some(instance) => {
                let state = instance.machine.lock();
                if !machine::has_session(&state, session_id) {
                    revoke();
                }
            }
            None => revoke(),
        }
    }

    /// Overrides the 60-second request timeout (tests).
    pub fn set_timeout(&self, timeout: Duration) {
        *self.timeout.lock() = timeout;
    }

    /// `session.deleted` / `session.moved` end the session's attachment.
    fn watch_sessions(self: &Arc<Self>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let mut rx = self.bus.subscribe();
        let me = Arc::downgrade(self);
        handle.spawn(async move {
            loop {
                let event = match rx.recv().await {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                };
                if event.kind != "session.deleted" && event.kind != "session.moved" {
                    continue;
                }
                let Some(me) = me.upgrade() else { return };
                let Some(session) = event.data.get("sessionID").and_then(Value::as_str) else { continue };
                let instances: Vec<Arc<Instance>> = me.instances.lock().values().cloned().collect();
                for instance in &instances {
                    let session = session.to_string();
                    let event =
                        if event.kind == "session.deleted" { Event::SessionDeleted { session } } else { Event::SessionMoved { session } };
                    me.dispatch(instance, event);
                }
                // A deleted session's grant went with it, and no revoke will forget its owner record.
                if event.kind == "session.deleted" {
                    let _ = me.bus.db().kv_remove(&Self::storage_key(&format!("{GRANT_PREFIX}{session}")));
                    let exports = files::export_root(&me.cache, session);
                    if let Err(error) = std::fs::remove_dir_all(&exports)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        tracing::warn!(%error, "Could not remove deleted session's browser exports");
                    }
                }
            }
        });
    }

    fn instance(self: &Arc<Self>, key: &str, location: &LocationRef) -> Arc<Instance> {
        self.watching.call_once(|| self.watch_sessions());
        self.instances
            .lock()
            .entry(key.to_string())
            .or_insert_with(|| {
                Arc::new(Instance {
                    key: key.to_string(),
                    location: location.clone(),
                    closed: CancellationToken::new(),
                    machine: Mutex::new(ConnectionState::default()),
                    attachments: Mutex::new(HashMap::new()),
                    requests: Mutex::new(HashMap::new()),
                })
            })
            .clone()
    }

    /// The location's RPC service closed (eviction, shutdown): pending calls fail with `rpc.unavailable`, the
    /// plugin is disposed (its attachments close and revoke their rules) and a later call starts a fresh instance.
    pub fn close_location(self: &Arc<Self>, key: &str) {
        let Some(instance) = self.instances.lock().remove(key) else { return };
        instance.closed.cancel();
        self.dispatch(&instance, Event::Disposed);
    }

    /// The plugin restarted or was disabled at the location (its scope closed): every attachment ends with
    /// `closed` and revokes its rules, and the next call reaches a fresh instance.
    pub fn restart(self: &Arc<Self>, key: &str) {
        let Some(instance) = self.instances.lock().remove(key) else { return };
        self.dispatch(&instance, Event::Disposed);
    }

    /// Whether a session at the location has a desktop attached.
    pub fn attached(&self, key: &str, session_id: &str) -> bool {
        self.instances
            .lock()
            .get(key)
            .is_some_and(|i| matches!(i.machine.lock().sessions.get(session_id), Some(machine::SessionState::Attached { .. })))
    }

    /// Feeds one event to the instance's machine and performs its effects.
    fn dispatch(self: &Arc<Self>, instance: &Arc<Instance>, event: Event) {
        let mut state = instance.machine.lock();
        self.step(instance, &mut state, event);
    }

    fn step(self: &Arc<Self>, instance: &Arc<Instance>, state: &mut ConnectionState, event: Event) {
        // Whether a tool call waiting on a request was woken: it resumes before the forked sync runs.
        let mut woken = false;
        for effect in machine::transition(state, event) {
            match effect {
                MachineEffect::SyncPermissions { session, attempt, allow } => {
                    self.sync_permissions(instance, session, attempt, allow, woken)
                }
                MachineEffect::CloseAttachment { attempt, outcome } => {
                    let handle = instance.attachments.lock().remove(&attempt);
                    if let Some(handle) = handle {
                        handle.disposed.store(true, Ordering::SeqCst);
                        if handle.stream_enabled {
                            self.gateway.revoke_attachment(&handle.session, &handle.connection, handle.attempt);
                        }
                        handle.finish(outcome);
                    }
                }
                MachineEffect::EmitControl(mut control) => {
                    // An attachment with the stream tunnel offers it in its `attached` control.
                    if control["type"] == "attached" {
                        let streaming = instance.attachments.lock().values().any(|h| {
                            !h.disposed.load(Ordering::SeqCst) && control["connectionID"] == h.connection.as_str() && h.stream_enabled
                        });
                        if streaming && let Some(map) = control.as_object_mut() {
                            map.insert("capabilities".into(), json!([gateway::STREAM_CAPABILITY]));
                        }
                    }
                    self.bus.publish(CONTROL, control, Some(instance.location.clone()));
                }
                MachineEffect::SettleRequest { request, settlement } => {
                    let sender = instance.requests.lock().remove(&request);
                    if let Some(sender) = sender {
                        woken |= sender.send(settlement).is_ok();
                    }
                }
                MachineEffect::Warn { message, error } => tracing::warn!(error = error.unwrap_or_default(), "{message}"),
                MachineEffect::NotifyDrained => {}
            }
        }
    }

    /// `syncPermissions`: reads the session and, when its browser rules differ, replaces them; the outcome goes back
    /// to the machine. Runs in the background, like upstream's fork into the plugin's `work` scope.
    ///
    /// A forked fiber runs once the running ones yield. When the same transition woke a tool call that waited on a
    /// request (`woken`), that call's fiber goes first and carries the session's drain on without yielding until it
    /// waits for the provider again: the sync then runs only once the session's next step sent its request (its
    /// context already read), or once its execution ended.
    fn sync_permissions(self: &Arc<Self>, instance: &Arc<Instance>, session: String, attempt: u64, allow: bool, woken: bool) {
        let gate = woken.then(|| crate::yields::Yield::register(&self.bus, &session));
        let (me, instance) = (self.clone(), instance.clone());
        let sync = {
            let (sessions, session, db) = (self.sessions.clone(), session.clone(), self.bus.db().clone());
            let owner = GrantOwner::current(&instance.location).encode();
            // The owner is recorded before the grant and forgotten after the revoke, so a stored grant always has one.
            move || -> Result<(), String> {
                let key = Self::storage_key(&format!("{GRANT_PREFIX}{session}"));
                if allow {
                    db.kv_set(&key, &owner).map_err(|e| e.to_string())?;
                    write_permissions(&sessions, &session, true)
                } else {
                    write_permissions(&sessions, &session, false)?;
                    db.kv_remove(&key).map_err(|e| e.to_string())
                }
            }
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            std::thread::spawn(move || {
                let result = match sync() {
                    Ok(()) => SyncResult::Synced,
                    Err(error) => SyncResult::Failed(error),
                };
                me.dispatch(&instance, Event::Permissions { session, attempt, result });
            });
            return;
        };
        runtime.spawn(async move {
            if let Some(gate) = gate {
                gate.wait().await;
            }
            let result = match tokio::time::timeout(machine::PERMISSION_SYNC_TIMEOUT, tokio::task::spawn_blocking(sync)).await {
                Ok(Ok(Ok(()))) => SyncResult::Synced,
                Ok(Ok(Err(error))) => SyncResult::Failed(error),
                Ok(Err(error)) => SyncResult::Failed(error.to_string()),
                Err(_) => SyncResult::TimedOut,
            };
            me.dispatch(&instance, Event::Permissions { session, attempt, result });
        });
    }

    /// `Rpc.call("experimental.browser", method, input)` at a location (`key` is its canonical
    /// directory). Answers `Value::Null` for `void` outputs. `check` validates the input and returns the
    /// first issue (the HTTP route passes the server's Effect-compatible checker); without one the input is
    /// checked with the tool validator, whose messages differ for some unions.
    pub async fn call(
        self: &Arc<Self>,
        key: &str,
        location: &LocationRef,
        method: &str,
        input: Value,
        check: Option<&(dyn Fn(&Value, &Value) -> Option<String> + Sync)>,
    ) -> Result<Value, RpcFailure> {
        let Some(schema) = input_schema(method) else {
            return Err(RpcFailure::system("rpc.method_not_found", format!("Unknown RPC method: {RPC_ID}.{method}")));
        };
        let issue = match check {
            Some(check) => check(schema, &input),
            None => input_issue(schema, &input),
        };
        if let Some(message) = issue {
            return Err(RpcFailure::system("rpc.invalid_input", message));
        }
        let input = schema::js_numbers(input);
        let instance = self.instance(key, location);
        let closed = instance.closed.clone();
        let handler = self.handle(&instance, method, &input);
        // A long-lived call releases its location when the routing cache invalidates it.
        tokio::select! {
            biased;
            _ = closed.cancelled() => Err(RpcFailure::rpc_unavailable()),
            result = handler => result,
        }
    }

    async fn handle(self: &Arc<Self>, instance: &Arc<Instance>, method: &str, input: &Value) -> Result<Value, RpcFailure> {
        let session = input["sessionID"].as_str().unwrap_or_default().to_string();
        let connection = input["connectionID"].as_str().unwrap_or_default().to_string();
        match method {
            "attach" => self.attach(instance, &session, &connection).await,
            "state" => {
                let state = schema::decode(&SCHEMAS["rpc"]["state"]["$defs"]["Browser.State"], &input["state"])
                    .unwrap_or(json!({ "tabs": [], "focusedTabID": null }));
                let mut machine = instance.machine.lock();
                if !machine::is_attached_connection(&machine, &session, &connection) {
                    return Err(RpcFailure::unavailable("Browser is unavailable."));
                }
                self.step(instance, &mut machine, Event::StateUpdated { session, connection, state });
                Ok(Value::Null)
            }
            "command" => {
                let request = input["requestID"].as_str().unwrap_or_default();
                machine::select_pending_command(&instance.machine.lock(), &session, &connection, request)
                    .ok_or_else(|| RpcFailure::unavailable("Browser request is no longer available."))
            }
            "result" => {
                let request = input["requestID"].as_str().unwrap_or_default().to_string();
                let outcome = &input["outcome"];
                // The outcome decodes with the input, before the handler runs.
                let outcome = if outcome["type"] == "failure" {
                    let code = outcome["code"].as_str().unwrap_or_default();
                    // The code stays readable apart from the message, so the server acts on it without parsing text.
                    Err(Failure {
                        message: format!("[browser.{code}] {}", outcome["message"].as_str().unwrap_or_default()),
                        code: Some(code.to_string()),
                    })
                } else {
                    Ok(decode_result(&outcome["result"]).map_err(|m| RpcFailure::system("rpc.invalid_input", m))?)
                };
                let mut machine = instance.machine.lock();
                if !machine::is_attached_connection(&machine, &session, &connection) {
                    return Err(RpcFailure::unavailable("Browser is unavailable."));
                }
                self.step(instance, &mut machine, Event::RequestSettled { session, connection, request, outcome });
                Ok(Value::Null)
            }
            // The binary stream tunnel's ticket and egress grant. Streaming is chosen when an attachment starts, and only
            // with `browser_stream_tunnel`, which a release build leaves off: then, past the live-attachment check, both
            // answer that the tunnel is disabled, and the legacy per-chunk tunnel below stays as it was.
            "tunnel.ticket" => {
                let handle = machine::select_attachment(&instance.machine.lock(), &session, &connection)
                    .and_then(|attempt| instance.attachments.lock().get(&attempt).cloned())
                    .ok_or_else(|| RpcFailure::unavailable("Browser attachment is unavailable; its network connections were closed."))?;
                let Some(policy) = handle.policy.clone().filter(|_| handle.stream_enabled) else {
                    return Err(RpcFailure::unavailable("Browser stream tunnel is disabled."));
                };
                let binding = gateway::TicketBinding {
                    location: instance.location.clone(),
                    session: session.clone(),
                    connection: connection.clone(),
                    generation: handle.attempt,
                    protocol: input["protocol"].as_u64().unwrap_or(1) as u32,
                    on_upgrade: self.on_upgrade(instance, &handle, policy),
                };
                // Upstream's host turns a failed issue into a defect.
                let issued = self.gateway.issue(binding).map_err(|message| RpcFailure::system("rpc.internal", message))?;
                Ok(json!({ "ticket": issued.ticket, "expiresIn": issued.expires_in, "protocol": 1, "path": issued.path }))
            }
            "tunnel.grant" => {
                let handle = machine::select_attachment(&instance.machine.lock(), &session, &connection)
                    .and_then(|attempt| instance.attachments.lock().get(&attempt).cloned())
                    .ok_or_else(|| RpcFailure::unavailable("Browser attachment is unavailable; its network connections were closed."))?;
                let Some(policy) = handle.policy.as_ref().filter(|_| handle.stream_enabled) else {
                    return Err(RpcFailure::unavailable("Browser stream tunnel is disabled."));
                };
                let host = input["target"]["host"].as_str().unwrap_or_default();
                let port = input["target"]["port"].as_i64().unwrap_or(0);
                let ports: Vec<i64> =
                    input["ports"].as_array().map(|ports| ports.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
                policy.grant(host, port, &ports).map_err(|error| RpcFailure::unavailable(error.message()))?;
                Ok(Value::Null)
            }
            "tunnel.open" | "tunnel.read" | "tunnel.write" | "tunnel.close" => {
                let handle = machine::select_attachment(&instance.machine.lock(), &session, &connection)
                    .and_then(|attempt| instance.attachments.lock().get(&attempt).cloned())
                    .ok_or_else(|| RpcFailure::unavailable("Browser attachment is unavailable; its network connections were closed."))?;
                let tunnel = input["tunnelID"].as_str().unwrap_or_default();
                let outcome =
                    match method {
                        "tunnel.open" => {
                            let host = input["target"]["host"].as_str().unwrap_or_default();
                            let port = input["target"]["port"].as_u64().unwrap_or(0) as u16;
                            handle.tunnels.open(host, port).await.map(Value::String)
                        }
                        "tunnel.read" => handle.tunnels.read(tunnel).await.map(
                            |chunk| json!({ "data": base64::engine::general_purpose::STANDARD.encode(&chunk.data), "eof": chunk.eof }),
                        ),
                        "tunnel.write" => {
                            let data = base64::engine::general_purpose::STANDARD
                                .decode(input["data"].as_str().unwrap_or_default())
                                .unwrap_or_default();
                            let end = input["end"].as_bool().unwrap_or(false);
                            handle.tunnels.write(tunnel, &data, end).await.map(|_| Value::Null)
                        }
                        _ => {
                            handle.tunnels.close(tunnel);
                            Ok(Value::Null)
                        }
                    };
                outcome.map_err(RpcFailure::unavailable)
            }
            _ => Err(RpcFailure::system("rpc.method_not_found", format!("Unknown RPC method: {RPC_ID}.{method}"))),
        }
    }

    /// What a consumed ticket runs once its WebSocket is upgraded: the attachment takes the socket, closing any
    /// stream it had, and from then on lives as long as the socket (the `attach` request may end meanwhile). An
    /// attachment that ended or was replaced closes the socket at once.
    fn on_upgrade(self: &Arc<Self>, instance: &Arc<Instance>, handle: &Arc<Handle>, policy: Arc<egress::Policy>) -> gateway::OnUpgrade {
        let (me, instance, handle) = (self.me.clone(), instance.clone(), handle.clone());
        let limits = self.gateway.limits();
        Box::new(move |socket: stream_mux::Socket| {
            Box::pin(async move {
                let current = instance.attachments.lock().get(&handle.attempt).is_some_and(|h| Arc::ptr_eq(h, &handle));
                if handle.disposed.load(Ordering::SeqCst) || !current {
                    socket.io.close(gateway::CLOSE_ATTACHMENT_CLOSED, "attachment closed");
                    return;
                }
                let options = stream_mux::MuxOptions { global_limits: Some(limits), ..Default::default() };
                let mux = stream_mux::ServerMux::start(socket, policy, options);
                let previous = handle.stream.lock().replace(mux.clone());
                handle.stream_attached.store(true, Ordering::SeqCst);
                if let Some(previous) = previous {
                    previous.close(gateway::CLOSE_ATTACHMENT_CLOSED, "superseded");
                }
                mux.closed().await;
                let none = {
                    let mut stream = handle.stream.lock();
                    if stream.as_ref().is_some_and(|s| Arc::ptr_eq(s, &mux)) {
                        *stream = None;
                    }
                    stream.is_none()
                };
                // The socket owned the attachment's life: with no stream taking over, its close detaches it.
                if !handle.disposed.load(Ordering::SeqCst)
                    && none
                    && let Some(me) = me.upgrade()
                {
                    me.dispatch(&instance, Event::AttachClosed { session: handle.session.clone(), attempt: handle.attempt });
                }
            })
        })
    }

    /// `attach`: registers the desktop's attempt and waits for its end. The machine grants the browser to the
    /// session and announces `attached` once that write settled.
    async fn attach(self: &Arc<Self>, instance: &Arc<Instance>, session_id: &str, connection: &str) -> Result<Value, RpcFailure> {
        let session = self.sessions.get(session_id).map_err(|_| RpcFailure::unavailable("Session not found."))?;
        if crate::location::canonical_directory(&session.location.directory) != instance.key {
            return Err(RpcFailure::unavailable("Session belongs to another location."));
        }
        // Chosen once, so a disabled release keeps the legacy tunnels and a live attachment stays coherent.
        let stream_enabled = self.stream_enabled(&instance.key);
        let (attempt, handle) = {
            let mut machine = instance.machine.lock();
            if machine.disposed {
                return Err(RpcFailure::unavailable("Browser is unavailable."));
            }
            let attempt = machine.next_attempt;
            let policy = stream_enabled.then(|| {
                egress::Policy::new(egress::PolicyOptions {
                    reserved_local_ports: Some(self.gateway.reserved_local_ports()),
                    pin_store: Some(self.gateway.pin_store()),
                    ..Default::default()
                })
            });
            let handle = Arc::new(Handle::new(session_id, connection, attempt, policy));
            instance.attachments.lock().insert(attempt, handle.clone());
            let event = Event::AttachStarted { session: session_id.to_string(), attempt, connection: connection.to_string() };
            self.step(instance, &mut machine, event);
            (attempt, handle)
        };
        // However the call ends (the desktop went away, or the attachment closed), the machine hears of it.
        let _release =
            AttachRelease { browsers: self.clone(), instance: instance.clone(), session: session_id.to_string(), attempt, handle: handle.clone() };
        match handle.ended().await {
            Outcome::Closed => Ok(json!("closed")),
            Outcome::Replaced => Ok(json!("replaced")),
            Outcome::Unavailable => Err(RpcFailure::unavailable("Browser permissions could not be granted.")),
        }
    }

    /// `connection.target(sessionID, action)`: the session's attachment and the action's tab.
    pub(crate) fn target(&self, key: &str, session_id: &str, action: &Value) -> Result<Target, oc_tools::ToolError> {
        let instance = self.instances.lock().get(key).cloned();
        let selected = match &instance {
            Some(instance) => machine::select_target(&instance.machine.lock(), session_id, action),
            None => machine::select_target(&ConnectionState::default(), session_id, action),
        };
        let (connection, tab) = selected.map_err(oc_tools::ToolError::new)?;
        let instance = instance.expect("an attached session has an instance");
        Ok(Target { instance, session: session_id.to_string(), connection, tab })
    }

    /// `request(...)`: announces the command and waits for the machine to settle it (a result, the attachment's
    /// end, the timeout). Requests go to the attachment the target selected; one that closed meanwhile runs nothing.
    pub(crate) async fn request(
        self: &Arc<Self>,
        target: &Target,
        action: &Value,
        uploads: Vec<files::File>,
    ) -> Result<BrowserResult, oc_tools::ToolError> {
        let request = uuid::Uuid::new_v4().to_string();
        let (tx, mut rx) = oneshot::channel();
        let command = encode_command(action, target.tab.as_ref(), &uploads);
        target.instance.requests.lock().insert(request.clone(), tx);
        // `Effect.onInterrupt` (cancel) and `Effect.ensuring` (forget the request).
        let mut guard = RequestGuard { browsers: self.clone(), target, request: request.clone(), settled: false };
        let ids = |request: &str| (target.session.clone(), target.connection.clone(), request.to_string());
        let (session, connection, id) = ids(&request);
        self.dispatch(&target.instance, Event::RequestStarted { session, connection, request: id, command });
        let timeout = *self.timeout.lock();
        let result = match tokio::time::timeout(timeout, &mut rx).await {
            Ok(result) => result,
            Err(_) => {
                let (session, connection, id) = ids(&request);
                self.dispatch(&target.instance, Event::RequestTimedOut { session, connection, request: id });
                rx.await
            }
        };
        guard.settled = true;
        drop(guard);
        match result {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(Failure { message, code: Some(code) })) => {
                Err(oc_tools::ToolError::new(message).with_metadata(oc_tools::tool::meta(vec![("code", json!(code))])))
            }
            Ok(Err(Failure { message, code: None })) => Err(oc_tools::ToolError::new(message)),
            Err(_) => Err(oc_tools::ToolError::new(machine::disconnected_after_dispatch())),
        }
    }
}

/// The attachment and tab a tool call targets.
pub(crate) struct Target {
    instance: Arc<Instance>,
    session: String,
    connection: String,
    pub(crate) tab: Option<Value>,
}

struct RequestGuard<'a> {
    browsers: Arc<Browsers>,
    target: &'a Target,
    request: String,
    settled: bool,
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            let event = Event::RequestCancelled {
                session: self.target.session.clone(),
                connection: self.target.connection.clone(),
                request: self.request.clone(),
            };
            self.browsers.dispatch(&self.target.instance, event);
        }
        self.target.instance.requests.lock().remove(&self.request);
    }
}

struct AttachRelease {
    browsers: Arc<Browsers>,
    instance: Arc<Instance>,
    session: String,
    attempt: u64,
    handle: Arc<Handle>,
}

impl Drop for AttachRelease {
    fn drop(&mut self) {
        // Once an upgraded WebSocket owns the attachment, the silent `attach` request ending (a reverse proxy's idle
        // timeout, say) leaves it attached.
        let handle = &self.handle;
        if handle.stream_attached.load(Ordering::SeqCst) && !handle.disposed.load(Ordering::SeqCst) && handle.stream.lock().is_some() {
            return;
        }
        let event = Event::AttachClosed { session: self.session.clone(), attempt: self.attempt };
        self.browsers.dispatch(&self.instance, event);
    }
}

/// The browser tools and their skill, which an attachment allows together.
fn access(effect: Effect) -> [PermissionRule; 2] {
    let rule = |action: &str, resource: &str| PermissionRule { action: action.into(), resource: resource.into(), effect: effect.clone() };
    [rule("browser", "*"), rule("skill", "browser")]
}

const GRANT_PREFIX: &str = "grant:";

/// `writePermissions`: the session's rules with or without the attachment's grant.
fn write_permissions(sessions: &Sessions, session: &str, allow: bool) -> Result<(), String> {
    let current = sessions.get(session).map_err(|e| e.to_string())?;
    match machine::reconcile(current.permissions.as_deref().unwrap_or(&[]), allow) {
        Some(permissions) => sessions.set_permissions(session, permissions).map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

/// `rulesFor`: the agent's rules from config and its definition (without the browser denies the plugin appended to
/// every agent after them), then the session's own without the grant. Core denies everything to an agent it cannot
/// resolve, such as a disabled or removed one; so does this.
pub fn configured_rules(agent: Option<&[PermissionRule]>, session: &[PermissionRule]) -> Vec<PermissionRule> {
    let mut rules = match agent {
        Some(rules) => {
            let denies = crate::location::browser_denies();
            if rules.ends_with(&denies) { rules[..rules.len() - denies.len()].to_vec() } else { rules.to_vec() }
        }
        None => crate::permission::missing_agent_permissions(),
    };
    rules.extend(session.iter().filter(|rule| !machine::is_grant(rule)).cloned());
    rules
}

/// `denial`: the refusal for the first operation the rules deny, or `None` when they deny none.
pub fn denial(rules: &[PermissionRule], operations: &[&str]) -> Option<String> {
    let (operation, rule) = operations
        .iter()
        .map(|operation| (*operation, machine::select_browser_rule(rules, operation)))
        .find(|(_, rule)| rule.is_some_and(|rule| rule.effect == Effect::Deny))?;
    let rule = rule?;
    Some(if rule.resource == "*" {
        "[browser.denied] Browser tools are denied for this agent by configuration; no action ran. Do not retry browser tools.".to_string()
    } else if operation == "preview" {
        // No tool has this name any more: it is the permission that covers showing a workspace file.
        "[browser.denied] Showing a workspace file in the browser (permission browser.preview) is denied for this agent by configuration; no action ran. Do not retry it.".to_string()
    } else {
        format!("[browser.denied] browser.{operation} is denied for this agent by configuration; no action ran. Do not retry it.")
    })
}

/// The evaluation hook's decision for a `browser` call the rules allow so far: a deny of one of its operations by
/// `rules` refuses it, and so does a session whose rules could not be read (`None`): the grant must not decide alone.
fn apply_rules(event: &mut Value, rules: Option<Vec<PermissionRule>>) {
    let message = match rules {
        Some(rules) => {
            let resources: Vec<&str> =
                event.get("resources").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            denial(&rules, &resources)
        }
        None => Some("Browser permissions could not be read; no action ran.".to_string()),
    };
    if let Some(message) = message {
        event["effect"] = json!("deny");
        event["message"] = json!(message);
    }
}

/// The server process that wrote a session's grant (`GrantOwner`).
#[derive(Debug, Clone, PartialEq)]
struct GrantOwner {
    host: String,
    pid: u32,
    directory: String,
    workspace_id: Option<String>,
}

impl GrantOwner {
    fn current(location: &LocationRef) -> Self {
        GrantOwner {
            host: hostname(),
            pid: std::process::id(),
            directory: location.directory.clone(),
            workspace_id: location.workspace_id.clone(),
        }
    }

    fn encode(&self) -> Value {
        let mut location = Map::new();
        location.insert("directory".into(), json!(self.directory));
        if let Some(workspace) = &self.workspace_id {
            location.insert("workspaceID".into(), json!(workspace));
        }
        json!({ "host": self.host, "pid": self.pid, "location": location })
    }

    fn decode(value: &Value) -> Option<Self> {
        let pid = value.get("pid")?.as_f64()?;
        let location = value.get("location")?.as_object()?;
        let workspace_id = match location.get("workspaceID") {
            None => None,
            Some(Value::String(workspace)) => Some(workspace.clone()),
            Some(_) => return None,
        };
        Some(GrantOwner {
            host: value.get("host")?.as_str()?.to_string(),
            pid: if pid.fract() == 0.0 && (0.0..=u32::MAX as f64).contains(&pid) { pid as u32 } else { u32::MAX },
            directory: location.get("directory")?.as_str()?.to_string(),
            workspace_id,
        })
    }

    /// A process on another host, such as another container on a shared volume, cannot be checked; its grants count as
    /// live. A reused process ID also counts as live, which only leaves a stale grant in place.
    fn running(&self) -> bool {
        self.host != hostname() || process_running(self.pid)
    }
}

/// `process.kill(pid, 0)` succeeds, or fails only for lack of permission.
fn process_running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else { return false };
        if pid <= 0 {
            return pid == 0;
        }
        // SAFETY: signal 0 checks the process without sending anything.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        // SAFETY: the handle is checked and closed; GetExitCodeProcess writes into a local.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return GetLastError() == ERROR_ACCESS_DENIED;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            ok && code == STILL_ACTIVE as u32
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        true
    }
}

/// Node's `os.hostname()`.
fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: the buffer is valid for its length; gethostname NUL-terminates on success.
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
        String::new()
    }
    #[cfg(not(unix))]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
}

/// The `Browser.Command` the desktop retrieves: the action (`type` first, like its schema), the tab's
/// generation and the upload bytes. Uploads carry the files' names instead of server paths.
fn encode_command(action: &Value, tab: Option<&Value>, uploads: &[files::File]) -> Value {
    let kind = action["type"].as_str().unwrap_or_default();
    let mut encoded = Map::new();
    encoded.insert("type".into(), json!(kind));
    for key in tools::action_keys(kind) {
        if key != "type"
            && let Some(value) = action.get(key)
        {
            encoded.insert(key.to_string(), value.clone());
        }
    }
    if matches!(kind, "files.upload" | "files.drop") {
        encoded.insert("paths".into(), json!(uploads.iter().map(|f| f.name.clone()).collect::<Vec<_>>()));
    }
    let mut command = Map::new();
    command.insert("action".into(), Value::Object(encoded));
    if let Some(generation) = tab.and_then(|t| t.get("generation")) {
        command.insert("generation".into(), generation.clone());
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let files: Vec<Value> =
        uploads.iter().map(|f| json!({ "id": f.id, "name": f.name, "mime": f.mime, "data": engine.encode(&f.data) })).collect();
    command.insert("files".into(), Value::Array(files));
    Value::Object(command)
}

/// Decodes a successful outcome's `Browser.Result` (file bytes from base64).
fn decode_result(result: &Value) -> Result<BrowserResult, String> {
    let engine = base64::engine::general_purpose::STANDARD;
    let mut files = Vec::new();
    for (index, file) in result["files"].as_array().into_iter().flatten().enumerate() {
        let data = engine
            .decode(file["data"].as_str().unwrap_or_default())
            .map_err(|_| format!("Invalid base64 string\n  at [\"outcome\"][\"result\"][\"files\"][{index}][\"data\"]"))?;
        if data.len() > MAX_FILE_BYTES {
            return Err(format!(
                "Expected a value with a length of at most {MAX_FILE_BYTES}\n  at [\"outcome\"][\"result\"][\"files\"][{index}][\"data\"]"
            ));
        }
        files.push(files::File {
            id: file["id"].as_str().unwrap_or_default().into(),
            name: file["name"].as_str().unwrap_or_default().into(),
            mime: file["mime"].as_str().unwrap_or_default().into(),
            data,
        });
    }
    Ok(BrowserResult { value: result["value"].clone(), files })
}

/// The first issue of decoding `input` against an RPC input schema (or an operation's output schema), as
/// Effect's `SchemaError` message reads (`SchemaIssue.makeFormatterDefault`).
pub(crate) fn input_issue(schema: &Value, input: &Value) -> Option<String> {
    let issues = oc_tools::validate::validate(schema, input, oc_tools::validate::Flavor::Effect);
    let issue = issues.first()?;
    let path: String = issue
        .path
        .iter()
        .map(|segment| match segment {
            oc_tools::validate::PathSegment::Key(key) => format!("[{}]", serde_json::to_string(key).unwrap_or_default()),
            oc_tools::validate::PathSegment::Index(index) => format!("[{index}]"),
        })
        .collect();
    Some(if path.is_empty() { issue.message.clone() } else { format!("{}\n  at {path}", issue.message) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(method: &str, input: Value) -> Option<String> {
        input_issue(input_schema(method).unwrap(), &input)
    }

    #[test]
    fn rpc_inputs_fail_like_effect() {
        let tab = "tab_00000000-0000-4000-8000-000000000001";
        assert_eq!(
            issue("attach", json!({"sessionID": "ses_1", "connectionID": "c", "version": 3})).unwrap(),
            "Expected 4\n  at [\"version\"]"
        );
        assert_eq!(
            issue("attach", json!({"sessionID": "nope", "connectionID": "c", "version": 4})).unwrap(),
            "Expected a string starting with \"ses\"\n  at [\"sessionID\"]"
        );
        assert_eq!(
            issue("attach", json!({"sessionID": 1, "connectionID": "c", "version": 4})).unwrap(),
            "Expected Session.ID\n  at [\"sessionID\"]"
        );
        assert_eq!(issue("attach", json!({})).unwrap(), "Missing key\n  at [\"sessionID\"]");
        assert_eq!(issue("attach", Value::Null).unwrap(), "Expected object");
        assert_eq!(
            issue("state", json!({"sessionID": "ses_1", "connectionID": "c", "state": {"tabs": [{"id": "nope"}], "focusedTabID": null}}))
                .unwrap(),
            "Expected a string matching the RegExp ^tab_[a-f0-9-]{36}$\n  at [\"state\"][\"tabs\"][0][\"id\"]"
        );
        assert_eq!(
            issue("tunnel.open", json!({"sessionID": "ses_1", "connectionID": "c", "target": {"host": "127.0.0.1", "port": 0}})).unwrap(),
            "Expected a value between 1 and 65535\n  at [\"target\"][\"port\"]"
        );
        assert_eq!(
            issue("tunnel.open", json!({"sessionID": "ses_1", "connectionID": "c", "target": {"host": "a b", "port": 80}})).unwrap(),
            "Expected a string matching the RegExp ^[a-zA-Z0-9._:%-]+$\n  at [\"target\"][\"host\"]"
        );
        let state = json!({"tabs": [{"id": tab, "url": "about:blank", "title": "", "loading": false, "canGoBack": false, "canGoForward": false, "generation": 0}], "focusedTabID": tab});
        assert_eq!(issue("state", json!({"sessionID": "ses_1", "connectionID": "c", "state": state})), None);
    }

    #[test]
    fn commands_put_the_type_first_and_send_upload_names() {
        let action = json!({"tabID": "tab_x", "ref": "e1", "paths": ["dir/a.txt"], "type": "files.upload", "extra": 1});
        let tab = json!({"generation": 3});
        let upload = files::File { id: "file_1".into(), name: "a.txt".into(), mime: "text/plain".into(), data: b"hi".to_vec() };
        let command = encode_command(&action, Some(&tab), &[upload]);
        assert_eq!(
            serde_json::to_string(&command).unwrap(),
            r#"{"action":{"type":"files.upload","tabID":"tab_x","ref":"e1","paths":["a.txt"]},"generation":3,"files":[{"id":"file_1","name":"a.txt","mime":"text/plain","data":"aGk="}]}"#
        );
        assert_eq!(
            serde_json::to_string(&encode_command(&json!({"type": "tabs.list"}), None, &[])).unwrap(),
            r#"{"action":{"type":"tabs.list"},"files":[]}"#
        );
    }

    /// connection.test.ts "the evaluate hook": the agent's rules from config and its definition, then the session's
    /// own rules without the grant, decide; the grant alone allows. The hook only ever refuses.
    #[test]
    fn the_evaluate_hook_applies_the_configured_rules() {
        let rule = |resource: &str, effect: Effect, action: &str| PermissionRule { action: action.into(), resource: resource.into(), effect };
        let grant = || access(Effect::Allow).to_vec();
        let denies = crate::location::browser_denies().to_vec();
        let agent = |rules: Vec<PermissionRule>| -> Vec<PermissionRule> { rules.into_iter().chain(denies.clone()).collect() };
        type Row = (&'static str, Option<Vec<PermissionRule>>, Vec<PermissionRule>, &'static [&'static str], &'static str, &'static str);
        let rows: Vec<Row> = vec![
            ("no rules", Some(agent(vec![])), vec![], &["tabs.list"], "browser", "allow"),
            ("the whole browser denied", Some(agent(vec![rule("*", Effect::Deny, "browser")])), vec![], &["tabs.list"], "browser", "deny"),
            ("one operation denied, that operation", Some(agent(vec![rule("tabs.open", Effect::Deny, "browser")])), vec![], &["tabs.open"], "browser", "deny"),
            ("one operation denied, another operation", Some(agent(vec![rule("tabs.open", Effect::Deny, "browser")])), vec![], &["tabs.list"], "browser", "allow"),
            ("an operation pattern denied", Some(agent(vec![rule("tabs.*", Effect::Deny, "browser")])), vec![], &["tabs.list"], "browser", "deny"),
            ("every tool denied", Some(agent(vec![rule("*", Effect::Deny, "*")])), vec![], &["tabs.list"], "browser", "deny"),
            (
                "every tool denied, the browser allowed after",
                Some(agent(vec![rule("*", Effect::Deny, "*"), rule("*", Effect::Allow, "browser")])),
                vec![],
                &["tabs.list"],
                "browser",
                "allow",
            ),
            ("an ask rule", Some(agent(vec![rule("*", Effect::Ask, "browser")])), vec![], &["tabs.list"], "browser", "allow"),
            ("a session rule denying the operation", Some(agent(vec![])), vec![rule("tabs.list", Effect::Deny, "browser")], &["tabs.list"], "browser", "deny"),
            ("a session rule denying it before the grant", Some(agent(vec![])), vec![rule("*", Effect::Deny, "browser")], &["tabs.list"], "browser", "deny"),
            ("an agent no config defines", None, vec![], &["tabs.list"], "browser", "deny"),
            ("the file route, preview denied", Some(agent(vec![rule("preview", Effect::Deny, "browser")])), vec![], &["tabs.open", "preview"], "browser", "deny"),
            ("another action, the browser denied", Some(agent(vec![rule("*", Effect::Deny, "browser")])), vec![], &["tabs.list"], "read", "allow"),
        ];
        for (name, agent_rules, session, resources, action, effect) in rows {
            let session: Vec<PermissionRule> = session.into_iter().chain(grant()).collect();
            let rules = configured_rules(agent_rules.as_deref(), &session);
            let mut event = json!({ "sessionID": "ses_a", "agent": "build", "action": action, "resources": resources, "effect": "allow" });
            if action == "browser" {
                apply_rules(&mut event, Some(rules));
            }
            assert_eq!(event["effect"], effect, "{name}");
            if effect == "deny" {
                assert!(event["message"].as_str().unwrap().starts_with("[browser.denied]"), "{name}");
            }
        }
        // Without the rules, the grant must not decide alone.
        let mut event = json!({ "action": "browser", "resources": ["tabs.list"], "effect": "allow" });
        apply_rules(&mut event, None);
        assert_eq!((event["effect"].as_str(), event["message"].as_str()), (Some("deny"), Some("Browser permissions could not be read; no action ran.")));
        // A user rule identical to the plugin's deny stays: only the trailing pair the plugin appended is dropped.
        let user = vec![rule("*", Effect::Deny, "browser")];
        assert_eq!(configured_rules(Some(&user), &[]), user);
    }

    #[test]
    fn grant_owners_round_trip() {
        let owner = GrantOwner { host: "h".into(), pid: 7, directory: "/w".into(), workspace_id: None };
        assert_eq!(owner.encode(), json!({ "host": "h", "pid": 7, "location": { "directory": "/w" } }));
        assert_eq!(GrantOwner::decode(&owner.encode()), Some(owner));
        assert_eq!(GrantOwner::decode(&json!({ "host": "h", "pid": "7", "location": { "directory": "/w" } })), None);
        assert!(GrantOwner { host: "elsewhere".into(), pid: 4_194_305, directory: "/w".into(), workspace_id: None }.running());
        assert!(!GrantOwner { host: hostname(), pid: 4_194_305, directory: "/w".into(), workspace_id: None }.running());
        assert!(GrantOwner { host: hostname(), pid: std::process::id(), directory: "/w".into(), workspace_id: None }.running());
        assert_eq!(Browsers::storage_key("grant:ses_1"), "plugin:006f00700065006e0063006f00640065002e00620072006f0077007300650072:grant:ses_1");
    }
}
