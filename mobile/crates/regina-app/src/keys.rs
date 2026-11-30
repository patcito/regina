//! The accessory bar's keys as the bytes a terminal expects, in the classic
//! (xterm, normal cursor mode) encoding. Lane B's input encoder replaces this
//! for the terminal canvas once it follows the terminal's modes (application
//! cursor keys, the Kitty keyboard protocol); the accessory bar then hands its
//! key names to that encoder instead.

/// A key by its accessory-bar name, with Ctrl and Alt held. `None` for an unknown name.
pub fn key_bytes(name: &str, ctrl: bool, alt: bool) -> Option<Vec<u8>> {
    // xterm's modifier parameter: 1 + (shift 1) + (alt 2) + (ctrl 4).
    let modifier = 1 + if alt { 2 } else { 0 } + if ctrl { 4 } else { 0 };
    let csi = |final_byte: char| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{final_byte}").into_bytes()
        } else {
            format!("\x1b[{final_byte}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[{n};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let bytes = match name {
        "esc" => vec![0x1b],
        "tab" => {
            if ctrl {
                b"\x1b[9;5u".to_vec()
            } else {
                vec![b'\t']
            }
        }
        "enter" => vec![b'\r'],
        "backspace" => vec![0x7f],
        "up" => csi('A'),
        "down" => csi('B'),
        "right" => csi('C'),
        "left" => csi('D'),
        "home" => csi('H'),
        "end" => csi('F'),
        "pgup" => tilde(5),
        "pgdn" => tilde(6),
        "f1" | "f2" | "f3" | "f4" => {
            let c = (b'P' + name.as_bytes()[1] - b'1') as char;
            if modifier > 1 {
                format!("\x1b[1;{modifier}{c}").into_bytes()
            } else {
                format!("\x1bO{c}").into_bytes()
            }
        }
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        "pipe" => return Some(text_bytes("|", ctrl, alt)),
        "tilde" => return Some(text_bytes("~", ctrl, alt)),
        "slash" => return Some(text_bytes("/", ctrl, alt)),
        "dash" => return Some(text_bytes("-", ctrl, alt)),
        _ => return None,
    };
    // Esc and Tab take Alt as an Esc prefix; the CSI keys carry it in their parameter.
    if alt && matches!(name, "esc" | "tab" | "enter" | "backspace") {
        let mut v = vec![0x1b];
        v.extend(bytes);
        return Some(v);
    }
    Some(bytes)
}

/// Typed text with the armed modifiers applied to its first character: Ctrl
/// turns a letter (or `@[\]^_?` and space) into its control byte, Alt puts Esc before it.
pub fn text_bytes(text: &str, ctrl: bool, alt: bool) -> Vec<u8> {
    let mut chars = text.chars();
    let Some(first) = chars.next() else { return vec![] };
    let mut out = vec![];
    if alt {
        out.push(0x1b);
    }
    let control = if ctrl { control_byte(first) } else { None };
    match control {
        Some(b) => out.push(b),
        None => {
            let mut buf = [0u8; 4];
            out.extend_from_slice(first.encode_utf8(&mut buf).as_bytes());
        }
    }
    out.extend_from_slice(chars.as_str().as_bytes());
    out
}

fn control_byte(c: char) -> Option<u8> {
    match c {
        'a'..='z' => Some(c as u8 - b'a' + 1),
        'A'..='Z' => Some(c as u8 - b'A' + 1),
        '@' | ' ' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '7' | '/' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_keys() {
        assert_eq!(key_bytes("esc", false, false).unwrap(), b"\x1b");
        assert_eq!(key_bytes("tab", false, false).unwrap(), b"\t");
        assert_eq!(key_bytes("up", false, false).unwrap(), b"\x1b[A");
        assert_eq!(key_bytes("left", false, false).unwrap(), b"\x1b[D");
        assert_eq!(key_bytes("pgdn", false, false).unwrap(), b"\x1b[6~");
        assert_eq!(key_bytes("f1", false, false).unwrap(), b"\x1bOP");
        assert_eq!(key_bytes("f4", false, false).unwrap(), b"\x1bOS");
        assert_eq!(key_bytes("f12", false, false).unwrap(), b"\x1b[24~");
        assert_eq!(key_bytes("pipe", false, false).unwrap(), b"|");
        assert_eq!(key_bytes("nope", false, false), None);
    }

    #[test]
    fn modified_keys() {
        assert_eq!(key_bytes("up", true, false).unwrap(), b"\x1b[1;5A");
        assert_eq!(key_bytes("right", false, true).unwrap(), b"\x1b[1;3C");
        assert_eq!(key_bytes("left", true, true).unwrap(), b"\x1b[1;7D");
        assert_eq!(key_bytes("pgup", true, false).unwrap(), b"\x1b[5;5~");
        assert_eq!(key_bytes("f2", true, false).unwrap(), b"\x1b[1;5Q");
        assert_eq!(key_bytes("esc", false, true).unwrap(), b"\x1b\x1b");
        assert_eq!(key_bytes("tab", false, true).unwrap(), b"\x1b\t");
        assert_eq!(key_bytes("slash", true, false).unwrap(), vec![0x1f]);
    }

    #[test]
    fn text_with_modifiers() {
        assert_eq!(text_bytes("c", true, false), vec![3]);
        assert_eq!(text_bytes("C", true, false), vec![3]);
        assert_eq!(text_bytes("ls -la", true, false), b"\x0cs -la".to_vec());
        assert_eq!(text_bytes("b", false, true), b"\x1bb".to_vec());
        assert_eq!(text_bytes("[", true, false), vec![0x1b]);
        assert_eq!(text_bytes("é", true, false), "é".as_bytes().to_vec(), "no control form: sent as typed");
        assert_eq!(text_bytes("", true, true), Vec::<u8>::new());
    }
}
