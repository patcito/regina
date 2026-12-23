//! Loopback HTTP/1.1 JSON client (core -> plugin) and callback bridge
//! server (plugin -> core) for the Regina Custom Blocks protocol.

use crate::core::Core;
use regina_proto::blocks::parse_loopback_url;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MAX_BODY: usize = 8 << 20; // 8 MiB
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct HttpError(pub String);

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Perform an HTTP/1.1 GET against a loopback provider URL + path and decode JSON.
pub async fn get_json(base_url: &str, path: &str) -> Result<Value, HttpError> {
    request_json("GET", base_url, path, None, DEFAULT_TIMEOUT).await
}

/// Perform an HTTP/1.1 POST with JSON body against a loopback provider URL + path and decode JSON.
pub async fn post_json(base_url: &str, path: &str, body: &Value) -> Result<Value, HttpError> {
    request_json("POST", base_url, path, Some(body), DEFAULT_TIMEOUT).await
}

async fn request_json(
    method: &str,
    base_url: &str,
    path: &str,
    body: Option<&Value>,
    timeout: Duration,
) -> Result<Value, HttpError> {
    let (host, port, prefix) = parse_loopback_url(base_url)
        .ok_or_else(|| HttpError(format!("provider URL must be an http:// loopback address: {base_url}")))?;
    let full_path = format!("{prefix}{path}");
    let payload = match body {
        Some(v) => serde_json::to_vec(v).map_err(|e| HttpError(format!("encode json: {e}")))?,
        None => Vec::new(),
    };

    let work = async move {
        let mut stream = TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|e| HttpError(format!("cannot reach block provider at {host}:{port}: {}", e.kind())))?;
        let _ = stream.set_nodelay(true);

        let head = if body.is_some() {
            format!(
                "{method} {full_path} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: regina-core/{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
                regina_proto::VERSION,
                payload.len()
            )
        } else {
            format!(
                "{method} {full_path} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: regina-core/{}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
                regina_proto::VERSION
            )
        };
        stream
            .write_all(head.as_bytes())
            .await
            .map_err(|e| HttpError(format!("write failed: {}", e.kind())))?;
        if !payload.is_empty() {
            stream
                .write_all(&payload)
                .await
                .map_err(|e| HttpError(format!("write body failed: {}", e.kind())))?;
        }
        stream
            .flush()
            .await
            .map_err(|e| HttpError(format!("flush failed: {}", e.kind())))?;

        let mut buf = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > MAX_BODY {
                        return Err(HttpError("provider reply exceeded 8 MiB".into()));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !buf.is_empty() => break,
                Err(e) => return Err(HttpError(format!("read failed: {}", e.kind()))),
            }
        }

        let (status, resp_body) = parse_http_response(&buf)?;
        if !(200..300).contains(&status) {
            let detail = serde_json::from_slice::<Value>(&resp_body)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
                .unwrap_or_else(|| String::from_utf8_lossy(&resp_body).trim().to_string());
            return Err(HttpError(format!("provider returned HTTP {status}: {detail}")));
        }
        if resp_body.is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_slice(&resp_body)
            .map_err(|e| HttpError(format!("provider returned invalid JSON: {e}")))
    };

    tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| HttpError("block provider request timed out".into()))?
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>), HttpError> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| HttpError("malformed HTTP response from provider".into()))?;
    let head = std::str::from_utf8(&raw[..sep])
        .map_err(|_| HttpError("non-UTF8 HTTP headers from provider".into()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| HttpError("empty HTTP response".into()))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| HttpError(format!("bad HTTP status line: {status_line}")))?;

    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("transfer-encoding")
            && v.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
    }

    let body_raw = &raw[sep + 4..];
    let body = if chunked {
        decode_chunked(body_raw)?
    } else {
        body_raw.to_vec()
    };
    Ok((status, body))
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&data[..pos])
            .map_err(|_| HttpError("bad chunk size".into()))?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| HttpError(format!("invalid chunk size {size_str:?}")))?;
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err(HttpError("truncated chunked body".into()));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ Callback Bridge

/// Starts the loopback HTTP callback server so external plugins can register
/// themselves and issue cross-block / terminal calls.
pub async fn start_bridge(core: Arc<Core>) -> Option<(String, String)> {
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            crate::log(&format!("blocks HTTP bridge failed to bind: {e}"));
            return None;
        }
    };
    let addr = listener.local_addr().ok()?;
    let url = format!("http://127.0.0.1:{}", addr.port());
    let token = crate::store::random_hex(24);
    let info_path = core.paths.file("blocks-http.json");
    let info_bytes = serde_json::to_vec(&json!({
        "url": url,
        "token": token,
        "pid": core.pid,
    }))
    .unwrap();
    let _ = crate::store::write_atomic(&info_path, &info_bytes);

    let tok = token.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                if core.stopping() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            if core.stopping() {
                break;
            }
            let c = core.clone();
            let t = tok.clone();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    DEFAULT_TIMEOUT,
                    handle_bridge_conn(c, &t, stream),
                )
                .await;
            });
        }
    });

    Some((url, token))
}

async fn handle_bridge_conn(
    core: Arc<Core>,
    expected_token: &str,
    mut stream: TcpStream,
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            write_http(&mut stream, 431, &json!({"error": "headers too large"})).await?;
            return Ok(());
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");

    let mut content_len: usize = 0;
    let mut auth_header: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            } else if k.trim().eq_ignore_ascii_case("authorization") {
                auth_header = Some(v.trim().to_string());
            }
        }
    }

    if content_len > MAX_BODY {
        write_http(&mut stream, 413, &json!({"error": "body too large"})).await?;
        return Ok(());
    }

    let body_start = header_end + 4;
    while buf.len() < body_start + content_len {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body_bytes = &buf[body_start..buf.len().min(body_start + content_len)];

    let provided = auth_header
        .as_deref()
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("");
    if !regina_proto::direct::ct_eq(provided.as_bytes(), expected_token.as_bytes()) {
        write_http(&mut stream, 401, &json!({"error": "unauthorized"})).await?;
        return Ok(());
    }

    let body: Value = if body_bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(body_bytes) {
            Ok(v) => v,
            Err(e) => {
                write_http(&mut stream, 400, &json!({"error": format!("invalid json: {e}")}))
                    .await?;
                return Ok(());
            }
        }
    };

    let (status, resp) = route_bridge(&core, method, path, body).await;
    write_http(&mut stream, status, &resp).await
}

async fn route_bridge(core: &Arc<Core>, method: &str, path: &str, body: Value) -> (u16, Value) {
    match (method, path) {
        ("GET", "/v1/health") => (200, json!({"ok": true, "core": core.core_info()})),
        ("GET", "/v1/blocks") => (200, json!({"blocks": core.blocks.list()})),
        ("GET", "/v1/types") => (200, json!({"types": core.blocks.types()})),
        ("GET", "/v1/terminals") => {
            let list: Vec<Value> = core
                .terms()
                .into_iter()
                .map(|t| t.lock().rec.api())
                .collect();
            (200, json!({"terminals": list}))
        }
        ("POST", "/v1/providers/register") => {
            let Some(url) = body.get("url").and_then(|v| v.as_str()) else {
                return (400, json!({"error": "missing url"}));
            };
            match core.blocks.register(core, url).await {
                Ok(v) => (200, v),
                Err(e) => (400, json!({"error": e.message})),
            }
        }
        ("POST", "/v1/providers/unregister") => {
            let Some(url) = body.get("url").and_then(|v| v.as_str()) else {
                return (400, json!({"error": "missing url"}));
            };
            let removed = core.blocks.unregister(core, url);
            (200, json!({"ok": true, "removed": removed}))
        }
        ("POST", p) if p.starts_with("/v1/blocks/") && p.ends_with("/input") => {
            let id = &p["/v1/blocks/".len()..p.len() - "/input".len()];
            let Some(text) = body.get("text").and_then(|v| v.as_str()) else {
                return (400, json!({"error": "missing text"}));
            };
            match core.blocks.input(core, id, text, 0).await {
                Ok(v) => (200, v),
                Err(e) => (400, json!({"error": e.message})),
            }
        }
        ("POST", p) if p.starts_with("/v1/blocks/") && p.ends_with("/call") => {
            let id = &p["/v1/blocks/".len()..p.len() - "/call".len()];
            let Some(m) = body.get("method").and_then(|v| v.as_str()) else {
                return (400, json!({"error": "missing method"}));
            };
            let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
            match core.blocks.call(core, id, m, params, 0).await {
                Ok(v) => (200, v),
                Err(e) => (400, json!({"error": e.message})),
            }
        }
        ("POST", p) if p.starts_with("/v1/terminals/") && p.ends_with("/send") => {
            let term_id = &p["/v1/terminals/".len()..p.len() - "/send".len()];
            let Some(text) = body.get("text").and_then(|v| v.as_str()) else {
                return (400, json!({"error": "missing text"}));
            };
            let enter = body.get("enter").and_then(|v| v.as_bool()).unwrap_or(false);
            match core.blocks.send_to_terminal(core, term_id, text, enter).await {
                Ok(()) => (200, json!({"ok": true})),
                Err(e) => (400, json!({"error": e.message})),
            }
        }
        _ => (404, json!({"error": format!("unknown route {method} {path}")})),
    }
}

async fn write_http(stream: &mut TcpStream, status: u16, body: &Value) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}
