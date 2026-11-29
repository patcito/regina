//! Zero-extra-dependency pinned-TLS direct TCP fallback transport (`TcpTlsServer`
//! and `dial_tcp_tls`), plus `TransportSelector` for QUIC <-> TCP-TLS migration.

use super::cert::{self, Identity, PinnedCertVerifier};
use crate::rpc::RpcError;
use crate::runtime::Core;
use crate::wire::Conn;
use rustls::crypto::ring;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use tokio::net::{TcpListener, TcpStream, ToSocketAddrs};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

const QUIC_FAILURE_THRESHOLD: u32 = 2;
const TCP_FAILURE_THRESHOLD: u32 = 2;
const QUIC_SEVERE_LOSS_BPS: u32 = 500;
const QUIC_SEVERE_RTT_MS: u32 = 250;
const QUIC_DEGRADED_LOSS_BPS: u32 = 200;
const QUIC_RECOVER_SAMPLES: u32 = 3;
const QUIC_RECOVER_MAX_RTT_MS: u32 = 150;
const QUIC_RECOVER_MAX_LOSS_BPS: u32 = 100;

struct SyncTcpReader<'a>(&'a TcpStream);

impl Read for SyncTcpReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.try_read(buf)
    }
}

struct SyncTcpWriter<'a>(&'a TcpStream);

impl Write for SyncTcpWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.try_write(buf)
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        self.0.try_write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Async TLS 1.3 stream over `tokio::net::TcpStream` using `rustls::Connection`.
pub struct TcpTlsStream {
    tcp: TcpStream,
    tls: rustls::Connection,
    sent_close_notify: bool,
}

impl TcpTlsStream {
    fn new(tcp: TcpStream, tls: rustls::Connection) -> Self {
        let _ = tcp.set_nodelay(true);
        Self { tcp, tls, sent_close_notify: false }
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.tcp.peer_addr()
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.tcp.local_addr()
    }

    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        self.tls.alpn_protocol()
    }

    async fn flush_tls(&mut self) -> io::Result<()> {
        while self.tls.wants_write() {
            self.tcp.writable().await?;
            match self.tls.write_tls(&mut SyncTcpWriter(&self.tcp)) {
                Ok(0) => {
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "EOF writing TLS handshake"));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    async fn handshake(&mut self) -> io::Result<()> {
        while self.tls.is_handshaking() {
            self.flush_tls().await?;
            if !self.tls.is_handshaking() {
                break;
            }
            if self.tls.wants_read() {
                self.tcp.readable().await?;
                match self.tls.read_tls(&mut SyncTcpReader(&self.tcp)) {
                    Ok(0) => {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF during TLS handshake"));
                    }
                    Ok(_) => {
                        if let Err(e) = self.tls.process_new_packets() {
                            let _ = self.tls.write_tls(&mut SyncTcpWriter(&self.tcp));
                            return Err(io::Error::new(io::ErrorKind::InvalidData, e));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        self.flush_tls().await?;
        if self.tls.alpn_protocol() != Some(super::ALPN) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "TLS peer did not negotiate regina/1 ALPN"));
        }
        Ok(())
    }

    fn poll_flush_tls(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.tls.wants_write() {
            match self.tls.write_tls(&mut SyncTcpWriter(&self.tcp)) {
                Ok(0) => {
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::WriteZero, "EOF writing TLS data")));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => match self.tcp.poll_write_ready(cx) {
                    Poll::Ready(Ok(())) => continue,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                    Poll::Pending => return Poll::Pending,
                },
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncRead for TcpTlsStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            match this.tls.reader().read(buf.initialize_unfilled()) {
                Ok(0) => return Poll::Ready(Ok(())),
                Ok(n) => {
                    buf.advance(n);
                    return Poll::Ready(Ok(()));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Poll::Ready(Err(e)),
            }

            if this.tls.wants_write() {
                match this.poll_flush_tls(cx) {
                    Poll::Ready(Ok(())) => {}
                    Poll::Ready(Err(e)) if !this.tls.wants_read() => return Poll::Ready(Err(e)),
                    Poll::Ready(Err(_)) => {}
                    Poll::Pending if !this.tls.wants_read() => return Poll::Pending,
                    Poll::Pending => {}
                }
            }

            match this.tls.read_tls(&mut SyncTcpReader(&this.tcp)) {
                Ok(0) => {
                    if let Err(e) = this.tls.process_new_packets() {
                        return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, e)));
                    }
                }
                Ok(_) => {
                    if let Err(e) = this.tls.process_new_packets() {
                        let _ = this.tls.write_tls(&mut SyncTcpWriter(&this.tcp));
                        return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, e)));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => match this.tcp.poll_read_ready(cx) {
                    Poll::Ready(Ok(())) => continue,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                    Poll::Pending => return Poll::Pending,
                },
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}

impl AsyncWrite for TcpTlsStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        ready!(this.poll_flush_tls(cx))?;
        let n = this.tls.writer().write(buf)?;
        // Push encrypted records to the socket right away so `write_all` callers
        // that do not explicitly `flush` do not stall small frames.
        while this.tls.wants_write() {
            match this.tls.write_tls(&mut SyncTcpWriter(&this.tcp)) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().poll_flush_tls(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if !this.sent_close_notify {
            this.tls.send_close_notify();
            this.sent_close_notify = true;
        }
        ready!(this.poll_flush_tls(cx))?;
        Pin::new(&mut this.tcp).poll_shutdown(cx)
    }
}

/// Builds a `rustls::ServerConfig` for direct TLS 1.3 over TCP using the shared Ed25519 identity.
pub fn server_tls_config(id: &Identity) -> io::Result<Arc<rustls::ServerConfig>> {
    let provider = Arc::new(ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| io::Error::other(format!("rustls tcp server versions: {e}")))?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(id.cert_der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(id.key_der.clone())),
        )
        .map_err(|e| io::Error::other(format!("rustls tcp server cert: {e}")))?;
    tls.alpn_protocols = vec![super::ALPN.to_vec()];
    Ok(Arc::new(tls))
}

/// Builds a `rustls::ClientConfig` pinned to `expected_sha256` for direct TLS 1.3 over TCP.
pub fn client_tls_config(expected_sha256: &str) -> io::Result<Arc<rustls::ClientConfig>> {
    let verifier = PinnedCertVerifier::new(expected_sha256).map_err(io::Error::other)?;
    let provider = Arc::new(ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| io::Error::other(format!("rustls tcp client versions: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    tls.alpn_protocols = vec![super::ALPN.to_vec()];
    Ok(Arc::new(tls))
}

async fn accept_tls_stream(tcp: TcpStream, server_config: Arc<rustls::ServerConfig>) -> io::Result<TcpTlsStream> {
    let conn = rustls::ServerConnection::new(server_config)
        .map_err(|e| io::Error::other(format!("rustls server connection: {e}")))?;
    let mut stream = TcpTlsStream::new(tcp, rustls::Connection::Server(conn));
    stream.handshake().await?;
    Ok(stream)
}

/// Pinned-TLS direct TCP server sharing the core's Ed25519 certificate identity.
pub struct TcpTlsServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    identity: Identity,
    server_config: Arc<rustls::ServerConfig>,
    auth: Arc<cert::Auth>,
}

impl TcpTlsServer {
    /// Binds a pinned-TLS TCP server on `addr`, loading or generating its Ed25519 cert in `state_dir`.
    pub async fn bind(addr: SocketAddr, state_dir: &Path, auth: Arc<cert::Auth>) -> io::Result<Self> {
        let identity = cert::load_or_generate(state_dir)?;
        Self::bind_with_auth(addr, identity, auth).await
    }

    /// Requires a non-empty `auth_token` of at least 16 characters.
    pub async fn bind_with_identity(addr: SocketAddr, identity: Identity, auth_token: &str) -> io::Result<Self> {
        Self::bind_with_auth(addr, identity, Arc::new(cert::Auth::shared(auth_token)?)).await
    }

    pub async fn bind_with_auth(addr: SocketAddr, identity: Identity, auth: Arc<cert::Auth>) -> io::Result<Self> {
        let server_config = server_tls_config(&identity)?;
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self { listener, local_addr, identity, server_config, auth })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn cert_sha256(&self) -> &str {
        &self.identity.sha256
    }

    /// Accepts one incoming TCP connection, completes the TLS 1.3 handshake,
    /// and verifies the pre-RPC bearer token preamble before returning the stream.
    pub async fn accept(&self) -> io::Result<(TcpTlsStream, SocketAddr)> {
        let (tcp, peer) = self.listener.accept().await?;
        tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            let mut stream = accept_tls_stream(tcp, self.server_config.clone()).await?;
            if let Err(e) = cert::read_and_verify_auth_preamble(&mut stream, &self.auth).await {
                let _ = stream.shutdown().await;
                return Err(e);
            }
            Ok((stream, peer))
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TLS-TCP handshake/auth timed out"))?
    }

    #[cfg(test)]
    async fn accept_tls_only(&self) -> io::Result<(TcpTlsStream, SocketAddr)> {
        let (tcp, peer) = self.listener.accept().await?;
        let stream = accept_tls_stream(tcp, self.server_config.clone()).await?;
        Ok((stream, peer))
    }

    /// Runs the accept loop, authenticating each TLS-TCP stream before wiring it into `Core`.
    pub async fn run(self, core: Arc<Core>) {
        loop {
            match self.listener.accept().await {
                Ok((tcp, peer)) => {
                    let core = core.clone();
                    let cfg = self.server_config.clone();
                    let auth = self.auth.clone();
                    tokio::spawn(async move {
                        let accepted = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
                            let mut stream = accept_tls_stream(tcp, cfg).await?;
                            match cert::read_and_verify_auth_preamble(&mut stream, &auth).await {
                                Ok(client) => Ok((stream, client)),
                                Err(e) => {
                                    let _ = stream.shutdown().await;
                                    Err(e)
                                }
                            }
                        })
                        .await;
                        match accepted {
                            Ok(Ok((stream, client))) => {
                                let (read, write) = tokio::io::split(stream);
                                let wire_conn = Arc::new(Conn::default());
                                let _ = wire_conn.arrived.set(("tls".into(), peer.to_string()));
                                let _ = wire_conn.peer_addr.set(peer);
                                if let Some(client) = client {
                                    let name = &client.name;
                                    let _ =
                                        writeln!(io::stderr(), "core: tcp-tls client {name:?} connected from {peer}");
                                    let _ = wire_conn.client.set(client);
                                }
                                if let Err(e) =
                                    crate::server::serve_framed_io(core, wire_conn, read, write, false).await
                                {
                                    let _ = writeln!(io::stderr(), "core: tcp-tls connection ended: {e}");
                                }
                            }
                            Ok(Err(e)) => {
                                let _ = writeln!(io::stderr(), "core: tcp-tls handshake/auth failed: {e}");
                            }
                            Err(_) => {
                                let _ = writeln!(io::stderr(), "core: tcp-tls handshake/auth timed out");
                            }
                        }
                    });
                }
                Err(e) => {
                    let _ = writeln!(io::stderr(), "core: tcp-tls accept failed: {e}");
                }
            }
        }
    }
}

/// Dials a direct TLS 1.3 TCP endpoint, verifying its leaf certificate against `expected_sha256`.
pub async fn dial_tcp_tls(addr: impl ToSocketAddrs, expected_sha256: &str) -> io::Result<TcpTlsStream> {
    let client_cfg = client_tls_config(expected_sha256)?;
    let server_name = ServerName::try_from("regina.local").map_err(io::Error::other)?;
    let tcp = tokio::time::timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TCP connect timed out"))??;
    let conn = rustls::ClientConnection::new(client_cfg, server_name)
        .map_err(|e| io::Error::other(format!("rustls client connection: {e}")))?;
    let mut stream = TcpTlsStream::new(tcp, rustls::Connection::Client(conn));
    tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.handshake())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TLS-TCP handshake timed out"))??;
    Ok(stream)
}

/// An open pinned-TLS TCP connection to a remote core, past its `hello` handshake.
pub struct TcpTlsDialed {
    pub send: tokio::io::WriteHalf<TcpTlsStream>,
    pub recv: BufReader<tokio::io::ReadHalf<TcpTlsStream>>,
    pub hello: Value,
}

/// Dials a remote TLS-TCP core endpoint, verifies its pinned SHA-256 cert,
/// authenticates with `auth_token`, and performs the `hello` JSON-RPC handshake.
pub async fn dial_framed(
    addr: &str,
    cert_sha256: &str,
    auth_token: &str,
    hello: Value,
) -> Result<TcpTlsDialed, RpcError> {
    let stream = dial_tcp_tls(addr, cert_sha256)
        .await
        .map_err(|e| RpcError::new("unreachable", format!("TLS-TCP connect to {addr} failed: {e}"), ""))?;
    let (recv, mut send) = tokio::io::split(stream);

    cert::write_auth_preamble(&mut send, auth_token)
        .await
        .map_err(|e| RpcError::new("unreachable", format!("TLS-TCP auth write failed: {e}"), ""))?;

    let mut params = json!({"generation": crate::api::GENERATION});
    params.as_object_mut().unwrap().extend(hello.as_object().cloned().unwrap_or_default());
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": params});
    send.write_all(format!("{req}\n").as_bytes())
        .await
        .map_err(|e| RpcError::new("unreachable", format!("TLS-TCP hello write failed: {e}"), ""))?;
    send.flush()
        .await
        .map_err(|e| RpcError::new("unreachable", format!("TLS-TCP hello flush failed: {e}"), ""))?;

    let mut lines = BufReader::new(recv);
    let reply = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let mut line = String::new();
        loop {
            line.clear();
            match lines.read_line(&mut line).await {
                Ok(1..) => match serde_json::from_str::<Value>(&line) {
                    Ok(reply) if reply["id"] == 1 => return Some(reply),
                    _ => continue,
                },
                _ => return None,
            }
        }
    })
    .await
    .map_err(|_| RpcError::new("unreachable", format!("TLS-TCP hello from {addr} timed out"), ""))?
    .ok_or_else(|| RpcError::new("unreachable", format!("TLS-TCP stream to {addr} closed before hello"), ""))?;

    match reply.get("error") {
        Some(e) if e["data"]["kind"] == "unsupported_generation" => Err(RpcError::new(
            "incompatible",
            format!("regina core on {addr} speaks another protocol generation"),
            "",
        )),
        Some(e) => Err(RpcError::from_json(e)),
        None => Ok(TcpTlsDialed { send, recv: lines, hello: reply["result"].clone() }),
    }
}

/// Active transport choice between QUIC/UDP and pinned-TLS direct TCP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransportKind {
    #[default]
    Quic,
    TcpTls,
}

/// Measured health state for one transport path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransportStats {
    pub rtt_ms: Option<u32>,
    pub loss_bps: u32,
    pub consecutive_failures: u32,
    pub healthy_samples: u32,
}

/// Decision returned by [`TransportSelector::evaluate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransportDecision {
    pub current: TransportKind,
    pub recommended: TransportKind,
    pub reason: &'static str,
}

/// Tracks QUIC vs TCP-TLS health (RTT, packet loss, consecutive failures) and
/// recommends migrating between QUIC and direct TLS-TCP with hysteresis.
#[derive(Clone, Debug, Default)]
pub struct TransportSelector {
    current: TransportKind,
    quic: TransportStats,
    tcp: TransportStats,
}

impl TransportSelector {
    pub fn new(initial: TransportKind) -> Self {
        Self { current: initial, ..Self::default() }
    }

    pub fn current(&self) -> TransportKind {
        self.current
    }

    pub fn set_current(&mut self, transport: TransportKind) {
        self.current = transport;
    }

    pub fn quic_stats(&self) -> TransportStats {
        self.quic
    }

    pub fn tcp_stats(&self) -> TransportStats {
        self.tcp
    }

    fn record_sample(stats: &mut TransportStats, health: crate::wire::LinkHealth) {
        stats.consecutive_failures = 0;
        stats.rtt_ms = Some(health.rtt_ms);
        stats.loss_bps = health.loss_bps;
        if !health.degraded && health.rtt_ms < QUIC_RECOVER_MAX_RTT_MS && health.loss_bps < QUIC_RECOVER_MAX_LOSS_BPS
        {
            stats.healthy_samples = stats.healthy_samples.saturating_add(1);
        } else {
            stats.healthy_samples = 0;
        }
    }

    /// Records a live QUIC link health sample.
    pub fn record_quic_health(&mut self, health: crate::wire::LinkHealth) {
        Self::record_sample(&mut self.quic, health);
    }

    /// Records a live TCP-TLS link health sample.
    pub fn record_tcp_health(&mut self, health: crate::wire::LinkHealth) {
        Self::record_sample(&mut self.tcp, health);
    }

    /// Records a failed QUIC dial or path outage.
    pub fn record_quic_failure(&mut self) {
        self.quic.consecutive_failures = self.quic.consecutive_failures.saturating_add(1);
        self.quic.healthy_samples = 0;
    }

    /// Records a failed TCP-TLS dial or path outage.
    pub fn record_tcp_failure(&mut self) {
        self.tcp.consecutive_failures = self.tcp.consecutive_failures.saturating_add(1);
        self.tcp.healthy_samples = 0;
    }

    /// Evaluates whether the active transport should migrate based on current metrics.
    pub fn evaluate(&self) -> TransportDecision {
        let tcp_healthy_or_untested = self.tcp.consecutive_failures < TCP_FAILURE_THRESHOLD
            && (self.tcp.rtt_ms.is_none() || self.tcp.loss_bps < QUIC_SEVERE_LOSS_BPS);

        match self.current {
            TransportKind::Quic => {
                if self.quic.consecutive_failures >= QUIC_FAILURE_THRESHOLD
                    && self.tcp.consecutive_failures < self.quic.consecutive_failures
                {
                    return TransportDecision {
                        current: TransportKind::Quic,
                        recommended: TransportKind::TcpTls,
                        reason: "repeated QUIC failures",
                    };
                }
                let quic_severe_loss = self.quic.loss_bps >= QUIC_SEVERE_LOSS_BPS;
                let quic_severe_rtt_and_loss = self
                    .quic
                    .rtt_ms
                    .is_some_and(|rtt| rtt >= QUIC_SEVERE_RTT_MS && self.quic.loss_bps >= QUIC_DEGRADED_LOSS_BPS);
                let tcp_much_better = match (self.quic.rtt_ms, self.tcp.rtt_ms) {
                    (Some(q_rtt), Some(t_rtt)) => {
                        self.quic.loss_bps >= QUIC_DEGRADED_LOSS_BPS
                            && self.tcp.loss_bps < self.quic.loss_bps
                            && t_rtt.saturating_add(50) <= q_rtt
                    }
                    _ => false,
                };
                if tcp_healthy_or_untested && (quic_severe_loss || quic_severe_rtt_and_loss || tcp_much_better) {
                    return TransportDecision {
                        current: TransportKind::Quic,
                        recommended: TransportKind::TcpTls,
                        reason: "QUIC path severely degraded",
                    };
                }
                TransportDecision {
                    current: TransportKind::Quic,
                    recommended: TransportKind::Quic,
                    reason: "QUIC healthy",
                }
            }
            TransportKind::TcpTls => {
                if self.tcp.consecutive_failures >= TCP_FAILURE_THRESHOLD
                    && self.quic.consecutive_failures < self.tcp.consecutive_failures
                {
                    return TransportDecision {
                        current: TransportKind::TcpTls,
                        recommended: TransportKind::Quic,
                        reason: "repeated TCP-TLS failures",
                    };
                }
                let quic_recovered = self.quic.consecutive_failures == 0
                    && self.quic.healthy_samples >= QUIC_RECOVER_SAMPLES
                    && self.quic.rtt_ms.is_some_and(|q_rtt| {
                        self.tcp.rtt_ms.is_none_or(|t_rtt| q_rtt <= t_rtt.saturating_add(30))
                    });
                if quic_recovered {
                    return TransportDecision {
                        current: TransportKind::TcpTls,
                        recommended: TransportKind::Quic,
                        reason: "QUIC path stabilized",
                    };
                }
                TransportDecision {
                    current: TransportKind::TcpTls,
                    recommended: TransportKind::TcpTls,
                    reason: "remaining on TCP-TLS",
                }
            }
        }
    }

    /// Returns `Some(target)` when migrating to another transport is recommended.
    pub fn recommend(&self) -> Option<TransportKind> {
        let d = self.evaluate();
        (d.recommended != d.current).then_some(d.recommended)
    }

    /// Migrates `current` if [`Self::recommend`] proposes a switch, returning the new transport.
    pub fn maybe_migrate(&mut self) -> Option<TransportKind> {
        let target = self.recommend()?;
        self.current = target;
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::CoreInfo;
    use crate::paths::Paths;
    use crate::wire::LinkHealth;
    use std::net::{IpAddr, Ipv4Addr};

    const TEST_AUTH_TOKEN: &str = "regina-tcp-test-auth-token-1234";

    #[tokio::test]
    async fn tcp_tls_server_refuses_missing_or_short_auth_token() {
        let id = cert::generate().unwrap();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        for bad in ["", "   ", "short-token-123"] {
            assert!(
                TcpTlsServer::bind_with_identity(addr, id.clone(), bad).await.is_err(),
                "token {bad:?} must be refused"
            );
        }
        assert!(TcpTlsServer::bind_with_identity(addr, id, TEST_AUTH_TOKEN).await.is_ok());
    }

    #[tokio::test]
    async fn pinned_tls_tcp_handshake_and_pin_mismatch_rejection() {
        let id = cert::generate().unwrap();
        let server = TcpTlsServer::bind_with_identity(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            id.clone(),
            TEST_AUTH_TOKEN,
        )
        .await
        .unwrap();
        let addr = server.local_addr();

        let server_task = tokio::spawn(async move {
            // First client fails verification; second client completes handshake.
            let _ = server.accept_tls_only().await;
            let (mut stream, _) = server.accept().await.unwrap();
            stream.write_all(b"ok").await.unwrap();
            stream.shutdown().await.unwrap();
        });

        let bad_pin = "0".repeat(64);
        let bad = dial_tcp_tls(addr, &bad_pin).await;
        assert!(bad.is_err(), "mismatched SHA-256 pin must fail TLS-TCP handshake");

        let mut good = dial_tcp_tls(addr, &id.sha256).await.unwrap();
        assert_eq!(good.alpn_protocol(), Some(super::super::ALPN));
        cert::write_auth_preamble(&mut good, TEST_AUTH_TOKEN).await.unwrap();
        let mut reply = [0u8; 2];
        tokio::io::AsyncReadExt::read_exact(&mut good, &mut reply).await.unwrap();
        assert_eq!(&reply, b"ok");

        tokio::time::timeout(Duration::from_secs(2), server_task).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn pinned_tls_tcp_bidirectional_round_trip() {
        let id = cert::generate().unwrap();
        let server = TcpTlsServer::bind_with_identity(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            id.clone(),
            TEST_AUTH_TOKEN,
        )
        .await
        .unwrap();
        let addr = server.local_addr();

        let server_task = tokio::spawn(async move {
            let (stream, _) = server.accept().await.unwrap();
            let (mut read, mut write) = tokio::io::split(stream);
            let mut buf = vec![0u8; 96 * 1024];
            tokio::io::AsyncReadExt::read_exact(&mut read, &mut buf).await.unwrap();
            for byte in &mut buf {
                *byte ^= 0x55;
            }
            write.write_all(&buf).await.unwrap();
            write.shutdown().await.unwrap();
        });

        let mut stream = dial_tcp_tls(addr, &id.sha256).await.unwrap();
        cert::write_auth_preamble(&mut stream, TEST_AUTH_TOKEN).await.unwrap();
        let (mut read, mut write) = tokio::io::split(stream);
        let payload: Vec<u8> = (0..(96 * 1024)).map(|i| (i % 251) as u8).collect();
        write.write_all(&payload).await.unwrap();
        write.flush().await.unwrap();

        let mut echoed = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut read, &mut echoed).await.unwrap();
        let expected: Vec<u8> = payload.iter().map(|b| b ^ 0x55).collect();
        assert_eq!(echoed, expected);

        tokio::time::timeout(Duration::from_secs(2), server_task).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn tcp_tls_server_rejects_unauthenticated_clients_and_accepts_valid_token() {
        let root = crate::test_tmp().join(format!("regina-tcp-auth-{}", crate::platform::random_hex()));
        let paths = Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, CoreInfo { id: "tcp-test".into(), name: "tcp-test".into() }).unwrap();
        let id = cert::generate().unwrap();
        let server = TcpTlsServer::bind_with_identity(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            id.clone(),
            TEST_AUTH_TOKEN,
        )
        .await
        .unwrap();
        let addr = server.local_addr();
        let srv_task = tokio::spawn(server.run(core));

        // 1. Unauthenticated raw TLS client sending hello JSON-RPC directly is immediately rejected.
        let mut raw = dial_tcp_tls(addr, &id.sha256).await.unwrap();
        raw.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{}}\n")
            .await
            .unwrap();
        raw.flush().await.unwrap();
        let mut reply = Vec::new();
        let read_res = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::io::AsyncReadExt::read_to_end(&mut raw, &mut reply),
        )
        .await
        .unwrap();
        assert!(read_res.is_err() || reply.is_empty(), "unauthenticated TCP-TLS RPC must be rejected: {reply:?}");

        // 2. Wrong auth token via dial_framed is rejected.
        let wrong = dial_framed(&addr.to_string(), &id.sha256, "wrong-tcp-token-123456", json!({})).await;
        assert!(wrong.is_err(), "wrong TCP-TLS auth token must be rejected");

        // 3. Valid auth token via dial_framed succeeds.
        let dialed = dial_framed(&addr.to_string(), &id.sha256, TEST_AUTH_TOKEN, json!({"framed": true}))
            .await
            .expect("valid TCP-TLS auth token must succeed");
        assert_eq!(dialed.hello["core"]["id"], "tcp-test");

        srv_task.abort();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn transport_selector_recommends_quic_to_tcp_and_recovery_migrations() {
        let mut selector = TransportSelector::default();
        assert_eq!(selector.current(), TransportKind::Quic);

        // Healthy QUIC stays on QUIC.
        selector.record_quic_health(LinkHealth { rtt_ms: 25, loss_bps: 0, degraded: false });
        assert_eq!(selector.recommend(), None);

        // Repeated QUIC failures migrate to TCP-TLS.
        selector.record_quic_failure();
        assert_eq!(selector.recommend(), None, "single failure stays below threshold");
        selector.record_quic_failure();
        assert_eq!(selector.maybe_migrate(), Some(TransportKind::TcpTls));
        assert_eq!(selector.current(), TransportKind::TcpTls);

        // Hysteresis prevents flapping back on a single healthy QUIC sample.
        selector.record_tcp_health(LinkHealth { rtt_ms: 35, loss_bps: 0, degraded: false });
        selector.record_quic_health(LinkHealth { rtt_ms: 20, loss_bps: 0, degraded: false });
        assert_eq!(selector.recommend(), None);
        selector.record_quic_health(LinkHealth { rtt_ms: 20, loss_bps: 0, degraded: false });
        assert_eq!(selector.recommend(), None);
        selector.record_quic_health(LinkHealth { rtt_ms: 20, loss_bps: 0, degraded: false });
        assert_eq!(selector.maybe_migrate(), Some(TransportKind::Quic));

        // Severe QUIC packet loss also triggers migration to TCP-TLS.
        selector.record_quic_health(LinkHealth { rtt_ms: 90, loss_bps: 600, degraded: true });
        assert_eq!(selector.maybe_migrate(), Some(TransportKind::TcpTls));

        // Repeated TCP-TLS failures fall back to QUIC if QUIC has fewer failures.
        selector.record_tcp_failure();
        selector.record_tcp_failure();
        assert_eq!(selector.maybe_migrate(), Some(TransportKind::Quic));
    }
}
