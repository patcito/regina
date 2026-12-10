use super::*;

#[test]
fn continuation_restores_split_sequences_and_long_strings_resume_at_ground() {
    for prefix in [b"\x1b_Gm=1;AAAA".as_slice(), b"\x1b]2;title", b"\x1bP+q544", b"\x1b[31", b"\xf0\x9f"] {
        let mut screen = Terminal::new(80, 24, 1 << 20);
        screen.write(prefix);
        assert_eq!(screen.continuation().unwrap(), prefix);
    }
    let mut screen = Terminal::new(80, 24, 1 << 20);
    screen.write(b"\x1b_Gm=1;");
    screen.write(&vec![b'A'; CONTINUATION_MAX_BYTES]);
    assert!(screen.continuation().is_none());
    assert_eq!(screen.write_until_ground(b"AAAA"), None);
    assert_eq!(screen.write_until_ground(b"AA\x1b\\\x1b_Gm=1;BBBB"), Some(4));
    assert_eq!(screen.continuation(), Some(Vec::new()));
}

#[test]
fn display_changes_report_to_subscribers_and_queries_use_the_latest_facts() {
    let mut t = Terminal::new(80, 24, 0);
    t.write(b"\x1b[?2031h");
    t.take_responses(); // Enabling reporting may itself report the current scheme.
    t.set_display(Some([1, 2, 3]), Some([255; 3]), Some([4, 5, 6]), Some((9, 18)));
    assert_eq!(t.take_responses(), b"\x1b[?997;2n", "dark to light");
    t.set_display(None, Some([0; 3]), None, None);
    assert_eq!(t.take_responses(), b"\x1b[?997;1n", "light to dark");

    // Mode 2031 also tells subscribers to re-query colors within the same scheme.
    t.set_display(Some([7, 8, 9]), None, None, None);
    assert_eq!(t.take_responses(), b"\x1b[?997;1n", "foreground changed");
    t.set_display(None, None, Some([10, 11, 12]), None);
    assert_eq!(t.take_responses(), b"\x1b[?997;1n", "cursor changed");
    t.set_display(Some([7, 8, 9]), Some([0; 3]), Some([10, 11, 12]), Some((10, 20)));
    t.set_display(None, None, None, None);
    assert!(t.take_responses().is_empty(), "repeated colors and cell size are silent");

    t.write(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07\x1b[?996n\x1b[16t");
    assert_eq!(
        t.take_responses(),
        b"\x1b]10;rgb:0707/0808/0909\x07\x1b]11;rgb:0000/0000/0000\x07\x1b]12;rgb:0a0a/0b0b/0c0c\x07\x1b[?997;1n\x1b[6;20;10t"
    );
}

#[test]
fn display_changes_do_not_report_without_a_subscription() {
    let mut t = Terminal::new(80, 24, 0);
    t.set_display(None, Some([255; 3]), None, None);
    assert!(t.take_responses().is_empty());
    t.write(b"\x1b[?2031h\x1b[?2031l");
    t.take_responses();
    t.set_display(None, Some([0; 3]), None, None);
    assert!(t.take_responses().is_empty(), "disabled subscription stays silent");
}

#[test]
fn a_repaint_into_a_dirty_viewer_turns_off_modes_the_screen_no_longer_has() {
    let mut viewer = Terminal::new(40, 10, 0);
    viewer.write(b"\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?1004h");
    let screen = Terminal::new(40, 10, 0);
    viewer.write(&screen.paint(0));
    for mode in [1000, 1006, 2004, 1004] {
        assert!(!viewer.dec_mode(mode), "mode {mode} left on");
    }
    let mut mouse = Terminal::new(40, 10, 0);
    mouse.write(b"\x1b[?1000h");
    viewer.write(&mouse.paint(0));
    assert!(viewer.dec_mode(1000), "and the screen's own modes come back");
}

#[test]
fn parses_reads_and_round_trips_a_snapshot() {
    let mut t = Terminal::new(20, 3, 1 << 20);
    for i in 0..10 {
        t.write(format!("line {i}\r\n").as_bytes());
    }
    let text = t.plain_text();
    assert!(text.contains("line 0") && text.contains("line 9"), "{text:?}");

    // Snapshot taken in the middle of an escape sequence finishes it after restore.
    t.write(b"\x1b[3");
    let snap = t.snapshot().unwrap();
    let mut back = Terminal::restore(&snap, 1 << 20).unwrap();
    back.write(b"1mred\x1b[0m");
    assert_eq!(back.size(), (20, 3));
    let text = back.plain_text();
    assert!(text.contains("line 0") && text.contains("red"), "{text:?}");
    assert!(!text.contains("1mred"), "{text:?}");

    t.write(b"m\x1b[?1049h");
    assert!(t.alt_screen());
    assert!(Terminal::restore(b"garbage", 1 << 20).is_none());
}

#[test]
fn a_painted_terminal_looks_the_same_on_a_fresh_one() {
    let mut t = Terminal::new(30, 4, 1 << 20);
    for i in 0..8 {
        t.write(format!("\x1b[31mline {i}\x1b[0m\r\n").as_bytes());
    }
    t.write(b"\x1b]2;my title\x07\x1b[?2026h\x1b[?1004hprompt> ");
    let mut fresh = Terminal::new(30, 4, 1 << 20);
    fresh.write(&t.paint(3));
    let screen = |t: &Terminal| t.plain_text().lines().rev().take(4).map(String::from).collect::<Vec<_>>();
    assert_eq!(screen(&fresh), screen(&t));
    assert!(fresh.plain_text().contains("line 2"), "{:?}", fresh.plain_text());
    assert!(!fresh.plain_text().contains("line 1\n"), "history beyond 3 lines");
    assert_eq!(fresh.title(), "my title");
    assert!(fresh.dec_mode(1004));
    assert!(!fresh.dec_mode(2026), "synchronized output must not be replayed");

    let mut alt = Terminal::new(30, 4, 1 << 20);
    alt.write(b"main\r\n\x1b[?1049h\x1b[2;3Hfull screen");
    let mut fresh = Terminal::new(30, 4, 1 << 20);
    fresh.write(&alt.paint(10));
    assert!(fresh.alt_screen());
    assert!(fresh.plain_text().contains("full screen"));
}

#[test]
fn attaching_on_alternate_screen_preserves_primary_when_the_program_exits() {
    for mode in [47, 1047, 1049] {
        for history in [0, 3] {
            let mut source = Terminal::new(30, 4, 1 << 20);
            for i in 0..8 {
                source.write(format!("line {i}\r\n").as_bytes());
            }
            source.write(format!("\x1b[31mprompt> \x1b[?{mode}h\x1b[2;3HALT").as_bytes());
            source.write(b"\x1b[");
            let before = source.snapshot().unwrap();
            let mut viewer = Terminal::new(30, 4, 1 << 20);
            viewer.write(b"stale primary\x1b[?1049hSTALE ALT");
            viewer.write(&source.paint(history));
            assert_eq!(source.snapshot().unwrap(), before, "painting must not change the live terminal");
            assert_eq!(viewer.screen_rows(), source.screen_rows());
            viewer.write(&source.continuation().unwrap());
            source.write(b"0m");
            viewer.write(b"0m");
            let exit = format!("\x1b[?{mode}lafter\r\n");
            source.write(exit.as_bytes());
            viewer.write(exit.as_bytes());
            assert_eq!(viewer.screen_rows(), source.screen_rows(), "mode {mode}, history {history}");
            if history > 0 {
                assert!(viewer.plain_text().contains("line 3"), "primary history must also be replayed");
            } else {
                assert!(!viewer.plain_text().contains("line 3"), "history zero must not replay scrollback");
            }
        }
    }
}

#[test]
fn the_primary_screens_pen_margins_and_charset_stay_out_of_the_alternate_replay() {
    let mut source = Terminal::new(30, 6, 1 << 20);
    // Red pen, a 2-4 scroll region and DEC line drawing on the primary screen.
    source.write(b"one\r\ntwo\r\n\x1b[31m\x1b[2;4r\x1b(0\x1b[?1049h\x1b[0m\x1b(B\x1b[r\x1b[Hqwerty\r\na\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng");
    let mut viewer = Terminal::new(30, 6, 1 << 20);
    viewer.write(&source.paint(0));
    assert_eq!(viewer.screen_rows(), source.screen_rows());
    assert_eq!(viewer.format(ffi::FORMAT_VT, None, false), source.format(ffi::FORMAT_VT, None, false));
    for t in [&mut source, &mut viewer] {
        t.write(b"\x1b[?1049lx\r\ny\r\nz");
    }
    assert_eq!(viewer.screen_rows(), source.screen_rows());
    assert_eq!(viewer.format(ffi::FORMAT_VT, None, false), source.format(ffi::FORMAT_VT, None, false));
}

#[test]
fn repaint_uses_the_active_screen_not_stale_alternate_screen_modes() {
    let mut t = Terminal::new(30, 4, 1 << 20);
    t.write(b"main\r\n\x1b[?47h\x1b[?1049hALT\x1b[?1049lDONE");
    assert!(!t.alt_screen());
    let mut fresh = Terminal::new(30, 4, 1 << 20);
    fresh.write(&t.paint(10));
    assert!(!fresh.alt_screen());
    assert_eq!(fresh.screen_rows(), t.screen_rows());

    for enter in [47, 1047, 1049] {
        for exit in [None, Some(47), Some(1047), Some(1049)] {
            let mut t = Terminal::new(30, 4, 1 << 20);
            t.write(format!("main\r\n\x1b[?{enter}h\x1b[2;3HALT").as_bytes());
            if let Some(exit) = exit {
                t.write(format!("\x1b[?{exit}lDONE").as_bytes());
            }
            let paint = t.paint(10);
            for viewer_mode in [None, Some(47), Some(1047), Some(1049)] {
                let mut viewer = Terminal::new(30, 4, 1 << 20);
                if let Some(mode) = viewer_mode {
                    viewer.write(format!("old main\x1b[?{mode}hOLD ALT").as_bytes());
                }
                viewer.write(&paint);
                let case = (enter, exit, viewer_mode);
                assert_eq!(viewer.alt_screen(), t.alt_screen(), "{case:?}");
                assert_eq!(viewer.screen_rows(), t.screen_rows(), "{case:?}");
                assert!(!viewer.dec_mode(47), "{case:?}");
                assert!(!viewer.dec_mode(1047), "{case:?}");
                assert_eq!(viewer.dec_mode(1049), t.alt_screen(), "{case:?}");
            }
        }
    }
}

#[test]
fn program_status_reports_and_title_changes_reach_us() {
    let mut t = Terminal::new(80, 24, 1 << 20);
    t.write(b"\x1b]7501;state=working:app=claude-code:progress=40\x1b\\");
    t.write(b"\x1b]7501;state=blocked:kind=permission:id=a/b:msg=QXBwbHk/\x07");
    t.write(b"\x1b]7501;state=clear\x1b\\\x1b]7501;state=bogus\x1b\\");
    let reports = t.take_status_reports();
    assert_eq!(reports.len(), 3, "{reports:?}");
    assert_eq!((reports[0].state, reports[0].progress, reports[0].app.as_str()), ("working", Some(40), "claude-code"));
    assert_eq!(
        (reports[1].kind, reports[1].id.as_str(), reports[1].message.as_str()),
        (Some("permission"), "a/b", "Apply?")
    );
    assert_eq!(reports[2].state, "clear");
    // A program asking whether we support the protocol gets an answer.
    t.write(b"\x1b]7501;?\x1b\\");
    assert!(String::from_utf8_lossy(&t.take_responses()).starts_with("\x1b]7501;?"));

    assert!(!t.take_title_changed());
    t.write(b"\x1b]2;hi\x07");
    assert!(t.take_title_changed());
}

#[test]
fn wheel_notches_follow_the_programs_mouse_mode_and_rows_keep_their_width() {
    let mut t = Terminal::new(20, 4, 1 << 20);
    assert!(t.wheel(true).is_empty(), "no mouse reports asked for");
    t.write(b"\x1b[?1049h\x1b[?1000h\x1b[?1006h");
    assert_eq!(String::from_utf8_lossy(&t.wheel(true)), "\x1b[<64;11;3M");
    assert_eq!(String::from_utf8_lossy(&t.wheel(false)), "\x1b[<65;11;3M");
    t.write(b"hello\r\nworld  \x1b[2;19H\xe2\x94\x82");
    let rows = t.screen_rows();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0], format!("{:<20}", "hello"));
    assert!(rows[1].starts_with("world") && rows[1].chars().nth(18) == Some('│'), "{:?}", rows[1]);
    assert!(rows.iter().all(|r| r.chars().count() == 20));
}

#[test]
fn answers_queries_like_ghostty_with_viewer_facts() {
    let mut t = Terminal::new(80, 24, 1 << 20);
    t.set_xtversion("WezTerm 20240203");
    t.set_display(Some([1, 2, 3]), Some([0xff, 0xff, 0xff]), None, Some((9, 18)));
    let ask = |t: &mut Terminal, q: &[u8]| {
        t.write(q);
        String::from_utf8_lossy(&t.take_responses()).into_owned()
    };
    assert_eq!(ask(&mut t, b"\x1b[c"), "\x1b[?62;22c");
    assert_eq!(ask(&mut t, b"\x1b[>c"), "\x1b[>1;10;0c");
    assert!(ask(&mut t, b"\x1b[>q").contains("WezTerm 20240203"));
    assert_eq!(ask(&mut t, b"\x1b[3;5H\x1b[6n"), "\x1b[3;5R");
    assert!(ask(&mut t, b"\x1b]11;?\x07").contains("rgb:ffff/ffff/ffff"));
    assert!(ask(&mut t, b"\x1b]10;?\x07").contains("rgb:0101/0202/0303"));
    assert_eq!(ask(&mut t, b"\x1b[?996n"), "\x1b[?997;2n", "light background");
    assert_eq!(ask(&mut t, b"\x1b[16t"), "\x1b[6;18;9t");
    assert_eq!(ask(&mut t, b"\x1b[18t"), "\x1b[8;24;80t");
    assert_eq!(ask(&mut t, b"\x1b[?2004$p"), "\x1b[?2004;2$y");
    assert_eq!(ask(&mut t, b"\x1b[?u"), "\x1b[?0u");
}

#[test]
fn grapheme_clustering_is_on_like_ghostty() {
    let mut t = Terminal::new(10, 2, 0);
    t.write(b"\x1b[?2027$p");
    assert_eq!(String::from_utf8_lossy(&t.take_responses()), "\x1b[?2027;1$y");
    t.write("\u{270d}\u{fe0f}!".as_bytes());
    assert_eq!(t.plain_text().trim_end(), "\u{270d}\u{fe0f}!");
    t.write(b"\x1bc");
    assert!(t.dec_mode(2027), "a reset keeps it on");
}

#[test]
fn a_replay_carries_the_text_and_colors_but_not_the_programs_modes_or_title() {
    let mut old = Terminal::new(80, 24, 1 << 20);
    old.write(b"\x1b[?1000h\x1b[?2004h\x1b]2;old title\x1b\\");
    for i in 0..30 {
        old.write(format!("line-{i}\r\n").as_bytes());
    }
    old.write(b"\x1b[38;2;255;0;0mred\x1b[0m\r\n\r\n");
    let replay = old.replay();
    assert!(String::from_utf8_lossy(&replay).contains("255;0;0"), "{:?}", String::from_utf8_lossy(&replay));
    let mut new = Terminal::new(80, 24, 1 << 20);
    new.write(&replay);
    let text = new.plain_text();
    assert!(text.contains("line-0") && text.contains("line-29") && text.trim_end().ends_with("red"), "{text:?}");
    assert!(!new.dec_mode(1000) && !new.dec_mode(2004) && new.title().is_empty());
}

#[test]
fn a_replay_of_a_full_screen_program_keeps_what_it_hid_then_its_last_frame() {
    let mut old = Terminal::new(80, 24, 1 << 20);
    old.write(b"$ agent\r\n\x1b[?1049h\x1b[Hlast-frame");
    let mut new = Terminal::new(80, 24, 1 << 20);
    new.write(&old.replay());
    let text = new.plain_text();
    assert!(
        !new.alt_screen() && text.find("$ agent") < text.find("last-frame") && text.contains("$ agent"),
        "{text:?}"
    );
}

#[test]
fn styled_text_matches_plain_text_line_for_line_and_keeps_styles_per_line() {
    let mut t = Terminal::new(10, 4, 1 << 20);
    t.write(b"\x1b[1;31mred bold\r\nstill red\x1b[0m\r\n\r\nplain <&>\r\n");
    t.write(b"a long line wraps here\r\nlast");
    let (plain, styled) = (t.plain_text(), t.styled_text());
    let strip = |l: &str| {
        let mut out = String::new();
        let mut chars = l.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                chars.by_ref().find(|c| c.is_ascii_alphabetic());
            } else {
                out.push(c);
            }
        }
        out
    };
    let plain: Vec<&str> = plain.trim_end_matches('\n').lines().collect();
    let styled: Vec<&str> = styled.trim_end_matches('\n').lines().collect();
    assert_eq!(styled.iter().map(|l| strip(l)).collect::<Vec<_>>(), plain);
    assert!(plain.contains(&"a long line wraps here"), "soft wraps joined: {plain:?}");
    assert!(
        styled[1].starts_with("\x1b[0m\x1b[1m\x1b[38;5;1mstill red"),
        "each line opens its own style: {:?}",
        styled[1]
    );
    assert!(styled.iter().all(|l| !l.contains('\r')));
}

#[test]
fn a_streamed_snapshot_restores_screen_history_modes_facts_and_half_a_sequence() {
    let mut t = Terminal::new(30, 4, 1 << 20);
    for i in 0..50 {
        t.write(format!("\x1b[32mline {i}\x1b[0m\r\n").as_bytes());
    }
    t.write(b"\x1b]2;parked\x07\x1b[?2004h\x1b[?1h\x1b[>1u\x1b[?1000h\x1b[?1006h");
    t.set_xtversion("rgn test");
    t.set_display(Some([1, 2, 3]), Some([250, 250, 250]), Some([4, 5, 6]), Some((7, 14)));
    t.write(b"\x1b[3"); // half a sequence: the snapshot must carry it
    let mut bytes = Vec::new();
    t.encode_to(&mut bytes).unwrap();
    let facts = t.facts();
    let mut back = Terminal::decode_from(&mut bytes.as_slice(), &facts, None).unwrap();
    assert!(back.take_responses().is_empty(), "restoring tells the program nothing");
    assert_eq!(back.plain_text(), t.plain_text());
    assert_eq!(back.screen_rows(), t.screen_rows());
    assert_eq!(back.title(), "parked");
    assert_eq!(back.continuation(), t.continuation());
    for mode in [2004, 1, 1000, 1006] {
        assert!(back.dec_mode(mode), "mode {mode}");
    }
    assert_eq!(back.encode_key(5, 2, "", 'c' as u32), t.encode_key(5, 2, "", 'c' as u32), "kitty keyboard");
    assert_eq!(back.wheel(true), t.wheel(true), "mouse mode and cell size");
    assert_eq!(back.facts(), facts);
    let mut finished = Terminal::decode_from(&mut bytes.as_slice(), &facts, None).unwrap();
    finished.write(b"1mred");
    assert!(finished.plain_text().contains("red") && !finished.plain_text().contains("1mred"));
    for q in [b"\x1b[>q".as_slice(), b"\x1b]11;?\x07", b"\x1b[16t", b"\x1b[?996n"] {
        t.write(q);
        back.write(q);
        assert_eq!(back.take_responses(), t.take_responses(), "answer to {q:?}");
    }
}

#[test]
fn a_partial_restore_has_the_screen_and_only_the_history_asked_for() {
    let mut t = Terminal::new(20, 3, 64 << 20);
    for i in 0..20_000 {
        t.write(format!("line {i}\r\n").as_bytes());
    }
    let mut bytes = Vec::new();
    t.encode_to(&mut bytes).unwrap();
    let screen = Terminal::decode_from(&mut bytes.as_slice(), &t.facts(), Some(0)).unwrap();
    assert_eq!(screen.screen_rows(), t.screen_rows());
    assert!(!screen.plain_text().contains("line 0\n"), "no old history was decoded");
    let some = Terminal::decode_from(&mut bytes.as_slice(), &t.facts(), Some(10)).unwrap();
    assert_eq!(some.paint(10), t.paint(10), "a viewer asking for 10 lines gets the same paint");
    // Cut short or tampered: nothing comes back.
    assert!(Terminal::decode_from(&mut &bytes[..bytes.len() - 1], &t.facts(), None).is_none());
    let mut bad = bytes.clone();
    let mid = bad.len() / 2;
    bad[mid] ^= 1;
    assert!(Terminal::decode_from(&mut bad.as_slice(), &t.facts(), None).is_none());
}

#[test]
fn history_rows_come_out_in_chunks_that_reassemble_newest_first() {
    let mut t = Terminal::new(30, 4, 1 << 20);
    for i in 0..20 {
        t.write(format!("\x1b[3{}mline {i}\x1b[0m\r\n", i % 7 + 1).as_bytes());
    }
    t.write(&[b'w'; 45]); // one line soft-wrapped over two rows
    t.write(b"\r\n\r\n\r\n\r\nprompt> ");
    let lines = t.history_lines();
    assert!(lines >= 21, "{lines}");
    let whole = t.history_vt(0, lines);
    assert!(whole.windows(9).any(|w| w == b"\x1b[38;5;1m"), "colors kept: {whole:?}");
    let mut chunks = Vec::new();
    let mut to = lines;
    while to > 0 {
        let from = to.saturating_sub(3);
        chunks.push(t.history_vt(from, to)); // newest first
        to = from;
    }
    let rows = |vt: &[u8]| {
        let mut v = Terminal::new(30, lines as u16, 1 << 20);
        v.write(vt);
        v.screen_rows()
    };
    let mut joined = Vec::new();
    for (i, chunk) in chunks.iter().rev().enumerate() {
        if i > 0 {
            joined.extend(b"\r\n");
        }
        joined.extend(chunk);
    }
    assert_eq!(rows(&joined), rows(&whole), "chunks prepend into the same rows");
    let shown = rows(&whole);
    assert_eq!(shown[0].trim_end(), "line 0");
    assert_eq!(shown[20].trim_end(), "w".repeat(30), "a wrapped row is one row");
    assert_eq!(shown[21].trim_end(), "w".repeat(15));
    assert!(t.history_vt(lines, lines + 5).is_empty());
    assert!(t.primary().is_none());

    t.write(b"\x1b[?1049hFULL");
    assert_eq!(t.history_lines(), lines, "a full-screen app hides the primary history, still there");
    let primary = t.primary().unwrap();
    assert!(!primary.alt_screen() && t.alt_screen());
    assert_eq!(rows(&primary.history_vt(0, lines)), shown);
}

#[test]
fn an_anchor_keeps_its_row_while_output_scrolls_and_is_lost_when_dropped() {
    let mut t = Terminal::new(20, 3, 64 << 10);
    for i in 0..10 {
        t.write(format!("row {i}\r\n").as_bytes());
    }
    let top = t.history_lines();
    let mut anchor = t.anchor(top - 1).unwrap();
    let row = |t: &Terminal, y: u32| String::from_utf8_lossy(&t.history_vt(y, y + 1)).replace("\x1b[0m", "");
    let marked = row(&t, top - 1);
    t.write(b"more\r\nand more\r\n");
    let now = anchor.history_row().unwrap();
    assert_eq!(now, t.history_lines() - 3, "two rows scrolled in below it");
    assert_eq!(row(&t, now), marked);
    assert!(anchor.set(&t, 0));
    assert_eq!(anchor.history_row(), Some(0));
    for i in 0..50_000 {
        t.write(format!("flood {i} {}\r\n", "y".repeat(15)).as_bytes());
    }
    assert_eq!(anchor.history_row(), None, "the scrollback limit dropped its row");
    drop(t);
    drop(anchor); // after its terminal: still fine
}

#[test]
fn behind_a_full_screen_app_the_screens_copy_leaves_the_history_out() {
    let mut t = Terminal::new(40, 5, 64 << 20);
    for i in 0..20_000 {
        t.write(format!("\x1b[32mline {i}\x1b[0m\r\n").as_bytes());
    }
    t.write(b"\x1b[?1049h\x1b[3;4HFULL \x1b[1mSCREEN");
    let full = t.primary().unwrap();
    let (mut copy, rows) = t.screens().unwrap();
    assert_eq!(rows as u32, full.history_lines(), "the main screen's history, counted");
    assert_eq!(t.history_lines(), full.history_lines());
    assert_eq!(copy.screen_rows(), t.screen_rows());
    copy.write(b"\x18\x1b[?1049l");
    assert_eq!(copy.screen_rows(), full.screen_rows(), "the hidden main screen came along");
    assert!(copy.history_lines() < 1000, "but not its history: {}", copy.history_lines());
    // A screen-only paint behind the app is what it was with the whole copy.
    let mut a = Terminal::new(40, 5, 1 << 20);
    a.write(&t.paint(0));
    assert_eq!(a.screen_rows(), t.screen_rows());
    a.write(b"\x1b[?1049l");
    assert_eq!(a.screen_rows(), full.screen_rows());
    assert!(!a.plain_text().contains("line 100\n"), "no history in a paint without history");
}

#[test]
fn shifted_printable_keys_send_literal_text_in_kitty_disambiguate_and_full_csi_u_in_report_all() {
    // GhosttyKey values: Digit1=7, KeyA=20, KeyC=22, Semicolon=49, Slash=50, Enter=58, Space=63.
    const SHIFT: u16 = 1;
    const CTRL: u16 = 2;
    const ALT: u16 = 4;

    let mut t = Terminal::new(80, 24, 0);

    // Flags = 0 (legacy / bash)
    assert_eq!(t.encode_key(49, SHIFT, ":", ';' as u32), b":");
    assert_eq!(t.encode_key(50, SHIFT, "?", '/' as u32), b"?");
    assert_eq!(t.encode_key(7, SHIFT, "!", '1' as u32), b"!");
    assert_eq!(t.encode_key(20, SHIFT, "A", 'a' as u32), b"A");
    assert_eq!(t.encode_key(22, CTRL, "", 'c' as u32), b"\x03");
    assert_eq!(t.encode_key(49, ALT | SHIFT, ":", ';' as u32), b"\x1b:");

    // Flags = 1 (disambiguate — vi / vim / nvim)
    t.write(b"\x1b[>1u");
    assert_eq!(t.encode_key(49, SHIFT, ":", ';' as u32), b":");
    assert_eq!(t.encode_key(50, SHIFT, "?", '/' as u32), b"?");
    assert_eq!(t.encode_key(7, SHIFT, "!", '1' as u32), b"!");
    assert_eq!(t.encode_key(20, SHIFT, "A", 'a' as u32), b"A");
    // Non-US layout where shifted char matches its US unshifted codepoint (e.g. German Shift+7 -> '/').
    assert_eq!(t.encode_key(50, SHIFT, "/", '/' as u32), b"/");
    // Non-printable / space keys with Shift remain disambiguated.
    assert_eq!(t.encode_key(58, SHIFT, "", 0), b"\x1b[13;2u");
    assert_eq!(t.encode_key(63, SHIFT, " ", ' ' as u32), b"\x1b[32;2u");
    assert_eq!(t.encode_key(22, CTRL, "", 'c' as u32), b"\x1b[99;5u");
    assert_eq!(t.encode_key(49, ALT | SHIFT, ":", ';' as u32), b"\x1b[59;4u");

    // Flags = 5 (disambiguate + report_alternates)
    t.write(b"\x1b[=5u");
    assert_eq!(t.encode_key(49, SHIFT, ":", ';' as u32), b":");
    assert_eq!(t.encode_key(50, SHIFT, "?", '/' as u32), b"?");
    assert_eq!(t.encode_key(7, SHIFT, "!", '1' as u32), b"!");
    assert_eq!(t.encode_key(20, SHIFT, "A", 'a' as u32), b"A");
    assert_eq!(t.encode_key(22, CTRL, "", 'c' as u32), b"\x1b[99;5u");
    assert_eq!(t.encode_key(49, ALT | SHIFT, ":", ';' as u32), b"\x1b[59:58;4u");

    // Flags = 8 (report_all_keys_as_escape_codes)
    t.write(b"\x1b[=8u");
    assert_eq!(t.encode_key(49, SHIFT, ":", ';' as u32), b"\x1b[59;2u");
    assert_eq!(t.encode_key(50, SHIFT, "?", '/' as u32), b"\x1b[47;2u");
    assert_eq!(t.encode_key(7, SHIFT, "!", '1' as u32), b"\x1b[49;2u");
    assert_eq!(t.encode_key(20, SHIFT, "A", 'a' as u32), b"\x1b[97;2u");
    assert_eq!(t.encode_key(22, CTRL, "", 'c' as u32), b"\x1b[99;5u");
    assert_eq!(t.encode_key(49, ALT | SHIFT, ":", ';' as u32), b"\x1b[59;4u");

    // Flags = 31 (all Kitty flags: disambiguate + events + alternates + report_all + associated_text)
    t.write(b"\x1b[=31u");
    assert_eq!(t.encode_key(49, SHIFT, ":", ';' as u32), b"\x1b[59:58;2;58u");
    assert_eq!(t.encode_key(50, SHIFT, "?", '/' as u32), b"\x1b[47:63;2;63u");
    assert_eq!(t.encode_key(7, SHIFT, "!", '1' as u32), b"\x1b[49:33;2;33u");
    assert_eq!(t.encode_key(20, SHIFT, "A", 'a' as u32), b"\x1b[97:65;2;65u");
    assert_eq!(t.encode_key(22, CTRL, "", 'c' as u32), b"\x1b[99;5u");
    assert_eq!(t.encode_key(49, ALT | SHIFT, ":", ';' as u32), b"\x1b[59:58;4u");
}
