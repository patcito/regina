//! Framed mode (COMPAT W1, W2): `[channel u32][kind u8][len u32][payload]`,
//! little-endian, payload at most 16 MiB.

#[path = "frame/bounds.rs"]
mod bounds;

#[path = "../../../../shared/frame_header.rs"]
mod wire_header;

use bounds::field_end;
pub use bounds::history_rows_per_chunk;
use wire_header::{FrameRead, encode_header, read_frame};
pub use wire_header::{HEADER, MAX_PAYLOAD};
/// Output credit every stream starts with (W11).
pub const WINDOW: u32 = 256 * 1024;

pub const DATA: u8 = 0;
pub const CREDIT: u8 = 1;
pub const CLOSE: u8 = 2;
pub const RESIZE: u8 = 3;
pub const FOCUS: u8 = 4;
pub const FACTS: u8 = 5;
pub const AUTOMATIC_INPUT: u8 = 6;
pub const PTY_STATE: u8 = 7;
pub const INPUT_SEQ: u8 = 8;
pub const SCHED_FOCUS: u8 = 9;
pub const READY: u8 = 10;
pub const HISTORY: u8 = 11;
pub const HISTORY_END: u8 = 12;
pub const PING: u8 = 13;
pub const PONG: u8 = 14;
/// Viewer → server, `size_policy` attaches only (W7a): 1 byte, how the viewer
/// shows the terminal now ([`VIEW_HIDDEN`], [`VIEW_VISIBLE`], [`VIEW_FOCUSED`]).
pub const VIEW: u8 = 15;

/// VIEW states. Hidden: not on any screen (app in the background, another
/// terminal shown, a headless viewer); it never sets the size.
pub const VIEW_HIDDEN: u8 = 0;
/// On screen, not where the person is working (an unfocused pane or window).
pub const VIEW_VISIBLE: u8 = 1;
/// On screen in the focused window/app. Sent again on a press in the
/// terminal: the person is using this viewer now.
pub const VIEW_FOCUSED: u8 = 2;

/// VIEW payload: one known state byte.
pub fn parse_view(p: &[u8]) -> Option<u8> {
    match p {
        [s] if *s <= VIEW_FOCUSED => Some(*s),
        _ => None,
    }
}

/// A VIEW state's name on the wire (`terminal.attach` `view`).
pub fn view_name(s: u8) -> &'static str {
    match s {
        VIEW_FOCUSED => "focused",
        VIEW_VISIBLE => "visible",
        _ => "hidden",
    }
}

/// A `view` name back to its state (unknown: None).
pub fn view_state(name: &str) -> Option<u8> {
    match name {
        "focused" => Some(VIEW_FOCUSED),
        "visible" => Some(VIEW_VISIBLE),
        "hidden" => Some(VIEW_HIDDEN),
        _ => None,
    }
}

/// PTY_STATE flag bits.
pub const PTY_ECHO: u8 = 1;
pub const PTY_ICANON: u8 = 2;

/// Appends one frame to `out`.
pub fn encode_into(out: &mut Vec<u8>, channel: u32, kind: u8, payload: &[u8]) {
    out.reserve(HEADER + payload.len());
    out.extend_from_slice(&header(channel, kind, payload.len()));
    out.extend_from_slice(payload);
}

pub fn encode(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + payload.len());
    encode_into(&mut out, channel, kind, payload);
    out
}

/// Just the 9-byte header (for writers that send the payload separately).
pub fn header(channel: u32, kind: u8, len: usize) -> [u8; HEADER] {
    encode_header(channel, kind, len as u32)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub channel: u32,
    pub kind: u8,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TooBig(pub usize);

impl std::fmt::Display for TooBig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "frame of {} bytes exceeds {MAX_PAYLOAD}", self.0)
    }
}

/// Pulls whole frames out of a byte stream fed in arbitrary pieces.
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
    at: usize,
}

impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) {
        if self.at > 0 && self.at == self.buf.len() {
            self.buf.clear();
            self.at = 0;
        } else if self.at > 64 * 1024 && self.at > self.buf.len() / 2 {
            self.buf.drain(..self.at);
            self.at = 0;
        }
        self.buf.extend_from_slice(bytes);
    }

    /// Bytes received but not yet returned as frames.
    pub fn pending(&self) -> usize {
        self.buf.len() - self.at
    }

    /// The next complete frame; an oversized length is a protocol error.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, TooBig> {
        match read_frame(&self.buf, self.at) {
            FrameRead::Incomplete => Ok(None),
            FrameRead::Oversized(len) => Err(TooBig(len)),
            FrameRead::Complete { channel, kind, payload, next } => {
                self.at = next;
                Ok(Some(Frame { channel, kind, payload: payload.to_vec() }))
            }
        }
    }
}

pub fn u16_at(p: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(p.get(at..field_end(p.len(), at, 2)?)?.try_into().ok()?))
}
pub fn u32_at(p: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(p.get(at..field_end(p.len(), at, 4)?)?.try_into().ok()?))
}
pub fn u64_at(p: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(p.get(at..field_end(p.len(), at, 8)?)?.try_into().ok()?))
}

/// RESIZE payload: cols, rows.
pub fn size_payload(cols: u16, rows: u16) -> [u8; 4] {
    let mut p = [0u8; 4];
    p[..2].copy_from_slice(&cols.to_le_bytes());
    p[2..].copy_from_slice(&rows.to_le_bytes());
    p
}

pub fn parse_size(p: &[u8]) -> Option<(u16, u16)> {
    if p.len() != 4 {
        return None;
    }
    Some((u16_at(p, 0)?, u16_at(p, 2)?))
}

/// PTY_STATE payload: flags, cumulative input ack.
pub fn pty_state(flags: u8, ack: u64) -> [u8; 9] {
    let mut p = [0u8; 9];
    p[0] = flags;
    p[1..].copy_from_slice(&ack.to_le_bytes());
    p
}

pub fn parse_pty_state(p: &[u8]) -> Option<(u8, u64)> {
    (p.len() == 9).then(|| (p[0], u64_at(p, 1).unwrap_or(0)))
}

/// READY payload: the painted grid and the history lines that follow.
pub fn ready(cols: u16, rows: u16, lines: u32) -> [u8; 8] {
    let mut p = [0u8; 8];
    p[..4].copy_from_slice(&size_payload(cols, rows));
    p[4..].copy_from_slice(&lines.to_le_bytes());
    p
}

pub fn parse_ready(p: &[u8]) -> Option<(u16, u16, u32)> {
    (p.len() == 8).then(|| (u16_at(p, 0).unwrap_or(0), u16_at(p, 2).unwrap_or(0), u32_at(p, 4).unwrap_or(0)))
}

/// HISTORY payload header followed by the VT bytes.
pub fn history(lines: u32, cols: u16, vt: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(6 + vt.len());
    p.extend_from_slice(&lines.to_le_bytes());
    p.extend_from_slice(&cols.to_le_bytes());
    p.extend_from_slice(vt);
    p
}

pub fn parse_history(p: &[u8]) -> Option<(u32, u16, &[u8])> {
    Some((u32_at(p, 0)?, u16_at(p, 4)?, p.get(6..)?))
}

/// INPUT_SEQ payload: seq, then bytes. Fewer than 8 bytes is not a frame.
pub fn input_seq(seq: u64, bytes: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(8 + bytes.len());
    p.extend_from_slice(&seq.to_le_bytes());
    p.extend_from_slice(bytes);
    p
}

pub fn parse_input_seq(p: &[u8]) -> Option<(u64, &[u8])> {
    Some((u64_at(p, 0)?, &p[8..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_end_matches_wide_arithmetic() {
        let values = [0, 1, 2, 4, 8, usize::MAX / 2, usize::MAX - 8, usize::MAX - 1, usize::MAX];
        for available in values {
            for offset in values {
                for width in values {
                    let end = offset as u128 + width as u128;
                    let expected = (end <= available as u128).then_some(end as usize);
                    assert_eq!(field_end(available, offset, width), expected);
                }
            }
        }
    }

    #[test]
    fn layout_matches_the_golden_pong() {
        let f = encode(0, PONG, &0x1122_3344_5566_7788u64.to_le_bytes());
        let hex: String = f.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "000000000e080000008877665544332211");
    }

    #[test]
    fn golden_ready() {
        let f = encode(1, READY, &ready(80, 24, 0));
        let hex: String = f.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "010000000a080000005000180000000000");
    }

    #[test]
    fn decoder_handles_byte_by_byte_and_rejects_big() {
        let wire = [encode(1, CLOSE, b""), encode(2, RESIZE, &size_payload(80, 24)), encode(7, DATA, b"hi")].concat();
        let mut d = Decoder::default();
        let mut got = Vec::new();
        for b in &wire {
            d.push(std::slice::from_ref(b));
            while let Some(f) = d.next_frame().unwrap() {
                got.push(f);
            }
        }
        assert_eq!(got.len(), 3);
        assert_eq!(parse_size(&got[1].payload), Some((80, 24)));
        assert_eq!(got[2].payload, b"hi");
        assert_eq!(d.pending(), 0);
        let mut d = Decoder::default();
        d.push(&header(0, DATA, MAX_PAYLOAD + 1));
        assert_eq!(d.next_frame(), Err(TooBig(MAX_PAYLOAD + 1)));
        let mut d = Decoder::default();
        d.push(&header(0, DATA, MAX_PAYLOAD));
        assert_eq!(d.next_frame(), Ok(None), "16 MiB exactly is allowed");
    }

    #[test]
    fn payload_helpers_round_trip() {
        assert_eq!(parse_pty_state(&pty_state(3, 99)), Some((3, 99)));
        assert_eq!(parse_ready(&ready(1, 2, 3)), Some((1, 2, 3)));
        let h = history(5, 80, b"vt");
        assert_eq!(parse_history(&h), Some((5, 80, &b"vt"[..])));
        assert_eq!(parse_input_seq(&input_seq(7, b"x")), Some((7, &b"x"[..])));
        assert_eq!(parse_input_seq(b"short"), None);
        assert_eq!(history_rows_per_chunk(80), 409);
        assert_eq!(history_rows_per_chunk(4000), 16);
        assert_eq!(history_rows_per_chunk(1), 4096);
    }

    /// Random frames in random splits always come back whole and in order.
    #[test]
    fn fuzz_round_trip() {
        let mut rng = crate::testrng::Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..300 {
            let n = rng.below(20) + 1;
            let frames: Vec<Frame> = (0..n)
                .map(|_| Frame {
                    channel: rng.next() as u32,
                    kind: rng.next() as u8,
                    payload: (0..rng.below(300)).map(|_| rng.next() as u8).collect(),
                })
                .collect();
            let mut wire = Vec::new();
            for f in &frames {
                encode_into(&mut wire, f.channel, f.kind, &f.payload);
            }
            let mut d = Decoder::default();
            let mut got = Vec::new();
            let mut at = 0;
            while at < wire.len() {
                let take = (rng.below(64) as usize + 1).min(wire.len() - at);
                d.push(&wire[at..at + take]);
                at += take;
                while let Some(f) = d.next_frame().unwrap() {
                    got.push(f);
                }
            }
            assert_eq!(got, frames);
        }
    }
}
