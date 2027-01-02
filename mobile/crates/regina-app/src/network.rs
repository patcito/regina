//! Network mode and embedded Headscale settings, runtime status snapshot, and
//! typed UI actions.
//!
//! Security boundary: pre-auth keys NEVER live in [`HeadscalePrefs`] or plain
//! `settings.json`; [`HeadscalePrefs::has_auth_key`] is a UI indicator only,
//! while the key material lives solely in the OS secret store (Keychain /
//! Keystore / Secret Service).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use crate::model::HostConfig;

/// How Regina reaches tailnet hosts.
///
/// Defaults to [`NetworkMode::Embedded`] so first-run users get the embedded
/// Headscale experience out of the box without needing an external VPN app,
/// while automatically falling back to OS routes when Embedded is unconfigured.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    /// Regina manages its own embedded userspace Headscale (`tsnet`) client.
    #[default]
    Embedded,
    /// Use the operating system's Tailscale / Headscale client and routing table.
    System,
}

impl NetworkMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Embedded => "embedded",
            Self::System => "system",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "embedded" => Some(Self::Embedded),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

impl fmt::Display for NetworkMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Non-secret persisted configuration for the embedded Headscale client.
///
/// The pre-auth key is NEVER stored here or serialized to plain JSON; it is
/// stored exclusively in the OS keychain/keystore.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HeadscalePrefs {
    /// Headscale coordination server URL (e.g. `https://hs.example.com`).
    #[serde(default)]
    pub control_url: String,
    /// Optional hostname override; empty lets runtime compute `regina-<device>`.
    #[serde(default)]
    pub hostname: String,
    /// Boolean UI indicator only: `true` when a pre-auth key is saved in the
    /// OS secret store. Never carries secret material.
    #[serde(default)]
    pub has_auth_key: bool,
}

impl HeadscalePrefs {
    /// Returns `true` when a non-empty control server URL has been saved.
    pub fn is_configured(&self) -> bool {
        !self.control_url.trim().is_empty()
    }
}

/// Combined persisted network settings (stored under `network_mode` and
/// `headscale` in `settings.json` or mobile persisted state).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NetworkPrefs {
    #[serde(default)]
    pub network_mode: NetworkMode,
    #[serde(default)]
    pub headscale: HeadscalePrefs,
}

/// Typed user/UI actions for the Network settings page.
///
/// Custom [`fmt::Debug`] redacts any pre-auth key material.
#[derive(Clone, PartialEq, Eq)]
pub enum NetworkAction {
    SetMode(NetworkMode),
    SaveHeadscale {
        control_url: String,
        hostname: String,
        /// `Some(key)` replaces the secret-store auth key; `None` keeps existing
        /// unless `clear_auth_key` is `true`.
        auth_key: Option<String>,
        clear_auth_key: bool,
    },
    Connect,
    Disconnect,
    Logout,
    RefreshStatus,
}

impl fmt::Debug for NetworkAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SetMode(mode) => f.debug_tuple("SetMode").field(mode).finish(),
            Self::SaveHeadscale { control_url, hostname, auth_key, clear_auth_key } => f
                .debug_struct("SaveHeadscale")
                .field("control_url", control_url)
                .field("hostname", hostname)
                .field("auth_key", &auth_key.as_ref().map(|_| "[REDACTED]"))
                .field("clear_auth_key", clear_auth_key)
                .finish(),
            Self::Connect => f.write_str("Connect"),
            Self::Disconnect => f.write_str("Disconnect"),
            Self::Logout => f.write_str("Logout"),
            Self::RefreshStatus => f.write_str("RefreshStatus"),
        }
    }
}

/// Runtime network status snapshot propagated to the UI (Settings › Network,
/// status badges, and host reachability hints).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkStatusSnapshot {
    #[serde(default)]
    pub mode: NetworkMode,
    #[serde(default)]
    pub embedded_available: bool,
    /// One of `"stopped"`, `"starting"`, `"needs_login"`, `"connecting"`,
    /// `"running"`, `"error"`, `"unconfigured"`, `"unavailable"`.
    #[serde(default = "default_embedded_state")]
    pub embedded_state: String,
    #[serde(default)]
    pub embedded_ipv4: Option<String>,
    #[serde(default)]
    pub embedded_ipv6: Option<String>,
    #[serde(default)]
    pub embedded_magic_dns: Option<String>,
    #[serde(default)]
    pub embedded_browse_url: Option<String>,
    #[serde(default)]
    pub embedded_error: Option<String>,
    #[serde(default)]
    pub system_detected: bool,
    #[serde(default)]
    pub system_running: bool,
    #[serde(default)]
    pub system_ipv4: Option<String>,
    #[serde(default)]
    pub system_magic_dns: Option<String>,
}

fn default_embedded_state() -> String {
    "unconfigured".into()
}

impl Default for NetworkStatusSnapshot {
    fn default() -> Self {
        Self {
            mode: NetworkMode::Embedded,
            embedded_available: false,
            embedded_state: default_embedded_state(),
            embedded_ipv4: None,
            embedded_ipv6: None,
            embedded_magic_dns: None,
            embedded_browse_url: None,
            embedded_error: None,
            system_detected: false,
            system_running: false,
            system_ipv4: None,
            system_magic_dns: None,
        }
    }
}

impl NetworkStatusSnapshot {
    /// Returns `true` ONLY when in `Embedded` mode, native `tsnet` is linked,
    /// and the embedded Headscale client is currently `running`.
    pub fn is_embedded_running(&self) -> bool {
        self.mode == NetworkMode::Embedded
            && self.embedded_available
            && self.embedded_state == "running"
    }

    /// Returns `true` when tailnet hosts have an active path right now:
    /// - `System` mode: system Tailscale is running.
    /// - `Embedded` mode: embedded Headscale is running, OR embedded is still
    ///   unconfigured while system Tailscale is running (transparent OS fallback).
    pub fn effective_tailnet_reachable(&self) -> bool {
        match self.mode {
            NetworkMode::System => self.system_running,
            NetworkMode::Embedded => {
                self.is_embedded_running()
                    || (self.embedded_state == "unconfigured" && self.system_running)
            }
        }
    }

    /// `true` when the user is in `Embedded` mode, the embedded bridge is
    /// available on this platform, and no Headscale control server is configured yet.
    pub fn needs_setup(&self) -> bool {
        self.mode == NetworkMode::Embedded
            && self.embedded_available
            && self.embedded_state == "unconfigured"
    }

    /// `true` when the user is in default `Embedded` mode, embedded Headscale
    /// is not currently running, and OS System Tailscale IS running (so the UI
    /// can show a gentle switch-to-System hint).
    pub fn show_system_switch_hint(&self) -> bool {
        self.mode == NetworkMode::Embedded && self.system_running && !self.is_embedded_running()
    }

    /// `true` when at least one paired host uses a tailnet IP or `.ts.net`
    /// address and neither embedded Headscale nor system Tailscale currently
    /// provides a live tailnet path.
    pub fn has_tailnet_hosts_unreachable(&self, hosts: &[HostConfig]) -> bool {
        !self.effective_tailnet_reachable() && hosts.iter().any(host_uses_tailnet)
    }

    /// Short human-readable summary label for Settings › Network.
    pub fn summary_label(&self) -> String {
        match self.mode {
            NetworkMode::System => {
                if self.system_running {
                    "System Tailscale (Connected)".into()
                } else if self.system_detected {
                    "System Tailscale (Stopped)".into()
                } else {
                    "System Tailscale (Not detected)".into()
                }
            }
            NetworkMode::Embedded => {
                if !self.embedded_available {
                    return "Embedded Headscale (Unavailable)".into();
                }
                match self.embedded_state.as_str() {
                    "running" => "Embedded Headscale (Connected)".into(),
                    "needs_login" => "Embedded Headscale (Sign in required)".into(),
                    "starting" | "connecting" => "Embedded Headscale (Connecting...)".into(),
                    "error" => "Embedded Headscale (Error)".into(),
                    "unconfigured" => {
                        if self.system_running {
                            "Embedded Headscale (Not set up; using system)".into()
                        } else {
                            "Embedded Headscale (Not set up)".into()
                        }
                    }
                    _ => "Embedded Headscale (Disconnected)".into(),
                }
            }
        }
    }

    /// Semantic status tone for Exact UI badges: `"ok"`, `"warn"`, `"error"`, or `"muted"`.
    pub fn summary_tone(&self) -> &'static str {
        match self.mode {
            NetworkMode::System => {
                if self.system_running {
                    "ok"
                } else if self.system_detected {
                    "warn"
                } else {
                    "muted"
                }
            }
            NetworkMode::Embedded => {
                if !self.embedded_available {
                    return "muted";
                }
                match self.embedded_state.as_str() {
                    "running" => "ok",
                    "needs_login" | "starting" | "connecting" => "warn",
                    "error" => "error",
                    "unconfigured" if self.system_running => "ok",
                    _ => "muted",
                }
            }
        }
    }
}

/// Validates and normalizes a Headscale `control_url` using the same rules as
/// the Go `regina-tsnet` bridge:
/// - `https://` is always allowed (non-empty host, no embedded credentials, no query/fragment).
/// - `http://` is only allowed for `localhost` or private LAN / loopback / tailnet IPs.
/// - Trailing slashes are stripped.
pub fn validate_control_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("control_url is required".into());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("control_url must not contain spaces or control characters".into());
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err("control_url must start with https://".into());
    };
    let scheme_lower = scheme.to_ascii_lowercase();
    if rest.contains('?') || rest.contains('#') {
        return Err("control_url must not contain query parameters or fragments".into());
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err("control_url must include a host".into());
    }
    if authority.contains('@') {
        return Err("control_url must not contain credentials".into());
    }
    let host = extract_host(authority);
    if host.is_empty() {
        return Err("control_url must include a host".into());
    }
    match scheme_lower.as_str() {
        "https" => {}
        "http" => {
            if !is_local_or_lan_host(host) {
                return Err(
                    "control_url must use https:// (http:// is only allowed for localhost or private LAN addresses)"
                        .into(),
                );
            }
        }
        other => {
            return Err(format!("control_url scheme \"{other}\" is not supported (use https://)"));
        }
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

/// Computes a DNS-safe default Headscale node hostname (`regina-<device>`) from
/// a device or host display name.
pub fn default_hostname(device_name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in device_name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        return "regina-device".into();
    }
    let mut out = format!("regina-{slug}");
    if out.len() > 63 {
        out.truncate(63);
        while out.ends_with('-') {
            out.pop();
        }
    }
    out
}

/// Returns `true` if `host` has any direct or candidate address that points to a
/// tailnet IP (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`) or `.ts.net` MagicDNS name.
pub fn host_uses_tailnet(host: &HostConfig) -> bool {
    if !host.local_socket.is_empty() {
        return false;
    }
    if is_tailnet_host_hint(&host.address) || is_tailnet_host_hint(&host.tcp_address) {
        return true;
    }
    if host.quic_candidates.iter().any(|c| is_tailnet_host_hint(c))
        || host.tcp_candidates.iter().any(|c| is_tailnet_host_hint(c))
    {
        return true;
    }
    if !host.ssh_via && !host.ssh_target.is_empty() {
        let target = host
            .ssh_target
            .strip_prefix("ssh://")
            .unwrap_or(&host.ssh_target);
        let after_user = target.rsplit_once('@').map_or(target, |(_, h)| h);
        if is_tailnet_host_hint(after_user) {
            return true;
        }
    }
    false
}

/// Returns `true` if `addr` (host, `host:port`, `[ipv6]:port`) looks like a
/// Tailscale / Headscale IP literal or `.ts.net` hostname.
pub fn is_tailnet_host_hint(addr: &str) -> bool {
    let bare = extract_host(addr);
    if bare.is_empty() {
        return false;
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return is_tailnet_ip(ip);
    }
    let lower = bare.trim_end_matches('.').to_ascii_lowercase();
    lower.ends_with(".ts.net") && lower.len() > ".ts.net".len()
}

fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (b & 0b1100_0000) == 64
}

fn is_tailnet_ipv6(ip: Ipv6Addr) -> bool {
    let [s0, s1, s2, ..] = ip.segments();
    s0 == 0xfd7a && s1 == 0x115c && s2 == 0xa1e0
}

fn is_tailnet_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_tailnet_ipv4(v4),
        IpAddr::V6(v6) => is_tailnet_ipv6(v6),
    }
}

fn is_local_or_lan_host(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower == "localhost"
        || (lower.ends_with(".localhost") && lower.len() > ".localhost".len())
        || (lower.ends_with(".local") && lower.len() > ".local".len())
        || (lower.ends_with(".home.arpa") && lower.len() > ".home.arpa".len())
    {
        return true;
    }
    let Ok(ip) = host.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || is_tailnet_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback() || mapped.is_private() || is_tailnet_ipv4(mapped);
            }
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || is_tailnet_ipv6(v6)
        }
    }
}

fn extract_host(input: &str) -> &str {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &rest[..end];
        }
        return rest;
    }
    if trimmed.parse::<IpAddr>().is_ok() {
        return trimmed;
    }
    if let Some((host, port)) = trimmed.rsplit_once(':') {
        if !host.contains(':') && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            return host;
        }
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_mode_defaults_to_embedded_on_first_run_and_legacy_json() {
        assert_eq!(NetworkMode::default(), NetworkMode::Embedded);
        assert_eq!(NetworkMode::Embedded.as_str(), "embedded");
        assert_eq!(NetworkMode::System.as_str(), "system");
        assert_eq!(NetworkMode::parse("EMBEDDED"), Some(NetworkMode::Embedded));
        assert_eq!(NetworkMode::parse("system"), Some(NetworkMode::System));
        assert_eq!(NetworkMode::parse("unknown"), None);

        // Older settings JSON with no network_mode field must default to Embedded.
        let legacy: NetworkPrefs = serde_json::from_str(r#"{"font_size": 14}"#).unwrap();
        assert_eq!(legacy.network_mode, NetworkMode::Embedded);
        assert!(!legacy.headscale.is_configured());
        assert!(!legacy.headscale.has_auth_key);

        let roundtrip: NetworkPrefs = serde_json::from_str(
            r#"{"network_mode":"system","headscale":{"control_url":"https://hs.example.com","hostname":"laptop","has_auth_key":true}}"#,
        )
        .unwrap();
        assert_eq!(roundtrip.network_mode, NetworkMode::System);
        assert!(roundtrip.headscale.is_configured());
        assert_eq!(roundtrip.headscale.hostname, "laptop");
        assert!(roundtrip.headscale.has_auth_key);

        let serialized = serde_json::to_string(&roundtrip).unwrap();
        assert!(!serialized.contains("auth_key\":\""), "secret key must never serialize in HeadscalePrefs");
    }

    #[test]
    fn network_action_debug_redacts_auth_key() {
        let act = NetworkAction::SaveHeadscale {
            control_url: "https://hs.example.com".into(),
            hostname: "phone".into(),
            auth_key: Some("tskey-auth-very-secret".into()),
            clear_auth_key: false,
        };
        let rendered = format!("{act:?}");
        assert!(!rendered.contains("very-secret"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn status_snapshot_helpers_cover_embedded_and_system_states() {
        let mut snap = NetworkStatusSnapshot {
            mode: NetworkMode::Embedded,
            embedded_available: true,
            embedded_state: "unconfigured".into(),
            system_detected: true,
            system_running: true,
            system_ipv4: Some("100.64.0.2".into()),
            ..Default::default()
        };

        // Unconfigured Embedded + running System Tailscale: transparent fallback works,
        // setup is still offered, and gentle system switch hint is shown.
        assert!(snap.needs_setup());
        assert!(snap.show_system_switch_hint());
        assert!(!snap.is_embedded_running());
        assert!(snap.effective_tailnet_reachable());
        assert_eq!(snap.summary_tone(), "ok");
        assert!(snap.summary_label().contains("using system"));

        let tailnet_host = HostConfig {
            id: "h1".into(),
            name: "box".into(),
            address: "100.64.0.7".into(),
            port: 4433,
            ..Default::default()
        };
        let lan_host = HostConfig {
            id: "h2".into(),
            name: "lan".into(),
            address: "192.168.1.50".into(),
            port: 4433,
            ..Default::default()
        };
        assert!(!snap.has_tailnet_hosts_unreachable(std::slice::from_ref(&tailnet_host)));

        // System Tailscale stops -> now tailnet host is unreachable!
        snap.system_running = false;
        assert!(!snap.show_system_switch_hint());
        assert!(snap.has_tailnet_hosts_unreachable(std::slice::from_ref(&tailnet_host)));
        assert!(!snap.has_tailnet_hosts_unreachable(std::slice::from_ref(&lan_host)));
        assert_eq!(snap.summary_tone(), "muted");

        // Embedded connects -> reachable again, no setup needed, no switch hint.
        snap.embedded_state = "running".into();
        snap.embedded_ipv4 = Some("100.64.0.9".into());
        snap.system_running = true;
        assert!(snap.is_embedded_running());
        assert!(!snap.needs_setup());
        assert!(!snap.show_system_switch_hint());
        assert!(!snap.has_tailnet_hosts_unreachable(std::slice::from_ref(&tailnet_host)));
        assert_eq!(snap.summary_tone(), "ok");
        assert_eq!(snap.summary_label(), "Embedded Headscale (Connected)");

        // Needs login & error tones.
        snap.embedded_state = "needs_login".into();
        assert_eq!(snap.summary_tone(), "warn");
        snap.embedded_state = "error".into();
        assert_eq!(snap.summary_tone(), "error");

        // System mode.
        snap.mode = NetworkMode::System;
        snap.system_running = true;
        assert!(snap.effective_tailnet_reachable());
        assert!(!snap.show_system_switch_hint());
        assert_eq!(snap.summary_tone(), "ok");
        assert_eq!(snap.summary_label(), "System Tailscale (Connected)");

        snap.system_running = false;
        assert!(snap.has_tailnet_hosts_unreachable(&[tailnet_host]));
        assert_eq!(snap.summary_tone(), "warn");
        assert_eq!(snap.summary_label(), "System Tailscale (Stopped)");
    }

    #[test]
    fn control_url_validation_and_default_hostname() {
        assert_eq!(
            validate_control_url("https://hs.example.com/").unwrap(),
            "https://hs.example.com"
        );
        assert_eq!(
            validate_control_url("http://127.0.0.1:8080/").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            validate_control_url("http://192.168.1.10:8080").unwrap(),
            "http://192.168.1.10:8080"
        );
        assert_eq!(
            validate_control_url("http://100.64.0.1:8080").unwrap(),
            "http://100.64.0.1:8080"
        );
        assert_eq!(
            validate_control_url("http://[fd7a:115c:a1e0::1]:8080").unwrap(),
            "http://[fd7a:115c:a1e0::1]:8080"
        );
        assert_eq!(
            validate_control_url("http://headscale.local:8080").unwrap(),
            "http://headscale.local:8080"
        );
        assert_eq!(
            validate_control_url("http://hs.home.arpa:8080").unwrap(),
            "http://hs.home.arpa:8080"
        );
        assert!(validate_control_url("http://headscale.example.com").is_err());
        assert!(validate_control_url("http://169.254.169.254:8080").is_err());
        assert!(validate_control_url("http://example.com").is_err());
        assert!(validate_control_url("https://user:pass@hs.example.com").is_err());
        assert!(validate_control_url("https://hs.example.com?foo=bar").is_err());
        assert!(validate_control_url("ftp://hs.example.com").is_err());
        assert!(validate_control_url("").is_err());

        assert_eq!(default_hostname("Pat's MacBook Pro"), "regina-pat-s-macbook-pro");
        assert_eq!(default_hostname("   "), "regina-device");
        assert!(default_hostname(&"a".repeat(100)).len() <= 63);
    }
}
