//! QUIC/UDP transport (quinn) for Regina: pinned Ed25519 certs, compact
//! datagrams for low-latency keystrokes & echo sync, and stream 0 carrying
//! the existing 9-byte framed protocol.

pub mod cert;
pub mod client;
pub mod proto;
pub mod server;
pub mod tcp;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

pub const ALPN: &[u8] = b"regina/1";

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

/// Legacy core-to-core relays send exclusively on stream 0, including across reconnects.
/// Direct QUIC clients can explicitly request the same offset/gap-compatible contract.
pub(crate) fn mixed_input_hello(params: &serde_json::Value) -> bool {
    params["core"].is_null() && !params["features"].as_array().into_iter().flatten().any(|f| f == "stream_input_only")
}
