//! The holder protocol (COMPAT H2), spoken over the holder's stream socket:
//! `[kind u8][terminal u32][len u32][payload]`, payload at most 16 MiB.
//! Control payloads are compact JSON, I/O payloads raw bytes.

pub const HEADER: usize = 9;
pub const MAX_PAYLOAD: usize = 16 << 20;

// core -> holder
pub const HELLO: u8 = 1;
pub const SPAWN: u8 = 2;
pub const INPUT: u8 = 3;
pub const RESIZE: u8 = 4;
pub const SIGNAL: u8 = 5;
pub const RELEASE: u8 = 6;
pub const GOODBYE: u8 = 7;
pub const FOREGROUND: u8 = 8;
pub const DRAIN: u8 = 9;

// holder -> core
pub const WELCOME: u8 = 101;
pub const TAIL: u8 = 102;
pub const OUTPUT: u8 = 103;
pub const SPAWNED: u8 = 104;
pub const SPAWN_FAILED: u8 = 105;
pub const EXITED: u8 = 106;
pub const BYE: u8 = 107;
pub const FOREGROUND_IS: u8 = 108;
pub const TERMIOS: u8 = 109;

/// SIGNAL numbers are Unix's on every system (a Windows holder types Ctrl+C
/// for SIGINT and ends the terminal's job for the others).
pub const SIGHUP: i32 = 1;
pub const SIGINT: i32 = 2;
pub const SIGKILL: i32 = 9;
pub const SIGTERM: i32 = 15;

/// The protocol version in HELLO and WELCOME.
pub const VERSION: u64 = 1;
/// The raw output tail a holder keeps per terminal.
pub const TAIL_BYTES: usize = 1 << 20;

pub fn encode_into(out: &mut Vec<u8>, kind: u8, terminal: u32, payload: &[u8]) {
    out.reserve(HEADER + payload.len());
    out.push(kind);
    out.extend_from_slice(&terminal.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
}

pub fn encode(kind: u8, terminal: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER + payload.len());
    encode_into(&mut v, kind, terminal, payload);
    v
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msg {
    pub kind: u8,
    pub terminal: u32,
    pub payload: Vec<u8>,
}

#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
    at: usize,
}

impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) {
        if self.at == self.buf.len() {
            self.buf.clear();
            self.at = 0;
        } else if self.at > 64 * 1024 && self.at * 2 > self.buf.len() {
            self.buf.drain(..self.at);
            self.at = 0;
        }
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message; Err(len) on an oversized one (the link is broken).
    pub fn next_msg(&mut self) -> Result<Option<Msg>, usize> {
        let b = &self.buf[self.at..];
        if b.len() < HEADER {
            return Ok(None);
        }
        let len = u32::from_le_bytes([b[5], b[6], b[7], b[8]]) as usize;
        if len > MAX_PAYLOAD {
            return Err(len);
        }
        if b.len() < HEADER + len {
            return Ok(None);
        }
        let m = Msg { kind: b[0], terminal: u32::from_le_bytes([b[1], b[2], b[3], b[4]]), payload: b[HEADER..HEADER + len].to_vec() };
        self.at += HEADER + len;
        Ok(Some(m))
    }
}

/// Holder socket names beside a base `<dir>/<session>.holder.sock` (P5).
pub fn holder_socket(base: &str, instance8: &str) -> String {
    let stem = base.strip_suffix(".sock").unwrap_or(base);
    format!("{stem}.{instance8}.sock")
}

/// Whether `file` (a name in the base's folder) is a holder socket of `base`.
pub fn is_holder_socket(base_file: &str, file: &str) -> bool {
    let stem = base_file.strip_suffix(".sock").unwrap_or(base_file);
    if file == base_file {
        return true;
    }
    let Some(mid) = file.strip_prefix(stem).and_then(|r| r.strip_prefix('.')).and_then(|r| r.strip_suffix(".sock")) else {
        return false;
    };
    (mid.len() == 8 || mid.len() == 32) && mid.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_in_pieces() {
        let mut rng = crate::testrng::Rng(7);
        for _ in 0..200 {
            let msgs: Vec<Msg> = (0..rng.below(10) + 1)
                .map(|_| Msg {
                    kind: rng.next() as u8,
                    terminal: rng.next() as u32,
                    payload: (0..rng.below(200)).map(|_| rng.next() as u8).collect(),
                })
                .collect();
            let mut wire = Vec::new();
            for m in &msgs {
                encode_into(&mut wire, m.kind, m.terminal, &m.payload);
            }
            let mut d = Decoder::default();
            let mut got = Vec::new();
            for chunk in wire.chunks(rng.below(50) as usize + 1) {
                d.push(chunk);
                while let Some(m) = d.next_msg().unwrap() {
                    got.push(m);
                }
            }
            assert_eq!(got, msgs);
        }
        let mut d = Decoder::default();
        d.push(&encode(OUTPUT, 1, b"")[..5]);
        d.push(&((MAX_PAYLOAD + 1) as u32).to_le_bytes());
        assert_eq!(d.next_msg(), Err(MAX_PAYLOAD + 1));
    }

    #[test]
    fn socket_names() {
        assert_eq!(holder_socket("/r/c.holder.sock", "0011aabb"), "/r/c.holder.0011aabb.sock");
        assert!(is_holder_socket("c.holder.sock", "c.holder.0011aabb.sock"));
        assert!(is_holder_socket("c.holder.sock", &format!("c.holder.{}.sock", "a".repeat(32))));
        assert!(is_holder_socket("c.holder.sock", "c.holder.sock"));
        assert!(!is_holder_socket("c.holder.sock", "c.sock"));
        assert!(!is_holder_socket("c.holder.sock", "c.holder.XYZ.sock"));
    }
}
