//! Safe Rust wrapper around the embedded Go `tailscale.com/tsnet` Headscale client.
//!
//! When `libregina_tsnet.a` is present (built by `scripts/build-tsnet-libs.sh`)
//! on Unix/mobile targets, or `regina_tsnet.dll` is present on Windows, this crate
//! drives the embedded userspace Headscale client and manages loopback UDP/TCP
//! relays for `regina-client`.
//!
//! When no native library is available, every call degrades cleanly with
//! [`TsnetError::Unavailable`] and [`EmbeddedHeadscale::is_available`] returns
//! `false`, so plain `cargo check` and `cargo test` always work.

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub mod system_tailscale;
pub use system_tailscale::{
    SystemTailscaleStatus, detect_system_tailscale, is_tailnet_host_hint, is_tailnet_ip,
    is_tailnet_ipv4, is_tailnet_ipv6, is_tunnel_interface_name, parse_tailscale_status_json,
};

#[cfg(all(not(target_os = "windows"), has_regina_tsnet))]
mod ffi;
#[cfg(target_os = "windows")]
mod windows_dll;

#[cfg(all(not(target_os = "windows"), has_regina_tsnet))]
use ffi as backend;
#[cfg(target_os = "windows")]
use windows_dll as backend;

#[cfg(all(not(target_os = "windows"), not(has_regina_tsnet)))]
mod backend {
    const MSG: &str = "embedded Headscale client is not built for this target (run scripts/build-tsnet-libs.sh)";

    pub(crate) fn is_available() -> bool {
        false
    }

    pub(crate) fn start(_config_json: &str) -> Result<String, crate::TsnetError> {
        Err(crate::TsnetError::Unavailable(MSG.into()))
    }

    pub(crate) fn stop() -> Result<String, crate::TsnetError> {
        Err(crate::TsnetError::Unavailable(MSG.into()))
    }

    pub(crate) fn logout() -> Result<String, crate::TsnetError> {
        Err(crate::TsnetError::Unavailable(MSG.into()))
    }

    pub(crate) fn status() -> Result<String, crate::TsnetError> {
        Err(crate::TsnetError::Unavailable(MSG.into()))
    }

    pub(crate) fn open_udp_relay(_remote_addr: &str, _timeout_ms: i32) -> Result<String, crate::TsnetError> {
        Err(crate::TsnetError::Unavailable(MSG.into()))
    }

    pub(crate) fn open_tcp_relay(_remote_addr: &str, _timeout_ms: i32) -> Result<String, crate::TsnetError> {
        Err(crate::TsnetError::Unavailable(MSG.into()))
    }

    pub(crate) fn close_relay(_relay_id: u64) {}

    pub(crate) fn drain_logs() -> Result<String, crate::TsnetError> {
        Err(crate::TsnetError::Unavailable(MSG.into()))
    }
}

/// Configuration for the embedded Headscale client.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadscaleConfig {
    pub control_url: String,
    #[serde(default)]
    pub hostname: String,
    pub state_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_key: Option<String>,
    #[serde(default)]
    pub ephemeral: bool,
}

impl fmt::Debug for HeadscaleConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeadscaleConfig")
            .field("control_url", &self.control_url)
            .field("hostname", &self.hostname)
            .field("state_dir", &self.state_dir)
            .field("auth_key", &self.auth_key.as_ref().map(|_| "[REDACTED]"))
            .field("ephemeral", &self.ephemeral)
            .finish()
    }
}

/// Live lifecycle state reported by the embedded Headscale client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadscaleState {
    #[default]
    Stopped,
    Starting,
    NeedsLogin,
    Connecting,
    Running,
    Error,
}

/// Snapshot of the embedded Headscale client's connection status.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HeadscaleStatus {
    #[serde(default)]
    pub state: HeadscaleState,
    #[serde(default)]
    pub control_url: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub browse_to_url: String,
    #[serde(default)]
    pub ipv4: String,
    #[serde(default)]
    pub ipv6: String,
    #[serde(default)]
    pub magic_dns_name: String,
    #[serde(default)]
    pub tailnet_name: String,
    #[serde(default)]
    pub derp_region: String,
    #[serde(default)]
    pub active_relays: usize,
    #[serde(default)]
    pub last_error: String,
}

/// Errors returned by [`EmbeddedHeadscale`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TsnetError {
    /// The native Go `tsnet` library is not linked or loaded on this platform.
    Unavailable(String),
    /// Caller passed an invalid argument (e.g. NUL byte or malformed timeout).
    InvalidArgument(String),
    /// The Go bridge returned an application error (validation, dial failure, etc.).
    Bridge(String),
    /// Malformed response across the C-ABI boundary.
    Protocol(String),
}

impl fmt::Display for TsnetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "regina-tsnet unavailable: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Self::Bridge(msg) => write!(f, "{msg}"),
            Self::Protocol(msg) => write!(f, "tsnet bridge protocol error: {msg}"),
        }
    }
}

impl std::error::Error for TsnetError {}

#[derive(Deserialize)]
struct ApiResult {
    ok: bool,
    #[serde(default)]
    error: String,
    #[serde(default)]
    relay_id: u64,
    #[serde(default)]
    local_addr: String,
}

/// RAII guard for a loopback UDP or TCP relay opened through the embedded Headscale client.
///
/// Dropping the guard closes the relay on the Go side and frees its loopback socket.
pub struct RelayGuard {
    relay_id: Option<u64>,
    local_addr: SocketAddr,
    close_fn: fn(u64),
}

impl fmt::Debug for RelayGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayGuard")
            .field("relay_id", &self.relay_id)
            .field("local_addr", &self.local_addr)
            .finish()
    }
}

impl RelayGuard {
    fn new(relay_id: u64, local_addr: SocketAddr, close_fn: fn(u64)) -> Self {
        Self {
            relay_id: Some(relay_id),
            local_addr,
            close_fn,
        }
    }

    /// Loopback address (`127.0.0.1:PORT`) that local callers connect to.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Identifier of the relay inside the Go bridge.
    pub fn relay_id(&self) -> Option<u64> {
        self.relay_id
    }

    /// Explicitly closes the relay. Dropping the guard also closes it.
    pub fn close(mut self) {
        self.close_inner();
    }

    fn close_inner(&mut self) {
        if let Some(id) = self.relay_id.take() {
            (self.close_fn)(id);
        }
    }
}

impl Drop for RelayGuard {
    fn drop(&mut self) {
        self.close_inner();
    }
}

/// Safe handle to the process-wide embedded Headscale `tsnet` client.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmbeddedHeadscale;

impl EmbeddedHeadscale {
    pub fn new() -> Self {
        Self
    }

    /// Returns `true` if the native Go `tsnet` bridge is linked/loaded.
    pub fn is_available(&self) -> bool {
        backend::is_available()
    }

    /// Starts (or reconfigures) the embedded Headscale client asynchronously.
    pub fn start(&self, config: &HeadscaleConfig) -> Result<(), TsnetError> {
        let json = serde_json::to_string(config)
            .map_err(|e| TsnetError::InvalidArgument(format!("serialize config: {e}")))?;
        let raw = backend::start(&json)?;
        parse_ok(&raw)
    }

    /// Stops the embedded Headscale client and closes all active relays.
    pub fn stop(&self) -> Result<(), TsnetError> {
        let raw = backend::stop()?;
        parse_ok(&raw)
    }

    /// Logs out from Headscale (best-effort), stops the client, and clears state files.
    pub fn logout(&self) -> Result<(), TsnetError> {
        let raw = backend::logout()?;
        parse_ok(&raw)
    }

    /// Returns the current connection status snapshot.
    pub fn status(&self) -> Result<HeadscaleStatus, TsnetError> {
        let raw = backend::status()?;
        serde_json::from_str(&raw)
            .map_err(|e| TsnetError::Protocol(format!("decode status json: {e}")))
    }

    /// Opens a loopback UDP relay to `remote_addr` (`host:port`) over the tailnet.
    pub fn open_udp_relay(
        &self,
        remote_addr: &str,
        timeout: Duration,
    ) -> Result<RelayGuard, TsnetError> {
        let timeout_ms = duration_to_ms(timeout);
        let raw = backend::open_udp_relay(remote_addr, timeout_ms)?;
        parse_relay(&raw)
    }

    /// Opens a loopback TCP relay to `remote_addr` (`host:port`) over the tailnet.
    pub fn open_tcp_relay(
        &self,
        remote_addr: &str,
        timeout: Duration,
    ) -> Result<RelayGuard, TsnetError> {
        let timeout_ms = duration_to_ms(timeout);
        let raw = backend::open_tcp_relay(remote_addr, timeout_ms)?;
        parse_relay(&raw)
    }

    /// Drains newly buffered sanitized log lines from the Go bridge.
    pub fn drain_logs(&self) -> Vec<String> {
        match backend::drain_logs() {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }
}

fn duration_to_ms(d: Duration) -> i32 {
    let ms = d.as_millis();
    if ms > i32::MAX as u128 {
        i32::MAX
    } else {
        ms as i32
    }
}

fn parse_ok(raw: &str) -> Result<(), TsnetError> {
    let res: ApiResult = serde_json::from_str(raw)
        .map_err(|e| TsnetError::Protocol(format!("decode api result: {e}")))?;
    if res.ok {
        Ok(())
    } else {
        Err(TsnetError::Bridge(if res.error.is_empty() {
            "unknown tsnet error".into()
        } else {
            res.error
        }))
    }
}

fn parse_relay(raw: &str) -> Result<RelayGuard, TsnetError> {
    let res: ApiResult = serde_json::from_str(raw)
        .map_err(|e| TsnetError::Protocol(format!("decode relay result: {e}")))?;
    if !res.ok {
        return Err(TsnetError::Bridge(if res.error.is_empty() {
            "open relay failed".into()
        } else {
            res.error
        }));
    }
    if res.relay_id == 0 {
        return Err(TsnetError::Protocol("bridge returned relay_id=0".into()));
    }
    let addr: SocketAddr = res.local_addr.parse().map_err(|e| {
        backend::close_relay(res.relay_id);
        TsnetError::Protocol(format!("invalid local_addr {:?}: {e}", res.local_addr))
    })?;
    Ok(RelayGuard::new(res.relay_id, addr, backend::close_relay))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn config_debug_redacts_auth_key() {
        let cfg = HeadscaleConfig {
            control_url: "https://hs.example.com".into(),
            hostname: "phone".into(),
            state_dir: "/tmp/regina-tsnet".into(),
            auth_key: Some("tskey-auth-super-secret".into()),
            ephemeral: false,
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("super-secret"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn status_serde_round_trip() {
        let raw = r#"{
            "state": "needs_login",
            "control_url": "https://hs.example.com",
            "hostname": "pixel",
            "browse_to_url": "https://hs.example.com/register/abc",
            "ipv4": "100.64.0.7",
            "ipv6": "fd7a:115c:a1e0::7",
            "magic_dns_name": "pixel.example.ts.net",
            "tailnet_name": "example.ts.net",
            "derp_region": "fra",
            "active_relays": 2,
            "last_error": ""
        }"#;
        let st: HeadscaleStatus = serde_json::from_str(raw).unwrap();
        assert_eq!(st.state, HeadscaleState::NeedsLogin);
        assert_eq!(st.ipv4, "100.64.0.7");
        assert_eq!(st.derp_region, "fra");
        assert_eq!(st.active_relays, 2);

        let back = serde_json::to_string(&st).unwrap();
        let reparsed: HeadscaleStatus = serde_json::from_str(&back).unwrap();
        assert_eq!(st, reparsed);
    }

    #[test]
    fn relay_guard_drop_closes_once() {
        static CLOSED_ID: AtomicU64 = AtomicU64::new(0);
        static CLOSE_CALLS: AtomicU64 = AtomicU64::new(0);

        fn record_close(id: u64) {
            CLOSED_ID.store(id, Ordering::SeqCst);
            CLOSE_CALLS.fetch_add(1, Ordering::SeqCst);
        }

        CLOSED_ID.store(0, Ordering::SeqCst);
        CLOSE_CALLS.store(0, Ordering::SeqCst);

        let addr: SocketAddr = "127.0.0.1:44333".parse().unwrap();
        {
            let guard = RelayGuard::new(42, addr, record_close);
            assert_eq!(guard.local_addr(), addr);
            assert_eq!(guard.relay_id(), Some(42));
        }
        assert_eq!(CLOSED_ID.load(Ordering::SeqCst), 42);
        assert_eq!(CLOSE_CALLS.load(Ordering::SeqCst), 1);

        // Explicit close() must not double-close on Drop.
        let guard = RelayGuard::new(99, addr, record_close);
        guard.close();
        assert_eq!(CLOSED_ID.load(Ordering::SeqCst), 99);
        assert_eq!(CLOSE_CALLS.load(Ordering::SeqCst), 2);
    }

    #[test]
    #[cfg(all(not(target_os = "windows"), not(has_regina_tsnet)))]
    fn unavailable_backend_reports_honestly() {
        let hs = EmbeddedHeadscale::new();
        assert!(!hs.is_available());
        assert!(matches!(hs.status(), Err(TsnetError::Unavailable(_))));
        assert!(matches!(hs.stop(), Err(TsnetError::Unavailable(_))));
        assert!(hs.drain_logs().is_empty());
    }

    #[test]
    #[cfg(all(not(target_os = "windows"), has_regina_tsnet))]
    fn ffi_smoke_status_validation_stop_and_logs() {
        let hs = EmbeddedHeadscale::new();
        assert!(hs.is_available());

        // Ensure clean starting state.
        hs.stop().expect("stop should succeed");
        let st = hs.status().expect("status should succeed");
        assert_eq!(st.state, HeadscaleState::Stopped);
        assert_eq!(st.active_relays, 0);

        // Invalid config (public http://) must be rejected cleanly across FFI.
        let bad_cfg = HeadscaleConfig {
            control_url: "http://example.com".into(),
            hostname: "test".into(),
            state_dir: "/tmp/regina-tsnet-smoke".into(),
            auth_key: None,
            ephemeral: true,
        };
        let err = hs
            .start(&bad_cfg)
            .expect_err("public http:// control_url must fail");
        assert!(matches!(err, TsnetError::Bridge(_)), "unexpected err: {err:?}");

        // Opening a relay while stopped must fail cleanly across FFI.
        let relay_err = hs
            .open_udp_relay("100.64.0.7:4433", Duration::from_secs(1))
            .expect_err("relay while stopped must fail");
        assert!(matches!(relay_err, TsnetError::Bridge(_)));

        // Stop & drain_logs must work cleanly across FFI.
        hs.stop().expect("second stop should succeed");
        let _logs = hs.drain_logs();
        let after = hs.drain_logs();
        assert!(after.is_empty(), "second drain_logs should be empty");
    }
}
