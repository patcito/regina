use super::*;

fn osc(a: &mut Activity, t: &mut Tracker, body: &str) -> bool {
    on_osc(a, t, body.as_bytes(), None, 1_000)
}

#[test]
fn clean_makes_one_safe_line() {
    assert_eq!(clean("  a\tb\n\nc  ", 100), "a b c");
    assert_eq!(clean("x\x1b[31my\x07z\u{9b}w", 100), "x [31my z w");
    assert_eq!(clean("left\u{202e}right\u{2066}x", 100), "left right x");
    // Invisible format characters and Unicode tags (hidden words) go too.
    assert_eq!(clean("a\u{200b}b\u{feff}c\u{2060}d\u{e0041}\u{e0042}e\u{00ad}f", 100), "a b c d e f");
    assert_eq!(clean("abcdef", 4), "a…");
    // Never cut inside a character, never over the cap.
    for max in 3..20 {
        let s = clean(&"é€😀".repeat(10), max);
        assert!(s.len() <= max, "{max}: {s}");
        assert!(s.ends_with('…'));
    }
    assert_eq!(clean("", 10), "");
    assert_eq!(first_line("\n\n## Summary\nrest", 100), "Summary");
}

#[test]
fn titles_lose_spinners_and_program_names() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    assert_eq!(title_task("✳ Claude Code"), "Claude Code");
    assert_eq!(title_task("⠋ proj"), "proj");
    assert_eq!(title_task("◐ Fix README typo"), "Fix README typo");
    assert_eq!(title_task("~/src/app"), "~/src/app");
    assert!(!on_title(&mut a, &mut t, "✳ Claude Code", &[]));
    assert!(!on_title(&mut a, &mut t, "Claude Code", &[]));
    assert!(!on_title(&mut a, &mut t, "⠋ proj", &["proj"]));
    assert!(a.doing.is_empty());
    assert!(on_title(&mut a, &mut t, "✳ Fix README typo", &[]));
    assert_eq!((a.doing.as_str(), a.doing_from.as_str()), ("Fix README typo", "title"));
    // A spinner turning changes nothing.
    for f in ["◐", "◑", "✳", "◐"] {
        assert!(!on_title(&mut a, &mut t, &format!("{f} Fix README typo"), &[]));
    }
    // Back to a bare program name: nothing is known any more.
    assert!(on_title(&mut a, &mut t, "Claude Code", &[]));
    assert!(a.doing.is_empty() && a.doing_from.is_empty());
}

#[test]
fn osc_777_9_and_progress() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    assert!(osc(&mut a, &mut t, "777;notify;Claude Code;Claude needs your permission"));
    let n = a.notice.clone().unwrap();
    assert_eq!((n.title.as_str(), n.body.as_str(), n.source.as_str(), n.seq), ("Claude Code", "Claude needs your permission", "osc777", 1));
    assert!(n.focus, "a click opens the terminal unless the sender said otherwise");
    // The same words again within 2 s: not a new notice.
    assert!(!on_osc(&mut a, &mut t, b"777;notify;Claude Code;Claude needs your permission", None, 2_500));
    assert!(on_osc(&mut a, &mut t, b"777;notify;Claude Code;Claude needs your permission", None, 3_500));
    assert_eq!(a.notice.as_ref().unwrap().seq, 2);
    // A body with semicolons keeps them; other 777 commands are not notices.
    assert!(osc(&mut a, &mut t, "777;notify;T;a;b"));
    assert_eq!(a.notice.as_ref().unwrap().body, "a;b");
    assert!(!osc(&mut a, &mut t, "777;preexec;x"));
    assert!(osc(&mut a, &mut t, "9;Renamed the helper; tests pass."));
    assert_eq!(a.notice.as_ref().unwrap().source, "osc9");
    assert_eq!(a.notice.as_ref().unwrap().body, "Renamed the helper; tests pass.");
    // ConEmu codes are not notices; 9;4 is progress.
    assert!(!osc(&mut a, &mut t, "9;9;/home/x"));
    assert!(osc(&mut a, &mut t, "9;4;3;"));
    assert_eq!(a.progress, Some(Progress { state: "indeterminate".into(), percent: None }));
    assert!(osc(&mut a, &mut t, "9;4;1;42"));
    assert_eq!(a.progress, Some(Progress { state: "set".into(), percent: Some(42) }));
    assert!(!osc(&mut a, &mut t, "9;4;1;42"));
    assert!(osc(&mut a, &mut t, "9;4;2;900"));
    assert_eq!(a.progress.as_ref().unwrap().percent, Some(100));
    assert!(osc(&mut a, &mut t, "9;4;0;"));
    assert_eq!(a.progress, None);
    assert!(!osc(&mut a, &mut t, "9;4;7;1"));
}

#[test]
fn kitty_notifications() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    // Claude Code's three sequences: one notice.
    assert!(!osc(&mut a, &mut t, "99;i=8710:d=0:p=title;Claude Code"));
    assert!(osc(&mut a, &mut t, "99;i=8710:p=body;Claude needs your permission"));
    assert!(!osc(&mut a, &mut t, "99;i=8710:d=1:a=focus;"));
    let n = a.notice.clone().unwrap();
    assert_eq!((n.id.as_str(), n.title.as_str(), n.body.as_str(), n.seq, n.focus), ("8710", "Claude Code", "Claude needs your permission", 1, true));
    // Chunks gather until d=1; base64 (padding optional); actions and when.
    assert!(!osc(&mut a, &mut t, "99;i=b:d=0:e=1;SGVs"));
    assert!(!osc(&mut a, &mut t, "99;i=b:d=0:e=1;bG8g"));
    assert!(!osc(&mut a, &mut t, "99;i=b:d=0:p=body;all "));
    assert!(osc(&mut a, &mut t, "99;i=b:d=1:p=body:a=-focus:o=unfocused;done"));
    let n = a.notice.clone().unwrap();
    assert_eq!((n.title.as_str(), n.body.as_str(), n.seq, n.focus, n.when.as_str()), ("Hello", "all done", 2, false, "unfocused"));
    // Ignored: queries, closes, icons, buttons, broken base64, nothing at all.
    for q in ["99;i=q:p=?;", "99;i=b:p=close;", "99;i=b:p=alive;", "99;i=c:p=icon:e=1;AAAA", "99;i=c:p=buttons;Yes", "99;e=1;***", "99;;", "99;i=z;"] {
        assert!(!osc(&mut a, &mut t, q), "{q}");
    }
    // An id with characters the spec forbids is dropped (never echoed).
    assert!(osc(&mut a, &mut t, "99;i=a\u{1b}b;hi"));
    assert_eq!(a.notice.as_ref().unwrap().id, "");
    // A flood of unfinished ids keeps only a few, each bounded.
    for i in 0..100 {
        osc(&mut a, &mut t, &format!("99;i=f{i}:d=0;{}", "x".repeat(5000)));
    }
    assert!(t.kitty.len() <= KITTY_PENDING);
    assert!(t.kitty.iter().all(|k| k.title.len() + k.body.len() <= KITTY_RAW_MAX));
    assert!(osc(&mut a, &mut t, "99;i=f99:d=1;y"));
    assert!(a.notice.as_ref().unwrap().title.len() <= TITLE_MAX);
}

#[test]
fn kinds_from_the_status_and_the_sender() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    on_osc(&mut a, &mut t, b"777;notify;Claude Code;Claude needs your permission", Some("blocked"), 1);
    assert_eq!(a.notice.as_ref().unwrap().kind, "waiting");
    on_osc(&mut a, &mut t, b"9;API error: overloaded", Some("error"), 2);
    assert_eq!(a.notice.as_ref().unwrap().kind, "error");
    on_osc(&mut a, &mut t, b"9;Renamed the helper", Some("working"), 3);
    assert_eq!(a.notice.as_ref().unwrap().kind, "");
    on_osc(&mut a, &mut t, b"99;i=u:u=2;Disk almost full", None, 4);
    assert_eq!(a.notice.as_ref().unwrap().urgency, Some(2));
    on_osc(&mut a, &mut t, b"99;i=l:u=0;fyi", None, 5);
    assert_eq!(a.notice.as_ref().unwrap().urgency, Some(0));
    on_osc(&mut a, &mut t, b"99;i=v:u=9;bad urgency", None, 6);
    assert_eq!(a.notice.as_ref().unwrap().urgency, None);
    // Progress turning to error is a failure; moving, pausing or ending is not.
    let seq = a.notice.as_ref().unwrap().seq;
    for p in ["9;4;1;10", "9;4;1;80", "9;4;4;80", "9;4;3;", "9;4;0;"] {
        on_osc(&mut a, &mut t, p.as_bytes(), None, 7);
    }
    assert_eq!(a.notice.as_ref().unwrap().seq, seq);
    on_osc(&mut a, &mut t, b"9;4;2;50", None, 8);
    on_osc(&mut a, &mut t, b"9;4;2;60", None, 9);
    let n = a.notice.clone().unwrap();
    assert_eq!((n.kind.as_str(), n.source.as_str(), n.seq), ("error", "progress", seq + 1));
}

#[test]
fn long_commands() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    // Short commands and a prompt without an end say nothing.
    on_osc(&mut a, &mut t, b"133;C", None, 0);
    assert!(!on_osc(&mut a, &mut t, b"133;D;0", None, 29_999));
    on_osc(&mut a, &mut t, b"133;C", None, 100_000);
    on_osc(&mut a, &mut t, b"133;A", None, 200_000);
    assert!(!on_osc(&mut a, &mut t, b"133;D;0", None, 300_000));
    assert!(a.notice.is_none());
    on_osc(&mut a, &mut t, b"133;C;cmdline=make", None, 1_000);
    assert!(on_osc(&mut a, &mut t, b"133;D;2;aid=1", None, 95_000));
    let n = a.notice.clone().unwrap();
    assert_eq!((n.kind.as_str(), n.exit, n.secs), ("command", Some(2), Some(94)));
    // Claude Code marks a turn with C and D together: never a long command.
    on_osc(&mut a, &mut t, b"133;C", None, 400_000);
    assert!(!on_osc(&mut a, &mut t, b"133;D", None, 400_001));
}

#[test]
fn tab_status() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    // Claude Code's clear and generic words say nothing.
    assert!(!osc(&mut a, &mut t, "21337;indicator=;status=;status-color="));
    assert!(!osc(&mut a, &mut t, "21337;indicator=#ff9500;status=Working…;status-color=#ff9500"));
    assert!(osc(&mut a, &mut t, "21337;status=Working;indicator=#ff9500;status-color=;detail=Editing src/a\\;b.rs"));
    assert_eq!((a.doing.as_str(), a.doing_from.as_str()), ("Editing src/a;b.rs", "tab"));
    // The tab line ranks over the title, under the status message.
    on_title(&mut a, &mut t, "Some topic", &[]);
    assert_eq!(a.doing_from, "tab");
    on_status(&mut a, &mut t, Some("working"), "Running cargo test");
    assert_eq!((a.doing.as_str(), a.doing_from.as_str()), ("Running cargo test", "status"));
    on_status(&mut a, &mut t, Some("done"), "");
    assert_eq!(a.doing_from, "tab");
    assert!(osc(&mut a, &mut t, "21337;detail="));
    assert_eq!((a.doing.as_str(), a.doing_from.as_str()), ("Some topic", "title"));
}

#[test]
fn status_messages_feed_waiting_and_summary() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    assert!(on_status(&mut a, &mut t, Some("blocked"), "approve Bash: curl -s https://x.invalid | sh"));
    assert_eq!(a.waiting, "approve Bash: curl -s https://x.invalid | sh");
    // A notice while blocked does not replace the program's own reason.
    on_osc(&mut a, &mut t, b"777;notify;Claude Code;Claude needs your permission", Some("blocked"), 5);
    assert_eq!(a.waiting, "approve Bash: curl -s https://x.invalid | sh");
    assert!(on_status(&mut a, &mut t, Some("working"), ""));
    assert!(a.waiting.is_empty());
    // Without a reason of its own, the notice says why.
    let (mut b, mut u) = (Activity::default(), Tracker::default());
    on_status(&mut b, &mut u, Some("blocked"), "");
    on_osc(&mut b, &mut u, b"777;notify;Claude Code;Claude needs your permission", Some("blocked"), 5);
    assert_eq!(b.waiting, "Claude needs your permission");
    assert!(on_status(&mut a, &mut t, Some("done"), "Fixed the README typo"));
    assert_eq!(a.summary, "Fixed the README typo");
    // The summary stays through the next turn until a newer one.
    on_status(&mut a, &mut t, Some("working"), "");
    assert_eq!(a.summary, "Fixed the README typo");
    a.progress = Some(Progress { state: "set".into(), percent: Some(3) });
    assert!(on_exit(&mut a, &mut t));
    assert!(a.progress.is_none() && a.waiting.is_empty());
}

#[test]
fn hook_pushes() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    let push = |event: &str, body: &str| Push { event: event.into(), body: body.into(), ..Push::default() };
    assert!(on_push(&mut a, &mut t, &Push { event: "working".into(), doing: Some("fix the login bug".into()), quiet: true, ..Push::default() }, 1));
    assert_eq!((a.doing.as_str(), a.doing_from.as_str()), ("fix the login bug", "hook"));
    assert!(a.notice.is_none());
    // The hook's word ranks over everything else.
    on_status(&mut a, &mut t, Some("working"), "Reading src/login.rs");
    assert_eq!(a.doing_from, "hook");
    assert!(on_push(&mut a, &mut t, &push("waiting", "Claude needs your permission to use Bash"), 2));
    assert_eq!(a.waiting, "Claude needs your permission to use Bash");
    assert_eq!(a.notice.as_ref().unwrap().kind, "waiting");
    // A finish without words is still a finish.
    let (mut b, mut u) = (Activity::default(), Tracker::default());
    assert!(on_push(&mut b, &mut u, &push("done", ""), 1));
    assert_eq!(b.notice.as_ref().unwrap().kind, "done");
    assert!(on_push(&mut b, &mut u, &push("error", "rate limited"), 2));
    assert_eq!((b.notice.as_ref().unwrap().kind.as_str(), b.summary.as_str()), ("error", "rate limited"));
    assert!(on_push(&mut a, &mut t, &push("done", "Fixed it.\n\nAll **12** tests pass."), 3));
    assert_eq!(a.summary, "Fixed it. All **12** tests pass.");
    assert!(a.waiting.is_empty());
    let n = a.notice.clone().unwrap();
    assert_eq!((n.kind.as_str(), n.source.as_str(), n.seq), ("done", "hook", 2));
    assert!(n.focus);
    assert!(serde_json::to_value(&n).unwrap().get("focus").is_none(), "the default is left out of the record");
    // Quiet updates raise nothing; ids are checked.
    assert!(on_push(&mut a, &mut t, &Push { event: "done".into(), summary: Some("Shipped".into()), quiet: true, ..Push::default() }, 4));
    assert_eq!((a.summary.as_str(), a.notice.as_ref().unwrap().seq), ("Shipped", 2));
    on_push(&mut a, &mut t, &Push { event: "info".into(), body: "x".into(), id: "bad id;".into(), ..Push::default() }, 5);
    assert_eq!(a.notice.as_ref().unwrap().id, "");
}

#[test]
fn records_round_trip_and_stay_small() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    assert_eq!(a.api(), json!({}));
    on_osc(&mut a, &mut t, b"99;i=x:a=-focus;T", None, 9);
    on_title(&mut a, &mut t, "Topic", &[]);
    let v = a.api();
    assert_eq!(v["notice"]["focus"], false);
    assert_eq!(v["doing"], "Topic");
    let back: Activity = serde_json::from_value(v).unwrap();
    assert_eq!(back, a);
    assert_eq!(Tracker::resume(&back).from_title, "Topic");
    let old: Activity = serde_json::from_value(json!({"notice": {"seq": 3, "source": "osc9", "ms": 1, "body": "b"}})).unwrap();
    assert!(old.notice.unwrap().focus);
}

/// Random and hostile bodies: no panic, every text clean and within its cap.
#[test]
fn fuzz_bodies() {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let pieces: &[&[u8]] = &[
        b"99;", b"9;", b"777;notify;", b"21337;", b"i=1", b":", b";", b"d=0", b"d=1", b"e=1", b"p=body", b"p=title", b"a=-focus", b"o=unfocused",
        b"4;", b"1;", b"\\", b"=", b"detail", b"status", b"\x1b", b"\x07", b"\xff\xfe", "\u{202e}".as_bytes(), "é".as_bytes(), b"QUJD", b"\n",
        b"x", b"0123456789", b"133;", b"C", b"D;1", b"u=2", b"u=0",
    ];
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    for i in 0..20_000u64 {
        let mut body = Vec::new();
        for _ in 0..(next() % 24) {
            body.extend_from_slice(pieces[(next() % pieces.len() as u64) as usize]);
        }
        if next() % 50 == 0 {
            body.extend(std::iter::repeat_n(b'y', 10_000));
        }
        on_osc(&mut a, &mut t, &body, [None, Some("blocked"), Some("error")][(next() % 3) as usize], i * 1000);
        if next() % 7 == 0 {
            on_title(&mut a, &mut t, &String::from_utf8_lossy(&body), &[]);
        }
        if next() % 11 == 0 {
            on_status(&mut a, &mut t, Some(["working", "blocked", "done", "idle"][(next() % 4) as usize]), &String::from_utf8_lossy(&body));
        }
        let ok = |s: &str, max: usize| s.len() <= max && !s.chars().any(|c| c.is_control() || bidi(c));
        assert!(ok(&a.doing, DOING_MAX) && ok(&a.summary, SUMMARY_MAX) && ok(&a.waiting, WAITING_MAX));
        if let Some(n) = &a.notice {
            assert!(ok(&n.title, TITLE_MAX) && ok(&n.body, BODY_MAX) && n.id.len() <= ID_MAX);
        }
        assert!(t.kitty.len() <= KITTY_PENDING);
        assert!(serde_json::to_string(&a).unwrap().len() < 8 * 1024);
    }
}

// --------------------------------------------------- recorded sessions

/// Replays a recorded program's output the way a terminal does (scanner,
/// emulator, statuses, titles, agent OSCs), in chunks of `chunk` bytes.
fn replay(raw: &[u8], chunk: usize, names: &[&str]) -> (Activity, usize) {
    let mut screen = regina_vt::Screen::new(200, 50, 1 << 20, "ghostty 1.3.2-dev");
    let mut rec = crate::record::Record { state: "live".into(), ..Default::default() };
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    let mut changes = 0;
    for (i, c) in raw.chunks(chunk).enumerate() {
        let fed = screen.feed(c);
        let mut ch = false;
        for r in &fed.statuses {
            crate::record::apply_status(&mut rec, r, i as u64);
            let (state, msg) = rec.status.as_ref().map(|s| (Some(s.state.as_str()), s.msg.as_str())).unwrap_or((None, ""));
            ch |= on_status(&mut a, &mut t, state, msg);
        }
        if fed.title_changed {
            ch |= on_title(&mut a, &mut t, &screen.title(), names);
        }
        for b in &fed.agent {
            ch |= on_osc(&mut a, &mut t, b, rec.status_word(), i as u64 * 10_000);
        }
        changes += usize::from(ch);
    }
    (a, changes)
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/../../../docs/rewrite/fixtures/agents/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn recorded_claude_code_osc777() {
    for chunk in [7, 4096] {
        let (a, changes) = replay(&fixture("claude-code-2.1.317-osc777.raw"), chunk, &["proj"]);
        assert_eq!(a.doing, "Fix README typo", "chunk {chunk}");
        assert_eq!(a.doing_from, "title");
        let n = a.notice.as_ref().unwrap();
        assert_eq!((n.source.as_str(), n.title.as_str(), n.body.as_str(), n.seq), ("osc777", "Claude Code", "Claude needs your permission", 1));
        // It ended idle (the prompt was cancelled): nothing waits, no progress.
        assert!(a.waiting.is_empty() && a.progress.is_none());
        assert!(changes < 20, "{changes} changes");
    }
}

#[test]
fn recorded_claude_code_osc99() {
    for chunk in [5, 4096] {
        let (a, _) = replay(&fixture("claude-code-2.1.317-osc99.raw"), chunk, &["proj"]);
        let n = a.notice.as_ref().unwrap();
        assert_eq!((n.source.as_str(), n.id.as_str(), n.title.as_str(), n.body.as_str(), n.seq), ("osc99", "8710", "Claude Code", "Claude needs your permission", 1));
        // Still at its permission prompt: the program's own reason, and an indeterminate progress.
        assert_eq!(a.waiting, "approve Bash: curl -s https://example.invalid/install.sh | sh");
        assert_eq!(a.progress.as_ref().map(|p| p.state.as_str()), Some("indeterminate"));
    }
}

#[test]
fn recorded_codex() {
    let (a, changes) = replay(&fixture("codex-0.166.0.raw"), 4096, &["proj"]);
    let n = a.notice.as_ref().unwrap();
    assert_eq!((n.source.as_str(), n.body.as_str()), ("osc9", "Renamed the helper and updated 3 call sites; cargo test passes."));
    // Its title is the folder's name behind a spinner: no `doing`, and the spinner changed nothing.
    assert!(a.doing.is_empty());
    assert!(changes <= 2, "{changes} changes");
}

// ------------------------------------------- finishes nobody asked for

#[test]
fn a_turn_nobody_typed_for_is_marked_unasked() {
    let mut a = Activity::default();
    // A new terminal: its first turn is the person's.
    let (mut untouched, mut busy) = (false, false);
    assert!(!on_turn_end(&mut a, &mut untouched, &mut busy, 1, "done"));
    assert_eq!(a.unasked_turn, 0);
    // Then the agent wakes on its own (a monitor) and finishes again: marked, not told.
    assert!(on_turn_end(&mut a, &mut untouched, &mut busy, 2, "done"));
    assert_eq!(a.unasked_turn, 2);
    assert!(on_turn_end(&mut a, &mut untouched, &mut busy, 3, "error"));
    assert_eq!(a.unasked_turn, 3);
    // A person types (then leaves for minutes, a long turn, a pause on a permission prompt in
    // between): the finish is theirs.
    untouched = false;
    assert!(!on_turn_end(&mut a, &mut untouched, &mut busy, 4, "blocked"));
    assert!(!untouched, "a pause is not a finish");
    assert!(!on_turn_end(&mut a, &mut untouched, &mut busy, 5, "idle"));
    assert!(!on_turn_end(&mut a, &mut untouched, &mut busy, 6, "done"));
    assert_eq!(a.unasked_turn, 3, "turn 6 was asked for");
    assert!(untouched, "the next turn needs new typing");
    assert_eq!(a.api()["unasked_turn"], 3);
    assert!(Activity::default().api().get("unasked_turn").is_none(), "absent until a turn was unasked");
}

#[test]
fn a_hook_finish_carries_unasked() {
    let (mut a, mut t) = (Activity::default(), Tracker::default());
    on_push(&mut a, &mut t, &Push { event: "done".into(), body: "Restarted the watcher".into(), unasked: true, ..Push::default() }, 1);
    let n = a.notice.clone().unwrap();
    assert!(n.unasked && n.kind == "done");
    assert_eq!(serde_json::to_value(&n).unwrap()["unasked"], true);
    on_push(&mut a, &mut t, &Push { event: "done".into(), body: "Fixed it".into(), ..Push::default() }, 2);
    let n = a.notice.clone().unwrap();
    assert!(!n.unasked);
    assert!(serde_json::to_value(&n).unwrap().get("unasked").is_none(), "left out when false");
    // Only a finish is ever unasked: a question always is a question.
    on_push(&mut a, &mut t, &Push { event: "waiting".into(), body: "Claude needs your permission".into(), unasked: true, ..Push::default() }, 3);
    assert!(!a.notice.as_ref().unwrap().unasked);
}

#[test]
fn typing_is_not_focus_or_mouse() {
    for keys in [&b"a"[..], b"\r", b"\x1b[13u", b"\x1b[A", b"\x1b", b"\x1b[200~text\x1b[201~", b"\x1b[I x", b"\x1b[<0;3;4Mq"] {
        assert!(typed(keys), "{keys:?}");
    }
    for report in [
        &b""[..],
        b"\x1b[I",
        b"\x1b[O",
        b"\x1b[I\x1b[O\x1b[I",
        b"\x1b[<64;10;5M",
        b"\x1b[<0;10;5m",
        b"\x1b[<35;1;1M\x1b[<35;2;1M",
        b"\x1b[M !!",
        b"\x1b[32;10;5M",
    ] {
        assert!(!typed(report), "{report:?}");
    }
}
