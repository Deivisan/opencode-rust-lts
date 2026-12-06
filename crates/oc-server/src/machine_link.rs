//! `GET /api/experimental/machine/link` (2.4.5 `handlers/machine.ts` `makeMachineLink`): the WebSocket where a
//! machine's worker links. Anyone who can reach the server may open it once `machines` is on; only the link's own
//! handshake gets past it. The server owns the socket: frames of 16 to 65,535 bytes, a ping every 30 seconds, and
//! every close it makes is 1008 with no reason. Without the flag, or for anything but an upgrade, it answers an
//! empty 404, as an unknown route.

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::Response;
use futures::{SinkExt, StreamExt};

use crate::app::App;
use crate::backend::{MachineLinkAttachment, MachineLinkRequest};
use crate::error::ApiError;
use crate::router::Call;

/// `MACHINE_LINK_PATH`.
pub(crate) const PATH: &str = "/api/experimental/machine/link";
/// Noise's authentication tag, which every frame ends with, so nothing shorter is ever a frame.
pub const MIN_FRAME: usize = 16;
/// Noise's largest message, so nothing longer is ever a frame.
pub const MAX_FRAME: usize = 65_535;
/// Policy violation: every close the home makes carries it and no reason.
pub const CLOSE: u16 = 1008;
/// How often a served link is pinged. A peer not heard from since the last ping is gone.
pub const PING: Duration = Duration::from_secs(30);

pub(crate) async fn connect(app: &App, call: Call, ws: Option<WebSocketUpgrade>) -> Result<Response, ApiError> {
    let upgrade = crate::browser_tunnel::is_websocket_upgrade(&call.method, &call.headers);
    let Some(ws) = ws.filter(|_| upgrade) else { return Err(ApiError::Empty(StatusCode::NOT_FOUND)) };
    // The backend answers 404 without the flag and 503 with no handshake place free.
    let attachment = app.backend.experimental_machine_link(&call.ctx, MachineLinkRequest {}).await?;
    Ok(ws.max_message_size(MAX_FRAME).max_frame_size(MAX_FRAME).on_upgrade(move |socket| run(socket, attachment, PING)))
}

fn close() -> Message {
    Message::Close(Some(CloseFrame { code: CLOSE, reason: "".into() }))
}

async fn run(socket: WebSocket, attachment: MachineLinkAttachment, ping: Duration) {
    let (mut sink, mut stream) = socket.split();
    let MachineLinkAttachment { inbound, mut outbound } = attachment;
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + ping, ping);
    let mut heard = true;
    loop {
        tokio::select! {
            out = outbound.recv() => match out {
                Some(message) => {
                    if sink.send(Message::Binary(message.into())).await.is_err() {
                        break;
                    }
                }
                None => {
                    let _ = tokio::time::timeout(Duration::from_secs(5), sink.send(close())).await;
                    break;
                }
            },
            message = stream.next() => {
                heard = true;
                match message {
                    // A message too short to be a frame drops the connection at once.
                    Some(Ok(Message::Binary(data))) if data.len() < MIN_FRAME => return,
                    Some(Ok(Message::Binary(data))) => {
                        if inbound.send(data.to_vec()).await.is_err() {
                            let _ = sink.send(close()).await;
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    // A text message ends the carrier like a closed socket.
                    Some(Ok(Message::Text(_))) => {
                        let _ = sink.send(close()).await;
                        break;
                    }
                    _ => break,
                }
            }
            _ = ticker.tick() => {
                if !heard {
                    return;
                }
                heard = false;
                if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
        }
    }
}
