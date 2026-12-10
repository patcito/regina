//! Pairing codes: the `regina://pair?...` link the core's `pair` command
//! prints (and shows as a QR code), shared by the core that writes them and
//! the clients that read them.
//!
//! ```text
//! regina://pair?v=1&n=<name>&id=<core id>&q=<host:port>...&t=<host:port>...
//!              &pin=<sha256 hex>&tok=<token>
//! ```
//!
//! `q` and `t` repeat (QUIC and TLS-over-TCP candidates, best first; at least
//! one of either). `pin` is the SHA-256 of the core's certificate and `tok` is
//! the core's own `quic_auth_token`: the code is that token, nothing is
//! issued or kept for it. Whoever holds the code (a photo of the QR included)
//! has the access the token gives until it is rotated in config.toml.
//!
//! Nothing in the code is signed: a code anyone can make needs no signature,
//! and the connection proves what matters (the pinned certificate, the token,
//! the core id). Unknown fields from a newer core are ignored; `s` (a one-time
//! secret, from an earlier design no core shipped) is refused.

use std::fmt;

/// A pairing code's contents.
#[derive(Clone, PartialEq, Eq)]
pub struct Pairing {
    pub version: u32,
    pub name: String,
    pub core_id: String,
    /// QUIC `host:port` candidates, best first.
    pub quic: Vec<String>,
    /// TLS-over-TCP `host:port` candidates.
    pub tcp: Vec<String>,
    /// Lowercase hex SHA-256 of the core's certificate (DER).
    pub cert_pin: String,
    /// The REGINA-AUTH token (the core's `quic_auth_token`).
    pub token: String,
}

/// Everything but the token, which a `{:?}` in a log must never show.
impl fmt::Debug for Pairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pairing")
            .field("version", &self.version)
            .field("name", &self.name)
            .field("core_id", &self.core_id)
            .field("quic", &self.quic)
            .field("tcp", &self.tcp)
            .field("cert_pin", &self.cert_pin)
            .field("token", &format_args!("<{} bytes>", self.token.len()))
            .finish()
    }
}

/// Why a code is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused(pub String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

type Result<T> = std::result::Result<T, Refused>;

pub const SCHEME: &str = "regina://pair";
pub const VERSION: u32 = 1;
/// The longest code read: a QR code holds under 3 KB, a link not much more.
pub const MAX_URI_LEN: usize = 8 * 1024;
/// Addresses per transport in one code.
pub const MAX_CANDIDATES: usize = 16;
/// The longest name, core id or address a code may carry.
pub const MAX_LABEL_LEN: usize = 256;

fn bad(why: impl Into<String>) -> Refused {
    Refused(why.into())
}

/// Percent-encoding of everything but RFC 3986 unreserved characters.
fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn dec(s: &str) -> Result<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = s.get(i + 1..i + 3).ok_or_else(|| bad("truncated %-escape"))?;
                // Two hex digits exactly (from_str_radix alone takes "+f").
                if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(bad("bad %-escape"));
                }
                out.push(u8::from_str_radix(hex, 16).map_err(|_| bad("bad %-escape"))?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| bad("not UTF-8"))
}

/// Control characters, and the format characters that reorder or hide text.
fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

impl Pairing {
    /// The `regina://pair?...` link (what the QR code holds).
    pub fn to_uri(&self) -> String {
        let mut q =
            vec![format!("v={}", self.version), format!("n={}", enc(&self.name)), format!("id={}", enc(&self.core_id))];
        q.extend(self.quic.iter().map(|a| format!("q={}", enc(a))));
        q.extend(self.tcp.iter().map(|a| format!("t={}", enc(a))));
        q.push(format!("pin={}", self.cert_pin.to_ascii_lowercase()));
        q.push(format!("tok={}", enc(&self.token)));
        format!("{SCHEME}?{}", q.join("&"))
    }

    /// Reads and checks a code. Nothing here dials or blocks.
    pub fn parse(uri: &str) -> Result<Pairing> {
        let uri = uri.trim();
        if uri.len() > MAX_URI_LEN {
            return Err(bad("the pairing code is too long"));
        }
        let query = uri
            .strip_prefix(SCHEME)
            .and_then(|r| r.strip_prefix('?'))
            .ok_or_else(|| bad("not a Regina pairing code"))?;
        let (mut v, mut name, mut id, mut pin, mut token) = (None, None, None, None, None);
        let (mut quic, mut tcp) = (Vec::new(), Vec::new());
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, val) = pair.split_once('=').ok_or_else(|| bad(format!("field {k:?} has no value", k = pair)))?;
            let val = dec(val)?;
            let once = |slot: &mut Option<String>| {
                if slot.replace(val.clone()).is_some() { Err(bad(format!("field {k} given twice"))) } else { Ok(()) }
            };
            match k {
                "v" => once(&mut v)?,
                "n" => once(&mut name)?,
                "id" => once(&mut id)?,
                "q" => quic.push(val),
                "t" => tcp.push(val),
                "pin" => once(&mut pin)?,
                "tok" => once(&mut token)?,
                "s" => return Err(bad("one-time pairing codes are not supported: run `rgn pair` on the server again")),
                // A newer core's extra field.
                _ => {}
            }
            if quic.len() > MAX_CANDIDATES || tcp.len() > MAX_CANDIDATES {
                return Err(bad("too many addresses"));
            }
        }
        let version: u32 = v.ok_or_else(|| bad("no version"))?.parse().map_err(|_| bad("bad version"))?;
        if version != VERSION {
            return Err(bad(format!("pairing code version {version}: update the app")));
        }
        let pin = pin.ok_or_else(|| bad("no certificate pin"))?;
        let pin = crate::pin::parse_sha256_hex(&pin).map_err(|e| bad(format!("bad certificate pin: {e}")))?;
        if quic.is_empty() && tcp.is_empty() {
            return Err(bad("no address"));
        }
        // What the app shows and dials: no control or text-direction
        // characters that could make one thing look like another.
        for (what, text) in [("name", name.as_deref()), ("core id", id.as_deref())] {
            if text.is_some_and(|t| t.len() > MAX_LABEL_LEN || t.chars().any(unsafe_char)) {
                return Err(bad(format!("bad {what}")));
            }
        }
        if quic
            .iter()
            .chain(&tcp)
            .any(|a| a.is_empty() || a.len() > MAX_LABEL_LEN || a.chars().any(|c| c.is_whitespace() || unsafe_char(c)))
        {
            return Err(bad("bad address"));
        }
        let token = token.ok_or_else(|| bad("no token"))?;
        if !(crate::auth::MIN_AUTH_TOKEN_LEN..=crate::auth::MAX_AUTH_TOKEN_LEN).contains(&token.len())
            || token.chars().any(|c| c.is_whitespace() || unsafe_char(c))
        {
            return Err(bad(format!(
                "bad token: {}..={} printable characters",
                crate::auth::MIN_AUTH_TOKEN_LEN,
                crate::auth::MAX_AUTH_TOKEN_LEN
            )));
        }
        Ok(Pairing {
            version,
            name: name.unwrap_or_default(),
            core_id: id.unwrap_or_default(),
            quic,
            tcp,
            cert_pin: crate::pin::hex(&pin),
            token,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Pairing {
        Pairing {
            version: 1,
            name: "Pat's box & co".into(),
            core_id: "0f1e2d3c".into(),
            quic: vec!["100.64.0.7:4433".into(), "[fd00::7]:4433".into()],
            tcp: vec!["100.64.0.7:4434".into()],
            cert_pin: "AB".repeat(32),
            token: "shared+token/with=odd&chars-0123".into(),
        }
    }

    #[test]
    fn a_code_round_trips() {
        let p = sample();
        let uri = p.to_uri();
        assert_eq!(
            uri,
            format!(
                "regina://pair?v=1&n=Pat%27s%20box%20%26%20co&id=0f1e2d3c&q=100.64.0.7%3A4433&q=%5Bfd00%3A%3A7%5D%3A4433\
                 &t=100.64.0.7%3A4434&pin={}&tok=shared%2Btoken%2Fwith%3Dodd%26chars-0123",
                "ab".repeat(32)
            ),
            "the format Lane C's parser reads too"
        );
        let back = Pairing::parse(&uri).unwrap();
        assert_eq!(back.cert_pin, "ab".repeat(32), "the pin is normalised");
        assert_eq!((back.name.as_str(), back.token.as_str()), (p.name.as_str(), p.token.as_str()));
        assert_eq!((&back.quic, &back.tcp), (&p.quic, &p.tcp));
        // The pin in another accepted spelling, and fields a newer core adds.
        let colons: Vec<String> = (0..32).map(|_| "AB".to_string()).collect();
        let other = uri.replacen(&"ab".repeat(32), &format!("sha256:{}", colons.join(":")), 1) + "&exp=0&mac=x&new=1";
        assert_eq!(Pairing::parse(&other).unwrap(), back);
        // TCP only is a code too.
        let tcp_only = Pairing { quic: vec![], ..sample() };
        assert_eq!(Pairing::parse(&tcp_only.to_uri()).unwrap().tcp, tcp_only.tcp);
    }

    #[test]
    fn malformed_codes_are_refused_cleanly() {
        let pin = "ab".repeat(32);
        let tok = "0123456789abcdef";
        for bad in [
            String::new(),
            "https://example.com/?v=1".into(),
            "regina://pair".into(),
            format!("regina://pair?v=2&q=a:1&pin={pin}&tok={tok}"),
            format!("regina://pair?q=a:1&pin={pin}&tok={tok}"),
            format!("regina://pair?v=1&v=1&q=a:1&pin={pin}&tok={tok}"),
            format!("regina://pair?v=1&q=a:1&pin=zz&tok={tok}"),
            format!("regina://pair?v=1&q=a:1&tok={tok}"),
            format!("regina://pair?v=1&pin={pin}&tok={tok}"),
            format!("regina://pair?v=1&q=a:1&pin={pin}"),
            format!("regina://pair?v=1&q=a:1&pin={pin}&tok=short"),
            format!("regina://pair?v=1&q=a:1&pin={pin}&tok={tok}&tok={tok}"),
            format!("regina://pair?v=1&q=a:1&pin={pin}&s={tok}"),
            format!("regina://pair?v=1&q=%zz&pin={pin}&tok={tok}"),
            format!("regina://pair?v=1&q=%+f&pin={pin}&tok={tok}"),
            format!("regina://pair?v=1&q=%C3&pin={pin}&tok={tok}"),
            format!("regina://pair?v=1&q&pin={pin}&tok={tok}"),
        ] {
            assert!(Pairing::parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn hostile_codes_are_refused() {
        let code = |edit: &dyn Fn(&mut Pairing)| {
            let mut p = sample();
            edit(&mut p);
            p.to_uri()
        };
        for (why, uri) in [
            ("bidi override in the name", code(&|p| p.name = "box\u{202E}moc.live".into())),
            ("newline in the name", code(&|p| p.name = "box\nfake line".into())),
            ("a name past its limit", code(&|p| p.name = "n".repeat(MAX_LABEL_LEN + 1))),
            ("control in the core id", code(&|p| p.core_id = "id\u{7}".into())),
            ("too many addresses", code(&|p| p.quic = (0..=MAX_CANDIDATES).map(|i| format!("10.0.0.{i}:1")).collect())),
            ("an empty address", code(&|p| p.tcp = vec![String::new()])),
            ("a space in an address", code(&|p| p.tcp = vec!["a b:1".into()])),
            ("a newline in the token", code(&|p| p.token = "0123456789\nabcdef".into())),
            ("a token past its limit", code(&|p| p.token = "t".repeat(crate::auth::MAX_AUTH_TOKEN_LEN + 1))),
            ("64 bytes of non-hex pin", code(&|p| p.cert_pin = "é".repeat(32))),
        ] {
            assert!(Pairing::parse(&uri).is_err(), "{why}: {uri}");
        }
        let huge = format!("{}&x={}", sample().to_uri(), "a".repeat(MAX_URI_LEN));
        assert!(Pairing::parse(&huge).is_err(), "an oversized code");
        // A non-ASCII name that is only that is fine.
        assert!(Pairing::parse(&code(&|p| p.name = "Pat's 箱 ☕".into())).is_ok());
    }

    #[test]
    fn debug_output_never_holds_the_token() {
        let text = format!("{:?}", sample());
        assert!(!text.contains("shared+token"), "{text}");
        assert!(text.contains("<32 bytes>"), "{text}");
    }
}
