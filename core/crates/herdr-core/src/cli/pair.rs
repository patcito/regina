//! `pair`: a QR code and `regina://pair` link a device (the phone app) scans
//! to reach this core's direct listeners. Stateless: the code is built from
//! what is already configured (the bound QUIC listener, `tcp_listen`, the
//! certificate's SHA-256 and `quic_auth_token`) and nothing is created or kept.
//! The code IS the token: it grants what the token grants until the token is
//! rotated in config.toml.

use super::*;
use regina_wire::pairing::Pairing;
use std::net::{IpAddr, SocketAddr};

#[derive(clap::Args)]
pub(super) struct PairArgs {
    /// The host or IP address the device should dial, instead of this
    /// machine's own addresses (repeat for more; best first).
    #[arg(long = "host", value_name = "HOST")]
    hosts: Vec<String>,
    /// Print the link only, no QR code.
    #[arg(long)]
    no_qr: bool,
    /// Dark modules on a light background (a terminal with a light theme).
    #[arg(long)]
    light: bool,
}

/// What a person must know before showing the code to a camera.
pub(super) const WARNING: &str = "This code holds the core's quic_auth_token: whoever has it (a photo of the QR \
code, the link in a chat or a log) can do anything on this machine that the token allows, until the token is \
changed. Treat it like a password. If it was seen, set a new quic_auth_token in config.toml, restart the core \
(rgn server restart) and pair again.";

/// Where a candidate address sits in the order a phone should try: the
/// tailnet first (it reaches from anywhere), then the LAN, then the rest.
fn rank(ip: &IpAddr) -> u8 {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if o[0] == 100 && (64..128).contains(&o[1]) {
                0
            } else if v4.is_private() {
                1
            } else {
                3
            }
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            if s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0 {
                0
            } else if s[0] & 0xfe00 == 0xfc00 {
                2
            } else {
                4
            }
        }
    }
}

fn usable(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified(),
        IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unspecified() && v6.segments()[0] & 0xffc0 != 0xfe80,
    }
}

/// This machine's addresses a device on its networks could dial.
#[cfg(unix)]
fn local_ips() -> Vec<IpAddr> {
    let mut out = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list` with a linked list we only read and then free.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return out;
    }
    let mut at = list;
    while !at.is_null() {
        // SAFETY: `at` is a node of the list getifaddrs returned, not yet freed.
        let ifa = unsafe { &*at };
        if !ifa.ifa_addr.is_null() && ifa.ifa_flags & (libc::IFF_UP as libc::c_uint) != 0 {
            // SAFETY: ifa_addr points at a sockaddr whose family says its real type.
            let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
            if family == libc::AF_INET {
                // SAFETY: an AF_INET address is a sockaddr_in.
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                out.push(IpAddr::from(u32::from_be(sin.sin_addr.s_addr).to_be_bytes()));
            } else if family == libc::AF_INET6 {
                // SAFETY: an AF_INET6 address is a sockaddr_in6.
                let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                out.push(IpAddr::from(sin6.sin6_addr.s6_addr));
            }
        }
        at = ifa.ifa_next;
    }
    // SAFETY: the list came from getifaddrs and is freed once.
    unsafe { libc::freeifaddrs(list) };
    out
}

/// The address outgoing traffic would leave from (no packet is sent).
#[cfg(not(unix))]
fn local_ips() -> Vec<IpAddr> {
    ["198.51.100.1:9", "[2001:db8::1]:9"]
        .iter()
        .filter_map(|probe| {
            let any = if probe.starts_with('[') { "[::]:0" } else { "0.0.0.0:0" };
            let s = std::net::UdpSocket::bind(any).ok()?;
            s.connect(probe).ok()?;
            s.local_addr().ok().map(|a| a.ip())
        })
        .collect()
}

fn join(host: &str, port: u16) -> String {
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => format!("[{v6}]:{port}"),
        Ok(ip) => format!("{ip}:{port}"),
        // A name, or a host:port given whole.
        Err(_) if host.rsplit_once(':').is_some_and(|(h, p)| !h.contains(':') && p.parse::<u16>().is_ok()) => {
            host.to_string()
        }
        Err(_) => format!("{host}:{port}"),
    }
}

/// The addresses to put in the code for one bound listener.
fn candidates(bound: Option<&str>, hosts: &[String], ips: &[IpAddr]) -> Vec<String> {
    let Some(bound) = bound.and_then(|b| b.parse::<SocketAddr>().ok()) else { return Vec::new() };
    if !hosts.is_empty() {
        return hosts.iter().map(|h| join(h, bound.port())).collect();
    }
    if !bound.ip().is_unspecified() {
        return vec![bound.to_string()];
    }
    let mut ips: Vec<IpAddr> =
        ips.iter().copied().filter(usable).filter(|ip| bound.is_ipv6() || ip.is_ipv4()).collect();
    ips.sort_by_key(rank);
    ips.dedup();
    ips.into_iter().take(3).map(|ip| join(&ip.to_string(), bound.port())).collect()
}

fn qr(text: &str, light: bool) -> Option<String> {
    use qrcode::render::unicode::Dense1x2;
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::L).ok()?;
    let mut r = code.render::<Dense1x2>();
    r.quiet_zone(true);
    // A terminal's glyphs are its foreground: on a dark theme draw the light
    // modules, so the code reads dark-on-light as a camera expects.
    if !light {
        r.dark_color(Dense1x2::Light).light_color(Dense1x2::Dark);
    }
    Some(r.build())
}

pub(super) fn pair(
    args: PairArgs,
    paths: &Paths,
    call: impl Fn(&str, Value) -> Result<Value, RpcError>,
) -> Result<Out, RpcError> {
    let status = call("server.status", json!({}))?;
    let Some(pin) = status["quic_cert_sha256"].as_str() else {
        return Err(RpcError::new(
            "unavailable",
            "no direct listener is bound",
            "set quic_listen (and tcp_listen for networks that drop UDP) and quic_auth_token in config.toml, then rgn server restart",
        ));
    };
    let config = crate::config::load(&paths.config)?;
    let Some(token) = config.quic_auth_token.as_deref().filter(|t| !t.trim().is_empty()) else {
        return Err(RpcError::new(
            "unavailable",
            "no quic_auth_token: a pairing code carries it",
            "set quic_auth_token (at least 16 characters) in config.toml, then rgn server restart",
        ));
    };
    let token = crate::quic::cert::validate_auth_token(Some(token))
        .map_err(|e| RpcError::new("unavailable", e.to_string(), "fix quic_auth_token in config.toml"))?;
    let ips = local_ips();
    let quic = candidates(status["quic_addr"].as_str(), &args.hosts, &ips);
    let tcp = candidates(config.tcp_listen.as_deref(), &args.hosts, &ips);
    if quic.is_empty() && tcp.is_empty() {
        return Err(RpcError::new(
            "unavailable",
            "no address a device could dial",
            "give one with --host (this machine's name or IP on the device's network)",
        ));
    }
    let code = Pairing {
        version: regina_wire::pairing::VERSION,
        name: status["core"]["name"].as_str().unwrap_or_default().into(),
        core_id: status["core"]["id"].as_str().unwrap_or_default().into(),
        quic: quic.clone(),
        tcp: tcp.clone(),
        cert_pin: pin.into(),
        token: token.into(),
    };
    let uri = code.to_uri();
    // What this prints is what a device reads: refuse a code it would refuse.
    Pairing::parse(&uri)
        .map_err(|e| RpcError::new("invalid_params", format!("cannot make a pairing code: {e}"), ""))?;
    let mut human = String::new();
    if !args.no_qr
        && let Some(qr) = qr(&uri, args.light)
    {
        human.push_str(&qr);
        human.push('\n');
    }
    let loopback_only = quic.iter().chain(&tcp).all(|a| a.starts_with("127.") || a.starts_with("[::1]"));
    human.push_str(&format!(
        "Scan it in the Regina app (Pair via QR Code), or open this link on the device:\n{uri}\n\nThe device dials {}.\n\n{WARNING}",
        quic.iter()
            .map(|a| format!("{a} (QUIC)"))
            .chain(tcp.iter().map(|a| format!("{a} (TCP)")))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    if loopback_only {
        human.push_str(
            "\nThe listeners are bound to loopback only: a phone cannot reach them. Bind quic_listen to 0.0.0.0 or a tailnet address.",
        );
    }
    let json = json!({"uri": uri, "quic": quic, "tcp": tcp, "core": status["core"], "warning": WARNING});
    Ok(Out { json, human })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_put_the_tailnet_first_and_respect_a_bound_address() {
        let ips: Vec<IpAddr> =
            ["192.168.1.5", "127.0.0.1", "100.101.102.103", "fe80::1", "fd7a:115c:a1e0::7", "8.8.4.4"]
                .iter()
                .map(|s| s.parse().unwrap())
                .collect();
        assert_eq!(
            candidates(Some("0.0.0.0:4433"), &[], &ips),
            ["100.101.102.103:4433", "192.168.1.5:4433", "8.8.4.4:4433"]
        );
        assert_eq!(
            candidates(Some("[::]:4433"), &[], &ips),
            ["100.101.102.103:4433", "[fd7a:115c:a1e0::7]:4433", "192.168.1.5:4433"],
            "at most three, best first"
        );
        assert_eq!(candidates(Some("100.64.0.2:4433"), &[], &ips), ["100.64.0.2:4433"]);
        let hosts = vec!["box.tail.ts.net".to_string(), "fd00::2".to_string(), "box:9000".to_string()];
        assert_eq!(
            candidates(Some("0.0.0.0:4433"), &hosts, &ips),
            ["box.tail.ts.net:4433", "[fd00::2]:4433", "box:9000"]
        );
        assert!(candidates(None, &hosts, &ips).is_empty());
    }

    #[test]
    fn the_qr_code_holds_the_link() {
        let art = qr("regina://pair?v=1", false).unwrap();
        assert!(art.lines().count() > 10);
        assert!(art.contains('█') || art.contains('▀') || art.contains('▄'));
        assert_ne!(art, qr("regina://pair?v=1", true).unwrap(), "--light swaps the colors");
    }
}
