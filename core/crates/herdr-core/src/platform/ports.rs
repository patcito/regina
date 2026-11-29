//! The sockets processes listen on: Linux reads /proc, macOS asks `lsof`,
//! Windows does not say which processes a terminal has, so it is unsupported.

use crate::ports::Socket;

/// Every listening TCP socket (with `udp`, also every bound, unconnected UDP
/// socket) the processes `pids` hold, with the pid holding it.
#[cfg(target_os = "linux")]
pub fn listening(pids: &[i32], udp: bool) -> Result<Vec<(i32, Socket)>, String> {
    use std::collections::HashMap;
    // One table per network namespace: a container's sockets are not ours.
    let mut tables: HashMap<String, HashMap<u64, Socket>> = HashMap::new();
    let mut out = Vec::new();
    for &pid in pids {
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        let inodes: Vec<u64> =
            fds.flatten().filter_map(|e| socket_inode(std::fs::read_link(e.path()).ok()?.to_str()?)).collect();
        if inodes.is_empty() {
            continue;
        }
        let ns = std::fs::read_link(format!("/proc/{pid}/ns/net")).map(|p| p.display().to_string()).unwrap_or_default();
        let table = tables.entry(ns).or_insert_with(|| sockets_of(pid, udp));
        out.extend(inodes.iter().filter_map(|i| table.get(i)).map(|s| (pid, s.clone())));
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
fn socket_inode(link: &str) -> Option<u64> {
    link.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
}

#[cfg(target_os = "linux")]
fn sockets_of(pid: i32, udp: bool) -> std::collections::HashMap<u64, Socket> {
    let files: &[(&str, &'static str)] = if udp {
        &[("tcp", "tcp"), ("tcp6", "tcp"), ("udp", "udp"), ("udp6", "udp")]
    } else {
        &[("tcp", "tcp"), ("tcp6", "tcp")]
    };
    let read = |file: &str| std::fs::read_to_string(format!("/proc/{pid}/net/{file}")).unwrap_or_default();
    files.iter().flat_map(|(file, proto)| parse_net(&read(file), proto)).collect()
}

/// /proc/net/{tcp,udp}{,6}: (inode, socket) of listening TCP (state 0A) and
/// unconnected UDP (state 07) sockets.
#[cfg(target_os = "linux")]
fn parse_net(text: &str, proto: &'static str) -> Vec<(u64, Socket)> {
    let want = if proto == "tcp" { "0A" } else { "07" };
    let one = |line: &str| {
        let f: Vec<&str> = line.split_whitespace().collect();
        if *f.get(3)? != want {
            return None;
        }
        let (address, port) = f.get(1)?.split_once(':')?;
        let port = u16::from_str_radix(port, 16).ok().filter(|p| *p != 0)?;
        Some((f.get(9)?.parse().ok()?, Socket { proto: proto.into(), address: hex_address(address)?, port }))
    };
    text.lines().skip(1).filter_map(one).collect()
}

/// The kernel prints each 32-bit word of the address as it sits in memory.
#[cfg(target_os = "linux")]
fn hex_address(hex: &str) -> Option<String> {
    let words: Vec<[u8; 4]> = (0..hex.len() / 8)
        .map(|i| u32::from_str_radix(hex.get(i * 8..i * 8 + 8)?, 16).ok().map(u32::to_ne_bytes))
        .collect::<Option<_>>()?;
    match words.as_slice() {
        [a] if hex.len() == 8 => Some(std::net::Ipv4Addr::from(*a).to_string()),
        [a, b, c, d] if hex.len() == 32 => {
            let bytes: Vec<u8> = [a, b, c, d].into_iter().flatten().copied().collect();
            Some(std::net::Ipv6Addr::from(<[u8; 16]>::try_from(bytes).ok()?).to_string())
        }
        _ => None,
    }
}

#[cfg(target_os = "macos")]
pub fn listening(pids: &[i32], udp: bool) -> Result<Vec<(i32, Socket)>, String> {
    if pids.is_empty() {
        return Ok(Vec::new());
    }
    let list = pids.iter().map(i32::to_string).collect::<Vec<_>>().join(",");
    // `-s TCP:LISTEN` would hide UDP files, so a second look for them.
    let mut asks = vec![vec!["-iTCP", "-sTCP:LISTEN"]];
    if udp {
        asks.push(vec!["-iUDP"]);
    }
    let mut out = Vec::new();
    for ask in asks {
        let found = std::process::Command::new("/usr/sbin/lsof")
            .args(["-nP", "-w", "-a", "-p", &list])
            .args(ask)
            .arg("-FpPn")
            .output()
            .map_err(|e| format!("lsof: {e}"))?;
        // lsof exits 1 when it found nothing.
        out.extend(parse_lsof(&String::from_utf8_lossy(&found.stdout)));
    }
    Ok(out)
}

/// `lsof -F pPn` output: `p<pid>`, then per file `P<TCP|UDP>` and `n<address>:<port>`.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn parse_lsof(text: &str) -> Vec<(i32, Socket)> {
    let (mut pid, mut proto, mut out) = (0, String::new(), Vec::new());
    for line in text.lines() {
        let (field, value) = line.split_at(line.len().min(1));
        match field {
            "p" => pid = value.parse().unwrap_or(0),
            "P" => proto = value.to_ascii_lowercase(),
            "n" => {
                // A connected UDP socket names its peer after `->`: not listening.
                let Some((address, port)) = value.rsplit_once(':').filter(|_| !value.contains("->")) else { continue };
                let Ok(port) = port.parse::<u16>() else { continue };
                let address = address.trim_start_matches('[').trim_end_matches(']').to_string();
                if pid > 0 && port > 0 {
                    out.push((pid, Socket { proto: proto.clone(), address, port }));
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(windows)]
pub fn listening(_: &[i32], _: bool) -> Result<Vec<(i32, Socket)>, String> {
    Err("listing a terminal's ports is not supported on Windows yet: rgn cannot see its processes there".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn proc_net_lines_give_listening_sockets_only() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   \
                   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1\n   \
                   1: 0100007F:A2B4 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 4343 1\n";
        let got = parse_net(tcp, "tcp");
        assert_eq!(got.len(), 1, "an established connection is not listening");
        assert_eq!((got[0].0, got[0].1.address.as_str(), got[0].1.port), (4242, "127.0.0.1", 8080));
        let tcp6 = "header\n 0: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A 0 0 0 0 0 7 1\n";
        let got = parse_net(tcp6, "tcp");
        assert_eq!((got[0].0, got[0].1.address.as_str(), got[0].1.port), (7, "::1", 3000));
        let udp = "header\n 0: 00000000:14E9 00000000:0000 07 0 0 0 0 0 9 1\n";
        assert_eq!(parse_net(udp, "udp")[0].1, Socket { proto: "udp".into(), address: "0.0.0.0".into(), port: 5353 });
        assert_eq!(socket_inode("socket:[4242]"), Some(4242));
        assert_eq!(socket_inode("pipe:[4242]"), None);
    }

    #[test]
    fn lsof_fields_give_listening_sockets() {
        let text = "p41\nf5\nPTCP\nn*:8080\nf6\nPTCP\nn[::1]:3000\np42\nf3\nPUDP\nn127.0.0.1:53\nf4\nPUDP\nn10.0.0.2:5000->1.1.1.1:53\n";
        let got: Vec<(i32, String, String, u16)> =
            parse_lsof(text).into_iter().map(|(pid, s)| (pid, s.proto, s.address, s.port)).collect();
        assert_eq!(
            got,
            [
                (41, "tcp".into(), "*".into(), 8080),
                (41, "tcp".into(), "::1".into(), 3000),
                (42, "udp".into(), "127.0.0.1".into(), 53)
            ]
        );
    }
}
