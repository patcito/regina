//! Framed mode: `[channel u32 LE][kind u8][len u32 LE][payload]`.
//! Channel 0 carries JSON-RPC messages; attach streams get their own channels.

#[path = "../../frame_header.rs"]
mod wire_header;

use wire_header::{FrameRead, encode_header, header_fields, read_frame};
pub use wire_header::{HEADER, MAX_PAYLOAD};

/// Payload bytes: JSON-RPC on channel 0, terminal bytes on streams.
pub const DATA: u8 = 0;
/// u32 LE: the receiver consumed this many bytes; the sender may send more.
pub const CREDIT: u8 = 1;
/// The channel is over (JSON reason from the core, empty from a client).
pub const CLOSE: u8 = 2;
/// u16 LE cols, u16 LE rows: viewer → core, core → observer.
pub const RESIZE: u8 = 3;
/// Viewer → core: 1 = gained focus, 0 = lost it.
pub const FOCUS: u8 = 4;
/// Viewer → core: JSON display facts (colors, cell size).
pub const FACTS: u8 = 5;
/// Viewer → core: terminal-generated replies, not human activity.
pub const AUTOMATIC_INPUT: u8 = 6;
/// Core → viewer: `[flags: u8][ack_seq: u64 LE]` (PTY termios ECHO/ICANON + last acked input seq).
pub const PTY_STATE: u8 = 7;
/// Viewer → core: `[seq: u64 LE][bytes...]` (sequenced human input for local echo reconciliation).
pub const INPUT_SEQ: u8 = 8;
/// Restore scheduling priority after a resumed attach, without reporting terminal activity.
pub const SCHED_FOCUS: u8 = 9;
/// Core → viewer, after the first paint of a `deferred_history` attach:
/// `[cols u16 LE][rows u16 LE][lines u32 LE]` (the grid, and how many history lines follow).
pub const READY: u8 = 10;
/// Core → viewer: `[lines u32 LE][cols u16 LE][VT bytes]`, history lines just above the
/// ones sent before (newest chunk first), oldest first within the chunk. Uses credit.
pub const HISTORY: u8 = 11;
/// Core → viewer: `[lines u32 LE]`, the history is complete with this many lines in all.
pub const HISTORY_END: u8 = 12;
/// Channel 0: `[nonce u64 LE]`, lightweight RTT probe; peer replies with `PONG` echoing the nonce.
pub const PING: u8 = 13;
/// Channel 0: `[nonce u64 LE]`, reply to `PING` echoing the same nonce.
pub const PONG: u8 = 14;
/// Viewer → core (`size_policy` attaches, COMPAT W7a): one byte, how the viewer
/// shows the terminal now: [`VIEW_HIDDEN`], [`VIEW_VISIBLE`] or [`VIEW_FOCUSED`].
pub const VIEW: u8 = 15;

/// Not on any screen (the app in the background, another terminal shown): never sets the size.
pub const VIEW_HIDDEN: u8 = 0;
/// On screen, not where the person works (an unfocused pane or window).
pub const VIEW_VISIBLE: u8 = 1;
/// On screen in the focused window or app; sent again on a press in it (use).
pub const VIEW_FOCUSED: u8 = 2;

/// A VIEW state's name in `terminal.attach`'s `view`.
pub fn view_name(state: u8) -> &'static str {
    match state {
        VIEW_FOCUSED => "focused",
        VIEW_VISIBLE => "visible",
        _ => "hidden",
    }
}

/// `PTY_STATE` flag bits.
pub const PTY_ECHO: u8 = 1;
pub const PTY_ICANON: u8 = 2;

/// Credit a stream starts with before the viewer acknowledges anything.
pub const WINDOW: usize = 256 * 1024;

pub fn encode_ready(cols: u16, rows: u16, lines: u32) -> [u8; 8] {
    let mut buf = [0u8; 8];
    buf[0..2].copy_from_slice(&cols.to_le_bytes());
    buf[2..4].copy_from_slice(&rows.to_le_bytes());
    buf[4..8].copy_from_slice(&lines.to_le_bytes());
    buf
}

pub fn decode_ready(payload: &[u8]) -> Option<(u16, u16, u32)> {
    let p: &[u8; 8] = payload.try_into().ok()?;
    Some((
        u16::from_le_bytes([p[0], p[1]]),
        u16::from_le_bytes([p[2], p[3]]),
        u32::from_le_bytes(p[4..8].try_into().ok()?),
    ))
}

pub fn encode_history(lines: u32, cols: u16, vt: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + vt.len());
    out.extend_from_slice(&lines.to_le_bytes());
    out.extend_from_slice(&cols.to_le_bytes());
    out.extend_from_slice(vt);
    out
}

pub fn decode_history(payload: &[u8]) -> Option<(u32, u16, &[u8])> {
    if payload.len() < 6 {
        return None;
    }
    let lines = u32::from_le_bytes(payload[..4].try_into().ok()?);
    Some((lines, u16::from_le_bytes([payload[4], payload[5]]), &payload[6..]))
}

pub fn encode_pty_state(flags: u8, ack_seq: u64) -> [u8; 9] {
    let mut buf = [0u8; 9];
    buf[0] = flags;
    buf[1..9].copy_from_slice(&ack_seq.to_le_bytes());
    buf
}

pub fn decode_pty_state(payload: &[u8]) -> Option<(u8, u64)> {
    if payload.len() != 9 {
        return None;
    }
    let flags = payload[0];
    let ack_seq = u64::from_le_bytes(payload[1..9].try_into().ok()?);
    Some((flags, ack_seq))
}

pub fn encode_input_seq(seq: u64, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + bytes.len());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(bytes);
    out
}

pub fn decode_input_seq(payload: &[u8]) -> Option<(u64, &[u8])> {
    if payload.len() < 8 {
        return None;
    }
    let seq = u64::from_le_bytes(payload[..8].try_into().ok()?);
    Some((seq, &payload[8..]))
}

pub fn encode_resize(cols: u16, rows: u16) -> [u8; 4] {
    let mut buf = [0u8; 4];
    buf[0..2].copy_from_slice(&cols.to_le_bytes());
    buf[2..4].copy_from_slice(&rows.to_le_bytes());
    buf
}

pub fn decode_resize(payload: &[u8]) -> Option<(u16, u16)> {
    let p: &[u8; 4] = payload.try_into().ok()?;
    Some((u16::from_le_bytes([p[0], p[1]]), u16::from_le_bytes([p[2], p[3]])))
}

pub fn encode_ping(nonce: u64) -> [u8; 8] {
    nonce.to_le_bytes()
}

pub fn decode_ping(payload: &[u8]) -> Option<u64> {
    let p: &[u8; 8] = payload.try_into().ok()?;
    Some(u64::from_le_bytes(*p))
}

pub fn encode(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&encode_header(channel, kind, payload.len() as u32));
    out.extend_from_slice(payload);
    out
}

pub fn decode_header(h: &[u8; HEADER]) -> Result<(u32, u8, usize), String> {
    let (channel, kind, len) = header_fields(*h);
    let len = len as usize;
    if len > MAX_PAYLOAD {
        return Err(format!("frame of {len} bytes exceeds {MAX_PAYLOAD}"));
    }
    Ok((channel, kind, len))
}

/// One decoded frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub channel: u32,
    pub kind: u8,
    pub payload: Vec<u8>,
}

/// Incremental decoder for a byte stream that arrives in arbitrary pieces.
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
    start: usize,
}

impl Decoder {
    /// Adds bytes read from the stream.
    pub fn push(&mut self, bytes: &[u8]) {
        if self.start > 0 && self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        }
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole frame, `Ok(None)` when more bytes are needed, `Err` when
    /// the stream is not this protocol (an oversized frame).
    pub fn next_frame(&mut self) -> Result<Option<Frame>, String> {
        match read_frame(&self.buf, self.start) {
            FrameRead::Incomplete => {
                self.compact();
                Ok(None)
            }
            FrameRead::Oversized(len) => Err(format!("frame of {len} bytes exceeds {MAX_PAYLOAD}")),
            FrameRead::Complete { channel, kind, payload, next } => {
                self.start = next;
                Ok(Some(Frame { channel, kind, payload: payload.to_vec() }))
            }
        }
    }

    /// Bytes held that are not a whole frame yet.
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.start
    }

    fn compact(&mut self) {
        if self.start > 0 {
            self.buf.drain(..self.start);
            self.start = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_reassembles_frames_split_anywhere() {
        let mut wire = Vec::new();
        wire.extend(encode(0, DATA, br#"{"id":1}"#));
        wire.extend(encode(7, PTY_STATE, &encode_pty_state(PTY_ECHO | PTY_ICANON, 42)));
        wire.extend(encode(7, DATA, b""));
        wire.extend(encode(9, HISTORY, &encode_history(3, 80, b"a\r\nb\r\nc")));
        for split in 1..wire.len() {
            let mut d = Decoder::default();
            let mut got = Vec::new();
            for piece in wire.chunks(split) {
                d.push(piece);
                while let Some(f) = d.next_frame().unwrap() {
                    got.push(f);
                }
            }
            assert_eq!(d.buffered(), 0);
            assert_eq!(got.len(), 4, "split {split}");
            assert_eq!(got[1].channel, 7);
            assert_eq!(decode_pty_state(&got[1].payload), Some((3, 42)));
            assert_eq!(got[2].payload, b"");
            assert_eq!(decode_history(&got[3].payload), Some((3, 80, &b"a\r\nb\r\nc"[..])));
        }
    }

    #[test]
    fn decoder_refuses_an_oversized_frame() {
        let mut d = Decoder::default();
        let mut h = encode(1, DATA, b"");
        h[5..9].copy_from_slice(&((MAX_PAYLOAD + 1) as u32).to_le_bytes());
        d.push(&h);
        assert!(d.next_frame().is_err());
    }

    #[test]
    fn small_payload_codecs_round_trip_and_refuse_bad_lengths() {
        assert_eq!(decode_ready(&encode_ready(120, 40, 2000)), Some((120, 40, 2000)));
        assert_eq!(decode_ready(&[0; 7]), None);
        assert_eq!(decode_resize(&encode_resize(80, 24)), Some((80, 24)));
        assert_eq!(decode_resize(&[0; 5]), None);
        assert_eq!(decode_input_seq(&encode_input_seq(9, b"ls")), Some((9, &b"ls"[..])));
        assert_eq!(decode_input_seq(&[0; 7]), None);
        assert_eq!(decode_pty_state(&[0; 8]), None);
        assert_eq!(decode_history(&[0; 5]), None);
        assert_eq!(decode_ping(&encode_ping(0x0102_0304_0506_0708)), Some(0x0102_0304_0506_0708));
        assert_eq!(decode_ping(&[0; 7]), None);
        assert_eq!(decode_ping(&[0; 9]), None);
    }
}
