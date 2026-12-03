//! QUIC settings every direct connection uses.

use std::io;
use std::sync::Arc;
use std::time::Duration;

/// QUIC send-stream priority for stream 0 (JSON-RPC control and channel-0 frames).
pub const STREAM_PRIORITY_CONTROL: i32 = 10;
/// QUIC send-stream priority for a focused terminal channel.
pub const STREAM_PRIORITY_FOCUSED: i32 = 5;
/// QUIC send-stream priority for an unfocused background terminal channel.
pub const STREAM_PRIORITY_BACKGROUND: i32 = 0;

/// Tailscale-friendly QUIC transport configuration (1200B MTU, no PMTU probing,
/// 5s keepalive, 30s idle timeout, 64 KiB datagram receive buffer).
pub fn transport_config() -> Arc<quinn::TransportConfig> {
    transport_config_with(Duration::from_secs(5), Duration::from_secs(30))
}

/// The same with another keepalive and idle timeout (a phone notices a dead
/// path sooner). The idle timeout in effect is the smaller of both ends'.
pub fn transport_config_with(keep_alive: Duration, idle: Duration) -> Arc<quinn::TransportConfig> {
    let mut cfg = quinn::TransportConfig::default();
    cfg.initial_mtu(1200);
    cfg.min_mtu(1200);
    cfg.mtu_discovery_config(None);
    cfg.keep_alive_interval(Some(keep_alive));
    cfg.max_idle_timeout(Some(idle.try_into().expect("valid idle timeout")));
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
