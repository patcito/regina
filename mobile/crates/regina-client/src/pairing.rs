//! Pairing codes: the `regina://pair?...` link the core's `pair` command
//! prints (and shows as a QR code).
//!
//! ```text
//! regina://pair?v=1&n=<name>&id=<core id>&q=<host:port>...&t=<host:port>...
//!              &pin=<sha256 hex>&tok=<token>
//! ```
//!
//! `q` and `t` repeat (QUIC and TLS-over-TCP candidates, best first). The
//! code carries the core's own `quic_auth_token`: reading one is all pairing
//! is, nothing is exchanged with the core. Whoever holds the code (a photo of
//! the QR included) has the access the token gives until it is rotated on the
//! core, so the app keeps it in the platform's secret store like the token it
//! is. The connection still proves the pinned certificate and, once known,
//! the core id: an edited address cannot reach another server unnoticed.

use crate::types::{Error, ErrorKind, Host, Pairing, Result};

pub use regina_wire::pairing::{MAX_URI_LEN, Refused, SCHEME, VERSION};

impl From<Refused> for Error {
    fn from(r: Refused) -> Error {
        Error::new(ErrorKind::BadPairing, r.0)
    }
}

/// Reads a code and checks it (format, sizes, pin, token). Does not dial.
pub fn parse(uri: &str) -> Result<Pairing> {
    Ok(Pairing::parse(uri)?)
}

/// The host a code names: every QUIC and TCP candidate it lists (the first of
/// each also as the host's `address`/`tcp_address`, for a store written by an
/// older build), so a phone on a network that cannot reach the first one still
/// tries the rest.
pub fn host(pairing: &Pairing) -> Host {
    Host {
        name: if pairing.name.is_empty() { "Server".into() } else { pairing.name.clone() },
        address: pairing.quic.first().or(pairing.tcp.first()).cloned().unwrap_or_default(),
        tcp_address: pairing.tcp.first().cloned(),
        quic_candidates: pairing.quic.clone(),
        tcp_candidates: pairing.tcp.clone(),
        cert_pin: pairing.cert_pin.clone(),
        token: pairing.token.clone(),
        core_id: Some(pairing.core_id.clone()).filter(|s| !s.is_empty()),
        ..Host::default()
    }
}

/// [`parse`], then [`host`].
pub fn host_from_uri(uri: &str) -> Result<Host> {
    parse(uri).map(|p| host(&p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_names_its_host_and_refusals_are_bad_pairing() {
        let p = Pairing {
            version: VERSION,
            name: "box".into(),
            core_id: "c0ffee".into(),
            quic: vec!["100.64.0.7:4433".into()],
            tcp: vec!["100.64.0.7:4434".into()],
            cert_pin: "ab".repeat(32),
            token: "device-token-xyzzy-0123456789".into(),
        };
        let h = host_from_uri(&p.to_uri()).unwrap();
        assert_eq!(h.address, "100.64.0.7:4433");
        assert_eq!(h.tcp_address.as_deref(), Some("100.64.0.7:4434"));
        assert_eq!(h.quic(), ["100.64.0.7:4433"]);
        assert_eq!(h.tcp(), ["100.64.0.7:4434"]);
        assert_eq!(h.core_id.as_deref(), Some("c0ffee"));
        assert_eq!(h.token, p.token);
        // Every candidate is kept, not only the first: a phone on a network
        // that cannot route the first one still has the rest to try.
        let many = Pairing {
            quic: vec!["100.64.0.7:4433".into(), "192.168.1.5:4433".into(), "box.tail.ts.net:4433".into()],
            tcp: vec!["100.64.0.7:4434".into(), "192.168.1.5:4434".into()],
            ..p.clone()
        };
        let h = host_from_uri(&many.to_uri()).unwrap();
        assert_eq!(h.quic(), ["100.64.0.7:4433", "192.168.1.5:4433", "box.tail.ts.net:4433"]);
        assert_eq!(h.tcp(), ["100.64.0.7:4434", "192.168.1.5:4434"]);
        let shown = format!("{h:?}");
        assert!(!shown.contains("xyzzy") && shown.contains("<29 bytes>"), "{shown}");
        let tcp_only = Pairing { quic: vec![], ..p.clone() };
        assert_eq!(host(&tcp_only).address, "100.64.0.7:4434");
        assert_eq!(parse("nope").unwrap_err().kind, ErrorKind::BadPairing);
        let secret = p.to_uri().replacen("&tok=", "&s=", 1);
        assert_eq!(parse(&secret).unwrap_err().kind, ErrorKind::BadPairing, "one-time codes are not a thing");
    }
}
