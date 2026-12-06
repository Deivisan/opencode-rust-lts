//! `StreamWire` (2.4.5 `plugin-browser/src/stream-wire.ts`): the frames of the browser stream tunnel's binary
//! WebSocket. Each WebSocket message is one frame: version (1), type, stream ID (u32 BE) and payload length
//! (u32 BE), then the payload.

pub const STREAM_PROTOCOL_VERSION: u8 = 1;
pub const FRAME_HEADER_BYTES: usize = 10;
/// Target payload size of outbound DATA frames: small enough to interleave fairly with HMR and control frames.
pub const FRAME_DATA_CHUNK_BYTES: usize = 16 * 1024;
/// Maximum payload accepted in any single frame.
pub const MAX_FRAME_PAYLOAD_BYTES: usize = 64 * 1024;
/// The WebSocket's `maxPayload`, header and slack included.
pub const MAX_WS_FRAME_BYTES: usize = MAX_FRAME_PAYLOAD_BYTES + FRAME_HEADER_BYTES + 1024;
/// Default server-side per-stream receive window for uploads (1.5 MiB).
pub const DEFAULT_STREAM_WINDOW_BYTES: u32 = 1536 * 1024;
/// Default desktop-side per-stream receive window for downloads (512 KiB).
pub const DEFAULT_CLIENT_STREAM_WINDOW_BYTES: u32 = 512 * 1024;
/// Upper bound on any stream window, against credit overflow.
pub const MAX_STREAM_WINDOW_BYTES: u32 = 4 * 1024 * 1024;
/// Bound on the WebSocket's write buffer, so control and HMR frames never queue behind a bulk download.
pub const MAX_WS_BUFFERED_BYTES: usize = 256 * 1024;
/// Cap on the bytes buffered across every stream of one attachment.
pub const MAX_ATTACHMENT_BUFFERED_BYTES: usize = 8 * 1024 * 1024;
/// Cap on concurrent streams per attachment.
pub const MAX_STREAMS_PER_ATTACHMENT: usize = 128;
/// Cap on concurrent in-flight TCP connects per attachment.
pub const MAX_PENDING_CONNECTS_PER_ATTACHMENT: usize = 32;

pub const MAX_HOST_BYTES: usize = 253;
pub const MAX_REASON_BYTES: usize = 256;

pub mod frame_type {
    pub const OPEN: u8 = 0x01;
    pub const OPENED: u8 = 0x02;
    pub const DATA: u8 = 0x03;
    pub const WINDOW_UPDATE: u8 = 0x04;
    pub const FIN: u8 = 0x05;
    pub const RESET: u8 = 0x06;
    pub const PING: u8 = 0x07;
    pub const PONG: u8 = 0x08;
    pub const GOAWAY: u8 = 0x09;
}

pub mod reset_code {
    pub const CANCELLED: u16 = 0x0000;
    pub const CONNECT_FAILED: u16 = 0x0001;
    pub const POLICY_DENIED: u16 = 0x0002;
    pub const LIMIT_EXCEEDED: u16 = 0x0003;
    pub const PROTOCOL_ERROR: u16 = 0x0004;
    pub const ATTACHMENT_CLOSED: u16 = 0x0005;
    pub const INTERNAL_ERROR: u16 = 0x0006;
}

/// `Frame`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Open { stream: u32, host: String, port: u16, initial_window: u32 },
    Opened { stream: u32, initial_window: u32 },
    Data { stream: u32, data: Vec<u8> },
    WindowUpdate { stream: u32, delta: u32 },
    Fin { stream: u32 },
    Reset { stream: u32, code: u16, reason: String },
    Ping { token: [u8; 8] },
    Pong { token: [u8; 8] },
    GoAway { code: u16, reason: String },
}

impl Frame {
    pub fn kind(&self) -> u8 {
        match self {
            Frame::Open { .. } => frame_type::OPEN,
            Frame::Opened { .. } => frame_type::OPENED,
            Frame::Data { .. } => frame_type::DATA,
            Frame::WindowUpdate { .. } => frame_type::WINDOW_UPDATE,
            Frame::Fin { .. } => frame_type::FIN,
            Frame::Reset { .. } => frame_type::RESET,
            Frame::Ping { .. } => frame_type::PING,
            Frame::Pong { .. } => frame_type::PONG,
            Frame::GoAway { .. } => frame_type::GOAWAY,
        }
    }
}

/// `WireProtocolError`: its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireError(pub String);

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(message: impl Into<String>) -> Result<T, WireError> {
    Err(WireError(message.into()))
}

fn host_ok(host: &str) -> bool {
    !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'%' | b'-'))
}

fn header(kind: u8, stream: u32, length: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER_BYTES + length);
    out.push(STREAM_PROTOCOL_VERSION);
    out.push(kind);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(&(length as u32).to_be_bytes());
    out
}

fn check_stream(stream: u32) -> Result<(), WireError> {
    if stream < 1 {
        return err(format!("Invalid streamID: {stream}."));
    }
    Ok(())
}

fn check_port(port: u16) -> Result<(), WireError> {
    if port < 1 {
        return err(format!("Invalid port: {port}."));
    }
    Ok(())
}

fn check_window(bytes: u32) -> Result<(), WireError> {
    if !(1..=MAX_STREAM_WINDOW_BYTES).contains(&bytes) {
        return err(format!("Invalid window/credit size: {bytes}."));
    }
    Ok(())
}

/// `frame.reason.slice(0, 256)` (UTF-16 units) encoded, then cut to 256 bytes.
fn reason_bytes(reason: &str) -> Vec<u8> {
    let units: Vec<u16> = reason.encode_utf16().take(MAX_REASON_BYTES).collect();
    let mut bytes = String::from_utf16_lossy(&units).into_bytes();
    bytes.truncate(MAX_REASON_BYTES);
    bytes
}

/// `encodeFrame`.
pub fn encode(frame: &Frame) -> Result<Vec<u8>, WireError> {
    match frame {
        Frame::Open { stream, host, port, initial_window } => {
            check_stream(*stream)?;
            check_port(*port)?;
            check_window(*initial_window)?;
            if host.len() > MAX_HOST_BYTES || !host_ok(host) {
                return err(format!("Invalid OPEN host: {host}"));
            }
            let mut out = header(frame_type::OPEN, *stream, 6 + host.len());
            out.extend_from_slice(&port.to_be_bytes());
            out.extend_from_slice(&initial_window.to_be_bytes());
            out.extend_from_slice(host.as_bytes());
            Ok(out)
        }
        Frame::Opened { stream, initial_window } => {
            check_stream(*stream)?;
            check_window(*initial_window)?;
            let mut out = header(frame_type::OPENED, *stream, 4);
            out.extend_from_slice(&initial_window.to_be_bytes());
            Ok(out)
        }
        Frame::Data { stream, data } => {
            check_stream(*stream)?;
            if data.is_empty() || data.len() > MAX_FRAME_PAYLOAD_BYTES {
                return err(format!("Invalid DATA length: {}", data.len()));
            }
            let mut out = header(frame_type::DATA, *stream, data.len());
            out.extend_from_slice(data);
            Ok(out)
        }
        Frame::WindowUpdate { stream, delta } => {
            check_stream(*stream)?;
            check_window(*delta)?;
            let mut out = header(frame_type::WINDOW_UPDATE, *stream, 4);
            out.extend_from_slice(&delta.to_be_bytes());
            Ok(out)
        }
        Frame::Fin { stream } => {
            check_stream(*stream)?;
            Ok(header(frame_type::FIN, *stream, 0))
        }
        Frame::Reset { stream, code, reason } => {
            check_stream(*stream)?;
            let reason = reason_bytes(reason);
            let mut out = header(frame_type::RESET, *stream, 2 + reason.len());
            out.extend_from_slice(&code.to_be_bytes());
            out.extend_from_slice(&reason);
            Ok(out)
        }
        Frame::Ping { token } | Frame::Pong { token } => {
            let mut out = header(frame.kind(), 0, 8);
            out.extend_from_slice(token);
            Ok(out)
        }
        Frame::GoAway { code, reason } => {
            let reason = reason_bytes(reason);
            let mut out = header(frame_type::GOAWAY, 0, 2 + reason.len());
            out.extend_from_slice(&code.to_be_bytes());
            out.extend_from_slice(&reason);
            Ok(out)
        }
    }
}

/// A frame the server builds itself, which always encodes.
pub(crate) fn encode_ok(frame: &Frame) -> Vec<u8> {
    encode(frame).unwrap_or_default()
}

/// `TextDecoder("utf-8", { fatal: true })`: strict, dropping a leading byte order mark.
fn decode_utf8(bytes: &[u8]) -> Result<String, WireError> {
    let text = std::str::from_utf8(bytes).map_err(|_| WireError("Frame contains invalid UTF-8.".into()))?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(text).to_string())
}

/// Unknown reset codes read as `INTERNAL_ERROR`.
fn normalize_reset_code(code: u16) -> u16 {
    if code <= reset_code::INTERNAL_ERROR { code } else { reset_code::INTERNAL_ERROR }
}

fn u16_at(raw: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([raw[at], raw[at + 1]])
}

fn u32_at(raw: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]])
}

/// `decodeFrame`.
pub fn decode(raw: &[u8]) -> Result<Frame, WireError> {
    if raw.len() < FRAME_HEADER_BYTES {
        return err(format!("Frame too short: {} bytes.", raw.len()));
    }
    let version = raw[0];
    if version != STREAM_PROTOCOL_VERSION {
        return err(format!("Unsupported stream protocol version: {version}."));
    }
    let kind = raw[1];
    let stream = u32_at(raw, 2);
    let length = u32_at(raw, 6) as usize;
    if length > MAX_FRAME_PAYLOAD_BYTES {
        return err(format!("Frame payload exceeds limit: {length} bytes."));
    }
    if raw.len() != FRAME_HEADER_BYTES + length {
        return err(format!("Frame length mismatch: header declares {length}, actual {}.", raw.len() - FRAME_HEADER_BYTES));
    }
    let payload = &raw[FRAME_HEADER_BYTES..];
    let at = FRAME_HEADER_BYTES;
    match kind {
        frame_type::OPEN => {
            check_stream(stream)?;
            if !(7..=6 + MAX_HOST_BYTES).contains(&length) {
                return err(format!("Invalid OPEN payload length: {length}."));
            }
            let port = u16_at(raw, at);
            check_port(port)?;
            let initial_window = u32_at(raw, at + 2);
            check_window(initial_window)?;
            let host = decode_utf8(&payload[6..])?;
            if host.encode_utf16().count() > MAX_HOST_BYTES || !host_ok(&host) {
                return err("Invalid OPEN target host.");
            }
            Ok(Frame::Open { stream, host, port, initial_window })
        }
        frame_type::OPENED => {
            check_stream(stream)?;
            if length != 4 {
                return err(format!("Invalid OPENED payload length: {length}."));
            }
            let initial_window = u32_at(raw, at);
            check_window(initial_window)?;
            Ok(Frame::Opened { stream, initial_window })
        }
        frame_type::DATA => {
            check_stream(stream)?;
            if length < 1 {
                return err("DATA frame must carry at least 1 byte.");
            }
            Ok(Frame::Data { stream, data: payload.to_vec() })
        }
        frame_type::WINDOW_UPDATE => {
            check_stream(stream)?;
            if length != 4 {
                return err(format!("Invalid WINDOW_UPDATE payload length: {length}."));
            }
            let delta = u32_at(raw, at);
            check_window(delta)?;
            Ok(Frame::WindowUpdate { stream, delta })
        }
        frame_type::FIN => {
            check_stream(stream)?;
            if length != 0 {
                return err(format!("Invalid FIN payload length: {length}."));
            }
            Ok(Frame::Fin { stream })
        }
        frame_type::RESET => {
            check_stream(stream)?;
            if !(2..=2 + MAX_REASON_BYTES).contains(&length) {
                return err(format!("Invalid RESET payload length: {length}."));
            }
            let code = normalize_reset_code(u16_at(raw, at));
            let reason = if length > 2 { decode_utf8(&payload[2..])? } else { String::new() };
            Ok(Frame::Reset { stream, code, reason })
        }
        frame_type::PING | frame_type::PONG => {
            if stream != 0 {
                return err("PING/PONG must use streamID 0.");
            }
            if length != 8 {
                return err(format!("Invalid PING/PONG payload length: {length}."));
            }
            let token: [u8; 8] = payload.try_into().expect("8 bytes");
            Ok(if kind == frame_type::PING { Frame::Ping { token } } else { Frame::Pong { token } })
        }
        frame_type::GOAWAY => {
            if stream != 0 {
                return err("GOAWAY must use streamID 0.");
            }
            if !(2..=2 + MAX_REASON_BYTES).contains(&length) {
                return err(format!("Invalid GOAWAY payload length: {length}."));
            }
            let code = normalize_reset_code(u16_at(raw, at));
            let reason = if length > 2 { decode_utf8(&payload[2..])? } else { String::new() };
            Ok(Frame::GoAway { code, reason })
        }
        other => err(format!("Unknown stream frame type: {other}.")),
    }
}

#[cfg(test)]
mod tests {
    //! `stream-tunnel.test.ts` "StreamWire codec and adversarial validation".
    use super::*;

    #[test]
    fn round_trips_every_frame_type() {
        let frames = [
            Frame::Open { stream: 1, host: "localhost".into(), port: 5173, initial_window: 65_536 },
            Frame::Opened { stream: 1, initial_window: 131_072 },
            Frame::Data { stream: 1, data: vec![1, 2, 3, 255] },
            Frame::WindowUpdate { stream: 1, delta: 32_768 },
            Frame::Fin { stream: 1 },
            Frame::Reset { stream: 1, code: reset_code::POLICY_DENIED, reason: "blocked".into() },
            Frame::Ping { token: [1, 2, 3, 4, 5, 6, 7, 8] },
            Frame::Pong { token: [8, 7, 6, 5, 4, 3, 2, 1] },
            Frame::GoAway { code: reset_code::ATTACHMENT_CLOSED, reason: "replaced".into() },
        ];
        for frame in frames {
            assert_eq!(decode(&encode(&frame).unwrap()).unwrap(), frame);
        }
        // The exact bytes of an OPEN frame.
        let open = encode(&Frame::Open { stream: 2, host: "a".into(), port: 80, initial_window: 4096 }).unwrap();
        assert_eq!(open, [1, 1, 0, 0, 0, 2, 0, 0, 0, 7, 0, 80, 0, 0, 16, 0, b'a']);
    }

    #[test]
    fn rejects_malformed_truncated_oversized_and_protocol_violating_frames() {
        let fin = || encode(&Frame::Fin { stream: 1 }).unwrap();
        assert_eq!(decode(&[0; 9]).unwrap_err().0, "Frame too short: 9 bytes.");
        let mut bad_version = fin();
        bad_version[0] = 2;
        assert_eq!(decode(&bad_version).unwrap_err().0, "Unsupported stream protocol version: 2.");
        let mut garbage = fin();
        garbage.push(0);
        assert_eq!(decode(&garbage).unwrap_err().0, "Frame length mismatch: header declares 0, actual 1.");
        let mut zero_stream = encode(&Frame::Data { stream: 1, data: vec![1] }).unwrap();
        zero_stream[5] = 0;
        assert_eq!(decode(&zero_stream).unwrap_err().0, "Invalid streamID: 0.");
        let mut bad_ping = encode(&Frame::Ping { token: [0; 8] }).unwrap();
        bad_ping[5] = 1;
        assert_eq!(decode(&bad_ping).unwrap_err().0, "PING/PONG must use streamID 0.");
        let mut zero_window = encode(&Frame::WindowUpdate { stream: 1, delta: 1 }).unwrap();
        zero_window[13] = 0;
        assert_eq!(decode(&zero_window).unwrap_err().0, "Invalid window/credit size: 0.");
        let mut oversized = header(frame_type::DATA, 1, 0);
        oversized[6..10].copy_from_slice(&((MAX_FRAME_PAYLOAD_BYTES as u32) + 1).to_be_bytes());
        assert_eq!(decode(&oversized).unwrap_err().0, "Frame payload exceeds limit: 65537 bytes.");
        assert_eq!(
            encode(&Frame::Open { stream: 1, host: "evil.com/path".into(), port: 80, initial_window: 4096 }).unwrap_err().0,
            "Invalid OPEN host: evil.com/path"
        );
        let mut bad_host = encode(&Frame::Open { stream: 1, host: "ab".into(), port: 80, initial_window: 4096 }).unwrap();
        bad_host[16] = b'/';
        assert_eq!(decode(&bad_host).unwrap_err().0, "Invalid OPEN target host.");
        let mut bad_utf8 = encode(&Frame::Reset { stream: 1, code: 0, reason: "ab".into() }).unwrap();
        bad_utf8[12] = 0xff;
        assert_eq!(decode(&bad_utf8).unwrap_err().0, "Frame contains invalid UTF-8.");
        assert_eq!(decode(&header(0x0a, 0, 0)).unwrap_err().0, "Unknown stream frame type: 10.");
        assert_eq!(decode(&header(frame_type::FIN, 1, 1).into_iter().chain([0]).collect::<Vec<_>>()).unwrap_err().0, "Invalid FIN payload length: 1.");
        assert_eq!(encode(&Frame::Data { stream: 1, data: vec![] }).unwrap_err().0, "Invalid DATA length: 0");
    }

    #[test]
    fn unknown_reset_codes_read_as_internal_errors_and_reasons_are_cut() {
        let mut reset = encode(&Frame::Reset { stream: 3, code: 0, reason: String::new() }).unwrap();
        reset[10..12].copy_from_slice(&0x7777u16.to_be_bytes());
        assert_eq!(decode(&reset).unwrap(), Frame::Reset { stream: 3, code: reset_code::INTERNAL_ERROR, reason: String::new() });
        let long = encode(&Frame::GoAway { code: 1, reason: "x".repeat(300) }).unwrap();
        assert_eq!(long.len(), FRAME_HEADER_BYTES + 2 + MAX_REASON_BYTES);
    }
}
