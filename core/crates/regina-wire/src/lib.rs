//! The direct-connection wire format, shared by herdr-core and its clients
//! (schema/README.md "Connecting", "Framed mode", "Sequenced input").
//!
//! herdr-core re-exports these from its own modules (`wire`, `quic::proto`,
//! `quic::cert`, `quic::client`), so there is one implementation of the
//! protocol for the core, its core-to-core dialer and the mobile app. Nothing
//! here does I/O or needs an async runtime.

pub mod auth;
pub mod datagram;
pub mod frame;
pub mod hello;
pub mod pairing;
pub mod pin;
pub mod quic;
pub mod retransmit;

/// TLS ALPN of every direct connection, QUIC and TLS-over-TCP alike.
pub const ALPN: &[u8] = b"regina/1";

/// The protocol generation this crate speaks (`hello.generation`).
pub const GENERATION: u32 = 1;

/// The server name every direct client sends: the certificate is pinned by
/// its hash, so the name only has to be stable.
pub const SERVER_NAME: &str = "regina.local";
