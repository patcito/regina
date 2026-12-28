//! Kept terminals (COMPAT T5): after a loss the record stays live and a
//! replacement shell (or a resumed program) starts on a back-off ladder.

use crate::api::terminal::{Launch, spawn_program};
use crate::config::ResumeRule;
use crate::core::Core;
use crate::term::Term;
use serde_json::{Map, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LADDER_MS: &[u64] = &[1500, 3000, 6000, 12_000, 30_000, 60_000];

fn rule_matches(r: &ResumeRule, argv: &[String], cwd: &str) -> bool {
    let prog = argv.first().map(String::as_str).unwrap_or("");
    let base = Path::new(prog).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    r.program.as_ref().is_none_or(|p| *p == base)
        && r.path.as_ref().is_none_or(|p| p == prog)
        && r.cwd_prefix.as_ref().is_none_or(|p| cwd.starts_with(p.as_str()))
        && r.args_contains.as_ref().is_none_or(|a| argv.iter().skip(1).any(|x| x.contains(a.as_str())))
}

/// What replaces a lost program: the shell, a configured command, or the
/// program's own (authenticated) resume record.
fn replacement(core: &Core, t: &Term) -> (Vec<String>, String) {
    let st = t.lock();
    let shell = core.config.shell_argv();
    let cwd = [st.rec.last_cwd.clone(), Some(st.rec.cwd.clone())]
        .into_iter()
        .flatten()
        .find(|c| Path::new(c).is_dir())
        .unwrap_or_else(|| {
            let h = crate::paths::home();
            if h.is_dir() { h.to_string_lossy().into_owned() } else { "/".into() }
        });
    // Kept in terminals.json, so a record from before a core restart or a
    // reboot still counts. Fall back to detected interactive agents (kimi,
    // opencode, antigravity/agy, dsh-tui/deesh) when no OSC 7577 record exists.
    let saved = st
        .rec
        .resume
        .as_ref()
        .and_then(crate::resume::Saved::command)
        .or_else(|| st.rec.detected_agent_resume());
    let lost_argv = saved.as_ref().map(|r| r.0.clone()).or_else(|| st.rec.last_foreground_argv.clone()).unwrap_or_default();
    let rule = core.config.resume_rules.iter().find(|r| rule_matches(r, &lost_argv, &cwd));
    let resumed = match (rule, &saved) {
        (Some(r), _) if r.allow == Some(false) => None,
        (Some(r), _) if r.command.is_some() => Some((r.command.clone().unwrap(), cwd.clone())),
        (Some(r), Some(cmd)) if r.allow != Some(false) => Some((cmd.0.clone(), if cmd.1.is_empty() { cwd.clone() } else { cmd.1.clone() })),
        (None, Some(cmd)) => Some((cmd.0.clone(), if cmd.1.is_empty() { cwd.clone() } else { cmd.1.clone() })),
        _ => None,
    };
    drop(st);
    // A folder gone since (a reboot clears /tmp): a shell, not a start that
    // fails on every step of the ladder.
    let Some((argv, rcwd)) = resumed.filter(|(_, c)| Path::new(c).is_dir()) else { return (shell, cwd) };
    // Run it through `__resume`, which ends in the shell.
    let file = core.paths.state.join(format!("resume-{}-{}.json", t.addr, crate::store::random_hex(16)));
    let body = serde_json::to_vec(&json!({"argv": argv, "cwd": rcwd, "shell": shell})).unwrap();
    if crate::store::write_atomic(&file, &body).is_err() {
        return (shell, cwd);
    }
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "regina-core".into());
    (vec![exe, "__resume".into(), file.to_string_lossy().into_owned()], rcwd)
}

/// Starts the replacement after the next step of the ladder.
pub fn schedule(core: &Arc<Core>, t: Arc<Term>) {
    let delay = {
        let mut st = t.lock();
        if st.replaced_at.is_some_and(|at| at.elapsed() >= Duration::from_secs(10)) {
            st.ladder = 0;
        }
        let d = LADDER_MS[st.ladder.min(LADDER_MS.len() - 1)];
        st.ladder += 1;
        st.rec.restart_delay_ms = d;
        st.rec.restart_after_ms = crate::store::now_ms() + d;
        d
    };
    let core = Arc::downgrade(core);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay)).await;
        let Some(core) = core.upgrade() else { return };
        replace_now(&core, &t).await;
    });
}

pub async fn replace_now(core: &Arc<Core>, t: &Arc<Term>) {
    {
        let st = t.lock();
        if core.stopping() || !st.rec.live() || !st.rec.keep || st.rec.pid.is_some() {
            return;
        }
    }
    let used = t.lock().rec.resume.as_ref().map(crate::resume::Saved::mark);
    let (argv, cwd) = replacement(core, t);
    let (cols, rows, restore) = {
        let mut st = t.lock();
        let restore = if core.config.restore_screen { st.screen.as_ref().map(|s| s.replay()) } else { None };
        let ident = st.rec.identity.clone();
        st.screen = Some(regina_vt::Screen::new(st.rec.cols, st.rec.rows, core.config.scrollback_bytes(), &ident));
        if let Some(old) = &restore {
            let sep = format!("\r\n\x1b[2m{}\x1b[0m\r\n", "─".repeat(usize::from(st.rec.cols.min(80))));
            if let Some(s) = st.screen.as_mut() {
                let _ = s.feed(old);
                let _ = s.feed(sep.as_bytes());
            }
        }
        (st.rec.cols, st.rec.rows, restore)
    };
    let _ = restore;
    let launch = Launch { argv, cwd, env: Map::new(), cols, rows, login: None };
    match spawn_program(core, t, launch).await {
        Ok(_) => {
            {
                let mut st = t.lock();
                st.rec.reason = None;
                st.rec.exit_code = None;
                st.rec.signal = None;
                st.lost = false;
                st.replaced_at = Some(Instant::now());
                // The resumed program may already have reported (its own
                // token): only the record just used goes.
                if let (Some(r), Some(used)) = (st.rec.resume.as_mut(), &used) {
                    r.used(used);
                }
            }
            t.emit("restarted", t.api());
            t.bump();
            core.dirty();
        }
        Err(e) => {
            crate::log(&format!("cannot start a new shell for {}: {}", t.addr, e.message));
            schedule(core, t.clone());
        }
    }
}
