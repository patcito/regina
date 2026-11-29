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

/// Methods a read-only client may call: they watch, never change anything.
/// `terminal.attach` is forced to observe.
pub const READ_ONLY_METHODS: &[&str] = &[
    "hello",
    "server.status",
    "templates.list",
    "terminal.list",
    "terminal.get",
    "terminal.read",
    "terminal.attach",
    "terminal.wait",
    "doc.get",
    "events.subscribe",
    "machine.list",
    "rpc.discover",
    "$/cancelRequest",
];

/// Whether `conn` authenticated with a read-only key.
pub(crate) fn read_only(conn: &crate::wire::Conn) -> bool {
    conn.client.get().is_some_and(|c| c.read_only)
}

/// A call from a read-only client, made safe, or refused. A call that is not
/// a request (or not JSON) is left to the usual handling.
pub(crate) fn read_only_call(request: &mut serde_json::Value) -> Result<(), crate::rpc::RpcError> {
    let Some(method) = request["method"].as_str() else { return Ok(()) };
    // A read-only key must not become a peer core: registering one rewrites the
    // record of the core it names, takes over its line and its queued messages.
    if method == "hello" && !request["params"]["core"].is_null() {
        return Err(crate::rpc::RpcError::new(
            "forbidden",
            "a read-only key cannot dial in as a core",
            "give that core its own full key in quic_clients",
        ));
    }
    if !READ_ONLY_METHODS.contains(&method) {
        return Err(crate::rpc::RpcError::new(
            "forbidden",
            format!("{method}: this client's key is read-only"),
            "use a key without read_only in that core's quic_clients",
        ));
    }
    if method == "terminal.attach" {
        match &mut request["params"] {
            serde_json::Value::Object(params) => {
                params.insert("observe".into(), true.into());
            }
            params @ serde_json::Value::Null => *params = serde_json::json!({"observe": true}),
            _ => return Err(crate::rpc::RpcError::invalid_params("params must be an object")),
        }
    }
    Ok(())
}

/// A read-only connection's call as it may be made (None: unchanged), or the
/// reply refusing it (`Err(None)`: a refused notification, no reply).
pub(crate) fn guard_call(
    conn: &crate::wire::Conn,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, Option<serde_json::Value>> {
    if !read_only(conn) {
        return Ok(None);
    }
    let Ok(mut request) = serde_json::from_slice::<serde_json::Value>(payload) else { return Ok(None) };
    match read_only_call(&mut request) {
        Ok(()) => Ok(Some(request.to_string().into_bytes())),
        Err(e) => Err(request.get("id").map(|id| crate::rpc::response(id.clone(), Err(e)))),
    }
}
