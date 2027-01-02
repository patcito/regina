//! Cross-platform detection for an OS-level Tailscale / Headscale client.
//!
//! Used by the app to decide whether a system tailnet is already available,
//! surface a non-intrusive switch hint when the user is in default Embedded
//! mode with System Tailscale running, and show honest status in Settings.
//!
//! All probes are strictly bounded (<= 1.5s) and never panic.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use serde::{Deserialize, Serialize};

/// Snapshot of an OS-level (system) Tailscale / Headscale client.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct SystemTailscaleStatus {
    /// True when the OS Tailscale/Headscale client appears installed or active.
    pub detected: bool,
    /// True when an active tailnet IP or `BackendState == "Running"` is observed.
    pub running: bool,
    /// Active tailnet IPv4 address (`100.64.0.0/10`), if any.
    pub ipv4: Option<String>,
    /// Active tailnet IPv6 address (`fd7a:115c:a1e0::/48`), if any.
    pub ipv6: Option<String>,
    /// Node MagicDNS name (without trailing dot), if known.
    pub magic_dns_name: Option<String>,
    /// Control server URL reported by the client, if known.
    pub control_url: Option<String>,
    /// Tunnel network interface name (`tailscale0`, `utun3`, `tun0`, ...), if found.
    pub interface_name: Option<String>,
}

/// Returns `true` if `ip` is in the Tailscale / CGNAT range `100.64.0.0/10`.
pub fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (b & 0b1100_0000) == 64
}

/// Returns `true` if `ip` is in the Tailscale ULA range `fd7a:115c:a1e0::/48`.
pub fn is_tailnet_ipv6(ip: Ipv6Addr) -> bool {
    let [s0, s1, s2, ..] = ip.segments();
    s0 == 0xfd7a && s1 == 0x115c && s2 == 0xa1e0
}

/// Returns `true` if `ip` is a Tailscale / Headscale tailnet IPv4 or IPv6 address.
pub fn is_tailnet_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_tailnet_ipv4(v4),
        IpAddr::V6(v6) => is_tailnet_ipv6(v6),
    }
}

/// Extracts the bare host/IP part from `host`, `host:port`, `[ipv6]:port`, or `[ipv6]`.
fn strip_host_port(input: &str) -> &str {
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
    // Single colon => host:port; multiple colons => unbracketed IPv6 literal.
    if let Some((host, port)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        return host;
    }
    trimmed
}

/// Returns `true` if `host` (or `host:port`) looks like a tailnet IP literal or `.ts.net` name.
pub fn is_tailnet_host_hint(host: &str) -> bool {
    let bare = strip_host_port(host);
    if bare.is_empty() {
        return false;
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return is_tailnet_ip(ip);
    }
    let lower = bare.trim_end_matches('.').to_ascii_lowercase();
    lower.ends_with(".ts.net") && lower.len() > ".ts.net".len()
}

/// Returns `true` if `name` is a tunnel interface name that Tailscale uses on
/// Unix/mobile platforms (`tailscale*`, `utun*`, `tun*`), strictly rejecting
/// regular physical or virtual LAN/cellular interfaces (`eth0`, `wlan0`, `en0`, etc.).
pub fn is_tunnel_interface_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower.starts_with("tailscale") {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("utun") {
        return rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(rest) = lower.strip_prefix("tun") {
        return rest.is_empty()
            || rest.bytes().all(|b| b.is_ascii_digit())
            || rest.starts_with('-')
            || rest.starts_with('_');
    }
    false
}

/// Parses the JSON output of `tailscale status --json`.
///
/// Returns `None` if `json_str` is not valid Tailscale status JSON (i.e. not a
/// JSON object containing at least `BackendState`, `Self`, or `Version`).
pub fn parse_tailscale_status_json(json_str: &str) -> Option<SystemTailscaleStatus> {
    let root: serde_json::Value = serde_json::from_str(json_str).ok()?;
    let obj = root.as_object()?;
    if !obj.contains_key("BackendState") && !obj.contains_key("Self") && !obj.contains_key("Version") {
        return None;
    }

    let backend_state = obj.get("BackendState").and_then(|v| v.as_str());
    let self_obj = obj.get("Self").and_then(|v| v.as_object());

    let mut ipv4: Option<String> = None;
    let mut ipv6: Option<String> = None;
    if let Some(ips) = self_obj
        .and_then(|s| s.get("TailscaleIPs"))
        .and_then(|v| v.as_array())
    {
        for entry in ips {
            if let Some(raw) = entry.as_str()
                && let Ok(ip) = raw.trim().parse::<IpAddr>()
            {
                match ip {
                    IpAddr::V4(v4) if ipv4.is_none() && is_tailnet_ipv4(v4) => {
                        ipv4 = Some(v4.to_string());
                    }
                    IpAddr::V6(v6) if ipv6.is_none() && is_tailnet_ipv6(v6) => {
                        ipv6 = Some(v6.to_string());
                    }
                    _ => {}
                }
            }
        }
    }

    let self_dns = self_obj
        .and_then(|s| s.get("DNSName"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let magic_suffix = obj
        .get("CurrentTailnet")
        .and_then(|v| v.as_object())
        .and_then(|t| t.get("MagicDNSSuffix"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_start_matches('.').trim_end_matches('.'))
        .filter(|s| !s.is_empty());

    let self_hostname = self_obj
        .and_then(|s| s.get("HostName"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let magic_dns_name = self_dns.or_else(|| match (self_hostname, magic_suffix) {
        (Some(host), Some(suffix)) => Some(format!("{host}.{suffix}")),
        (None, Some(suffix)) => Some(suffix.to_string()),
        _ => None,
    });

    let control_url = obj
        .get("ControlURL")
        .and_then(|v| v.as_str())
        .or_else(|| {
            obj.get("CurrentTailnet")
                .and_then(|v| v.as_object())
                .and_then(|t| t.get("ControlURL"))
                .and_then(|v| v.as_str())
        })
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let running = match backend_state {
        Some(state) => state.eq_ignore_ascii_case("Running"),
        None => ipv4.is_some() || ipv6.is_some(),
    };

    Some(SystemTailscaleStatus {
        detected: true,
        running,
        ipv4,
        ipv6,
        magic_dns_name,
        control_url,
        interface_name: None,
    })
}

/// Parses Linux/Android `/proc/net/if_inet6` content for a tailnet IPv6 address
/// on a tunnel interface (`tun*` / `tailscale*` / `utun*`).
pub fn parse_proc_if_inet6(content: &str) -> Option<(String, Ipv6Addr)> {
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hex), Some(_idx), Some(_prefix), Some(_scope), Some(_flags), Some(ifname)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        if hex.len() != 32 || !is_tunnel_interface_name(ifname) {
            continue;
        }
        let mut octets = [0u8; 16];
        let mut ok = true;
        for (i, slot) in octets.iter_mut().enumerate() {
            match u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16) {
                Ok(byte) => *slot = byte,
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let ip = Ipv6Addr::from(octets);
        if is_tailnet_ipv6(ip) {
            return Some((ifname.to_string(), ip));
        }
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct InterfaceScan {
    interface_name: Option<String>,
    ipv4: Option<String>,
    ipv6: Option<String>,
}

impl InterfaceScan {
    fn found_any(&self) -> bool {
        self.ipv4.is_some() || self.ipv6.is_some()
    }
}

/// Pure helper that filters `(interface_name, ip)` pairs into an [`InterfaceScan`].
#[allow(dead_code)]
fn collect_tunnel_ips<'a>(entries: impl IntoIterator<Item = (&'a str, IpAddr)>) -> InterfaceScan {
    let mut out = InterfaceScan::default();
    for (name, ip) in entries {
        if !is_tunnel_interface_name(name) {
            continue;
        }
        match ip {
            IpAddr::V4(v4) if is_tailnet_ipv4(v4) => {
                if out.ipv4.is_none() {
                    out.ipv4 = Some(v4.to_string());
                }
                if out.interface_name.is_none() {
                    out.interface_name = Some(name.to_string());
                }
            }
            IpAddr::V6(v6) if is_tailnet_ipv6(v6) => {
                if out.ipv6.is_none() {
                    out.ipv6 = Some(v6.to_string());
                }
                if out.interface_name.is_none() {
                    out.interface_name = Some(name.to_string());
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(unix)]
fn scan_tunnel_interfaces() -> InterfaceScan {
    use std::ffi::CStr;

    let mut collected: Vec<(String, IpAddr)> = Vec::new();
    let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` writes a valid linked list head into `addrs` on return == 0.
    let rc = unsafe { libc::getifaddrs(&mut addrs) };
    if rc == 0 && !addrs.is_null() {
        let mut cur = addrs;
        while !cur.is_null() {
            // SAFETY: `cur` walks the non-null linked list allocated by `getifaddrs`.
            let ifa = unsafe { &*cur };
            cur = ifa.ifa_next;

            if ifa.ifa_name.is_null() || ifa.ifa_addr.is_null() {
                continue;
            }
            let is_up = (ifa.ifa_flags & (libc::IFF_UP as u32)) != 0;
            if !is_up {
                continue;
            }
            // SAFETY: `ifa_name` is a NUL-terminated C string owned by the `ifaddrs` list.
            let Ok(name) = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_str() else {
                continue;
            };
            if !is_tunnel_interface_name(name) {
                continue;
            }
            // SAFETY: `ifa_addr` is non-null; `sa_family` determines the concrete sockaddr layout.
            let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
            if family == libc::AF_INET {
                // SAFETY: `sa_family == AF_INET` guarantees `ifa_addr` points to `sockaddr_in`.
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if is_tailnet_ipv4(ip) {
                    collected.push((name.to_string(), IpAddr::V4(ip)));
                }
            } else if family == libc::AF_INET6 {
                // SAFETY: `sa_family == AF_INET6` guarantees `ifa_addr` points to `sockaddr_in6`.
                let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                if is_tailnet_ipv6(ip) {
                    collected.push((name.to_string(), IpAddr::V6(ip)));
                }
            }
        }
        // SAFETY: `addrs` was allocated by `getifaddrs` above.
        unsafe { libc::freeifaddrs(addrs) };
    }

    #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
    let mut scan = collect_tunnel_ips(collected.iter().map(|(n, ip)| (n.as_str(), *ip)));

    #[cfg(target_os = "android")]
    if scan.ipv6.is_none()
        && let Ok(content) = std::fs::read_to_string("/proc/net/if_inet6")
        && let Some((ifname, ip6)) = parse_proc_if_inet6(&content)
    {
        scan.ipv6 = Some(ip6.to_string());
        if scan.interface_name.is_none() {
            scan.interface_name = Some(ifname);
        }
    }

    scan
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod desktop_cli {
    use super::{SystemTailscaleStatus, parse_tailscale_status_json};
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// Strictly bounded CLI timeout (<= 1.5s).
    const CLI_TIMEOUT: Duration = Duration::from_millis(1200);
    const MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;

    pub(super) enum CliProbe {
        NotInstalled,
        InstalledNoStatus,
        Status(SystemTailscaleStatus),
    }

    fn candidate_binaries() -> &'static [&'static str] {
        #[cfg(target_os = "macos")]
        {
            &[
                "tailscale",
                "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            ]
        }
        #[cfg(target_os = "windows")]
        {
            &["tailscale", r"C:\Program Files\Tailscale\tailscale.exe"]
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            &["tailscale"]
        }
    }

    pub(super) fn probe_cli() -> CliProbe {
        let mut saw_installed = false;
        for bin in candidate_binaries() {
            match run_status_json(bin, CLI_TIMEOUT) {
                CliRun::NotFound => continue,
                CliRun::TimedOut | CliRun::NoValidJson => {
                    saw_installed = true;
                    break;
                }
                CliRun::Parsed(status) => return CliProbe::Status(status),
            }
        }
        if saw_installed {
            CliProbe::InstalledNoStatus
        } else {
            CliProbe::NotInstalled
        }
    }

    enum CliRun {
        NotFound,
        TimedOut,
        NoValidJson,
        Parsed(SystemTailscaleStatus),
    }

    fn run_status_json(bin: &str, timeout: Duration) -> CliRun {
        let mut cmd = Command::new(bin);
        cmd.args(["status", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return CliRun::NotFound,
            Err(_) => return CliRun::NoValidJson,
        };

        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return CliRun::NoValidJson;
        };

        // Drain stdout in a background thread so a large peer list cannot deadlock the pipe.
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut limited = stdout.take(MAX_STDOUT_BYTES as u64);
            let mut buf = Vec::new();
            let _ = limited.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });

        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(_status)) => break,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return CliRun::TimedOut;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return CliRun::NoValidJson;
                }
            }
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        let Ok(bytes) = rx.recv_timeout(remaining.max(Duration::from_millis(50))) else {
            return CliRun::TimedOut;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return CliRun::NoValidJson;
        };
        match parse_tailscale_status_json(text) {
            Some(status) => CliRun::Parsed(status),
            None => CliRun::NoValidJson,
        }
    }
}

/// Detects whether an OS-level Tailscale / Headscale client is installed and running.
///
/// Safe on all platforms, bounded to <= 1.5s, and never panics.
pub fn detect_system_tailscale() -> SystemTailscaleStatus {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let cli = desktop_cli::probe_cli();
        #[cfg(unix)]
        let scan = scan_tunnel_interfaces();
        #[cfg(not(unix))]
        let scan = InterfaceScan::default();

        match cli {
            desktop_cli::CliProbe::Status(mut status) => {
                if status.running {
                    if status.ipv4.is_none() {
                        status.ipv4 = scan.ipv4;
                    }
                    if status.ipv6.is_none() {
                        status.ipv6 = scan.ipv6;
                    }
                    status.interface_name = scan.interface_name;
                }
                status
            }
            desktop_cli::CliProbe::InstalledNoStatus => {
                if scan.found_any() {
                    SystemTailscaleStatus {
                        detected: true,
                        running: true,
                        ipv4: scan.ipv4,
                        ipv6: scan.ipv6,
                        magic_dns_name: None,
                        control_url: None,
                        interface_name: scan.interface_name,
                    }
                } else {
                    SystemTailscaleStatus {
                        detected: true,
                        running: false,
                        ..SystemTailscaleStatus::default()
                    }
                }
            }
            desktop_cli::CliProbe::NotInstalled => {
                if scan.found_any() {
                    SystemTailscaleStatus {
                        detected: true,
                        running: true,
                        ipv4: scan.ipv4,
                        ipv6: scan.ipv6,
                        magic_dns_name: None,
                        control_url: None,
                        interface_name: scan.interface_name,
                    }
                } else {
                    SystemTailscaleStatus::default()
                }
            }
        }
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        let scan = scan_tunnel_interfaces();
        if scan.found_any() {
            SystemTailscaleStatus {
                detected: true,
                running: true,
                ipv4: scan.ipv4,
                ipv6: scan.ipv6,
                magic_dns_name: None,
                control_url: None,
                interface_name: scan.interface_name,
            }
        } else {
            SystemTailscaleStatus::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailnet_ipv4_range_boundaries() {
        assert!(!is_tailnet_ipv4(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(is_tailnet_ipv4(Ipv4Addr::new(100, 64, 0, 0)));
        assert!(is_tailnet_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailnet_ipv4(Ipv4Addr::new(100, 100, 100, 100)));
        assert!(is_tailnet_ipv4(Ipv4Addr::new(100, 127, 255, 255)));
        assert!(!is_tailnet_ipv4(Ipv4Addr::new(100, 128, 0, 0)));
        assert!(!is_tailnet_ipv4(Ipv4Addr::new(10, 0, 0, 1)));
        assert!(!is_tailnet_ipv4(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(!is_tailnet_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_tailnet_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn tailnet_ipv6_range_boundaries() {
        assert!(is_tailnet_ipv6("fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(is_tailnet_ipv6("fd7a:115c:a1e0:ab12::42".parse().unwrap()));
        assert!(is_tailnet_ipv6("fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff".parse().unwrap()));
        assert!(!is_tailnet_ipv6("fd7a:115c:a1e1::1".parse().unwrap()));
        assert!(!is_tailnet_ipv6("fd00::1".parse().unwrap()));
        assert!(!is_tailnet_ipv6("fe80::1".parse().unwrap()));
        assert!(!is_tailnet_ipv6("::1".parse().unwrap()));
        assert!(!is_tailnet_ipv6("2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn tailnet_host_hint_classifies_ips_and_ts_net() {
        assert!(is_tailnet_host_hint("100.64.0.7"));
        assert!(is_tailnet_host_hint("100.100.0.5:4433"));
        assert!(is_tailnet_host_hint("fd7a:115c:a1e0::7"));
        assert!(is_tailnet_host_hint("[fd7a:115c:a1e0::7]:4433"));
        assert!(is_tailnet_host_hint("devbox.tail1234.ts.net"));
        assert!(is_tailnet_host_hint("devbox.tail1234.ts.net.:4433"));
        assert!(is_tailnet_host_hint("DEVBOX.TS.NET"));

        assert!(!is_tailnet_host_hint(""));
        assert!(!is_tailnet_host_hint("ts.net"));
        assert!(!is_tailnet_host_hint(".ts.net"));
        assert!(!is_tailnet_host_hint("192.168.1.5:4433"));
        assert!(!is_tailnet_host_hint("127.0.0.1:4433"));
        assert!(!is_tailnet_host_hint("[::1]:4433"));
        assert!(!is_tailnet_host_hint("example.com:4433"));
        assert!(!is_tailnet_host_hint("not-ts.net.example.com"));
    }

    #[test]
    fn tunnel_interface_name_strictly_rejects_physical_interfaces() {
        for ok in ["tailscale0", "tailscale1", "Tailscale", "utun0", "utun12", "tun0", "tun1", "tun_ts"] {
            assert!(is_tunnel_interface_name(ok), "expected tunnel interface: {ok}");
        }
        for reject in [
            "", "eth0", "en0", "en1", "wlan0", "wlp2s0", "lo", "lo0", "docker0", "br-1234",
            "veth0a1b", "rmnet_data0", "pdp_ip0", "wg0", "tunnelvision",
        ] {
            assert!(!is_tunnel_interface_name(reject), "must reject non-tunnel: {reject}");
        }
    }

    #[test]
    fn collect_tunnel_ips_ignores_cgnat_on_non_tunnel_interfaces() {
        let scan = collect_tunnel_ips([
            ("eth0", "100.64.10.20".parse().unwrap()),
            ("wlan0", "100.100.1.2".parse().unwrap()),
            ("en0", "fd7a:115c:a1e0::99".parse().unwrap()),
            ("lo", "127.0.0.1".parse().unwrap()),
        ]);
        assert!(!scan.found_any());
        assert_eq!(scan.interface_name, None);

        let scan = collect_tunnel_ips([
            ("eth0", "100.64.10.20".parse().unwrap()),
            ("utun4", "100.64.0.9".parse().unwrap()),
            ("utun4", "fd7a:115c:a1e0::9".parse().unwrap()),
        ]);
        assert!(scan.found_any());
        assert_eq!(scan.interface_name.as_deref(), Some("utun4"));
        assert_eq!(scan.ipv4.as_deref(), Some("100.64.0.9"));
        assert_eq!(scan.ipv6.as_deref(), Some("fd7a:115c:a1e0::9"));
    }

    #[test]
    fn parse_tailscale_status_json_running() {
        let raw = r#"{
            "Version": "1.80.0",
            "BackendState": "Running",
            "ControlURL": "https://hs.example.com/",
            "Self": {
                "HostName": "workstation",
                "DNSName": "workstation.tail1234.ts.net.",
                "TailscaleIPs": ["100.64.0.12", "fd7a:115c:a1e0::12"]
            },
            "CurrentTailnet": {
                "Name": "tail1234.ts.net",
                "MagicDNSSuffix": "tail1234.ts.net"
            }
        }"#;
        let st = parse_tailscale_status_json(raw).expect("valid status json");
        assert!(st.detected);
        assert!(st.running);
        assert_eq!(st.ipv4.as_deref(), Some("100.64.0.12"));
        assert_eq!(st.ipv6.as_deref(), Some("fd7a:115c:a1e0::12"));
        assert_eq!(st.magic_dns_name.as_deref(), Some("workstation.tail1234.ts.net"));
        assert_eq!(st.control_url.as_deref(), Some("https://hs.example.com"));
    }

    #[test]
    fn parse_tailscale_status_json_stopped_ignores_cached_ips_for_running() {
        let raw = r#"{
            "BackendState": "Stopped",
            "Self": {
                "HostName": "laptop",
                "DNSName": "",
                "TailscaleIPs": ["100.64.0.12"]
            },
            "CurrentTailnet": {
                "MagicDNSSuffix": "example.internal"
            }
        }"#;
        let st = parse_tailscale_status_json(raw).expect("valid stopped json");
        assert!(st.detected);
        assert!(!st.running, "Stopped daemon must not report running=true");
        assert_eq!(st.ipv4.as_deref(), Some("100.64.0.12"));
        assert_eq!(st.magic_dns_name.as_deref(), Some("laptop.example.internal"));
    }

    #[test]
    fn parse_tailscale_status_json_rejects_unrelated_or_malformed_json() {
        assert_eq!(parse_tailscale_status_json("not json"), None);
        assert_eq!(parse_tailscale_status_json("{}"), None);
        assert_eq!(parse_tailscale_status_json(r#"{"foo":"bar"}"#), None);
    }

    #[test]
    fn parse_proc_if_inet6_matches_only_tunnel_tailnet_v6() {
        let sample = "\
00000000000000000000000000000001 01 80 10 80       lo\n\
fd7a115ca1e000000000000000000099 02 30 00 80     eth0\n\
fe800000000000000000000000000001 03 40 20 80     tun0\n\
fd7a115ca1e000000000000000000007 03 30 00 80     tun0\n";
        let got = parse_proc_if_inet6(sample).expect("should match tun0 tailnet v6");
        assert_eq!(got.0, "tun0");
        assert_eq!(got.1, "fd7a:115c:a1e0::7".parse::<Ipv6Addr>().unwrap());
    }

    #[test]
    fn parse_proc_if_inet6_skips_blank_and_malformed_lines() {
        let sample = "\n\
   \n\
malformed line with too few columns\n\
zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz 03 30 00 80 tun0\n\
fd7a115ca1e00000000000000000000b 03 30 00 80     tun0\n";
        let got = parse_proc_if_inet6(sample).expect("should skip bad lines and match tun0");
        assert_eq!(got.0, "tun0");
        assert_eq!(got.1, "fd7a:115c:a1e0::b".parse::<Ipv6Addr>().unwrap());
    }

    #[test]
    fn detect_system_tailscale_completes_quickly_and_never_panics() {
        let start = std::time::Instant::now();
        let _status = detect_system_tailscale();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "detect_system_tailscale took too long: {:?}",
            start.elapsed()
        );
    }
}
