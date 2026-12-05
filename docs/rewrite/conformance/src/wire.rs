//! The wire format, written from docs/rewrite/COMPAT.md alone (sections W1-W6).
//! Every integer is little-endian.

/// TLS ALPN of every direct connection (QUIC and TLS-over-TCP).
pub const ALPN: &[u8] = b"regina/1";
/// The TLS server name direct clients send (the certificate is pinned by hash).
pub const SERVER_NAME: &str = "regina.local";
/// Protocol generation.
pub const GENERATION: u32 = 1;

/// Auth preamble magic on direct connections.
pub const AUTH_MAGIC: &[u8] = b"REGINA-AUTH\n";

/// Frame header: channel u32, kind u8, len u32.
pub const HEADER: usize = 9;
pub const MAX_PAYLOAD: usize = 16 << 20;
/// Initial per-stream output credit.
pub const WINDOW: usize = 256 * 1024;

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

pub const PTY_ECHO: u8 = 1;
pub const PTY_ICANON: u8 = 2;

pub const DGRAM_KEY: u8 = 1;
pub const DGRAM_ECHO_SYNC: u8 = 2;
pub const MAX_DATAGRAM: usize = 1150;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub channel: u32,
    pub kind: u8,
    pub payload: Vec<u8>,
    /// Which QUIC stream it came on: 0 for the control (bidirectional) stream
    /// or any non-QUIC transport, else the unidirectional stream's index.
    pub stream: u64,
}

pub fn encode(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&channel.to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Pulls whole frames out of a byte buffer.
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn next_frame(&mut self) -> Result<Option<(u32, u8, Vec<u8>)>, String> {
        if self.buf.len() < HEADER {
            return Ok(None);
        }
        let channel = u32::from_le_bytes(self.buf[0..4].try_into().unwrap());
        let kind = self.buf[4];
        let len = u32::from_le_bytes(self.buf[5..9].try_into().unwrap()) as usize;
        if len > MAX_PAYLOAD {
            return Err(format!("frame of {len} bytes exceeds {MAX_PAYLOAD}"));
        }
        if self.buf.len() < HEADER + len {
            return Ok(None);
        }
        let payload = self.buf[HEADER..HEADER + len].to_vec();
        self.buf.drain(..HEADER + len);
        Ok(Some((channel, kind, payload)))
    }
}

pub fn u16_le(p: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([p[at], p[at + 1]])
}
pub fn u32_le(p: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(p[at..at + 4].try_into().unwrap())
}
pub fn u64_le(p: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(p[at..at + 8].try_into().unwrap())
}

pub fn resize(cols: u16, rows: u16) -> Vec<u8> {
    let mut v = cols.to_le_bytes().to_vec();
    v.extend_from_slice(&rows.to_le_bytes());
    v
}

pub fn input_seq(seq: u64, bytes: &[u8]) -> Vec<u8> {
    let mut v = seq.to_le_bytes().to_vec();
    v.extend_from_slice(bytes);
    v
}

/// PTY_STATE payload: (flags, cumulative ack).
pub fn pty_state(p: &[u8]) -> Option<(u8, u64)> {
    (p.len() == 9).then(|| (p[0], u64_le(p, 1)))
}

/// READY payload: (cols, rows, lines).
pub fn ready(p: &[u8]) -> Option<(u16, u16, u32)> {
    (p.len() == 8).then(|| (u16_le(p, 0), u16_le(p, 2), u32_le(p, 4)))
}

/// HISTORY payload: (lines, cols, vt bytes).
pub fn history(p: &[u8]) -> Option<(u32, u16, &[u8])> {
    (p.len() >= 6).then(|| (u32_le(p, 0), u16_le(p, 4), &p[6..]))
}

pub fn preamble(token: &str) -> Vec<u8> {
    let mut v = AUTH_MAGIC.to_vec();
    v.extend_from_slice(&(token.len() as u32).to_le_bytes());
    v.extend_from_slice(token.as_bytes());
    v
}

/// QUIC datagram carrying keys: kind 1, channel u32, seq u64, bytes.
pub fn key_datagram(channel: u32, seq: u64, bytes: &[u8]) -> Vec<u8> {
    let mut v = vec![DGRAM_KEY];
    v.extend_from_slice(&channel.to_le_bytes());
    v.extend_from_slice(&seq.to_le_bytes());
    v.extend_from_slice(bytes);
    v
}

/// QUIC echo-sync datagram: kind 2, channel u32, ack u64, flags u8, payload.
pub fn echo_sync(p: &[u8]) -> Option<(u32, u64, u8, &[u8])> {
    (p.len() >= 14 && p[0] == DGRAM_ECHO_SYNC).then(|| (u32_le(p, 1), u64_le(p, 5), p[13], &p[14..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_layout() {
        assert_eq!(encode(7, DATA, b"hi"), [7, 0, 0, 0, 0, 2, 0, 0, 0, b'h', b'i']);
        let mut d = Decoder::default();
        let wire = [encode(1, CLOSE, b""), encode(2, RESIZE, &resize(80, 24))].concat();
        for b in &wire {
            d.push(std::slice::from_ref(b));
        }
        assert_eq!(d.next_frame().unwrap(), Some((1, CLOSE, vec![])));
        assert_eq!(d.next_frame().unwrap(), Some((2, RESIZE, vec![80, 0, 24, 0])));
        assert_eq!(d.next_frame().unwrap(), None);
    }
}
