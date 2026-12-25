//! Click-to-forward for remote localhost links (`127.0.0.1`, `localhost`, `[::1]`, `0.0.0.0`).
//!
//! When a user clicks a localhost URL printed by a terminal on a **remote**
//! machine, this module:
//! - Parses the URL and validates it is an `http://` or `https://` localhost link with a port.
//! - Probes the remote loopback port via `tunnel.open` (so if nothing is listening, we report
//!   briefly and never open a broken browser tab or leak a local listener).
//! - Reuses an existing local forward for the same `(target, remote_port, remote_host)`.
//! - Binds strictly on `127.0.0.1` (loopback only, never `0.0.0.0`), preferring `remote_port`
//!   and falling back to an ephemeral `127.0.0.1:0` port if taken.
//! - Rewrites the URL port (and `0.0.0.0` / `[::1]` -> `127.0.0.1`) while preserving scheme,
//!   userinfo, path, query, and fragment.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::types::{Error, ErrorKind, Result};

const MAX_URL_LEN: usize = 8192;
const MAX_FORWARDS: usize = 64;

/// A parsed `http://` or `https://` localhost URL with an explicit port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalhostLink {
    /// Lowercased scheme: `"http"` or `"https"`.
    pub scheme: String,
    /// Optional `user[:pass]@` authority prefix, including the trailing `@`.
    pub userinfo: String,
    /// Original host token as written (`localhost`, `127.0.0.1`, `[::1]`, `0.0.0.0`).
    pub host: String,
    /// Explicit remote port (`1..=65535`).
    pub port: u16,
    /// Loopback host hint for `tunnel.open` (`Some("127.0.0.1")`, `Some("::1")`, or `None` for any loopback).
    pub remote_host: Option<String>,
    /// Everything after `:port` (path, `?query`, `#fragment`).
    pub tail: String,
}

impl LocalhostLink {
    /// Rewrites the URL to point at `local_port` on local loopback.
    /// Rewrites `0.0.0.0` and `[::1]` to `127.0.0.1` because local forwards bind `127.0.0.1` only.
    pub fn rewrite(&self, local_port: u16) -> String {
        let host = if self.host == "0.0.0.0" || self.host == "[::1]" {
            "127.0.0.1"
        } else {
            self.host.as_str()
        };
        format!("{}://{}{}:{}{}", self.scheme, self.userinfo, host, local_port, self.tail)
    }
}

/// Parses `url` if and only if it is an `http://` or `https://` URL targeting
/// `localhost`, `127.0.0.1`, `[::1]`, or `0.0.0.0` with an explicit port (`1..=65535`).
pub fn parse_localhost_url(url: &str) -> Option<LocalhostLink> {
    if url.is_empty()
        || url.len() > MAX_URL_LEN
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let (scheme_raw, rest) = url.split_once("://")?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }

    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let tail = &rest[auth_end..];
    if authority.is_empty() {
        return None;
    }

    let (userinfo, hostport) = match authority.rfind('@') {
        Some(at) => (&authority[..=at], &authority[at + 1..]),
        None => ("", authority),
    };
    if hostport.is_empty() {
        return None;
    }

    let (host, port_str) = if let Some(rest_v6) = hostport.strip_prefix('[') {
        let close = rest_v6.find(']')?;
        let after = &rest_v6[close + 1..];
        let port_str = after.strip_prefix(':')?;
        (&hostport[..=close + 1], port_str)
    } else {
        let (h, p) = hostport.rsplit_once(':')?;
        if h.contains(':') {
            return None;
        }
        (h, p)
    };

    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }

    let host_lower = host.to_ascii_lowercase();
    let remote_host = match host_lower.as_str() {
        "localhost" | "0.0.0.0" => None,
        "127.0.0.1" => Some("127.0.0.1".to_string()),
        "[::1]" => Some("::1".to_string()),
        _ => return None,
    };

    Some(LocalhostLink {
        scheme,
        userinfo: userinfo.to_string(),
        host: host_lower,
        port,
        remote_host,
        tail: tail.to_string(),
    })
}

/// Builds the `forward.add` JSON-RPC params for a transient click-to-forward on a routed machine.
/// Always binds loopback `"127.0.0.1"` only and sets `"persist": false`.
pub fn forward_add_params(machine: &str, remote_port: u16, remote_host: Option<&str>) -> serde_json::Value {
    let mut p = serde_json::json!({
        "on": machine,
        "port": remote_port,
        "local": "127.0.0.1",
        "persist": false,
    });
    if let Some(h) = remote_host {
        p["host"] = serde_json::json!(h);
    }
    p
}

// ------------------------------------------------------------ Tunnel trait

/// One bidirectional byte stream to a remote loopback port (`tunnel.open`).
pub trait TunnelStream: Send + 'static {
    fn write_all(&mut self, data: &[u8]) -> std::io::Result<()>;
    fn read_chunk(&mut self) -> std::io::Result<Option<Vec<u8>>>;
    fn shutdown_write(&mut self);
    fn close(&mut self);
    /// Splits into independent reader and writer halves for full-duplex pumping.
    fn into_split(self: Box<Self>) -> (Box<dyn TunnelReader>, Box<dyn TunnelWriter>);
}

pub trait TunnelReader: Send + 'static {
    /// Returns `Ok(Some(bytes))` on data, `Ok(None)` on clean EOF, `Err` on error.
    fn read_chunk(&mut self) -> std::io::Result<Option<Vec<u8>>>;
}

pub trait TunnelWriter: Send + 'static {
    fn write_all(&mut self, data: &[u8]) -> std::io::Result<()>;
    fn shutdown_write(&mut self);
    fn close(&mut self);
}

/// Opens a remote loopback tunnel (`tunnel.open`).
pub trait TunnelOpener: Send + Sync + 'static {
    fn open_tunnel(&self, port: u16, host: Option<&str>) -> Result<Box<dyn TunnelStream>>;
}

// ------------------------------------------------------------ ForwardManager

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ForwardKey {
    pub target: String,
    pub remote_port: u16,
    pub remote_host: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Forwarded {
    pub local_port: u16,
    pub reused: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardError {
    NothingListening { port: u16, reason: String },
    BindFailed(String),
    TunnelFailed(String),
}

impl std::fmt::Display for ForwardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ForwardError::NothingListening { port, .. } => {
                write!(f, "Nothing is listening on remote port {port}")
            }
            ForwardError::BindFailed(e) => write!(f, "Could not bind local port: {e}"),
            ForwardError::TunnelFailed(e) => write!(f, "Could not forward port: {e}"),
        }
    }
}

struct ActiveForward {
    local_port: u16,
    stop: Arc<AtomicBool>,
    created: Instant,
}

impl ActiveForward {
    fn stop_now(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake blocking `TcpListener::accept()` immediately.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.local_port)),
            Duration::from_millis(50),
        );
    }
}

impl Drop for ActiveForward {
    fn drop(&mut self) {
        self.stop_now();
    }
}

/// Manages local `127.0.0.1`-only TCP listeners forwarding into remote `tunnel.open` channels.
#[derive(Default)]
pub struct ForwardManager {
    forwards: Mutex<HashMap<ForwardKey, ActiveForward>>,
}

impl ForwardManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Probes the remote port, then reuses or creates a `127.0.0.1` listener forwarding to it.
    pub fn ensure_forward(
        &self,
        key: ForwardKey,
        opener: Arc<dyn TunnelOpener>,
    ) -> std::result::Result<Forwarded, ForwardError> {
        // Probe first: if nothing is listening on the remote loopback port, fail fast
        // without opening a broken browser tab or leaking a local listener.
        match opener.open_tunnel(key.remote_port, key.remote_host.as_deref()) {
            Ok(mut probe) => {
                probe.close();
            }
            Err(e) => {
                // If an old forward existed for a service that stopped, drop it cleanly.
                self.forwards.lock().unwrap().remove(&key);
                return Err(classify_tunnel_error(key.remote_port, e));
            }
        }

        // Reuse an active forward for the same (target, remote_port, remote_host).
        {
            let map = self.forwards.lock().unwrap();
            if let Some(existing) = map.get(&key)
                && !existing.stop.load(Ordering::SeqCst)
            {
                return Ok(Forwarded {
                    local_port: existing.local_port,
                    reused: true,
                });
            }
        }

        // Bind strictly on 127.0.0.1 (loopback only, never 0.0.0.0).
        // Prefer the same port as the remote service; fall back to an ephemeral loopback port.
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, key.remote_port)))
            .or_else(|_| TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))))
            .map_err(|e| ForwardError::BindFailed(e.to_string()))?;
        let addr = listener
            .local_addr()
            .map_err(|e| ForwardError::BindFailed(e.to_string()))?;
        debug_assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        let local_port = addr.port();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = stop.clone();
        let remote_port = key.remote_port;
        let remote_host = key.remote_host.clone();

        let _ = std::thread::Builder::new()
            .name(format!("regina-fwd-{local_port}"))
            .spawn(move || {
                accept_loop(listener, stop_loop, opener, remote_port, remote_host);
            });

        let mut map = self.forwards.lock().unwrap();
        if map.len() >= MAX_FORWARDS
            && let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, v)| v.created)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
        map.insert(
            key,
            ActiveForward {
                local_port,
                stop,
                created: Instant::now(),
            },
        );
        Ok(Forwarded {
            local_port,
            reused: false,
        })
    }

    /// Stops and removes all forwards targeting `target` (e.g. when disconnecting a host).
    pub fn drop_target(&self, target: &str) {
        let mut map = self.forwards.lock().unwrap();
        map.retain(|k, _| k.target != target);
    }

    /// Number of active forwards (for tests/diagnostics).
    pub fn len(&self) -> usize {
        self.forwards.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn classify_tunnel_error(port: u16, err: Error) -> ForwardError {
    let msg = err.message.clone();
    let lower = msg.to_ascii_lowercase();
    let is_refused = matches!(&err.kind, ErrorKind::Rpc(k) if k == "refused")
        || lower.contains("nothing answers on port")
        || lower.contains("connection refused");
    if is_refused {
        ForwardError::NothingListening { port, reason: msg }
    } else {
        ForwardError::TunnelFailed(msg)
    }
}

fn accept_loop(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    opener: Arc<dyn TunnelOpener>,
    remote_port: u16,
    remote_host: Option<String>,
) {
    for incoming in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(sock) = incoming else {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let op = opener.clone();
        let rh = remote_host.clone();
        let _ = std::thread::Builder::new()
            .name(format!("regina-fwd-conn-{remote_port}"))
            .spawn(move || {
                pump_connection(sock, op, remote_port, rh.as_deref());
            });
    }
}

fn pump_connection(
    sock: TcpStream,
    opener: Arc<dyn TunnelOpener>,
    remote_port: u16,
    remote_host: Option<&str>,
) {
    let Ok(tunnel) = opener.open_tunnel(remote_port, remote_host) else {
        let _ = sock.shutdown(Shutdown::Both);
        return;
    };
    let _ = sock.set_nodelay(true);
    let Ok(mut sock_wr) = sock.try_clone() else {
        return;
    };
    let mut sock_rd = sock;
    let (mut tun_rd, mut tun_wr) = tunnel.into_split();

    let up = std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match sock_rd.read(&mut buf) {
                Ok(0) | Err(_) => {
                    tun_wr.shutdown_write();
                    break;
                }
                Ok(n) => {
                    if tun_wr.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        tun_wr.close();
    });

    while let Ok(Some(chunk)) = tun_rd.read_chunk() {
        if sock_wr.write_all(&chunk).is_err() {
            break;
        }
    }
    let _ = sock_wr.shutdown(Shutdown::Write);
    let _ = up.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn parses_valid_localhost_urls_and_ignores_others() {
        let a = parse_localhost_url("http://localhost:3000").unwrap();
        assert_eq!((a.scheme.as_str(), a.host.as_str(), a.port, a.remote_host.as_deref(), a.tail.as_str()), ("http", "localhost", 3000, None, ""));
        assert_eq!(a.rewrite(3000), "http://localhost:3000");
        assert_eq!(a.rewrite(45000), "http://localhost:45000");

        let b = parse_localhost_url("https://user:pass@127.0.0.1:8080/foo/bar?a=1#frag").unwrap();
        assert_eq!(b.userinfo, "user:pass@");
        assert_eq!(b.remote_host.as_deref(), Some("127.0.0.1"));
        assert_eq!(b.rewrite(9090), "https://user:pass@127.0.0.1:9090/foo/bar?a=1#frag");

        let c = parse_localhost_url("http://[::1]:5173/app").unwrap();
        assert_eq!(c.remote_host.as_deref(), Some("::1"));
        assert_eq!(c.rewrite(5173), "http://127.0.0.1:5173/app");

        let d = parse_localhost_url("http://0.0.0.0:8000/?x=1").unwrap();
        assert_eq!(d.remote_host, None);
        assert_eq!(d.rewrite(8000), "http://127.0.0.1:8000/?x=1");
        assert_eq!(d.rewrite(18000), "http://127.0.0.1:18000/?x=1");

        // Non-localhost, missing port, port 0, non-http/https schemes are ignored.
        for ignored in [
            "https://example.com:8080/x",
            "http://192.168.1.5:3000",
            "http://localhost/no-port",
            "http://127.0.0.1/no-port",
            "http://localhost:0",
            "ws://localhost:3000",
            "ssh://localhost:22",
            "file:///tmp/index.html",
            "http://localhost:3000/bad path",
        ] {
            assert_eq!(parse_localhost_url(ignored), None, "should ignore {ignored:?}");
        }
    }

    struct EchoTunnelStream(TcpStream);

    impl TunnelStream for EchoTunnelStream {
        fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
            Write::write_all(&mut self.0, data)
        }
        fn read_chunk(&mut self) -> std::io::Result<Option<Vec<u8>>> {
            let mut buf = [0u8; 4096];
            match Read::read(&mut self.0, &mut buf)? {
                0 => Ok(None),
                n => Ok(Some(buf[..n].to_vec())),
            }
        }
        fn shutdown_write(&mut self) {
            let _ = self.0.shutdown(Shutdown::Write);
        }
        fn close(&mut self) {
            let _ = self.0.shutdown(Shutdown::Both);
        }
        fn into_split(self: Box<Self>) -> (Box<dyn TunnelReader>, Box<dyn TunnelWriter>) {
            let wr = self.0.try_clone().unwrap();
            (Box::new(EchoReader(self.0)), Box::new(EchoWriter(wr)))
        }
    }

    struct EchoReader(TcpStream);
    impl TunnelReader for EchoReader {
        fn read_chunk(&mut self) -> std::io::Result<Option<Vec<u8>>> {
            let mut buf = [0u8; 4096];
            match Read::read(&mut self.0, &mut buf)? {
                0 => Ok(None),
                n => Ok(Some(buf[..n].to_vec())),
            }
        }
    }

    struct EchoWriter(TcpStream);
    impl TunnelWriter for EchoWriter {
        fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
            Write::write_all(&mut self.0, data)
        }
        fn shutdown_write(&mut self) {
            let _ = self.0.shutdown(Shutdown::Write);
        }
        fn close(&mut self) {
            let _ = self.0.shutdown(Shutdown::Both);
        }
    }

    struct LocalEchoOpener {
        backend_port: u16,
        opens: AtomicUsize,
    }

    impl TunnelOpener for LocalEchoOpener {
        fn open_tunnel(&self, port: u16, _host: Option<&str>) -> Result<Box<dyn TunnelStream>> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            if port != self.backend_port {
                return Err(Error::new(
                    ErrorKind::Rpc("refused".into()),
                    format!("nothing answers on port {port} here: connection refused"),
                ));
            }
            let s = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, self.backend_port)))
                .map_err(|e| Error::new(ErrorKind::Rpc("refused".into()), e.to_string()))?;
            Ok(Box::new(EchoTunnelStream(s)))
        }
    }

    #[test]
    fn forward_reuses_falls_back_when_port_taken_and_reports_nothing_listening() {
        // Start a fake "remote" echo service on an ephemeral loopback port.
        let echo_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let remote_port = echo_listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for incoming in echo_listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut s = incoming;
                    let mut buf = [0u8; 1024];
                    if let Ok(n) = s.read(&mut buf)
                        && n > 0
                    {
                        let _ = s.write_all(&buf[..n]);
                    }
                });
            }
        });

        let opener = Arc::new(LocalEchoOpener {
            backend_port: remote_port,
            opens: AtomicUsize::new(0),
        });
        let mgr = ForwardManager::new();

        // 1. Nothing listening on an unused port -> brief error, zero forwards leaked.
        let bad_key = ForwardKey {
            target: "box".into(),
            remote_port: remote_port.wrapping_add(1).max(1),
            remote_host: None,
        };
        let err = mgr.ensure_forward(bad_key, opener.clone()).unwrap_err();
        assert!(matches!(err, ForwardError::NothingListening { .. }), "{err:?}");
        assert!(mgr.is_empty());

        // 2. Remote port IS listening, AND that same local port is already occupied by echo_listener ->
        //    ForwardManager falls back to a different ephemeral 127.0.0.1 port!
        let key = ForwardKey {
            target: "box".into(),
            remote_port,
            remote_host: Some("127.0.0.1".into()),
        };
        let first = mgr.ensure_forward(key.clone(), opener.clone()).unwrap();
        assert!(!first.reused);
        assert_ne!(first.local_port, remote_port, "fell back to a free local port");
        assert_eq!(mgr.len(), 1);

        // Verify data actually flows through the 127.0.0.1 forward to the echo server!
        let mut client = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, first.local_port))).unwrap();
        client.write_all(b"hello-regina").unwrap();
        let mut got = [0u8; 32];
        let n = client.read(&mut got).unwrap();
        assert_eq!(&got[..n], b"hello-regina");

        // 3. Second click for the same (target, remote_port) reuses the exact same local port!
        let second = mgr.ensure_forward(key, opener.clone()).unwrap();
        assert!(second.reused);
        assert_eq!(second.local_port, first.local_port);
        assert_eq!(mgr.len(), 1);

        // 4. Dropping target tears down the forward cleanly.
        mgr.drop_target("box");
        assert!(mgr.is_empty());
    }

    #[test]
    fn forward_add_params_uses_on_loopback_host_only_and_non_persistent() {
        let p = forward_add_params("buildbox", 5173, None);
        assert_eq!(p["on"], "buildbox");
        assert_eq!(p["port"], 5173);
        assert_eq!(p["local"], "127.0.0.1");
        assert_eq!(p["persist"], false);
        assert!(p.get("machine").is_none());
        assert!(p.get("host").is_none());

        let p2 = forward_add_params("buildbox", 8080, Some("::1"));
        assert_eq!(p2["on"], "buildbox");
        assert_eq!(p2["host"], "::1");
        assert_eq!(p2["local"], "127.0.0.1");
        assert_eq!(p2["persist"], false);
    }
}
