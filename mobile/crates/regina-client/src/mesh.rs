//! Optional userspace mesh routing (`MeshDialer`) for connecting to tailnet
//! hosts through an embedded Headscale (`tsnet`) client without OS-level VPN
//! privileges.

use std::any::Any;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

/// RAII guard for a loopback UDP or TCP relay opened by a [`MeshDialer`].
///
/// Dropping `MeshRelay` immediately tears down the underlying userspace relay.
pub struct MeshRelay {
    /// Loopback address (`127.0.0.1:<port>`) that local sockets connect to.
    pub local_addr: SocketAddr,
    _guard: Box<dyn Any + Send + Sync>,
}

impl fmt::Debug for MeshRelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MeshRelay")
            .field("local_addr", &self.local_addr)
            .finish()
    }
}

impl MeshRelay {
    /// Wraps `local_addr` together with an arbitrary RAII guard whose `Drop`
    /// implementation closes the relay (for example `regina_tsnet::RelayGuard`).
    pub fn new<G: Any + Send + Sync + 'static>(local_addr: SocketAddr, guard: G) -> Self {
        Self { local_addr, _guard: Box::new(guard) }
    }

    /// Wraps `local_addr` with a closure invoked exactly once on drop.
    pub fn with_drop<F: FnOnce() + Send + Sync + 'static>(local_addr: SocketAddr, on_drop: F) -> Self {
        struct DropCallback<F: FnOnce() + Send + Sync>(Option<F>);
        impl<F: FnOnce() + Send + Sync> Drop for DropCallback<F> {
            fn drop(&mut self) {
                if let Some(f) = self.0.take() {
                    f();
                }
            }
        }
        Self::new(local_addr, DropCallback(Some(on_drop)))
    }
}

/// Userspace mesh dialer seam (implemented by the app layer over `regina-tsnet`).
pub trait MeshDialer: Send + Sync {
    /// Returns `true` ONLY when the user is in `Embedded` network mode AND the
    /// embedded Headscale client is currently in the `Running` state.
    fn is_active(&self) -> bool;

    /// MagicDNS domain suffix of the active tailnet, if known (for example
    /// `"tail1234.ts.net"` or `"example.internal"`).
    fn tailnet_suffix(&self) -> Option<String> {
        None
    }

    /// Opens a loopback UDP relay to `remote_addr` (`host:port`) over the mesh.
    fn open_udp_relay(&self, remote_addr: &str, timeout: Duration) -> std::result::Result<MeshRelay, String>;

    /// Opens a loopback TCP relay to `remote_addr` (`host:port`) over the mesh.
    fn open_tcp_relay(&self, remote_addr: &str, timeout: Duration) -> std::result::Result<MeshRelay, String>;
}

/// Returns `true` if `ip` is in `100.64.0.0/10` (Tailscale / CGNAT range).
pub fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (b & 0b1100_0000) == 64
}

/// Returns `true` if `ip` is in `fd7a:115c:a1e0::/48` (Tailscale ULA range).
pub fn is_tailnet_ipv6(ip: Ipv6Addr) -> bool {
    let [s0, s1, s2, ..] = ip.segments();
    s0 == 0xfd7a && s1 == 0x115c && s2 == 0xa1e0
}

/// Returns `true` if `ip` is a Tailscale / Headscale tailnet IP literal.
pub fn is_tailnet_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_tailnet_ipv4(v4),
        IpAddr::V6(v6) => is_tailnet_ipv6(v6),
    }
}

/// Extracts the bare host or IP literal from `host`, `host:port`, `[ipv6]:port`, or `[ipv6]`.
pub fn extract_host(addr_str: &str) -> &str {
    let trimmed = addr_str.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &rest[..end];
        }
        return rest;
    }
    if trimmed.parse::<IpAddr>().is_ok() {
        return trimmed;
    }
    if let Some((host, port)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        return host;
    }
    trimmed
}

fn is_localhost_name(lower_host: &str) -> bool {
    lower_host == "localhost" || lower_host.ends_with(".localhost")
}

fn matches_suffix(lower_host: &str, suffix: &str) -> bool {
    let norm = suffix.trim().trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if norm.is_empty() {
        return false;
    }
    lower_host.len() > norm.len() + 1
        && lower_host.ends_with(&norm)
        && lower_host.as_bytes()[lower_host.len() - norm.len() - 1] == b'.'
}

/// Decides whether `addr_str` should be routed directly through the embedded
/// userspace mesh before attempting OS DNS / direct OS sockets.
///
/// - If `!mesh_active`: always `false` (System mode or unconfigured Embedded
///   mode transparently dials OS sockets directly).
/// - Tailnet IP literals (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`): `true`.
/// - Any other IP literal (loopback, LAN private, public): `false`.
/// - Hostnames ending with `.ts.net` or the active `tailnet_suffix`, or bare
///   single-label hostnames (other than `localhost`): `true`.
/// - Other FQDNs (e.g. `box.example.com`, `box.headscale.internal`): `false`
///   here; callers try OS DNS first and fall back via
///   [`should_fallback_to_mesh_on_dns_err`] if OS DNS fails.
pub fn should_use_mesh(
    addr_str: &str,
    parsed_ip: Option<IpAddr>,
    tailnet_suffix: Option<&str>,
    mesh_active: bool,
) -> bool {
    if !mesh_active {
        return false;
    }

    let bare = extract_host(addr_str);
    let ip = parsed_ip.or_else(|| bare.parse::<IpAddr>().ok());
    if let Some(ip) = ip {
        return is_tailnet_ip(ip);
    }

    let host = bare.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || is_localhost_name(&host) {
        return false;
    }

    if matches_suffix(&host, "ts.net") {
        return true;
    }
    if let Some(suffix) = tailnet_suffix
        && matches_suffix(&host, suffix)
    {
        return true;
    }

    // Bare single-label hostname (e.g. `devbox`): route through tsnet MagicDNS.
    !host.contains('.')
}

/// Returns `true` when an OS DNS failure for `addr_str` should fall back to
/// dialing `addr_str` through the active embedded mesh (for example custom
/// Headscale MagicDNS base domains like `box.headscale.internal`).
pub fn should_fallback_to_mesh_on_dns_err(addr_str: &str, mesh_active: bool) -> bool {
    if !mesh_active {
        return false;
    }
    let bare = extract_host(addr_str);
    if bare.is_empty() || bare.parse::<IpAddr>().is_ok() {
        return false;
    }
    let host = bare.trim_end_matches('.').to_ascii_lowercase();
    !host.is_empty() && !is_localhost_name(&host)
}

/// Parsed SSH target eligible for TCP relay routing through the embedded mesh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshMeshTarget {
    pub user: Option<String>,
    pub host: String,
    pub port: u16,
    /// Value for OpenSSH `-o HostKeyAlias=...` so `known_hosts` still verifies
    /// the real remote host rather than `127.0.0.1:<ephemeral>`.
    pub host_key_alias: String,
    /// `host:port` (bracketed for IPv6) passed to `MeshDialer::open_tcp_relay`.
    pub remote_addr: String,
}

/// Parses an SSH target (`alice@100.64.0.5`, `devbox.ts.net`,
/// `ssh://alice@100.64.0.5:2222`, etc.) and returns `Some(SshMeshTarget)` ONLY
/// when `mesh_active` is true and the host is explicitly a tailnet IP or
/// MagicDNS name (`.ts.net` or `.{tailnet_suffix}`).
///
/// Bare single-label aliases (like `rohan` from `~/.ssh/config`) intentionally
/// return `None` so local SSH config aliases are never hijacked.
pub fn parse_ssh_target_for_mesh(
    target: &str,
    tailnet_suffix: Option<&str>,
    mesh_active: bool,
) -> Option<SshMeshTarget> {
    if !mesh_active {
        return None;
    }
    let trimmed = target.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }

    let (user, host, port) = if let Some(rest) = trimmed.strip_prefix("ssh://") {
        // Reject paths/queries/fragments in ssh:// URI if present.
        let authority = rest.split('/').next()?;
        if authority.is_empty() || rest.contains('?') || rest.contains('#') {
            return None;
        }
        let (user, hostport) = match authority.rsplit_once('@') {
            Some((u, hp)) if !u.is_empty() => (Some(u.to_string()), hp),
            Some(_) => return None,
            None => (None, authority),
        };
        let (host, port) = split_ssh_host_port(hostport)?;
        (user, host, port.unwrap_or(22))
    } else {
        let (user, hostpart) = match trimmed.rsplit_once('@') {
            Some((u, h)) if !u.is_empty() => (Some(u.to_string()), h),
            Some(_) => return None,
            None => (None, trimmed),
        };
        let host = hostpart
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(hostpart);
        if host.is_empty() {
            return None;
        }
        (user, host.to_string(), 22)
    };

    // Only match explicit tailnet IP literals or explicit tailnet domains (not bare ssh aliases).
    let explicit_tailnet = if let Ok(ip) = host.parse::<IpAddr>() {
        is_tailnet_ip(ip)
    } else {
        let lower = host.trim_end_matches('.').to_ascii_lowercase();
        matches_suffix(&lower, "ts.net")
            || tailnet_suffix.is_some_and(|s| matches_suffix(&lower, s))
    };

    if !explicit_tailnet {
        return None;
    }

    let host_key_alias = if port == 22 {
        host.clone()
    } else {
        format!("[{host}]:{port}")
    };
    let remote_addr = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };

    Some(SshMeshTarget { user, host, port, host_key_alias, remote_addr })
}

fn split_ssh_host_port(hostport: &str) -> Option<(String, Option<u16>)> {
    if let Some(rest) = hostport.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        if after.is_empty() {
            return Some((host.to_string(), None));
        }
        let port_str = after.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok().filter(|p| *p > 0)?;
        return Some((host.to_string(), Some(port)));
    }
    if hostport.parse::<Ipv6Addr>().is_ok() {
        return Some((hostport.to_string(), None));
    }
    if let Some((host, port_str)) = hostport.rsplit_once(':')
        && !host.contains(':')
    {
        if host.is_empty() {
            return None;
        }
        let port = port_str.parse::<u16>().ok().filter(|p| *p > 0)?;
        return Some((host.to_string(), Some(port)));
    }
    if hostport.is_empty() {
        return None;
    }
    Some((hostport.to_string(), None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn inactive_mesh_always_dials_os_directly() {
        for addr in [
            "100.64.0.1:4433",
            "[fd7a:115c:a1e0::1]:4433",
            "devbox.tail1234.ts.net:4433",
            "devbox:4433",
            "box.example.internal:4433",
        ] {
            assert!(!should_use_mesh(addr, None, Some("example.internal"), false), "{addr}");
            assert!(!should_fallback_to_mesh_on_dns_err(addr, false), "{addr}");
        }
    }

    #[test]
    fn tailnet_ip_literals_route_through_active_mesh() {
        assert!(should_use_mesh("100.64.0.1:4433", None, None, true));
        assert!(should_use_mesh("100.127.255.254:4433", None, None, true));
        assert!(should_use_mesh("[fd7a:115c:a1e0::42]:4433", None, None, true));
        assert!(should_use_mesh(
            "myhost.example.com:4433",
            Some("100.64.0.9".parse().unwrap()),
            None,
            true
        ));
    }

    #[test]
    fn loopback_lan_and_public_ips_bypass_mesh() {
        for addr in [
            "127.0.0.1:4433",
            "[::1]:4433",
            "localhost:4433",
            "foo.localhost:4433",
            "10.0.0.5:4433",
            "172.16.0.5:4433",
            "192.168.1.50:4433",
            "[fc00::1]:4433",
            "[fd00::1]:4433",
            "[fe80::1]:4433",
            "8.8.8.8:4433",
            "100.63.255.255:4433",
            "100.128.0.1:4433",
            "[2001:db8::1]:4433",
        ] {
            assert!(!should_use_mesh(addr, None, Some("tail.internal"), true), "must bypass mesh: {addr}");
        }
    }

    #[test]
    fn magic_dns_and_bare_hostnames_route_through_active_mesh() {
        assert!(should_use_mesh("devbox.ts.net:4433", None, None, true));
        assert!(should_use_mesh("devbox.tail1234.ts.net:4433", None, None, true));
        assert!(should_use_mesh("devbox.tail1234.ts.net.:4433", None, None, true));
        assert!(should_use_mesh("devbox.headscale.internal:4433", None, Some("headscale.internal"), true));
        assert!(should_use_mesh("devbox.headscale.internal:4433", None, Some(".headscale.internal."), true));
        assert!(should_use_mesh("devbox:4433", None, None, true));

        // Unknown FQDN does not bypass OS DNS up-front, but DOES fall back if OS DNS fails.
        assert!(!should_use_mesh("box.custom.internal:4433", None, Some("other.internal"), true));
        assert!(should_fallback_to_mesh_on_dns_err("box.custom.internal:4433", true));
        assert!(!should_fallback_to_mesh_on_dns_err("192.168.1.10:4433", true));
        assert!(!should_fallback_to_mesh_on_dns_err("localhost:4433", true));
    }

    #[test]
    fn ssh_target_mesh_parsing_respects_explicit_tailnet_targets_only() {
        let t = parse_ssh_target_for_mesh("alice@100.64.0.5", None, true).unwrap();
        assert_eq!(t.user.as_deref(), Some("alice"));
        assert_eq!(t.host, "100.64.0.5");
        assert_eq!(t.port, 22);
        assert_eq!(t.host_key_alias, "100.64.0.5");
        assert_eq!(t.remote_addr, "100.64.0.5:22");

        let t6 = parse_ssh_target_for_mesh("bob@[fd7a:115c:a1e0::7]", None, true).unwrap();
        assert_eq!(t6.user.as_deref(), Some("bob"));
        assert_eq!(t6.host, "fd7a:115c:a1e0::7");
        assert_eq!(t6.remote_addr, "[fd7a:115c:a1e0::7]:22");

        let uri = parse_ssh_target_for_mesh("ssh://alice@devbox.tail.ts.net:2222", None, true).unwrap();
        assert_eq!(uri.user.as_deref(), Some("alice"));
        assert_eq!(uri.host, "devbox.tail.ts.net");
        assert_eq!(uri.port, 2222);
        assert_eq!(uri.host_key_alias, "[devbox.tail.ts.net]:2222");
        assert_eq!(uri.remote_addr, "devbox.tail.ts.net:2222");

        let custom = parse_ssh_target_for_mesh("devbox.myhs.lan", Some("myhs.lan"), true).unwrap();
        assert_eq!(custom.host, "devbox.myhs.lan");
        assert_eq!(custom.remote_addr, "devbox.myhs.lan:22");

        // Bare ssh config aliases and non-tailnet hosts must NOT be hijacked.
        assert!(parse_ssh_target_for_mesh("rohan", Some("myhs.lan"), true).is_none());
        assert!(parse_ssh_target_for_mesh("can@rohan", Some("myhs.lan"), true).is_none());
        assert!(parse_ssh_target_for_mesh("192.168.1.5", None, true).is_none());
        assert!(parse_ssh_target_for_mesh("alice@100.64.0.5", None, false).is_none());
        assert!(parse_ssh_target_for_mesh("-oProxyCommand=sh", None, true).is_none());
    }

    #[test]
    fn mesh_relay_drop_runs_cleanup_once() {
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&dropped);
        let addr: SocketAddr = "127.0.0.1:45555".parse().unwrap();
        {
            let relay = MeshRelay::with_drop(addr, move || {
                flag.store(true, Ordering::SeqCst);
            });
            assert_eq!(relay.local_addr, addr);
            assert!(!dropped.load(Ordering::SeqCst));
        }
        assert!(dropped.load(Ordering::SeqCst));
    }
}
