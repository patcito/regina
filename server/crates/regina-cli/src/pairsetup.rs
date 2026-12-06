//! `rgn pair` when no direct listener is bound (COMPAT R): it offers to set
//! one up. Only after an explicit yes (a y/N prompt on a terminal, or
//! `--setup` / `--yes` for scripts) it adds `quic_listen` (this computer's
//! Tailscale address, port 4433 or the next free one) and a new random
//! `quic_auth_token` to config.toml (mode 0600, every other line kept),
//! restarts the core (programs keep running) and waits for the listener;
//! `rgn pair` then prints the pairing link as usual. Without a terminal and
//! without `--setup` it stays the `unavailable` error, its hint saying where
//! config.toml is. `--dry-run` says what would change. A config.toml another
//! tool manages is never written: the hint gives the lines to add there.
//!
//! The new token is never printed: it reaches the screen only inside the
//! pairing link, where `rgn pair` has always put it.

use crate::Ctx;
use crate::args::Parsed;
use crate::listener::{self, Additions};
use regina_core::config::Config;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The port a new listener gets, or the next free one of `PORTS`.
pub const DEFAULT_PORT: u16 = 4433;
const PORTS: u16 = 10;

/// The token `--setup` writes: 32 random bytes from the OS, as hex.
const TOKEN_BYTES: usize = 32;

/// The comment above the keys `rgn pair --setup` adds.
const HEADER: &str = "Direct listener for the apps, added by rgn pair --setup.\nKeep this file private (mode 0600): quic_auth_token is a password.";

pub enum Outcome {
    /// The listener is bound: `server.status` after the restart.
    Bound(Value),
    /// `--dry-run`: said what would change, changed nothing.
    DryRun,
}

/// Whether `server.status` shows a bound QUIC listener.
pub fn bound(st: &Value) -> bool {
    st["quic_cert_sha256"].is_string() && st["quic_addr"].is_string()
}

/// "no direct listener is bound" (kind `unavailable`, exit 5), its hint
/// saying where config.toml is and what to set.
pub fn no_listener(path: &Path) -> RpcError {
    RpcError::unavailable("no direct listener is bound").hint(listener::no_listener_hint(path))
}

/// The same error with another hint (why the setup did not happen).
fn refuse(hint: impl Into<String>) -> RpcError {
    RpcError::unavailable("no direct listener is bound").hint(hint)
}

/// What the setup reads of this computer: its interfaces and free ports.
/// Tests replace it.
pub trait Net {
    /// (interface name, address); the name may be empty (Windows).
    fn interfaces(&self) -> Vec<(String, IpAddr)>;
    /// Whether a UDP socket can bind `addr` now.
    fn port_free(&self, addr: SocketAddr) -> bool;
}

pub struct RealNet;

impl Net for RealNet {
    fn interfaces(&self) -> Vec<(String, IpAddr)> {
        crate::pair::named_interfaces()
    }
    fn port_free(&self, addr: SocketAddr) -> bool {
        std::net::UdpSocket::bind(addr).is_ok()
    }
}

/// Questions for the person at the terminal. Tests replace it.
pub trait Ask {
    /// Yes to `text` (a y/N question).
    fn confirm(&mut self, text: &str) -> bool;
    /// One of `n` numbered choices (0-based), None to stop.
    fn pick(&mut self, text: &str, n: usize) -> Option<usize>;
}

/// The terminal: questions on stderr, answers from stdin.
struct Tty;

impl Tty {
    fn line(&mut self, prompt: &str) -> Option<String> {
        use std::io::Write;
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        let mut s = String::new();
        std::io::stdin().read_line(&mut s).ok()?;
        Some(s.trim().to_string())
    }
}

impl Ask for Tty {
    fn confirm(&mut self, text: &str) -> bool {
        self.line(text).is_some_and(|a| matches!(a.to_ascii_lowercase().as_str(), "y" | "yes"))
    }
    fn pick(&mut self, text: &str, n: usize) -> Option<usize> {
        let a = self.line(text)?;
        let i = a.parse::<usize>().ok()?;
        (1..=n).contains(&i).then(|| i - 1)
    }
}

/// A Tailscale (or Headscale) address: 100.64.0.0/10.
pub fn is_tailnet(ip: &IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
}

/// This computer's Tailscale addresses: those in 100.64.0.0/10 on an
/// interface named like Tailscale's (`tailscale0`), else on a tunnel that
/// may be Tailscale's (macOS names it `utunN`, Windows has no names here).
/// 100.64.0.0/10 is also carrier-grade NAT: an address in it on a physical
/// interface (`eth0`, `wlan0`, `en0`) is the ISP's network, never picked.
pub fn tailnet_addresses(net: &dyn Net) -> Vec<IpAddr> {
    let all: Vec<(String, IpAddr)> = net.interfaces().into_iter().filter(|(_, ip)| is_tailnet(ip)).collect();
    let named: Vec<IpAddr> = all.iter().filter(|(n, _)| n.to_ascii_lowercase().starts_with("tailscale")).map(|(_, ip)| *ip).collect();
    let mut out = if named.is_empty() { all.into_iter().filter(|(n, _)| n.is_empty() || n.starts_with("utun")).map(|(_, ip)| ip).collect() } else { named };
    out.sort();
    out.dedup();
    out
}

/// What the setup will do.
#[derive(Debug)]
pub struct Plan {
    pub path: PathBuf,
    /// The address the core will bind.
    pub listen: SocketAddr,
    /// What is added to config.toml (empty: it has both keys, a restart binds them).
    pub add: Additions,
    /// Something to say about the address (a wildcard or public bind).
    pub note: Option<String>,
}

impl Plan {
    /// What the setup will do, for the prompt and `--dry-run`: never the token.
    pub fn describe(&self) -> String {
        let mut s = String::from("No direct listener is bound, so there is nothing for a phone to pair with.\nrgn pair can set one up now. It will:\n");
        if self.add.is_empty() {
            s.push_str(&format!("  - keep {} as it is (it already sets quic_listen and quic_auth_token)\n", self.path.display()));
        } else {
            let private = if cfg!(windows) { "private to you in your user profile" } else { "mode 0600" };
            s.push_str(&format!("  - write to {} ({private}, every other line kept):\n", self.path.display()));
            if let Some(l) = &self.add.quic_listen {
                s.push_str(&format!("      quic_listen = \"{l}\"\n"));
            }
            if self.add.quic_auth_token.is_some() {
                s.push_str(&format!("      quic_auth_token = a new random {TOKEN_BYTES}-byte secret {}\n", listener::REDACTED));
            }
        }
        s.push_str("  - restart the core (rgn server restart): your programs keep running\n");
        s.push_str(&format!("  - bind UDP port {} on {} (QUIC) for the apps to dial\n", self.listen.port(), self.listen.ip()));
        if let Some(n) = &self.note {
            s.push_str(&format!("  Note: {n}\n"));
        }
        s
    }

    /// The same for `--dry-run --json`.
    pub fn json(&self) -> Value {
        let state = |added: bool| if added { "add" } else { "kept existing" };
        json!({
            "dry_run": true,
            "config": self.path.to_string_lossy(),
            "changes": {
                "quic_listen": if self.add.quic_listen.is_some() { json!(self.listen.to_string()) } else { json!(state(false)) },
                "quic_auth_token": if self.add.quic_auth_token.is_some() { json!(format!("new random secret {}", listener::REDACTED)) } else { json!(state(false)) },
            },
            "restart": true,
            "quic_addr": self.listen.to_string(),
            "note": self.note,
        })
    }

    /// The lines to add by hand (the token as a placeholder).
    pub fn manual_lines(&self) -> String {
        self.add.redacted_lines("<a random secret of at least 16 characters, e.g. from: openssl rand -hex 32>").join("; ")
    }
}

/// A free port on `ip`: `want` itself when given, else 4433 or the next free one.
fn port_on(net: &dyn Net, ip: IpAddr, want: Option<u16>) -> RpcResult<u16> {
    if let Some(p) = want {
        return if net.port_free(SocketAddr::new(ip, p)) {
            Ok(p)
        } else {
            Err(refuse(format!("UDP port {p} on {ip} is in use: pick another with --listen {}", SocketAddr::new(ip, DEFAULT_PORT + PORTS))))
        };
    }
    (DEFAULT_PORT..DEFAULT_PORT + PORTS)
        .find(|p| net.port_free(SocketAddr::new(ip, *p)))
        .ok_or_else(|| refuse(format!("UDP ports {DEFAULT_PORT}-{} on {ip} are all in use: name a free one with --listen {ip}:<port>", DEFAULT_PORT + PORTS - 1)))
}

/// `--listen IP:port` or `--listen IP` (the port picked).
fn parse_listen(v: &str) -> RpcResult<(IpAddr, Option<u16>)> {
    if let Ok(a) = v.parse::<SocketAddr>() {
        if a.port() == 0 {
            return Err(crate::args::usage(format!("--listen {v}: the port must not be 0")));
        }
        return Ok((a.ip(), Some(a.port())));
    }
    if let Ok(ip) = v.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
        return Ok((ip, None));
    }
    Err(crate::args::usage(format!("--listen {v}: give an IP address and a port (100.64.1.2:4433, [::1]:4433), not a host name")))
}

/// Works out the setup from the config (`cfg`, at `path`), `--listen` and
/// this computer. Never overwrites a value config.toml already has.
pub fn plan(cfg: &Config, path: &Path, listen: Option<&str>, net: &dyn Net, ask: Option<&mut dyn Ask>) -> RpcResult<Plan> {
    let mut add = Additions::default();
    match &cfg.quic_auth_token {
        Some(t) if listener::token_ok(t) => {}
        Some(_) => {
            return Err(refuse(format!(
                "the quic_auth_token in {} is shorter than {} characters, so the core does not bind: replace it with a random secret (openssl rand -hex 32), then rgn server restart (rgn pair --setup never overwrites a value)",
                path.display(),
                listener::MIN_TOKEN
            )));
        }
        None => add.quic_auth_token = Some(regina_core::store::random_hex(TOKEN_BYTES)),
    }
    let addr = match &cfg.quic_listen {
        Some(v) => {
            let Ok(a) = v.parse::<SocketAddr>() else {
                return Err(refuse(format!("quic_listen in {} is {v:?}, not an IP address and port: fix it, then rgn server restart", path.display())));
            };
            if let Some(l) = listen
                && parse_listen(l)? != (a.ip(), Some(a.port()))
            {
                return Err(crate::args::usage(format!(
                    "{} already sets quic_listen = \"{a}\": rgn pair --setup never overwrites it (edit the file to change it)",
                    path.display()
                )));
            }
            a
        }
        None => {
            let (ip, port) = match listen {
                Some(l) => parse_listen(l)?,
                None => {
                    let ips = tailnet_addresses(net);
                    let ip = match (ips.len(), ask) {
                        (0, _) => {
                            return Err(refuse(format!(
                                "no Tailscale address (100.64.0.0/10 on the tailscale interface) was found on this computer: start Tailscale, or name the address to bind with rgn pair --setup --listen <IP:port> (anything outside 100.64.0.0/10 must be named this way), or add quic_listen = \"<IP>:{DEFAULT_PORT}\" and quic_auth_token = \"<a random secret of at least 16 characters>\" to {} (if a managed setup such as agent-infra owns that file, add them there), then rgn server restart",
                                path.display()
                            )));
                        }
                        (1, _) => ips[0],
                        (n, Some(ask)) => {
                            let mut text = String::from("This computer has several Tailscale addresses:\n");
                            for (i, ip) in ips.iter().enumerate() {
                                text.push_str(&format!("  {}) {ip}\n", i + 1));
                            }
                            text.push_str(&format!("Which one should the core listen on? [1-{n}, anything else stops] "));
                            match ask.pick(&text, n) {
                                Some(i) => ips[i],
                                None => return Err(refuse(format!("nothing changed; name the address with rgn pair --setup --listen <IP:port> ({})", listener::no_listener_hint(path)))),
                            }
                        }
                        (_, None) => {
                            let list: Vec<String> = ips.iter().map(IpAddr::to_string).collect();
                            return Err(refuse(format!("this computer has several Tailscale addresses ({}): pick one with rgn pair --setup --listen <IP:port>", list.join(", "))));
                        }
                    };
                    (ip, None)
                }
            };
            let a = SocketAddr::new(ip, port_on(net, ip, port)?);
            add.quic_listen = Some(a.to_string());
            a
        }
    };
    let ip = addr.ip();
    let note = if ip.is_unspecified() {
        Some(format!("{ip} listens on every address of this computer, public ones included"))
    } else if !(ip.is_loopback() || is_tailnet(&ip) || matches!(ip, IpAddr::V4(v4) if v4.is_private())) {
        Some(format!("{ip} is not a Tailscale or private address: anyone who can reach it can try the token"))
    } else if ip.is_loopback() {
        Some("a loopback address: only this computer can dial it, a phone cannot".into())
    } else {
        None
    };
    Ok(Plan { path: path.to_path_buf(), listen: addr, add, note })
}

/// `rgn pair` found no listener: sets one up (after a yes), or says why not.
pub fn ensure(ctx: &mut Ctx, p: &Parsed) -> RpcResult<Outcome> {
    let path = ctx.paths()?.config;
    let setup = p.has("setup") || p.has("yes");
    let dry = p.has("dry-run");
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && !ctx.json;
    if !setup && !dry && !interactive {
        return Err(no_listener(&path));
    }
    if let Some(e) = &ctx.config_err {
        return Err(refuse(format!("{} (rgn pair --setup never writes into a config.toml that does not parse: fix it first)", e.message)));
    }
    let mut tty = Tty;
    let ask: Option<&mut dyn Ask> = if interactive && !setup { Some(&mut tty) } else { None };
    let plan = plan(&ctx.config, &path, p.value("listen"), &RealNet, ask)?;
    if !plan.add.is_empty()
        && let Some(why) = listener::managed(&path)
    {
        return Err(refuse(format!(
            "{} is not rgn's to write: {why}. A managed setup (e.g. agent-infra) may own it: add these lines there, then restart the core (rgn server restart): {}",
            path.display(),
            plan.manual_lines()
        )));
    }
    if dry {
        ctx.print(&plan.json(), |_| format!("{}(dry run: nothing was changed)", plan.describe()));
        return Ok(Outcome::DryRun);
    }
    if !setup {
        let mut tty = Tty;
        let q = format!("{}Set it up now? [y/N] ", plan.describe());
        if !tty.confirm(&q) {
            eprintln!("Nothing was changed.");
            return Err(no_listener(&path));
        }
    } else if let Some(n) = plan.note.as_ref().filter(|_| !ctx.json) {
        // No prompt showed it: a wildcard, public or loopback bind is said anyway.
        eprintln!("Note: {n}");
    }
    if !plan.add.is_empty() {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(refuse(format!("{}: {e}", path.display()))),
        };
        let Some(edited) = listener::add(&text, &plan.add, HEADER) else {
            return Err(refuse(format!(
                "the keys could not be added to {} without changing anything else: add these lines yourself, then rgn server restart: {}",
                path.display(),
                plan.manual_lines()
            )));
        };
        listener::write(&path, &edited).map_err(|e| refuse(format!("{}: {e}", path.display())))?;
    }
    ctx.config = Config::load(&path)?;
    // config.toml is written by now: a failed restart says so, and running
    // rgn pair --setup again only restarts (it adds nothing twice).
    restart(ctx).map_err(|e| {
        let h = format!("{} now sets the direct listener but the core did not restart: rgn server restart (or rgn pair --setup again) binds it", path.display());
        let hint = if e.hint.is_empty() { h } else { format!("{}; {h}", e.hint) };
        e.hint(hint)
    })?;
    let paths = ctx.paths()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let st = loop {
        let st = ctx.call("server.status", json!({}))?;
        if bound(&st) {
            break st;
        }
        if Instant::now() > deadline {
            return Err(refuse(format!(
                "{} sets quic_listen = \"{}\" and the core restarted, but it did not bind it: {} says why (look for quic_listen)",
                path.display(),
                plan.listen,
                paths.core_log().display()
            )));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !ctx.json {
        let what = if plan.add.is_empty() { "the core restarted".to_string() } else { format!("{} now sets quic_listen and a new quic_auth_token (not shown), and the core restarted", path.display()) };
        eprintln!("Direct listener set up on {}: {what}.\n", st["quic_addr"].as_str().unwrap_or("?"));
    }
    Ok(Outcome::Bound(st))
}

/// `rgn server restart`: a planned handover (programs keep running), then a
/// core on the new config.
fn restart(ctx: &mut Ctx) -> RpcResult<()> {
    let paths = ctx.paths()?;
    if let Some(mut c) = crate::autostart::connect_existing(&paths) {
        c.call("server.restart", json!({}))?;
        drop(c);
        if !crate::autostart::wait_gone(&paths, Duration::from_secs(30)) {
            return Err(crate::client::unavailable("the old core did not stop within 30 s"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeNet {
        ifaces: Vec<(&'static str, &'static str)>,
        busy: Vec<u16>,
    }

    impl Net for FakeNet {
        fn interfaces(&self) -> Vec<(String, IpAddr)> {
            self.ifaces.iter().map(|(n, ip)| (n.to_string(), ip.parse().unwrap())).collect()
        }
        fn port_free(&self, addr: SocketAddr) -> bool {
            !self.busy.contains(&addr.port())
        }
    }

    struct Answers {
        pick: Option<usize>,
        asked: Vec<String>,
    }

    impl Ask for Answers {
        fn confirm(&mut self, text: &str) -> bool {
            self.asked.push(text.into());
            false
        }
        fn pick(&mut self, text: &str, _n: usize) -> Option<usize> {
            self.asked.push(text.into());
            self.pick
        }
    }

    fn net(ifaces: Vec<(&'static str, &'static str)>) -> FakeNet {
        FakeNet { ifaces, busy: vec![] }
    }

    const PATH: &str = "/c/regina-core/config.toml";

    fn cfg(text: &str) -> Config {
        Config::parse(text, Path::new(PATH)).unwrap()
    }

    #[test]
    fn picks_the_tailscale_address_never_a_public_or_wildcard_one() {
        let n = net(vec![("lo", "127.0.0.1"), ("eth0", "203.0.113.7"), ("eth1", "192.168.1.4"), ("tailscale0", "100.101.2.3"), ("tailscale0", "fd7a:115c:a1e0::3")]);
        let p = plan(&cfg(""), Path::new(PATH), None, &n, None).unwrap();
        assert_eq!(p.listen, "100.101.2.3:4433".parse().unwrap());
        assert_eq!(p.add.quic_listen.as_deref(), Some("100.101.2.3:4433"));
        let tok = p.add.quic_auth_token.clone().unwrap();
        assert_eq!(tok.len(), 64, "32 random bytes as hex");
        assert!(listener::token_ok(&tok));
        assert_ne!(tok, plan(&cfg(""), Path::new(PATH), None, &n, None).unwrap().add.quic_auth_token.unwrap(), "random each time");
        assert!(!p.describe().contains(&tok) && !p.json().to_string().contains(&tok) && !p.manual_lines().contains(&tok), "never shown");
        assert!(p.note.is_none());
        // No Tailscale address: no fallback to another one.
        let e = plan(&cfg(""), Path::new(PATH), None, &net(vec![("eth0", "203.0.113.7"), ("eth1", "192.168.1.4")]), None).unwrap_err();
        assert_eq!((e.kind.as_str(), e.message.as_str()), ("unavailable", "no direct listener is bound"));
        assert!(e.hint.contains("no Tailscale address") && e.hint.contains("--listen") && e.hint.contains(PATH), "{}", e.hint);
    }

    #[test]
    fn prefers_the_tailscale_interface_and_asks_between_several() {
        let n = net(vec![("eth0", "100.64.9.9"), ("tailscale0", "100.100.1.1")]);
        assert_eq!(tailnet_addresses(&n), vec!["100.100.1.1".parse::<IpAddr>().unwrap()], "a carrier-grade NAT address on eth0 is not Tailscale's");
        // Carrier-grade NAT alone (no Tailscale running): nothing is picked.
        assert!(tailnet_addresses(&net(vec![("eth0", "100.64.9.9"), ("wlan0", "100.70.0.3"), ("en0", "100.80.0.4")])).is_empty());
        assert!(plan(&cfg(""), Path::new(PATH), None, &net(vec![("eth0", "100.64.9.9")]), None).unwrap_err().hint.contains("no Tailscale address"));
        assert_eq!(tailnet_addresses(&net(vec![("", "100.90.0.5")])).len(), 1, "Windows: no names, the range alone");
        // utunN (macOS) and Windows (no names): the range alone.
        assert_eq!(tailnet_addresses(&net(vec![("utun4", "100.80.0.2"), ("en0", "10.0.0.2")])).len(), 1);
        let two = net(vec![("tailscale0", "100.100.1.1"), ("tailscale1", "100.100.1.2")]);
        let e = plan(&cfg(""), Path::new(PATH), None, &two, None).unwrap_err();
        assert!(e.hint.contains("several Tailscale addresses") && e.hint.contains("100.100.1.2"), "{}", e.hint);
        let mut a = Answers { pick: Some(1), asked: vec![] };
        let p = plan(&cfg(""), Path::new(PATH), None, &two, Some(&mut a)).unwrap();
        assert_eq!(p.listen.to_string(), "100.100.1.2:4433");
        assert!(a.asked[0].contains("1) 100.100.1.1") && a.asked[0].contains("2) 100.100.1.2"));
        let mut a = Answers { pick: None, asked: vec![] };
        assert!(plan(&cfg(""), Path::new(PATH), None, &two, Some(&mut a)).is_err());
    }

    #[test]
    fn ports_default_to_4433_or_the_next_free_one() {
        let mut n = net(vec![("tailscale0", "100.100.1.1")]);
        n.busy = vec![4433, 4434];
        assert_eq!(plan(&cfg(""), Path::new(PATH), None, &n, None).unwrap().listen.port(), 4435);
        n.busy = (4433..4443).collect();
        assert!(plan(&cfg(""), Path::new(PATH), None, &n, None).unwrap_err().hint.contains("all in use"));
        // A port named with --listen is that port or an error.
        n.busy = vec![5000];
        assert!(plan(&cfg(""), Path::new(PATH), Some("127.0.0.1:5000"), &n, None).unwrap_err().hint.contains("in use"));
        assert_eq!(plan(&cfg(""), Path::new(PATH), Some("127.0.0.1"), &n, None).unwrap().listen.to_string(), "127.0.0.1:4433");
    }

    #[test]
    fn listen_must_be_named_for_anything_else_and_is_an_ip_literal() {
        let n = net(vec![]);
        let p = plan(&cfg(""), Path::new(PATH), Some("127.0.0.1:7000"), &n, None).unwrap();
        assert_eq!(p.add.quic_listen.as_deref(), Some("127.0.0.1:7000"));
        assert!(p.note.unwrap().contains("loopback"));
        let p = plan(&cfg(""), Path::new(PATH), Some("0.0.0.0:7000"), &n, None).unwrap();
        assert!(p.note.unwrap().contains("public ones included"));
        let p = plan(&cfg(""), Path::new(PATH), Some("203.0.113.7:7000"), &n, None).unwrap();
        assert!(p.note.unwrap().contains("not a Tailscale"));
        assert_eq!(plan(&cfg(""), Path::new(PATH), Some("box.ts.net:4433"), &n, None).unwrap_err().kind, "usage");
        assert_eq!(plan(&cfg(""), Path::new(PATH), Some("127.0.0.1:0"), &n, None).unwrap_err().kind, "usage");
    }

    #[test]
    fn values_the_config_has_are_kept_never_overwritten() {
        let n = net(vec![("tailscale0", "100.100.1.1")]);
        let p = plan(&cfg("quic_auth_token = \"existing-token-0123456789\"\n"), Path::new(PATH), None, &n, None).unwrap();
        assert_eq!(p.add.quic_auth_token, None, "kept");
        assert!(!p.describe().contains("existing-token") && !p.json().to_string().contains("existing-token"));
        assert_eq!(p.json()["changes"]["quic_auth_token"], "kept existing");
        let p = plan(&cfg("quic_listen = \"127.0.0.1:7001\"\n"), Path::new(PATH), None, &n, None).unwrap();
        assert_eq!(p.add.quic_listen, None);
        assert_eq!(p.listen.to_string(), "127.0.0.1:7001");
        let both = cfg("quic_listen = \"127.0.0.1:7001\"\nquic_auth_token = \"existing-token-0123456789\"\n");
        assert!(plan(&both, Path::new(PATH), None, &n, None).unwrap().add.is_empty(), "a restart is all it takes");
        // A short token is never replaced: the person fixes it.
        let e = plan(&cfg("quic_auth_token = \"short\"\n"), Path::new(PATH), None, &n, None).unwrap_err();
        assert!(e.hint.contains("shorter than 16") && !e.hint.contains("\"short\""), "{}", e.hint);
        assert_eq!(plan(&cfg("quic_listen = \"box:1\"\n"), Path::new(PATH), None, &n, None).unwrap_err().kind, "unavailable");
        assert_eq!(plan(&cfg("quic_listen = \"127.0.0.1:7001\"\n"), Path::new(PATH), Some("127.0.0.1:7002"), &n, None).unwrap_err().kind, "usage");
    }

    #[test]
    fn the_hint_says_where_the_file_is_and_what_to_set() {
        let e = no_listener(Path::new(PATH));
        assert_eq!((e.kind.as_str(), e.message.as_str()), ("unavailable", "no direct listener is bound"));
        for w in [PATH, "quic_listen", "quic_auth_token", "tcp_listen", "managed", "agent-infra", "rgn server restart", "rgn pair --setup"] {
            assert!(e.hint.contains(w), "{w}: {}", e.hint);
        }
    }
}
