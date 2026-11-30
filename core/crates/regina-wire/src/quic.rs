//! QUIC settings every direct connection uses.

use std::io;
use std::sync::Arc;
use std::time::Duration;

/// Tailscale-friendly QUIC transport configuration (1200B MTU, no PMTU probing,
/// 5s keepalive, 30s idle timeout, 64 KiB datagram receive buffer).
pub fn transport_config() -> Arc<quinn::TransportConfig> {
    let mut cfg = quinn::TransportConfig::default();
    cfg.initial_mtu(1200);
    cfg.min_mtu(1200);
    cfg.mtu_discovery_config(None);
    cfg.keep_alive_interval(Some(Duration::from_secs(5)));
    cfg.max_idle_timeout(Some(Duration::from_secs(30).try_into().expect("valid idle timeout")));
    cfg.datagram_receive_buffer_size(Some(65536));
    Arc::new(cfg)
}

/// A `quinn::ClientConfig` pinned to `expected_sha256` (no CA required).
pub fn client_config(expected_sha256: &str) -> io::Result<quinn::ClientConfig> {
    let tls = crate::pin::tls_client_config(expected_sha256)?;
    let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|e| io::Error::other(format!("quinn client crypto: {e}")))?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
    cfg.transport_config(transport_config());
    Ok(cfg)
}
