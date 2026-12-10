//! File paths in a terminal as links ([`crate::file_links`], docs/file-links.md): the data crate asks
//! whether the paths on a still screen exist where the terminal runs, this sends `terminal.paths` to
//! that terminal's host (a machine's terminal by its `machine/tN` address, which that core routes)
//! and keeps the answers until the data crate takes them. A core without the feature (one older than
//! the app, not restarted since an update) is never called: its paths are answered at once without
//! the check ([`file_links::unverified`]), so they are links all the same; a terminal on this
//! computer is checked here, on its own disk.

use super::*;
use crate::file_links::{self, Answer};

/// What a host's core answered for one terminal's paths (`Err`: the call failed or is not offered).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathAnswer {
    /// The terminal's key (`host~terminal`).
    pub key: String,
    /// The paths asked, in order.
    pub asked: Vec<String>,
    pub result: Result<Answer, String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct FileLinks {
    /// The calls in flight: the terminal's key and what it asked.
    calls: BTreeMap<(HostId, u64), (String, Vec<String>)>,
    answers: Vec<PathAnswer>,
    /// The core user and host name of each host and each machine its core reaches (`machine/tN`: that
    /// machine's own), from its last answer (for the link).
    cores: BTreeMap<(HostId, String), (String, String)>,
}

impl AppCore {
    /// Asks the core of `key`'s host which of `paths` exist where the terminal runs. The answer is
    /// taken later with [`take_path_answers`](Self::take_path_answers).
    pub fn paths_ask(&mut self, key: &str, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        let Some(k) = TerminalKey::decode(key) else { return };
        let offered = self.backend().server_info(&k.host).is_some_and(|s| s.features.iter().any(|f| f == file_links::FEATURE));
        if !offered {
            let result = Ok(self.unverified_paths(key, &paths));
            self.file_links.answers.push(PathAnswer { key: key.to_string(), asked: paths, result });
            return;
        }
        match self.backend_mut().rpc(&k.host, file_links::METHOD, file_links::params(&k.terminal, &paths)).map_err(|e| format!("{e:?}")) {
            Ok(token) => {
                self.file_links.calls.insert((k.host, token), (key.to_string(), paths));
            }
            Err(e) => self.file_links.answers.push(PathAnswer { key: key.to_string(), asked: paths, result: Err(e) }),
        }
    }

    /// The answer for `paths` of `key`'s terminal when its core cannot check them (no `terminal.paths`):
    /// each placed by [`file_links::unverified`] against the terminal's folder and the core's home. A
    /// terminal on this computer is checked on this disk instead, as the core would have.
    fn unverified_paths(&self, key: &str, paths: &[String]) -> file_links::Answer {
        let Some(k) = TerminalKey::decode(key) else { return file_links::Answer::default() };
        let routed = k.terminal.contains('/');
        // A machine the core reaches itself has its own home, which the host's hello does not say.
        let home = if routed { String::new() } else { self.backend().server_info(&k.host).map(|s| s.home).unwrap_or_default() };
        let cwd = self.terminal(key).cwd;
        // The sidebar's folder may be shortened to `~` (the core's home).
        let cwd = match cwd.strip_prefix('~') {
            Some(rest) if home.starts_with('/') && (rest.is_empty() || rest.starts_with('/')) => format!("{}{rest}", home.trim_end_matches('/')),
            _ if cwd.starts_with('/') => cwd,
            _ => String::new(),
        };
        let mut a = file_links::unverified_answer(paths, &cwd, &home);
        if self.file_link_machine(key).is_some_and(|m| m.local) {
            for (_, found) in &mut a.entries {
                *found = found.take().and_then(|(abs, _)| std::fs::metadata(abs.trim_end_matches('/')).ok().map(|m| (abs, m.is_dir())));
            }
            a.checked = true;
        }
        a
    }

    /// The answers that arrived since the last call.
    pub fn take_path_answers(&mut self) -> Vec<PathAnswer> {
        std::mem::take(&mut self.file_links.answers)
    }

    /// Where `key`'s terminal runs, for a link to its files.
    pub fn file_link_machine(&self, key: &str) -> Option<file_links::Machine> {
        let k = TerminalKey::decode(key)?;
        let h = self.config(&k.host)?;
        let routed = k.terminal.contains('/');
        let (core_user, core_host) = self.file_links.cores.get(&(k.host.clone(), machine_of(&k.terminal))).cloned().unwrap_or_default();
        // The address the app dials: the paired one, else the TLS fallback's host (`host:port`, `[v6]:port`).
        let address = if h.address.trim().is_empty() { host_of(&h.tcp_address) } else { h.address.clone() };
        Some(file_links::Machine {
            // A machine the local core reaches itself is another computer: its paths are not this one's.
            local: !h.local_socket.is_empty() && !routed,
            routed,
            address,
            ssh_target: if h.ssh_via { String::new() } else { h.ssh_target.clone() },
            core_user,
            core_host,
            home: if routed { String::new() } else { self.backend().server_info(&k.host).map(|s| s.home).unwrap_or_default() },
            machine_name: machine_of(&k.terminal),
            local_user: file_links::local_login(),
        })
    }

    /// Whether an rpc answer is one of these calls; it is handled if so.
    pub(super) fn paths_answer(&mut self, host: &str, token: u64, result: &Result<String, String>) -> bool {
        let Some((key, asked)) = self.file_links.calls.remove(&(host.to_string(), token)) else { return false };
        let result = match result.clone().and_then(|r| file_links::from_answer(&r)) {
            // A core that listed the feature but does not know the call (a proxy in between, a downgrade
            // since the hello) is answered as an older core is.
            Err(e) if e.to_ascii_lowercase().contains("unknown method") || e.to_ascii_lowercase().contains("method not found") => Ok(self.unverified_paths(&key, &asked)),
            r => r,
        };
        if let (Ok(a @ file_links::Answer { checked: true, .. }), Some(k)) = (&result, TerminalKey::decode(&key)) {
            self.file_links.cores.insert((host.to_string(), machine_of(&k.terminal)), (a.user.clone(), a.host.clone()));
        }
        self.file_links.answers.push(PathAnswer { key, asked, result });
        true
    }
}

/// The host of a `host:port` (`[v6]:port`, or a bare host).
fn host_of(address: &str) -> String {
    let a = address.trim();
    if let Some(rest) = a.strip_prefix('[') {
        return rest.split(']').next().unwrap_or_default().to_string();
    }
    match a.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && p.bytes().all(|b| b.is_ascii_digit()) => h.to_string(),
        _ => a.to_string(),
    }
}

/// The machine part of a terminal id (`machine` of `machine/t3`, `""` for the host's own).
fn machine_of(terminal: &str) -> String {
    terminal.rsplit_once('/').map(|(m, _)| m.to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: f64 = 1_800_007_200_000.0;

    fn demo() -> AppCore {
        let mut app = AppCore::default();
        app.set_demo(true);
        app.tick(T0);
        app.tick(T0 + 1_000.0);
        app
    }

    fn answered(app: &mut AppCore) -> Vec<PathAnswer> {
        let mut t = T0 + 1_000.0;
        for _ in 0..6 {
            t += 100.0;
            app.tick(t);
            let a = app.take_path_answers();
            if !a.is_empty() {
                return a;
            }
        }
        Vec::new()
    }

    #[test]
    fn a_terminals_paths_are_asked_of_its_core_and_answered() {
        let mut app = demo();
        app.paths_ask("demoair~2", vec!["README.md".into(), "/home/dev/nope.txt".into(), "~/notes".into()]);
        let a = answered(&mut app);
        assert_eq!(a.len(), 1, "{a:?}");
        assert_eq!(a[0].key, "demoair~2");
        let r = a[0].result.clone().unwrap();
        assert_eq!(r.entries, vec![
            ("README.md".into(), Some(("/home/dev/code/marketing/README.md".into(), false))),
            ("/home/dev/nope.txt".into(), None),
            ("~/notes".into(), Some(("/home/dev/notes".into(), true))),
        ]);
        let m = app.file_link_machine("demoair~2").unwrap();
        assert_eq!((m.local, m.address.as_str(), m.core_user.as_str()), (false, "air.local", "dev"));
        assert_eq!(file_links::link(&Default::default(), &m, "/home/dev/code/marketing/README.md").unwrap(), "sftp://dev@air.local/home/dev/code/marketing/README.md");
    }

    /// A machine the host's core reaches itself (`machine/tN`) is named by its own answer, whatever the
    /// host's own terminals answered after it, and is never this computer.
    #[test]
    fn a_routed_machine_keeps_its_own_user_and_host() {
        let mut app = demo();
        app.file_links.calls.insert(("demoair".into(), 9001), ("demoair~m1/t3".into(), Vec::new()));
        app.file_links.calls.insert(("demoair".into(), 9002), ("demoair~2".into(), Vec::new()));
        assert!(app.paths_answer("demoair", 9001, &Ok(r#"{"user":"ops","host":"m1box","entries":[]}"#.into())));
        assert!(app.paths_answer("demoair", 9002, &Ok(r#"{"user":"dev","host":"air","entries":[]}"#.into())));
        let m = app.file_link_machine("demoair~m1/t3").unwrap();
        assert!(m.routed && !m.local, "{m:?}");
        assert_eq!((m.core_user.as_str(), m.core_host.as_str()), ("ops", "m1box"));
        let own = app.file_link_machine("demoair~2").unwrap();
        assert_eq!((own.core_user.as_str(), own.core_host.as_str()), ("dev", "air"));
        assert_eq!(file_links::link(&Default::default(), &m, "/srv/a").unwrap(), "sftp://ops@m1box/srv/a");
    }

    /// Pat's case: the app is new, the core where the terminal runs is older (no `terminal_paths` in its
    /// hello). It is never called, and its paths are links all the same, without the check: absolute and
    /// `~/` ones always, relative ones in the terminal's folder; the link names the user its home does.
    #[test]
    fn a_core_without_the_call_is_never_asked_and_its_paths_are_links_unchecked() {
        let mut app = AppCore::default();
        app.mock.old_core = true;
        app.set_demo(true);
        app.tick(T0);
        app.tick(T0 + 1_000.0);
        app.paths_ask("demoair~2", vec!["README.md".into(), "/home/dev/regina-viewport-shots/".into(), "~/notes/a.md".into(), "/nope/x.png".into()]);
        let a = app.take_path_answers();
        assert_eq!(a.len(), 1);
        let r = a[0].result.clone().unwrap();
        assert!(!r.checked);
        assert_eq!(r.entries, vec![
            ("README.md".into(), Some(("/home/dev/code/marketing/README.md".into(), false))),
            ("/home/dev/regina-viewport-shots/".into(), Some(("/home/dev/regina-viewport-shots/".into(), true))),
            ("~/notes/a.md".into(), Some(("/home/dev/notes/a.md".into(), false))),
            ("/nope/x.png".into(), Some(("/nope/x.png".into(), false))),
        ]);
        assert!(app.mock.paths_calls.is_empty(), "never asked");
        let m = app.file_link_machine("demoair~2").unwrap();
        assert_eq!((m.core_user.as_str(), m.home.as_str()), ("", "/home/dev"), "an unchecked answer is not the core's word");
        assert_eq!(file_links::link(&Default::default(), &m, "/home/dev/regina-viewport-shots/").unwrap(), "sftp://dev@air.local/home/dev/regina-viewport-shots/");
    }

    /// A core that listed the feature but answers "unknown method" is taken for an older one.
    #[test]
    fn an_unknown_method_answer_falls_back_too() {
        let mut app = demo();
        app.file_links.calls.insert(("demoair".into(), 9003), ("demoair~2".into(), vec!["/srv/x/".into()]));
        assert!(app.paths_answer("demoair", 9003, &Err("unknown method terminal.paths".into())));
        let a = app.take_path_answers();
        assert_eq!(a[0].result.clone().unwrap().entries, vec![("/srv/x/".into(), Some(("/srv/x/".into(), true)))]);
        // Any other failure is a failure (asked again later).
        app.file_links.calls.insert(("demoair".into(), 9004), ("demoair~2".into(), vec!["/srv/x/".into()]));
        assert!(app.paths_answer("demoair", 9004, &Err("connection lost".into())));
        assert!(app.take_path_answers()[0].result.is_err());
        assert_eq!(host_of("[2001:db8::1]:7443"), "2001:db8::1");
        assert_eq!(host_of("box.example:7443"), "box.example");
        assert_eq!(host_of("2001:db8::1"), "2001:db8::1");
    }
}
