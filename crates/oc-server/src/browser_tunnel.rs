//! `GET /api/experimental/browser/tunnel` (`experimental.browser.tunnel`, 2.4.5 `handlers/experimental/browser-tunnel.ts`):
//! the binary WebSocket that carries a remote desktop browser's TCP streams. An upgrade has to carry a single-use
//! ticket in `x-opencode-browser-ticket`, bound to the attachment's session, connection, protocol and location; tickets
//! are minted only through the browser RPC's `tunnel.ticket` with `browser_stream_tunnel` on. A release build leaves
//! that flag off, so no ticket ever exists and the route answers every request with an empty 403 (or 400 when it is no
//! upgrade). A consumed ticket's socket goes to the attachment, which runs the stream multiplexer over it; the server
//! never opens a target connection itself.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use tokio::sync::mpsc;

use crate::app::App;
use crate::backend::{BrowserTunnelRequest, BrowserTunnelUpgrade, TunnelConnection, TunnelSocket, TunnelSocketEvent, TunnelWritten};
use crate::cors::is_allowed_request_origin;
use crate::router::Call;

pub(crate) const PATH: &str = "/api/experimental/browser/tunnel";
pub(crate) const TICKET_HEADER: &str = "x-opencode-browser-ticket";
const SESSION_HEADER: &str = "x-opencode-browser-session";
const CONNECTION_HEADER: &str = "x-opencode-browser-connection";
const PROTOCOL_HEADER: &str = "x-opencode-browser-protocol";
const PROTOCOL_VERSION: f64 = 1.0;
/// `StreamWire.MAX_WS_FRAME_BYTES`: the socket's `maxPayload`.
const MAX_WS_FRAME_BYTES: usize = 64 * 1024 + 10 + 1024;
/// How long a closing socket waits for the peer's close before it is dropped.
const CLOSING: Duration = Duration::from_secs(5);

/// `isWebSocketUpgrade` (`protocol/groups/machine.ts`): a GET with `upgrade: websocket` and an `upgrade` token in
/// `connection`.
pub(crate) fn is_websocket_upgrade(method: &Method, headers: &HeaderMap) -> bool {
    let header = |name: &str| headers.get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    method == Method::GET
        && header("upgrade").is_some_and(|v| v.to_lowercase() == "websocket")
        && header("connection").unwrap_or_default().split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).trim().to_string())
}

fn ticket(headers: &HeaderMap) -> Option<String> {
    header(headers, TICKET_HEADER).filter(|value| !value.is_empty())
}

/// `hasBrowserTunnelUpgrade`: an upgrade to this path with a non-empty ticket header skips the server's credential
/// check (once the server is ready); the handler validates the ticket instead.
pub(crate) fn has_upgrade(path: &str, method: &Method, headers: &HeaderMap) -> bool {
    path == PATH && is_websocket_upgrade(method, headers) && ticket(headers).is_some()
}

/// JavaScript's `Number(text)` for a protocol header: decimal, exponent and `0x`/`0o`/`0b` forms; `None` is `NaN`.
fn js_number(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix).ok().map(|n| n as f64);
        }
    }
    crate::router::parse_js_number(text).filter(|_| !text.is_empty())
}

/// The handler: origin, upgrade, ticket placement and the attachment's headers, then the ticket itself. Every
/// refusal is an empty 403, apart from a request that is no upgrade (400).
pub(crate) async fn connect(app: &App, call: &Call, ws: Option<WebSocketUpgrade>) -> Response {
    if !is_allowed_request_origin(&call.headers, &app.cors) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !is_websocket_upgrade(&call.method, &call.headers) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let query = |key: &str| call.query.iter().find(|(k, _)| k == key).map(|(_, v)| v.trim().to_string());
    // The ticket travels only in its header, never in a URL.
    if call.query.iter().any(|(k, _)| k == "ticket") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(ticket) = ticket(&call.headers) else { return StatusCode::FORBIDDEN.into_response() };
    let session = header(&call.headers, SESSION_HEADER).or_else(|| query("sessionID")).filter(|s| s.starts_with("ses"));
    let connection = header(&call.headers, CONNECTION_HEADER).or_else(|| query("connectionID")).filter(|c| !c.is_empty());
    let protocol = header(&call.headers, PROTOCOL_HEADER).or_else(|| query("protocol")).and_then(|p| js_number(&p));
    let (Some(session_id), Some(connection_id), Some(protocol)) = (session, connection, protocol) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if protocol != PROTOCOL_VERSION {
        return StatusCode::FORBIDDEN.into_response();
    }
    let request = BrowserTunnelRequest { ticket, session_id, connection_id, protocol };
    let Some(upgrade) = app.backend.browser_tunnel_consume(&call.ctx, request).await else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(ws) = ws else { return StatusCode::BAD_REQUEST.into_response() };
    ws.max_message_size(MAX_WS_FRAME_BYTES)
        .max_frame_size(MAX_WS_FRAME_BYTES)
        .on_upgrade(move |socket| run(socket, upgrade))
}

/// `ws`'s ready states.
const OPEN: u8 = 1;
const CLOSING_STATE: u8 = 2;
const CLOSED: u8 = 3;

enum Outbound {
    Binary(Vec<u8>, Option<TunnelWritten>),
    Ping,
    Close(u16, String),
    /// The peer closed first: send the close reply the socket queued, then stop.
    Closed,
    Terminate,
}

/// The upgraded socket as the attachment sees it (`adaptWebSocket`).
struct Adapter {
    state: Arc<AtomicU8>,
    buffered: Arc<AtomicUsize>,
    out: mpsc::UnboundedSender<Outbound>,
}

impl TunnelSocket for Adapter {
    fn ready_state(&self) -> u8 {
        self.state.load(Ordering::SeqCst)
    }

    fn buffered_amount(&self) -> usize {
        self.buffered.load(Ordering::SeqCst)
    }

    fn send(&self, data: Vec<u8>, written: Option<TunnelWritten>) {
        if self.ready_state() != OPEN {
            if let Some(written) = written {
                written(Some("WebSocket is not open".into()));
            }
            return;
        }
        self.buffered.fetch_add(data.len(), Ordering::SeqCst);
        if let Err(mpsc::error::SendError(Outbound::Binary(data, written))) = self.out.send(Outbound::Binary(data, written)) {
            self.buffered.fetch_sub(data.len(), Ordering::SeqCst);
            if let Some(written) = written {
                written(Some("WebSocket is not open".into()));
            }
        }
    }

    fn ping(&self) {
        if self.ready_state() == OPEN {
            let _ = self.out.send(Outbound::Ping);
        }
    }

    fn close(&self, code: u16, reason: &str) {
        if self.state.compare_exchange(OPEN, CLOSING_STATE, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            let _ = self.out.send(Outbound::Close(code, reason.to_string()));
        }
    }

    fn terminate(&self) {
        self.state.store(CLOSED, Ordering::SeqCst);
        let _ = self.out.send(Outbound::Terminate);
    }
}

/// Runs the upgraded socket: a writer that keeps `bufferedAmount`, a reader that reports messages and the close, and
/// the attachment's handler on top. The location shutting down closes the socket with `1012`.
async fn run(socket: WebSocket, upgrade: BrowserTunnelUpgrade) {
    let (mut sink, mut stream) = socket.split();
    let state = Arc::new(AtomicU8::new(OPEN));
    let buffered = Arc::new(AtomicUsize::new(0));
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Outbound>();
    let (events_tx, events) = mpsc::unbounded_channel();
    let adapter = Arc::new(Adapter { state: state.clone(), buffered: buffered.clone(), out: out_tx.clone() });
    let (read_done_tx, read_done) = tokio::sync::oneshot::channel::<()>();

    let reader = {
        let (state, out) = (state.clone(), out_tx.clone());
        tokio::spawn(async move {
            loop {
                match stream.next().await {
                    Some(Ok(Message::Binary(data))) => {
                        let _ = events_tx.send(TunnelSocketEvent::Binary(data.to_vec()));
                    }
                    Some(Ok(Message::Text(text))) => {
                        let _ = events_tx.send(TunnelSocketEvent::Text(text.to_string()));
                    }
                    Some(Ok(Message::Pong(_))) => {
                        let _ = events_tx.send(TunnelSocketEvent::Pong);
                    }
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(Message::Close(frame))) => {
                        state.store(CLOSED, Ordering::SeqCst);
                        let (code, reason) = frame.map_or((1005, String::new()), |f| (f.code, f.reason.to_string()));
                        let _ = events_tx.send(TunnelSocketEvent::Close { code, reason });
                        let _ = out.send(Outbound::Closed);
                        break;
                    }
                    Some(Err(error)) => {
                        state.store(CLOSED, Ordering::SeqCst);
                        let _ = events_tx.send(TunnelSocketEvent::Error(error.to_string()));
                        let _ = events_tx.send(TunnelSocketEvent::Close { code: 1006, reason: String::new() });
                        break;
                    }
                    None => {
                        state.store(CLOSED, Ordering::SeqCst);
                        let _ = events_tx.send(TunnelSocketEvent::Close { code: 1006, reason: String::new() });
                        break;
                    }
                }
            }
            let _ = read_done_tx.send(());
        })
    };

    let writer = {
        let (state, buffered) = (state.clone(), buffered.clone());
        tokio::spawn(async move {
            let mut read_done = read_done;
            while let Some(message) = out_rx.recv().await {
                match message {
                    Outbound::Binary(data, written) => {
                        let len = data.len();
                        let result = sink.send(Message::Binary(Bytes::from(data))).await;
                        buffered.fetch_sub(len, Ordering::SeqCst);
                        if let Some(written) = written {
                            written(result.as_ref().err().map(|e| e.to_string()));
                        }
                    }
                    Outbound::Ping => {
                        let _ = sink.send(Message::Ping(Bytes::new())).await;
                    }
                    Outbound::Close(code, reason) => {
                        let _ = sink.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
                        // The peer answers the close; a peer that does not is dropped.
                        let _ = tokio::time::timeout(CLOSING, &mut read_done).await;
                        break;
                    }
                    Outbound::Closed => {
                        // Answers the peer's close with its code, as `ws` does.
                        let _ = sink.flush().await;
                        break;
                    }
                    Outbound::Terminate => break,
                }
            }
            state.store(CLOSED, Ordering::SeqCst);
            // Dropping both halves closes the connection.
        })
    };

    let connection = TunnelConnection { socket: adapter.clone(), events };
    let handler = (upgrade.on_upgrade)(connection);
    let shutdown = upgrade.shutdown.unwrap_or_else(|| Box::pin(futures::future::pending()));
    tokio::pin!(handler);
    tokio::select! {
        _ = &mut handler => {}
        _ = shutdown => {
            adapter.close(1012, "location shut down");
            handler.await;
        }
    }
    // The handler is done with the socket: close it if it is still open, and let the reader and writer end.
    adapter.close(1001, "server closing");
    drop(adapter);
    let _ = writer.await;
    reader.abort();
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn upgrades_need_get_both_headers_and_a_ticket() {
        let mut headers = HeaderMap::new();
        headers.insert("upgrade", HeaderValue::from_static("WebSocket"));
        headers.insert("connection", HeaderValue::from_static("keep-alive, Upgrade"));
        assert!(is_websocket_upgrade(&Method::GET, &headers));
        assert!(!is_websocket_upgrade(&Method::POST, &headers));
        assert!(!has_upgrade(PATH, &Method::GET, &headers));
        headers.insert(TICKET_HEADER, HeaderValue::from_static("  "));
        assert!(!has_upgrade(PATH, &Method::GET, &headers));
        headers.insert(TICKET_HEADER, HeaderValue::from_static("t"));
        assert!(has_upgrade(PATH, &Method::GET, &headers));
        assert!(!has_upgrade("/api/experimental/browser/tunnel/", &Method::GET, &headers));
        headers.insert("connection", HeaderValue::from_static("keep-alive"));
        assert!(!has_upgrade(PATH, &Method::GET, &headers));
    }

    #[test]
    fn protocols_read_like_javascript_numbers() {
        assert_eq!(js_number("1"), Some(1.0));
        assert_eq!(js_number("1.0"), Some(1.0));
        assert_eq!(js_number("1e0"), Some(1.0));
        assert_eq!(js_number("0x1"), Some(1.0));
        assert_eq!(js_number(""), None);
        assert_eq!(js_number("one"), None);
        assert_eq!(js_number("2"), Some(2.0));
    }
}
