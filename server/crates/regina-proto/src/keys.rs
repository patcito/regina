//! Key names for `terminal.keys` (COMPAT A5) and their bytes.

pub const SHIFT: u8 = 1;
pub const ALT: u8 = 2;
pub const CTRL: u8 = 4;
pub const SUPER: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Press,
    Release,
    Repeat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    F(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPress {
    pub key: Key,
    pub mods: u8,
    pub action: Action,
}

/// What the program asked for that changes key bytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Modes {
    /// DECCKM (application cursor keys).
    pub app_cursor: bool,
    /// Kitty keyboard flags (bit 2 = report event types).
    pub kitty: u8,
}

pub fn parse(spec: &str) -> Result<KeyPress, String> {
    let lower = spec.to_lowercase();
    let (body, action) = match lower.rsplit_once(':') {
        Some((b, a)) if !b.is_empty() => {
            let action = match a {
                "up" | "release" => Action::Release,
                "repeat" => Action::Repeat,
                "down" | "press" => Action::Press,
                _ => return Err(format!("unknown key {spec:?}")),
            };
            (b.to_string(), action)
        }
        _ => (lower.clone(), Action::Press),
    };
    let mut mods = 0u8;
    let mut parts: Vec<&str> = body.split('+').collect();
    // "ctrl++" names the plus key.
    let name = if body.ends_with("++") {
        parts.truncate(parts.len() - 2);
        "+".to_string()
    } else {
        parts.pop().unwrap_or_default().to_string()
    };
    for m in parts {
        mods |= match m {
            "shift" => SHIFT,
            "ctrl" | "control" => CTRL,
            "alt" | "meta" | "opt" | "option" => ALT,
            "super" | "cmd" | "command" => SUPER,
            _ => return Err(format!("unknown modifier {m:?} in {spec:?}")),
        };
    }
    let key = match name.as_str() {
        "enter" | "return" => Key::Enter,
        "esc" | "escape" => Key::Escape,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "insert" | "ins" => Key::Insert,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "space" => Key::Char(' '),
        "backslash" => Key::Char('\\'),
        f if f.len() >= 2 && f.starts_with('f') && f[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) => {
            Key::F(f[1..].parse().unwrap())
        }
        c if c.chars().count() == 1 && c.chars().all(|c| c.is_ascii_graphic()) => Key::Char(c.chars().next().unwrap()),
        _ => return Err(format!("unknown key {spec:?}")),
    };
    Ok(KeyPress { key, mods, action })
}

fn csi_mod(mods: u8) -> u8 {
    1 + (mods & SHIFT) + (mods & ALT) + (mods & CTRL) + (mods & SUPER)
}

/// The kitty / CSI-u code of a key.
fn code(key: &Key) -> Option<u32> {
    Some(match key {
        Key::Char(c) => *c as u32,
        Key::Enter => 13,
        Key::Escape => 27,
        Key::Tab => 9,
        Key::Backspace => 127,
        _ => return None,
    })
}

/// The bytes a key sends; Err when the program cannot get this event.
pub fn encode(k: &KeyPress, m: Modes) -> Result<Vec<u8>, String> {
    let kitty_events = m.kitty & 2 != 0;
    if k.action != Action::Press && !kitty_events {
        if k.action == Action::Release {
            return Err("this program did not ask for key release events (kitty keyboard flag 2)".into());
        }
        // A repeat without event reporting is a press.
    }
    let mods = k.mods;
    if m.kitty != 0 && (k.action != Action::Press || mods & (CTRL | ALT | SUPER) != 0 || k.key == Key::Escape)
        && let Some(c) = code(&k.key)
    {
        let c = if let Key::Char(ch) = k.key { ch.to_ascii_lowercase() as u32 } else { c };
        let ev = match k.action {
            Action::Press => "",
            Action::Repeat => ":2",
            Action::Release => ":3",
        };
        return Ok(if mods == 0 && ev.is_empty() {
            format!("\x1b[{c}u")
        } else {
            format!("\x1b[{c};{}{ev}u", csi_mod(mods))
        }
        .into_bytes());
    }
    let cursor = |letter: char| -> Vec<u8> {
        if mods != 0 {
            format!("\x1b[1;{}{letter}", csi_mod(mods)).into_bytes()
        } else if m.app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if mods != 0 { format!("\x1b[{n};{}~", csi_mod(mods)) } else { format!("\x1b[{n}~") }.into_bytes()
    };
    let mut out = match &k.key {
        Key::Up => return Ok(cursor('A')),
        Key::Down => return Ok(cursor('B')),
        Key::Right => return Ok(cursor('C')),
        Key::Left => return Ok(cursor('D')),
        Key::Home => return Ok(cursor('H')),
        Key::End => return Ok(cursor('F')),
        Key::Insert => return Ok(tilde(2)),
        Key::Delete => return Ok(tilde(3)),
        Key::PageUp => return Ok(tilde(5)),
        Key::PageDown => return Ok(tilde(6)),
        Key::F(n @ 1..=4) => {
            let letter = (b'P' + n - 1) as char;
            return Ok(if mods != 0 {
                format!("\x1b[1;{}{letter}", csi_mod(mods)).into_bytes()
            } else {
                format!("\x1bO{letter}").into_bytes()
            });
        }
        Key::F(n) => {
            let code = [15, 17, 18, 19, 20, 21, 23, 24][usize::from(n.saturating_sub(5).min(7))];
            return Ok(tilde(code));
        }
        Key::Enter if mods & SHIFT != 0 => return Ok(b"\x1b[27;2;13~".to_vec()),
        Key::Enter => vec![b'\r'],
        Key::Escape => vec![0x1b],
        Key::Tab if mods & SHIFT != 0 => return Ok(b"\x1b[Z".to_vec()),
        Key::Tab => vec![b'\t'],
        Key::Backspace => vec![0x7f],
        Key::Char(c) => {
            let mut c = *c;
            if mods & SHIFT != 0 {
                c = c.to_ascii_uppercase();
            }
            if mods & CTRL != 0 {
                let l = c.to_ascii_lowercase();
                if l.is_ascii_lowercase() {
                    vec![(l as u8) & 0x1f]
                } else if "@[\\]^_".contains(c) {
                    vec![(c as u8) & 0x1f]
                } else if c == ' ' || c == '2' {
                    vec![0]
                } else if c == '?' {
                    vec![0x7f]
                } else {
                    c.to_string().into_bytes()
                }
            } else {
                c.to_string().into_bytes()
            }
        }
    };
    if mods & ALT != 0 {
        out.insert(0, 0x1b);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(s: &str) -> Vec<u8> {
        encode(&parse(s).unwrap(), Modes::default()).unwrap()
    }

    #[test]
    fn legacy_table() {
        assert_eq!(enc("enter"), b"\r");
        assert_eq!(enc("Return"), b"\r");
        assert_eq!(enc("esc"), b"\x1b");
        assert_eq!(enc("tab"), b"\t");
        assert_eq!(enc("backspace"), b"\x7f");
        assert_eq!(enc("up"), b"\x1b[A");
        assert_eq!(encode(&parse("up").unwrap(), Modes { app_cursor: true, kitty: 0 }).unwrap(), b"\x1bOA");
        assert_eq!(enc("home"), b"\x1b[H");
        assert_eq!(enc("del"), b"\x1b[3~");
        assert_eq!(enc("pgdn"), b"\x1b[6~");
        assert_eq!(enc("f1"), b"\x1bOP");
        assert_eq!(enc("f5"), b"\x1b[15~");
        assert_eq!(enc("f12"), b"\x1b[24~");
        assert_eq!(enc("ctrl+c"), [3]);
        assert_eq!(enc("alt+x"), b"\x1bx");
        assert_eq!(enc("ctrl+up"), b"\x1b[1;5A");
        assert_eq!(enc("shift+del"), b"\x1b[3;2~");
        assert_eq!(enc("shift+enter"), b"\x1b[27;2;13~");
        assert_eq!(enc("space"), b" ");
        assert_eq!(enc("shift+a"), b"A");
        assert_eq!(enc("backslash"), b"\\");
        assert_eq!(enc("ctrl+\\"), [0x1c]);
        assert_eq!(enc("-"), b"-");
    }

    #[test]
    fn kitty_and_events() {
        let kitty = Modes { app_cursor: false, kitty: 1 };
        assert_eq!(encode(&parse("esc").unwrap(), kitty).unwrap(), b"\x1b[27u");
        assert!(encode(&parse("a:up").unwrap(), Modes::default()).is_err());
        let ev = Modes { app_cursor: false, kitty: 3 };
        assert_eq!(encode(&parse("a:up").unwrap(), ev).unwrap(), b"\x1b[97;1:3u");
        assert!(parse("hyper+a").is_err());
        assert!(parse("nosuchkey").is_err());
        assert!(parse("a:sideways").is_err());
    }
}
