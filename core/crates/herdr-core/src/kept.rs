//! Lost kept terminals stay live without a holder until recovery starts.
use crate::config::ResumeRule;
use crate::holder_proto as proto;
use crate::runtime::{Core, now_ms};
use crate::terminals::{KEEP_RETRY_MS, Terminal};
use serde::Deserialize;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl Terminal {
    pub(crate) fn schedule_restart(&mut self, now: u64) {
        let stable = self.program_started_ms.is_some_and(|at| now.saturating_sub(at) >= 10_000);
        self.restart_delay_ms = if stable {
            KEEP_RETRY_MS
        } else {
            match self.restart_delay_ms {
                0 => KEEP_RETRY_MS,
                KEEP_RETRY_MS => 3000,
                3000 => 6000,
                6000 => 12_000,
                12_000 => 30_000,
                _ => 60_000,
            }
        };
        self.restart_after_ms = now + self.restart_delay_ms;
        self.program_started_ms = None;
    }
}

/// Under what the lost program left on screen, so it isn't taken for something still running.
const RESTORED: &[u8] = b"\x1b[0m\r\n\x1b[2m-- the program above ended; this is a new shell --\x1b[0m\r\n";
const RESUMING: &[u8] = b"\x1b[0m\r\n\x1b[2m-- the program above ended; starting it again --\x1b[0m\r\n";

#[derive(Deserialize)]
struct LaunchArgv {
    argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResumeDecision {
    AllowOsc,
    Deny,
    Command(Vec<String>),
}

fn rule_matches(rule: &ResumeRule, argv: &[String], cwd: &str) -> bool {
    let exe = argv.first().map(String::as_str);
    if let Some(program) = &rule.program {
        let Some(exe) = exe else { return false };
        let name = Path::new(exe).file_name().and_then(|s| s.to_str()).unwrap_or(exe);
        let matched = name == program
            || (cfg!(windows)
                && Path::new(exe)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|stem| stem.eq_ignore_ascii_case(program)));
        if !matched {
            return false;
        }
    }
    if let Some(path) = &rule.path {
        let Some(exe) = exe else { return false };
        if Path::new(exe) != Path::new(path) {
            return false;
        }
    }
    if let Some(prefix) = &rule.cwd_prefix
        && !Path::new(cwd).starts_with(Path::new(prefix))
    {
        return false;
    }
    if let Some(needle) = &rule.args_contains {
        let args = argv.get(1..).unwrap_or(&[]);
        if !args.iter().any(|arg| arg.contains(needle)) && !args.join(" ").contains(needle) {
            return false;
        }
    }
    true
}

fn evaluate_resume_rules(rules: &[ResumeRule], argv: &[String], cwd: &str, has_osc_resume: bool) -> ResumeDecision {
    for rule in rules {
        if !rule_matches(rule, argv, cwd) {
            continue;
        }
        if !rule.allow {
            return ResumeDecision::Deny;
        }
        if let Some(cmd) = &rule.command
            && cmd.first().is_some_and(|exe| !exe.is_empty())
        {
            return ResumeDecision::Command(cmd.clone());
        }
        return if has_osc_resume { ResumeDecision::AllowOsc } else { ResumeDecision::Deny };
    }
    if has_osc_resume { ResumeDecision::AllowOsc } else { ResumeDecision::Deny }
}

fn read_launch_argv(state: &Path, file: &str) -> Option<Vec<String>> {
    let bytes = std::fs::read(state.join(file)).ok()?;
    serde_json::from_slice::<LaunchArgv>(&bytes).ok().map(|l| l.argv)
}

struct RecoveryPlan {
    launch: Option<String>,
    argv: Vec<String>,
    cwd: String,
    term_argv: Vec<String>,
    resuming: bool,
}

fn plan_recovery(
    state: &Path,
    rules: &[ResumeRule],
    attempt: Option<(String, Vec<String>, String)>,
    fallback_argv: &[String],
    fallback_cwd: &str,
    shell: &[String],
) -> RecoveryPlan {
    match attempt {
        Some((file, helper_argv, osc_cwd)) => {
            let launch_argv = read_launch_argv(state, &file);
            let candidate = launch_argv.as_deref().unwrap_or(fallback_argv);
            match evaluate_resume_rules(rules, candidate, &osc_cwd, true) {
                ResumeDecision::AllowOsc => RecoveryPlan {
                    launch: Some(file),
                    argv: helper_argv,
                    cwd: osc_cwd,
                    term_argv: shell.to_vec(),
                    resuming: true,
                },
                ResumeDecision::Command(cmd) => {
                    crate::resume::remove_launch(state, Some(&file));
                    RecoveryPlan { launch: None, argv: cmd.clone(), cwd: osc_cwd, term_argv: cmd, resuming: true }
                }
                ResumeDecision::Deny => {
                    crate::resume::remove_launch(state, Some(&file));
                    RecoveryPlan {
                        launch: None,
                        argv: shell.to_vec(),
                        cwd: fallback_cwd.to_string(),
                        term_argv: shell.to_vec(),
                        resuming: false,
                    }
                }
            }
        }
        None => match evaluate_resume_rules(rules, fallback_argv, fallback_cwd, false) {
            ResumeDecision::Command(cmd) => RecoveryPlan {
                launch: None,
                argv: cmd.clone(),
                cwd: fallback_cwd.to_string(),
                term_argv: cmd,
                resuming: true,
            },
            ResumeDecision::AllowOsc | ResumeDecision::Deny => RecoveryPlan {
                launch: None,
                argv: shell.to_vec(),
                cwd: fallback_cwd.to_string(),
                term_argv: shell.to_vec(),
                resuming: false,
            },
        },
    }
}

fn candidate_argv(t: &Terminal) -> &[String] {
    t.foreground
        .as_ref()
        .map(|f| f.argv.as_slice())
        .filter(|a| !a.is_empty())
        .or_else(|| (!t.last_foreground_argv.is_empty()).then_some(t.last_foreground_argv.as_slice()))
        .unwrap_or(&t.argv)
}

impl Core {
    pub(crate) fn spawn_failed(&self, st: &mut crate::runtime::State, id: u32) {
        let t = st.reg.terminals.get_mut(&id).expect("failed spawn");
        if let Some(resume) = t.resume.take() {
            crate::resume::remove_launch(&self.paths.state, resume.launch.as_deref());
        }
        t.holder = None;
        t.pid = None;
        if st.killing.contains(&id) || !t.keep || t.reason.as_deref().is_none_or(|r| r == "spawn_pending") {
            let reason = t.reason.clone().filter(|r| r != "spawn_pending").unwrap_or_else(|| "holder_lost".into());
            self.record_finish(st, id, proto::Exit { code: None, signal: None }, &reason);
        } else {
            t.schedule_restart(now_ms());
        }
        self.save(st);
        self.changed.notify_waiters();
    }

    pub(crate) async fn recover_kept(self: Arc<Self>, startup: bool) {
        let pending = self.lock().reg.terminals.values().any(|t| t.is_live() && t.keep && t.holder.is_none());
        if !pending || crate::platform::host_shutdown_in_progress() {
            return;
        }
        if self.sweeps.load(Ordering::SeqCst) != 0 || self.lock().stopping || self.restart.load(Ordering::SeqCst) {
            return;
        }
        if let Err(e) = self.ensure_holder().await {
            let _ = writeln!(io::stderr(), "core: kept terminals waiting for a holder: {e}");
            return;
        }
        let (shell, restore_screen, resume_rules, login_records) = match crate::config::load(&self.paths.config)
            .and_then(|settings| {
                let restore = settings.restore_screen.unwrap_or(false);
                settings.shell().map(|shell| (shell, restore, settings.resume_rules, settings.login_records))
            }) {
            Ok(settings) => settings,
            Err(e) => {
                let _ = writeln!(io::stderr(), "core: kept terminals waiting for a shell: {}", e.message);
                return;
            }
        };
        let base_env = crate::platform::program_env().await;
        let mut st = self.lock();
        if st.stopping
            || self.restart.load(Ordering::SeqCst)
            || self.sweeps.load(Ordering::SeqCst) != 0
            || crate::platform::host_shutdown_in_progress()
        {
            return;
        }
        let ids: Vec<u32> = st
            .reg
            .terminals
            .values()
            .filter(|t| t.is_live() && t.keep && t.holder.is_none() && (startup || t.restart_after_ms <= now_ms()))
            .map(|t| t.id())
            .collect();
        for id in ids {
            let Some(holder) = st.current() else { break };
            let instance = holder.instance.clone();
            let t = st.reg.terminals.get_mut(&id).expect("pending");
            let env = crate::api::child_env(base_env.clone(), t.restart_env.clone());
            t.identity = crate::api::terminal_identity(&env);
            let cwd = t
                .last_cwd
                .as_ref()
                .filter(|p| Path::new(p).is_dir())
                .or_else(|| Path::new(&t.cwd).is_dir().then_some(&t.cwd))
                .cloned()
                .unwrap_or_else(|| {
                    env.get("HOME").or_else(|| env.get("USERPROFILE")).cloned().unwrap_or_else(|| "/".into())
                });
            let mut resume = crate::resume::Resume::new(&self.paths.state);
            let attempt = t
                .resume
                .take()
                .filter(|_| resume.is_some())
                .and_then(|old| old.prepare(&self.paths.state, id, &shell, &cwd));
            let candidate_argv = candidate_argv(t);
            let plan = plan_recovery(&self.paths.state, &resume_rules, attempt, candidate_argv, &cwd, &shell);
            let resuming = plan.resuming;
            let (env, scope) = crate::api::terminal_env(&self, id, &plan.cwd, env, resume.as_ref());
            if let Some(resume) = &mut resume {
                resume.rearmed = plan.launch.is_some();
                resume.launch = plan.launch;
            }
            t.resume = resume;
            t.scope = Some(scope);
            t.holder = Some(instance);
            t.argv = plan.term_argv;
            t.cwd = plan.cwd.clone();
            t.template = None;
            t.reported = false;
            t.title.clear();
            t.full_screen = false;
            t.win32_input = false;
            t.printed = 0;
            t.screen = "exact".into();
            t.submit = None;
            t.stop = None;
            t.paste_gap_ms = None;
            // A replacement shell is a new login from the same place.
            if let Some(old) = t.login.take() {
                let from = Some(old.host).filter(|h| !h.is_empty());
                t.login = crate::config::login(login_records.as_deref(), from).unwrap_or_default();
            }
            let login = t.login.as_ref().filter(|l| l.reason.is_none()).map(|l| l.host.clone());
            let spawn = proto::Spawn { argv: plan.argv, env, cwd: plan.cwd, cols: t.cols, rows: t.rows, login };
            let identity = t.identity.clone();
            if !restore_screen {
                let _ = std::fs::remove_file(self.snapshot_path(id));
            }
            // A retry after a failed spawn keeps the screen the first try built.
            let mut screen = st.screens.remove(&id).filter(|_| restore_screen).unwrap_or_else(|| {
                let mut screen = ghostty_vt::Terminal::new(spawn.cols, spawn.rows, self.history_bytes());
                if restore_screen && let Some(old) = self.take_saved_screen(id) {
                    screen.write(&old.replay());
                    screen.write(if resuming { RESUMING } else { RESTORED });
                    // ConPTY paints a new console from the top left: move what was there into history.
                    if cfg!(windows) {
                        screen.write(&b"\n".repeat(spawn.rows as usize));
                        screen.write(b"\x1b[H");
                    }
                }
                screen
            });
            screen.set_xtversion(&identity);
            st.screens.insert(id, screen);
            // Claim and queue the snapshot before sending: a slow holder never gets a second spawn.
            // If a crash leaves the spawn unrecorded, the next start kills it.
            self.save(&st);
            if let Some(link) = st.link(id) {
                link.send(&proto::json_frame(proto::SPAWN, id, &spawn));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminals::{NewTerminal, Registry};

    #[test]
    fn retries_back_off_forever_and_reset_only_after_a_stable_program() {
        let mut reg = Registry::default();
        let id = reg.create(NewTerminal { argv: vec!["sh".into()], keep: true, ..Default::default() }, 0).unwrap();
        let t = reg.terminals.get_mut(&id).unwrap();
        for delay in [1500, 3000, 6000, 12_000, 30_000, 60_000, 60_000] {
            t.schedule_restart(100_000);
            assert_eq!(t.restart_delay_ms, delay);
            assert_eq!(t.restart_after_ms, 100_000 + delay);
        }
        t.program_started_ms = Some(90_001);
        t.schedule_restart(100_000);
        assert_eq!(t.restart_delay_ms, 60_000, "a short-lived program does not reset retries");
        t.program_started_ms = Some(90_000);
        t.schedule_restart(100_000);
        assert_eq!(t.restart_delay_ms, 1500);
        t.schedule_restart(100_000);
        assert_eq!(t.restart_delay_ms, 3000);
        assert!(t.is_live());
    }

    #[test]
    fn resume_rules_match_allow_deny_cwd_args_path_and_fallback() {
        let rules = vec![
            ResumeRule {
                program: Some("claude".into()),
                cwd_prefix: Some("/home/u/work".into()),
                args_contains: Some("--model opus".into()),
                allow: true,
                command: Some(vec!["claude".into(), "--continue".into()]),
                ..Default::default()
            },
            ResumeRule { path: Some("/usr/local/bin/nvim".into()), allow: true, ..Default::default() },
            ResumeRule { program: Some("danger".into()), allow: false, ..Default::default() },
            ResumeRule { allow: false, ..Default::default() },
        ];

        // Empty ruleset preserves default fallback behavior.
        assert_eq!(evaluate_resume_rules(&[], &["nvim".into()], "/tmp", true), ResumeDecision::AllowOsc);
        assert_eq!(evaluate_resume_rules(&[], &["nvim".into()], "/tmp", false), ResumeDecision::Deny);

        // Matches program + cwd_prefix + args_contains -> opt-in restart command even without OSC 7577.
        assert_eq!(
            evaluate_resume_rules(
                &rules,
                &["/usr/bin/claude".into(), "--model".into(), "opus".into()],
                "/home/u/work/repo",
                false
            ),
            ResumeDecision::Command(vec!["claude".into(), "--continue".into()])
        );

        // Component-wise cwd_prefix must not match sibling `/home/u/workspace`.
        assert_eq!(
            evaluate_resume_rules(
                &rules,
                &["claude".into(), "--model".into(), "opus".into()],
                "/home/u/workspace",
                true
            ),
            ResumeDecision::Deny
        );

        // Exact path allow rule permits OSC 7577 resume, but rejects non-matching path via catch-all deny.
        assert_eq!(
            evaluate_resume_rules(&rules, &["/usr/local/bin/nvim".into()], "/tmp", true),
            ResumeDecision::AllowOsc
        );
        assert_eq!(evaluate_resume_rules(&rules, &["nvim".into()], "/tmp", true), ResumeDecision::Deny);

        // Explicit deny overrides OSC 7577.
        assert_eq!(evaluate_resume_rules(&rules, &["danger".into()], "/tmp", true), ResumeDecision::Deny);

        // plan_recovery cleans up unused OSC launch file on Deny and Command override.
        let dir = crate::test_tmp().join(format!("hc-kept-rules-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let launch_name = "resume-1-00000000000000000000000000000001.json";
        std::fs::write(dir.join(launch_name), br#"{"argv":["danger"],"cwd":"/tmp","shell":["sh"]}"#).unwrap();
        let denied = plan_recovery(
            &dir,
            &rules,
            Some((launch_name.into(), vec!["helper".into()], "/osc/cwd".into())),
            &["sh".into()],
            "/fallback/cwd",
            &["sh".into()],
        );
        assert_eq!(denied.launch, None);
        assert_eq!(denied.argv, vec!["sh"]);
        assert_eq!(denied.cwd, "/fallback/cwd");
        assert!(!denied.resuming);
        assert!(!dir.join(launch_name).exists());

        std::fs::write(
            dir.join(launch_name),
            br#"{"argv":["claude","--model","opus"],"cwd":"/home/u/work/app","shell":["sh"]}"#,
        )
        .unwrap();
        let overridden = plan_recovery(
            &dir,
            &rules,
            Some((launch_name.into(), vec!["helper".into()], "/home/u/work/app".into())),
            &["sh".into()],
            "/fallback/cwd",
            &["sh".into()],
        );
        assert_eq!(overridden.launch, None);
        assert_eq!(overridden.argv, vec!["claude", "--continue"]);
        assert_eq!(overridden.term_argv, vec!["claude", "--continue"]);
        assert_eq!(overridden.cwd, "/home/u/work/app");
        assert!(overridden.resuming);
        assert!(!dir.join(launch_name).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lost_kept_terminal_matches_non_osc_resume_rule_using_preserved_foreground_argv() {
        let mut reg = Registry::default();
        let id = reg
            .create(
                NewTerminal {
                    argv: vec!["bash".into()],
                    cwd: "/start".into(),
                    keep: true,
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        {
            let t = reg.terminals.get_mut(&id).unwrap();
            t.pid = Some(42);
            t.foreground = Some(crate::foreground::Foreground {
                pid: 77,
                name: "nvim".into(),
                argv: vec!["nvim".into(), "--clean".into(), "notes.md".into()],
                cwd: "/home/u/work".into(),
            });
        }
        reg.finish(id, None, None, "holder_lost", 500);
        let t = &reg.terminals[&id];
        assert!(t.foreground.is_none());
        assert_eq!(t.last_foreground_argv, vec!["nvim", "--clean", "notes.md"]);

        let rules = vec![
            ResumeRule {
                program: Some("nvim".into()),
                cwd_prefix: Some("/home/u/work".into()),
                args_contains: Some("--clean".into()),
                allow: true,
                command: Some(vec!["nvim".into(), "-S".into()]),
                ..Default::default()
            },
            ResumeRule { allow: false, ..Default::default() },
        ];
        let dir = crate::test_tmp().join(format!("hc-kept-fg-argv-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let plan = plan_recovery(
            &dir,
            &rules,
            None,
            candidate_argv(t),
            t.last_cwd.as_deref().unwrap_or(&t.cwd),
            &["bash".into()],
        );
        assert!(plan.resuming);
        assert_eq!(plan.argv, vec!["nvim", "-S"]);
        assert_eq!(plan.term_argv, vec!["nvim", "-S"]);
        assert_eq!(plan.cwd, "/home/u/work");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
