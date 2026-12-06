//! TUI tools: the client MCP connection (`client/test/mcp.test.ts`) and the tools the TUI serves over it
//! (`tui/test/client-mcp.test.tsx`), against local stand-ins for the server.

use super::*;
use futures::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

type Socket = WebSocketStream<TcpStream>;

/// A connected client MCP socket, seen from the server side.
struct Peer {
    url: String,
    headers: HashMap<String, String>,
    socket: Socket,
    next: u64,
}

impl Peer {
    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.socket.send(WsMessage::Text(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string().into())).await.unwrap();
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), self.socket.next()).await.expect("reply").expect("open").unwrap();
            if let WsMessage::Text(text) = frame {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["id"] == json!(id) {
                    assert_eq!(v["jsonrpc"], "2.0");
                    return v;
                }
            }
        }
    }

    async fn notify(&mut self, method: &str) {
        self.socket.send(WsMessage::Text(json!({ "jsonrpc": "2.0", "method": method }).to_string().into())).await.unwrap();
    }

    async fn initialize(&mut self) {
        let init = self.request("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "fixture", "version": "1.0.0" } })).await;
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init["result"]["serverInfo"]["name"], "tui");
        self.notify("notifications/initialized").await;
    }

    async fn call(&mut self, name: &str, args: Value, session: Option<&str>) -> Value {
        let mut params = json!({ "name": name, "arguments": args });
        if let Some(s) = session {
            params["_meta"] = json!({ "ai.opencode/sessionID": s });
        }
        self.request("tools/call", params).await["result"].clone()
    }
}

/// Accept a client MCP WebSocket, recording its URL and handshake headers.
async fn accept(stream: TcpStream) -> Peer {
    let seen = Arc::new(Mutex::new((String::new(), HashMap::new())));
    let record = seen.clone();
    // The callback's `Result<Response, ErrorResponse>` is tungstenite's.
    #[allow(clippy::result_large_err)]
    let socket = tokio_tungstenite::accept_hdr_async(stream, move |req: &Request, resp: Response| {
        let headers = req.headers().iter().map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or_default().to_string())).collect();
        *record.lock().unwrap() = (req.uri().to_string(), headers);
        Ok(resp)
    })
    .await
    .unwrap();
    let (url, headers) = seen.lock().unwrap().clone();
    Peer { url, headers, socket, next: 0 }
}

/// A server that accepts client MCP sockets and hands each to the test, with the time it connected.
async fn mcp_server() -> (String, mpsc::UnboundedReceiver<(Instant, Peer)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                let at = Instant::now();
                let _ = tx.send((at, accept(stream).await));
            });
        }
    });
    (url, rx)
}

fn tool(name: &str, f: impl Fn(Value, Option<String>) -> anyhow::Result<ToolResult> + Send + Sync + 'static) -> Tool {
    let f = Arc::new(f);
    Tool {
        name: name.into(),
        description: None,
        input_schema: None,
        handler: Arc::new(move |args, session| {
            let f = f.clone();
            Box::pin(async move { f(args, session) })
        }),
    }
}

fn options(url: &str, tools: Vec<Tool>) -> Options {
    Options { url: url.into(), name: "tui".into(), directory: None, headers: vec![], tools: Arc::new(tools) }
}

async fn next_peer(rx: &mut mpsc::UnboundedReceiver<(Instant, Peer)>) -> (Instant, Peer) {
    tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("a connection").unwrap()
}

#[test]
fn builds_the_socket_url() {
    let url = endpoint("http://127.0.0.1:4096?ticket=t1", "tui", Some("/repo")).unwrap();
    assert_eq!(url.as_str(), "ws://127.0.0.1:4096/api/experimental/client-mcp?ticket=t1&location%5Bdirectory%5D=%2Frepo&name=tui");
    let url = endpoint("https://host/base", "tui", None).unwrap();
    assert_eq!(url.as_str(), "wss://host/base/api/experimental/client-mcp?name=tui");
}

/// The reconnect delays: 500 ms doubling to 10 s, back to 500 ms once the server initialized.
#[test]
fn backs_off_from_half_a_second_to_ten() {
    let mut b = Backoff::default();
    let delays: Vec<u64> = (0..7).map(|_| b.delay().as_millis() as u64).collect();
    assert_eq!(delays, [500, 1000, 2000, 4000, 8000, 10000, 10000]);
    b.reset();
    assert_eq!(b.delay(), RECONNECT_MIN);
}

/// `mcp.test.ts` "serves registered tools to the opencode server".
#[tokio::test]
async fn serves_registered_tools_to_the_opencode_server() {
    let (url, mut rx) = mcp_server().await;
    let mut o = options(
        &format!("{url}?ticket=t1"),
        vec![
            Tool { description: Some("Return the calling session".into()), ..tool("whoami", |_, s| Ok(json!({ "content": [{ "type": "text", "text": s.unwrap_or_else(|| "none".into()) }] }))) },
            Tool {
                input_schema: Some(json!({ "properties": { "text": { "type": "string" } }, "required": ["text"] })),
                ..tool("echo", |args, _| Ok(json!({ "content": [{ "type": "text", "text": args["text"].as_str().unwrap_or_default() }] })))
            },
            tool("fail", |_, _| Err(anyhow::anyhow!("boom"))),
        ],
    );
    o.directory = Some("/repo".into());
    o.headers = vec![("authorization".into(), "Basic secret".into())];
    let connection = connect(o);
    let (_, mut peer) = next_peer(&mut rx).await;
    let u = url::Url::parse(&format!("http://x{}", peer.url)).unwrap();
    assert_eq!(u.path(), "/api/experimental/client-mcp");
    let q: HashMap<String, String> = u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    assert_eq!(q["name"], "tui");
    assert_eq!(q["ticket"], "t1");
    assert_eq!(q["location[directory]"], "/repo");
    assert_eq!(peer.headers["authorization"], "Basic secret");

    assert_eq!(peer.request("ping", json!({})).await["result"], json!({}));
    assert_eq!(
        peer.request("tools/list", json!({})).await["result"]["tools"],
        json!([
            { "name": "whoami", "description": "Return the calling session", "inputSchema": { "type": "object" } },
            { "name": "echo", "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"] } },
            { "name": "fail", "inputSchema": { "type": "object" } },
        ])
    );
    assert_eq!(peer.call("whoami", json!({}), Some("ses_1")).await["content"][0]["text"], "ses_1");
    assert_eq!(peer.call("whoami", json!({}), None).await["content"][0]["text"], "none");
    assert_eq!(peer.call("echo", json!({ "text": "hi" }), None).await["content"][0]["text"], "hi");
    let failed = peer.call("fail", json!({}), None).await;
    assert_eq!((failed["content"][0]["text"].as_str(), failed["isError"].as_bool()), (Some("boom"), Some(true)));
    let missing = peer.request("tools/call", json!({ "name": "missing", "arguments": {} })).await;
    assert_eq!(missing["error"], json!({ "code": -32602, "message": "Unknown tool: missing" }));
    assert_eq!(peer.request("resources/list", json!({})).await["error"]["code"], -32601);

    // `close()` closes the socket with 1000.
    connection.close();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), peer.socket.next()).await.unwrap() {
            Some(Ok(WsMessage::Close(Some(frame)))) => {
                assert_eq!(u16::from(frame.code), 1000);
                break;
            }
            Some(Ok(_)) => continue,
            other => panic!("expected a close frame, got {other:?}"),
        }
    }
}

/// `mcp.test.ts` "reconnects after the server drops the socket": once initialized, the next attempt comes after
/// the shortest delay.
#[tokio::test]
async fn reconnects_after_the_server_drops_the_socket() {
    let (url, mut rx) = mcp_server().await;
    let _connection = connect(options(&url, vec![tool("ping", |_, _| Ok(json!({ "content": [{ "type": "text", "text": "pong" }] })))]));
    let (_, mut first) = next_peer(&mut rx).await;
    first.initialize().await;
    assert_eq!(first.request("tools/list", json!({})).await["result"]["tools"].as_array().unwrap().len(), 1);
    let dropped = Instant::now();
    first.socket.close(None).await.unwrap();
    drop(first);
    let (at, mut second) = next_peer(&mut rx).await;
    assert!(at.duration_since(dropped) >= Duration::from_millis(450), "{:?}", at.duration_since(dropped));
    assert_eq!(second.call("ping", json!({}), None).await["content"][0]["text"], "pong");
}

/// `mcp.test.ts` "close cancels a pending reconnect".
#[tokio::test]
async fn close_cancels_a_pending_reconnect() {
    let (url, mut rx) = mcp_server().await;
    let connection = connect(options(&url, vec![]));
    let (_, mut peer) = next_peer(&mut rx).await;
    peer.socket.close(None).await.unwrap();
    while peer.socket.next().await.is_some() {}
    connection.close();
    // No attempt follows, even after the delay it was waiting out.
    assert!(tokio::time::timeout(Duration::from_millis(1500), rx.recv()).await.is_err());
}

/// `mcp.test.ts` "keeps backing off while the opencode server never initializes": the delays between attempts are
/// 500 ms, then 1 s (a frame that is not JSON resets nothing).
#[tokio::test]
async fn waits_longer_after_each_failed_attach() {
    let (url, mut rx) = mcp_server().await;
    let _connection = connect(options(&url, vec![]));
    let mut opened = Vec::new();
    let mut closed = Vec::new();
    for _ in 0..3 {
        let (at, mut peer) = next_peer(&mut rx).await;
        opened.push(at);
        peer.socket.send(WsMessage::Text("not json".into())).await.unwrap();
        peer.socket.close(None).await.unwrap();
        while peer.socket.next().await.is_some() {}
        closed.push(Instant::now());
    }
    let first = opened[1].duration_since(closed[0]);
    let second = opened[2].duration_since(closed[1]);
    assert!(first >= Duration::from_millis(450) && first < Duration::from_millis(950), "{first:?}");
    assert!(second >= Duration::from_millis(950), "{second:?}");
}

// ---- the TUI's tools (`client-mcp.test.tsx`) ----------------------------------------------------------------------

/// What the stand-in server saw.
#[derive(Default)]
struct Seen {
    created: Vec<String>,
    upgrades: usize,
    input: Vec<u8>,
}

fn session_json(id: &str) -> Value {
    json!({ "id": id, "title": format!("Fixture {id}"), "projectID": "project", "location": { "directory": "/work/proj" }, "cost": 0, "time": { "created": 0, "updated": 0 } })
}

fn pty_json() -> Value {
    json!({ "id": "pty_fixture", "sessionID": "ses_mcp_open", "title": "Terminal", "command": "/bin/sh", "args": [], "cwd": "/work/proj", "status": "running", "pid": 1, "foregroundProcess": null, "size": { "cols": 48, "rows": 30 }, "output": { "head": 0, "tail": 0 } })
}

/// Read one HTTP request: (method, path, whether it asks for a WebSocket).
async fn read_head(stream: &mut TcpStream) -> Option<(String, String, bool)> {
    let mut peek = [0u8; 2048];
    let n = stream.peek(&mut peek).await.ok()?;
    let head = String::from_utf8_lossy(&peek[..n]).to_string();
    let first = head.lines().next()?.to_string();
    let mut parts = first.split(' ');
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    Some((method, path, head.to_ascii_lowercase().contains("upgrade: websocket")))
}

/// The opencode server's side for the TUI tools: sessions, terminals, the terminal socket and the client MCP socket.
async fn tui_server(seen: Arc<Mutex<Seen>>) -> (String, mpsc::UnboundedReceiver<Peer>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = seen.clone();
            let tx = tx.clone();
            tokio::spawn(async move {
                let Some((method, path, upgrade)) = read_head(&mut stream).await else { return };
                if upgrade && path.starts_with("/api/experimental/client-mcp") {
                    seen.lock().unwrap().upgrades += 1;
                    let _ = tx.send(accept(stream).await);
                    return;
                }
                if upgrade && path.contains("/connect?") {
                    let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let (mut sink, mut source) = ws.split();
                    let attached = json!({ "type": "attached", "attachmentID": "a", "inputProtocol": 1, "role": "controller", "info": pty_json(), "generation": 1, "replay": {} });
                    sink.send(WsMessage::Text(attached.to_string().into())).await.unwrap();
                    sink.send(WsMessage::Text(r#"{"type":"replay_complete","endOffset":0}"#.into())).await.unwrap();
                    while let Some(Ok(frame)) = source.next().await {
                        // Interaction frames: [kind, cols(u16), rows(u16), ...input]; kind 1 carries input.
                        if let WsMessage::Binary(b) = frame
                            && b.first() == Some(&1)
                        {
                            seen.lock().unwrap().input.extend_from_slice(&b[5..]);
                        }
                    }
                    return;
                }
                let mut buf = vec![0u8; 65536];
                let _ = stream.read(&mut buf).await;
                let (status, body) = if let Some(rest) = path.strip_prefix("/api/experimental/session/") {
                    let sid = rest.trim_end_matches("/terminal").to_string();
                    let mut s = seen.lock().unwrap();
                    if method == "POST" {
                        s.created.push(sid.clone());
                        (200, json!({ "data": pty_json() }))
                    } else if s.created.contains(&sid) {
                        (200, json!({ "data": [pty_json()] }))
                    } else {
                        (200, json!({ "data": [] }))
                    }
                } else if path.ends_with("/snapshot") {
                    (200, json!({ "data": { "info": pty_json(), "text": "Fixture shell", "checkpoint": "" } }))
                } else if path.ends_with("/connect-token") {
                    (200, json!({ "data": { "ticket": "fixture" } }))
                } else if let Some(id) = path.strip_prefix("/api/session/").filter(|id| ["ses_mcp_open", "ses_mcp_other", "ses_mcp_lazy"].contains(id)) {
                    (200, json!({ "data": session_json(id) }))
                } else {
                    (404, json!({ "error": "not found" }))
                };
                let body = body.to_string();
                let resp = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (url, rx)
}

/// Run the app's queued work until `fut` finishes.
async fn drive<T>(app: &mut App, rx: &mut mpsc::UnboundedReceiver<AppMsg>, fut: impl std::future::Future<Output = T>) -> T {
    tokio::pin!(fut);
    loop {
        tokio::select! {
            out = &mut fut => return out,
            Some(msg) = rx.recv() => {
                if let AppMsg::Apply(f) = msg {
                    f(app);
                }
            }
        }
    }
}

/// An app routed to `ses_mcp_open`, with `ses_mcp_other` known but not open, talking to `url`.
fn tui(url: &str, enabled: bool) -> (App, mpsc::UnboundedReceiver<AppMsg>) {
    let mut app = super::super::tests::app_with_opts(json!({ "tabs": { "mode": "off" }, "animations": false, "experimental": { "client-mcp": enabled } }), |o| o.url = url.into());
    let (tx, rx) = mpsc::unbounded_channel();
    app.tx = tx;
    for id in ["ses_mcp_open", "ses_mcp_other"] {
        app.store.remember(serde_json::from_value(session_json(id)).unwrap());
    }
    app.route = super::super::Route::Session("ses_mcp_open".into());
    app.terminals_available = true;
    app.terminal_check.send_replace(true);
    (app, rx)
}

fn content(result: &Value) -> (&str, bool) {
    (result["content"][0]["text"].as_str().unwrap_or_default(), result["isError"].as_bool().unwrap_or(false))
}

/// `client-mcp.test.tsx` "open_terminal opens an unfocused terminal for an open session".
#[tokio::test]
async fn open_terminal_opens_an_unfocused_terminal_for_an_open_session() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (url, mut peers) = tui_server(seen.clone()).await;
    let (mut app, mut rx) = tui(&url, true);
    app.client_mcp_sync();
    let mut peer = drive(&mut app, &mut rx, async { tokio::time::timeout(Duration::from_secs(10), peers.recv()).await.unwrap().unwrap() }).await;
    let u = url::Url::parse(&format!("http://x{}", peer.url)).unwrap();
    let q: HashMap<String, String> = u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    assert_eq!((q["name"].as_str(), q["location[directory]"].as_str()), ("tui", "/work/proj"));
    // Syncing again (a tick, `server.connected`) keeps the one connection.
    app.client_mcp_sync();
    drive(&mut app, &mut rx, peer.initialize()).await;
    assert_eq!(seen.lock().unwrap().upgrades, 1);

    let calls = [(None, "Unknown session", true), (Some("ses_mcp_missing"), "Unknown session", true), (Some("ses_mcp_other"), "session not open in this TUI", true), (Some("ses_mcp_lazy"), "session not open in this TUI", true), (Some("ses_mcp_open"), "Opened terminal pty_fixture", false)];
    for (session, text, error) in calls {
        let result = drive(&mut app, &mut rx, peer.call("open_terminal", json!({}), session)).await;
        assert_eq!(content(&result), (text, error), "{session:?}");
    }
    // The lazily synced session is known now.
    assert!(app.store.session("ses_mcp_lazy").is_some());
    assert_eq!(seen.lock().unwrap().created, ["ses_mcp_open"]);
    assert_eq!(app.terminal_visible().as_deref(), Some("pty_fixture"));
    assert!(!app.right_focus);
    // A second call reuses the session's terminal.
    let result = drive(&mut app, &mut rx, peer.call("open_terminal", json!({}), Some("ses_mcp_open"))).await;
    assert_eq!(content(&result), ("Opened terminal pty_fixture", false));
    assert_eq!(seen.lock().unwrap().created, ["ses_mcp_open"]);
    assert!(!app.right_focus);
    assert_eq!(seen.lock().unwrap().upgrades, 1);
}

/// `client-mcp.test.tsx` "write_terminal sends text as-is to the session's terminal".
#[tokio::test]
async fn write_terminal_sends_text_as_is_to_the_sessions_terminal() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (url, mut peers) = tui_server(seen.clone()).await;
    let (mut app, mut rx) = tui(&url, true);
    app.client_mcp_sync();
    let mut peer = drive(&mut app, &mut rx, async { tokio::time::timeout(Duration::from_secs(10), peers.recv()).await.unwrap().unwrap() }).await;
    drive(&mut app, &mut rx, peer.initialize()).await;

    let result = drive(&mut app, &mut rx, peer.call("write_terminal", json!({}), Some("ses_mcp_open"))).await;
    assert_eq!(content(&result), ("text must be a string", true));
    let result = drive(&mut app, &mut rx, peer.call("write_terminal", json!({ "text": "x" }), Some("ses_mcp_other"))).await;
    assert_eq!(content(&result), ("session not open in this TUI", true));
    // With no terminal open, it opens one and delivers the input once the pane attaches.
    let result = drive(&mut app, &mut rx, peer.call("write_terminal", json!({ "text": "echo hi\n" }), Some("ses_mcp_open"))).await;
    assert_eq!(content(&result), ("Wrote to terminal pty_fixture", false));
    assert_eq!(seen.lock().unwrap().created, ["ses_mcp_open"]);
    let wait_input = |want: &'static str| {
        let seen = seen.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if String::from_utf8_lossy(&seen.lock().unwrap().input) == want {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            false
        }
    };
    assert!(drive(&mut app, &mut rx, wait_input("echo hi\n")).await);
    let result = drive(&mut app, &mut rx, peer.call("write_terminal", json!({ "text": "pwd" }), Some("ses_mcp_open"))).await;
    assert_eq!(content(&result), ("Wrote to terminal pty_fixture", false));
    assert!(drive(&mut app, &mut rx, wait_input("echo hi\npwd")).await);
    assert_eq!(seen.lock().unwrap().created, ["ses_mcp_open"]);
    assert!(!app.right_focus);
}

/// `client-mcp.test.tsx` "does not connect when the experiment is off".
#[tokio::test]
async fn does_not_connect_when_the_experiment_is_off() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (url, mut peers) = tui_server(seen.clone()).await;
    let (mut app, mut rx) = tui(&url, false);
    app.client_mcp_sync();
    app.client_mcp_sync();
    let none = drive(&mut app, &mut rx, async { tokio::time::timeout(Duration::from_millis(800), peers.recv()).await }).await;
    assert!(none.is_err());
    assert_eq!(seen.lock().unwrap().upgrades, 0);
    assert!(app.client_mcp.is_none());
    // Turning it on connects; turning it off again closes the connection.
    app.config = crate::config::Config::from_value(json!({ "experimental": { "client-mcp": true } }));
    app.client_mcp_sync();
    let mut peer = drive(&mut app, &mut rx, async { tokio::time::timeout(Duration::from_secs(10), peers.recv()).await.unwrap().unwrap() }).await;
    app.config = crate::config::Config::from_value(json!({}));
    app.client_mcp_sync();
    assert!(app.client_mcp.is_none());
    let closed = drive(&mut app, &mut rx, async {
        loop {
            match tokio::time::timeout(Duration::from_secs(10), peer.socket.next()).await.unwrap() {
                Some(Ok(WsMessage::Close(_))) | None => return true,
                Some(Ok(_)) => continue,
                Some(Err(_)) => return true,
            }
        }
    })
    .await;
    assert!(closed);
}

/// A tabbed root is a target too; a session of the routed tree resolves to the routed one.
#[test]
fn routes_to_the_routed_tree_or_a_tab() {
    let mut app = super::super::tests::app_with(json!({ "tabs": { "mode": "on" }, "animations": false }));
    let child = json!({ "id": "ses_child", "parentID": "ses_root", "projectID": "p", "location": { "directory": "/work/proj" }, "time": { "created": 0, "updated": 0 } });
    for v in [session_json("ses_root"), child, session_json("ses_tab"), session_json("ses_closed")] {
        app.store.remember(serde_json::from_value(v).unwrap());
    }
    app.route = super::super::Route::Session("ses_root".into());
    app.tabs = vec!["ses_root".into(), "ses_tab".into()];
    assert_eq!(app.client_mcp_target("ses_child").as_deref(), Some("ses_root"));
    assert_eq!(app.client_mcp_target("ses_root").as_deref(), Some("ses_root"));
    assert_eq!(app.client_mcp_target("ses_tab").as_deref(), Some("ses_tab"));
    assert_eq!(app.client_mcp_target("ses_closed"), None);
    app.route = super::super::Route::Session("ses_child".into());
    assert_eq!(app.client_mcp_target("ses_root").as_deref(), Some("ses_child"));
    app.config = crate::config::Config::from_value(json!({ "tabs": { "mode": "off" } }));
    assert_eq!(app.client_mcp_target("ses_tab"), None);
}

/// Writes for a terminal whose pane has not attached wait for it, in order.
#[test]
fn queues_writes_until_the_pane_attaches() {
    let mut app = super::super::tests::app();
    app.terminal_write("pty_q", b"a");
    app.terminal_write("pty_q", b"b");
    assert_eq!(app.terminal_pending["pty_q"], [b"a".to_vec(), b"b".to_vec()]);
    app.attach_terminal("pty_q");
    assert!(!app.terminal_pending.contains_key("pty_q"));
    app.terminal_write("pty_q", b"c");
    assert_eq!(app.terminal_states["pty_q"].pending, [b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
}
