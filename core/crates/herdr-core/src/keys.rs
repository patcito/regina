//! Key names (`enter`, `up`, `ctrl+c`, `alt+x`, `f5`, `a`, `a:up`) and mouse
//! events → the bytes a real terminal would send, using the modes the program set.

use crate::rpc::RpcError;
use ghostty_vt::{KeyAction, Mouse, MouseAction, Terminal as Screen};

/// Kitty keyboard flag: the program wants press, repeat and release events.
const REPORT_EVENTS: u8 = 2;

/// GhosttyKey values (vendor/ghostty key/event.h), checked by the tests below.
fn key_code(name: &str) -> Option<(i32, char)> {
    let c = name.chars().next()?;
    let single = name.chars().count() == 1;
    Some(match name {
        _ if single && c.is_ascii_lowercase() => (20 + (c as i32 - 'a' as i32), c),
        _ if single && c.is_ascii_digit() => (6 + (c as i32 - '0' as i32), c),
        "`" => (1, '`'),
        "\\" | "backslash" => (2, '\\'),
        "[" => (3, '['),
        "]" => (4, ']'),
        "," => (5, ','),
        "=" => (16, '='),
        "-" => (46, '-'),
        "." => (47, '.'),
        "'" => (48, '\''),
        ";" => (49, ';'),
        "/" => (50, '/'),
        "backspace" => (53, '\0'),
        "enter" | "return" => (58, '\0'),
        "space" => (63, ' '),
        "tab" => (64, '\0'),
        "delete" | "del" => (68, '\0'),
        "end" => (69, '\0'),
        "home" => (71, '\0'),
        "insert" => (72, '\0'),
        "pagedown" | "pgdn" => (73, '\0'),
        "pageup" | "pgup" => (74, '\0'),
        "down" => (75, '\0'),
        "left" => (76, '\0'),
        "right" => (77, '\0'),
        "up" => (78, '\0'),
        "esc" | "escape" => (120, '\0'),
        _ => {
            let n: i32 = name.strip_prefix('f')?.parse().ok().filter(|n| (1..=12).contains(n))?;
            (120 + n, '\0')
        }
    })
}

/// Encodes one key name like `ctrl+shift+tab` for this screen; `:up` (release),
/// `:repeat` or `:down` (press, the default) after it picks the event.
pub fn encode(screen: &Screen, spec: &str) -> Result<Vec<u8>, RpcError> {
    let bad =
        || RpcError::invalid_params(format!("unknown key {spec:?} (try enter, esc, up, ctrl+c, alt+x, f5, a, a:up)"));
    let lower = spec.to_ascii_lowercase();
    let (lower, action) = match lower.rsplit_once(':') {
        Some((key, "up" | "release")) if !key.is_empty() => (key.to_string(), KeyAction::Release),
        Some((key, "repeat")) if !key.is_empty() => (key.to_string(), KeyAction::Repeat),
        Some((key, "down" | "press")) if !key.is_empty() => (key.to_string(), KeyAction::Press),
        Some(_) => return Err(bad()),
        None => (lower, KeyAction::Press),
    };
    if action != KeyAction::Press && screen.kitty_flags() & REPORT_EVENTS == 0 {
        return Err(RpcError::new(
            "refused",
            format!("{spec:?}: the program has not asked for key release and repeat events"),
            "only programs that enable the kitty keyboard protocol with event types (CSI > 2 u or more) can tell; press it without :up",
        ));
    }
    let mut parts: Vec<&str> = lower.split('+').collect();
    // `ctrl++` style ends in an empty part for the plus key itself; we don't support it.
    let name = parts.pop().filter(|n| !n.is_empty()).ok_or_else(bad)?;
    let mut mods = 0u16;
    for m in parts {
        mods |= match m {
            "shift" => 1,
            "ctrl" | "control" => 2,
            "alt" | "meta" | "opt" => 4,
            "super" | "cmd" => 8,
            _ => return Err(bad()),
        };
    }
    let (code, ch) = key_code(name).ok_or_else(bad)?;
    let text = match ch {
        '\0' => String::new(),
        c if mods & 1 != 0 => c.to_ascii_uppercase().to_string(),
        c => c.to_string(),
    };
    let bytes = screen.encode_key_action(code, mods, if mods & 6 != 0 { "" } else { &text }, ch as u32, action);
    if bytes.is_empty() { Err(bad()) } else { Ok(bytes) }
}

/// The program's mouse mode as people name it (`x10`, `normal`, `button`, `any`;
/// None when off) and its report format: what it would really receive.
pub fn mouse_mode(screen: &Screen) -> (Option<&'static str>, &'static str) {
    screen.mouse_mode()
}

/// A mouse event at `row,col` (from 1, as reports count): `move`, `down`, `up`,
/// `drag` (moving with `button` held) or `scroll` (`button` up, down, left or right),
/// encoded for the mouse mode the program set.
pub fn mouse(
    screen: &Screen,
    action: &str,
    at: &str,
    button: Option<&str>,
    mods: &[String],
) -> Result<Vec<u8>, RpcError> {
    let (row, col) = at
        .split_once(',')
        .and_then(|(r, c)| Some((r.trim().parse::<u16>().ok()?, c.trim().parse::<u16>().ok()?)))
        .filter(|(r, c)| *r >= 1 && *c >= 1)
        .ok_or_else(|| RpcError::invalid_params(format!("bad position {at:?}: give row,col from 1 (e.g. 5,10)")))?;
    let (cols, rows) = screen.size();
    if row > rows || col > cols {
        return Err(RpcError::invalid_params(format!("{row},{col} is outside the {rows}x{cols} screen (rows x cols)")));
    }
    let scroll = action == "scroll";
    let button = match (button.unwrap_or(if scroll { "down" } else { "left" }), scroll) {
        ("left", false) => 1,
        ("right", false) => 2,
        ("middle", false) => 3,
        ("up", true) => 4,
        ("down", true) => 5,
        ("left", true) => 6,
        ("right", true) => 7,
        (b, _) => {
            let want = if scroll { "up, down, left or right" } else { "left, right or middle" };
            return Err(RpcError::invalid_params(format!("bad button {b:?} for {action}: {want}")));
        }
    };
    let mut bits = 0u16;
    for m in mods {
        bits |= match m.to_ascii_lowercase().as_str() {
            "shift" => 1,
            "ctrl" | "control" => 2,
            "alt" | "meta" | "opt" => 4,
            other => return Err(RpcError::invalid_params(format!("bad modifier {other:?}: shift, ctrl or alt"))),
        };
    }
    let (action_kind, button, pressed) = match action {
        "move" => (MouseAction::Motion, None, false),
        "drag" => (MouseAction::Motion, Some(button), true),
        "down" | "scroll" => (MouseAction::Press, Some(button), false),
        "up" => (MouseAction::Release, Some(button), false),
        _ => {
            return Err(RpcError::invalid_params(format!(
                "bad mouse action {action:?}: move, down, up, drag or scroll"
            )));
        }
    };
    let (mode, _) = mouse_mode(screen);
    let Some(mode) = mode else {
        return Err(RpcError::new(
            "refused",
            "the program has not enabled mouse reporting",
            "it reads no mouse until it asks (CSI ?1000h, ?1002h or ?1003h); use keys instead",
        ));
    };
    let bytes = screen.encode_mouse(Mouse { action: action_kind, button, mods: bits, pressed }, col - 1, row - 1);
    if bytes.is_empty() {
        let needs = match action {
            "move" => "any-event mode (?1003h)",
            "drag" => "button-event (?1002h) or any-event mode (?1003h)",
            _ => "normal (?1000h) or a later mode",
        };
        return Err(RpcError::new(
            "refused",
            format!("the program's mouse mode ({mode}) does not report {action}"),
            format!("{action} is reported in {needs}"),
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(screen: &Screen, names: &[&str]) -> Vec<String> {
        names.iter().map(|n| String::from_utf8_lossy(&encode(screen, n).unwrap()).into_owned()).collect()
    }

    #[test]
    fn names_encode_like_a_real_terminal_in_the_programs_modes() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        assert_eq!(
            keys(
                &screen,
                &["enter", "esc", "tab", "backspace", "a", "shift+a", "7", "ctrl+c", "alt+x", "up", "f1", "space"]
            ),
            ["\r", "\x1b", "\t", "\x7f", "a", "A", "7", "\x03", "\x1bx", "\x1b[A", "\x1bOP", " "]
        );
        // Application cursor keys (vim, less) change what arrows send.
        screen.write(b"\x1b[?1h");
        assert_eq!(keys(&screen, &["up", "left"]), ["\x1bOA", "\x1bOD"]);
        // A program that asked for the kitty keyboard gets kitty encodings.
        screen.write(b"\x1b[>1u");
        assert_eq!(keys(&screen, &["esc", "ctrl+backslash"]), ["\x1b[27u", "\x1b[92;5u"]);
        for bad in ["hello", "hyper+x", "f13", "ctrl+", "", "a:sideways", ":up"] {
            assert!(encode(&screen, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_release_encodes_only_for_a_program_that_asked_for_key_events() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        for spec in ["a:up", "a:repeat"] {
            let err = encode(&screen, spec).unwrap_err();
            assert_eq!(err.kind, "refused", "plain terminals have no release: {spec}");
        }
        assert_eq!(keys(&screen, &["a:down"]), ["a"], "an explicit press is a press");
        screen.write(b"\x1b[>1u");
        assert_eq!(encode(&screen, "a:up").unwrap_err().kind, "refused", "disambiguate alone reports no releases");
        screen.write(b"\x1b[>3u");
        assert_eq!(
            keys(&screen, &["a:up", "ctrl+c:up", "esc:up", "a:repeat", "shift+a:release"]),
            ["\x1b[97;1:3u", "\x1b[99;5:3u", "\x1b[27;1:3u", "a", "\x1b[97;2:3u"],
            "a repeat of a text key is its text, as kitty says without report-all"
        );
    }

    fn mouse_at(
        screen: &Screen,
        action: &str,
        at: &str,
        button: Option<&str>,
        mods: &[&str],
    ) -> Result<String, String> {
        let mods: Vec<String> = mods.iter().map(|m| m.to_string()).collect();
        mouse(screen, action, at, button, &mods)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(|e| format!("{}: {}", e.kind, e.message))
    }

    #[test]
    fn mouse_events_encode_for_the_programs_mode_and_are_refused_outside_it() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        assert_eq!(mouse_mode(&screen), (None, "x10"));
        let off = mouse_at(&screen, "down", "5,10", None, &[]).unwrap_err();
        assert!(off.starts_with("refused: the program has not enabled mouse reporting"), "{off}");

        // Normal tracking, legacy X10 bytes: 32 + button, 32 + column, 32 + row.
        screen.write(b"\x1b[?1000h");
        assert_eq!(mouse_mode(&screen), (Some("normal"), "x10"));
        assert_eq!(mouse_at(&screen, "down", "1,1", None, &[]).unwrap(), "\x1b[M !!");
        // SGR: buttons and release told apart, modifiers added in.
        screen.write(b"\x1b[?1006h");
        assert_eq!(mouse_mode(&screen), (Some("normal"), "sgr"));
        assert_eq!(mouse_at(&screen, "down", "5,10", None, &[]).unwrap(), "\x1b[<0;10;5M");
        assert_eq!(mouse_at(&screen, "up", "5,10", None, &[]).unwrap(), "\x1b[<0;10;5m");
        assert_eq!(mouse_at(&screen, "down", "5,10", Some("right"), &["ctrl"]).unwrap(), "\x1b[<18;10;5M");
        assert_eq!(mouse_at(&screen, "scroll", "5,10", Some("up"), &[]).unwrap(), "\x1b[<64;10;5M");
        assert_eq!(mouse_at(&screen, "scroll", "5,10", None, &[]).unwrap(), "\x1b[<65;10;5M", "down by default");
        let moved = mouse_at(&screen, "move", "5,10", None, &[]).unwrap_err();
        assert!(moved.contains("(normal) does not report move"), "{moved}");
        let dragged = mouse_at(&screen, "drag", "5,10", None, &[]).unwrap_err();
        assert!(dragged.contains("does not report drag"), "{dragged}");
        // Button-event tracking reports drags; any-event tracking reports bare motion too.
        screen.write(b"\x1b[?1002h");
        assert_eq!(mouse_at(&screen, "drag", "6,11", None, &["shift"]).unwrap(), "\x1b[<36;11;6M");
        assert!(mouse_at(&screen, "move", "6,11", None, &[]).is_err());
        screen.write(b"\x1b[?1003h");
        assert_eq!(mouse_mode(&screen), (Some("any"), "sgr"));
        assert_eq!(mouse_at(&screen, "move", "24,80", None, &[]).unwrap(), "\x1b[<35;80;24M");

        // Switching modes without resetting the old flags: the last set wins, as the
        // program receives it, and so do the refusals.
        screen.write(b"\x1b[?1000h\x1b[?1015h");
        assert_eq!(mouse_mode(&screen), (Some("normal"), "urxvt"));
        assert_eq!(mouse_at(&screen, "down", "5,10", None, &[]).unwrap(), "\x1b[32;10;5M");
        let moved = mouse_at(&screen, "move", "5,10", None, &[]).unwrap_err();
        assert!(moved.contains("(normal) does not report move"), "{moved}");
        screen.write(b"\x1b[?1002h\x1b[?1005h");
        assert_eq!(mouse_mode(&screen), (Some("button"), "utf8"));
        screen.write(b"\x1b[?9h\x1b[?1016h");
        assert_eq!(mouse_mode(&screen), (Some("x10"), "sgr_pixels"));
        screen.write(b"\x1b[?1003h\x1b[?1006h");
        assert_eq!(mouse_mode(&screen), (Some("any"), "sgr"));

        for (action, at, button, mods) in [
            ("hover", "1,1", None, &[][..]),
            ("down", "0,1", None, &[]),
            ("down", "25,1", None, &[]),
            ("down", "1,81", None, &[]),
            ("down", "x", None, &[]),
            ("down", "1,1", Some("up"), &[]),
            ("scroll", "1,1", Some("middle"), &[]),
            ("down", "1,1", None, &["hyper"]),
        ] {
            let err = mouse_at(&screen, action, at, button, mods).unwrap_err();
            assert!(err.starts_with("invalid_params"), "{action} {at} {button:?} {mods:?}: {err}");
        }
    }
}
