//! Upstream's `stream-tunnel.test.ts` (the server mux's half) and the server mux's refusals. The desktop side is a
//! frame-level stand-in; targets are local TCP servers on 127.0.0.1 or in-memory pipes behind an injected
//! connector. Nothing connects beyond loopback.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use super::*;
use crate::browser::egress::{PolicyOptions, Resolved};

const WAIT: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Fake {
    ready: u8,
    buffered: usize,
    max_buffered: usize,
    pending: VecDeque<(Vec<u8>, Option<Written>)>,
    sent: Vec<Frame>,
    closed: Option<(u16, String)>,
    terminated: bool,
    pings: usize,
}

/// The server's end of an in-memory socket pair. Gated sends wait for the test to flush them one at a time;
/// `simulate_buffered` delivers on a later turn, in order, so a burst of sends shows in `buffered_amount` as with `ws`.
struct FakeSocket {
    state: Arc<Mutex<Fake>>,
    gated: bool,
    simulate_buffered: bool,
    to_client: mpsc::UnboundedSender<Vec<u8>>,
    delayed: mpsc::UnboundedSender<(Vec<u8>, Option<Written>)>,
}

impl BinarySocket for FakeSocket {
    fn ready_state(&self) -> u8 {
        self.state.lock().ready
    }

    fn buffered_amount(&self) -> usize {
        self.state.lock().buffered
    }

    fn send(&self, data: Vec<u8>, written: Option<Written>) {
        let mut state = self.state.lock();
        if state.ready != WS_OPEN {
            drop(state);
            if let Some(written) = written {
                written(Some("socket closed".into()));
            }
            return;
        }
        if self.gated || self.simulate_buffered {
            state.buffered += data.len();
            state.max_buffered = state.max_buffered.max(state.buffered);
        }
        if self.gated {
            state.sent.push(wire::decode(&data).unwrap());
            state.pending.push_back((data, written));
            return;
        }
        drop(state);
        if self.simulate_buffered {
            let _ = self.delayed.send((data, written));
            return;
        }
        if let Some(written) = written {
            written(None);
        }
        let _ = self.to_client.send(data);
    }

    fn ping(&self) {
        self.state.lock().pings += 1;
    }

    fn close(&self, code: u16, reason: &str) {
        let mut state = self.state.lock();
        state.ready = 3;
        state.closed = Some((code, reason.to_string()));
    }

    fn terminate(&self) {
        let mut state = self.state.lock();
        state.ready = 3;
        state.terminated = true;
    }
}

impl FakeSocket {
    /// Delivers the oldest gated frame.
    fn flush_one(&self) -> bool {
        let next = {
            let mut state = self.state.lock();
            let next = state.pending.pop_front();
            if let Some((data, _)) = &next {
                state.buffered = state.buffered.saturating_sub(data.len());
            }
            next
        };
        let Some((data, written)) = next else { return false };
        if let Some(written) = written {
            written(None);
        }
        let _ = self.to_client.send(data);
        true
    }

    fn sent(&self) -> Vec<Frame> {
        self.state.lock().sent.clone()
    }
}

/// The desktop's end: frames in, frames out.
struct Client {
    events: mpsc::UnboundedSender<SocketEvent>,
    frames: mpsc::UnboundedReceiver<Vec<u8>>,
}

impl Client {
    fn send(&self, frame: Frame) {
        let _ = self.events.send(SocketEvent::Binary(wire::encode(&frame).unwrap()));
    }

    async fn recv(&mut self) -> Frame {
        let raw = tokio::time::timeout(WAIT, self.frames.recv()).await.expect("a frame in time").expect("the socket is open");
        wire::decode(&raw).unwrap()
    }
}

fn pair(gated: bool, simulate_buffered: bool) -> (Socket, Arc<FakeSocket>, Client) {
    let (to_client, frames) = mpsc::unbounded_channel();
    let (events_tx, events) = mpsc::unbounded_channel();
    let (delayed, mut delayed_rx) = mpsc::unbounded_channel::<(Vec<u8>, Option<Written>)>();
    let state = Arc::new(Mutex::new(Fake { ready: WS_OPEN, ..Default::default() }));
    if simulate_buffered {
        // One task delivers the buffered sends on a later turn, keeping their order like a socket.
        let (state, to_client) = (state.clone(), to_client.clone());
        tokio::spawn(async move {
            while let Some((data, written)) = delayed_rx.recv().await {
                tokio::task::yield_now().await;
                {
                    let mut s = state.lock();
                    s.buffered = s.buffered.saturating_sub(data.len());
                }
                if let Some(written) = written {
                    written(None);
                }
                let _ = to_client.send(data);
            }
        });
    }
    let fake = Arc::new(FakeSocket { state, gated, simulate_buffered, to_client, delayed });
    (Socket { io: fake.clone(), events }, fake, Client { events: events_tx, frames })
}

fn policy() -> Arc<Policy> {
    Policy::new(PolicyOptions { allow_private_lan: Some(false), ..Default::default() })
}

fn quiet() -> MuxOptions {
    MuxOptions { heartbeat_interval: Some(Duration::ZERO), global_limits: Some(GlobalLimits::default_limits()), ..Default::default() }
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn echo_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else { return };
            tokio::spawn(async move {
                let (mut read, mut write) = socket.into_split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
                let _ = write.shutdown().await;
            });
        }
    });
    (port, task)
}

fn open(stream: u32, host: &str, port: u16, initial_window: u32) -> Frame {
    Frame::Open { stream, host: host.into(), port, initial_window }
}

#[tokio::test]
async fn transfers_one_mib_over_a_bounded_window_with_batched_credits_and_half_close() {
    let payload: Vec<u8> = (0..1024 * 1024).map(|i| ((i * 31) & 0xff) as u8).collect();
    let (port, echo) = echo_server().await;
    let (socket, _fake, mut client) = pair(false, true);
    let mux = ServerMux::start(
        socket,
        policy(),
        MuxOptions { stream_window_bytes: Some(128 * 1024), credit_batch_bytes: Some(32 * 1024), ..quiet() },
    );
    client.send(open(1, "127.0.0.1", port, 128 * 1024));
    let Frame::Opened { stream: 1, initial_window } = client.recv().await else { panic!("OPENED") };
    assert_eq!(initial_window, 128 * 1024);

    let (mut window, mut sent, mut fin_sent) = (initial_window as usize, 0usize, false);
    let (mut received, mut consumed, mut window_updates) = (Vec::new(), 0usize, 0usize);
    loop {
        while sent < payload.len() && window > 0 {
            let take = (16 * 1024).min(window).min(payload.len() - sent);
            client.send(Frame::Data { stream: 1, data: payload[sent..sent + take].to_vec() });
            sent += take;
            window -= take;
        }
        if sent == payload.len() && !fin_sent {
            client.send(Frame::Fin { stream: 1 });
            fin_sent = true;
        }
        match client.recv().await {
            Frame::WindowUpdate { stream: 1, delta } => {
                window_updates += 1;
                window += delta as usize;
            }
            Frame::Data { stream: 1, data } => {
                consumed += data.len();
                received.extend(data);
                if consumed >= 32 * 1024 {
                    client.send(Frame::WindowUpdate { stream: 1, delta: consumed as u32 });
                    consumed = 0;
                }
            }
            Frame::Fin { stream: 1 } => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(received.len(), payload.len());
    assert_eq!(Sha256::digest(&received), Sha256::digest(&payload));
    // Credit comes back in batches, not per 16 KiB frame.
    assert!((8..64).contains(&window_updates), "{window_updates}");
    until("the stream to finish", || mux.active_streams() == 0).await;
    assert_eq!(mux.buffered_bytes(), 0);
    mux.close_default();
    echo.abort();
}

/// An in-memory target: writes come back as reads (a `PassThrough`), or a target the test feeds.
fn loopback() -> Box<dyn TargetIo> {
    let (read, write) = tokio::io::simplex(64 * 1024);
    Box::new(tokio::io::join(read, write))
}

#[tokio::test]
async fn the_fair_writer_puts_a_small_echo_ahead_of_the_rest_of_a_bulk_download() {
    let chunk = 16 * 1024;
    let bulk_size = chunk * 8;
    let max_ws_buffered = 32 * 1024;
    let (bulk_read, mut bulk_feed) = tokio::io::simplex(bulk_size);
    let bulk = Arc::new(Mutex::new(Some(Box::new(tokio::io::join(bulk_read, tokio::io::sink())) as Box<dyn TargetIo>)));
    let connector: Connector = {
        let bulk = bulk.clone();
        Arc::new(move |_host, port, _policy, _cancel, _timeout| {
            let target = if port == 10001 { bulk.lock().take().expect("one bulk stream") } else { loopback() };
            Box::pin(async move { Ok(target) })
        })
    };
    let (socket, fake, mut client) = pair(true, false);
    let mux = ServerMux::start(
        socket,
        policy(),
        MuxOptions {
            stream_window_bytes: Some(128 * 1024),
            credit_batch_bytes: Some(32 * 1024),
            frame_chunk_bytes: Some(chunk),
            max_ws_buffered_bytes: Some(max_ws_buffered),
            connect: Some(connector),
            ..quiet()
        },
    );
    let data_of = |frames: &[Frame], id: u32| frames.iter().filter(|f| matches!(f, Frame::Data { stream, .. } if *stream == id)).count();

    // 1. The bulk stream opens.
    client.send(open(1, "127.0.0.1", 10001, 128 * 1024));
    until("OPENED(1)", || fake.sent().len() == 1).await;
    assert!(fake.flush_one());
    assert!(matches!(client.recv().await, Frame::Opened { stream: 1, .. }));

    // 2. The whole bulk payload arrives while sends are gated: the writer stops at the cap (two 16 KiB frames).
    for i in 0..8u8 {
        bulk_feed.write_all(&vec![i + 1; chunk]).await.unwrap();
    }
    bulk_feed.shutdown().await.unwrap();
    until("two bulk frames", || data_of(&fake.sent(), 1) == 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(data_of(&fake.sent(), 1), 2);
    let buffered = fake.buffered_amount();
    assert!(buffered >= max_ws_buffered && buffered < bulk_size, "{buffered}");

    // 3. The echo stream's OPENED is a control frame and goes straight after them.
    client.send(open(2, "127.0.0.1", 10002, 128 * 1024));
    until("OPENED(2)", || fake.sent().iter().any(|f| matches!(f, Frame::Opened { stream: 2, .. }))).await;
    let opened = fake.sent().iter().position(|f| matches!(f, Frame::Opened { stream: 2, .. })).unwrap();
    assert_eq!(opened, 3);

    let (mut bulk_received, mut echo, mut echo_done_at, mut bulk_done, mut echo_open) = (0usize, Vec::new(), None, false, false);
    while !echo_open {
        assert!(fake.flush_one());
        match client.recv().await {
            Frame::Opened { stream: 2, .. } => echo_open = true,
            Frame::Data { stream: 1, data } => bulk_received += data.len(),
            other => panic!("unexpected {other:?}"),
        }
    }
    client.send(Frame::Data { stream: 2, data: b"hmr-ping".to_vec() });
    client.send(Frame::Fin { stream: 2 });
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 4. One frame at a time until both are done.
    let mut idle = 0;
    while !(bulk_done && echo_done_at.is_some()) {
        if fake.flush_one() {
            idle = 0;
            match client.recv().await {
                Frame::Data { stream: 1, data } => bulk_received += data.len(),
                Frame::Data { stream: 2, data } => echo.extend(data),
                Frame::Fin { stream: 2 } => echo_done_at = Some(bulk_received),
                Frame::Fin { stream: 1 } => bulk_done = true,
                other => panic!("unexpected {other:?}"),
            }
        } else {
            idle += 1;
            assert!(idle < 2000, "the mux stalled");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    assert_eq!(echo, b"hmr-ping");
    assert_eq!(bulk_received, bulk_size);
    let sent = fake.sent();
    let echo_data = sent.iter().position(|f| matches!(f, Frame::Data { stream: 2, .. })).unwrap();
    let last_bulk = sent.iter().rposition(|f| matches!(f, Frame::Data { stream: 1, .. })).unwrap();
    assert!(echo_data > 0 && last_bulk > echo_data, "{echo_data} {last_bulk}");
    let at = echo_done_at.unwrap();
    assert!(at > 0 && at < bulk_size, "{at}");
    assert!(fake.state.lock().max_buffered < bulk_size);
    mux.close_default();
}

#[tokio::test]
async fn a_reset_mid_transfer_destroys_the_target_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.write_all(&vec![0u8; 16 * 1024]).await.unwrap();
        let mut buffer = [0u8; 1024];
        loop {
            match socket.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = closed_tx.send(());
    });
    let (socket, _fake, mut client) = pair(false, false);
    let mux = ServerMux::start(socket, policy(), MuxOptions { stream_window_bytes: Some(64 * 1024), ..quiet() });
    client.send(open(1, "127.0.0.1", port, 64 * 1024));
    assert!(matches!(client.recv().await, Frame::Opened { stream: 1, .. }));
    assert!(matches!(client.recv().await, Frame::Data { stream: 1, .. }));
    client.send(Frame::Reset { stream: 1, code: reset_code::CANCELLED, reason: String::new() });
    tokio::time::timeout(WAIT, closed_rx).await.unwrap().unwrap();
    until("no streams", || mux.active_streams() == 0).await;
    until("no buffered bytes", || mux.buffered_bytes() == 0).await;
    mux.close_default();
}

#[tokio::test]
async fn a_stalled_reader_does_not_block_another_stream_and_stays_within_its_window() {
    let slow = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fast = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (slow_port, fast_port) = (slow.local_addr().unwrap().port(), fast.local_addr().unwrap().port());
    tokio::spawn(async move {
        let (mut socket, _) = slow.accept().await.unwrap();
        let _ = socket.write_all(&vec![0x11u8; 256 * 1024]).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    tokio::spawn(async move {
        let (mut socket, _) = fast.accept().await.unwrap();
        socket.write_all(b"fast-ok").await.unwrap();
        socket.shutdown().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let (socket, _fake, mut client) = pair(false, false);
    let mux = ServerMux::start(
        socket,
        policy(),
        MuxOptions { stream_window_bytes: Some(32 * 1024), credit_batch_bytes: Some(8 * 1024), ..quiet() },
    );
    // Stream 1 never returns credit.
    client.send(open(1, "127.0.0.1", slow_port, 32 * 1024));
    let mut slow_bytes = 0;
    while slow_bytes < 32 * 1024 {
        match client.recv().await {
            Frame::Opened { stream: 1, .. } => {}
            Frame::Data { stream: 1, data } => slow_bytes += data.len(),
            other => panic!("unexpected {other:?}"),
        }
    }
    client.send(open(2, "127.0.0.1", fast_port, 32 * 1024));
    let mut fast_data = Vec::new();
    loop {
        match client.recv().await {
            Frame::Opened { stream: 2, .. } => {}
            Frame::Data { stream: 2, data } => fast_data.extend(data),
            Frame::Fin { stream: 2 } => break,
            Frame::Data { stream: 1, .. } => panic!("stream 1 went past its window"),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(fast_data, b"fast-ok");
    assert_eq!(slow_bytes, 32 * 1024);
    // The slow target is paused with its excess buffered, bounded by the high-water mark plus one read.
    assert!(mux.buffered_bytes() <= 32 * 1024 + 64 * 1024 + 32 * 1024, "{}", mux.buffered_bytes());
    client.send(Frame::Reset { stream: 1, code: reset_code::CANCELLED, reason: String::new() });
    mux.close_default();
}

#[tokio::test]
async fn text_frames_are_a_protocol_error() {
    let (socket, fake, mut client) = pair(false, false);
    let mux = ServerMux::start(socket, policy(), quiet());
    let _ = client.events.send(SocketEvent::Text("not-binary-frame".into()));
    let closed = tokio::time::timeout(WAIT, mux.closed()).await.unwrap();
    assert_eq!(closed.code, 1002);
    assert_eq!(closed.reason, "Text WebSocket frames are not permitted on browser stream tunnel.");
    assert_eq!(
        client.recv().await,
        Frame::GoAway { code: reset_code::PROTOCOL_ERROR, reason: "Text WebSocket frames are not permitted on browser stream tunnel.".into() }
    );
    assert_eq!(fake.state.lock().closed, Some((1002, "Text WebSocket frames are not permitted on browser stream tunnel.".into())));
}

#[tokio::test]
async fn policy_refusals_and_failed_connects_reset_the_stream_with_their_reason() {
    let reserved: crate::browser::egress::ReservedPorts = Arc::new(|| std::collections::HashSet::from([4096u16]));
    let policy = Policy::new(PolicyOptions { allow_private_lan: Some(false), reserved_local_ports: Some(reserved), ..Default::default() });
    let (socket, _fake, mut client) = pair(false, false);
    let mux = ServerMux::start(socket, policy, quiet());
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let refused_port = closed.local_addr().unwrap().port();
    drop(closed);
    let cases = [
        (open(1, "127.0.0.1", 22, 4096), reset_code::POLICY_DENIED, "Target blocked by egress policy: protected local port.".to_string()),
        (open(3, "127.0.0.1", 4096, 4096), reset_code::POLICY_DENIED, "Target blocked by egress policy: protected local port.".into()),
        (open(5, "169.254.169.254", 80, 4096), reset_code::POLICY_DENIED, "Target blocked by egress policy: reserved target address.".into()),
        (open(7, "metadata.google.internal", 80, 4096), reset_code::POLICY_DENIED, "Target blocked by egress policy: metadata target.".into()),
        (
            open(9, "10.0.0.1", 8080, 4096),
            reset_code::POLICY_DENIED,
            "Target blocked by egress policy: private network target is not authorized.".into(),
        ),
        (open(11, "::", 80, 4096), reset_code::POLICY_DENIED, "Target blocked by egress policy: reserved target address.".into()),
        (open(13, "fe80::1%eth0", 80, 4096), reset_code::POLICY_DENIED, "Target blocked by egress policy: reserved target address.".into()),
        (open(15, "127.0.0.1", refused_port, 4096), reset_code::CONNECT_FAILED, format!("connect ECONNREFUSED 127.0.0.1:{refused_port}")),
    ];
    for (frame, code, reason) in cases {
        let Frame::Open { stream, .. } = frame else { unreachable!() };
        client.send(frame);
        assert_eq!(client.recv().await, Frame::Reset { stream, code, reason });
    }
    until("no streams", || mux.active_streams() == 0).await;
    mux.close_default();
}

/// A public name is allowed and pinned; the connector stands in for the connection, so nothing leaves the machine.
#[tokio::test]
async fn a_public_target_is_allowed_through_an_injected_resolver_and_connector() {
    let resolve: crate::browser::egress::Resolver = Arc::new(|host: String| {
        Box::pin(async move {
            Ok(match host.as_str() {
                "public.example" => vec![Resolved { address: "93.184.216.34".into(), family: 4 }],
                _ => vec![Resolved { address: "93.184.216.34".into(), family: 4 }, Resolved { address: "10.0.0.2".into(), family: 4 }],
            })
        })
    });
    let pins = crate::browser::egress::PinStore::new();
    // Private addresses are allowed here, so the mixed answer is refused for mixing rather than for its private half.
    let policy = Policy::new(PolicyOptions {
        allow_private_lan: Some(true),
        resolve: Some(resolve),
        pin_store: Some(pins.clone()),
        ..Default::default()
    });
    let connector: Connector = Arc::new(|host, port, policy, cancel, _timeout| {
        Box::pin(async move {
            policy.resolve_target(&host, port, Some(&cancel)).await?;
            Ok(loopback())
        })
    });
    let (socket, _fake, mut client) = pair(false, false);
    let mux = ServerMux::start(socket, policy, MuxOptions { connect: Some(connector), ..quiet() });
    client.send(open(1, "public.example", 443, 4096));
    assert!(matches!(client.recv().await, Frame::Opened { stream: 1, .. }));
    assert_eq!(pins.get("public.example"), Some(crate::browser::egress::AddressClass::Public));
    client.send(Frame::Data { stream: 1, data: b"hello".to_vec() });
    assert_eq!(client.recv().await, Frame::Data { stream: 1, data: b"hello".to_vec() });
    client.send(open(3, "mixed.example", 443, 4096));
    assert_eq!(
        client.recv().await,
        Frame::Reset { stream: 3, code: reset_code::POLICY_DENIED, reason: "Target blocked by egress policy: mixed address classes.".into() }
    );
    mux.close_default();
}

#[tokio::test]
async fn protocol_violations_end_the_tunnel_with_a_goaway() {
    for (frames, reason) in [
        (vec![wire::encode(&open(1, "localhost", 5173, 4096)).unwrap(), wire::encode(&open(1, "localhost", 5173, 4096)).unwrap()], "Duplicate streamID 1."),
        (vec![wire::encode(&Frame::Opened { stream: 1, initial_window: 4096 }).unwrap()], "Client may not send OPENED frames."),
        (vec![vec![1, 2, 3]], "Frame too short: 3 bytes."),
    ] {
        let connector: Connector = Arc::new(|_, _, _, _, _| Box::pin(futures::future::pending()));
        let (socket, fake, mut client) = pair(false, false);
        let mux = ServerMux::start(socket, policy(), MuxOptions { connect: Some(connector), ..quiet() });
        for frame in frames {
            let _ = client.events.send(SocketEvent::Binary(frame));
        }
        let closed = tokio::time::timeout(WAIT, mux.closed()).await.unwrap();
        assert_eq!((closed.code, closed.reason.as_str()), (1002, reason));
        assert_eq!(client.recv().await, Frame::GoAway { code: reset_code::PROTOCOL_ERROR, reason: reason.into() });
        assert_eq!(fake.state.lock().closed, Some((1002, reason.to_string())));
    }
}

#[tokio::test]
async fn stream_limits_reset_extra_streams() {
    let connector: Connector = Arc::new(|_, _, _, _, _| Box::pin(async { Ok(loopback()) }));
    let (socket, _fake, mut client) = pair(false, false);
    let mux = ServerMux::start(socket, policy(), MuxOptions { max_streams: Some(1), connect: Some(connector.clone()), ..quiet() });
    client.send(open(1, "localhost", 5173, 4096));
    assert!(matches!(client.recv().await, Frame::Opened { stream: 1, .. }));
    client.send(open(2, "localhost", 5173, 4096));
    assert_eq!(
        client.recv().await,
        Frame::Reset { stream: 2, code: reset_code::LIMIT_EXCEEDED, reason: "Browser attachment stream limit exceeded.".into() }
    );
    mux.close_default();

    let limits = GlobalLimits::new(1, 1, 1024 * 1024);
    let (socket, _fake, mut client) = pair(false, false);
    let mux = ServerMux::start(socket, policy(), MuxOptions { global_limits: Some(limits.clone()), connect: Some(connector), ..quiet() });
    client.send(open(1, "localhost", 5173, 4096));
    assert!(matches!(client.recv().await, Frame::Opened { stream: 1, .. }));
    client.send(open(3, "localhost", 5173, 4096));
    assert_eq!(
        client.recv().await,
        Frame::Reset { stream: 3, code: reset_code::LIMIT_EXCEEDED, reason: "Server browser stream capacity reached.".into() }
    );
    mux.close_default();
    tokio::time::timeout(WAIT, mux.closed()).await.unwrap();
    until("released limits", || limits.usage() == (0, 0, 0)).await;
}

#[tokio::test]
async fn flow_control_violations_reset_the_stream() {
    let connector: Connector = Arc::new(|_, _, _, _, _| Box::pin(async { Ok(loopback()) }));
    let (socket, _fake, mut client) = pair(false, false);
    let mux = ServerMux::start(socket, policy(), MuxOptions { stream_window_bytes: Some(4096), connect: Some(connector), ..quiet() });
    client.send(open(1, "localhost", 5173, 4096));
    assert_eq!(client.recv().await, Frame::Opened { stream: 1, initial_window: 4096 });
    client.send(Frame::Data { stream: 1, data: vec![0; 4097] });
    assert_eq!(
        client.recv().await,
        Frame::Reset { stream: 1, code: reset_code::PROTOCOL_ERROR, reason: "Stream receive window exceeded.".into() }
    );
    client.send(open(3, "localhost", 5173, wire::MAX_STREAM_WINDOW_BYTES));
    assert!(matches!(client.recv().await, Frame::Opened { stream: 3, .. }));
    client.send(Frame::WindowUpdate { stream: 3, delta: 1 });
    assert_eq!(client.recv().await, Frame::Reset { stream: 3, code: reset_code::PROTOCOL_ERROR, reason: "Send window overflow.".into() });
    // Frames for unknown streams are ignored.
    client.send(Frame::Data { stream: 99, data: vec![1] });
    client.send(Frame::Fin { stream: 99 });
    client.send(Frame::Ping { token: [9; 8] });
    assert_eq!(client.recv().await, Frame::Pong { token: [9; 8] });
    mux.close_default();
}

#[tokio::test]
async fn a_silent_peer_times_out_and_pings_are_sent_meanwhile() {
    let (socket, fake, mut client) = pair(false, false);
    let mux = ServerMux::start(
        socket,
        policy(),
        MuxOptions { heartbeat_interval: Some(Duration::from_millis(40)), heartbeat_timeout: Some(Duration::from_millis(150)), ..quiet() },
    );
    assert!(matches!(client.recv().await, Frame::Ping { .. }));
    let closed = tokio::time::timeout(WAIT, mux.closed()).await.unwrap();
    assert_eq!((closed.code, closed.reason.as_str()), (1001, "heartbeat timeout"));
    let state = fake.state.lock();
    assert!(state.terminated);
    assert!(state.pings >= 1);
}

#[tokio::test]
async fn closing_sends_a_goaway_and_closes_the_socket() {
    let (socket, fake, mut client) = pair(false, false);
    let mux = ServerMux::start(socket, policy(), quiet());
    mux.close(CLOSE_ATTACHMENT_REPLACED, "replaced");
    let closed = tokio::time::timeout(WAIT, mux.closed()).await.unwrap();
    assert_eq!(closed, CloseInfo { code: CLOSE_ATTACHMENT_REPLACED, reason: "replaced".into(), replaced: true });
    assert_eq!(client.recv().await, Frame::GoAway { code: reset_code::ATTACHMENT_CLOSED, reason: "replaced".into() });
    assert_eq!(fake.state.lock().closed, Some((4002, "replaced".into())));

    // A peer's GOAWAY or close ends it too.
    let (socket, _fake, client) = pair(false, false);
    let mux = ServerMux::start(socket, policy(), quiet());
    client.send(Frame::GoAway { code: reset_code::CANCELLED, reason: String::new() });
    assert_eq!(tokio::time::timeout(WAIT, mux.closed()).await.unwrap().reason, "peer goaway");
    let (socket, _fake, client) = pair(false, false);
    let mux = ServerMux::start(socket, policy(), quiet());
    let _ = client.events.send(SocketEvent::Close { code: 1000, reason: "client closed".into() });
    assert_eq!(tokio::time::timeout(WAIT, mux.closed()).await.unwrap().code, 1000);
}

#[test]
fn the_configuration_clamps_like_upstream() {
    let cfg = resolve(&MuxOptions::default());
    assert_eq!(cfg.stream_window, 1536 * 1024);
    assert_eq!(cfg.credit_batch, 256 * 1024);
    assert_eq!(cfg.frame_chunk, 16 * 1024);
    assert_eq!(cfg.max_ws_buffered, 256 * 1024);
    assert_eq!((cfg.max_streams, cfg.max_pending_connects, cfg.max_attachment_buffered), (128, 32, 8 * 1024 * 1024));
    assert_eq!((cfg.high_water, cfg.low_water), (256 * 1024, 128 * 1024));
    let small = resolve(&MuxOptions { stream_window_bytes: Some(1), frame_chunk_bytes: Some(1), credit_batch_bytes: Some(0), ..Default::default() });
    assert_eq!((small.stream_window, small.frame_chunk, small.credit_batch), (4096, 1024, 1));
    assert_eq!(js_slice("héllo", 2), "hé");
}
