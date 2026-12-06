//! 2.4.5's browser stream tunnel end to end, with `browser_stream_tunnel` on (`server/test/browser-tunnel.test.ts`):
//! a stand-in desktop attaches, gets a ticket from `tunnel.ticket`, upgrades `experimental.browser.tunnel` with it and
//! opens streams through the multiplexer. Every target is on 127.0.0.1; the refused ones are refused before anything
//! connects.

mod common;

use std::time::Duration;

use common::*;
use futures::{SinkExt, StreamExt};
use oc_core::browser::stream_wire::{self as wire, Frame, reset_code};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const CONTROL: &str = "rpc.experimental.browser.control";
const PASSWORD: &str = "secret";

async fn rpc(router: &axum::Router, dir: &str, method: &str, input: Value) -> (u16, Value) {
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/api/rpc/experimental.browser/{method}?location[directory]={}", enc(dir)))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(serde_json::to_vec(&json!({ "input": input })).unwrap()))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// A harness with the flag on and the engine also served on a real port (with a password), as `ServerProcess`.
struct Setup {
    h: Harness,
    server: oc_server::RunningServer,
    session: String,
}

impl Setup {
    async fn new() -> Setup {
        let h = harness();
        std::fs::write(h.cwd.join("opencode.json"), json!({ "experimental": { "browser_stream_tunnel": true } }).to_string()).unwrap();
        let opts = oc_server::ServerOptions {
            hostname: "127.0.0.1".into(),
            port: Some(0),
            password: Some(PASSWORD.into()),
            cwd: Some(h.dir()),
            version: "1.2.3".into(),
            ready: true,
            ..Default::default()
        };
        let server = oc_server::serve(h.engine.clone() as std::sync::Arc<dyn oc_server::Backend>, opts).await.unwrap();
        let session = h.session().await;
        Setup { h, server, session }
    }

    fn port(&self) -> u16 {
        self.server.local_addr().port()
    }

    fn with(&self, connection: &str, extra: Value) -> Value {
        let mut input = json!({ "sessionID": self.session, "connectionID": connection });
        input.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        input
    }

    async fn rpc(&self, method: &str, input: Value) -> (u16, Value) {
        rpc(&self.h.router, &self.h.dir(), method, input).await
    }

    /// Starts `attach` and waits for its `attached` control; returns the task and the control's capabilities.
    async fn attach(&self, connection: &str) -> (tokio::task::JoinHandle<(u16, Value)>, Value) {
        let mut rx = self.h.app.bus.subscribe();
        let (router, dir) = (self.h.router.clone(), self.h.dir());
        let input = json!({ "sessionID": self.session, "connectionID": connection, "version": 4 });
        let task = tokio::spawn(async move { rpc(&router, &dir, "attach", input).await });
        let attached = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let event = rx.recv().await.unwrap();
                if event.kind == CONTROL && event.data["connectionID"] == connection && event.data["type"] == "attached" {
                    return event.data.clone();
                }
            }
        })
        .await
        .expect("attached");
        (task, attached)
    }

    async fn ticket(&self, connection: &str) -> String {
        let (status, body) = self.rpc("tunnel.ticket", self.with(connection, json!({ "protocol": 1 }))).await;
        assert_eq!(status, 200, "{body}");
        body["output"]["ticket"].as_str().unwrap().to_string()
    }

    fn url_path(&self, extra: &str) -> String {
        format!("/api/experimental/browser/tunnel?location%5Bdirectory%5D={}{extra}", enc(&self.h.dir()))
    }

    fn headers(&self, connection: &str, ticket: &str) -> Vec<(String, String)> {
        vec![
            ("x-opencode-browser-session".into(), self.session.clone()),
            ("x-opencode-browser-connection".into(), connection.into()),
            ("x-opencode-browser-protocol".into(), "1".into()),
            ("x-opencode-browser-ticket".into(), ticket.into()),
        ]
    }

    /// The status line of a raw upgrade request (refusals are plain HTTP answers).
    async fn upgrade_status(&self, path: &str, headers: &[(String, String)]) -> u16 {
        let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", self.port())).await.unwrap();
        let mut request = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
            self.port()
        );
        for (key, value) in headers {
            request.push_str(&format!("{key}: {value}\r\n"));
        }
        request.push_str("\r\n");
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        let mut buffer = [0u8; 512];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(10), socket.read(&mut buffer)).await.unwrap().unwrap();
            assert!(n > 0, "the upgrade ended without an answer");
            response.extend_from_slice(&buffer[..n]);
            let text = String::from_utf8_lossy(&response);
            if text.contains("\r\n") {
                return text.split(' ').nth(1).unwrap().parse().unwrap();
            }
        }
    }

    async fn connect(&self, connection: &str, ticket: &str) -> Ws {
        let url = format!("ws://127.0.0.1:{}{}", self.port(), self.url_path(""));
        let mut request = url.into_client_request().unwrap();
        for (key, value) in self.headers(connection, ticket) {
            request.headers_mut().insert(axum::http::HeaderName::from_bytes(key.as_bytes()).unwrap(), value.parse().unwrap());
        }
        let (ws, response) = tokio_tungstenite::connect_async(request).await.unwrap();
        assert_eq!(response.status(), 101);
        Ws(ws)
    }
}

struct Ws(tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>);

impl Ws {
    async fn send(&mut self, frame: Frame) {
        self.0.send(Message::Binary(wire::encode(&frame).unwrap().into())).await.unwrap();
    }

    /// The next stream frame, skipping heartbeats.
    async fn recv(&mut self) -> Frame {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(10), self.0.next()).await.expect("a frame").expect("open").unwrap();
            match message {
                Message::Binary(data) => match wire::decode(&data).unwrap() {
                    Frame::Ping { .. } => continue,
                    frame => return frame,
                },
                Message::Ping(_) | Message::Pong(_) => continue,
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// The close code, after any frames before it.
    async fn closed(&mut self) -> (Vec<Frame>, u16, String) {
        let mut frames = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(10), self.0.next()).await.expect("a close") {
                Some(Ok(Message::Binary(data))) => frames.push(wire::decode(&data).unwrap()),
                Some(Ok(Message::Close(Some(frame)))) => return (frames, frame.code.into(), frame.reason.to_string()),
                Some(Ok(Message::Close(None))) | None => return (frames, 1005, String::new()),
                Some(Ok(_)) => {}
                Some(Err(error)) => panic!("{error}"),
            }
        }
    }
}

async fn echo_server() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else { return };
            tokio::spawn(async move {
                let (mut read, mut write) = socket.into_split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    port
}

fn open(stream: u32, host: &str, port: u16) -> Frame {
    Frame::Open { stream, host: host.into(), port, initial_window: 4096 }
}

/// Upstream's "only a matching single-use ticket upgrades; attachment replacement revokes the socket and outstanding
/// tickets", with the stream's egress refusals and the grant's.
#[tokio::test]
async fn a_single_use_ticket_upgrades_and_a_replacement_revokes_the_socket_and_its_tickets() {
    let s = Setup::new().await;
    let (first, attached) = s.attach("first").await;
    assert_eq!(attached, json!({ "type": "attached", "connectionID": "first", "version": 4, "capabilities": ["tunnel.ws.v1"] }));

    let (status, issued) = s.rpc("tunnel.ticket", s.with("first", json!({ "protocol": 1 }))).await;
    assert_eq!(status, 200, "{issued}");
    let issued = issued["output"].clone();
    assert_eq!(issued["expiresIn"], 30);
    assert_eq!(issued["protocol"], 1);
    assert_eq!(issued["path"], "/api/experimental/browser/tunnel");
    let ticket = issued["ticket"].as_str().unwrap().to_string();
    assert_eq!(ticket.len(), 43);

    let headers = s.headers("first", &ticket);
    let with = |key: &str, value: &str| {
        let mut h: Vec<(String, String)> = headers.iter().filter(|(k, _)| k != key).cloned().collect();
        h.push((key.into(), value.into()));
        h
    };
    let other = format!("/api/experimental/browser/tunnel?location%5Bdirectory%5D={}", enc(&format!("{}/other", s.h.dir())));
    assert_eq!(s.upgrade_status(&other, &headers).await, 403);
    assert_eq!(s.upgrade_status(&s.url_path(&format!("&ticket={ticket}")), &headers).await, 403);
    let mut empty = with("x-opencode-browser-ticket", "");
    empty.push(("authorization".into(), format!("Basic {}", base64_encode(&format!("opencode:{PASSWORD}")))));
    assert_eq!(s.upgrade_status(&s.url_path(""), &empty).await, 403);
    assert_eq!(s.upgrade_status(&s.url_path(""), &with("x-opencode-browser-connection", "other")).await, 403);
    assert_eq!(s.upgrade_status(&s.url_path(""), &with("x-opencode-browser-session", "ses_00000000000000000000000001")).await, 403);
    assert_eq!(s.upgrade_status(&s.url_path(""), &with("x-opencode-browser-protocol", "2")).await, 403);
    let mut origin = headers.clone();
    origin.push(("origin".into(), "https://untrusted.example".into()));
    assert_eq!(s.upgrade_status(&s.url_path(""), &origin).await, 403);
    // The ticket headers open nothing else.
    let client = reqwest::Client::new();
    let mut info = client.get(format!("http://127.0.0.1:{}/api/info", s.port()));
    for (key, value) in &headers {
        info = info.header(key, value);
    }
    assert_eq!(info.send().await.unwrap().status(), 401);

    // The WebSocket owns the attachment once upgraded, even after the `attach` request ends.
    let mut ws = s.connect("first", &ticket).await;
    assert_eq!(s.upgrade_status(&s.url_path(""), &headers).await, 403);
    first.abort();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(s.h.app.plugins.browsers.attached(&s.h.dir(), &s.session));

    let echo = echo_server().await;
    ws.send(open(1, "127.0.0.1", echo)).await;
    assert_eq!(ws.recv().await, Frame::Opened { stream: 1, initial_window: 1536 * 1024 });
    ws.send(Frame::Data { stream: 1, data: b"x".to_vec() }).await;
    assert_eq!(ws.recv().await, Frame::Data { stream: 1, data: b"x".to_vec() });

    // Refusals by policy class, before anything connects; the server's own port is protected.
    let refusals = [
        (open(3, "127.0.0.1", s.port()), "Target blocked by egress policy: protected local port."),
        (open(5, "localhost", 22), "Target blocked by egress policy: protected local port."),
        (open(7, "169.254.169.254", 80), "Target blocked by egress policy: reserved target address."),
        (open(9, "metadata.google.internal", 80), "Target blocked by egress policy: metadata target."),
        (open(11, "10.0.0.1", 80), "Target blocked by egress policy: private network target is not authorized."),
        (open(13, "fd00:ec2::254", 80), "Target blocked by egress policy: reserved target address."),
        (open(15, "224.0.0.1", 80), "Target blocked by egress policy: reserved target address."),
        (open(17, "2852039166", 80), "Target blocked by egress policy: reserved target address."),
    ];
    for (frame, reason) in refusals {
        let Frame::Open { stream, .. } = frame else { unreachable!() };
        ws.send(frame).await;
        assert_eq!(ws.recv().await, Frame::Reset { stream, code: reset_code::POLICY_DENIED, reason: reason.into() });
    }
    // The legacy tunnel of this attachment follows the same policy.
    let (status, body) = s.rpc("tunnel.open", s.with("first", json!({ "target": { "host": "127.0.0.1", "port": s.port() } }))).await;
    assert_eq!((status, body["message"].clone()), (400, json!("Target blocked by egress policy: protected local port.")));
    let (status, opened) = s.rpc("tunnel.open", s.with("first", json!({ "target": { "host": "127.0.0.1", "port": echo } }))).await;
    assert_eq!(status, 200, "{opened}");

    // Grants: refusals keep upstream's texts; an accepted grant answers nothing.
    let grant = |host: &str, port: u16, ports: Value| s.with("first", json!({ "target": { "host": host, "port": port }, "ports": ports }));
    let (status, body) = s.rpc("tunnel.grant", grant("169.254.169.254", 80, json!([]))).await;
    assert_eq!((status, body["message"].clone()), (400, json!("Cannot grant reserved address: 169.254.169.254")));
    let (status, body) = s.rpc("tunnel.grant", grant("dev.internal", 5173, json!([22]))).await;
    assert_eq!((status, body["message"].clone()), (400, json!("Cannot grant protected management port 22.")));
    let (status, body) = s.rpc("tunnel.grant", grant("localhost", s.port(), json!([]))).await;
    assert_eq!((status, body["message"].clone()), (400, json!(format!("Cannot grant protected management port {}.", s.port()))));
    let (status, body) = s.rpc("tunnel.grant", grant("metadata.goog", 80, json!([]))).await;
    assert_eq!((status, body["message"].clone()), (400, json!("Cannot grant reserved metadata host: metadata.goog")));
    assert_eq!(s.rpc("tunnel.grant", grant("dev.internal", 5173, json!([24678]))).await, (200, json!({})));

    // A replacement closes the socket with 4002 and revokes the old attachment's unused tickets.
    let (status, unused) = s.rpc("tunnel.ticket", s.with("first", json!({ "protocol": 1 }))).await;
    assert_eq!(status, 200);
    let unused = unused["output"]["ticket"].as_str().unwrap().to_string();
    let (next, attached) = s.attach("replacement").await;
    assert_eq!(attached["capabilities"], json!(["tunnel.ws.v1"]));
    let (frames, code, reason) = ws.closed().await;
    assert_eq!((code, reason.as_str()), (4002, "replaced"));
    assert_eq!(frames, [Frame::GoAway { code: reset_code::ATTACHMENT_CLOSED, reason: "replaced".into() }]);
    assert_eq!(s.upgrade_status(&s.url_path(""), &s.headers("first", &unused)).await, 403);
    next.abort();
}

fn base64_encode(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text)
}

/// A ticket is good for its lifetime only, and the attachment that owned a closed socket detaches.
#[tokio::test]
async fn tickets_expire_and_closing_the_socket_detaches() {
    let s = Setup::new().await;
    s.h.app.plugins.browsers.gateway().set_ttl(Duration::from_secs(1));
    let (attach, _) = s.attach("ttl").await;
    let (_, issued) = s.rpc("tunnel.ticket", s.with("ttl", json!({ "protocol": 1 }))).await;
    assert_eq!(issued["output"]["expiresIn"], 1);
    let expired = issued["output"]["ticket"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(s.upgrade_status(&s.url_path(""), &s.headers("ttl", &expired)).await, 403);

    let (_, issued) = s.rpc("tunnel.ticket", s.with("ttl", json!({ "protocol": 1 }))).await;
    let ticket = issued["output"]["ticket"].as_str().unwrap().to_string();
    let mut ws = s.connect("ttl", &ticket).await;
    attach.abort();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(s.h.app.plugins.browsers.attached(&s.h.dir(), &s.session));
    let normal = tokio_tungstenite::tungstenite::protocol::CloseFrame {
        code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Normal,
        reason: "".into(),
    };
    ws.0.close(Some(normal)).await.unwrap();
    // The server answers the close with its code, as `ws` does.
    let reply = tokio::time::timeout(Duration::from_secs(10), ws.0.next()).await.expect("a close reply");
    match reply {
        Some(Ok(Message::Close(Some(frame)))) => assert_eq!(u16::from(frame.code), 1000),
        other => panic!("expected a close reply, got {other:?}"),
    }
    let dir = s.h.dir();
    tokio::time::timeout(Duration::from_secs(10), async {
        while s.h.app.plugins.browsers.attached(&dir, &s.session) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the attachment detaches with its socket");
    let (status, body) = s.rpc("tunnel.ticket", s.with("ttl", json!({ "protocol": 1 }))).await;
    assert_eq!((status, body["message"].clone()), (400, json!("Browser attachment is unavailable; its network connections were closed.")));
}

/// A second upgrade for the same attachment supersedes the first socket, which closes with 4001.
#[tokio::test]
async fn a_new_socket_supersedes_the_old_one() {
    let s = Setup::new().await;
    let (attach, _) = s.attach("twice").await;
    let first = s.ticket("twice").await;
    let second = s.ticket("twice").await;
    let mut a = s.connect("twice", &first).await;
    let mut b = s.connect("twice", &second).await;
    let (frames, code, reason) = a.closed().await;
    assert_eq!((code, reason.as_str()), (4001, "superseded"));
    assert_eq!(frames, [Frame::GoAway { code: reset_code::ATTACHMENT_CLOSED, reason: "superseded".into() }]);
    let echo = echo_server().await;
    b.send(open(1, "127.0.0.1", echo)).await;
    assert!(matches!(b.recv().await, Frame::Opened { stream: 1, .. }));
    // Text frames are a protocol error.
    b.0.send(Message::Text("hello".into())).await.unwrap();
    let (frames, code, _) = b.closed().await;
    assert_eq!(code, 1002);
    assert_eq!(
        frames,
        [Frame::GoAway { code: reset_code::PROTOCOL_ERROR, reason: "Text WebSocket frames are not permitted on browser stream tunnel.".into() }]
    );
    attach.abort();
}
