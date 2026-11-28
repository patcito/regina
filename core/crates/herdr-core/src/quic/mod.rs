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

pub(super) const ORDERED_KEY_DATAGRAMS: &str = "ordered_key_datagrams";

fn has_feature(hello: &serde_json::Value, feature: &str) -> bool {
    hello["features"].as_array().is_some_and(|features| features.iter().any(|f| f == feature))
}

/// Only a direct framed client can offer the contiguous stream/datagram contract.
pub(crate) fn mixed_input_hello(params: &serde_json::Value) -> bool {
    params["framed"] == true
        && params["core"].is_null()
        && has_feature(params, ORDERED_KEY_DATAGRAMS)
        && !has_feature(params, "stream_input_only")
}
