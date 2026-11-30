//! QUIC/UDP transport (quinn) for Regina: pinned Ed25519 certs, compact
//! datagrams for low-latency keystrokes & echo sync, and stream 0 carrying
//! the existing 9-byte framed protocol. The wire format itself (frames,
//! datagrams, auth preamble, pinning, the hello offer) is regina-wire's,
//! shared with direct clients such as the mobile app.

pub mod cert;
pub mod client;
pub mod proto;
pub mod server;
pub mod tcp;

#[cfg(test)]
mod tests;

pub use regina_wire::ALPN;
pub use regina_wire::quic::transport_config;

pub(super) const ORDERED_KEY_DATAGRAMS: &str = regina_wire::hello::ORDERED_KEY_DATAGRAMS;

/// Only a direct framed client can offer the contiguous stream/datagram contract.
pub(crate) fn mixed_input_hello(params: &serde_json::Value) -> bool {
    regina_wire::hello::mixed_input_hello(params)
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
    conn.client.get().is_some_and(|c| c.read_only) || conn.pairing.get().is_some()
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

/// A call on a connection made with a pairing code: `hello` (never as a
/// core) and `pair.redeem`, nothing else.
pub(crate) fn pairing_call(request: &serde_json::Value) -> Result<(), crate::rpc::RpcError> {
    let Some(method) = request["method"].as_str() else {
        return Err(crate::rpc::RpcError::new("forbidden", "a pairing connection only redeems its code", ""));
    };
    if method == "hello" && !request["params"]["core"].is_null() {
        return Err(crate::rpc::RpcError::new("forbidden", "a pairing code cannot dial in as a core", ""));
    }
    if !crate::pairing::PAIRING_METHODS.contains(&method) {
        return Err(crate::rpc::RpcError::new(
            "forbidden",
            format!("{method}: this connection only redeems its pairing code"),
            "call pair.redeem, then connect again with the token it returns",
        ));
    }
    Ok(())
}

/// A read-only connection's call as it may be made (None: unchanged), or the
/// reply refusing it (`Err(None)`: a refused notification, no reply).
/// A pairing connection's calls are limited the same way.
pub(crate) fn guard_call(
    conn: &crate::wire::Conn,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, Option<serde_json::Value>> {
    if conn.pairing.get().is_some() {
        // Not JSON or not a request: refused too, with nothing to answer.
        let request = serde_json::from_slice::<serde_json::Value>(payload).unwrap_or_default();
        return match pairing_call(&request) {
            Ok(()) => Ok(None),
            Err(e) => Err(request.get("id").map(|id| crate::rpc::response(id.clone(), Err(e)))),
        };
    }
    if !read_only(conn) {
        return Ok(None);
    }
    let Ok(mut request) = serde_json::from_slice::<serde_json::Value>(payload) else { return Ok(None) };
    match read_only_call(&mut request) {
        Ok(()) => Ok(Some(request.to_string().into_bytes())),
        Err(e) => Err(request.get("id").map(|id| crate::rpc::response(id.clone(), Err(e)))),
    }
}
