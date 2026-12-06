//! Telegram's Bot API over HTTPS: one small HTTP/1.1 client (a connection
//! per call, `Connection: close`), certificates checked against Mozilla's
//! roots for `api.telegram.org`. No error, log line or answer here ever
//! carries the URL (it holds the token): errors name the method only.
//!
//! Tests point it at a fake Bot API with `REGINA_TELEGRAM_API_BASE`, which is
//! accepted only for a loopback address (plain http there).

use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HOST: &str = "api.telegram.org";
/// The most a reply may hold (getUpdates of 100 long messages is far less).
const REPLY_MAX: usize = 16 << 20;

/// Where calls go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base {
    Telegram,
    /// A fake Bot API on this machine (tests): `http://<loopback>:<port>[/prefix]`.
    Loopback { host: String, port: u16, prefix: String },
}

impl Base {
    /// `REGINA_TELEGRAM_API_BASE`, when it names a loopback address.
    pub fn from_env() -> Base {
        match std::env::var("REGINA_TELEGRAM_API_BASE") {
            Ok(v) if !v.is_empty() => match Base::parse_loopback(&v) {
                Some(b) => b,
                None => {
                    crate::log("REGINA_TELEGRAM_API_BASE is not an http:// loopback address: ignored, the bridge talks to api.telegram.org");
                    Base::Telegram
                }
            },
            _ => Base::Telegram,
        }
    }

    pub fn parse_loopback(v: &str) -> Option<Base> {
        let rest = v.strip_prefix("http://")?;
        let (hostport, prefix) = match rest.find('/') {
            Some(i) => (&rest[..i], rest[i..].trim_end_matches('/')),
            None => (rest, ""),
        };
        let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
            let (h, p) = h.split_once("]:")?;
            (h.to_string(), p)
        } else {
            let (h, p) = hostport.rsplit_once(':')?;
            (h.to_string(), p)
        };
        let port: u16 = port.parse().ok()?;
        let loopback = host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
        (loopback && port != 0).then(|| Base::Loopback { host, port, prefix: prefix.to_string() })
    }
}

/// What went wrong with one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// The network, TLS, a timeout or a reply that is not HTTP/JSON.
    Network(String),
    /// Telegram said no: its `error_code`, its description (cleaned), `retry_after` (429).
    Telegram { code: i64, desc: String, retry_after: Option<u64> },
}

impl ApiError {
    /// The token is not (or no longer) valid.
    pub fn unauthorized(&self) -> bool {
        matches!(self, ApiError::Telegram { code: 401 | 404, .. })
    }

    /// Another reader polls this bot, or a webhook is set.
    pub fn conflict(&self) -> bool {
        matches!(self, ApiError::Telegram { code: 409, .. })
    }

    /// A short reason for the status (never the URL or the token).
    pub fn reason(&self) -> String {
        match self {
            ApiError::Network(m) => m.clone(),
            ApiError::Telegram { code, desc, .. } => format!("Telegram answered {code}: {desc}"),
        }
    }
}

#[allow(deprecated)] // the ring provider: the one the rest of the core uses
fn tls() -> Arc<rustls::ClientConfig> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(cfg)
    })
    .clone()
}

/// One POST; the whole reply (status, body). `path` starts with `/bot`.
async fn post(base: &Base, path: &str, content_type: &str, body: &[u8], timeout: Duration) -> Result<(u16, Vec<u8>), ApiError> {
    let work = async {
        match base {
            Base::Telegram => {
                let tcp = tokio::net::TcpStream::connect((HOST, 443)).await.map_err(|e| ApiError::Network(format!("cannot reach {HOST}: {}", e.kind())))?;
                let _ = tcp.set_nodelay(true);
                let name = rustls::pki_types::ServerName::try_from(HOST).expect("a DNS name");
                let tls = tokio_rustls::TlsConnector::from(tls())
                    .connect(name, tcp)
                    .await
                    .map_err(|e| ApiError::Network(format!("TLS with {HOST} failed: {}", crate::activity::clean(&e.to_string(), 120))))?;
                exchange(tls, HOST, path, content_type, body).await
            }
            Base::Loopback { host, port, prefix } => {
                let tcp = tokio::net::TcpStream::connect((host.as_str(), *port)).await.map_err(|e| ApiError::Network(format!("cannot reach the test Bot API: {}", e.kind())))?;
                exchange(tcp, host, &format!("{prefix}{path}"), content_type, body).await
            }
        }
    };
    tokio::time::timeout(timeout, work).await.map_err(|_| ApiError::Network("timed out".into()))?
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, host: &str, path: &str, content_type: &str, body: &[u8]) -> Result<(u16, Vec<u8>), ApiError> {
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: regina-core/{}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nAccept: application/json\r\n\r\n",
        regina_proto::VERSION,
        body.len()
    );
    let io = |e: std::io::Error| ApiError::Network(format!("connection failed: {}", e.kind()));
    s.write_all(head.as_bytes()).await.map_err(io)?;
    s.write_all(body).await.map_err(io)?;
    s.flush().await.map_err(io)?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match s.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > REPLY_MAX {
                    return Err(ApiError::Network("the reply is too large".into()));
                }
            }
            // A TLS peer that closes without close_notify: what came is all there is.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !buf.is_empty() => break,
            Err(e) => return Err(io(e)),
        }
    }
    parse_reply(&buf).ok_or_else(|| ApiError::Network("not an HTTP reply".into()))
}

/// Status and body of a whole HTTP/1.1 reply (Content-Length, chunked, or up to the end).
pub fn parse_reply(buf: &[u8]) -> Option<(u16, Vec<u8>)> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&buf[..end]).ok()?;
    let rest = &buf[end + 4..];
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let (mut chunked, mut len) = (false, None::<usize>);
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        } else if k == "content-length" {
            len = v.parse().ok();
        }
    }
    let body = if chunked {
        let mut out = Vec::new();
        let mut p = rest;
        loop {
            let nl = p.windows(2).position(|w| w == b"\r\n")?;
            let size_s = std::str::from_utf8(&p[..nl]).ok()?;
            let size = usize::from_str_radix(size_s.split(';').next()?.trim(), 16).ok()?;
            p = &p[nl + 2..];
            if size == 0 {
                break;
            }
            if p.len() < size {
                return None;
            }
            out.extend_from_slice(&p[..size]);
            p = p.get(size + 2..).unwrap_or(&[]);
        }
        out
    } else {
        match len {
            Some(n) => rest.get(..n)?.to_vec(),
            None => rest.to_vec(),
        }
    };
    Some((status, body))
}

/// Reads Telegram's `{ok, result | error_code, description, parameters}`.
fn read_answer(method: &str, status: u16, body: &[u8], token: &str) -> Result<Value, ApiError> {
    let v: Value = serde_json::from_slice(body).map_err(|_| ApiError::Network(format!("{method}: the answer (HTTP {status}) is not JSON")))?;
    if v["ok"] == true {
        return Ok(v["result"].clone());
    }
    // The token out first, then cut: a cut could leave a piece of a token that
    // the replacement no longer finds.
    let mut desc = v["description"].as_str().unwrap_or("no description").to_string();
    if token.len() >= 8 {
        desc = desc.replace(token, "[token]");
        if let Some((_, secret)) = token.split_once(':')
            && secret.len() >= 8
        {
            desc = desc.replace(secret, "[token]");
        }
    }
    let desc = crate::activity::clean(&desc, 200);
    Err(ApiError::Telegram { code: v["error_code"].as_i64().unwrap_or(i64::from(status)), desc, retry_after: v["parameters"]["retry_after"].as_u64() })
}

/// A Bot API client for one base.
#[derive(Clone)]
pub struct Api {
    pub base: Base,
}

impl Api {
    pub fn new(base: Base) -> Api {
        Api { base }
    }

    /// `method` with JSON `params`; Telegram's `result`.
    pub async fn call(&self, token: &str, method: &str, params: &Value, timeout: Duration) -> Result<Value, ApiError> {
        let body = serde_json::to_vec(params).unwrap_or_default();
        let (status, reply) = post(&self.base, &format!("/bot{token}/{method}"), "application/json", &body, timeout)
            .await
            .map_err(|e| match e {
                ApiError::Network(m) => ApiError::Network(format!("{method}: {m}")),
                e => e,
            })?;
        read_answer(method, status, &reply, token)
    }

    pub async fn get_me(&self, token: &str) -> Result<Value, ApiError> {
        self.call(token, "getMe", &json!({}), Duration::from_secs(15)).await
    }

    /// A text file with a caption (multipart).
    pub async fn send_document(&self, token: &str, chat: i64, name: &str, bytes: &[u8], caption: &str, reply_to: Option<i64>) -> Result<Value, ApiError> {
        let boundary = format!("regina{}", crate::store::random_hex(12));
        let mut body = Vec::with_capacity(bytes.len() + 1024);
        let mut field = |k: &str, v: &str| {
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes());
        };
        field("chat_id", &chat.to_string());
        if !caption.is_empty() {
            field("caption", caption);
        }
        if let Some(r) = reply_to {
            field("reply_parameters", &json!({"message_id": r, "allow_sending_without_reply": true}).to_string());
        }
        let safe: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c)).collect();
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"document\"; filename=\"{safe}\"\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n").as_bytes());
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let (status, reply) = post(&self.base, &format!("/bot{token}/sendDocument"), &format!("multipart/form-data; boundary={boundary}"), &body, Duration::from_secs(60))
            .await
            .map_err(|e| match e {
                ApiError::Network(m) => ApiError::Network(format!("sendDocument: {m}")),
                e => e,
            })?;
        read_answer("sendDocument", status, &reply, token)
    }
}

/// The bot's numeric id: the part of a token before `:`.
pub fn bot_id(token: &str) -> Option<i64> {
    let (id, secret) = token.split_once(':')?;
    if id.is_empty() || id.len() > 15 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if secret.len() < 20 || secret.len() > 200 || !secret.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return None;
    }
    id.parse().ok().filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_bases_are_taken() {
        assert_eq!(Base::parse_loopback("http://127.0.0.1:8081"), Some(Base::Loopback { host: "127.0.0.1".into(), port: 8081, prefix: String::new() }));
        assert_eq!(Base::parse_loopback("http://localhost:9/x/"), Some(Base::Loopback { host: "localhost".into(), port: 9, prefix: "/x".into() }));
        assert_eq!(Base::parse_loopback("http://[::1]:7"), Some(Base::Loopback { host: "::1".into(), port: 7, prefix: String::new() }));
        for bad in ["https://127.0.0.1:1", "http://10.0.0.1:80", "http://evil.example:80", "http://127.0.0.1", "http://127.0.0.1:0", "ftp://localhost:1", "http://localhost.evil.example:1"] {
            assert_eq!(Base::parse_loopback(bad), None, "{bad}");
        }
    }

    #[test]
    fn replies_are_parsed() {
        let r = b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}trailing";
        assert_eq!(parse_reply(r), Some((200, b"{\"ok\":true}".to_vec())));
        let c = b"HTTP/1.1 429 Too Many\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"ok\"\r\n6\r\n:true}\r\n0\r\n\r\n";
        assert_eq!(parse_reply(c), Some((429, b"{\"ok\":true}".to_vec())));
        assert_eq!(parse_reply(b"garbage"), None);
        assert_eq!(parse_reply(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"), None);
    }

    #[test]
    fn errors_never_carry_the_token() {
        let token = "123456:ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let body = format!("{{\"ok\":false,\"error_code\":400,\"description\":\"bad {token}\",\"parameters\":{{\"retry_after\":3}}}}");
        let e = read_answer("sendMessage", 400, body.as_bytes(), token).unwrap_err();
        assert!(!e.reason().contains(token), "{e:?}");
        assert_eq!(e, ApiError::Telegram { code: 400, desc: "bad [token]".into(), retry_after: Some(3) });
        // Where the cut to 200 characters would fall inside the token.
        let body = format!("{{\"ok\":false,\"error_code\":400,\"description\":\"{}{token}\"}}", "x".repeat(180));
        let e = read_answer("sendMessage", 400, body.as_bytes(), token).unwrap_err();
        assert!(!e.reason().contains("ABCDEFGHIJ"), "{e:?}");
    }

    #[test]
    fn tokens_name_their_bot() {
        assert_eq!(bot_id("123456789:AAbbccddeeffgghhiijjkkllmmnnoopp"), Some(123456789));
        for bad in ["", "abc:def", "123:short", "123456789:has space in it abcdefghij", ":AAbbccddeeffgghhiijjkk", "0:AAbbccddeeffgghhiijjkkll"] {
            assert_eq!(bot_id(bad), None, "{bad}");
        }
    }
}
