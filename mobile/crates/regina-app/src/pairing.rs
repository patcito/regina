//! Pairing: the `regina://pair` payload a core shows as a QR code (and opens
//! as a deep link), and the manual form's validation.
//!
//! The payload is a URL whose query carries the dial. regina-client (Lane A)
//! owns the format and its parser, `regina_client::pairing::parse`, which also
//! checks the code's `mac` (HMAC-SHA256 over the other fields) and its
//! expiry; [`PayloadParser`] is the seam that parser plugs into. Until it is
//! linked, [`QueryParser`] reads the same fields without the HMAC check:
//!
//! ```text
//! regina://pair?v=1&n=<name>&id=<core id>&q=<host:port>&t=<host:port>
//!              &pin=<sha256 hex>&s=<one-time secret>&exp=<unix seconds>&mac=<tag>
//! ```
//!
//! `q` (QUIC) and `t` (TLS over TCP) may repeat, best first: the first of each
//! is kept. `tok` replaces `s` for a long-lived token. Spelled-out names are
//! accepted too (`name`, `addr` or `host` with `port`, `fp`, `token`,
//! `secret`), for a code typed or linked by hand; `pin` and `fp` take
//! `sha256:<hex>` or colons, as herdr-core's `parse_fingerprint` does.

use serde::{Deserialize, Serialize};

/// A pairing, parsed or typed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PairingInfo {
    pub address: String,
    pub port: u16,
    /// Lowercase hex, 64 characters (required: no trust on first use).
    pub cert_sha256: String,
    pub token: String,
    pub name: String,
    /// The token is a short-lived pairing secret rather than a long-lived key.
    pub one_time: bool,
    /// The TLS-over-TCP fallback `host:port`, when the code names one.
    pub tcp_address: String,
    /// The core's permanent id, when the code names it.
    pub core_id: String,
    /// Unix seconds after which a one-time secret is refused (0: never).
    pub expires_at: u64,
}

/// Turns a scanned or linked payload into a pairing.
pub trait PayloadParser {
    fn parse(&self, payload: &str) -> Result<PairingInfo, String>;
}

/// The default parser (the format in the module docs).
pub struct QueryParser;

impl PayloadParser for QueryParser {
    fn parse(&self, payload: &str) -> Result<PairingInfo, String> {
        parse_payload(payload)
    }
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
pub fn parse_payload(payload: &str) -> Result<PairingInfo, String> {
    let p = payload.trim();
    let rest = p
        .strip_prefix("regina://pair")
        .or_else(|| p.strip_prefix("regina:///pair"))
        .or_else(|| p.strip_prefix("regina:pair"))
        .or_else(|| p.strip_prefix("/pair"))
        .ok_or("This is not a Regina pairing code.")?;
    let query = rest.trim_start_matches('/').strip_prefix('?').unwrap_or("");
    let query = query.split('#').next().unwrap_or("");
    let mut info = PairingInfo::default();
    let mut port_text = String::new();
    let mut version = String::from("1");
    for pair in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = percent_decode(v)?;
        match k {
            "v" => version = v,
            "host" => info.address = v,
            "port" => port_text = v,
            "q" if !info.address.is_empty() => {} // a later QUIC candidate
            "t" if info.tcp_address.is_empty() => info.tcp_address = v,
            "id" => info.core_id = v,
            "exp" => info.expires_at = v.parse().map_err(|_| "The pairing code's expiry is not a number.")?,
            "addr" | "q" => {
                let (h, port) = split_host_port(&v)?;
                info.address = h;
                if let Some(port) = port {
                    port_text = port.to_string();
                }
            }
            "fp" | "pin" | "cert" => info.cert_sha256 = v,
            "token" | "tok" => info.token = v,
            "secret" | "s" => {
                info.token = v;
                info.one_time = true;
            }
            "name" | "n" => info.name = v,
            _ => {} // a newer core's extra field: ignored
        }
    }
    if version != "1" {
        return Err(format!("This pairing code is version {version}; update Regina to use it."));
    }
    if port_text.is_empty() {
        return Err("The pairing code has no port.".into());
    }
    if info.cert_sha256.trim().is_empty() {
        return Err("The pairing code has no certificate fingerprint.".into());
    }
    if !info.tcp_address.is_empty() {
        // The fallback is dialled with the same token: it must be a real `host:port`.
        match split_host_port(&info.tcp_address) {
            Ok((h, Some(_))) if check_address(&h).is_ok() => {}
            _ => return Err("The pairing code's TCP address is not a host:port.".into()),
        }
    }
    let form = ManualForm {
        address: info.address.clone(),
        port: port_text,
        fingerprint: info.cert_sha256.clone(),
        token: info.token.clone(),
        name: info.name.clone(),
    };
    let checked = validate(&form);
    match checked.result {
        Some(mut ok) => {
            ok.one_time = info.one_time;
            ok.tcp_address = info.tcp_address;
            ok.core_id = info.core_id;
            ok.expires_at = info.expires_at;
            Ok(ok)
        }
        None => Err(checked.first_error().unwrap_or("The pairing code is incomplete.").to_string()),
    }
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

/// herdr-core's fingerprint rules: 64 hex digits, `sha256:` and colons allowed.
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

/// The default QUIC port the manual form fills in (herdr-core has no default;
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
        // herdr-core has no trust on first use: every dial pins the certificate.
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
    if token.is_empty() {
        c.token = "Enter the token from the host's config (quic_auth_token or a client key).".into();
    } else if token.chars().any(char::is_whitespace) {
        c.token = "A token has no spaces.".into();
    } else if token.len() > 4096 {
        c.token = "That token is too long.".into();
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

    #[test]
    fn payloads_parse_in_every_spelling() {
        let p =
            parse_payload(&format!("regina://pair?v=1&host=studio.local&port=4433&fp={FP}&token=abc&name=My%20Studio"))
                .unwrap();
        assert_eq!(p.address, "studio.local");
        assert_eq!(p.port, 4433);
        assert_eq!(p.cert_sha256, FP);
        assert_eq!(p.token, "abc");
        assert_eq!(p.name, "My Studio");
        assert!(!p.one_time);
        let upper = FP.to_ascii_uppercase();
        let colons: String =
            upper.as_bytes().chunks(2).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(":");
        let q = parse_payload(&format!("regina://pair?addr=%5Bfe80%3A%3A1%5D%3A9000&fp=sha256:{colons}&secret=s3"))
            .unwrap();
        assert_eq!((q.address.as_str(), q.port), ("fe80::1", 9000));
        assert_eq!(q.cert_sha256, FP);
        assert!(q.one_time);
        assert_eq!(q.name, "fe80::1", "no name: the address");
        // The deep link's path form.
        assert!(parse_payload(&format!("/pair?host=10.0.0.2&port=1&fp={FP}&token=t")).is_ok());
        // An unknown field from a newer core is ignored.
        assert!(parse_payload(&format!("regina://pair?host=a&port=1&fp={FP}&token=t&extra=1")).is_ok());
    }

    #[test]
    fn regina_client_codes_parse() {
        let code = format!(
            "regina://pair?v=1&n=Studio&id=c0ffee&q=10.0.0.2%3A4433&q=studio.local%3A4433&t=10.0.0.2%3A4434&pin={FP}&s=one-time&exp=1900000000&mac=abc"
        );
        let p = parse_payload(&code).unwrap();
        assert_eq!((p.address.as_str(), p.port), ("10.0.0.2", 4433), "the first QUIC candidate");
        assert_eq!(p.tcp_address, "10.0.0.2:4434");
        assert_eq!((p.name.as_str(), p.core_id.as_str(), p.expires_at), ("Studio", "c0ffee", 1_900_000_000));
        assert!(p.one_time);
        assert_eq!(p.token, "one-time");
        let long = parse_payload(&format!("regina://pair?v=1&q=%5B%3A%3A1%5D%3A9&pin={FP}&tok=keep&exp=0")).unwrap();
        assert_eq!((long.address.as_str(), long.port, long.one_time), ("::1", 9, false));
        assert!(parse_payload(&format!("regina://pair?q=a%3A1&pin={FP}&s=x&exp=soon")).unwrap_err().contains("expiry"));
    }

    #[test]
    fn bad_payloads_say_why() {
        let e = |s: &str| parse_payload(s).unwrap_err();
        assert_eq!(e("https://example.com"), "This is not a Regina pairing code.");
        assert_eq!(
            e(&format!("regina://pair?v=2&host=a&port=1&fp={FP}&token=t")),
            "This pairing code is version 2; update Regina to use it."
        );
        assert_eq!(e(&format!("regina://pair?host=a&fp={FP}&token=t")), "The pairing code has no port.");
        assert_eq!(e("regina://pair?host=a&port=1&token=t"), "The pairing code has no certificate fingerprint.");
        assert!(e(&format!("regina://pair?host=a&port=1&fp={FP}")).starts_with("Enter the token"));
        assert!(e("regina://pair?host=a&port=1&fp=zz&token=t").contains("64 hex digits"));
        assert_eq!(e("regina://pair?host=a%2&port=1"), "a broken %-escape in the pairing code");
        assert!(e(&format!("regina://pair?host=a&port=70000&fp={FP}&token=t")).contains("1 to 65535"));
        // The TCP fallback is dialled with the same token: it must be a host:port.
        assert_eq!(
            e(&format!("regina://pair?q=a%3A1&t=bad%20host%3A2&pin={FP}&tok=t")),
            "The pairing code's TCP address is not a host:port."
        );
        assert_eq!(
            e(&format!("regina://pair?q=a%3A1&t=b.local&pin={FP}&tok=t")),
            "The pairing code's TCP address is not a host:port."
        );
        assert!(parse_payload(&format!("regina://pair?q=a%3A1&t=%5B%3A%3A1%5D%3A2&pin={FP}&tok=t")).is_ok());
    }

    #[test]
    fn the_manual_form_validates_each_field() {
        let ok = validate(&ManualForm {
            address: " studio.local ".into(),
            port: String::new(),
            fingerprint: format!("sha256:{}", FP.to_uppercase()),
            token: "tok".into(),
            name: String::new(),
        });
        let r = ok.result.unwrap();
        assert_eq!(
            (r.address.as_str(), r.port, r.cert_sha256.as_str(), r.name.as_str()),
            ("studio.local", 4433, FP, "studio.local")
        );
        // No trust on first use: a blank fingerprint is refused, as herdr-core and regina-client would.
        let unpinned =
            validate(&ManualForm { address: "studio.local".into(), token: "t".into(), ..Default::default() });
        assert!(unpinned.result.is_none());
        assert_eq!(unpinned.fingerprint, FINGERPRINT_NEEDED);
        let inline = validate(&ManualForm {
            address: "10.0.0.2:9000".into(),
            token: "t".into(),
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
        assert_eq!(bad.token, "A token has no spaces.");
        assert!(bad.name.contains("64"));
        assert_eq!(validate(&ManualForm::default()).address, "Enter the host's address.");
        assert!(
            validate(&ManualForm { address: "300.1.1.1".into(), token: "t".into(), ..Default::default() })
                .address
                .contains("IPv4")
        );
        assert!(
            validate(&ManualForm { address: "fe80::zz".into(), token: "t".into(), ..Default::default() })
                .address
                .contains("IPv6")
        );
        assert!(
            validate(&ManualForm { address: "-x.local".into(), token: "t".into(), ..Default::default() })
                .result
                .is_none()
        );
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
