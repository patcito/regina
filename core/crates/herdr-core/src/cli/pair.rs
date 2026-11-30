//! `pair`: a code (QR and `regina://pair` link) a device scans to pair with
//! this core's direct listeners, and the paired devices (`pair ls`, `pair rm`).

use super::*;
use regina_wire::pairing::{Credential, Pairing};
use std::net::{IpAddr, SocketAddr};

#[derive(Subcommand)]
pub(super) enum PairCmd {
    /// Paired devices.
    Ls,
    /// Forget a paired device: its token stops working and its open connections end.
    Rm {
        /// Its name, as `pair ls` shows it.
        name: String,
    },
}

#[derive(clap::Args)]
pub(super) struct PairNew {
    /// Minutes the code works (it also stops working once used).
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..=60))]
    minutes: u32,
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
    action: Option<PairCmd>,
    new: PairNew,
    call: impl Fn(&str, Value) -> Result<Value, RpcError>,
) -> Result<Out, RpcError> {
    Ok(match action {
        Some(PairCmd::Ls) => {
            let r = call("pair.list", json!({}))?;
            let now = crate::runtime::now_ms();
            let lines: Vec<String> = r["devices"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| {
                    let days = now.saturating_sub(d["created_ms"].as_u64().unwrap_or(now)) / 86_400_000;
                    let when = if days == 0 { "today".to_string() } else { format!("{days} days ago") };
                    format!("{}  paired {when}", d["name"].as_str().unwrap_or("?"))
                })
                .collect();
            let human = if lines.is_empty() { "no paired devices".into() } else { lines.join("\n") };
            Out { json: r, human }
        }
        Some(PairCmd::Rm { name }) => {
            let r = call("pair.revoke", json!({"name": name}))?;
            let human = format!("removed {}", r["name"].as_str().unwrap_or("?"));
            Out { json: r, human }
        }
        None => {
            let r = call("pair.begin", json!({"ttl_s": new.minutes * 60}))?;
            let ips = local_ips();
            let quic = candidates(r["quic_addr"].as_str(), &new.hosts, &ips);
            let tcp = candidates(r["tcp_addr"].as_str(), &new.hosts, &ips);
            if quic.is_empty() && tcp.is_empty() {
                return Err(RpcError::new(
                    "unavailable",
                    "no address a device could dial",
                    "give one with --host (this machine's name or IP on the device's network)",
                ));
            }
            let code = Pairing {
                version: regina_wire::pairing::VERSION,
                name: r["core"]["name"].as_str().unwrap_or_default().into(),
                core_id: r["core"]["id"].as_str().unwrap_or_default().into(),
                quic: quic.clone(),
                tcp: tcp.clone(),
                cert_pin: r["cert_sha256"].as_str().unwrap_or_default().into(),
                credential: Credential::Secret(r["secret"].as_str().unwrap_or_default().into()),
                expires_at: r["expires_ms"].as_u64().unwrap_or(0).div_ceil(1000),
            };
            let uri = code.to_uri();
            let mut human = String::new();
            if !new.no_qr
                && let Some(qr) = qr(&uri, new.light)
            {
                human.push_str(&qr);
                human.push('\n');
            }
            let loopback_only = quic.iter().chain(&tcp).all(|a| a.starts_with("127.") || a.starts_with("[::1]"));
            human.push_str(&format!(
                "Scan it in the Regina app (Pair via QR Code), or open this link on the device:\n{uri}\n\n\
                 Works once, for {} minute{}. The device dials {}.",
                new.minutes,
                if new.minutes == 1 { "" } else { "s" },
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
            let json = json!({"uri": uri, "expires_ms": r["expires_ms"], "quic": quic, "tcp": tcp, "core": r["core"]});
            Out { json, human }
        }
    })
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
