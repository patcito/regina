//! Runtime controller for Regina's embedded Headscale (`regina-tsnet`) client,
//! system Tailscale detection, `MeshDialer` integration, and UI state/actions.
//!
//! Security boundaries:
//! - Pre-auth keys live ONLY in Exact's OS-backed secret store
//!   (`secret.keep regina-headscale-auth`) and are never written to plain JSON
//!   files, logs, or diagnostic exports.
//! - The `tsnet` state directory (`<data_dir>/headscale-state`) is created with
//!   `0700` permissions on Unix.
//! - Interactive sign-in URLs are verified to use `https://` or `http://` with
//!   no control or whitespace characters before opening.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use exact_runner::{Native, Store};
use regina_app::model::HostConfig;
use regina_app::network::{
    HeadscalePrefs, NetworkMode, NetworkPrefs, NetworkStatusSnapshot, default_hostname,
    validate_control_url,
};
use regina_app::settings_file;
use regina_client::mesh::{MeshDialer, MeshRelay};
use regina_tsnet::{
    EmbeddedHeadscale, HeadscaleConfig, HeadscaleState, HeadscaleStatus, SystemTailscaleStatus,
    detect_system_tailscale,
};

use crate::wire;

/// Exact `secret.keep` slot name for the optional Headscale pre-auth key.
pub const HEADSCALE_AUTH_SECRET: &str = "regina-headscale-auth";

/// Fast status poll interval while connecting or awaiting browser sign-in.
const FAST_POLL: Duration = Duration::from_millis(500);
/// Steady-state embedded Headscale status poll interval.
const STEADY_POLL: Duration = Duration::from_secs(3);
/// Periodic system Tailscale detection interval.
const SYSTEM_POLL: Duration = Duration::from_secs(6);
/// Maximum buffered `tsnet` log lines waiting for the UI thread to drain.
const MAX_PENDING_LOGS: usize = 256;

/// Complete view snapshot rendered by `app.contract` (`/settings/network`,
/// home empty state, `/connect`, `/settings/developer`, and recovery banners).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkView {
    pub mode: String,
    pub embedded_available: bool,
    pub embedded_configured: bool,
    pub embedded_state: String,
    pub embedded_state_label: String,
    pub embedded_ipv4: String,
    pub embedded_ipv6: String,
    pub embedded_magic_dns: String,
    pub embedded_browse_url: String,
    pub embedded_derp: String,
    pub embedded_error: String,
    pub control_url: String,
    pub hostname: String,
    pub default_hostname: String,
    pub has_auth_key: bool,
    pub system_detected: bool,
    pub system_running: bool,
    pub system_ipv4: String,
    pub system_magic_dns: String,
    pub summary_label: String,
    pub summary_short: String,
    pub summary_tone: String,
    pub needs_setup: bool,
    pub show_system_switch_hint: bool,
    pub tailnet_unreachable: bool,
    pub active_tailnet_ip: String,
}

impl Default for NetworkView {
    fn default() -> Self {
        let snap = NetworkStatusSnapshot::default();
        build_view(
            &snap,
            &NetworkPrefs::default(),
            String::new(),
            &default_device_hostname(),
            &[],
        )
    }
}

/// Shared runtime state inspected by both the `MeshDialer` seam (on network
/// worker threads) and the background polling thread.
struct SharedState {
    data_dir: PathBuf,
    prefs: NetworkPrefs,
    embedded_available: bool,
    embedded: HeadscaleStatus,
    /// Explicit local error (e.g. start failure before Go bridge reports one).
    local_error: String,
    system: SystemTailscaleStatus,
    default_host: String,
    pending_logs: VecDeque<String>,
    /// Set to `true` when embedded Headscale transitions into `Running` so the
    /// UI loop wakes/reconnects waiting tailnet hosts.
    became_running: bool,
}

impl SharedState {
    fn new(data_dir: PathBuf, embedded_available: bool) -> Self {
        Self {
            data_dir,
            prefs: NetworkPrefs::default(),
            embedded_available,
            embedded: HeadscaleStatus::default(),
            local_error: String::new(),
            system: SystemTailscaleStatus::default(),
            default_host: default_device_hostname(),
            pending_logs: VecDeque::new(),
            became_running: false,
        }
    }

    fn is_mesh_active(&self) -> bool {
        self.prefs.network_mode == NetworkMode::Embedded
            && self.embedded_available
            && self.embedded.state == HeadscaleState::Running
    }

    fn tailnet_suffix(&self) -> Option<String> {
        if !self.is_mesh_active() {
            return None;
        }
        extract_tailnet_suffix(&self.embedded.tailnet_name, &self.embedded.magic_dns_name)
    }

    fn embedded_state_str(&self) -> &'static str {
        if !self.embedded_available {
            return "unavailable";
        }
        if !self.prefs.headscale.is_configured() {
            return match self.embedded.state {
                HeadscaleState::Starting => "starting",
                HeadscaleState::NeedsLogin => "needs_login",
                HeadscaleState::Connecting => "connecting",
                HeadscaleState::Running => "running",
                HeadscaleState::Error => "error",
                HeadscaleState::Stopped => {
                    if !self.local_error.is_empty() {
                        "error"
                    } else {
                        "unconfigured"
                    }
                }
            };
        }
        match self.embedded.state {
            HeadscaleState::Stopped => {
                if !self.local_error.is_empty() {
                    "error"
                } else {
                    "stopped"
                }
            }
            HeadscaleState::Starting => "starting",
            HeadscaleState::NeedsLogin => "needs_login",
            HeadscaleState::Connecting => "connecting",
            HeadscaleState::Running => "running",
            HeadscaleState::Error => "error",
        }
    }

    fn snapshot(&self) -> NetworkStatusSnapshot {
        let embedded_error = if !self.embedded.last_error.is_empty() {
            Some(self.embedded.last_error.clone())
        } else if !self.local_error.is_empty() {
            Some(self.local_error.clone())
        } else {
            None
        };
        NetworkStatusSnapshot {
            mode: self.prefs.network_mode,
            embedded_available: self.embedded_available,
            embedded_state: self.embedded_state_str().into(),
            embedded_ipv4: non_empty(&self.embedded.ipv4),
            embedded_ipv6: non_empty(&self.embedded.ipv6),
            embedded_magic_dns: non_empty(&self.embedded.magic_dns_name),
            embedded_browse_url: non_empty(&self.embedded.browse_to_url),
            embedded_error,
            system_detected: self.system.detected,
            system_running: self.system.running,
            system_ipv4: self.system.ipv4.clone(),
            system_magic_dns: self.system.magic_dns_name.clone(),
        }
    }

    fn view(&self, hosts: &[HostConfig]) -> NetworkView {
        let snap = self.snapshot();
        build_view(
            &snap,
            &self.prefs,
            self.embedded.derp_region.clone(),
            &self.default_host,
            hosts,
        )
    }

    fn push_logs(&mut self, lines: Vec<String>) {
        for line in lines {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            self.pending_logs.push_back(trimmed.to_string());
            while self.pending_logs.len() > MAX_PENDING_LOGS {
                self.pending_logs.pop_front();
            }
        }
    }
}

/// Signal state for the background polling thread.
struct PollSignal {
    shutdown: bool,
    force_embedded: bool,
    force_system: bool,
}

/// `regina_client::mesh::MeshDialer` implementation backed by `EmbeddedHeadscale`.
#[derive(Clone)]
pub struct EmbeddedMeshDialer {
    shared: Arc<Mutex<SharedState>>,
    client: EmbeddedHeadscale,
}

impl MeshDialer for EmbeddedMeshDialer {
    fn is_active(&self) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_mesh_active()
    }

    fn tailnet_suffix(&self) -> Option<String> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tailnet_suffix()
    }

    fn open_udp_relay(&self, remote_addr: &str, timeout: Duration) -> Result<MeshRelay, String> {
        if !self.is_active() {
            return Err("embedded Headscale client is not running".into());
        }
        let guard = self
            .client
            .open_udp_relay(remote_addr, timeout)
            .map_err(|e| e.to_string())?;
        Ok(MeshRelay::new(guard.local_addr(), guard))
    }

    fn open_tcp_relay(&self, remote_addr: &str, timeout: Duration) -> Result<MeshRelay, String> {
        if !self.is_active() {
            return Err("embedded Headscale client is not running".into());
        }
        let guard = self
            .client
            .open_tcp_relay(remote_addr, timeout)
            .map_err(|e| e.to_string())?;
        Ok(MeshRelay::new(guard.local_addr(), guard))
    }
}

/// Outcome of a network action that may require host reconnects or opening a URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionOutcome {
    /// Whether callers should reconnect tailnet hosts (for example after mode switch).
    pub reconnect_hosts: bool,
    /// Optional external URL for Exact's `openURL` on platforms where `opener` does not open it.
    pub open_url: Option<String>,
}

/// Owns the embedded Headscale lifecycle, persisted prefs, keychain integration,
/// and background polling thread.
pub struct NetworkController {
    shared: Arc<Mutex<SharedState>>,
    signal: Arc<(Mutex<PollSignal>, Condvar)>,
    native: Native,
    client: EmbeddedHeadscale,
    booted: AtomicBool,
    poller: Option<JoinHandle<()>>,
}

impl NetworkController {
    pub fn new(native: Native) -> Self {
        let data_dir = resolve_data_dir();
        let client = EmbeddedHeadscale::new();
        let available = client.is_available();
        let shared = Arc::new(Mutex::new(SharedState::new(data_dir, available)));
        let signal = Arc::new((
            Mutex::new(PollSignal {
                shutdown: false,
                force_embedded: false,
                force_system: false,
            }),
            Condvar::new(),
        ));
        Self {
            shared,
            signal,
            native,
            client,
            booted: AtomicBool::new(false),
            poller: None,
        }
    }

    /// Returns the `Arc<dyn MeshDialer>` handed to `Wire::with_mesh`.
    pub fn dialer(&self) -> Arc<dyn MeshDialer> {
        Arc::new(EmbeddedMeshDialer {
            shared: Arc::clone(&self.shared),
            client: self.client,
        })
    }

    /// Lazily initializes preferences, starts the background poller, and starts
    /// `EmbeddedHeadscale` ONLY when in `Embedded` mode AND `control_url` is set.
    pub fn ensure_booted(&mut self, store: &Store) {
        if self.booted.swap(true, Ordering::SeqCst) {
            return;
        }
        let stored_key = read_auth_key(store);
        let maybe_start = {
            let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut prefs = settings_file::load_network_prefs(&st.data_dir);
            // Reconcile UI indicator with the actual secret store (the secret
            // store is the source of truth).
            prefs.headscale.has_auth_key = stored_key.is_some();
            st.prefs = prefs.clone();
            if prefs.network_mode == NetworkMode::Embedded
                && prefs.headscale.is_configured()
                && st.embedded_available
            {
                Some((st.data_dir.clone(), prefs.headscale, st.default_host.clone()))
            } else {
                None
            }
        };

        if let Some((data_dir, hs, default_host)) = maybe_start {
            if let Err(err) = self.start_embedded(&data_dir, &hs, &default_host, stored_key) {
                let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.local_error = err;
            }
        }

        if std::env::var_os("REGINA_NO_NETWORK_POLL").is_none() {
            self.spawn_poller();
        }
    }

    fn spawn_poller(&mut self) {
        let shared = Arc::clone(&self.shared);
        let signal = Arc::clone(&self.signal);
        let native = self.native.clone();
        let client = self.client;
        let handle = std::thread::Builder::new()
            .name("regina-network-poll".into())
            .spawn(move || poll_loop(shared, signal, native, client));
        if let Ok(h) = handle {
            self.poller = Some(h);
        }
    }

    /// Returns the current UI snapshot.
    pub fn view(&self, hosts: &[HostConfig]) -> NetworkView {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .view(hosts)
    }

    /// Returns the underlying `NetworkStatusSnapshot` (used for diagnostics).
    pub fn status_snapshot(&self) -> NetworkStatusSnapshot {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    /// Drains any buffered `tsnet` log lines since the last call.
    pub fn drain_logs(&self) -> Vec<String> {
        let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.pending_logs.drain(..).collect()
    }

    /// Returns `true` once after embedded Headscale transitions into `Running`.
    pub fn take_became_running(&self) -> bool {
        let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut st.became_running)
    }

    /// Switches between `"embedded"` and `"system"` network modes.
    pub fn set_mode(&mut self, store: &Store, raw_mode: &str) -> Result<ActionOutcome, String> {
        let mode = NetworkMode::parse(raw_mode)
            .ok_or_else(|| format!("Unknown network mode: {raw_mode}"))?;

        let (prev_mode, data_dir, prefs_after, default_host, available) = {
            let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = st.prefs.network_mode;
            st.prefs.network_mode = mode;
            st.local_error.clear();
            let dir = st.data_dir.clone();
            let prefs = st.prefs.clone();
            let default_host = st.default_host.clone();
            let available = st.embedded_available;
            (prev, dir, prefs, default_host, available)
        };

        if let Err(err) = settings_file::save_network_prefs(&data_dir, &prefs_after) {
            regina_client::logcat::warn(&format!("network: failed to save prefs: {err}"));
        }

        match mode {
            NetworkMode::System => {
                // Immediately stop embedded Headscale: 0 RAM, 0 background goroutines.
                if available {
                    let _ = self.client.stop();
                }
                {
                    let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.embedded = HeadscaleStatus::default();
                    st.local_error.clear();
                    st.became_running = false;
                }
                self.wake_poller(true, true);
                self.native.changed(wire::TOPIC_NET);
                Ok(ActionOutcome {
                    reconnect_hosts: prev_mode != NetworkMode::System,
                    open_url: None,
                })
            }
            NetworkMode::Embedded => {
                if prefs_after.headscale.is_configured() && available {
                    let key = read_auth_key(store);
                    if let Err(err) = self.start_embedded(&data_dir, &prefs_after.headscale, &default_host, key) {
                        let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.local_error = err.clone();
                        self.native.changed(wire::TOPIC_NET);
                        return Err(err);
                    }
                }
                self.wake_poller(true, true);
                self.native.changed(wire::TOPIC_NET);
                Ok(ActionOutcome {
                    reconnect_hosts: prev_mode != NetworkMode::Embedded,
                    open_url: None,
                })
            }
        }
    }

    /// Validates `control_url`, saves non-secret prefs + optional keychain auth
    /// key, switches to `Embedded` mode, and starts/restarts `EmbeddedHeadscale`.
    pub fn connect(
        &mut self,
        store: &mut Store,
        control_url: &str,
        hostname: &str,
        auth_key_input: &str,
        clear_auth_key: bool,
    ) -> Result<ActionOutcome, String> {
        let normalized_url = validate_control_url(control_url)?;
        let clean_host = hostname.trim().to_string();

        // Secret-store handling: never write pre-auth keys to plain JSON or logs.
        let trimmed_key = auth_key_input.trim();
        let effective_key = if clear_auth_key {
            let _ = store.forget(HEADSCALE_AUTH_SECRET);
            None
        } else if !trimmed_key.is_empty() {
            if let Err(err) = store.set(HEADSCALE_AUTH_SECRET, trimmed_key) {
                regina_client::logcat::warn(&format!("network: secret store refused auth key: {err:?}"));
            }
            Some(trimmed_key.to_string())
        } else {
            read_auth_key(store)
        };

        let (data_dir, prefs_after, default_host, available) = {
            let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prefs.network_mode = NetworkMode::Embedded;
            st.prefs.headscale = HeadscalePrefs {
                control_url: normalized_url,
                hostname: clean_host,
                has_auth_key: effective_key.is_some(),
            };
            st.local_error.clear();
            (
                st.data_dir.clone(),
                st.prefs.clone(),
                st.default_host.clone(),
                st.embedded_available,
            )
        };

        if let Err(err) = settings_file::save_network_prefs(&data_dir, &prefs_after) {
            regina_client::logcat::warn(&format!("network: failed to save prefs: {err}"));
        }

        if !available {
            let msg = "Built-in Headscale is not available in this build.".to_string();
            self.shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .local_error = msg.clone();
            self.native.changed(wire::TOPIC_NET);
            return Err(msg);
        }

        if let Err(err) = self.start_embedded(&data_dir, &prefs_after.headscale, &default_host, effective_key) {
            self.shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .local_error = err.clone();
            self.native.changed(wire::TOPIC_NET);
            return Err(err);
        }

        self.wake_poller(true, false);
        self.native.changed(wire::TOPIC_NET);
        Ok(ActionOutcome { reconnect_hosts: true, open_url: None })
    }

    /// Reconnects the embedded Headscale client (if configured in Embedded mode)
    /// and signals callers to refresh host connections.
    pub fn reconnect(&mut self, store: &Store) -> Result<ActionOutcome, String> {
        let (mode, data_dir, hs, default_host, available) = {
            let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.local_error.clear();
            (
                st.prefs.network_mode,
                st.data_dir.clone(),
                st.prefs.headscale.clone(),
                st.default_host.clone(),
                st.embedded_available,
            )
        };

        if mode == NetworkMode::Embedded && hs.is_configured() && available {
            let key = read_auth_key(store);
            if let Err(err) = self.start_embedded(&data_dir, &hs, &default_host, key) {
                self.shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .local_error = err.clone();
                self.native.changed(wire::TOPIC_NET);
                return Err(err);
            }
        }
        self.wake_poller(true, true);
        self.native.changed(wire::TOPIC_NET);
        Ok(ActionOutcome { reconnect_hosts: true, open_url: None })
    }

    /// Logs out from Headscale, clears stored auth key from the OS secret store,
    /// resets configured state, and stops the embedded client.
    pub fn logout(&mut self, store: &mut Store) -> Result<ActionOutcome, String> {
        let available = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .embedded_available;

        if available {
            if let Err(err) = self.client.logout() {
                regina_client::logcat::warn(&format!("network: headscale logout warning: {err}"));
            }
        }
        let _ = store.forget(HEADSCALE_AUTH_SECRET);

        let (data_dir, prefs_after) = {
            let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prefs.headscale = HeadscalePrefs::default();
            st.embedded = HeadscaleStatus::default();
            st.local_error.clear();
            st.became_running = false;
            (st.data_dir.clone(), st.prefs.clone())
        };

        // Also remove any persisted tailscaled state on disk in Rust so a
        // cold-process Sign Out & Reset cleans stale state even if Start()
        // never ran in this process.
        if let Err(err) = clean_headscale_state_dir(&data_dir) {
            regina_client::logcat::warn(&format!("network: failed to clean headscale state dir: {err}"));
        }

        if let Err(err) = settings_file::save_network_prefs(&data_dir, &prefs_after) {
            regina_client::logcat::warn(&format!("network: failed to save prefs after logout: {err}"));
        }

        self.wake_poller(true, true);
        self.native.changed(wire::TOPIC_NET);
        Ok(ActionOutcome { reconnect_hosts: true, open_url: None })
    }

    /// Validates the interactive Headscale sign-in URL (`https://` or `http://`)
    /// and opens it via `opener` on Linux desktop or returns it for Exact's
    /// `openURL` on macOS, Windows, iOS, and Android.
    pub fn open_login_url(&self) -> Result<ActionOutcome, String> {
        let url = {
            let st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.embedded.browse_to_url.trim().to_string()
        };
        validate_login_url(&url)?;

        match crate::opener::open_url(&url) {
            Some(Ok(_)) => Ok(ActionOutcome { reconnect_hosts: false, open_url: None }),
            Some(Err(err)) => Err(err),
            None => Ok(ActionOutcome { reconnect_hosts: false, open_url: Some(url) }),
        }
    }

    /// Triggers an immediate re-poll of both system Tailscale and embedded Headscale.
    pub fn refresh(&self) {
        self.wake_poller(true, true);
    }

    /// Non-secret summary lines appended to exported diagnostics.
    pub fn diagnostics_lines(&self) -> String {
        let st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let snap = st.snapshot();
        format!(
            "network:\n  mode: {}\n  embedded available: {}\n  embedded state: {}\n  embedded ipv4: {}\n  embedded magic dns: {}\n  embedded derp: {}\n  system tailscale detected: {}\n  system tailscale running: {}\n  system tailscale ipv4: {}\n",
            snap.mode.as_str(),
            snap.embedded_available,
            snap.embedded_state,
            snap.embedded_ipv4.as_deref().unwrap_or("none"),
            snap.embedded_magic_dns.as_deref().unwrap_or("none"),
            if st.embedded.derp_region.is_empty() { "none" } else { &st.embedded.derp_region },
            snap.system_detected,
            snap.system_running,
            snap.system_ipv4.as_deref().unwrap_or("none"),
        )
    }

    fn start_embedded(
        &self,
        data_dir: &Path,
        hs: &HeadscalePrefs,
        default_host: &str,
        auth_key: Option<String>,
    ) -> Result<(), String> {
        let state_dir = ensure_state_dir(data_dir)?;
        let hostname = if hs.hostname.trim().is_empty() {
            default_host.to_string()
        } else {
            hs.hostname.trim().to_string()
        };
        let cfg = HeadscaleConfig {
            control_url: hs.control_url.trim().to_string(),
            hostname,
            state_dir: state_dir.to_string_lossy().into_owned(),
            auth_key,
            ephemeral: false,
        };
        self.client.start(&cfg).map_err(|e| e.to_string())?;
        {
            let mut st = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.embedded.state = HeadscaleState::Starting;
            st.embedded.control_url = cfg.control_url;
            st.embedded.hostname = cfg.hostname;
            st.embedded.last_error.clear();
            st.local_error.clear();
        }
        Ok(())
    }

    fn wake_poller(&self, embedded: bool, system: bool) {
        let (lock, cv) = &*self.signal;
        let mut sig = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        sig.force_embedded |= embedded;
        sig.force_system |= system;
        cv.notify_all();
    }
}

impl Drop for NetworkController {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.signal;
            let mut sig = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            sig.shutdown = true;
            cv.notify_all();
        }
        if let Some(handle) = self.poller.take() {
            let _ = handle.join();
        }
    }
}

fn poll_loop(
    shared: Arc<Mutex<SharedState>>,
    signal: Arc<(Mutex<PollSignal>, Condvar)>,
    native: Native,
    client: EmbeddedHeadscale,
) {
    let mut last_system = Instant::now() - SYSTEM_POLL;
    let mut last_embedded = Instant::now() - STEADY_POLL;

    loop {
        let (do_embedded, do_system) = {
            let (lock, _) = &*signal;
            let mut sig = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if sig.shutdown {
                break;
            }
            let fe = std::mem::take(&mut sig.force_embedded);
            let fs = std::mem::take(&mut sig.force_system);
            (fe, fs)
        };

        let now = Instant::now();
        let (available, should_poll_embedded, fast_mode) = {
            let st = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let active = st.embedded_available
                && (st.prefs.network_mode == NetworkMode::Embedded && st.prefs.headscale.is_configured()
                    || !matches!(st.embedded.state, HeadscaleState::Stopped));
            let fast = matches!(
                st.embedded.state,
                HeadscaleState::Starting | HeadscaleState::NeedsLogin | HeadscaleState::Connecting
            );
            (st.embedded_available, active, fast)
        };

        let mut changed = false;

        if do_system || now.saturating_duration_since(last_system) >= SYSTEM_POLL {
            let sys = detect_system_tailscale();
            last_system = Instant::now();
            let mut st = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.system != sys {
                st.system = sys;
                changed = true;
            }
        }

        let emb_interval = if fast_mode { FAST_POLL } else { STEADY_POLL };
        if available
            && (do_embedded || (should_poll_embedded && now.saturating_duration_since(last_embedded) >= emb_interval))
        {
            let status_res = client.status();
            let logs = client.drain_logs();
            last_embedded = Instant::now();
            let mut st = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !logs.is_empty() {
                st.push_logs(logs);
                changed = true;
            }
            if let Ok(next) = status_res {
                let was_running = st.embedded.state == HeadscaleState::Running;
                if st.embedded != next {
                    if !was_running
                        && next.state == HeadscaleState::Running
                        && st.prefs.network_mode == NetworkMode::Embedded
                    {
                        st.became_running = true;
                    }
                    if !next.last_error.is_empty() {
                        st.local_error.clear();
                    }
                    st.embedded = next;
                    changed = true;
                }
            }
        }

        if changed {
            native.changed(wire::TOPIC_NET);
        }

        let next_emb_wait = {
            let st = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let active = st.embedded_available
                && (st.prefs.network_mode == NetworkMode::Embedded && st.prefs.headscale.is_configured()
                    || !matches!(st.embedded.state, HeadscaleState::Stopped));
            if !active {
                SYSTEM_POLL
            } else if matches!(
                st.embedded.state,
                HeadscaleState::Starting | HeadscaleState::NeedsLogin | HeadscaleState::Connecting
            ) {
                FAST_POLL
            } else {
                STEADY_POLL
            }
        };
        let sys_rem = SYSTEM_POLL.saturating_sub(last_system.elapsed());
        let emb_rem = next_emb_wait.saturating_sub(last_embedded.elapsed());
        let wait = sys_rem.min(emb_rem).max(Duration::from_millis(50));

        let (lock, cv) = &*signal;
        let sig = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if sig.shutdown {
            break;
        }
        if sig.force_embedded || sig.force_system {
            continue;
        }
        let _ = cv.wait_timeout(sig, wait);
    }
}

/// Validates a Headscale interactive login URL before handing it to the browser.
pub fn validate_login_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("No sign-in URL is available yet.".into());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Sign-in URL contains invalid characters.".into());
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err("Sign-in URL must start with https:// or http://.".into());
    };
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "https" && scheme_lower != "http" {
        return Err(format!("Refusing to open unsupported URL scheme: {scheme_lower}"));
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err("Sign-in URL has no host.".into());
    }
    Ok(())
}

/// Extracts the MagicDNS domain suffix from `tailnet_name` or `magic_dns_name`.
pub fn extract_tailnet_suffix(tailnet_name: &str, magic_dns_name: &str) -> Option<String> {
    let tn = tailnet_name.trim().trim_matches('.');
    if !tn.is_empty() && tn.contains('.') {
        return Some(tn.to_ascii_lowercase());
    }
    let mdns = magic_dns_name.trim().trim_matches('.');
    if let Some((_, suffix)) = mdns.split_once('.') {
        let s = suffix.trim().trim_matches('.');
        if !s.is_empty() {
            return Some(s.to_ascii_lowercase());
        }
    }
    if !tn.is_empty() {
        return Some(tn.to_ascii_lowercase());
    }
    None
}

/// Returns `""` when `raw` is empty or valid, or a user-facing inline validation
/// error message when `raw` is non-empty and invalid.
pub fn check_control_url_inline(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }
    match validate_control_url(raw) {
        Ok(_) => String::new(),
        Err(err) => err,
    }
}

fn read_auth_key(store: &Store) -> Option<String> {
    store
        .get(HEADSCALE_AUTH_SECRET)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn resolve_data_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        if let Some(cache) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
            let cache_path = PathBuf::from(cache);
            if let Some(parent) = cache_path.parent() {
                let files_dir = parent.join("files");
                if files_dir.is_dir() || std::fs::create_dir_all(&files_dir).is_ok() {
                    return files_dir.join("regina");
                }
            }
            return cache_path.join("regina");
        }
        if let Some(pkg) = std::env::var_os("EXACT_PACKAGE").filter(|v| !v.is_empty()) {
            return PathBuf::from("/data/data").join(pkg).join("files").join("regina");
        }
        settings_file::app_dir()
    }
    #[cfg(target_os = "ios")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("regina");
        }
        settings_file::app_dir()
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        settings_file::app_dir()
    }
}

fn ensure_state_dir(data_dir: &Path) -> Result<PathBuf, String> {
    let dir = data_dir.join("headscale-state");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create headscale state directory {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Safely removes all entries inside `<data_dir>/headscale-state` without
/// following symlinks. Leaves the directory itself in place.
fn clean_headscale_state_dir(data_dir: &Path) -> Result<(), String> {
    let dir = data_dir.join("headscale-state");
    let meta = match std::fs::symlink_metadata(&dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("stat {}: {e}", dir.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to clean symlink state directory {}", dir.display()));
    }
    if !meta.is_dir() {
        return Err(format!("state path {} is not a directory", dir.display()));
    }
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
    let mut first_err: Option<String> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let entry_meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(format!("stat {}: {e}", path.display()));
                }
                continue;
            }
        };
        let res = if entry_meta.file_type().is_symlink() || !entry_meta.is_dir() {
            std::fs::remove_file(&path)
        } else {
            std::fs::remove_dir_all(&path)
        };
        if let Err(e) = res {
            if first_err.is_none() {
                first_err = Some(format!("remove {}: {e}", path.display()));
            }
        }
    }
    if let Some(err) = first_err {
        Err(err)
    } else {
        Ok(())
    }
}

fn default_device_hostname() -> String {
    let raw = std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("COMPUTERNAME").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| {
            if cfg!(target_os = "android") {
                "android".into()
            } else if cfg!(target_os = "ios") {
                "ios".into()
            } else if cfg!(target_os = "macos") {
                "mac".into()
            } else if cfg!(target_os = "windows") {
                "windows".into()
            } else {
                "linux".into()
            }
        });
    default_hostname(&raw)
}

fn build_view(
    snap: &NetworkStatusSnapshot,
    prefs: &NetworkPrefs,
    derp_region: String,
    default_host: &str,
    hosts: &[HostConfig],
) -> NetworkView {
    let embedded_state_label = match snap.embedded_state.as_str() {
        "running" => "Connected",
        "needs_login" => "Sign in required",
        "starting" | "connecting" => "Connecting...",
        "error" => "Error",
        "stopped" => "Disconnected",
        "unavailable" => "Unavailable",
        _ => "Not set up",
    }
    .to_string();

    let (summary_label, summary_short) = match snap.mode {
        NetworkMode::Embedded => {
            if !snap.embedded_available {
                ("Built-in Headscale · Unavailable".into(), "Unavailable".into())
            } else {
                match snap.embedded_state.as_str() {
                    "running" => (
                        "Built-in Headscale · Connected".into(),
                        snap.embedded_ipv4.clone().unwrap_or_else(|| "Connected".into()),
                    ),
                    "needs_login" => ("Built-in Headscale · Sign in".into(), "Sign in".into()),
                    "starting" | "connecting" => {
                        ("Built-in Headscale · Connecting".into(), "Connecting".into())
                    }
                    "error" => ("Built-in Headscale · Error".into(), "Error".into()),
                    "unconfigured" => ("Built-in Headscale · Set up".into(), "Set up".into()),
                    _ => ("Built-in Headscale · Off".into(), "Off".into()),
                }
            }
        }
        NetworkMode::System => {
            if snap.system_running {
                let ip = snap.system_ipv4.clone().unwrap_or_else(|| "Connected".into());
                (format!("System Tailscale · {ip}"), ip)
            } else if snap.system_detected {
                ("System Tailscale · Stopped".into(), "Stopped".into())
            } else {
                ("System Tailscale · Not detected".into(), "Not detected".into())
            }
        }
    };

    let active_tailnet_ip = match snap.mode {
        NetworkMode::Embedded => {
            if snap.is_embedded_running() {
                snap.embedded_ipv4.clone().unwrap_or_default()
            } else if snap.embedded_state == "unconfigured" && snap.system_running {
                snap.system_ipv4.clone().unwrap_or_default()
            } else {
                String::new()
            }
        }
        NetworkMode::System => {
            if snap.system_running {
                snap.system_ipv4.clone().unwrap_or_default()
            } else {
                String::new()
            }
        }
    };

    NetworkView {
        mode: snap.mode.as_str().into(),
        embedded_available: snap.embedded_available,
        embedded_configured: prefs.headscale.is_configured(),
        embedded_state: snap.embedded_state.clone(),
        embedded_state_label,
        embedded_ipv4: snap.embedded_ipv4.clone().unwrap_or_default(),
        embedded_ipv6: snap.embedded_ipv6.clone().unwrap_or_default(),
        embedded_magic_dns: snap.embedded_magic_dns.clone().unwrap_or_default(),
        embedded_browse_url: snap.embedded_browse_url.clone().unwrap_or_default(),
        embedded_derp: derp_region,
        embedded_error: snap.embedded_error.clone().unwrap_or_default(),
        control_url: prefs.headscale.control_url.clone(),
        hostname: prefs.headscale.hostname.clone(),
        default_hostname: default_host.to_string(),
        has_auth_key: prefs.headscale.has_auth_key,
        system_detected: snap.system_detected,
        system_running: snap.system_running,
        system_ipv4: snap.system_ipv4.clone().unwrap_or_default(),
        system_magic_dns: snap.system_magic_dns.clone().unwrap_or_default(),
        summary_label,
        summary_short,
        summary_tone: snap.summary_tone().into(),
        needs_setup: snap.needs_setup(),
        show_system_switch_hint: snap.show_system_switch_hint(),
        tailnet_unreachable: snap.has_tailnet_hosts_unreachable(hosts),
        active_tailnet_ip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_tailnet_suffix_prefers_tailnet_name_or_magic_dns_domain() {
        assert_eq!(
            extract_tailnet_suffix("tail1234.ts.net", "phone.tail1234.ts.net.").as_deref(),
            Some("tail1234.ts.net")
        );
        assert_eq!(
            extract_tailnet_suffix("", "phone.example.internal.").as_deref(),
            Some("example.internal")
        );
        assert_eq!(extract_tailnet_suffix("", "singlelabel"), None);
        assert_eq!(extract_tailnet_suffix("", ""), None);
    }

    #[test]
    fn validate_login_url_rejects_non_http_schemes_and_whitespace() {
        assert!(validate_login_url("https://headscale.example.com/register/abc").is_ok());
        assert!(validate_login_url("http://127.0.0.1:8080/register/abc").is_ok());
        assert!(validate_login_url("javascript:alert(1)").is_err());
        assert!(validate_login_url("file:///etc/passwd").is_err());
        assert!(validate_login_url("https://hs.example.com/a b").is_err());
        assert!(validate_login_url("").is_err());
    }

    #[test]
    fn mesh_dialer_is_only_active_when_embedded_and_running() {
        let dir = std::env::temp_dir().join(format!("regina-net-test-{}", std::process::id()));
        let shared = Arc::new(Mutex::new(SharedState::new(dir, true)));
        let dialer = EmbeddedMeshDialer {
            shared: Arc::clone(&shared),
            client: EmbeddedHeadscale::new(),
        };

        // Default unconfigured -> not active.
        assert!(!dialer.is_active());
        assert_eq!(dialer.tailnet_suffix(), None);

        // Embedded + Running -> active with suffix.
        {
            let mut st = shared.lock().unwrap();
            st.prefs.network_mode = NetworkMode::Embedded;
            st.embedded.state = HeadscaleState::Running;
            st.embedded.magic_dns_name = "pixel.myhs.internal.".into();
        }
        assert!(dialer.is_active());
        assert_eq!(dialer.tailnet_suffix().as_deref(), Some("myhs.internal"));

        // System mode -> NOT active even if embedded status wasn't cleared yet.
        {
            let mut st = shared.lock().unwrap();
            st.prefs.network_mode = NetworkMode::System;
        }
        assert!(!dialer.is_active());
        assert_eq!(dialer.tailnet_suffix(), None);
    }

    #[test]
    fn state_dir_created_with_0700_permissions() {
        let dir = std::env::temp_dir().join(format!("regina-net-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state_dir = ensure_state_dir(&dir).unwrap();
        assert!(state_dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_control_url_inline_allows_empty_and_reports_invalid() {
        assert_eq!(check_control_url_inline(""), "");
        assert_eq!(check_control_url_inline("https://hs.example.com"), "");
        assert!(!check_control_url_inline("http://public.example.com").is_empty());
        assert!(!check_control_url_inline("not-a-url").is_empty());
    }

    #[test]
    fn cold_process_state_dir_cleanup_removes_state_and_refuses_symlinks() {
        let base = std::env::temp_dir().join(format!("regina-net-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = ensure_state_dir(&base).unwrap();
        let state_file = state_dir.join("tailscaled.state");
        std::fs::write(&state_file, b"stale-key").unwrap();
        assert!(state_file.exists());

        clean_headscale_state_dir(&base).unwrap();
        assert!(!state_file.exists(), "stale tailscaled.state must be removed");
        assert!(state_dir.is_dir(), "headscale-state dir itself remains");

        #[cfg(unix)]
        {
            let target = base.join("outside-target");
            std::fs::create_dir_all(&target).unwrap();
            let sentinel = target.join("keep.txt");
            std::fs::write(&sentinel, b"do-not-delete").unwrap();
            std::fs::remove_dir_all(&state_dir).unwrap();
            std::os::unix::fs::symlink(&target, &state_dir).unwrap();

            assert!(clean_headscale_state_dir(&base).is_err());
            assert!(sentinel.exists(), "symlink target contents must not be touched");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
