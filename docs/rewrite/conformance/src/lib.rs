//! Black-box conformance suite for a Regina server binary.
//!
//! Run against any binary: `REGINA_BIN=/path/to/server cargo test`
//! (or `./run.sh /path/to/server`). Each test starts its own server in a
//! scratch HOME/XDG world and stops it at the end. The spec is
//! docs/rewrite/COMPAT.md; test names carry the COMPAT section they check.

pub mod client;
pub mod golden;
pub mod openrpc;
pub mod server;
pub mod wire;

pub use client::{Framed, Plain, T, framed_unix};
pub use server::Server;

use serde_json::{Value, json};

/// The plain-mode hello every test client sends.
pub fn hello_params() -> Value {
    json!({"generation": 1, "client": "conformance"})
}

/// Starts a server and opens a framed local connection to it.
pub async fn framed_server() -> (Server, Framed) {
    let s = Server::new();
    s.start();
    let f = framed_unix(&s.socket(), json!({"generation": 1, "framed": true, "client": "conformance"})).await;
    (s, f)
}

/// Starts a long-lived shell terminal (`sh`, prompt disabled) and returns its address.
pub async fn spawn_sh(f: &Framed, name: &str) -> String {
    let r = f
        .call(
            "terminal.run",
            json!({"argv": ["sh"], "name": name, "env": {"PS1": "$ ", "ENV": ""}, "size": {"cols": 80, "rows": 24}}),
        )
        .await;
    r["terminal"]["address"].as_str().or(r["address"].as_str()).expect("terminal address").to_string()
}
