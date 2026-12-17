//! Dialing a machine's QUIC or TLS-over-TCP address (COMPAT M1, D): pinned
//! certificate, ALPN regina/1, the auth preamble, then the usual hello.

use super::line::{Callback, Line, handshake};
use regina_proto::RpcError;
use regina_proto::direct::{ALPN, SERVER_NAME, normalize_pin, preamble};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

#[derive(Debug)]
struct Pin(String);

#[allow(deprecated)]
fn algs() -> rustls::crypto::WebPkiSupportedAlgorithms {
    rustls::crypto::ring::default_provider().signature_verification_algorithms
}

impl rustls::client::danger::ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        use sha2::Digest;
        if regina_proto::direct::hex(&sha2::Sha256::digest(cert.as_ref())) == self.0 {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("certificate pin mismatch".into()))
        }
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &algs())
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &algs())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        algs().supported_schemes()
    }
}

#[allow(deprecated)]
fn client_tls_config(pin: String) -> Result<rustls::ClientConfig, String> {
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pin(pin)))
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    Ok(tls)
}

async fn resolve_addr(addr: &str) -> Result<SocketAddr, String> {
    if let Ok(sa) = addr.parse::<SocketAddr>() {
        return Ok(sa);
    }
    tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host(addr))
        .await
        .map_err(|_| format!("resolving {addr} timed out"))?
        .map_err(|e| format!("cannot resolve {addr}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address for {addr}"))
}

pub async fn dial(core: &Arc<crate::core::Core>, name: &str, addr: &str, pin: &str, token: &str, cb: Callback) -> Result<Arc<Line>, RpcError> {
    let fail = |e: String| RpcError::new("unreachable", e);
    let pin = normalize_pin(pin).ok_or_else(|| fail("bad pin".into()))?;
    let addr = resolve_addr(addr).await.map_err(fail)?;
    let bind: SocketAddr = if addr.is_ipv6() { "[::]:0".parse().unwrap() } else { "0.0.0.0:0".parse().unwrap() };
    let mut ep = quinn::Endpoint::client(bind).map_err(|e| fail(e.to_string()))?;
    let tls = client_tls_config(pin).map_err(fail)?;
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls).map_err(|e| fail(e.to_string()))?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(crypto));
    let mut tc = quinn::TransportConfig::default();
    tc.initial_mtu(1200);
    tc.min_mtu(1200);
    tc.mtu_discovery_config(None);
    tc.keep_alive_interval(Some(Duration::from_secs(5)));
    tc.max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()));
    cfg.transport_config(Arc::new(tc));
    ep.set_default_client_config(cfg);
    let conn = tokio::time::timeout(Duration::from_secs(10), ep.connect(addr, SERVER_NAME).map_err(|e| fail(e.to_string()))?)
        .await
        .map_err(|_| fail("quic connect timed out".into()))?
        .map_err(|e| fail(e.to_string()))?;
    let (mut send, recv) = conn.open_bi().await.map_err(|e| fail(e.to_string()))?;
    send.write_all(&preamble(token.as_bytes())).await.map_err(|e| fail(e.to_string()))?;
    let line = handshake(core, name, Box::new(recv), Box::new(send), "quic", cb).await?;
    let c2 = conn.clone();
    let l2 = line.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = c2.closed() => l2.close(),
            _ = l2.gone.notified() => c2.close(0u32.into(), b""),
        }
    });
    line.keep_alive(Box::new((ep, conn)));
    Ok(line)
}

pub async fn dial_tcp(core: &Arc<crate::core::Core>, name: &str, addr: &str, pin: &str, token: &str, cb: Callback) -> Result<Arc<Line>, RpcError> {
    let fail = |e: String| RpcError::new("unreachable", e);
    let pin = normalize_pin(pin).ok_or_else(|| fail("bad pin".into()))?;
    let sa = resolve_addr(addr).await.map_err(fail)?;
    let tcp = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect(sa))
        .await
        .map_err(|_| fail("tcp connect timed out".into()))?
        .map_err(|e| fail(e.to_string()))?;
    let _ = tcp.set_nodelay(true);
    let tls = client_tls_config(pin).map_err(fail)?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
    let server_name = ServerName::try_from(SERVER_NAME.to_string()).map_err(|e| fail(e.to_string()))?;
    let mut stream = tokio::time::timeout(Duration::from_secs(10), connector.connect(server_name, tcp))
        .await
        .map_err(|_| fail("tls handshake timed out".into()))?
        .map_err(|e| fail(e.to_string()))?;
    stream.write_all(&preamble(token.as_bytes())).await.map_err(|e| fail(e.to_string()))?;
    let (read, write) = tokio::io::split(stream);
    handshake(core, name, Box::new(read), Box::new(write), "tcp", cb).await
}
