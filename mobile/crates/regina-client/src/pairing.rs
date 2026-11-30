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

pub use regina_wire::pairing::{Refused, SCHEME, VERSION, now_secs};

impl From<Refused> for Error {
    fn from(r: Refused) -> Error {
        match r {
            Refused::Bad(why) => Error::new(ErrorKind::BadPairing, why),
            Refused::Expired => Error::new(ErrorKind::Expired, Refused::Expired.to_string()),
        }
    }
}

/// Reads a code and checks its integrity tag and expiry.
pub fn parse(uri: &str) -> Result<Pairing> {
    Ok(Pairing::parse(uri)?)
}

fn secret_of(c: &Credential) -> &str {
    match c {
        Credential::Secret(s) | Credential::Token(s) => s,
    }
}

/// The host a code names, with `token` as its credential.
pub fn host(pairing: &Pairing, token: String) -> Host {
    Host {
        name: if pairing.name.is_empty() { "Server".into() } else { pairing.name.clone() },
        address: pairing.quic.first().or(pairing.tcp.first()).cloned().unwrap_or_default(),
        tcp_address: pairing.tcp.first().cloned(),
        cert_pin: pairing.cert_pin.clone(),
        token,
        core_id: Some(pairing.core_id.clone()).filter(|s| !s.is_empty()),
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
                // A secret the core no longer knows was used, or ran out.
                Err(e) if e.kind == ErrorKind::AuthRejected && matches!(pairing.credential, Credential::Secret(_)) => {
                    return Err(Error::new(
                        ErrorKind::Expired,
                        "the core refused this pairing code: it was used already or has expired",
                    ));
                }
                Err(e) => return Err(e),
            };
            if !pairing.core_id.is_empty() && link.hello["core"]["id"].as_str() != Some(pairing.core_id.as_str()) {
                return Err(Error::new(ErrorKind::WrongCore, "a different core answered at the code's address"));
            }
            let mut host = host(pairing, String::new());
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

    #[test]
    fn a_code_names_its_host_and_refusals_map_to_error_kinds() {
        let p = Pairing {
            version: VERSION,
            name: "box".into(),
            core_id: "c0ffee".into(),
            quic: vec!["100.64.0.7:4433".into()],
            tcp: vec!["100.64.0.7:4434".into()],
            cert_pin: "ab".repeat(32),
            credential: Credential::Secret("a-one-time-secret-0123456789".into()),
            expires_at: now_secs() + 60,
        };
        let back = parse(&p.to_uri()).unwrap();
        let h = host(&back, "tok".into());
        assert_eq!(h.address, "100.64.0.7:4433");
        assert_eq!(h.tcp_address.as_deref(), Some("100.64.0.7:4434"));
        assert_eq!(h.core_id.as_deref(), Some("c0ffee"));
        let tcp_only = Pairing { quic: vec![], ..p.clone() };
        assert_eq!(host(&tcp_only, String::new()).address, "100.64.0.7:4434");
        assert_eq!(parse("nope").unwrap_err().kind, ErrorKind::BadPairing);
        let old = Pairing { expires_at: 1, ..p };
        assert_eq!(parse(&old.to_uri()).unwrap_err().kind, ErrorKind::Expired);
        assert_eq!(redeem(&old, "phone", Duration::from_secs(1)).unwrap_err().kind, ErrorKind::Expired);
    }
}
