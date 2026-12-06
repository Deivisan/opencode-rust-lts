//! The server half of `StreamMux` (2.4.5 `plugin-browser/src/stream-mux.ts`, `createServerMux`): owns the binary
//! WebSocket of one live desktop browser attachment and the target TCP sockets its streams open.
//!
//! - Each `OPEN` connects through the egress policy ([`super::egress`]); a refusal answers `RESET POLICY_DENIED`, any
//!   other failure `RESET CONNECT_FAILED`, with the error's text.
//! - Flow control is by credit: each side may send as many DATA bytes as the other's window allows and returns credit
//!   in batches (`WINDOW_UPDATE`) once the bytes reached the target. A target that outruns the desktop is paused.
//! - Half-close with `FIN` both ways; `RESET` cancels a stream; a stream whose two FINs crossed is closed.
//! - Caps: 128 streams, 32 pending connects and 8 MiB buffered per attachment, and the process-wide
//!   [`GlobalLimits`].
//! - One writer: control frames first, then one bounded DATA frame per writable stream in turn, and no DATA while the
//!   WebSocket holds 256 KiB unsent, so a bulk download cannot bury interactive traffic.
//! - Heartbeat: a WebSocket ping and a `PING` frame every 25 s; a peer silent for 60 s is dropped.
//!
//! Upstream's mux is callback-driven on one thread; here one task owns all state and reacts to the socket, the
//! target sockets' reader and writer tasks, send completions and timers, in the order they happen.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::egress::{EgressError, Policy, TargetIo};
use super::gateway::{CLOSE_ATTACHMENT_CLOSED, CLOSE_ATTACHMENT_REPLACED, GlobalLimits};
use super::stream_wire::{self as wire, Frame, reset_code};

/// `WebSocket.OPEN`.
pub const WS_OPEN: u8 = 1;
const MAX_INFLIGHT_WS_SENDS: usize = 16;
const DRAIN_RETRY: Duration = Duration::from_millis(4);
const READ_CHUNK_BYTES: usize = 64 * 1024;

/// What the WebSocket reports (`onMessage`, `onPong`, `onClose`, `onError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketEvent {
    Binary(Vec<u8>),
    Text(String),
    Pong,
    Close { code: u16, reason: String },
    Error(String),
}

/// Called once a sent frame was written, with the write's error.
pub type Written = Box<dyn FnOnce(Option<String>) + Send>;

/// `BinarySocket`: the upgraded WebSocket as the server hands it over.
pub trait BinarySocket: Send + Sync + 'static {
    fn ready_state(&self) -> u8;
    fn buffered_amount(&self) -> usize;
    fn send(&self, data: Vec<u8>, written: Option<Written>);
    fn ping(&self);
    fn close(&self, code: u16, reason: &str);
    fn terminate(&self);
}

/// A socket and its events.
pub struct Socket {
    pub io: Arc<dyn BinarySocket>,
    pub events: mpsc::UnboundedReceiver<SocketEvent>,
}

/// A connector (`connect` in `ServerMuxOptions`): tests inject one; the default is
/// [`super::egress::resolve_and_connect`].
pub type Connector = Arc<
    dyn Fn(String, u16, Arc<Policy>, CancellationToken, Duration) -> BoxFuture<'static, Result<Box<dyn TargetIo>, EgressError>>
        + Send
        + Sync,
>;

/// `ServerMuxOptions`. `None` takes upstream's default; a zero heartbeat interval turns the timer off.
#[derive(Default, Clone)]
pub struct MuxOptions {
    pub stream_window_bytes: Option<u32>,
    pub credit_batch_bytes: Option<u32>,
    pub frame_chunk_bytes: Option<usize>,
    pub max_ws_buffered_bytes: Option<usize>,
    pub max_streams: Option<usize>,
    pub max_pending_connects: Option<usize>,
    pub max_attachment_buffered_bytes: Option<usize>,
    pub stream_outbound_high_water_bytes: Option<usize>,
    pub heartbeat_interval: Option<Duration>,
    pub heartbeat_timeout: Option<Duration>,
    pub global_limits: Option<Arc<GlobalLimits>>,
    pub connect_timeout: Option<Duration>,
    pub connect: Option<Connector>,
}

struct Config {
    stream_window: u32,
    credit_batch: u32,
    frame_chunk: usize,
    max_ws_buffered: usize,
    max_streams: usize,
    max_pending_connects: usize,
    max_attachment_buffered: usize,
    high_water: usize,
    low_water: usize,
    heartbeat_interval: Duration,
    heartbeat_timeout: Duration,
    limits: Arc<GlobalLimits>,
    connect_timeout: Duration,
}

/// `resolveConfig`.
fn resolve(options: &MuxOptions) -> Config {
    let stream_window = options.stream_window_bytes.unwrap_or(wire::DEFAULT_STREAM_WINDOW_BYTES).clamp(4096, wire::MAX_STREAM_WINDOW_BYTES);
    let credit_batch = options.credit_batch_bytes.unwrap_or((256 * 1024).min(stream_window / 4)).min(stream_window).max(1);
    let frame_chunk = options.frame_chunk_bytes.unwrap_or(wire::FRAME_DATA_CHUNK_BYTES).clamp(1024, wire::MAX_FRAME_PAYLOAD_BYTES);
    let max_ws_buffered = options.max_ws_buffered_bytes.unwrap_or(wire::MAX_WS_BUFFERED_BYTES).max(frame_chunk);
    let max_streams = options.max_streams.unwrap_or(wire::MAX_STREAMS_PER_ATTACHMENT).max(1);
    let max_pending_connects = options.max_pending_connects.unwrap_or(wire::MAX_PENDING_CONNECTS_PER_ATTACHMENT).max(1);
    let max_attachment_buffered =
        options.max_attachment_buffered_bytes.unwrap_or(wire::MAX_ATTACHMENT_BUFFERED_BYTES).max(stream_window as usize);
    let high_water = options.stream_outbound_high_water_bytes.unwrap_or((256 * 1024).min(stream_window as usize)).max(frame_chunk);
    Config {
        stream_window,
        credit_batch,
        frame_chunk,
        max_ws_buffered,
        max_streams,
        max_pending_connects,
        max_attachment_buffered,
        high_water,
        low_water: (high_water / 2).max(frame_chunk),
        heartbeat_interval: options.heartbeat_interval.unwrap_or(Duration::from_secs(25)),
        heartbeat_timeout: options.heartbeat_timeout.unwrap_or(Duration::from_secs(60)),
        limits: options.global_limits.clone().unwrap_or_else(default_limits),
        connect_timeout: options.connect_timeout.unwrap_or(Duration::from_secs(10)),
    }
}

/// `defaultGlobalLimits`, shared by every mux that is not given its own.
fn default_limits() -> Arc<GlobalLimits> {
    static LIMITS: std::sync::LazyLock<Arc<GlobalLimits>> = std::sync::LazyLock::new(GlobalLimits::default_limits);
    LIMITS.clone()
}

/// `MuxCloseInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseInfo {
    pub code: u16,
    pub reason: String,
    pub replaced: bool,
}

/// `ServerMux`: a handle on the task that runs it.
pub struct ServerMux {
    tx: mpsc::UnboundedSender<Internal>,
    closed: watch::Receiver<Option<CloseInfo>>,
    active: Arc<AtomicUsize>,
    buffered: Arc<AtomicUsize>,
}

impl ServerMux {
    /// `createServerMux(socket, { policy, ... })`. Must run inside a Tokio runtime.
    pub fn start(socket: Socket, policy: Arc<Policy>, options: MuxOptions) -> Arc<ServerMux> {
        let cfg = resolve(&options);
        let connect = options.connect.clone().unwrap_or_else(default_connector);
        let (tx, rx) = mpsc::unbounded_channel();
        let (closed_tx, closed) = watch::channel(None);
        let active = Arc::new(AtomicUsize::new(0));
        let buffered = Arc::new(AtomicUsize::new(0));
        let state = State {
            io: socket.io,
            cfg,
            policy,
            connect,
            tx: tx.clone(),
            closed_tx,
            closed: false,
            attachment_bytes: 0,
            pending_connects: 0,
            streams: HashMap::new(),
            serial: 0,
            control: VecDeque::new(),
            round_robin: VecDeque::new(),
            writer_closed: false,
            in_flight: 0,
            pumping: false,
            drain_at: None,
            last_heard: Instant::now(),
            active: active.clone(),
            buffered: buffered.clone(),
        };
        tokio::spawn(state.run(socket.events, rx));
        Arc::new(ServerMux { tx, closed, active, buffered })
    }

    /// `close(code, reason)`: a best-effort `GOAWAY ATTACHMENT_CLOSED`, then the socket closes and every target
    /// socket with it.
    pub fn close(&self, code: u16, reason: &str) {
        let _ = self.tx.send(Internal::Close { code, reason: reason.to_string() });
    }

    /// `close()` with its defaults.
    pub fn close_default(&self) {
        self.close(CLOSE_ATTACHMENT_CLOSED, "attachment closed");
    }

    /// `closed`: how the mux ended.
    pub async fn closed(&self) -> CloseInfo {
        let mut rx = self.closed.clone();
        loop {
            if let Some(info) = rx.borrow_and_update().clone() {
                return info;
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone().unwrap_or(CloseInfo { code: 1006, reason: String::new(), replaced: false });
            }
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.borrow().is_some()
    }

    pub fn active_streams(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    pub fn buffered_bytes(&self) -> usize {
        self.buffered.load(Ordering::SeqCst)
    }
}

fn default_connector() -> Connector {
    Arc::new(|host, port, policy, cancel, timeout| {
        Box::pin(async move {
            let stream = super::egress::resolve_and_connect(&host, port, &policy, &cancel, timeout).await?;
            Ok(Box::new(stream) as Box<dyn TargetIo>)
        })
    })
}

/// `string.slice(0, n)`: the first `n` UTF-16 units.
fn js_slice(text: &str, n: usize) -> String {
    if text.len() <= n {
        return text.to_string();
    }
    let units: Vec<u16> = text.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

enum Internal {
    Close { code: u16, reason: String },
    Connected { id: u32, serial: u64, result: Result<Box<dyn TargetIo>, EgressError> },
    /// A target chunk; the reader waits for `ack` before it reads again, as a paused Node socket emits no more data.
    Data { id: u32, serial: u64, bytes: Vec<u8>, ack: oneshot::Sender<()> },
    End { id: u32, serial: u64 },
    Error { id: u32, serial: u64, message: String },
    WriteDone { id: u32, serial: u64, len: usize, error: Option<String> },
    SendDone(Option<String>),
}

enum WriteCmd {
    Data(Vec<u8>),
    End,
}

#[derive(PartialEq, Eq)]
enum Status {
    Connecting,
    Open,
}

struct Stream {
    serial: u64,
    status: Status,
    /// Aborts the connect and destroys the target socket.
    cancel: CancellationToken,
    writer: Option<mpsc::UnboundedSender<WriteCmd>>,
    pause: Option<watch::Sender<bool>>,
    send_window: u64,
    recv_window: u64,
    consumed_since_credit: u64,
    inbound_pending: usize,
    outbound: VecDeque<Vec<u8>>,
    outbound_offset: usize,
    outbound_bytes: usize,
    fin_pending: bool,
    fin_sent: bool,
    inbound_fin: bool,
    paused: bool,
    in_round_robin: bool,
}

impl Stream {
    fn has_writable_output(&self) -> bool {
        if self.status != Status::Open {
            return false;
        }
        if self.outbound_bytes > 0 && self.send_window > 0 {
            return true;
        }
        self.outbound_bytes == 0 && self.fin_pending && !self.fin_sent
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if let Some(pause) = &self.pause {
            let _ = pause.send(paused);
        }
    }
}

struct State {
    io: Arc<dyn BinarySocket>,
    cfg: Config,
    policy: Arc<Policy>,
    connect: Connector,
    tx: mpsc::UnboundedSender<Internal>,
    closed_tx: watch::Sender<Option<CloseInfo>>,
    closed: bool,
    attachment_bytes: usize,
    pending_connects: usize,
    streams: HashMap<u32, Stream>,
    serial: u64,
    // The frame writer.
    control: VecDeque<Vec<u8>>,
    round_robin: VecDeque<u32>,
    writer_closed: bool,
    in_flight: usize,
    pumping: bool,
    drain_at: Option<tokio::time::Instant>,
    // The heartbeat.
    last_heard: Instant,
    active: Arc<AtomicUsize>,
    buffered: Arc<AtomicUsize>,
}

impl State {
    async fn run(mut self, mut events: mpsc::UnboundedReceiver<SocketEvent>, mut rx: mpsc::UnboundedReceiver<Internal>) {
        let interval = self.cfg.heartbeat_interval;
        let mut heartbeat = (!interval.is_zero()).then(|| tokio::time::interval_at(tokio::time::Instant::now() + interval, interval));
        while !self.closed {
            let drain_at = self.drain_at;
            tokio::select! {
                event = events.recv() => match event {
                    Some(event) => self.on_socket(event),
                    None => self.shutdown(1006, "", false),
                },
                Some(message) = rx.recv() => self.on_internal(message),
                _ = async { heartbeat.as_mut().expect("heartbeat").tick().await }, if heartbeat.is_some() => self.on_heartbeat(),
                _ = tokio::time::sleep_until(drain_at.unwrap_or_else(tokio::time::Instant::now)), if drain_at.is_some() => {
                    self.drain_at = None;
                    self.pump();
                }
            }
            self.active.store(self.streams.len(), Ordering::SeqCst);
            self.buffered.store(self.attachment_bytes, Ordering::SeqCst);
        }
    }

    // ---- frame writer (`createFrameWriter`) ----

    fn schedule_drain_check(&mut self) {
        if self.writer_closed || self.drain_at.is_some() {
            return;
        }
        self.drain_at = Some(tokio::time::Instant::now() + DRAIN_RETRY);
    }

    fn pump(&mut self) {
        if self.writer_closed || self.pumping || self.io.ready_state() != WS_OPEN {
            return;
        }
        self.pumping = true;
        while !self.writer_closed && self.io.ready_state() == WS_OPEN && self.in_flight < MAX_INFLIGHT_WS_SENDS {
            let buffered = self.io.buffered_amount();
            // Control frames may go up to twice the cap, so neither side deadlocks waiting for credit.
            if !self.control.is_empty() && (self.in_flight == 0 || buffered < self.cfg.max_ws_buffered * 2) {
                let frame = self.control.pop_front().expect("a control frame");
                self.send_one(frame);
                continue;
            }
            if buffered >= self.cfg.max_ws_buffered {
                self.schedule_drain_check();
                break;
            }
            let Some(id) = self.round_robin.pop_front() else { break };
            if let Some(stream) = self.streams.get_mut(&id) {
                stream.in_round_robin = false;
            }
            let frame = self.next_outbound_frame(id);
            if let Some(stream) = self.streams.get_mut(&id)
                && stream.has_writable_output()
                && !stream.in_round_robin
            {
                stream.in_round_robin = true;
                self.round_robin.push_back(id);
            }
            if let Some(frame) = frame {
                self.send_one(frame);
            }
        }
        self.pumping = false;
    }

    fn send_one(&mut self, frame: Vec<u8>) {
        self.in_flight += 1;
        let tx = self.tx.clone();
        self.io.send(
            frame,
            Some(Box::new(move |error| {
                let _ = tx.send(Internal::SendDone(error));
            })),
        );
    }

    fn enqueue_control(&mut self, frame: Frame) {
        if self.writer_closed {
            return;
        }
        self.control.push_back(wire::encode_ok(&frame));
        self.pump();
    }

    fn mark_writable(&mut self, id: u32) {
        if self.writer_closed {
            return;
        }
        let Some(stream) = self.streams.get_mut(&id) else { return };
        if stream.in_round_robin || !stream.has_writable_output() {
            return;
        }
        stream.in_round_robin = true;
        self.round_robin.push_back(id);
        self.pump();
    }

    fn close_writer(&mut self) {
        self.writer_closed = true;
        self.control.clear();
        self.round_robin.clear();
        self.drain_at = None;
    }

    // ---- buffers ----

    fn reserve_bytes(&mut self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        if self.attachment_bytes + bytes > self.cfg.max_attachment_buffered {
            return false;
        }
        if !self.cfg.limits.try_reserve_bytes(bytes) {
            return false;
        }
        self.attachment_bytes += bytes;
        true
    }

    fn release_bytes(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        self.attachment_bytes = self.attachment_bytes.saturating_sub(bytes);
        self.cfg.limits.release_bytes(bytes);
    }

    // ---- streams ----

    fn cleanup_stream(&mut self, id: u32, reset: Option<(u16, String)>) {
        let Some(stream) = self.streams.remove(&id) else { return };
        self.round_robin.retain(|x| *x != id);
        self.cfg.limits.release_stream();
        if stream.status == Status::Connecting {
            self.pending_connects = self.pending_connects.saturating_sub(1);
            self.cfg.limits.release_pending_connect();
        }
        self.release_bytes(stream.inbound_pending);
        self.release_bytes(stream.outbound_bytes);
        stream.cancel.cancel();
        if let Some((code, reason)) = reset
            && !self.closed
        {
            self.enqueue_control(Frame::Reset { stream: id, code, reason });
        }
    }

    fn maybe_finish_stream(&mut self, id: u32) {
        if let Some(stream) = self.streams.get(&id)
            && stream.status == Status::Open
            && stream.inbound_fin
            && stream.fin_sent
        {
            self.cleanup_stream(id, None);
        }
    }

    fn next_outbound_frame(&mut self, id: u32) -> Option<Vec<u8>> {
        let frame_chunk = self.cfg.frame_chunk;
        let low_water = self.cfg.low_water;
        let stream = self.streams.get_mut(&id)?;
        if stream.status != Status::Open {
            return None;
        }
        if stream.outbound_bytes > 0 && stream.send_window > 0 {
            let max_take = frame_chunk.min(stream.send_window as usize);
            let head = stream.outbound.front().expect("outbound bytes");
            let available = head.len() - stream.outbound_offset;
            let bytes = if available <= max_take {
                let head = stream.outbound.pop_front().expect("outbound bytes");
                let offset = std::mem::take(&mut stream.outbound_offset);
                if offset == 0 { head } else { head[offset..].to_vec() }
            } else {
                let bytes = head[stream.outbound_offset..stream.outbound_offset + max_take].to_vec();
                stream.outbound_offset += max_take;
                bytes
            };
            stream.outbound_bytes -= bytes.len();
            stream.send_window -= bytes.len() as u64;
            if stream.paused && stream.outbound_bytes <= low_water && stream.send_window > 0 {
                stream.set_paused(false);
            }
            self.release_bytes(bytes.len());
            return Some(wire::encode_ok(&Frame::Data { stream: id, data: bytes }));
        }
        if stream.outbound_bytes == 0 && stream.fin_pending && !stream.fin_sent {
            stream.fin_sent = true;
            let encoded = wire::encode_ok(&Frame::Fin { stream: id });
            self.maybe_finish_stream(id);
            return Some(encoded);
        }
        None
    }

    fn protocol_fail(&mut self, reason: &str) {
        if self.closed {
            return;
        }
        self.enqueue_control(Frame::GoAway { code: reset_code::PROTOCOL_ERROR, reason: reason.to_string() });
        self.shutdown(1002, reason, false);
    }

    fn handle_open(&mut self, id: u32, host: String, port: u16, initial_window: u32) {
        if self.streams.contains_key(&id) {
            self.protocol_fail(&format!("Duplicate streamID {id}."));
            return;
        }
        let limit = |reason: &str| Frame::Reset { stream: id, code: reset_code::LIMIT_EXCEEDED, reason: reason.to_string() };
        if self.streams.len() >= self.cfg.max_streams || self.pending_connects >= self.cfg.max_pending_connects {
            self.enqueue_control(limit("Browser attachment stream limit exceeded."));
            return;
        }
        if !self.cfg.limits.try_acquire_stream() {
            self.enqueue_control(limit("Server browser stream capacity reached."));
            return;
        }
        if !self.cfg.limits.try_acquire_pending_connect() {
            self.cfg.limits.release_stream();
            self.enqueue_control(limit("Server pending connect capacity reached."));
            return;
        }
        self.pending_connects += 1;
        self.serial += 1;
        let serial = self.serial;
        let cancel = CancellationToken::new();
        self.streams.insert(
            id,
            Stream {
                serial,
                status: Status::Connecting,
                cancel: cancel.clone(),
                writer: None,
                pause: None,
                send_window: initial_window as u64,
                recv_window: self.cfg.stream_window as u64,
                consumed_since_credit: 0,
                inbound_pending: 0,
                outbound: VecDeque::new(),
                outbound_offset: 0,
                outbound_bytes: 0,
                fin_pending: false,
                fin_sent: false,
                inbound_fin: false,
                paused: false,
                in_round_robin: false,
            },
        );
        let connecting = (self.connect)(host, port, self.policy.clone(), cancel, self.cfg.connect_timeout);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = connecting.await;
            let _ = tx.send(Internal::Connected { id, serial, result });
        });
    }

    fn live(&self, id: u32, serial: u64) -> bool {
        !self.closed && self.streams.get(&id).is_some_and(|s| s.serial == serial && s.status == Status::Open)
    }

    fn on_connected(&mut self, id: u32, serial: u64, result: Result<Box<dyn TargetIo>, EgressError>) {
        let connecting = !self.closed && self.streams.get(&id).is_some_and(|s| s.serial == serial && s.status == Status::Connecting);
        match result {
            Ok(target) => {
                if !connecting {
                    return;
                }
                self.pending_connects = self.pending_connects.saturating_sub(1);
                self.cfg.limits.release_pending_connect();
                let (pause_tx, pause_rx) = watch::channel(false);
                let (write_tx, write_rx) = mpsc::unbounded_channel();
                let stream = self.streams.get_mut(&id).expect("a connecting stream");
                stream.status = Status::Open;
                stream.writer = Some(write_tx);
                stream.pause = Some(pause_tx);
                let (window, cancel) = (stream.recv_window as u32, stream.cancel.clone());
                self.enqueue_control(Frame::Opened { stream: id, initial_window: window });
                let (read, write) = tokio::io::split(target);
                tokio::spawn(read_target(read, pause_rx, cancel.clone(), self.tx.clone(), id, serial));
                tokio::spawn(write_target(write, write_rx, cancel, self.tx.clone(), id, serial));
            }
            Err(error) => {
                if !connecting {
                    return;
                }
                let code = if error.is_denied() { reset_code::POLICY_DENIED } else { reset_code::CONNECT_FAILED };
                self.cleanup_stream(id, Some((code, js_slice(error.message(), 200))));
            }
        }
    }

    fn on_target_data(&mut self, id: u32, serial: u64, bytes: Vec<u8>) {
        if !self.live(id, serial) {
            return;
        }
        let len = bytes.len();
        if !self.reserve_bytes(len) {
            self.cleanup_stream(id, Some((reset_code::LIMIT_EXCEEDED, "Attachment buffer limit exceeded.".into())));
            return;
        }
        let high_water = self.cfg.high_water;
        let stream = self.streams.get_mut(&id).expect("a live stream");
        stream.outbound.push_back(bytes);
        stream.outbound_bytes += len;
        if stream.outbound_bytes >= high_water || stream.send_window == 0 {
            stream.set_paused(true);
        }
        self.mark_writable(id);
    }

    fn handle_data(&mut self, id: u32, data: Vec<u8>) {
        let Some(stream) = self.streams.get(&id) else { return };
        if stream.status != Status::Open || stream.writer.is_none() || stream.inbound_fin {
            self.cleanup_stream(id, Some((reset_code::PROTOCOL_ERROR, "DATA on non-writable stream.".into())));
            return;
        }
        let len = data.len();
        if len as u64 > stream.recv_window {
            self.cleanup_stream(id, Some((reset_code::PROTOCOL_ERROR, "Stream receive window exceeded.".into())));
            return;
        }
        if !self.reserve_bytes(len) {
            self.cleanup_stream(id, Some((reset_code::LIMIT_EXCEEDED, "Attachment inbound buffer limit exceeded.".into())));
            return;
        }
        let stream = self.streams.get_mut(&id).expect("an open stream");
        stream.recv_window -= len as u64;
        stream.inbound_pending += len;
        // The shared reader never waits: the bytes go to the target's writer, and credit returns once written.
        if let Some(writer) = &stream.writer {
            let _ = writer.send(WriteCmd::Data(data));
        }
    }

    fn on_write_done(&mut self, id: u32, serial: u64, len: usize, error: Option<String>) {
        let Some(stream) = self.streams.get_mut(&id).filter(|s| s.serial == serial) else { return };
        let release = stream.inbound_pending >= len;
        if release {
            stream.inbound_pending -= len;
        }
        if release {
            self.release_bytes(len);
        }
        if self.closed {
            return;
        }
        if let Some(error) = error {
            self.cleanup_stream(id, Some((reset_code::INTERNAL_ERROR, js_slice(&error, 200))));
            return;
        }
        let batch = self.cfg.credit_batch as u64;
        let stream = self.streams.get_mut(&id).expect("a live stream");
        stream.consumed_since_credit += len as u64;
        if !stream.inbound_fin && stream.consumed_since_credit >= batch {
            let delta = std::mem::take(&mut stream.consumed_since_credit);
            stream.recv_window += delta;
            self.enqueue_control(Frame::WindowUpdate { stream: id, delta: delta as u32 });
        }
    }

    fn handle_window_update(&mut self, id: u32, delta: u32) {
        let Some(stream) = self.streams.get_mut(&id) else { return };
        if stream.send_window + delta as u64 > wire::MAX_STREAM_WINDOW_BYTES as u64 {
            self.cleanup_stream(id, Some((reset_code::PROTOCOL_ERROR, "Send window overflow.".into())));
            return;
        }
        stream.send_window += delta as u64;
        if stream.status == Status::Open {
            self.mark_writable(id);
            let low_water = self.cfg.low_water;
            if let Some(stream) = self.streams.get_mut(&id)
                && stream.paused
                && stream.outbound_bytes <= low_water
                && stream.send_window > 0
            {
                stream.set_paused(false);
            }
        }
    }

    fn handle_fin(&mut self, id: u32) {
        let Some(stream) = self.streams.get_mut(&id) else { return };
        if stream.status != Status::Open || stream.writer.is_none() || stream.inbound_fin {
            return;
        }
        stream.inbound_fin = true;
        if let Some(writer) = &stream.writer {
            let _ = writer.send(WriteCmd::End);
        }
        self.maybe_finish_stream(id);
    }

    fn on_socket(&mut self, event: SocketEvent) {
        if self.closed {
            return;
        }
        match event {
            SocketEvent::Binary(raw) => {
                self.last_heard = Instant::now();
                let frame = match wire::decode(&raw) {
                    Ok(frame) => frame,
                    Err(error) => return self.protocol_fail(&error.0),
                };
                match frame {
                    Frame::Open { stream, host, port, initial_window } => self.handle_open(stream, host, port, initial_window),
                    Frame::Data { stream, data } => self.handle_data(stream, data),
                    Frame::WindowUpdate { stream, delta } => self.handle_window_update(stream, delta),
                    Frame::Fin { stream } => self.handle_fin(stream),
                    Frame::Reset { stream, .. } => self.cleanup_stream(stream, None),
                    Frame::Ping { token } => self.enqueue_control(Frame::Pong { token }),
                    Frame::Pong { .. } => {}
                    Frame::GoAway { reason, .. } => {
                        let reason = if reason.is_empty() { "peer goaway".to_string() } else { reason };
                        self.shutdown(1000, &reason, false)
                    }
                    Frame::Opened { .. } => self.protocol_fail("Client may not send OPENED frames."),
                }
            }
            SocketEvent::Text(_) => {
                self.last_heard = Instant::now();
                self.protocol_fail("Text WebSocket frames are not permitted on browser stream tunnel.");
            }
            SocketEvent::Pong => self.last_heard = Instant::now(),
            SocketEvent::Close { code, reason } => self.shutdown(code, &reason, false),
            SocketEvent::Error(message) => self.shutdown(1006, &message, true),
        }
    }

    fn on_internal(&mut self, message: Internal) {
        match message {
            Internal::Close { code, reason } => {
                if self.closed {
                    return;
                }
                if self.io.ready_state() == WS_OPEN {
                    let goaway = Frame::GoAway { code: reset_code::ATTACHMENT_CLOSED, reason: reason.clone() };
                    self.io.send(wire::encode_ok(&goaway), None);
                }
                self.shutdown(code, &reason, false);
            }
            Internal::Connected { id, serial, result } => self.on_connected(id, serial, result),
            Internal::Data { id, serial, bytes, ack } => {
                self.on_target_data(id, serial, bytes);
                let _ = ack.send(());
            }
            Internal::End { id, serial } => {
                if self.live(id, serial) {
                    self.streams.get_mut(&id).expect("a live stream").fin_pending = true;
                    self.mark_writable(id);
                }
            }
            Internal::Error { id, serial, message } => {
                if self.live(id, serial) {
                    self.cleanup_stream(id, Some((reset_code::INTERNAL_ERROR, js_slice(&message, 200))));
                }
            }
            Internal::WriteDone { id, serial, len, error } => self.on_write_done(id, serial, len, error),
            Internal::SendDone(error) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if error.is_some() && !self.writer_closed {
                    self.shutdown(1006, "write failed", false);
                    return;
                }
                self.pump();
            }
        }
    }

    fn on_heartbeat(&mut self) {
        if self.last_heard.elapsed() > self.cfg.heartbeat_timeout {
            self.shutdown(1001, "heartbeat timeout", true);
            return;
        }
        if self.io.ready_state() != WS_OPEN {
            return;
        }
        self.io.ping();
        let mut token = [0u8; 8];
        rand::RngCore::fill_bytes(&mut rand::rng(), &mut token);
        self.enqueue_control(Frame::Ping { token });
    }

    fn shutdown(&mut self, code: u16, reason: &str, terminate: bool) {
        if self.closed {
            return;
        }
        self.closed = true;
        let ids: Vec<u32> = self.streams.keys().copied().collect();
        for id in ids {
            self.cleanup_stream(id, None);
        }
        self.close_writer();
        if terminate {
            self.io.terminate();
        } else if self.io.ready_state() == WS_OPEN {
            self.io.close(code, &js_slice(reason, 120));
        }
        self.active.store(0, Ordering::SeqCst);
        self.buffered.store(self.attachment_bytes, Ordering::SeqCst);
        let _ = self.closed_tx.send(Some(CloseInfo { code, reason: reason.to_string(), replaced: code == CLOSE_ATTACHMENT_REPLACED }));
    }
}

/// The target's `data`, `end` and `error` events. After each chunk it waits for the mux, which may pause it.
async fn read_target(
    mut read: tokio::io::ReadHalf<Box<dyn TargetIo>>,
    mut pause: watch::Receiver<bool>,
    cancel: CancellationToken,
    tx: mpsc::UnboundedSender<Internal>,
    id: u32,
    serial: u64,
) {
    let mut buffer = vec![0u8; READ_CHUNK_BYTES];
    loop {
        while *pause.borrow_and_update() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                changed = pause.changed() => if changed.is_err() { return },
            }
        }
        let read = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            read = read.read(&mut buffer) => read,
        };
        match read {
            Ok(0) => {
                let _ = tx.send(Internal::End { id, serial });
                return;
            }
            Ok(n) => {
                let (ack, acked) = oneshot::channel();
                if tx.send(Internal::Data { id, serial, bytes: buffer[..n].to_vec(), ack }).is_err() {
                    return;
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    _ = acked => {}
                }
            }
            Err(error) => {
                let message = format!("read {}", super::files::errno(&error).0);
                let _ = tx.send(Internal::Error { id, serial, message });
                return;
            }
        }
    }
}

/// `target.write(bytes, callback)` and `target.end()`, in order.
async fn write_target(
    mut write: tokio::io::WriteHalf<Box<dyn TargetIo>>,
    mut commands: mpsc::UnboundedReceiver<WriteCmd>,
    cancel: CancellationToken,
    tx: mpsc::UnboundedSender<Internal>,
    id: u32,
    serial: u64,
) {
    loop {
        let command = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            command = commands.recv() => command,
        };
        match command {
            None => return,
            Some(WriteCmd::Data(bytes)) => {
                let len = bytes.len();
                let written = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    written = async {
                        write.write_all(&bytes).await?;
                        write.flush().await
                    } => written,
                };
                let error = written.err().map(|e| format!("write {}", super::files::errno(&e).0));
                let failed = error.is_some();
                let _ = tx.send(Internal::WriteDone { id, serial, len, error });
                if failed {
                    return;
                }
            }
            Some(WriteCmd::End) => {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    _ = write.shutdown() => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
