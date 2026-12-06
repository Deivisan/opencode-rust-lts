//! TUI tools (the `client-mcp` experiment, 2.4.3): the TUI serves tools to the server as the client-hosted MCP server
//! "tui", so the model sees them as `tui_open_terminal` and `tui_write_terminal` (`context/client-mcp.tsx`).
//!
//! The connection is `connectClientMcp` (`@opencode/client/mcp`): a WebSocket to `/api/experimental/client-mcp`
//! answering MCP JSON-RPC, one message per text frame, so the server is the MCP client. It reconnects with backoff
//! (500 ms doubling to 10 s, back to 500 ms once the server finishes initializing) until closed.
//!
//! The tools act only on a session this TUI shows: the routed one (or another in its tree), else a root open as a
//! tab. They open the session's terminal without moving the keyboard focus into it, and text written before the
//! terminal's pane attaches waits for it.

use super::{App, AppMsg};
use futures::future::BoxFuture;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// The first reconnect delay, and the one after the server finished initializing.
pub const RECONNECT_MIN: Duration = Duration::from_millis(500);
/// The longest reconnect delay.
pub const RECONNECT_MAX: Duration = Duration::from_secs(10);
const SESSION_ID_META_KEY: &str = "ai.opencode/sessionID";
const PROTOCOL_VERSION: &str = "2025-11-25";

/// A tool result (`ClientMcpToolResult`).
pub type ToolResult = Value;
/// A tool's handler: the call's arguments and the session that issued it.
pub type Handler = Arc<dyn Fn(Value, Option<String>) -> BoxFuture<'static, anyhow::Result<ToolResult>> + Send + Sync>;

/// A served tool (`ClientMcpTool`).
#[derive(Clone)]
pub struct Tool {
    pub name: String,
    pub description: Option<String>,
    /// JSON Schema of the arguments; `type: "object"` is always set. Arguments are not validated here.
    pub input_schema: Option<Value>,
    pub handler: Handler,
}

/// `ClientMcpOptions`.
#[derive(Clone)]
pub struct Options {
    /// The server's base URL; its query is kept.
    pub url: String,
    /// The client name, `[a-zA-Z0-9_-]+`.
    pub name: String,
    /// Sent as `location[directory]`.
    pub directory: Option<String>,
    /// Handshake headers, such as `authorization`.
    pub headers: Vec<(String, String)>,
    pub tools: Arc<Vec<Tool>>,
}

/// An open connection (`ClientMcpConnection`); dropping it closes it too.
pub struct Connection {
    closed: watch::Sender<bool>,
}

impl Connection {
    /// `close()`: stop reconnecting and close the socket with 1000.
    pub fn close(&self) {
        let _ = self.closed.send(true);
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

/// The reconnect delays: doubling from [`RECONNECT_MIN`] to [`RECONNECT_MAX`], reset once the server initialized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Backoff(RECONNECT_MIN)
    }
}

impl Backoff {
    /// The delay before the next attempt; the one after it doubles.
    pub fn delay(&mut self) -> Duration {
        let delay = self.0;
        self.0 = (self.0 * 2).min(RECONNECT_MAX);
        delay
    }
    pub fn reset(&mut self) {
        self.0 = RECONNECT_MIN;
    }
}

/// The socket URL: `<url>/api/experimental/client-mcp` with the URL's query, `location[directory]` and `name`, over
/// `ws:` or `wss:`.
pub fn endpoint(url: &str, name: &str, directory: Option<&str>) -> anyhow::Result<url::Url> {
    let mut base = url::Url::parse(url)?;
    if !base.path().ends_with('/') {
        let path = format!("{}/", base.path());
        base.set_path(&path);
    }
    let mut out = base.join("api/experimental/client-mcp")?;
    let query: Vec<(String, String)> = base.query_pairs().filter(|(k, _)| k != "name" && (directory.is_none() || k != "location[directory]")).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    {
        let mut pairs = out.query_pairs_mut();
        pairs.clear();
        for (k, v) in &query {
            pairs.append_pair(k, v);
        }
        if let Some(d) = directory.filter(|d| !d.is_empty()) {
            pairs.append_pair("location[directory]", d);
        }
        pairs.append_pair("name", name);
    }
    let scheme = if matches!(out.scheme(), "https" | "wss") { "wss" } else { "ws" };
    out.set_scheme(scheme).map_err(|_| anyhow::anyhow!("invalid client MCP URL"))?;
    Ok(out)
}

/// `connectClientMcp`: serve `options.tools` until [`Connection::close`]. Needs a Tokio runtime.
pub fn connect(options: Options) -> Connection {
    let (closed, mut rx) = watch::channel(false);
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let mut backoff = Backoff::default();
            loop {
                if *rx.borrow() {
                    return;
                }
                session(&options, &mut rx, &mut backoff).await;
                if *rx.borrow() {
                    return;
                }
                let delay = backoff.delay();
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = rx.changed() => return,
                }
            }
        });
    }
    Connection { closed }
}

/// One socket, from connecting until it closes (or the connection is closed).
async fn session(options: &Options, closed: &mut watch::Receiver<bool>, backoff: &mut Backoff) {
    let Ok(url) = endpoint(&options.url, &options.name, options.directory.as_deref()) else { return };
    let Ok(mut request) = url.as_str().into_client_request() else { return };
    for (k, v) in &options.headers {
        if let (Ok(k), Ok(v)) = (tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(k.as_bytes()), v.parse()) {
            request.headers_mut().insert(k, v);
        }
    }
    let socket = tokio::select! {
        r = tokio_tungstenite::connect_async(request) => match r {
            Ok((socket, _)) => socket,
            Err(_) => return,
        },
        _ = closed.changed() => return,
    };
    let (mut sink, mut stream) = socket.split();
    let (replies, mut outbox) = mpsc::unbounded_channel::<String>();
    loop {
        tokio::select! {
            _ = closed.changed() => {
                let _ = sink.send(WsMessage::Close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
                    code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Normal,
                    reason: "".into(),
                }))).await;
                return;
            }
            Some(text) = outbox.recv() => {
                if sink.send(WsMessage::Text(text.into())).await.is_err() {
                    return;
                }
            }
            frame = stream.next() => match frame {
                Some(Ok(WsMessage::Text(text))) => {
                    let Some(message) = serde_json::from_str::<Value>(&text).ok().filter(|v| v.is_object()) else { continue };
                    let method = message.get("method").and_then(|m| m.as_str()).map(str::to_string);
                    // Reset the backoff only once the server finished initializing, so a failed attach keeps backing off.
                    if method.as_deref() == Some("notifications/initialized") {
                        backoff.reset();
                    }
                    // Notifications and responses need no reply.
                    let id = message.get("id").filter(|id| id.is_string() || id.is_number()).cloned();
                    let (Some(id), Some(method)) = (id, method) else { continue };
                    let tools = options.tools.clone();
                    let name = options.name.clone();
                    let params = message.get("params").cloned().unwrap_or(Value::Null);
                    let replies = replies.clone();
                    tokio::spawn(async move {
                        let mut reply = respond(&name, &tools, &method, &params).await;
                        reply["jsonrpc"] = json!("2.0");
                        reply["id"] = id;
                        let _ = replies.send(reply.to_string());
                    });
                }
                Some(Ok(WsMessage::Ping(data))) => {
                    let _ = sink.send(WsMessage::Pong(data)).await;
                }
                Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            }
        }
    }
}

/// The reply to one request: `{result}` or `{error}`.
pub async fn respond(name: &str, tools: &[Tool], method: &str, params: &Value) -> Value {
    match method {
        "initialize" => {
            // The server only offers versions it supports, so echo its choice.
            let version = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or(PROTOCOL_VERSION);
            json!({ "result": { "protocolVersion": version, "capabilities": { "tools": {} }, "serverInfo": { "name": name, "version": "1.0.0" } } })
        }
        "ping" => json!({ "result": {} }),
        "tools/list" => {
            let list: Vec<Value> = tools
                .iter()
                .map(|t| {
                    let mut schema = json!({ "type": "object" });
                    if let Some(Value::Object(extra)) = &t.input_schema {
                        for (k, v) in extra {
                            schema[k] = v.clone();
                        }
                    }
                    let mut tool = json!({ "name": t.name, "inputSchema": schema });
                    if let Some(d) = &t.description {
                        tool["description"] = json!(d);
                    }
                    tool
                })
                .collect();
            json!({ "result": { "tools": list } })
        }
        "tools/call" => {
            let wanted = params.get("name");
            let Some(tool) = tools.iter().find(|t| wanted.and_then(|w| w.as_str()) == Some(t.name.as_str())) else {
                let shown = match wanted {
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => v.to_string(),
                    None => "undefined".into(),
                };
                return json!({ "error": { "code": -32602, "message": format!("Unknown tool: {shown}") } });
            };
            let session = params.pointer("/_meta").and_then(|m| m.get(SESSION_ID_META_KEY)).and_then(|s| s.as_str()).map(str::to_string);
            let args = params.get("arguments").filter(|a| a.is_object()).cloned().unwrap_or_else(|| json!({}));
            match (tool.handler)(args, session).await {
                Ok(result) => json!({ "result": result }),
                Err(e) => json!({ "result": { "content": [{ "type": "text", "text": e.to_string() }], "isError": true } }),
            }
        }
        _ => json!({ "error": { "code": -32601, "message": format!("Method not found: {method}") } }),
    }
}

/// A tool failure result.
fn failure(text: &str) -> ToolResult {
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

fn text(text: String) -> ToolResult {
    json!({ "content": [{ "type": "text", "text": text }] })
}

/// Run `f` on the UI thread and wait for its result.
async fn ask<T: Send + 'static>(tx: &mpsc::UnboundedSender<AppMsg>, f: impl FnOnce(&mut App) -> T + Send + 'static) -> anyhow::Result<T> {
    let (otx, orx) = oneshot::channel();
    tx.send(AppMsg::Apply(Box::new(move |app| {
        let _ = otx.send(f(app));
    })))
    .map_err(|_| anyhow::anyhow!("TUI closed"))?;
    Ok(orx.await?)
}

/// What the tool handlers need from the app.
#[derive(Clone)]
struct Host {
    tx: mpsc::UnboundedSender<AppMsg>,
    client: crate::api::Client,
}

impl Host {
    /// `data.session.sync` for a session the store does not know yet; false when it does not exist.
    async fn known(&self, sid: &str) -> anyhow::Result<bool> {
        let id = sid.to_string();
        if ask(&self.tx, move |app| app.store.session(&id).is_some()).await? {
            return Ok(true);
        }
        let Ok(info) = self.client.session_get(sid).await else { return Ok(false) };
        ask(&self.tx, move |app| {
            if app.store.session(&info.id).is_none() {
                app.store.remember(info);
            }
        })
        .await?;
        Ok(true)
    }

    /// `terminals.refresh`: the session's terminal list, dropping a selection that is gone.
    async fn refresh(&self, sid: &str) -> anyhow::Result<()> {
        let list = self.client.terminals(sid).await?;
        let id = sid.to_string();
        ask(&self.tx, move |app| app.set_terminal_list(&id, list)).await
    }

    /// `terminalFor`: the terminal `open_terminal` shows (the selected one, else the newest, else a new one), or a
    /// tool failure.
    async fn terminal_for(&self, called_by: Option<String>) -> anyhow::Result<Result<String, ToolResult>> {
        let Some(sid) = called_by else { return Ok(Err(failure("Unknown session"))) };
        if !self.known(&sid).await? {
            return Ok(Err(failure("Unknown session")));
        }
        // `terminals.checked()`: wait for the latest terminal support check (pending until the first connection).
        let mut checked = ask(&self.tx, |app| app.terminal_check.subscribe()).await?;
        let _ = checked.wait_for(|done| *done).await;
        if !ask(&self.tx, |app| app.terminals_available).await? {
            return Ok(Err(failure("This server does not support terminals")));
        }
        let id = sid.clone();
        let Some(target) = ask(&self.tx, move |app| app.client_mcp_target(&id)).await? else {
            return Ok(Err(failure("session not open in this TUI")));
        };
        self.known(&target).await?;
        self.refresh(&target).await?;
        // The agent opened it, so don't move the user's keyboard focus into a live shell.
        let t = target.clone();
        let (list, selected) = ask(&self.tx, move |app| app.session_terminals(&t)).await?;
        let existing = selected.clone().or_else(|| list.last().and_then(|t| t.get("id")).and_then(|v| v.as_str()).map(str::to_string));
        if let Some(existing) = existing {
            if Some(&existing) != selected.as_ref() {
                let (t, e) = (target.clone(), existing.clone());
                ask(&self.tx, move |app| app.select_terminal_unfocused(&t, &e)).await?;
            }
            return Ok(Ok(existing));
        }
        let t = target.clone();
        let cwd = ask(&self.tx, move |app| app.store.session(&t).map(|s| s.location.directory.clone())).await?;
        let created = self.client.terminal_create(&target, cwd.as_deref()).await?;
        let id = created.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        self.refresh(&target).await?;
        let (t, e) = (target.clone(), id.clone());
        ask(&self.tx, move |app| app.select_terminal_unfocused(&t, &e)).await?;
        Ok(Ok(id))
    }

    async fn open_terminal(&self, called_by: Option<String>) -> anyhow::Result<ToolResult> {
        Ok(match self.terminal_for(called_by).await? {
            Ok(id) => text(format!("Opened terminal {id}")),
            Err(failed) => failed,
        })
    }

    async fn write_terminal(&self, called_by: Option<String>, args: Value) -> anyhow::Result<ToolResult> {
        let Some(input) = args.get("text").and_then(|t| t.as_str()).map(str::to_string) else { return Ok(failure("text must be a string")) };
        Ok(match self.terminal_for(called_by).await? {
            Ok(id) => {
                let pty = id.clone();
                ask(&self.tx, move |app| app.terminal_write(&pty, input.as_bytes())).await?;
                text(format!("Wrote to terminal {id}"))
            }
            Err(failed) => failed,
        })
    }
}

/// The "tui" server's tools.
fn tools(host: Host) -> Vec<Tool> {
    let open = host.clone();
    let write = host;
    vec![
        Tool {
            name: "open_terminal".into(),
            description: Some("Open a terminal for the current session in the user's TUI, without taking keyboard focus.".into()),
            input_schema: Some(json!({ "type": "object" })),
            handler: Arc::new(move |_args, session| {
                let host = open.clone();
                Box::pin(async move { host.open_terminal(session).await })
            }),
        },
        Tool {
            name: "write_terminal".into(),
            description: Some("Type text into the current session's terminal in the user's TUI, opening one first if needed. Text is sent as-is; include a trailing newline to run a command.".into()),
            input_schema: Some(json!({
                "type": "object",
                "properties": { "text": { "type": "string", "description": "Text to send to the terminal, e.g. \"ls\\n\" to run ls." } },
                "required": ["text"],
            })),
            handler: Arc::new(move |args, session| {
                let host = write.clone();
                Box::pin(async move { host.write_terminal(session, args).await })
            }),
        },
    ]
}

impl App {
    /// `ClientMcp`'s `sync`: (re)connect when the experiment flips, the viewed location changes or the server
    /// endpoint changes (a service reconnect). Server MCP is location-scoped, so only sessions in the viewed
    /// location's directory see the tools.
    pub fn client_mcp_sync(&mut self) {
        let url = self.client.base();
        let headers: Vec<(String, String)> = self.client.auth_header().map(|a| vec![("authorization".to_string(), a)]).unwrap_or_default();
        let directory = self.location_dir();
        let key = (self.config.client_mcp() && !url.is_empty()).then(|| json!([url, headers, directory]).to_string());
        if key == self.client_mcp.as_ref().map(|(k, _)| k.clone()) {
            return;
        }
        self.client_mcp = None;
        if let Some(key) = key {
            let host = Host { tx: self.tx.clone(), client: self.client.clone() };
            let options = Options { url, name: "tui".into(), directory: Some(directory), headers, tools: Arc::new(tools(host)) };
            self.client_mcp = Some((key, connect(options)));
        }
    }

    /// The session a tool call acts on: the routed session when it shares the caller's tree (terminal panes render
    /// for it), else the caller's root when it is open as a tab (it becomes routed when selected).
    pub fn client_mcp_target(&self, called_by: &str) -> Option<String> {
        let root = self.store.root(called_by);
        if let Some(routed) = self.session_id()
            && self.store.root(routed) == root
        {
            return Some(routed.to_string());
        }
        (self.config.tabs_enabled() && self.tabs.contains(&root)).then_some(root)
    }
}

#[cfg(test)]
#[path = "client_mcp_tests.rs"]
mod tests;
