//! Pairing codes: `regina://pair?...`, what the core's `pair` command prints
//! (and shows as a QR code), shared by the core that makes them and the clients that read them.
//!
//! ```text
//! regina://pair?v=1&n=<name>&id=<core id>&q=<host:port>...&t=<host:port>...
//!              &pin=<sha256 hex>&s=<one-time secret>&exp=<unix seconds>&mac=<tag>
//! ```
//!
//! `q` and `t` repeat (QUIC and TLS-over-TCP candidates, best first). A code
//! carries either `s` (a short-lived, single-use pairing secret the core
//! trades for a device token in `pair.redeem`) or `tok` (a long-lived token
//! used as is, for cores without device pairing; `exp=0`). `mac` is
//! HMAC-SHA256, keyed by that secret or token, over every other field: an
//! edited code (another address, another pin) is refused before anything is
//! dialed. It cannot stop someone who replaces the whole code with their own;
//! the connection then still proves the pin and the core id.

use std::fmt;

/// A pairing code's contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pairing {
    pub version: u32,
    pub name: String,
    pub core_id: String,
    /// QUIC `host:port` candidates, best first.
    pub quic: Vec<String>,
    /// TLS-over-TCP `host:port` candidates.
    pub tcp: Vec<String>,
    pub cert_pin: String,
    pub credential: Credential,
    /// Unix seconds after which the code is refused (0: never, a long-lived token).
    pub expires_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Credential {
    /// Short-lived, single use: exchanged for a device token (`pair.redeem`).
    Secret(String),
    /// A long-lived token used as is (cores without device pairing).
    Token(String),
}

/// Why a code is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Malformed, or altered.
    Bad(String),
    /// Past its expiry.
    Expired,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Bad(why) => f.write_str(why),
            Refused::Expired => f.write_str("this pairing code has expired: make a new one on the server"),
        }
    }
}

type Result<T> = std::result::Result<T, Refused>;

pub const SCHEME: &str = "regina://pair";
pub const VERSION: u32 = 1;
const MAC_LEN: usize = 16;

fn bad(why: impl Into<String>) -> Refused {
    Refused::Bad(why.into())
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

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Unpadded base64url.
pub fn b64(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..chunk.len() + 1 {
            out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

pub fn unb64(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = B64.iter().position(|x| *x == c).ok_or_else(|| bad("bad base64"))? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

fn secret_of(c: &Credential) -> &str {
    match c {
        Credential::Secret(s) | Credential::Token(s) => s,
    }
}

/// What the MAC covers: every field but itself, in a fixed order.
fn canonical(p: &Pairing) -> String {
    let kind = match &p.credential {
        Credential::Secret(_) => "s",
        Credential::Token(_) => "tok",
    };
    [
        "regina-pair".to_string(),
        p.version.to_string(),
        p.name.clone(),
        p.core_id.clone(),
        p.quic.join(","),
        p.tcp.join(","),
        p.cert_pin.to_ascii_lowercase(),
        kind.to_string(),
        p.expires_at.to_string(),
    ]
    .join("\n")
}

fn mac(p: &Pairing) -> Vec<u8> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret_of(&p.credential).as_bytes());
    ring::hmac::sign(&key, canonical(p).as_bytes()).as_ref()[..MAC_LEN].to_vec()
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Pairing {
    /// The `regina://pair?...` URI (what the QR code holds).
    pub fn to_uri(&self) -> String {
        let mut q =
            vec![format!("v={}", self.version), format!("n={}", enc(&self.name)), format!("id={}", enc(&self.core_id))];
        q.extend(self.quic.iter().map(|a| format!("q={}", enc(a))));
        q.extend(self.tcp.iter().map(|a| format!("t={}", enc(a))));
        q.push(format!("pin={}", self.cert_pin.to_ascii_lowercase()));
        match &self.credential {
            Credential::Secret(s) => q.push(format!("s={}", enc(s))),
            Credential::Token(t) => q.push(format!("tok={}", enc(t))),
        }
        q.push(format!("exp={}", self.expires_at));
        q.push(format!("mac={}", b64(&mac(self))));
        format!("{SCHEME}?{}", q.join("&"))
    }

    /// Reads a code and checks its MAC and expiry (at `now`, unix seconds).
    pub fn parse_at(uri: &str, now: u64) -> Result<Pairing> {
        let uri = uri.trim();
        let query = uri
            .strip_prefix(SCHEME)
            .and_then(|r| r.strip_prefix('?'))
            .ok_or_else(|| bad("not a Regina pairing code"))?;
        let (mut v, mut name, mut id, mut pin, mut exp, mut tag) = (None, None, None, None, None, None);
        let (mut quic, mut tcp, mut cred) = (Vec::new(), Vec::new(), None);
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, val) = pair.split_once('=').ok_or_else(|| bad(format!("field {pair:?} has no value")))?;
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
                "s" | "tok" if cred.is_some() => return Err(bad("more than one credential")),
                "s" => cred = Some(Credential::Secret(val)),
                "tok" => cred = Some(Credential::Token(val)),
                "exp" => once(&mut exp)?,
                "mac" => once(&mut tag)?,
                // Unknown fields from a newer core are ignored, but not signed:
                // a code only counts for the fields this version reads.
                _ => {}
            }
        }
        let version: u32 = v.ok_or_else(|| bad("no version"))?.parse().map_err(|_| bad("bad version"))?;
        if version != VERSION {
            return Err(bad(format!("pairing code version {version}: update the app")));
        }
        let pin = pin.ok_or_else(|| bad("no certificate pin"))?;
        crate::pin::parse_sha256_hex(&pin).map_err(|e| bad(format!("bad certificate pin: {e}")))?;
        if quic.is_empty() && tcp.is_empty() {
            return Err(bad("no address"));
        }
        let p = Pairing {
            version,
            name: name.unwrap_or_default(),
            core_id: id.unwrap_or_default(),
            quic,
            tcp,
            cert_pin: pin.to_ascii_lowercase(),
            credential: cred.ok_or_else(|| bad("no secret or token"))?,
            expires_at: exp.ok_or_else(|| bad("no expiry"))?.parse().map_err(|_| bad("bad expiry"))?,
        };
        let tag = unb64(&tag.ok_or_else(|| bad("no integrity tag"))?)?;
        if !crate::auth::constant_time_eq(&tag, &mac(&p)) {
            return Err(bad("the pairing code was altered or damaged"));
        }
        if p.expires_at != 0 && now > p.expires_at {
            return Err(Refused::Expired);
        }
        if matches!(p.credential, Credential::Secret(_)) && p.expires_at == 0 {
            return Err(bad("a one-time secret must expire"));
        }
        Ok(p)
    }

    pub fn parse(uri: &str) -> Result<Pairing> {
        Pairing::parse_at(uri, now_secs())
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
            credential: Credential::Secret("s3cr3t-pairing-secret-0123456789".into()),
            expires_at: 2_000_000_000,
        }
    }

    #[test]
    fn a_code_round_trips() {
        let p = sample();
        let uri = p.to_uri();
        assert!(uri.starts_with("regina://pair?v=1&"));
        let back = Pairing::parse_at(&uri, 1_900_000_000).unwrap();
        assert_eq!(back.cert_pin, "ab".repeat(32), "the pin is normalised");
        assert_eq!(back.name, p.name);
        assert_eq!(back.quic, p.quic);
        assert_eq!(back.tcp, p.tcp);
        assert_eq!(back.credential, p.credential);
        let mut token = sample();
        token.credential = Credential::Token("a-long-lived-shared-token-xyz".into());
        token.expires_at = 0;
        assert_eq!(Pairing::parse_at(&token.to_uri(), u64::MAX).unwrap().credential, token.credential);
    }

    #[test]
    fn an_expired_code_is_refused() {
        let uri = sample().to_uri();
        let e = Pairing::parse_at(&uri, 2_000_000_001).unwrap_err();
        assert_eq!(e, Refused::Expired);
        assert!(Pairing::parse_at(&uri, 2_000_000_000).is_ok(), "valid through its last second");
        // A secret that never expires is not a pairing secret.
        let mut forever = sample();
        forever.expires_at = 0;
        assert!(matches!(Pairing::parse_at(&forever.to_uri(), 0).unwrap_err(), Refused::Bad(_)));
    }

    #[test]
    fn every_edited_field_breaks_the_code() {
        let uri = sample().to_uri();
        let edits = [
            ("q=100.64.0.7%3A4433", "q=203.0.113.9%3A4433"),
            ("t=100.64.0.7%3A4434", "t=203.0.113.9%3A4434"),
            (&format!("pin={}", "ab".repeat(32)), &format!("pin={}", "cd".repeat(32))),
            ("exp=2000000000", "exp=2100000000"),
            ("id=0f1e2d3c", "id=ffffffff"),
            ("n=Pat%27s", "n=Evil%27s"),
            ("s=s3cr3t", "s=s3cr3u"),
        ];
        for (from, to) in edits {
            assert!(uri.contains(from), "{from} in {uri}");
            let tampered = uri.replacen(from, to, 1);
            let e = Pairing::parse_at(&tampered, 0).unwrap_err();
            assert!(matches!(e, Refused::Bad(_)), "{from} -> {to}");
        }
        // Dropping an address, or adding one, changes what is signed too.
        let dropped = uri.replacen("&t=100.64.0.7%3A4434", "", 1);
        assert!(matches!(Pairing::parse_at(&dropped, 0).unwrap_err(), Refused::Bad(_)));
        let added = uri.replacen("&pin=", "&q=203.0.113.9%3A1&pin=", 1);
        assert!(matches!(Pairing::parse_at(&added, 0).unwrap_err(), Refused::Bad(_)));
        // Swapping the secret for a token of the same value is a different code.
        let swapped = uri.replacen("&s=", "&tok=", 1);
        assert!(matches!(Pairing::parse_at(&swapped, 0).unwrap_err(), Refused::Bad(_)));
        let no_mac = uri.split("&mac=").next().unwrap().to_string();
        assert!(matches!(Pairing::parse_at(&no_mac, 0).unwrap_err(), Refused::Bad(_)));
    }

    #[test]
    fn malformed_codes_are_refused_cleanly() {
        for bad in [
            "",
            "https://example.com/?v=1",
            "regina://pair",
            "regina://pair?v=2&pin=00",
            "regina://pair?v=1&v=1",
            "regina://pair?v=1&q=a:1&pin=zz&s=x&exp=1&mac=AA",
            "regina://pair?v=1&q=%zz",
            "regina://pair?v=1&q=a:1&s=x&tok=y",
        ] {
            assert!(matches!(Pairing::parse_at(bad, 0).unwrap_err(), Refused::Bad(_)), "{bad:?}");
        }
    }

    #[test]
    fn base64url_round_trips_every_length() {
        for n in 0..40u8 {
            let bytes: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37).wrapping_add(n)).collect();
            assert_eq!(unb64(&b64(&bytes)).unwrap(), bytes);
        }
        assert_eq!(b64(b"\xff\xfe"), "__4");
        assert!(unb64("a+b").is_err());
    }
}
