//! Pairing: the `regina://pair` code a core shows as a QR code (and opens as
//! a deep link), and the manual form's validation.
//!
//! The format is regina-core's (`rgn pair`, `regina_wire::pairing`), read by
//! `regina_client::pairing::parse`, which the app plugs into the
//! [`PayloadParser`] seam (mobile/regina/data). [`QueryParser`] applies the
//! same rules without that dependency, for this crate's tests and tools:
//!
//! ```text
//! regina://pair?v=1&n=<name>&id=<core id>&q=<host:port>...&t=<host:port>...
//!              &pin=<sha256 hex>&tok=<token>
//! ```
//!
//! `q` (QUIC) and `t` (TLS over TCP) repeat, best first: **every one is kept
//! and tried**, because a phone on LTE behind a VPN cannot route the LAN or
//! tailnet candidate the core put first (that is what made phase 2 sit on
//! "Reconnecting" for a long time on a real phone; see the README's "The
//! integration").
//! `tok` is the core's own long-lived `quic_auth_token`, so the code is a
//! credential: it is kept only in the secret store. `s` (a one-time secret from
//! an earlier design no core shipped) is refused; unknown fields from a newer
//! core are ignored.

use serde::{Deserialize, Serialize};

/// A pairing, parsed or typed. Its `Debug` never shows the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PairingInfo {
    pub address: String,
    pub port: u16,
    /// Lowercase hex, 64 characters (required: no trust on first use).
    pub cert_sha256: String,
    pub token: String,
    pub name: String,
    /// The TLS-over-TCP fallback `host:port`, when the code names one.
    pub tcp_address: String,
    /// Every QUIC `host:port` the code named, best first (empty for a host
    /// typed into the manual form, which dials `address`:`port`).
    pub quic: Vec<String>,
    /// Every TLS-over-TCP `host:port` the code named, best first.
    pub tcp: Vec<String>,
    /// The core's permanent id, when the code names it.
    pub core_id: String,
}

impl std::fmt::Debug for PairingInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingInfo")
            .field("address", &self.address)
            .field("port", &self.port)
            .field("cert_sha256", &self.cert_sha256)
            .field("token", &format_args!("<{} bytes>", self.token.len()))
            .field("name", &self.name)
            .field("tcp_address", &self.tcp_address)
            .field("quic", &self.quic)
            .field("tcp", &self.tcp)
            .field("core_id", &self.core_id)
            .finish()
    }
}

/// Turns a scanned or linked payload into a pairing.
pub trait PayloadParser {
    fn parse(&self, payload: &str) -> Result<PairingInfo, String>;
}

/// The dependency-free parser (the format in the module docs).
pub struct QueryParser;

impl PayloadParser for QueryParser {
    fn parse(&self, payload: &str) -> Result<PairingInfo, String> {
        parse_payload(payload)
    }
}

/// regina-core's limits (`regina_wire::pairing`, `regina_wire::auth`).
pub const MAX_CODE_LEN: usize = 8 * 1024;
pub const MAX_CANDIDATES: usize = 16;
pub const MAX_LABEL_LEN: usize = 256;
pub const MIN_TOKEN_LEN: usize = 16;
pub const MAX_TOKEN_LEN: usize = 4096;

/// A character that could make one text look like another (controls, bidi overrides).
fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// Whether a token is one regina-core accepts: 16 to 4096 printable characters.
pub fn check_token(token: &str) -> Result<(), String> {
    if token.is_empty() {
        return Err("Enter the token from the host's config (quic_auth_token).".into());
    }
    if token.chars().any(|c| c.is_whitespace() || unsafe_char(c)) {
        return Err("A token has no spaces or control characters.".into());
    }
    if token.len() < MIN_TOKEN_LEN {
        return Err(format!("A token has at least {MIN_TOKEN_LEN} characters."));
    }
    if token.len() > MAX_TOKEN_LEN {
        return Err("That token is too long.".into());
    }
    Ok(())
}

fn percent_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = s.get(i + 1..i + 3).ok_or("a broken %-escape in the pairing code")?;
                out.push(u8::from_str_radix(hex, 16).map_err(|_| "a broken %-escape in the pairing code")?);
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
    String::from_utf8(out).map_err(|_| "the pairing code is not UTF-8".into())
}

/// Parses `regina://pair?...` (also `/pair?...`, the path a deep link arrives as).
/// Reads `regina://pair?...` (also `/pair?...`, the path a deep link arrives as).
pub fn parse_payload(payload: &str) -> Result<PairingInfo, String> {
    let p = payload.trim();
    if p.len() > MAX_CODE_LEN {
        return Err("This pairing code is too long.".into());
    }
    let query = p
        .strip_prefix("regina://pair")
        .or_else(|| p.strip_prefix("/pair"))
        .and_then(|r| r.strip_prefix('?'))
        .ok_or("This is not a Regina pairing code.")?;
    let (mut version, mut name, mut id, mut pin, mut token) = (None, None, None, None, None);
    let (mut quic, mut tcp): (Vec<String>, Vec<String>) = (vec![], vec![]);
    for pair in query.split('#').next().unwrap_or("").split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').ok_or_else(|| format!("The pairing code's field {pair} has no value."))?;
        let v = percent_decode(v)?;
        let once = |slot: &mut Option<String>| match slot.replace(v.clone()) {
            Some(_) => Err(format!("The pairing code gives {k} twice.")),
            None => Ok(()),
        };
        match k {
            "v" => once(&mut version)?,
            "n" => once(&mut name)?,
            "id" => once(&mut id)?,
            "q" => quic.push(v),
            "t" => tcp.push(v),
            "pin" => once(&mut pin)?,
            "tok" => once(&mut token)?,
            "s" => {
                return Err("One-time pairing codes are not supported: run `rgn pair` on the server again.".into());
            }
            _ => {} // a newer core's extra field
        }
        if quic.len() > MAX_CANDIDATES || tcp.len() > MAX_CANDIDATES {
            return Err("The pairing code names too many addresses.".into());
        }
    }
    let version = version.ok_or("The pairing code has no version.")?;
    if version != "1" {
        return Err(format!("This pairing code is version {version}; update Regina to use it."));
    }
    let pin = pin.ok_or("The pairing code has no certificate fingerprint.")?;
    let cert_sha256 = normalize_fingerprint(&pin)?;
    if cert_sha256.is_empty() {
        return Err("The pairing code has no certificate fingerprint.".into());
    }
    for (what, text) in [("name", name.as_deref()), ("core id", id.as_deref())] {
        if text.is_some_and(|t| t.len() > MAX_LABEL_LEN || t.chars().any(unsafe_char)) {
            return Err(format!("The pairing code's {what} is not readable text."));
        }
    }
    let host_port = |a: &str| -> Result<(String, u16), String> {
        if a.len() > MAX_LABEL_LEN || a.chars().any(|c| c.is_whitespace() || unsafe_char(c)) {
            return Err("The pairing code has a bad address.".into());
        }
        match split_host_port(a)? {
            (h, Some(port)) if check_address(&h).is_ok() => Ok((h, port)),
            _ => Err("The pairing code has a bad address.".into()),
        }
    };
    let first = quic.first().or(tcp.first()).ok_or("The pairing code has no address.")?;
    let (address, port) = host_port(first)?;
    for a in quic.iter().chain(&tcp) {
        host_port(a)?;
    }
    let token = token.ok_or("The pairing code has no token.")?;
    check_token(&token).map_err(|e| format!("The pairing code's token is not valid. {e}"))?;
    Ok(PairingInfo {
        name: name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| address.clone()),
        address,
        port,
        cert_sha256,
        token,
        tcp_address: tcp.first().cloned().unwrap_or_default(),
        quic,
        tcp,
        core_id: id.unwrap_or_default(),
    })
}

/// `host`, `host:port`, `[v6]:port` or a bare IPv6 literal.
pub fn split_host_port(text: &str) -> Result<(String, Option<u16>), String> {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix('[') {
        let (h, after) = rest.split_once(']').ok_or("An IPv6 address is missing its closing ].")?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(parse_port(p)?),
            None if after.is_empty() => None,
            None => return Err("Unexpected text after the IPv6 address.".into()),
        };
        return Ok((h.to_string(), port));
    }
    if t.matches(':').count() > 1 {
        return Ok((t.to_string(), None)); // a bare IPv6 literal
    }
    match t.split_once(':') {
        Some((h, p)) => Ok((h.to_string(), Some(parse_port(p)?))),
        None => Ok((t.to_string(), None)),
    }
}

fn parse_port(p: &str) -> Result<u16, String> {
    match p.trim().parse::<u32>() {
        Ok(n) if (1..=65535).contains(&n) => Ok(n as u16),
        _ => Err("The port must be a number from 1 to 65535.".into()),
    }
}

fn valid_ipv4(s: &str) -> bool {
    let parts: Vec<_> = s.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
}

fn valid_ipv6(s: &str) -> bool {
    let s = s.split('%').next().unwrap_or(""); // a zone (fe80::1%en0)
    s.parse::<std::net::Ipv6Addr>().is_ok()
}

fn valid_hostname(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.trim_end_matches('.').split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Checks an address without its port.
pub fn check_address(address: &str) -> Result<(), String> {
    let a = address.trim();
    if a.is_empty() {
        return Err("Enter the host's address.".into());
    }
    if a.contains(':') {
        return if valid_ipv6(a) { Ok(()) } else { Err("That is not a valid IPv6 address.".into()) };
    }
    if a.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return if valid_ipv4(a) { Ok(()) } else { Err("That is not a valid IPv4 address.".into()) };
    }
    if valid_hostname(a) {
        Ok(())
    } else {
        Err("Use a host name (letters, digits, dots, hyphens) or an IP address.".into())
    }
}

/// regina-core's fingerprint rules: 64 hex digits, `sha256:` and colons allowed.
/// Answers the canonical lowercase form, or `""` for blank input (which
/// [`validate`] then refuses: a pin is required).
pub fn normalize_fingerprint(text: &str) -> Result<String, String> {
    let t = text.trim();
    let t = t.strip_prefix("sha256:").or_else(|| t.strip_prefix("SHA256:")).unwrap_or(t);
    let cleaned: String = t.chars().filter(|c| *c != ':' && !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Ok(String::new());
    }
    if cleaned.len() != 64 {
        return Err(format!("A SHA-256 fingerprint has 64 hex digits; this has {}.", cleaned.len()));
    }
    if !cleaned.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("A fingerprint holds only 0-9 and a-f.".into());
    }
    Ok(cleaned.to_ascii_lowercase())
}

/// A fingerprint for people to compare: `AB12 CD34 …`, eight groups to a line.
pub fn display_fingerprint(hex: &str) -> String {
    if hex.is_empty() {
        return String::new();
    }
    let groups: Vec<String> =
        hex.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).to_ascii_uppercase()).collect();
    groups.chunks(8).map(|g| g.join(" ")).collect::<Vec<_>>().join("\n")
}

/// The manual form as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManualForm {
    pub address: String,
    pub port: String,
    pub fingerprint: String,
    pub token: String,
    pub name: String,
}

/// Each field's error (empty when fine) and the pairing when all are fine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    pub address: String,
    pub port: String,
    pub fingerprint: String,
    pub token: String,
    pub name: String,
    pub result: Option<PairingInfo>,
}

impl Checked {
    pub fn first_error(&self) -> Option<&str> {
        [&self.address, &self.port, &self.fingerprint, &self.token, &self.name]
            .into_iter()
            .find(|e| !e.is_empty())
            .map(|s| s.as_str())
    }
}

/// The default QUIC port the manual form fills in (regina-core has no default;
/// its sample config listens on 4433).
pub const DEFAULT_PORT: u16 = 4433;

/// The manual form's error for an empty fingerprint.
pub const FINGERPRINT_NEEDED: &str =
    "Enter the host's certificate fingerprint: the link `rgn pair` prints carries it as pin=.";

pub fn validate(form: &ManualForm) -> Checked {
    let mut c = Checked::default();
    // An address typed with its port ("studio.local:4433") fills the port too.
    let (address, inline_port) = match split_host_port(&form.address) {
        Ok(x) => x,
        Err(e) => {
            c.address = e;
            (form.address.trim().to_string(), None)
        }
    };
    if c.address.is_empty() {
        if let Err(e) = check_address(&address) {
            c.address = e;
        }
    }
    let port =
        if form.port.trim().is_empty() { Ok(inline_port.unwrap_or(DEFAULT_PORT)) } else { parse_port(&form.port) };
    let port = match port {
        Ok(p) => p,
        Err(e) => {
            c.port = e;
            0
        }
    };
    let fp = match normalize_fingerprint(&form.fingerprint) {
        // regina-core has no trust on first use: every dial pins the certificate.
        Ok(f) if f.is_empty() => {
            c.fingerprint = FINGERPRINT_NEEDED.into();
            f
        }
        Ok(f) => f,
        Err(e) => {
            c.fingerprint = e;
            String::new()
        }
    };
    let token = form.token.trim();
    if let Err(e) = check_token(token) {
        c.token = e;
    }
    let name = form.name.trim();
    if name.chars().count() > 64 {
        c.name = "Keep the name under 64 characters.".into();
    }
    if c.first_error().is_none() {
        c.result = Some(PairingInfo {
            address: address.trim().to_string(),
            port,
            cert_sha256: fp,
            token: token.to_string(),
            name: if name.is_empty() { address.trim().to_string() } else { name.to_string() },
            ..Default::default()
        });
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP: &str = "5c1b7f0e2a9d4c3b8e6f1a0d9c8b7a6f5e4d3c2b1a09f8e7d6c5b4a392817060";
    const TOK: &str = "shared-test-token-0123456789";

    #[test]
    fn rgn_pair_codes_parse() {
        let code = format!(
            "regina://pair?v=1&n=Studio&id=c0ffee&q=10.0.0.2%3A4433&q=studio.local%3A4433&t=10.0.0.2%3A4434&pin={FP}&tok={TOK}&later=1"
        );
        let p = parse_payload(&code).unwrap();
        assert_eq!((p.address.as_str(), p.port), ("10.0.0.2", 4433), "the first QUIC candidate");
        assert_eq!(p.tcp_address, "10.0.0.2:4434");
        assert_eq!((p.name.as_str(), p.core_id.as_str()), ("Studio", "c0ffee"));
        assert_eq!((p.cert_sha256.as_str(), p.token.as_str()), (FP, TOK));
        // IPv6, a TCP-only code, no name (the address names it), the deep link's path form.
        let v6 = parse_payload(&format!("regina://pair?v=1&q=%5B%3A%3A1%5D%3A9&pin={FP}&tok={TOK}")).unwrap();
        assert_eq!((v6.address.as_str(), v6.port, v6.name.as_str()), ("::1", 9, "::1"));
        let tcp = parse_payload(&format!("/pair?v=1&t=box.local%3A4434&pin={FP}&tok={TOK}")).unwrap();
        assert_eq!((tcp.address.as_str(), tcp.port, tcp.tcp_address.as_str()), ("box.local", 4434, "box.local:4434"));
        // Its Debug never shows the token.
        let shown = format!("{p:?}");
        assert!(!shown.contains(TOK) && shown.contains("<28 bytes>"), "{shown}");
    }

    #[test]
    fn bad_codes_say_why() {
        let e = |s: &str| parse_payload(s).unwrap_err();
        let ok = format!("q=a.local%3A1&pin={FP}&tok={TOK}");
        assert_eq!(e("https://example.com"), "This is not a Regina pairing code.");
        assert_eq!(e(&format!("regina://pair?{ok}")), "The pairing code has no version.");
        assert_eq!(e(&format!("regina://pair?v=2&{ok}")), "This pairing code is version 2; update Regina to use it.");
        assert!(e(&format!("regina://pair?v=1&q=a.local%3A1&pin={FP}&s=one-time")).contains("not supported"));
        assert_eq!(
            e(&format!("regina://pair?v=1&q=a.local%3A1&tok={TOK}")),
            "The pairing code has no certificate fingerprint."
        );
        assert!(e(&format!("regina://pair?v=1&q=a.local%3A1&pin=zz&tok={TOK}")).contains("64 hex digits"));
        assert_eq!(e(&format!("regina://pair?v=1&pin={FP}&tok={TOK}")), "The pairing code has no address.");
        assert_eq!(
            e(&format!("regina://pair?v=1&q=a.local&pin={FP}&tok={TOK}")),
            "The pairing code has a bad address."
        );
        assert_eq!(e(&format!("regina://pair?v=1&{ok}&t=bad%20host%3A2")), "The pairing code has a bad address.");
        assert_eq!(e(&format!("regina://pair?v=1&q=a.local%3A1&pin={FP}")), "The pairing code has no token.");
        assert!(e(&format!("regina://pair?v=1&q=a.local%3A1&pin={FP}&tok=short")).contains("at least 16"));
        assert_eq!(e(&format!("regina://pair?v=1&v=1&{ok}")), "The pairing code gives v twice.");
        assert!(e(&format!("regina://pair?v=1&n=a%E2%80%AEb&{ok}")).contains("name"));
        assert_eq!(e("regina://pair?v=1&n=a%2"), "a broken %-escape in the pairing code");
        assert!(e(&format!("regina://pair?v=1&{ok}&x={}", "a".repeat(MAX_CODE_LEN))).contains("too long"));
        let many: String = (0..=MAX_CANDIDATES).map(|i| format!("&q=h{i}.local%3A1")).collect();
        assert!(e(&format!("regina://pair?v=1&pin={FP}&tok={TOK}{many}")).contains("too many"));
        assert!(e(&format!("regina://pair?v=1&q=a.local%3A70000&pin={FP}&tok={TOK}")).contains("1 to 65535"));
    }

    #[test]
    fn the_manual_form_validates_each_field() {
        let ok = validate(&ManualForm {
            address: " studio.local ".into(),
            port: String::new(),
            fingerprint: format!("sha256:{}", FP.to_uppercase()),
            token: TOK.into(),
            name: String::new(),
        });
        let r = ok.result.unwrap();
        assert_eq!(
            (r.address.as_str(), r.port, r.cert_sha256.as_str(), r.name.as_str()),
            ("studio.local", 4433, FP, "studio.local")
        );
        // No trust on first use: a blank fingerprint is refused, as regina-core and regina-client would.
        let unpinned =
            validate(&ManualForm { address: "studio.local".into(), token: TOK.into(), ..Default::default() });
        assert!(unpinned.result.is_none());
        assert_eq!(unpinned.fingerprint, FINGERPRINT_NEEDED);
        let inline = validate(&ManualForm {
            address: "10.0.0.2:9000".into(),
            token: TOK.into(),
            fingerprint: FP.into(),
            ..Default::default()
        });
        assert_eq!(inline.result.unwrap().port, 9000);
        let bad = validate(&ManualForm {
            address: "bad host".into(),
            port: "0".into(),
            fingerprint: "abc".into(),
            token: "two words".into(),
            name: "x".repeat(65),
        });
        assert!(bad.result.is_none());
        assert!(bad.address.contains("host name"));
        assert!(bad.port.contains("1 to 65535"));
        assert!(bad.fingerprint.contains("64 hex digits"));
        assert_eq!(bad.token, "A token has no spaces or control characters.");
        assert!(bad.name.contains("64"));
        // regina-core's token rule: 16 to 4096 printable characters.
        let short = validate(&ManualForm { token: "tok".into(), ..Default::default() });
        assert_eq!(short.token, "A token has at least 16 characters.");
        assert!(validate(&ManualForm::default()).token.starts_with("Enter the token"));
        assert_eq!(validate(&ManualForm::default()).address, "Enter the host's address.");
        let v4 = validate(&ManualForm { address: "300.1.1.1".into(), ..Default::default() });
        assert!(v4.address.contains("IPv4"));
        let v6 = validate(&ManualForm { address: "fe80::zz".into(), ..Default::default() });
        assert!(v6.address.contains("IPv6"));
        let dash = validate(&ManualForm {
            address: "-x.local".into(),
            token: TOK.into(),
            fingerprint: FP.into(),
            ..Default::default()
        });
        assert!(dash.result.is_none());
    }

    #[test]
    fn fingerprints_normalize_and_display() {
        assert_eq!(normalize_fingerprint(&format!("SHA256:{}", FP.to_uppercase())).unwrap(), FP);
        assert_eq!(normalize_fingerprint("").unwrap(), "");
        let shown = display_fingerprint(FP);
        assert_eq!(shown.lines().count(), 2);
        assert!(shown.starts_with("5C1B 7F0E 2A9D"));
        assert_eq!(display_fingerprint(""), "");
    }
}
