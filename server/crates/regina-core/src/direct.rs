//! Direct connections (COMPAT D): QUIC and TLS over TCP listeners.

use crate::core::Core;
use std::sync::Arc;

/// Binds the configured listeners (D1).
pub async fn start(_core: &Arc<Core>) {}

/// Tells QUIC clients the core stops (D1).
pub async fn stop(_core: &Arc<Core>) {}
