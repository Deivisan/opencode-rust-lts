//! The browser stream tunnel's socket handoff: the server's upgraded WebSocket ([`oc_server::TunnelConnection`]) as
//! the browser plugin's [`oc_core::browser::stream_mux::Socket`].

use std::sync::Arc;

use oc_core::browser::stream_mux::{BinarySocket, Socket, SocketEvent, Written};
use oc_server::{TunnelConnection, TunnelSocket, TunnelSocketEvent};

struct Adapter(Arc<dyn TunnelSocket>);

impl BinarySocket for Adapter {
    fn ready_state(&self) -> u8 {
        self.0.ready_state()
    }

    fn buffered_amount(&self) -> usize {
        self.0.buffered_amount()
    }

    fn send(&self, data: Vec<u8>, written: Option<Written>) {
        self.0.send(data, written)
    }

    fn ping(&self) {
        self.0.ping()
    }

    fn close(&self, code: u16, reason: &str) {
        self.0.close(code, reason)
    }

    fn terminate(&self) {
        self.0.terminate()
    }
}

/// The plugin's view of an upgraded socket; its events are forwarded in order.
pub(crate) fn adapt(connection: TunnelConnection) -> Socket {
    let TunnelConnection { socket, mut events } = connection;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            let event = match event {
                TunnelSocketEvent::Binary(data) => SocketEvent::Binary(data),
                TunnelSocketEvent::Text(text) => SocketEvent::Text(text),
                TunnelSocketEvent::Pong => SocketEvent::Pong,
                TunnelSocketEvent::Close { code, reason } => SocketEvent::Close { code, reason },
                TunnelSocketEvent::Error(message) => SocketEvent::Error(message),
            };
            if tx.send(event).is_err() {
                return;
            }
        }
    });
    Socket { io: Arc::new(Adapter(socket)), events: rx }
}
