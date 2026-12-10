//! `rgn pair [--host H]... [--no-qr] [--light] [--setup|--yes] [--listen A]
//! [--dry-run]`: the link (and QR code) an app scans to dial this core
//! directly (COMPAT R). With no listener bound it offers to set one up
//! (`pairsetup`).

use crate::Ctx;
use crate::args::{self, Kind::*};
use crate::terminal::no_extra;
use regina_proto::pair::Pairing;
use regina_proto::{RpcError, RpcResult};
use serde_json::json;
use std::net::{IpAddr, SocketAddr};

pub const WARNING: &str = "This code holds the core's quic_auth_token: whoever has it (a photo of the QR code, the link in a chat or a log) can do anything on this machine that the token allows, until the token is changed. Treat it like a password. If it was seen, set a new quic_auth_token in config.toml, restart the core (rgn server restart) and pair again.";

/// Lower is better: tailnet, private v4, ULA, other v4, other v6.
pub fn rank(ip: &IpAddr) -> Option<u8> {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || v4.is_multicast() {
                return None;
            }
            let o = v4.octets();
            if o[0] == 100 && (64..128).contains(&o[1]) {
                Some(0)
            } else if v4.is_private() {
                Some(1)
            } else {
                Some(3)
            }
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || (s[0] & 0xffc0) == 0xfe80 {
                return None;
            }
            if s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0 {
                Some(0)
            } else if (s[0] & 0xfe00) == 0xfc00 {
                Some(2)
            } else {
                Some(4)
            }
        }
    }
}

fn fmt(ip: &IpAddr, port: u16) -> String {
    SocketAddr::new(*ip, port).to_string()
}

/// Where a device should dial a listener bound at `bound`.
pub fn candidates(bound: &str, hosts: &[String], ifaces: &[IpAddr]) -> Vec<String> {
    let Ok(addr) = bound.parse::<SocketAddr>() else { return Vec::new() };
    let port = addr.port();
    if !hosts.is_empty() {
        return hosts
            .iter()
            .map(|h| match h.parse::<IpAddr>() {
                Ok(ip) => fmt(&ip, port),
                Err(_) => format!("{}:{port}", h.trim_start_matches('[').trim_end_matches(']')),
            })
            .collect();
    }
    if !addr.ip().is_unspecified() {
        return vec![addr.to_string()];
    }
    let v4_only = addr.is_ipv4();
    let mut ranked: Vec<(u8, IpAddr)> = ifaces.iter().filter(|ip| !(v4_only && ip.is_ipv6())).filter_map(|ip| Some((rank(ip)?, *ip))).collect();
    ranked.sort_by_key(|(r, _)| *r);
    ranked.dedup_by_key(|(_, ip)| *ip);
    ranked.into_iter().take(3).map(|(_, ip)| fmt(&ip, port)).collect()
}

/// This computer's interface addresses.
fn interfaces() -> Vec<IpAddr> {
    named_interfaces().into_iter().map(|(_, ip)| ip).collect()
}

/// This computer's interface addresses with their interface's name (empty
/// on Windows, where the adapters are told apart by address only).
#[cfg(windows)]
pub fn named_interfaces() -> Vec<(String, IpAddr)> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH};
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut len = 16 * 1024u32;
    let mut buf: Vec<u64>;
    loop {
        buf = vec![0u64; (len as usize).div_ceil(8)];
        let r = unsafe { GetAdaptersAddresses(u32::from(AF_UNSPEC), flags, std::ptr::null(), buf.as_mut_ptr().cast(), &mut len) };
        if r == ERROR_SUCCESS {
            break;
        }
        if r != ERROR_BUFFER_OVERFLOW {
            return Vec::new();
        }
    }
    let mut out = Vec::new();
    let mut a = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !a.is_null() {
        let ad = unsafe { &*a };
        let mut u = ad.FirstUnicastAddress;
        while !u.is_null() {
            let sa = unsafe { (*u).Address.lpSockaddr };
            if !sa.is_null() {
                match unsafe { (*sa).sa_family } {
                    AF_INET => out.push((String::new(), IpAddr::from(unsafe { (*(sa as *const SOCKADDR_IN)).sin_addr.S_un.S_addr }.to_ne_bytes()))),
                    AF_INET6 => out.push((String::new(), IpAddr::from(unsafe { (*(sa as *const SOCKADDR_IN6)).sin6_addr.u.Byte }))),
                    _ => {}
                }
            }
            u = unsafe { (*u).Next };
        }
        a = ad.Next;
    }
    out
}

#[cfg(unix)]
pub fn named_interfaces() -> Vec<(String, IpAddr)> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return out;
    }
    let mut p = head;
    while !p.is_null() {
        let ifa = unsafe { &*p };
        if !ifa.ifa_addr.is_null() {
            let name = if ifa.ifa_name.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }.to_string_lossy().into_owned() };
            let fam = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
            if fam == libc::AF_INET {
                let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                out.push((name, IpAddr::from(u32::from_be(sa.sin_addr.s_addr).to_be_bytes())));
            } else if fam == libc::AF_INET6 {
                let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                out.push((name, IpAddr::from(sa.sin6_addr.s6_addr)));
            }
        }
        p = ifa.ifa_next;
    }
    unsafe { libc::freeifaddrs(head) };
    out
}

/// The QR code as dense half blocks (two modules per character row).
pub fn qr_text(text: &str, light: bool) -> Option<String> {
    let qr = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Low).ok()?;
    let n = qr.size();
    let dark = |x: i32, y: i32| -> bool {
        let on = x >= 0 && y >= 0 && x < n && y < n && qr.get_module(x, y);
        // Terminals are mostly dark: by default light modules are drawn.
        if light { on } else { !on }
    };
    let mut s = String::new();
    let mut y = -2;
    while y < n + 2 {
        for x in -2..n + 2 {
            s.push(match (dark(x, y), dark(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        s.push('\n');
        y += 2;
    }
    Some(s)
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(
        rest,
        &[
            ("host", None, Value),
            ("no-qr", None, Flag),
            ("light", None, Flag),
            ("setup", None, Flag),
            ("yes", Some('y'), Flag),
            ("listen", None, Value),
            ("dry-run", None, Flag),
        ],
        false,
    )?;
    no_extra(&p.pos, 0)?;
    let mut st = ctx.call("server.status", json!({}))?;
    if !crate::pairsetup::bound(&st) {
        match crate::pairsetup::ensure(ctx, &p)? {
            crate::pairsetup::Outcome::Bound(s) => st = s,
            crate::pairsetup::Outcome::DryRun => return Ok(0),
        }
    } else if p.has("dry-run") {
        let v = json!({"dry_run": true, "changes": {}, "restart": false, "quic_addr": st["quic_addr"]});
        ctx.print(&v, |v| format!("a direct listener is already bound at {}: nothing would change", v["quic_addr"].as_str().unwrap_or("?")));
        return Ok(0);
    }
    let (Some(pin), Some(qaddr)) = (st["quic_cert_sha256"].as_str(), st["quic_addr"].as_str()) else {
        return Err(crate::pairsetup::no_listener(&crate::listener::config_path()));
    };
    let token = ctx.config.quic_auth_token.clone().filter(|t| regina_proto::direct::token_ok(t)).ok_or_else(|| {
        RpcError::unavailable("config.toml has no usable quic_auth_token").hint(format!(
            "set quic_auth_token (at least 16 characters) in {} (if a managed setup such as agent-infra owns that file, set it there), then rgn server restart",
            crate::listener::config_path().display()
        ))
    })?;
    let hosts = p.all("host");
    let ifaces = if hosts.is_empty() { interfaces() } else { Vec::new() };
    let quic = candidates(qaddr, &hosts, &ifaces);
    let tcp = ctx.config.tcp_listen.as_deref().map(|t| candidates(t, &hosts, &ifaces)).unwrap_or_default();
    if quic.is_empty() && tcp.is_empty() {
        return Err(RpcError::unavailable("no address to put in the link").hint("name one with --host"));
    }
    let core = st["core"].clone();
    let link = Pairing {
        name: core["name"].as_str().unwrap_or("").to_string(),
        id: core["id"].as_str().unwrap_or("").to_string(),
        quic: quic.clone(),
        tcp: tcp.clone(),
        pin: pin.to_string(),
        token,
    }
    .link();
    let v = json!({"uri": link, "quic": quic, "tcp": tcp, "core": core, "warning": WARNING});
    if ctx.json {
        println!("{v}");
        return Ok(0);
    }
    if !p.has("no-qr")
        && let Some(q) = qr_text(&link, p.has("light"))
    {
        print!("{q}");
    }
    println!("{link}\n");
    for a in &quic {
        println!("  quic {a}");
    }
    for a in &tcp {
        println!("  tcp  {a}");
    }
    println!("\n{WARNING}");
    let loopback = quic.iter().chain(&tcp).all(|a| a.parse::<SocketAddr>().is_ok_and(|s| s.ip().is_loopback()));
    if loopback {
        println!("\nNote: these addresses are loopback only; a phone cannot reach them. Bind quic_listen to a reachable address or pass --host.");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking() {
        let ips: Vec<IpAddr> = ["127.0.0.1", "8.8.8.8", "192.168.1.5", "100.100.1.1", "fe80::1", "fd00::1", "2001:db8::1", "fd7a:115c:a1e0::5"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(candidates("0.0.0.0:9", &[], &ips), vec!["100.100.1.1:9", "192.168.1.5:9", "8.8.8.8:9"]);
        assert_eq!(candidates("[::]:9", &[], &ips), vec!["100.100.1.1:9", "[fd7a:115c:a1e0::5]:9", "192.168.1.5:9"]);
        assert_eq!(candidates("127.0.0.1:9", &[], &ips), vec!["127.0.0.1:9"]);
        assert_eq!(candidates("0.0.0.0:9", &["::1".into(), "box.ts.net".into()], &ips), vec!["[::1]:9", "box.ts.net:9"]);
        assert!(qr_text("regina://pair?v=1", false).is_some());
    }
}
