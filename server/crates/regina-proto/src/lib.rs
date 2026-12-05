//! Regina's protocol, without I/O. Everything a client, another core or a
//! holder sees on a wire lives here, so it can be tested without processes.
//! The contract is docs/rewrite/COMPAT.md.

pub mod direct;
pub mod frame;
pub mod holder;
pub mod ids;
pub mod keys;
pub mod pair;
pub mod rpc;

pub use rpc::{RpcError, RpcResult};

/// The server's release.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Protocol generation (B4).
pub const GENERATION: u64 = 1;

/// What `hello.features` lists (A3), in this order.
pub const FEATURES: &[&str] = &[
    "framed",
    "attach",
    "events",
    "status",
    "shell",
    "resize_notifications",
    "automatic_input",
    "restart_environment",
    "put_chunks",
    "regina_echo",
    "regina_seq_v2",
    "deferred_history",
    "terminal_complete",
    "forward_loopback_host",
];

/// The OpenRPC document `rpc.discover` serves (the API baseline of 0.1.39,
/// which only grows), with this release's version.
pub fn openrpc() -> serde_json::Value {
    let mut doc: serde_json::Value = serde_json::from_str(include_str!("openrpc.json")).expect("embedded OpenRPC");
    doc["info"]["version"] = VERSION.into();
    doc
}

/// Every method name, in the document's order.
pub fn methods() -> Vec<String> {
    let doc: serde_json::Value = serde_json::from_str(include_str!("openrpc.json")).expect("embedded OpenRPC");
    doc["methods"].as_array().into_iter().flatten().filter_map(|m| m["name"].as_str().map(String::from)).collect()
}

#[cfg(test)]
pub(crate) mod testrng {
    /// xorshift64*: deterministic noise for the round-trip tests.
    pub struct Rng(pub u64);
    impl Rng {
        pub fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        pub fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn openrpc_lists_the_51_methods() {
        let m = super::methods();
        assert_eq!(m.len(), 51);
        assert_eq!(m[0], "hello");
        assert!(m.contains(&"rpc.discover".to_string()));
        assert_eq!(super::openrpc()["info"]["version"], super::VERSION);
    }
}
