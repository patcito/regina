//! File paths in a terminal as links ([`crate::file_links`], docs/file-links.md): the data crate asks
//! whether the paths on a still screen exist where the terminal runs, this sends `terminal.paths` to
//! that terminal's host (a machine's terminal by its `machine/tN` address, which that core routes)
//! and keeps the answers until the data crate takes them. A core without the feature is never
//! called: its paths are answered "unknown" at once, and none of them becomes a link.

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
        let sent = if offered { self.backend_mut().rpc(&k.host, file_links::METHOD, file_links::params(&k.terminal, &paths)).map_err(|e| format!("{e:?}")) } else { Err(format!("this core has no {}", file_links::METHOD)) };
        match sent {
            Ok(token) => {
                self.file_links.calls.insert((k.host, token), (key.to_string(), paths));
            }
            Err(e) => self.file_links.answers.push(PathAnswer { key: key.to_string(), asked: paths, result: Err(e) }),
        }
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
        Some(file_links::Machine {
            // A machine the local core reaches itself is another computer: its paths are not this one's.
            local: !h.local_socket.is_empty() && !routed,
            routed,
            address: h.address.clone(),
            ssh_target: if h.ssh_via { String::new() } else { h.ssh_target.clone() },
            core_user,
            core_host,
        })
    }

    /// Whether an rpc answer is one of these calls; it is handled if so.
    pub(super) fn paths_answer(&mut self, host: &str, token: u64, result: &Result<String, String>) -> bool {
        let Some((key, asked)) = self.file_links.calls.remove(&(host.to_string(), token)) else { return false };
        let result = result.clone().and_then(|r| file_links::from_answer(&r));
        if let (Ok(a), Some(k)) = (&result, TerminalKey::decode(&key)) {
            self.file_links.cores.insert((host.to_string(), machine_of(&k.terminal)), (a.user.clone(), a.host.clone()));
        }
        self.file_links.answers.push(PathAnswer { key, asked, result });
        true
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

    #[test]
    fn a_core_without_the_call_is_never_asked() {
        let mut app = AppCore::default();
        app.mock.old_core = true;
        app.set_demo(true);
        app.tick(T0);
        app.tick(T0 + 1_000.0);
        app.paths_ask("demoair~2", vec!["README.md".into()]);
        let a = app.take_path_answers();
        assert_eq!(a.len(), 1);
        assert!(a[0].result.is_err());
        assert!(app.mock.paths_calls.is_empty());
    }
}
