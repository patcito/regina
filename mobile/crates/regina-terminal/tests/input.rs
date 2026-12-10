//! Input encoding through the real libghostty key and mouse encoders: what
//! each key, accessory key, paste and touch sends, in every mode a program
//! can ask for.

use std::time::Instant;

use regina_frame::msg::{Button, KeyAction, MouseAction, Msg, mods};
use regina_terminal::keys::{self, GHOSTTY_KEYS};
use regina_terminal::{RecordingLink, Sent, Settings, StreamEvent, TerminalSession};

fn session(modern: bool) -> TerminalSession<RecordingLink> {
    let mut s = TerminalSession::new(80, 24, RecordingLink::new(modern), Settings::default()).unwrap();
    s.link_mut().take();
    s
}

fn out(s: &mut TerminalSession<RecordingLink>) -> Vec<u8> {
    let bytes = s.link().input();
    s.link_mut().take();
    bytes
}

fn program(s: &mut TerminalSession<RecordingLink>, vt: &[u8]) {
    s.ingest(StreamEvent::Data(vt.to_vec()), Instant::now());
    s.link_mut().take();
}

fn key(s: &mut TerminalSession<RecordingLink>, code: &str, key: &str, m: u16) -> Vec<u8> {
    s.key(code, key, m, KeyAction::Down, Instant::now());
    out(s)
}

/// The GhosttyKey table is the linked library's: every name at its value.
#[test]
fn the_key_table_is_the_librarys() {
    let m = regina_vt::type_manifest();
    let at = m.find("\"GhosttyKey\":").expect("GhosttyKey in the manifest");
    let obj = &m[at..at + m[at..].find('}').unwrap()];
    let snake = |code: &str| -> String {
        if let Some(l) = code.strip_prefix("Key").filter(|l| l.len() == 1) {
            return l.to_string();
        }
        if code.len() <= 3 && code.starts_with('F') && code[1..].chars().all(|c| c.is_ascii_digit()) {
            return code.to_string();
        }
        let mut s = String::new();
        let mut prev: Option<char> = None;
        for c in code.chars() {
            let boundary = match prev {
                Some(p) => (c.is_ascii_uppercase() && !p.is_ascii_uppercase()) || (c.is_ascii_digit() && !p.is_ascii_digit()),
                None => false,
            };
            if boundary {
                s.push('_');
            }
            s.push(c.to_ascii_uppercase());
            prev = Some(c);
        }
        s
    };
    for (i, code) in GHOSTTY_KEYS.iter().enumerate() {
        let name = snake(code);
        assert!(obj.contains(&format!("\"{name}\":{i},")) || obj.ends_with(&format!("\"{name}\":{i}")), "{code} ({name}) is not {i}");
    }
    let values = &obj[obj.find("\"values\":{").expect("values") + 10..];
    let count = values.matches("\":").count();
    assert_eq!(count, GHOSTTY_KEYS.len() + 1, "the library has keys this table lacks (+ MAX_VALUE)");
}

#[test]
fn legacy_keys_send_what_xterm_does() {
    let mut s = session(true);
    let table: &[(&str, &str, u16, &[u8])] = &[
        ("KeyA", "a", 0, b"a"),
        ("KeyA", "A", mods::SHIFT, b"A"),
        ("KeyC", "c", mods::CTRL, b"\x03"),
        ("KeyB", "b", mods::ALT, b"\x1bb"),
        ("Enter", "Enter", 0, b"\r"),
        ("Backspace", "Backspace", 0, b"\x7f"),
        ("Tab", "Tab", 0, b"\t"),
        ("Tab", "Tab", mods::SHIFT, b"\x1b[Z"),
        ("Escape", "Escape", 0, b"\x1b"),
        ("ArrowUp", "ArrowUp", 0, b"\x1b[A"),
        ("ArrowLeft", "ArrowLeft", mods::CTRL, b"\x1b[1;5D"),
        ("Home", "Home", 0, b"\x1b[H"),
        ("End", "End", 0, b"\x1b[F"),
        ("PageUp", "PageUp", 0, b"\x1b[5~"),
        ("Delete", "Delete", 0, b"\x1b[3~"),
        ("F1", "F1", 0, b"\x1bOP"),
        ("F5", "F5", 0, b"\x1b[15~"),
        ("F12", "F12", 0, b"\x1b[24~"),
        ("Space", " ", mods::CTRL, b"\x00"),
    ];
    for (code, k, m, want) in table {
        assert_eq!(key(&mut s, code, k, *m), *want, "{code} {k:?} mods {m}");
    }
    // Without a code (a soft keyboard's named key) the name finds it.
    assert_eq!(key(&mut s, "", "Enter", 0), b"\r");
    assert_eq!(key(&mut s, "", "ArrowDown", 0), b"\x1b[B");
    // A key release sends nothing outside the Kitty protocol.
    s.key("KeyA", "a", 0, KeyAction::Up, Instant::now());
    assert_eq!(out(&mut s), b"");
}

#[test]
fn application_cursor_and_keypad_modes_change_the_arrows() {
    let mut s = session(true);
    program(&mut s, b"\x1b[?1h");
    assert_eq!(key(&mut s, "ArrowUp", "ArrowUp", 0), b"\x1bOA");
    assert_eq!(key(&mut s, "Home", "Home", 0), b"\x1bOH");
    program(&mut s, b"\x1b[?1l");
    assert_eq!(key(&mut s, "ArrowUp", "ArrowUp", 0), b"\x1b[A");
}

#[test]
fn the_kitty_keyboard_protocol_is_honoured() {
    let mut s = session(true);
    // Disambiguate escape codes (flag 1).
    program(&mut s, b"\x1b[>1u");
    assert_eq!(key(&mut s, "Escape", "Escape", 0), b"\x1b[27u");
    assert_eq!(key(&mut s, "KeyC", "c", mods::CTRL), b"\x1b[99;5u");
    assert_eq!(key(&mut s, "KeyA", "a", 0), b"a", "plain text stays text");
    // Report event types (flag 2) too: a release is reported.
    program(&mut s, b"\x1b[=3u");
    s.key("KeyA", "a", 0, KeyAction::Up, Instant::now());
    assert_eq!(out(&mut s), b"\x1b[97;1:3u");
    // Popped: legacy again.
    program(&mut s, b"\x1b[<u\x1b[<u");
    assert_eq!(key(&mut s, "Escape", "Escape", 0), b"\x1b");
    // The frame says when the protocol is on.
    program(&mut s, b"\x1b[>1u");
    assert!(s.frame().mode(regina_frame::frame::modes::KITTY_KEYBOARD));
}

#[test]
fn shifted_keys_work_across_kitty_modes_and_modify_other_keys() {
    let mut s = session(true);
    let now = Instant::now();

    let shifted_cases: &[(&str, &str, &[u8], &[u8])] = &[
        ("Semicolon", ":", b"\x1b[59;2u", b"\x1b[59:58;2;58u"),
        ("Slash", "?", b"\x1b[47;2u", b"\x1b[47:63;2;63u"),
        ("Digit1", "!", b"\x1b[49;2u", b"\x1b[49:33;2;33u"),
        ("KeyA", "A", b"\x1b[97;2u", b"\x1b[97:65;2;65u"),
        ("Quote", "\"", b"\x1b[39;2u", b"\x1b[39:34;2;34u"),
        ("Comma", "<", b"\x1b[44;2u", b"\x1b[44:60;2;60u"),
        ("Period", ">", b"\x1b[46;2u", b"\x1b[46:62;2;62u"),
        ("BracketLeft", "{", b"\x1b[91;2u", b"\x1b[91:123;2;123u"),
        ("BracketRight", "}", b"\x1b[93;2u", b"\x1b[93:125;2;125u"),
        ("Backslash", "|", b"\x1b[92;2u", b"\x1b[92:124;2;124u"),
        ("Backquote", "~", b"\x1b[96;2u", b"\x1b[96:126;2;126u"),
        ("Minus", "_", b"\x1b[45;2u", b"\x1b[45:95;2;95u"),
        ("Equal", "+", b"\x1b[61;2u", b"\x1b[61:43;2;43u"),
    ];

    // Flags = 0 (bash / normal mode)
    for &(code, ch, _, _) in shifted_cases {
        assert_eq!(key(&mut s, code, ch, mods::SHIFT), ch.as_bytes(), "flags=0 {code} {ch:?}");
    }
    assert_eq!(key(&mut s, "KeyC", "c", mods::CTRL), b"\x03");
    assert_eq!(key(&mut s, "Semicolon", ":", mods::ALT | mods::SHIFT), b"\x1b:");

    // Flags = 1 (disambiguate — vi / vim / nvim)
    program(&mut s, b"\x1b[>1u");
    for &(code, ch, _, _) in shifted_cases {
        assert_eq!(key(&mut s, code, ch, mods::SHIFT), ch.as_bytes(), "flags=1 {code} {ch:?}");
    }
    // Typing ":q" with hardware ShiftLeft held on the canvas (Exact desktop path).
    s.msg(&Msg::Key { code: "ShiftLeft".into(), key: "Shift".into(), mods: 0, action: KeyAction::Down }, now);
    s.msg(&Msg::Key { code: "Semicolon".into(), key: ":".into(), mods: mods::SHIFT, action: KeyAction::Down }, now);
    s.msg(&Msg::Key { code: "Semicolon".into(), key: ":".into(), mods: mods::SHIFT, action: KeyAction::Up }, now);
    s.msg(&Msg::Key { code: "ShiftLeft".into(), key: "Shift".into(), mods: 0, action: KeyAction::Up }, now);
    s.msg(&Msg::Key { code: "KeyQ".into(), key: "q".into(), mods: 0, action: KeyAction::Down }, now);
    assert_eq!(out(&mut s), b":q");
    // Soft keyboard text(":q") in vi sends literal ":q".
    s.text(":q", now);
    assert_eq!(out(&mut s), b":q");
    // Non-printable / space keys with Shift stay disambiguated.
    assert_eq!(key(&mut s, "Enter", "Enter", mods::SHIFT), b"\x1b[13;2u");
    assert_eq!(key(&mut s, "Space", " ", mods::SHIFT), b"\x1b[32;2u");
    assert_eq!(key(&mut s, "KeyC", "c", mods::CTRL), b"\x1b[99;5u");
    assert_eq!(key(&mut s, "Semicolon", ":", mods::ALT | mods::SHIFT), b"\x1b[59;4u");

    // Flags = 5 (disambiguate + report_alternates)
    program(&mut s, b"\x1b[=5u");
    for &(code, ch, _, _) in shifted_cases {
        assert_eq!(key(&mut s, code, ch, mods::SHIFT), ch.as_bytes(), "flags=5 {code} {ch:?}");
    }
    assert_eq!(key(&mut s, "KeyC", "c", mods::CTRL), b"\x1b[99;5u");
    assert_eq!(key(&mut s, "Semicolon", ":", mods::ALT | mods::SHIFT), b"\x1b[59:58;4u");

    // Flags = 8 (report_all_keys_as_escape_codes)
    program(&mut s, b"\x1b[=8u");
    for &(code, ch, want8, _) in shifted_cases {
        assert_eq!(key(&mut s, code, ch, mods::SHIFT), want8, "flags=8 {code} {ch:?}");
    }
    assert_eq!(key(&mut s, "KeyC", "c", mods::CTRL), b"\x1b[99;5u");
    assert_eq!(key(&mut s, "Semicolon", ":", mods::ALT | mods::SHIFT), b"\x1b[59;4u");

    // Flags = 31 (all Kitty flags)
    program(&mut s, b"\x1b[=31u");
    for &(code, ch, _, want31) in shifted_cases {
        assert_eq!(key(&mut s, code, ch, mods::SHIFT), want31, "flags=31 {code} {ch:?}");
    }
    assert_eq!(key(&mut s, "KeyC", "c", mods::CTRL), b"\x1b[99;5u");
    assert_eq!(key(&mut s, "Semicolon", ":", mods::ALT | mods::SHIFT), b"\x1b[59:58;4u");

    // Pop Kitty flags and check modifyOtherKeys state 2 (CSI > 4 ; 2 m, used by vim).
    program(&mut s, b"\x1b[<u\x1b[>4;2m");
    assert_eq!(key(&mut s, "Semicolon", ":", mods::SHIFT), b":");
    assert_eq!(key(&mut s, "Slash", "?", mods::SHIFT), b"?");
    assert_eq!(key(&mut s, "Digit1", "!", mods::SHIFT), b"!");
}

#[test]
fn the_soft_keyboard_types_text_through_the_same_keys() {
    let mut s = session(true);
    s.text("ls -la ~/x|y", Instant::now());
    assert_eq!(out(&mut s), b"ls -la ~/x|y");
    s.text("é日本", Instant::now());
    assert_eq!(out(&mut s), "é日本".as_bytes(), "characters with no key go as UTF-8");
    // With the Kitty protocol's "all keys as escapes" a character is its key.
    program(&mut s, b"\x1b[>8u");
    s.text("a", Instant::now());
    assert_eq!(out(&mut s), b"\x1b[97u");
}

#[test]
fn sticky_ctrl_and_alt_from_the_accessory_bar() {
    let mut s = session(true);
    let now = Instant::now();
    s.accessory("ctrl", now);
    assert!(s.frame().mode(regina_frame::frame::modes::CTRL));
    s.text("c", now);
    assert_eq!(out(&mut s), b"\x03", "Ctrl then c is Ctrl+C");
    s.text("c", now);
    assert_eq!(out(&mut s), b"c", "a one-tap Ctrl lets go after one key");
    s.accessory("ctrl", now);
    s.accessory("ctrl", now);
    assert!(s.frame().mode(regina_frame::frame::modes::CTRL_LOCKED));
    s.text("a", now);
    s.text("e", now);
    assert_eq!(out(&mut s), b"\x01\x05", "locked");
    s.accessory("ctrl", now);
    s.accessory("alt", now);
    s.text("b", now);
    assert_eq!(out(&mut s), b"\x1bb");
    // Ctrl with an arrow from the bar.
    s.accessory("ctrl", now);
    s.accessory("left", now);
    assert_eq!(out(&mut s), b"\x1b[1;5D");
    // The bar's own keys.
    for (name, want) in [("esc", &b"\x1b"[..]), ("tab", b"\t"), ("up", b"\x1b[A"), ("|", b"|"), ("~", b"~"), ("f5", b"\x1b[15~"), ("pgdn", b"\x1b[6~")] {
        s.accessory(name, now);
        assert_eq!(out(&mut s), want, "{name}");
    }
}

/// The owner: "in mobile key shortcuts there is no Shift key". The bar's
/// Shift: a tap latches it for the next key, a second tap locks it, a third
/// lets it go, and it combines with the bar's Ctrl and Alt and with every key
/// the bar and the soft keyboard send, encoded as a held Shift would be.
#[test]
fn sticky_shift_from_the_accessory_bar_in_legacy_mode() {
    use regina_frame::frame::modes;
    let mut s = session(true);
    let now = Instant::now();
    s.accessory("shift", now);
    assert!(s.frame().mode(modes::SHIFT) && !s.frame().mode(modes::SHIFT_LOCKED));
    s.accessory("tab", now);
    assert_eq!(out(&mut s), b"\x1b[Z", "Shift+Tab is the back tab");
    assert!(!s.frame().mode(modes::SHIFT), "one tap is one key");
    s.accessory("tab", now);
    assert_eq!(out(&mut s), b"\t");
    for (name, want) in [("up", &b"\x1b[1;2A"[..]), ("left", b"\x1b[1;2D"), ("home", b"\x1b[1;2H"), ("end", b"\x1b[1;2F"), ("pgup", b"\x1b[5;2~"), ("f5", b"\x1b[15;2~")] {
        s.accessory("shift", now);
        s.accessory(name, now);
        assert_eq!(out(&mut s), want, "Shift+{name}");
    }
    // The soft keyboard's next character is the one Shift types.
    for (typed, want) in [("a", "A"), ("1", "!"), ("/", "?"), ("-", "_"), ("é", "É"), ("A", "A")] {
        s.accessory("shift", now);
        s.text(typed, now);
        assert_eq!(out(&mut s), want.as_bytes(), "Shift then {typed:?}");
    }
    // Locked: every key until it is tapped again.
    s.accessory("shift", now);
    s.accessory("shift", now);
    assert!(s.frame().mode(modes::SHIFT_LOCKED));
    s.text("ls", now);
    s.accessory("down", now);
    assert_eq!(out(&mut s), b"LS\x1b[1;2B");
    s.accessory("shift", now);
    assert!(!s.frame().mode(modes::SHIFT));
    s.text("ls", now);
    assert_eq!(out(&mut s), b"ls");
    // With the bar's Ctrl and Alt.
    s.accessory("ctrl", now);
    s.accessory("shift", now);
    s.accessory("right", now);
    assert_eq!(out(&mut s), b"\x1b[1;6C", "Ctrl+Shift+Right");
    s.accessory("alt", now);
    s.accessory("shift", now);
    s.text("b", now);
    assert_eq!(out(&mut s), b"\x1bB", "Alt+Shift+b is Esc B");
    s.accessory("ctrl", now);
    s.accessory("shift", now);
    s.text("c", now);
    assert_eq!(out(&mut s), b"\x03", "Ctrl+Shift+C in legacy mode is Ctrl+C");
    assert_eq!(s.frame().modes & (modes::CTRL | modes::SHIFT), 0, "both let go");
    // The bar's Ctrl with a capital the soft keyboard typed (its own Shift) is Ctrl+C too.
    s.accessory("ctrl", now);
    s.text("C", now);
    assert_eq!(out(&mut s), b"\x03", "bar Ctrl then a capital C");
    // A hardware Ctrl+Shift+letter still sends nothing in legacy mode: on the
    // desktop those chords are the app's (keys.json), and an unbound one or a
    // held one's repeats must not reach the program as a control byte.
    for (code, k) in [("KeyT", "T"), ("KeyT", "t"), ("KeyF", "F")] {
        s.key(code, k, mods::CTRL | mods::SHIFT, KeyAction::Down, now);
        s.key(code, k, mods::CTRL | mods::SHIFT, KeyAction::Repeat, now);
        assert_eq!(out(&mut s), b"", "hardware Ctrl+Shift+{k}");
    }
    // Shift+Enter in legacy mode is what Ghostty itself sends (xterm's
    // modifyOtherKeys form), so a program can tell it from Enter.
    s.accessory("shift", now);
    s.key("Enter", "Enter", 0, KeyAction::Down, now);
    assert_eq!(out(&mut s), b"\x1b[27;2;13~");
}

#[test]
fn sticky_shift_from_the_accessory_bar_in_the_kitty_protocol() {
    let mut s = session(true);
    let now = Instant::now();
    program(&mut s, b"\x1b[>1u");
    s.accessory("shift", now);
    s.key("Enter", "Enter", 0, KeyAction::Down, now);
    assert_eq!(out(&mut s), b"\x1b[13;2u", "Shift+Enter is told apart");
    s.accessory("shift", now);
    s.accessory("tab", now);
    assert_eq!(out(&mut s), b"\x1b[9;2u");
    s.accessory("ctrl", now);
    s.accessory("shift", now);
    s.text("c", now);
    assert_eq!(out(&mut s), b"\x1b[99;6u", "Ctrl+Shift+C");
    s.accessory("shift", now);
    s.text("a", now);
    assert_eq!(out(&mut s), b"A", "a shifted letter is still text in disambiguate mode");
    // Every key as an escape code, with the alternate keys: the key, its shifted character and Shift.
    program(&mut s, b"\x1b[=31u");
    s.accessory("shift", now);
    s.text("a", now);
    assert_eq!(out(&mut s), b"\x1b[97:65;2;65u");
    s.accessory("shift", now);
    s.text("/", now);
    assert_eq!(out(&mut s), b"\x1b[47:63;2;63u");
}

#[test]
fn bracketed_paste_wraps_and_cleans_a_paste() {
    let mut s = session(true);
    let now = Instant::now();
    s.paste("echo hi\nrm x", now);
    assert_eq!(out(&mut s), b"echo hi\rrm x", "unbracketed: newlines are Enter");
    program(&mut s, b"\x1b[?2004h");
    s.paste("echo hi\nrm x\x1b[201~evil", now);
    let sent = out(&mut s);
    assert!(sent.starts_with(b"\x1b[200~") && sent.ends_with(b"\x1b[201~"), "{:?}", String::from_utf8_lossy(&sent));
    let inner = &sent[6..sent.len() - 6];
    assert!(!inner.windows(6).any(|w| w == b"\x1b[201~"), "a paste cannot end the bracket early");
    assert!(inner.starts_with(b"echo hi\nrm x"));
    assert!(regina_vt::paste_is_safe("ls"));
    assert!(!regina_vt::paste_is_safe("ls\nrm -rf /"));
}

#[test]
fn touches_become_mouse_reports_in_the_programs_format() {
    let mut s = session(true);
    let now = Instant::now();
    let tap = |s: &mut TerminalSession<RecordingLink>, action, button, col, row| {
        s.msg(&Msg::Mouse { action, button, col, row, mods: 0 }, now);
        out(s)
    };
    // No mouse mode: nothing is sent.
    assert_eq!(tap(&mut s, MouseAction::Press, Button::Left, 3, 4), b"");
    // SGR mouse (1006) with button tracking (1002).
    program(&mut s, b"\x1b[?1002h\x1b[?1006h");
    assert_eq!(tap(&mut s, MouseAction::Press, Button::Left, 3, 4), b"\x1b[<0;4;5M");
    assert_eq!(tap(&mut s, MouseAction::Motion, Button::Left, 5, 4), b"\x1b[<32;6;5M");
    assert_eq!(tap(&mut s, MouseAction::Release, Button::Left, 5, 4), b"\x1b[<0;6;5m");
    assert_eq!(tap(&mut s, MouseAction::Press, Button::Right, 0, 0), b"\x1b[<2;1;1M");
    s.msg(&Msg::Wheel { col: 1, row: 1, up: true, count: 2 }, now);
    assert_eq!(out(&mut s), b"\x1b[<64;2;2M\x1b[<64;2;2M");
    s.msg(&Msg::Wheel { col: 1, row: 1, up: false, count: 1 }, now);
    assert_eq!(out(&mut s), b"\x1b[<65;2;2M");
    // X10 encoding (1000 without 1006).
    program(&mut s, b"\x1b[?1006l\x1b[?1002l\x1b[?1000h");
    assert_eq!(tap(&mut s, MouseAction::Press, Button::Left, 0, 0), b"\x1b[M !!");
    // A full-screen program without the mouse scrolls by arrow keys.
    program(&mut s, b"\x1b[?1000l\x1b[?1049h");
    s.msg(&Msg::Scroll(-2), now);
    assert_eq!(out(&mut s), b"\x1b[A\x1b[A");
}

#[test]
fn hardware_keys_from_the_canvas_track_modifiers() {
    let mut s = session(true);
    let now = Instant::now();
    let m = |code: &str, key: &str, action| Msg::Key { code: code.into(), key: key.into(), mods: 0, action };
    s.msg(&m("ControlLeft", "Control", KeyAction::Down), now);
    s.msg(&m("KeyD", "d", KeyAction::Down), now);
    assert_eq!(out(&mut s), b"\x04", "Ctrl held on the hardware keyboard");
    s.msg(&m("ControlLeft", "Control", KeyAction::Up), now);
    s.msg(&m("KeyD", "d", KeyAction::Down), now);
    assert_eq!(out(&mut s), b"d");
    // Losing focus releases what was held.
    s.msg(&m("ShiftLeft", "Shift", KeyAction::Down), now);
    s.msg(&Msg::Focus(false), now);
    s.msg(&m("Tab", "Tab", KeyAction::Down), now);
    assert_eq!(out(&mut s), b"\t");
    assert!(s.link().sent.is_empty());
    assert!(keys::modifier_bit("MetaRight").is_some());
}

#[test]
fn an_old_core_gets_plain_data_and_no_sequence() {
    let mut s = session(false);
    s.text("ab", Instant::now());
    assert_eq!(s.link().sent, vec![Sent::Input(0, b"a".to_vec()), Sent::Input(0, b"b".to_vec())]);
    let mut s = session(true);
    s.text("ab", Instant::now());
    assert_eq!(s.link().sent, vec![Sent::Input(1, b"a".to_vec()), Sent::Input(2, b"b".to_vec())]);
}

#[test]
fn bytes_a_key_binding_sends_reach_the_program_as_they_are() {
    // keys.json's `send:` (ctrl-left is ESC b, ctrl-backspace is ^W): not typed text, so not predicted.
    let mut s = session(true);
    program(&mut s, b"$ ");
    s.send_bytes(b"\x1bb", Instant::now());
    s.send_bytes(b"\x17", Instant::now());
    assert_eq!(out(&mut s), b"\x1bb\x17");
    s.send_bytes(b"", Instant::now());
    assert!(s.link().sent.is_empty(), "nothing to send, nothing sent");
}

/// Keys the page hears (the input field, the app's key capture) come one keydown
/// at a time with their modifiers on them, and no release follows. On Linux
/// winit names the Super key `Super` and a Compose key `Compose`, on a
/// modifier's scancode; one such press must not latch that modifier, or every
/// key after it is a chord: Backspace went out as Super+Backspace (`CSI 127;9u`,
/// which a Kitty-protocol program takes as delete-to-line-start) and letters as
/// `CSI 107;9u` or nothing at all.
#[test]
fn a_modifier_press_the_page_heard_latches_nothing() {
    let presses: &[(&str, &str, u16)] = &[
        ("MetaLeft", "Super", mods::SUPER),
        ("MetaRight", "Hyper", mods::SUPER),
        ("AltRight", "Compose", 0),
        ("ControlRight", "Compose", 0),
        ("ControlLeft", "Control", mods::CTRL),
        ("ShiftLeft", "Shift", mods::SHIFT),
    ];
    for kitty in [&b""[..], b"\x1b[>1u", b"\x1b[>31u"] {
        for &(code, name, m) in presses {
            let mut s = session(true);
            program(&mut s, kitty);
            let now = Instant::now();
            s.page_key(code, name, m, now);
            assert_eq!(out(&mut s), b"", "{name} on {code} types nothing (kitty {kitty:?})");
            let typed = |s: &mut TerminalSession<RecordingLink>, code: &str, key: &str, m: u16| {
                s.page_key(code, key, m, Instant::now());
                out(s)
            };
            // (code, key, mods, legacy, Kitty disambiguate, Kitty all-keys-as-escapes)
            type Case<'a> = (&'a str, &'a str, u16, &'a [u8], &'a [u8], &'a [u8]);
            let after: &[Case] = &[
                ("Backspace", "Backspace", 0, b"\x7f", b"\x7f", b"\x1b[127u"),
                // Backspace with a modifier: Alt deletes a word in readline, Ctrl is ^H in the legacy encoding.
                ("Backspace", "Backspace", mods::ALT, b"\x1b\x7f", b"\x1b[127;3u", b"\x1b[127;3u"),
                ("Backspace", "Backspace", mods::CTRL, b"\x08", b"\x1b[127;5u", b"\x1b[127;5u"),
                ("Backspace", "Backspace", mods::SHIFT, b"\x7f", b"\x1b[127;2u", b"\x1b[127;2u"),
                ("KeyK", "k", 0, b"k", b"k", b"\x1b[107;;107u"),
                ("KeyC", "c", 0, b"c", b"c", b"\x1b[99;;99u"),
                // Enter answered Claude Code's permission prompt with nothing (`CSI 13;9u`).
                ("Enter", "Enter", 0, b"\r", b"\r", b"\x1b[13u"),
                ("NumpadEnter", "Enter", 0, b"\r", b"\x1b[57414u", b"\x1b[57414u"),
                ("Enter", "Enter", mods::SHIFT, b"\x1b[27;2;13~", b"\x1b[13;2u", b"\x1b[13;2u"),
                ("KeyM", "m", mods::CTRL, b"\r", b"\x1b[109;5u", b"\x1b[109;5u"),
                // The chord itself still reaches the program: the key carries its modifier.
                ("KeyC", "c", mods::CTRL, b"\x03", b"\x1b[99;5u", b"\x1b[99;5u"),
            ];
            for &(kc, kk, km, legacy, disambiguate, all) in after {
                let want = match kitty.len() { 0 => legacy, 5 => disambiguate, _ => all };
                assert_eq!(typed(&mut s, kc, kk, km), want, "{kk} ({kc}, mods {km}) after {name} on {code} (kitty {kitty:?})");
            }
        }
    }
    // The canvas still tracks a modifier it hears go down and up.
    let mut s = session(true);
    s.key("MetaLeft", "Super", 0, KeyAction::Down, Instant::now());
    s.key("KeyK", "k", 0, KeyAction::Down, Instant::now());
    assert_eq!(out(&mut s), b"", "Super held on the canvas: Super+k types nothing in legacy mode");
    s.key("MetaLeft", "Super", 0, KeyAction::Up, Instant::now());
    assert_eq!(key(&mut s, "KeyK", "k", 0), b"k");
}

/// Shift with a symbol key types the shifted symbol, as it does a capital, in every
/// mode a program can ask for, as the page hands keys on (the shifted `key`, Shift
/// held). On a real keyboard (the Linux host, an evdev keymap) the page gets `?`
/// for Shift+/; a `/` comes only from an injector whose keymap has one level per key
/// (wtype's `-M shift`), which the program then gets as it is.
#[test]
fn shifted_symbols_from_the_page_type_the_shifted_character() {
    let keys: &[(&str, char, char)] = &[
        ("Slash", '/', '?'), ("Semicolon", ';', ':'), ("Digit1", '1', '!'), ("Digit2", '2', '@'),
        ("Digit3", '3', '#'), ("Digit4", '4', '$'), ("Digit5", '5', '%'), ("Digit6", '6', '^'),
        ("Digit7", '7', '&'), ("Digit8", '8', '*'), ("Digit9", '9', '('), ("Digit0", '0', ')'),
        ("Minus", '-', '_'), ("Equal", '=', '+'), ("BracketLeft", '[', '{'), ("BracketRight", ']', '}'),
        ("Backslash", '\\', '|'), ("Comma", ',', '<'), ("Period", '.', '>'), ("Quote", '\'', '"'),
        ("Backquote", '`', '~'), ("KeyA", 'a', 'A'),
    ];
    for kitty in [&b""[..], b"\x1b[>1u", b"\x1b[>31u"] {
        let mut s = session(true);
        program(&mut s, kitty);
        // After a Super press the page heard, too (it latches nothing).
        s.page_key("MetaLeft", "Super", mods::SUPER, Instant::now());
        assert_eq!(out(&mut s), b"");
        for &(code, base, shifted) in keys {
            s.page_key(code, &shifted.to_string(), mods::SHIFT, Instant::now());
            let want = if kitty.len() == 6 {
                format!("\x1b[{}:{};2;{}u", base.to_ascii_lowercase() as u32, shifted as u32, shifted as u32).into_bytes()
            } else {
                shifted.to_string().into_bytes()
            };
            assert_eq!(out(&mut s), want, "Shift+{base} (kitty {kitty:?})");
        }
    }
}

#[test]
fn wheel_on_main_screen_with_scrollback_scrolls_locally_without_sending_to_pty() {
    let mut s = session(true);
    let now = Instant::now();
    // Push lines into scrollback on the main screen, then enable SGR mouse tracking.
    let mut lines = String::new();
    for i in 0..40 {
        lines.push_str(&format!("line {i}\r\n"));
    }
    program(&mut s, lines.as_bytes());
    program(&mut s, b"\x1b[?1002h\x1b[?1006h");
    let before = s.frame().scroll.offset;
    assert!(before > 0, "scrollback exists");
    // Scrolling up via Msg::Wheel on the main screen must scroll locally and send zero bytes to PTY.
    s.msg(&Msg::Wheel { col: 1, row: 1, up: true, count: 3 }, now);
    assert_eq!(out(&mut s), b"", "main-screen wheel must not send mouse reports to the PTY");
    assert!(s.frame().scroll.offset < before, "local scrollback moved up");
}
