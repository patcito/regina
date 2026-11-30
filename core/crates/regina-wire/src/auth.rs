//! The pre-RPC transport auth preamble: `b"REGINA-AUTH\n" + len (u32 LE) + token`.

pub const AUTH_MAGIC: &[u8] = b"REGINA-AUTH\n";
pub const MIN_AUTH_TOKEN_LEN: usize = 16;
pub const MAX_AUTH_TOKEN_LEN: usize = 4096;

/// Constant-time equality comparison for bearer tokens and fixed-width digests.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = if a.len() == b.len() { 0u8 } else { 1u8 };
    for (i, &expected_byte) in b.iter().enumerate() {
        let actual_byte = a.get(i).copied().unwrap_or(0);
        diff |= actual_byte ^ expected_byte;
    }
    diff == 0
}

/// The preamble a client writes first on a direct connection.
pub fn preamble(token: &str) -> std::io::Result<Vec<u8>> {
    if token.len() > MAX_AUTH_TOKEN_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("auth token exceeds {MAX_AUTH_TOKEN_LEN} bytes"),
        ));
    }
    let mut buf = Vec::with_capacity(AUTH_MAGIC.len() + 4 + token.len());
    buf.extend_from_slice(AUTH_MAGIC);
    buf.extend_from_slice(&(token.len() as u32).to_le_bytes());
    buf.extend_from_slice(token.as_bytes());
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preamble_layout_and_limit() {
        let p = preamble("0123456789abcdef").unwrap();
        assert_eq!(&p[..12], AUTH_MAGIC);
        assert_eq!(u32::from_le_bytes(p[12..16].try_into().unwrap()), 16);
        assert_eq!(&p[16..], b"0123456789abcdef");
        assert!(preamble(&"x".repeat(MAX_AUTH_TOKEN_LEN + 1)).is_err());
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abd", b"abc"));
        assert!(!constant_time_eq(b"ab", b"abc"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
    }
}
