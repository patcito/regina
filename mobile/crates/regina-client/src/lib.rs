//! Regina mobile's client for regina-core.
//!
//! - One [`Host`] is one paired core: its QUIC address, an optional
//!   TLS-over-TCP fallback address, the pinned SHA-256 of its Ed25519
//!   certificate and the device token it authenticates with.
//! - [`Client::connect`] runs the connection on a thread of its own (one
//!   current-thread tokio runtime): QUIC first, the pinned TLS-over-TCP
//!   fallback when UDP does not get through or degrades, reconnection with
//!   backoff, attachments resumed after a reconnect. Every call is
//!   non-blocking or bounded by a timeout, so a UI thread can make it.
//! - Everything is feature-gated on the core's `hello.features`: an old core
//!   (no `regina_echo`, no `terminal_complete`, no `automatic_input`, no
//!   `ordered_key_datagrams`) works, without the parts it lacks.
//! - The wire format is regina-core's (`shared/regina-wire`, docs/rewrite/COMPAT.md).
//! - [`pairing`] reads the core's `pair` codes (address, pin, token).

pub mod blocks;
mod client;
mod conn;
pub mod exec;
pub mod forward;
pub mod logcat;
pub mod mesh;
mod model;
pub mod pairing;
pub mod port;
mod types;

pub use client::{Attached, Client, Options};
pub use mesh::{MeshDialer, MeshRelay, should_use_mesh};
pub use model::{LAYOUT_DOC, info as terminal_info, workspaces as group_workspaces};
pub use types::*;
