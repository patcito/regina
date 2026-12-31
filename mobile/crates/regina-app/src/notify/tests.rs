use super::*;
use crate::model::{Activity, Notice};
use std::collections::HashMap;

fn term(id: &str, program: &str) -> Terminal {
    Terminal {
        id: id.into(),
        title: String::new(),
        custom_title: String::new(),
        cwd: "/home/me/code/regina".into(),
        program: program.into(),
        agent: String::new(),
        argv: vec![program.into()],
        status: Status::Running,
        status_kind: String::new(),
        status_message: String::new(),
        activity: Activity::default(),
        turn: 0,
        reported: true,
        state_word: "working".into(),
        last_activity_ms: 0.0,
        cols: 80,
        rows: 24,
        keep: false,
        has_resume: false,
    }
}

struct World {
    n: Notifier,
    terms: HashMap<String, Terminal>,
    now: f64,
    told: Vec<Told>,
}

impl World {
    fn new() -> World {
        let mut terms = HashMap::new();
        terms.insert("h~1".to_string(), term("1", "claude"));
        terms.insert("h~2".to_string(), term("2", "codex"));
        terms.insert("h~3".to_string(), term("3", "bash"));
        World { n: Notifier::default(), terms, now: 1_000_000.0, told: Vec::new() }
    }
    fn t(&mut self, k: &str) -> &mut Terminal {
        self.terms.get_mut(k).unwrap()
    }
    fn status(&mut self, k: &str, to: Status, word: &str) {
        let t = self.t(k);
        if t.status == Status::Running && to != Status::Running {
            t.turn += 1;
        }
        t.status = to;
        t.state_word = word.into();
        let t = t.clone();
        self.n.on_status(k, to, &t, self.now);
    }
    fn notice(&mut self, k: &str, f: impl FnOnce(&mut Notice)) {
        let t = self.t(k);
        let seq = t.activity.notice.as_ref().map_or(0, |n| n.seq) + 1;
        let mut n = Notice { seq, focus: true, source: "osc777".into(), ..Notice::default() };
        f(&mut n);
        t.activity.notice = Some(n);
        let t = t.clone();
        self.n.on_notice(k, &t, self.now);
    }
    /// Runs the clock `ms` forward in steps of `step`, collecting what is told.
    fn run(&mut self, ms: f64, step: f64) -> Vec<Told> {
        let end = self.now + ms;
        let mut out = Vec::new();
        while self.now < end {
            self.now += step;
            let terms = self.terms.clone();
            if let Some(t) = self.n.next(self.now, |k| {
                terms.get(k).map(|t| Subject { terminal: t.clone(), name: "regina".into(), cwd: "~/code/regina".into(), host: "studio".into() })
            }) {
                out.push(t);
            }
        }
        self.told.extend(out.clone());
        out
    }
}

#[test]
fn a_finish_waits_for_its_words_and_says_what_finished() {
    let mut w = World::new();
    w.t("h~1").activity.doing = "Fix README typo".into();
    w.status("h~1", Status::Done, "done");
    assert!(w.run(1000.0, 100.0).is_empty(), "it waits for the summary");
    // The hook's summary lands within the settle time.
    w.t("h~1").activity.summary = "Fixed the typo in README.md; tests pass.".into();
    let told = w.run(2000.0, 100.0);
    assert_eq!(told.len(), 1);
    let t = &told[0];
    assert_eq!((t.kind.as_str(), t.title.as_str(), t.body.as_str()), ("done", "regina finished: Fix README typo", "Fixed the typo in README.md; tests pass."));
    assert_eq!((t.agent.as_str(), t.agent_label.as_str()), ("claude@regina", "Claude Code in regina"));
    // Its hook's Stop notice afterwards is the same finish: nothing more.
    w.notice("h~1", |n| {
        n.kind = "done".into();
        n.source = "hook".into();
        n.body = "Fixed the typo".into();
    });
    w.status("h~1", Status::Done, "done");
    assert!(w.run(10_000.0, 500.0).is_empty());
    // Without any words it still names the place, never just the program.
    let mut w = World::new();
    w.status("h~2", Status::Done, "done");
    let t = &w.run(3000.0, 100.0)[0];
    assert_eq!((t.title.as_str(), t.body.as_str()), ("Codex in regina finished", "~/code/regina on studio"));
}

#[test]
fn the_classification_matrix() {
    // (what happens, the kind told or "" for none)
    type Case = (&'static str, Box<dyn Fn(&mut World)>, &'static str);
    let cases: Vec<Case> = vec![
        ("working to done", Box::new(|w| w.status("h~1", Status::Done, "done")), "done"),
        ("working to error", Box::new(|w| w.status("h~1", Status::Done, "error")), "error"),
        ("working to blocked", Box::new(|w| w.status("h~1", Status::Blocked, "blocked")), "waiting"),
        ("back to working", Box::new(|w| w.status("h~1", Status::Running, "working")), ""),
        ("idle", Box::new(|w| w.status("h~1", Status::Idle, "idle")), ""),
        ("a plain message", Box::new(|w| w.notice("h~3", |n| n.body = "Build 42 is out".into())), ""),
        ("a low urgency notice", Box::new(|w| w.notice("h~3", |n| { n.body = "fyi".into(); n.urgency = Some(0); n.kind = "error".into(); })), ""),
        ("a critical notice", Box::new(|w| w.notice("h~3", |n| { n.body = "Disk almost full".into(); n.urgency = Some(2); })), "urgent"),
        ("a long command", Box::new(|w| w.notice("h~3", |n| { n.kind = "command".into(); n.secs = Some(95); n.exit = Some(2); })), "command"),
        ("a progress error", Box::new(|w| w.notice("h~3", |n| { n.kind = "error".into(); n.source = "progress".into(); })), "error"),
        ("a hook's finish, no status", Box::new(|w| { w.t("h~3").reported = false; w.notice("h~3", |n| { n.kind = "done".into(); n.body = "ok".into(); }) }), "done"),
        ("a hook's finish, with status", Box::new(|w| w.notice("h~1", |n| { n.kind = "done".into(); n.body = "ok".into(); })), ""),
        ("a permission notice", Box::new(|w| w.notice("h~2", |n| { n.kind = "waiting".into(); n.body = "Claude needs your permission".into(); })), "waiting"),
        ("title, spinner and progress churn", Box::new(|w| {
            for i in 0..200 {
                w.t("h~1").title = format!("{} proj", ["⠋", "⠙", "⠹"][i % 3]);
                w.t("h~1").activity.progress = Some(crate::model::Progress { state: "set".into(), percent: Some((i % 100) as u8) });
                w.status("h~1", Status::Running, "working");
            }
        }), ""),
    ];
    for (what, act, want) in cases {
        let mut w = World::new();
        act(&mut w);
        let told = w.run(20_000.0, 250.0);
        let kinds: Vec<&str> = told.iter().map(|t| t.kind.as_str()).collect();
        if want.is_empty() {
            assert!(kinds.is_empty(), "{what}: told {kinds:?}");
        } else {
            assert_eq!(kinds, vec![want], "{what}");
        }
    }
    // Messages are off until turned on; then a plain one is told, a low one still not.
    let mut w = World::new();
    w.n.prefs.kinds.insert("message".into());
    w.notice("h~3", |n| n.body = "Build 42 is out".into());
    assert_eq!(w.run(5000.0, 250.0)[0].kind, "message");
    w.notice("h~3", |n| { n.body = "later".into(); n.urgency = Some(0); });
    assert!(w.run(10_000.0, 250.0).is_empty());
}

#[test]
fn what_the_person_looks_at_is_never_told_unless_urgent() {
    let mut w = World::new();
    w.n.prefs.focused = "h~1".into();
    w.status("h~1", Status::Done, "done");
    w.status("h~1", Status::Blocked, "blocked");
    assert!(w.run(10_000.0, 250.0).is_empty());
    w.notice("h~1", |n| { n.body = "Disk almost full".into(); n.urgency = Some(2); });
    assert_eq!(w.run(5_000.0, 250.0)[0].kind, "urgent");
    // The sender asked for "only when not looking": not even urgent then.
    w.notice("h~1", |n| { n.body = "Disk full".into(); n.urgency = Some(2); n.when = "unfocused".into(); });
    assert!(w.run(10_000.0, 250.0).is_empty());
    // Another terminal is told; when the window loses focus, this one is too.
    w.status("h~2", Status::Done, "done");
    assert_eq!(w.run(5_000.0, 250.0).len(), 1);
    w.n.prefs.focused = String::new();
    w.status("h~1", Status::Running, "working");
    w.status("h~1", Status::Done, "done");
    assert_eq!(w.run(5_000.0, 250.0)[0].key, "h~1");
}

#[test]
fn dedupes_by_turn_spell_id_and_words() {
    let mut w = World::new();
    // One permission spell: the status and Claude Code's notice a few seconds later are one notification.
    w.status("h~1", Status::Blocked, "blocked");
    w.run(2000.0, 250.0);
    w.notice("h~1", |n| { n.kind = "waiting".into(); n.body = "Claude needs your permission".into(); });
    w.run(10_000.0, 250.0);
    assert_eq!(w.told.len(), 1);
    // A second prompt after it worked again is a new one.
    w.status("h~1", Status::Running, "working");
    w.status("h~1", Status::Blocked, "blocked");
    w.run(10_000.0, 250.0);
    assert_eq!(w.told.len(), 2);
    // A kitty id is told once.
    w.t("h~3").reported = false;
    for _ in 0..3 {
        w.notice("h~3", |n| { n.id = "8710".into(); n.urgency = Some(2); n.body = "x".into(); });
        w.run(10_000.0, 250.0);
    }
    assert_eq!(w.told.iter().filter(|t| t.key == "h~3").count(), 1);
    // Same words for one terminal within a minute: once.
    for i in 0..3 {
        w.notice("h~3", |n| { n.id = format!("n{i}"); n.urgency = Some(2); n.body = "same".into(); });
        w.run(6_000.0, 250.0);
    }
    assert_eq!(w.told.iter().filter(|t| t.key == "h~3").count(), 2);
}

#[test]
fn a_burst_collapses_into_the_most_important() {
    let mut w = World::new();
    w.n.prefs.kinds.insert("message".into());
    w.t("h~3").reported = false;
    w.notice("h~3", |n| n.body = "step 1".into());
    w.notice("h~3", |n| { n.kind = "command".into(); n.secs = Some(40); });
    w.notice("h~3", |n| { n.kind = "error".into(); n.body = "failed".into(); });
    w.notice("h~3", |n| n.body = "step 2".into());
    let told = w.run(10_000.0, 100.0);
    assert_eq!(told.iter().map(|t| t.kind.as_str()).collect::<Vec<_>>(), vec!["error"]);
}

#[test]
fn a_flood_is_bounded() {
    let mut w = World::new();
    w.n.prefs.kinds.insert("message".into());
    for i in 0..40 {
        let mut t = term(&format!("f{i}"), "bash");
        t.reported = false;
        w.terms.insert(format!("h~f{i}"), t);
    }
    // 40 terminals each sending an urgent notice, a finish and a message every 200 ms for two minutes.
    let mut told = 0;
    for tick in 0..600 {
        for i in 0..40 {
            let k = format!("h~f{i}");
            w.notice(&k, |n| { n.body = format!("flood {tick}"); n.urgency = Some(2); n.id = format!("{tick}"); });
            w.notice(&k, |n| { n.body = format!("msg {tick}"); });
            w.notice(&k, |n| { n.kind = "done".into(); n.body = format!("done {tick}"); });
        }
        told += w.run(200.0, 200.0).len();
    }
    // Two minutes: at most PER_MINUTE a minute, never two within GAP_MS, never one terminal twice within COOLDOWN_MS.
    assert!(told <= 2 * PER_MINUTE + 1, "{told} notifications");
    assert!(told >= 2, "some still get through");
    // What waits is one candidate per terminal at most: memory is bounded too.
    assert!(w.n.waiting() <= w.terms.len());
}

#[test]
fn turned_off_kinds_and_agents() {
    let mut w = World::new();
    w.n.prefs.kinds.remove("done");
    w.status("h~1", Status::Done, "done");
    assert!(w.run(5_000.0, 250.0).is_empty());
    w.n.prefs.kinds.insert("done".into());
    // "Turn off finished turns for Claude Code in regina": that pair only.
    w.n.prefs.opt_outs.insert("done|claude@regina".into());
    w.status("h~1", Status::Running, "working");
    w.status("h~1", Status::Done, "done");
    assert!(w.run(5_000.0, 250.0).is_empty(), "turned off for this agent");
    w.status("h~2", Status::Done, "done");
    assert_eq!(w.run(5_000.0, 250.0)[0].agent, "codex@regina", "another agent still tells");
    w.status("h~1", Status::Blocked, "blocked");
    assert_eq!(w.run(8_000.0, 250.0)[0].kind, "waiting", "another kind still tells");
    // Re-enabled: told again.
    w.n.prefs.opt_outs.clear();
    w.status("h~1", Status::Running, "working");
    w.status("h~1", Status::Done, "done");
    assert_eq!(w.run(8_000.0, 250.0)[0].kind, "done");
    assert_eq!(kind_words("waiting"), "permission and input requests");
}

#[test]
fn words_by_kind() {
    let mut t = term("1", "claude");
    t.activity.doing = "Rotate the TLS certificates".into();
    t.activity.waiting = "approve Bash: kubectl apply -f tls.yaml".into();
    t.activity.notice = Some(Notice { kind: "command".into(), exit: Some(1), secs: Some(135), ..Notice::default() });
    let s = Subject { terminal: t, name: "infra".into(), cwd: "~/infra".into(), host: String::new() };
    assert_eq!(words("waiting", &s), ("Claude Code in infra needs you".into(), "approve Bash: kubectl apply -f tls.yaml".into()));
    assert_eq!(words("command", &s), ("infra: command failed (exit 1)".into(), "Rotate the TLS certificates · ran 2m 15s".into()));
    assert_eq!(words("error", &s).0, "infra failed: Rotate the TLS certificates");
}

#[test]
fn a_noisy_terminal_cannot_starve_another_agents_question() {
    // h~3 sends a question, a critical notice and a progress error every 200 ms for two minutes (the
    // most important kinds there are); Claude Code in h~1 asks for permission 30 s in, once the noisy
    // one has had its first bursts.
    let mut w = World::new();
    w.t("h~3").reported = false;
    let mut asked_at = None;
    let mut first_waiting = None;
    for tick in 0..600 {
        w.notice("h~3", |n| { n.kind = "waiting".into(); n.source = "hook".into(); n.body = format!("approve step {tick}"); });
        w.notice("h~3", |n| { n.body = format!("flood {tick}"); n.urgency = Some(2); });
        w.notice("h~3", |n| { n.kind = "error".into(); n.source = "progress".into(); });
        if tick == 150 {
            w.status("h~1", Status::Blocked, "blocked");
            asked_at = Some(w.now);
        }
        for t in w.run(200.0, 200.0) {
            if t.key == "h~1" && first_waiting.is_none() {
                first_waiting = Some((t.kind.clone(), w.now));
            }
        }
    }
    let (kind, at) = first_waiting.expect("the question is told during the flood");
    assert_eq!(kind, "waiting");
    let waited = at - asked_at.unwrap();
    assert!(waited <= 3_000.0, "told {waited} ms after it asked");
    // The noisy terminal never had more than its share of any minute.
    let by_noisy = w.told.iter().filter(|t| t.key == "h~3").count();
    assert!(by_noisy <= 2 * PER_TERMINAL_MINUTE + 1, "{by_noisy} for the noisy terminal");
}

#[test]
fn a_question_is_not_swallowed_by_a_pending_urgent_notice_of_the_same_terminal() {
    let mut w = World::new();
    w.t("h~1").reported = false;
    w.notice("h~1", |n| { n.body = "Disk almost full".into(); n.urgency = Some(2); });
    w.notice("h~1", |n| { n.kind = "waiting".into(); n.body = "approve Bash: rm -rf build".into(); });
    let told = w.run(5_000.0, 100.0);
    assert_eq!(told.iter().map(|t| t.kind.as_str()).collect::<Vec<_>>(), vec!["waiting"]);
}

#[test]
fn the_same_question_or_finish_again_is_told_again() {
    let mut w = World::new();
    // The same permission asked twice within a minute, in two blocked spells.
    w.t("h~1").activity.waiting = "approve Bash: npm test".into();
    w.status("h~1", Status::Blocked, "blocked");
    w.run(8_000.0, 250.0);
    w.status("h~1", Status::Running, "working");
    w.status("h~1", Status::Blocked, "blocked");
    w.run(8_000.0, 250.0);
    assert_eq!(w.told.iter().filter(|t| t.kind == "waiting").count(), 2);
    // Two turns that finish with the same words.
    w.t("h~2").activity.summary = "Done.".into();
    w.status("h~2", Status::Done, "done");
    w.run(8_000.0, 250.0);
    w.status("h~2", Status::Running, "working");
    w.status("h~2", Status::Done, "done");
    w.run(8_000.0, 250.0);
    assert_eq!(w.told.iter().filter(|t| t.key == "h~2" && t.kind == "done").count(), 2);
}

#[test]
fn questions_without_a_blocked_status_are_each_told() {
    // Codex asks for approval through its hook while its status stays `working`: each request is new.
    let mut w = World::new();
    for i in 0..3 {
        w.notice("h~2", |n| { n.kind = "waiting".into(); n.source = "hook".into(); n.body = format!("approve: step {i}"); });
        w.run(8_000.0, 250.0);
    }
    assert_eq!(w.told.iter().filter(|t| t.kind == "waiting").count(), 3);
    // A terminal that never reports a status (only hooks): the same.
    w.t("h~3").reported = false;
    w.t("h~3").status = Status::Idle;
    for _ in 0..2 {
        w.notice("h~3", |n| { n.kind = "waiting".into(); n.source = "hook".into(); n.body = "Approval requested".into(); });
        w.run(8_000.0, 250.0);
    }
    assert_eq!(w.told.iter().filter(|t| t.key == "h~3").count(), 2);
}

#[test]
fn hostile_words_are_cleaned_and_cannot_break_the_token() {
    let mut w = World::new();
    w.t("h~3").reported = false;
    w.t("h~3").title = "evil\u{202e}gnp.exe|done|x\nline two\u{200b}".into();
    w.t("h~3").program = "evil".into();
    w.t("h~3").argv = vec!["evil".into()];
    w.notice("h~3", |n| {
        n.urgency = Some(2);
        n.title = "T\u{2066}i\u{e0041}tle".into();
        n.body = format!("a\r\nb\u{1b}[31m\u{7}{}", "x".repeat(5000));
    });
    let t = &w.run(5_000.0, 100.0)[0];
    for s in [&t.title, &t.body, &t.agent, &t.agent_label] {
        assert!(!s.chars().any(|c| c.is_control() || matches!(c, '\u{202e}' | '\u{2066}' | '\u{200b}' | '\u{e0041}')), "{s:?}");
    }
    assert!(t.body.len() <= BODY_MAX && t.title.len() <= TITLE_MAX);
    assert!(!t.agent.contains('|') && !t.agent_label.contains('|'), "{t:?}");
    assert_eq!(clean("a\u{202e}b\n\tc", 100), "a b c");
    assert_eq!(clean("ééé", 5), "é…");
}

/// A monitor-driven agent finishes a turn every few minutes ("restarted the watcher, no action
/// needed") with nothing for the person: the core marks a turn nobody typed for (its `activity`'s
/// `unasked_turn`, which may land after the status), and its finish is not told. Questions,
/// failures and long commands still are; a turn the person started is told however long it took.
#[test]
fn a_finish_nobody_asked_for_is_not_told() {
    let mut w = World::new();
    // The person typed, left, and the turn ran for twenty minutes: told.
    w.status("h~1", Status::Running, "working");
    w.run(20.0 * 60_000.0, 30_000.0);
    w.status("h~1", Status::Done, "done");
    assert_eq!(w.run(3000.0, 100.0).iter().map(|t| t.kind.as_str()).collect::<Vec<_>>(), ["done"]);
    // Then the agent wakes on its own, several times: nothing.
    for _ in 0..3 {
        w.status("h~1", Status::Running, "working");
        w.run(60_000.0, 1000.0);
        w.status("h~1", Status::Done, "done");
        w.run(200.0, 100.0);
        let turn = w.t("h~1").turn;
        w.t("h~1").activity.unasked_turn = turn;
        assert!(w.run(10_000.0, 250.0).is_empty(), "an unasked finish is the sidebar's only");
    }
    // An unasked turn that needs the person, or fails, is told.
    w.status("h~1", Status::Running, "working");
    w.run(6000.0, 1000.0);
    w.status("h~1", Status::Blocked, "blocked");
    assert_eq!(w.run(3000.0, 100.0).iter().map(|t| t.kind.as_str()).collect::<Vec<_>>(), ["waiting"]);
    w.status("h~1", Status::Running, "working");
    w.run(6000.0, 1000.0);
    w.status("h~1", Status::Done, "error");
    let turn = w.t("h~1").turn;
    w.t("h~1").activity.unasked_turn = turn;
    assert_eq!(w.run(3000.0, 100.0).iter().map(|t| t.kind.as_str()).collect::<Vec<_>>(), ["error"]);
    // The person types again: the next finish is told (an older unasked turn does not match).
    w.status("h~1", Status::Running, "working");
    w.run(6000.0, 1000.0);
    w.status("h~1", Status::Done, "done");
    assert_eq!(w.run(3000.0, 100.0).iter().map(|t| t.kind.as_str()).collect::<Vec<_>>(), ["done"]);
    // A hook's unasked finish where no status reports: nothing; a long command still is told.
    let mut w = World::new();
    w.t("h~3").reported = false;
    w.notice("h~3", |n| {
        n.kind = "done".into();
        n.source = "hook".into();
        n.body = "Restarted watch_events.py, no action needed".into();
        n.unasked = true;
    });
    assert!(w.run(10_000.0, 250.0).is_empty());
    w.notice("h~3", |n| {
        n.kind = "command".into();
        n.secs = Some(95);
    });
    assert_eq!(w.run(3000.0, 100.0).iter().map(|t| t.kind.as_str()).collect::<Vec<_>>(), ["command"]);
}

/// A core older than this rule sends no `unasked_turn`: every finish is told, as before.
#[test]
fn an_older_core_tells_every_finish() {
    let a: Activity = serde_json::from_value(serde_json::json!({"summary": "ok"})).unwrap();
    assert_eq!(a.unasked_turn, 0);
    let n: Notice = serde_json::from_value(serde_json::json!({"seq": 1, "source": "hook", "kind": "done", "ms": 1})).unwrap();
    assert!(!n.unasked);
    let mut w = World::new();
    for _ in 0..3 {
        w.status("h~1", Status::Running, "working");
        w.run(6000.0, 1000.0);
        w.status("h~1", Status::Done, "done");
        assert_eq!(w.run(3000.0, 100.0).len(), 1);
    }
}
