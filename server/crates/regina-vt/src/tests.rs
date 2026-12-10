use super::*;

fn screen(cols: u16, rows: u16) -> Screen {
    Screen::new(cols, rows, 1 << 20, "ghostty 1.3.2-dev")
}

fn answer(s: &mut Screen, q: &[u8]) -> (String, String) {
    let f = s.feed(q);
    (String::from_utf8_lossy(&f.answers).into_owned(), String::from_utf8_lossy(&f.view).into_owned())
}

#[test]
fn queries_are_answered_and_stripped() {
    let mut s = screen(80, 24);
    s.feed(b"ab");
    let cases: &[(&[u8], &str)] = &[
        (b"\x1b[c", "\x1b[?62;22c"),
        (b"\x1b[0c", "\x1b[?62;22c"),
        (b"\x1b[>c", "\x1b[>1;10;0c"),
        (b"\x1b[>q", "\x1bP>|ghostty 1.3.2-dev\x1b\\"),
        (b"\x1b[5n", "\x1b[0n"),
        (b"\x1b[6n", "\x1b[1;3R"),
        (b"\x1b[?996n", "\x1b[?997;1n"),
        (b"\x1b[16t", "\x1b[6;20;10t"),
        (b"\x1b[18t", "\x1b[8;24;80t"),
        (b"\x1b[14t", "\x1b[4;480;800t"),
        (b"\x1b[?u", "\x1b[?0u"),
        (b"\x1b[?2004$p", "\x1b[?2004;2$y"),
        (b"\x1b]10;?\x07", "\x1b]10;rgb:ffff/ffff/ffff\x07"),
        (b"\x1b]11;?\x1b\\", "\x1b]11;rgb:2828/2c2c/3434\x1b\\"),
        (b"\x1b]12;?\x07", "\x1b]12;rgb:ffff/ffff/ffff\x07"),
        (b"\x1b]4;1;?\x07", "\x1b]4;1;rgb:cccc/6666/6666\x07"),
        (b"\x1bP$qm\x1b\\", "\x1bP1$r0m\x1b\\"),
        (b"\x1b[=c", "\x1bP!|00000000\x1b\\"),
        (b"\x1b]7501;?\x07", "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x07"),
        (b"\x1b]7501;?\x1b\\", "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\"),
    ];
    for (q, want) in cases {
        let (a, view) = answer(&mut s, q);
        assert_eq!(a, *want, "{:?}", String::from_utf8_lossy(q));
        assert_eq!(view, "", "an answered query is stripped: {:?}", String::from_utf8_lossy(q));
    }
    // A light background flips the scheme answer; kitty flags are reported.
    s.set_display(None, Some([0xff, 0xff, 0xff]), None, Some((8, 16)));
    assert_eq!(answer(&mut s, b"\x1b[?996n").0, "\x1b[?997;2n");
    assert_eq!(answer(&mut s, b"\x1b[16t").0, "\x1b[6;16;8t");
    s.feed(b"\x1b[>1u");
    assert_eq!(answer(&mut s, b"\x1b[?u").0, "\x1b[?1u");
    assert_eq!(s.kitty_flags(), 1);
    // Not answered here: passes through to viewers.
    let (a, view) = answer(&mut s, b"\x1bP+q544e\x1b\\");
    assert_eq!(a, "");
    assert_eq!(view, "\x1bP+q544e\x1b\\");
    // Kitty graphics: the viewers get it, the emulator's own reply is dropped.
    let (a, view) = answer(&mut s, b"\x1b_Ga=q,i=1;AAAA\x1b\\");
    assert_eq!(a, "");
    assert_eq!(view, "\x1b_Ga=q,i=1;AAAA\x1b\\");
}

#[test]
fn colour_changes_report_to_2031_subscribers() {
    let mut s = screen(80, 24);
    s.set_display(Some([1, 2, 3]), None, None, None);
    assert!(s.take_answers().is_empty(), "nobody asked");
    s.feed(b"\x1b[?2031h");
    s.set_display(None, Some([0xf0, 0xf0, 0xf0]), None, None);
    assert_eq!(s.take_answers(), b"\x1b[?997;2n");
    s.set_display(None, Some([0xf0, 0xf0, 0xf0]), None, None);
    assert!(s.take_answers().is_empty(), "unchanged colours");
}

#[test]
fn statuses_titles_and_watched_sequences() {
    let mut s = screen(80, 24);
    let f = s.feed(b"\x1b]2;my title\x07\x1b]7501;state=working:progress=5\x07\x1b]7501;state=blocked:kind=question:id=a/b:title=aGk=:msg=d2h5\x1b\\");
    assert!(f.title_changed);
    assert_eq!(s.title(), "my title");
    assert_eq!(f.statuses.len(), 2);
    assert_eq!((f.statuses[0].state, f.statuses[0].progress), ("working", Some(5)));
    let b = &f.statuses[1];
    assert_eq!((b.state, b.kind, b.id.as_str(), b.title.as_str(), b.message.as_str()), ("blocked", Some("question"), "a/b", "hi", "why"));
    let f = s.feed(b"\x1b]7501;state=nonsense\x07\x1b]7501;state=clear\x07");
    assert_eq!(f.statuses.iter().map(|r| r.state).collect::<Vec<_>>(), vec!["clear"], "invalid reports are dropped");
    assert!(!f.title_changed);
    s.feed(b"\x1b[?9001h");
    assert!(s.win32());
    assert!(s.paint(0, b"").ends_with(b"\x1b[?9001h"));
    s.feed(b"\x1b[?9001l");
    assert!(!s.win32());
    let f = s.feed(b"\x1b]7577;pid=1:mac=00\x1b\\");
    assert_eq!(f.resume, vec![b"pid=1:mac=00".to_vec()]);
}

#[test]
fn paint_reproduces_the_terminal() {
    let mut a = screen(40, 8);
    a.feed(b"\x1b]2;the title\x07plain \x1b[1;31mbold red\x1b[0m \x1b[48;2;1;2;3mtruecolor\x1b[0m\r\n");
    a.feed("wide: \u{4e16}\u{754c} done\r\n".as_bytes());
    a.feed(b"\x1b[?2004h\x1b[?1004h\x1b[?1h\x1b[>1u\x1b[?1000h\x1b[?1006h\x1b[5;7Hcursor here");
    let p = a.paint(0, b"\x1b]7501;state=idle\x1b\\");
    assert_eq!(p[0], 0x18, "a paint starts with CAN");
    let mut b = screen(40, 8);
    b.feed(&p);
    assert_eq!(b.screen_rows(), a.screen_rows());
    assert_eq!(b.title(), "the title");
    for m in [2004, 1004, 1, 1000, 1006] {
        assert!(b.dec_mode(m), "mode {m}");
    }
    assert_eq!(b.kitty_flags(), 1);
    assert_eq!(b.mouse_mode(), (Some("normal"), "sgr"));
    // Same pen for later output: styles match cell by cell.
    assert_eq!(b.styled_lines(), a.styled_lines());
    // Paint with history: the viewer gets the scrollback too.
    let mut h = screen(30, 4);
    for i in 0..20 {
        h.feed(format!("row {i}\r\n").as_bytes());
    }
    let mut v = screen(30, 4);
    v.feed(&h.paint(5, b""));
    let t = v.text_lines();
    assert_eq!(v.screen_rows(), h.screen_rows());
    assert!(t.iter().any(|l| l == "row 12") && t.iter().any(|l| l == "row 16"), "{t:?}");
    assert!(!t.iter().any(|l| l == "row 11"), "only the lines asked for: {t:?}");
    // A hidden cursor stays hidden.
    a.feed(b"\x1b[?25l");
    let mut c = screen(40, 8);
    c.feed(&a.paint(0, b""));
    assert!(!c.dec_mode(25));
}

#[test]
fn alternate_screen_paint_and_primary_history() {
    let mut s = screen(30, 4);
    for i in 0..10 {
        s.feed(format!("main {i}\r\n").as_bytes());
    }
    let main_hist = s.history_lines();
    s.feed(b"\x1b[?1049h\x1b[Hfull screen app");
    assert!(s.alt_screen());
    assert_eq!(s.history_lines(), main_hist, "history of the hidden main screen");
    assert!(String::from_utf8_lossy(&s.history_vt(0, 1)).contains("main 0"));
    let mut v = screen(30, 4);
    v.feed(&s.paint(100, b""));
    assert!(v.alt_screen());
    assert_eq!(v.screen_rows(), s.screen_rows());
}

#[test]
fn history_chunks_and_anchors() {
    let mut s = Screen::new(20, 3, 64 * 1024, "x");
    for i in 0..30 {
        s.feed(format!("h{i}\r\n").as_bytes());
    }
    let n = s.history_lines();
    assert!(n >= 27, "{n}");
    let vt = String::from_utf8_lossy(&s.history_vt(n - 3, n)).into_owned();
    assert!(vt.starts_with("\x1b[0m") && vt.ends_with("\x1b[0m"), "{vt:?}");
    assert!(!vt.ends_with("\r\n\x1b[0m"));
    let plain: Vec<String> = vt.replace("\x1b[0m", "").split("\r\n").map(String::from).collect();
    assert_eq!(plain.len(), 3, "{vt:?}");
    assert!(plain[2].starts_with("h"), "{vt:?}");
    // An anchor follows its row as output scrolls.
    let a = s.anchor(n - 1).unwrap();
    assert_eq!(a.history_row(), Some(n - 1));
    s.feed(b"more\r\nmore\r\n");
    assert_eq!(a.history_row(), Some(n - 1), "rows are counted from the oldest");
    // A row dropped by the scrollback limit is gone.
    let first = s.anchor(0).unwrap();
    for i in 0..5000 {
        s.feed(format!("filler line {i} with text to fill pages quickly\r\n").as_bytes());
    }
    assert_eq!(first.history_row(), None, "dropped by the scrollback limit");
}

#[test]
fn snapshots_round_trip() {
    let mut s = screen(30, 5);
    for i in 0..40 {
        s.feed(format!("line {i} \x1b[32mgreen\x1b[0m\r\n").as_bytes());
    }
    s.feed(b"\x1b]2;snap\x07\x1b[?2004h\x1b]2;par");
    let snap = s.snapshot().expect("a snapshot, even inside an escape sequence");
    let mut r = Screen::restore(&snap, 1 << 20, "ghostty 1.3.2-dev").unwrap();
    assert_eq!(r.text_lines(), s.text_lines());
    assert_eq!(r.title(), "snap", "the half-received title is not applied yet");
    assert!(r.dec_mode(2004));
    assert_eq!(r.history_lines(), s.history_lines());
    // The half-received title completes after the restore.
    r.feed(b"tial\x07X");
    s.feed(b"tial\x07X");
    assert_eq!(r.title(), "partial");
    assert_eq!(r.styled_lines(), s.styled_lines());
    // The answers come from the new facts.
    assert_eq!(answer(&mut r, b"\x1b[>q").0, "\x1bP>|ghostty 1.3.2-dev\x1b\\");
    assert!(Screen::restore(b"not a snapshot", 1 << 20, "x").is_none());
}

#[test]
fn reads_a_snapshot_from_the_previous_ghostty_pin() {
    let legacy = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../docs/rewrite/fixtures/state/t1.snap")).unwrap();
    let s = Screen::restore(&legacy, 5 << 20, "ghostty").expect("decodes");
    assert!(s.text_lines().iter().any(|l| l.contains("legacy-out")), "{:?}", s.text_lines());
}

#[test]
fn text_styled_html_and_rows() {
    let mut s = screen(10, 3);
    s.feed(b"\x1b[31mred\x1b[0m plain\r\n0123456789abc\r\nend  ");
    let t = s.text_lines();
    assert_eq!(t, vec!["red plain", "0123456789abc", "end"], "soft wraps joined, trimmed");
    let st = s.styled_lines();
    assert_eq!(st.len(), 3);
    assert!(st.iter().all(|l| l.starts_with("\x1b[0m")), "{st:?}");
    assert!(st[0].contains("red"));
    // Styles never carry into the next line.
    let mut c = screen(10, 3);
    c.feed(b"\x1b[1mbold\r\nstill bold");
    let st = c.styled_lines();
    assert!(st[1].starts_with("\x1b[0m\x1b[1m") || st[1].starts_with("\x1b[0m") && st[1].contains("\x1b[1m"), "{st:?}");
    assert!(st[0].ends_with("\x1b[0m"), "{st:?}");
    let html = html::from_styled(&s.styled_lines());
    assert!(html.starts_with("<pre") && html.contains("red") && html.contains("color:"), "{html}");
    let rows = s.screen_rows();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| r.chars().count() == 10), "{rows:?}");
    assert!(String::from_utf8_lossy(&s.replay()).contains("red"));
    assert_eq!(s.size(), (10, 3));
    s.resize(12, 4);
    assert_eq!(s.size(), (12, 4));
    assert!(s.memory() > 0);
}

#[test]
fn mouse_encoding_follows_the_program() {
    let mut s = screen(80, 24);
    let click = Mouse { action: MouseAction::Press, button: Some(1), mods: 0, pressed: false };
    assert!(s.encode_mouse(click, 2, 3).is_empty(), "no mouse mode, no report");
    assert!(!s.mouse_tracking());
    assert_eq!(s.mouse_mode(), (None, "x10"));
    s.feed(b"\x1b[?1000h\x1b[?1006h");
    assert!(s.mouse_tracking());
    assert_eq!(s.encode_mouse(click, 2, 3), b"\x1b[<0;3;4M");
    let up = Mouse { action: MouseAction::Release, ..click };
    assert_eq!(s.encode_mouse(up, 2, 3), b"\x1b[<0;3;4m");
    let motion = Mouse { action: MouseAction::Motion, button: None, mods: 0, pressed: false };
    assert!(s.encode_mouse(motion, 5, 5).is_empty(), "normal tracking does not report motion");
    s.feed(b"\x1b[?1003h");
    assert_eq!(s.mouse_mode().0, Some("any"));
    assert!(!s.encode_mouse(motion, 5, 5).is_empty());
}

#[test]
fn screen_and_anchor_are_send() {
    fn send<T: Send>() {}
    send::<Screen>();
    send::<Anchor>();
}

fn rss_kib() -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// Prints the numbers ARCH asks about (run with --release --ignored --nocapture).
#[test]
#[ignore]
fn measure() {
    let before = rss_kib();
    let mut v = Vec::new();
    for _ in 0..50 {
        let mut s = Screen::new(120, 40, 5 << 20, "ghostty");
        s.feed(b"$ ");
        v.push(s);
    }
    println!("MEASURE rss_50_idle_screens_kib +{}", rss_kib() - before);
    let mem: u64 = v.iter().map(|s| s.memory()).sum();
    println!("MEASURE ghostty_resident_50 {} KiB", mem / 1024);
    let before = rss_kib();
    let mut s = Screen::new(120, 40, 5 << 20, "ghostty");
    for i in 0..10_000 {
        s.feed(format!("history line {i} with some text to make it realistic\r\n").as_bytes());
    }
    println!("MEASURE rss_10k_history_kib +{} history_lines={}", rss_kib() - before, s.history_lines());
    let t = std::time::Instant::now();
    let p = s.paint(10_000, b"");
    println!("MEASURE paint_10k {:?} {} bytes", t.elapsed(), p.len());
    let t = std::time::Instant::now();
    let p = s.paint(0, b"");
    println!("MEASURE paint_0 {:?} {} bytes", t.elapsed(), p.len());
    let t = std::time::Instant::now();
    let snap = s.snapshot().unwrap();
    println!("MEASURE snapshot {:?} {} bytes", t.elapsed(), snap.len());
    let t = std::time::Instant::now();
    let r = Screen::restore(&snap, 5 << 20, "x").unwrap();
    println!("MEASURE restore {:?} history_lines={}", t.elapsed(), r.history_lines());
    let t = std::time::Instant::now();
    let h = s.history_vt(0, 409);
    println!("MEASURE history_chunk_409 {:?} {} bytes", t.elapsed(), h.len());
}

/// The Telegram bridge's screen text: the last rows of history and the screen, plain, oldest first.
#[test]
fn tail_text_is_the_end_of_history_and_the_screen() {
    let mut s = screen(20, 4);
    for i in 0..30 {
        s.feed(format!("\x1b[1mline {i}\x1b[0m\r\n").as_bytes());
    }
    s.feed(b"$ ");
    let t = s.tail_text(5);
    assert_eq!(t.first().map(String::as_str), Some("line 22"), "{t:?}");
    assert_eq!(t.last().map(String::as_str), Some("$"), "{t:?}");
    assert!(t.iter().all(|l| !l.contains('\x1b')), "plain text");
    assert_eq!(s.tail_text(0).len(), 4, "the screen alone");
    // A long line soft-wrapped on the screen is one line.
    let mut w = screen(10, 4);
    w.feed(b"abcdefghijklmnop\r\n");
    assert_eq!(w.tail_text(10)[0], "abcdefghijklmnop");
    // A full-screen program: its screen only.
    s.feed(b"\x1b[?1049h\x1b[Hfull screen");
    assert_eq!(s.tail_text(100), vec!["full screen".to_string()]);
}
