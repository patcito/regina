//! Direct connections (COMPAT D): the auth preamble, QUIC datagrams and the
//! TLS identity facts both transports share.

/// TLS ALPN of QUIC and TLS-over-TCP.
pub const ALPN: &[u8] = b"regina/1";
/// The server name clients send; the certificate is pinned, never checked by name.
pub const SERVER_NAME: &str = "regina.local";
pub const AUTH_MAGIC: &[u8; 12] = b"REGINA-AUTH\n";
pub const MAX_TOKEN: usize = 4096;
/// A shared token must be at least this long to open a listener.
pub const MIN_TOKEN: usize = 16;

pub const DGRAM_KEY: u8 = 1;
pub const DGRAM_ECHO_SYNC: u8 = 2;
pub const MAX_DATAGRAM: usize = 1150;

/// The preamble a client writes before plain mode starts.
pub fn preamble(token: &[u8]) -> Vec<u8> {
    let mut v = AUTH_MAGIC.to_vec();
    v.extend_from_slice(&(token.len() as u32).to_le_bytes());
    v.extend_from_slice(token);
    v
}

/// Constant-time equality (the length may leak, the content does not).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Whether a shared token may open a listener (D1).
pub fn token_ok(t: &str) -> bool {
    t.chars().count() >= MIN_TOKEN && t.len() <= MAX_TOKEN && !t.trim().is_empty()
}

/// A token's length field: 0 or more than 4096 is refused.
pub fn token_len_ok(n: u32) -> bool {
    n > 0 && n as usize <= MAX_TOKEN
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Datagram<'a> {
    Key { channel: u32, seq: u64, bytes: &'a [u8] },
    EchoSync { channel: u32, ack: u64, flags: u8, payload: &'a [u8] },
}

pub fn key_datagram(channel: u32, seq: u64, bytes: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(13 + bytes.len());
    v.push(DGRAM_KEY);
    v.extend_from_slice(&channel.to_le_bytes());
    v.extend_from_slice(&seq.to_le_bytes());
    v.extend_from_slice(bytes);
    v
}

pub fn echo_sync(channel: u32, ack: u64, flags: u8) -> [u8; 14] {
    let mut v = [0u8; 14];
    v[0] = DGRAM_ECHO_SYNC;
    v[1..5].copy_from_slice(&channel.to_le_bytes());
    v[5..13].copy_from_slice(&ack.to_le_bytes());
    v[13] = flags;
    v
}

/// Decodes a datagram; anything malformed is None (and ignored).
pub fn parse_datagram(p: &[u8]) -> Option<Datagram<'_>> {
    if p.len() > MAX_DATAGRAM {
        return None;
    }
    match *p.first()? {
        DGRAM_KEY if p.len() >= 13 => Some(Datagram::Key {
            channel: u32::from_le_bytes(p[1..5].try_into().ok()?),
            seq: u64::from_le_bytes(p[5..13].try_into().ok()?),
            bytes: &p[13..],
        }),
        DGRAM_ECHO_SYNC if p.len() >= 14 => Some(Datagram::EchoSync {
            channel: u32::from_le_bytes(p[1..5].try_into().ok()?),
            ack: u64::from_le_bytes(p[5..13].try_into().ok()?),
            flags: p[13],
            payload: &p[14..],
        }),
        _ => None,
    }
}

/// A pin as clients write it: optional `sha256:` prefix, colons, any case.
pub fn normalize_pin(s: &str) -> Option<String> {
    let s = s.trim();
    let s = s.strip_prefix("sha256:").or_else(|| s.strip_prefix("SHA256:")).unwrap_or(s);
    let hex: String = s.chars().filter(|c| *c != ':').collect::<String>().to_ascii_lowercase();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

pub fn hex(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preamble_layout() {
        let p = preamble(b"tok");
        assert_eq!(&p[..12], b"REGINA-AUTH\n");
        assert_eq!(&p[12..16], &3u32.to_le_bytes());
        assert_eq!(&p[16..], b"tok");
    }

    #[test]
    fn datagrams_round_trip() {
        let k = key_datagram(5, 9, b"ab");
        assert_eq!(parse_datagram(&k), Some(Datagram::Key { channel: 5, seq: 9, bytes: b"ab" }));
        let e = echo_sync(5, 7, 3);
        assert_eq!(parse_datagram(&e), Some(Datagram::EchoSync { channel: 5, ack: 7, flags: 3, payload: b"" }));
        assert_eq!(parse_datagram(&[1, 2, 3]), None);
        assert_eq!(parse_datagram(&[9; 20]), None);
        assert_eq!(parse_datagram(&vec![1u8; MAX_DATAGRAM + 1]), None);
    }

    #[test]
    fn tokens_and_pins() {
        assert!(!token_ok("short"));
        assert!(!token_ok("                    "));
        assert!(token_ok("pair-token-0123456789abcdef"));
        assert!(!token_len_ok(0) && token_len_ok(1) && !token_len_ok(4097));
        assert!(ct_eq(b"abc", b"abc") && !ct_eq(b"abc", b"abd") && !ct_eq(b"a", b"ab"));
        let pin = "AB".repeat(32);
        assert_eq!(normalize_pin(&format!("sha256:{pin}")), Some("ab".repeat(32)));
        let colons: Vec<String> = (0..32).map(|_| "ab".to_string()).collect();
        assert_eq!(normalize_pin(&colons.join(":")), Some("ab".repeat(32)));
        assert_eq!(normalize_pin("abc"), None);
        assert_eq!(unhex(&hex(&[0, 255, 16])), Some(vec![0, 255, 16]));
    }

    #[test]
    fn fuzz_datagrams() {
        let mut rng = crate::testrng::Rng(42);
        for _ in 0..2000 {
            let len = rng.below(40);
            let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            if let Some(Datagram::Key { channel, seq, bytes: b }) = parse_datagram(&bytes) {
                assert_eq!(key_datagram(channel, seq, b), bytes);
            }
        }
    }
}
