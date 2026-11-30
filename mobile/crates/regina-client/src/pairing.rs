//! Pairing codes: `regina://pair?...`, what the core's `pair` command prints
//! (and shows as a QR code), and redeeming one for a device token.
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

use crate::conn::{self, Dial};
use crate::types::{Credential, Error, ErrorKind, Host, Pairing, Result, Transport};
use regina_wire::frame::{self, Decoder};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const SCHEME: &str = "regina://pair";
pub const VERSION: u32 = 1;
const MAC_LEN: usize = 16;

fn bad(why: impl Into<String>) -> Error {
    Error::new(ErrorKind::BadPairing, why)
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
        regina_wire::pin::parse_sha256_hex(&pin).map_err(|e| bad(format!("bad certificate pin: {e}")))?;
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
        if !regina_wire::auth::constant_time_eq(&tag, &mac(&p)) {
            return Err(bad("the pairing code was altered or damaged"));
        }
        if p.expires_at != 0 && now > p.expires_at {
            return Err(Error::new(ErrorKind::Expired, "this pairing code has expired: make a new one on the server"));
        }
        if matches!(p.credential, Credential::Secret(_)) && p.expires_at == 0 {
            return Err(bad("a one-time secret must expire"));
        }
        Ok(p)
    }

    pub fn parse(uri: &str) -> Result<Pairing> {
        Pairing::parse_at(uri, now_secs())
    }

    /// The host this code names, with `token` as its credential.
    pub fn host(&self, token: String) -> Host {
        Host {
            name: if self.name.is_empty() { "Server".into() } else { self.name.clone() },
            address: self.quic.first().or(self.tcp.first()).cloned().unwrap_or_default(),
            tcp_address: self.tcp.first().cloned(),
            cert_pin: self.cert_pin.clone(),
            token,
            core_id: Some(self.core_id.clone()).filter(|s| !s.is_empty()),
        }
    }
}

/// One call on a fresh framed connection, then close.
async fn call_once(link: conn::Link, method: &str, params: Value, timeout: Duration) -> Result<Value> {
    let conn::Link { mut reader, mut writer, leftover, .. } = link;
    let req = json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": params});
    let lost = |e: std::io::Error| Error::new(ErrorKind::Lost, format!("pairing connection: {e}"));
    writer.write_all(&frame::encode(0, frame::DATA, req.to_string().as_bytes())).await.map_err(lost)?;
    writer.flush().await.map_err(lost)?;
    let mut decoder = Decoder::default();
    decoder.push(&leftover);
    let read = async {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            while let Some(f) = decoder.next_frame().map_err(|e| Error::new(ErrorKind::Incompatible, e))? {
                if f.channel != 0 || f.kind != frame::DATA {
                    continue;
                }
                let msg: Value = serde_json::from_slice(&f.payload).unwrap_or(Value::Null);
                if msg["id"] != 2 {
                    continue;
                }
                return match msg.get("error") {
                    Some(e) => {
                        let kind = e["data"]["kind"].as_str().unwrap_or("error").to_string();
                        Err(Error::new(ErrorKind::Rpc(kind), e["message"].as_str().unwrap_or("refused").to_string()))
                    }
                    None => Ok(msg["result"].clone()),
                };
            }
            let n = reader.read(&mut buf).await.map_err(lost)?;
            if n == 0 {
                return Err(Error::new(ErrorKind::Lost, "the core closed the pairing connection"));
            }
            decoder.push(&buf[..n]);
        }
    };
    let result = tokio::time::timeout(timeout, read)
        .await
        .map_err(|_| Error::new(ErrorKind::Timeout, "no answer to pairing"))?;
    let _ = writer.shutdown().await;
    result
}

/// Pairs with the core a code names: dials its candidates (QUIC first, then
/// TLS over TCP) with the code's credential, checks it is the core the code
/// names, and for a one-time secret trades it for this device's own token
/// (`pair.redeem`, named `device`). Blocking; run it off the UI thread.
pub fn redeem(pairing: &Pairing, device: &str, timeout: Duration) -> Result<Host> {
    if pairing.expires_at != 0 && now_secs() > pairing.expires_at {
        return Err(Error::new(ErrorKind::Expired, "this pairing code has expired: make a new one on the server"));
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("cannot start the network runtime: {e}")))?;
    rt.block_on(async {
        let candidates =
            pairing.quic.iter().map(|a| (Transport::Quic, a)).chain(pairing.tcp.iter().map(|a| (Transport::TcpTls, a)));
        let mut last = Error::new(ErrorKind::Unreachable, "no address in the code");
        for (transport, addr) in candidates {
            let dial = Dial {
                addr,
                pin: &pairing.cert_pin,
                token: secret_of(&pairing.credential),
                client: device,
                datagrams: false,
                timeout,
            };
            let link = match conn::dial(transport, &dial).await {
                Ok(link) => link,
                Err(e) if e.retryable() => {
                    last = e;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if !pairing.core_id.is_empty() && link.hello["core"]["id"].as_str() != Some(pairing.core_id.as_str()) {
                return Err(Error::new(ErrorKind::WrongCore, "a different core answered at the code's address"));
            }
            let mut host = pairing.host(String::new());
            // The address that answered goes first.
            match transport {
                Transport::Quic => host.address = addr.clone(),
                Transport::TcpTls => host.tcp_address = Some(addr.clone()),
            }
            if host.core_id.is_none() {
                host.core_id = link.hello["core"]["id"].as_str().map(str::to_owned);
            }
            return match &pairing.credential {
                Credential::Token(t) => {
                    host.token = t.clone();
                    Ok(host)
                }
                Credential::Secret(_) => {
                    let r = call_once(link, "pair.redeem", json!({"name": device}), timeout).await.map_err(
                        |e| match e.kind {
                            ErrorKind::Rpc(k) if k == "expired" => Error::new(ErrorKind::Expired, e.message),
                            _ => e,
                        },
                    )?;
                    let token = r["token"].as_str().filter(|t| t.len() >= regina_wire::auth::MIN_AUTH_TOKEN_LEN);
                    host.token = token
                        .ok_or_else(|| Error::new(ErrorKind::Incompatible, "the core sent no device token"))?
                        .to_string();
                    Ok(host)
                }
            };
        }
        Err(last)
    })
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
        let host = back.host("tok".into());
        assert_eq!(host.address, "100.64.0.7:4433");
        assert_eq!(host.tcp_address.as_deref(), Some("100.64.0.7:4434"));
        assert_eq!(host.core_id.as_deref(), Some("0f1e2d3c"));
        let mut token = sample();
        token.credential = Credential::Token("a-long-lived-shared-token-xyz".into());
        token.expires_at = 0;
        assert_eq!(Pairing::parse_at(&token.to_uri(), u64::MAX).unwrap().credential, token.credential);
    }

    #[test]
    fn an_expired_code_is_refused() {
        let uri = sample().to_uri();
        let e = Pairing::parse_at(&uri, 2_000_000_001).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Expired);
        assert!(Pairing::parse_at(&uri, 2_000_000_000).is_ok(), "valid through its last second");
        // A secret that never expires is not a pairing secret.
        let mut forever = sample();
        forever.expires_at = 0;
        assert_eq!(Pairing::parse_at(&forever.to_uri(), 0).unwrap_err().kind, ErrorKind::BadPairing);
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
            assert_eq!(e.kind, ErrorKind::BadPairing, "{from} -> {to}");
        }
        // Dropping an address, or adding one, changes what is signed too.
        let dropped = uri.replacen("&t=100.64.0.7%3A4434", "", 1);
        assert_eq!(Pairing::parse_at(&dropped, 0).unwrap_err().kind, ErrorKind::BadPairing);
        let added = uri.replacen("&pin=", "&q=203.0.113.9%3A1&pin=", 1);
        assert_eq!(Pairing::parse_at(&added, 0).unwrap_err().kind, ErrorKind::BadPairing);
        // Swapping the secret for a token of the same value is a different code.
        let swapped = uri.replacen("&s=", "&tok=", 1);
        assert_eq!(Pairing::parse_at(&swapped, 0).unwrap_err().kind, ErrorKind::BadPairing);
        let no_mac = uri.split("&mac=").next().unwrap().to_string();
        assert_eq!(Pairing::parse_at(&no_mac, 0).unwrap_err().kind, ErrorKind::BadPairing);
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
            assert_eq!(Pairing::parse_at(bad, 0).unwrap_err().kind, ErrorKind::BadPairing, "{bad:?}");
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
