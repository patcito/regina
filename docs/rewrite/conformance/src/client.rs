//! Clients for every way in: the local socket, direct QUIC and direct
//! TLS-over-TCP, in plain (one JSON-RPC message per line) or framed mode.

use crate::wire::{self, Frame};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc, oneshot};

pub type BoxRead = Box<dyn AsyncRead + Unpin + Send>;
pub type BoxWrite = Box<dyn AsyncWrite + Unpin + Send>;

pub const T: Duration = Duration::from_secs(10);

pub async fn timeout<F: std::future::Future>(d: Duration, what: &str, f: F) -> F::Output {
    tokio::time::timeout(d, f).await.unwrap_or_else(|_| panic!("timed out after {d:?}: {what}"))
}

/// One request line.
pub fn request(id: Value, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

// ---------------------------------------------------------------- plain mode

pub struct Plain {
    pub read: BufReader<BoxRead>,
    pub write: BoxWrite,
    next_id: u64,
    /// Lines without our id seen while waiting for a reply.
    pub notes: VecDeque<Value>,
}

impl Plain {
    pub fn new(read: BoxRead, write: BoxWrite) -> Plain {
        Plain { read: BufReader::new(read), write, next_id: 1, notes: VecDeque::new() }
    }

    pub async fn unix(path: &std::path::Path) -> Plain {
        let s = tokio::net::UnixStream::connect(path).await.unwrap_or_else(|e| panic!("connect {path:?}: {e}"));
        let (r, w) = s.into_split();
        Plain::new(Box::new(r), Box::new(w))
    }

    pub async fn send_line(&mut self, line: &str) {
        self.write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        self.write.flush().await.unwrap();
    }

    /// The next line as JSON (None at end of stream).
    pub async fn next_line(&mut self, d: Duration) -> Option<Value> {
        let mut line = String::new();
        let n = timeout(d, "a line from the server", self.read.read_line(&mut line)).await.unwrap();
        if n == 0 {
            return None;
        }
        Some(serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line:?}")))
    }

    /// The whole reply object (`result` or `error`) to a call.
    pub async fn call_raw(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send_line(&request(json!(id), method, params)).await;
        loop {
            let v = self.next_line(Duration::from_secs(30)).await.expect("connection closed before reply");
            if v["id"] == json!(id) {
                return v;
            }
            self.notes.push_back(v);
        }
    }

    /// The `result` of a call, panicking on an error reply.
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let v = self.call_raw(method, params).await;
        assert!(v.get("error").is_none(), "{method} failed: {v}");
        v["result"].clone()
    }
}

// --------------------------------------------------------------- framed mode

#[derive(Clone)]
pub struct Framed {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    replies: Arc<std::sync::Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    notes: Arc<Mutex<mpsc::UnboundedReceiver<Value>>>,
    frames: Arc<Mutex<(mpsc::UnboundedReceiver<Frame>, VecDeque<Frame>)>>,
    next_id: Arc<AtomicU64>,
    /// Answer the server's PING with PONG (on by default).
    pub auto_pong: Arc<AtomicBool>,
    pub hello: Value,
    pub quic: Option<quinn::Connection>,
}

impl Framed {
    /// Sends `hello` (plain line), reads the plain reply, then runs frames.
    /// `pre` is written first (the auth preamble on a direct connection).
    pub async fn handshake(
        read: BoxRead,
        mut write: BoxWrite,
        pre: &[u8],
        hello: Value,
        quic: Option<quinn::Connection>,
    ) -> Result<Framed, Value> {
        // The preamble and the hello go out in one write: a server that
        // refuses the token may close before a second write, which is its
        // correct answer (D4), not a client failure.
        let mut first = pre.to_vec();
        first.extend_from_slice(format!("{}\n", request(json!(0), "hello", hello)).as_bytes());
        if write.write_all(&first).await.is_err() || write.flush().await.is_err() {
            return Err(json!({"closed": true}));
        }
        let mut read = BufReader::new(read);
        let mut line = String::new();
        let n = timeout(T, "hello reply", read.read_line(&mut line)).await.unwrap_or(0);
        if n == 0 {
            return Err(json!({"closed": true}));
        }
        let reply: Value = serde_json::from_str(&line).unwrap();
        if reply.get("error").is_some() {
            return Err(reply);
        }
        let hello = reply["result"].clone();
        assert_eq!(hello["framed"], true, "hello did not switch to framed: {reply}");
        Ok(Framed::run(Box::new(read), write, hello, quic))
    }

    pub fn run(read: BoxRead, write: BoxWrite, hello: Value, quic: Option<quinn::Connection>) -> Framed {
        let (tx, mut wrx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (ntx, nrx) = mpsc::unbounded_channel();
        let (ftx, frx) = mpsc::unbounded_channel();
        let f = Framed {
            tx: tx.clone(),
            replies: Default::default(),
            notes: Arc::new(Mutex::new(nrx)),
            frames: Arc::new(Mutex::new((frx, VecDeque::new()))),
            next_id: Arc::new(AtomicU64::new(1)),
            auto_pong: Arc::new(AtomicBool::new(true)),
            hello,
            quic: quic.clone(),
        };
        let mut write = write;
        tokio::spawn(async move {
            while let Some(bytes) = wrx.recv().await {
                if write.write_all(&bytes).await.is_err() || write.flush().await.is_err() {
                    return;
                }
            }
        });
        let sink = Sink { tx, replies: f.replies.clone(), notes: ntx, frames: ftx, auto_pong: f.auto_pong.clone() };
        tokio::spawn(read_frames(read, 0, sink.clone()));
        if let Some(conn) = quic {
            // Per-channel unidirectional streams: each carries whole frames.
            tokio::spawn(async move {
                let mut n = 0;
                while let Ok(uni) = conn.accept_uni().await {
                    n += 1;
                    tokio::spawn(read_frames(Box::new(uni), n, sink.clone()));
                }
            });
        }
        f
    }

    pub fn send(&self, channel: u32, kind: u8, payload: &[u8]) {
        let _ = self.tx.send(wire::encode(channel, kind, payload));
    }

    pub fn send_raw(&self, bytes: Vec<u8>) {
        let _ = self.tx.send(bytes);
    }

    pub async fn call_raw(&self, method: &str, params: Value) -> Value {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (otx, orx) = oneshot::channel();
        self.replies.lock().unwrap().insert(json!(id).to_string(), otx);
        self.send(0, wire::DATA, request(json!(id), method, params).as_bytes());
        timeout(Duration::from_secs(30), &format!("reply to {method}"), orx).await.expect("connection gone")
    }

    pub async fn call(&self, method: &str, params: Value) -> Value {
        let v = self.call_raw(method, params).await;
        assert!(v.get("error").is_none(), "{method} failed: {v}");
        v["result"].clone()
    }

    /// The next notification on channel 0 (JSON without an id).
    pub async fn note(&self, d: Duration) -> Option<Value> {
        let mut rx = self.notes.lock().await;
        tokio::time::timeout(d, rx.recv()).await.ok().flatten()
    }

    /// The next frame matching `want`, keeping the others for later.
    pub async fn frame_where(&self, d: Duration, mut want: impl FnMut(&Frame) -> bool) -> Option<Frame> {
        let mut g = self.frames.lock().await;
        let (rx, kept) = &mut *g;
        if let Some(i) = kept.iter().position(&mut want) {
            return kept.remove(i);
        }
        let deadline = tokio::time::Instant::now() + d;
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(f)) if want(&f) => return Some(f),
                Ok(Some(f)) => kept.push_back(f),
                _ => return None,
            }
        }
    }

    pub async fn frame(&self, channel: u32, kind: u8, d: Duration) -> Option<Frame> {
        self.frame_where(d, |f| f.channel == channel && f.kind == kind).await
    }

    /// Reads DATA on `channel` (granting credit as it goes) until the
    /// accumulated bytes contain `needle`; returns everything read.
    pub async fn data_until(&self, channel: u32, needle: &[u8], d: Duration) -> Result<Vec<u8>, Vec<u8>> {
        let deadline = tokio::time::Instant::now() + d;
        let mut got = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.frame(channel, wire::DATA, left).await {
                Some(f) => {
                    self.send(channel, wire::CREDIT, &(f.payload.len() as u32).to_le_bytes());
                    got.extend_from_slice(&f.payload);
                    if contains(&got, needle) {
                        return Ok(got);
                    }
                }
                None => return Err(got),
            }
        }
    }

    /// Every frame received so far, without waiting.
    pub async fn drain(&self) -> Vec<Frame> {
        let mut g = self.frames.lock().await;
        let (rx, kept) = &mut *g;
        while let Ok(f) = rx.try_recv() {
            kept.push_back(f);
        }
        kept.drain(..).collect()
    }
}

#[derive(Clone)]
struct Sink {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    replies: Arc<std::sync::Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    notes: mpsc::UnboundedSender<Value>,
    frames: mpsc::UnboundedSender<Frame>,
    auto_pong: Arc<AtomicBool>,
}

async fn read_frames(mut read: BoxRead, stream: u64, sink: Sink) {
    let mut dec = wire::Decoder::default();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match read.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        dec.push(&buf[..n]);
        while let Ok(Some((channel, kind, payload))) = dec.next_frame() {
            if channel == 0 && kind == wire::DATA {
                let v: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
                if v.get("method").is_none() && v.get("id").is_some() {
                    if let Some(tx) = sink.replies.lock().unwrap().remove(&v["id"].to_string()) {
                        let _ = tx.send(v);
                    }
                } else {
                    let _ = sink.notes.send(v);
                }
                continue;
            }
            if channel == 0 && kind == wire::PING && sink.auto_pong.load(Ordering::SeqCst) {
                let _ = sink.tx.send(wire::encode(0, wire::PONG, &payload));
            }
            let _ = sink.frames.send(Frame { channel, kind, payload, stream });
        }
    }
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// Framed connection over the local socket.
pub async fn framed_unix(path: &std::path::Path, hello: Value) -> Framed {
    let s = tokio::net::UnixStream::connect(path).await.unwrap();
    let (r, w) = s.into_split();
    Framed::handshake(Box::new(r), Box::new(w), b"", hello, None).await.expect("framed hello")
}

// --------------------------------------------------------------- pinned TLS

#[derive(Debug)]
struct Pin(String);

impl rustls::client::danger::ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if sha256_hex(end_entity.as_ref()) == self.0 {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("certificate pin mismatch".into()))
        }
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &algs())
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &algs())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        algs().supported_schemes()
    }
}

#[allow(deprecated)]
fn algs() -> rustls::crypto::WebPkiSupportedAlgorithms {
    rustls::crypto::ring::default_provider().signature_verification_algorithms
}

pub fn sha256_hex(b: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

#[allow(deprecated)]
pub fn tls_config(pin: &str, alpn: &[u8]) -> rustls::ClientConfig {
    let mut c = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pin(pin.to_lowercase())))
        .with_no_client_auth();
    if !alpn.is_empty() {
        c.alpn_protocols = vec![alpn.to_vec()];
    }
    c
}

// --------------------------------------------------------------------- QUIC

pub struct QuicDial {
    pub conn: quinn::Connection,
    pub send: quinn::SendStream,
    pub recv: quinn::RecvStream,
    pub endpoint: quinn::Endpoint,
}

pub async fn quic_connect(addr: &str, pin: &str, alpn: &[u8]) -> Result<(quinn::Endpoint, quinn::Connection), String> {
    let addr: std::net::SocketAddr = addr.parse().map_err(|e| format!("{e}"))?;
    let mut ep = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).map_err(|e| e.to_string())?;
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls_config(pin, alpn)).map_err(|e| e.to_string())?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(crypto));
    let mut tc = quinn::TransportConfig::default();
    tc.initial_mtu(1200);
    tc.min_mtu(1200);
    tc.mtu_discovery_config(None);
    tc.keep_alive_interval(Some(Duration::from_secs(5)));
    tc.max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()));
    tc.datagram_receive_buffer_size(Some(65536));
    cfg.transport_config(Arc::new(tc));
    ep.set_default_client_config(cfg);
    let conn = tokio::time::timeout(T, ep.connect(addr, wire::SERVER_NAME).map_err(|e| e.to_string())?)
        .await
        .map_err(|_| "quic connect timed out".to_string())?
        .map_err(|e| e.to_string())?;
    Ok((ep, conn))
}

/// QUIC connection, stream 0 opened and the auth preamble written.
pub async fn quic_dial(addr: &str, pin: &str, token: &str) -> Result<QuicDial, String> {
    let (endpoint, conn) = quic_connect(addr, pin, wire::ALPN).await?;
    let (mut send, recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
    send.write_all(&wire::preamble(token)).await.map_err(|e| e.to_string())?;
    Ok(QuicDial { conn, send, recv, endpoint })
}

pub async fn quic_framed(addr: &str, pin: &str, token: &str, hello: Value) -> Result<(Framed, quinn::Endpoint), Value> {
    let (endpoint, conn) = quic_connect(addr, pin, wire::ALPN).await.map_err(|e| json!({"dial": e}))?;
    let (send, recv) = conn.open_bi().await.map_err(|e| json!({"dial": e.to_string()}))?;
    let f = Framed::handshake(Box::new(recv), Box::new(send), &wire::preamble(token), hello, Some(conn.clone())).await?;
    Ok((f, endpoint))
}

// -------------------------------------------------------------- TLS over TCP

pub type TlsStream = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

pub async fn tls_connect(addr: &str, pin: &str, alpn: &[u8]) -> Result<TlsStream, String> {
    let tcp = tokio::time::timeout(T, tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| "tcp connect timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_config(pin, alpn)));
    let name = rustls::pki_types::ServerName::try_from(wire::SERVER_NAME).unwrap();
    tokio::time::timeout(T, connector.connect(name, tcp))
        .await
        .map_err(|_| "tls handshake timed out".to_string())?
        .map_err(|e| e.to_string())
}

pub async fn tls_framed(addr: &str, pin: &str, token: &str, hello: Value) -> Result<Framed, Value> {
    let s = tls_connect(addr, pin, wire::ALPN).await.map_err(|e| json!({"dial": e}))?;
    let (r, w) = tokio::io::split(s);
    Framed::handshake(Box::new(r), Box::new(w), &wire::preamble(token), hello, None).await
}

/// A plain-mode TLS connection: the preamble and `first_line` go out in one
/// write. A refused token may close the stream before that write lands, so
/// write errors are left for the read side to show.
pub async fn tls_plain(addr: &str, pin: &str, token: &str, first_line: &str) -> Plain {
    let s = tls_connect(addr, pin, wire::ALPN).await.unwrap();
    let (r, mut w) = tokio::io::split(s);
    let mut first = wire::preamble(token);
    first.extend_from_slice(format!("{first_line}\n").as_bytes());
    let _ = w.write_all(&first).await;
    let _ = w.flush().await;
    Plain::new(Box::new(r), Box::new(w))
}
