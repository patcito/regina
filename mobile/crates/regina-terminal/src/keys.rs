//! Keys, from a hardware keyboard, the soft keyboard or the accessory bar,
//! into the bytes the program asked for.
//!
//! Encoding is libghostty's key encoder (through the shared `ghostty-vt`
//! binding, `Terminal::encode_key_action`), configured from the terminal:
//! cursor-key application mode, keypad mode, modifyOtherKeys and the Kitty
//! keyboard protocol (every flag, event reporting included) come out exactly
//! as Ghostty itself sends them. This module only names keys: a W3C
//! `KeyboardEvent.code` (what Exact's key events carry) or a key name to the
//! `GhosttyKey` value, a soft keyboard's character to the key that types it,
//! and the accessory bar's sticky modifiers.

use regina_frame::msg::mods;

/// `GhosttyKey` (include/ghostty/vt/key/event.h), in its declaration order:
/// the value of each is its index. The names are W3C `KeyboardEvent.code`
/// values, which is what Ghostty's key enum follows.
pub const GHOSTTY_KEYS: &[&str] = &[
    "Unidentified",
    "Backquote",
    "Backslash",
    "BracketLeft",
    "BracketRight",
    "Comma",
    "Digit0",
    "Digit1",
    "Digit2",
    "Digit3",
    "Digit4",
    "Digit5",
    "Digit6",
    "Digit7",
    "Digit8",
    "Digit9",
    "Equal",
    "IntlBackslash",
    "IntlRo",
    "IntlYen",
    "KeyA",
    "KeyB",
    "KeyC",
    "KeyD",
    "KeyE",
    "KeyF",
    "KeyG",
    "KeyH",
    "KeyI",
    "KeyJ",
    "KeyK",
    "KeyL",
    "KeyM",
    "KeyN",
    "KeyO",
    "KeyP",
    "KeyQ",
    "KeyR",
    "KeyS",
    "KeyT",
    "KeyU",
    "KeyV",
    "KeyW",
    "KeyX",
    "KeyY",
    "KeyZ",
    "Minus",
    "Period",
    "Quote",
    "Semicolon",
    "Slash",
    "AltLeft",
    "AltRight",
    "Backspace",
    "CapsLock",
    "ContextMenu",
    "ControlLeft",
    "ControlRight",
    "Enter",
    "MetaLeft",
    "MetaRight",
    "ShiftLeft",
    "ShiftRight",
    "Space",
    "Tab",
    "Convert",
    "KanaMode",
    "NonConvert",
    "Delete",
    "End",
    "Help",
    "Home",
    "Insert",
    "PageDown",
    "PageUp",
    "ArrowDown",
    "ArrowLeft",
    "ArrowRight",
    "ArrowUp",
    "NumLock",
    "Numpad0",
    "Numpad1",
    "Numpad2",
    "Numpad3",
    "Numpad4",
    "Numpad5",
    "Numpad6",
    "Numpad7",
    "Numpad8",
    "Numpad9",
    "NumpadAdd",
    "NumpadBackspace",
    "NumpadClear",
    "NumpadClearEntry",
    "NumpadComma",
    "NumpadDecimal",
    "NumpadDivide",
    "NumpadEnter",
    "NumpadEqual",
    "NumpadMemoryAdd",
    "NumpadMemoryClear",
    "NumpadMemoryRecall",
    "NumpadMemoryStore",
    "NumpadMemorySubtract",
    "NumpadMultiply",
    "NumpadParenLeft",
    "NumpadParenRight",
    "NumpadSubtract",
    "NumpadSeparator",
    "NumpadUp",
    "NumpadDown",
    "NumpadRight",
    "NumpadLeft",
    "NumpadBegin",
    "NumpadHome",
    "NumpadEnd",
    "NumpadInsert",
    "NumpadDelete",
    "NumpadPageUp",
    "NumpadPageDown",
    "Escape",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "F13",
    "F14",
    "F15",
    "F16",
    "F17",
    "F18",
    "F19",
    "F20",
    "F21",
    "F22",
    "F23",
    "F24",
    "F25",
    "Fn",
    "FnLock",
    "PrintScreen",
    "ScrollLock",
    "Pause",
    "BrowserBack",
    "BrowserFavorites",
    "BrowserForward",
    "BrowserHome",
    "BrowserRefresh",
    "BrowserSearch",
    "BrowserStop",
    "Eject",
    "LaunchApp1",
    "LaunchApp2",
    "LaunchMail",
    "MediaPlayPause",
    "MediaSelect",
    "MediaStop",
    "MediaTrackNext",
    "MediaTrackPrevious",
    "Power",
    "Sleep",
    "AudioVolumeDown",
    "AudioVolumeMute",
    "AudioVolumeUp",
    "WakeUp",
    "Copy",
    "Cut",
    "Paste",
];

/// The `GhosttyKey` value of a W3C `KeyboardEvent.code`.
pub fn key_for_code(code: &str) -> Option<i32> {
    GHOSTTY_KEYS.iter().position(|k| *k == code).filter(|i| *i > 0).map(|i| i as i32)
}

/// The `KeyboardEvent.code` of a `GhosttyKey` value.
pub fn code_for_key(key: i32) -> Option<&'static str> {
    GHOSTTY_KEYS.get(usize::try_from(key).ok()?).copied().filter(|_| key > 0)
}

/// The key a `KeyboardEvent.key` name stands for, when it is not a
/// character (`Enter`, `ArrowUp`, `F5`...): a soft keyboard's named keys
/// come without a `code`.
pub fn key_for_name(name: &str) -> Option<i32> {
    let code = match name {
        "Enter" | "Backspace" | "Tab" | "Escape" | "Delete" | "End" | "Home" | "Insert" | "PageDown" | "PageUp"
        | "ArrowDown" | "ArrowLeft" | "ArrowRight" | "ArrowUp" | "CapsLock" | "ContextMenu" | "PrintScreen"
        | "ScrollLock" | "Pause" | "NumLock" | "Help" => name,
        "Esc" => "Escape",
        "Del" => "Delete",
        "Up" => "ArrowUp",
        "Down" => "ArrowDown",
        "Left" => "ArrowLeft",
        "Right" => "ArrowRight",
        " " | "Spacebar" => "Space",
        "Shift" => "ShiftLeft",
        "Control" => "ControlLeft",
        "Alt" => "AltLeft",
        "Meta" | "OS" => "MetaLeft",
        _ if name.len() >= 2 && name.starts_with('F') && name[1..].parse::<u8>().is_ok_and(|n| (1..=25).contains(&n)) => {
            name
        }
        _ => return None,
    };
    key_for_code(code)
}

/// The key that types `c` on a US layout, and whether Shift is held for it
/// (a soft keyboard sends characters; the encoder wants the key too, so
/// Ctrl+C, Alt+B and the Kitty protocol's key codes come out right).
pub fn key_for_char(c: char) -> Option<(i32, bool)> {
    let (code, shift): (String, bool) = match c {
        'a'..='z' => (format!("Key{}", c.to_ascii_uppercase()), false),
        'A'..='Z' => (format!("Key{c}"), true),
        '0'..='9' => (format!("Digit{c}"), false),
        ' ' => ("Space".into(), false),
        _ => {
            let (code, shift) = match c {
                '`' => ("Backquote", false),
                '~' => ("Backquote", true),
                '!' => ("Digit1", true),
                '@' => ("Digit2", true),
                '#' => ("Digit3", true),
                '$' => ("Digit4", true),
                '%' => ("Digit5", true),
                '^' => ("Digit6", true),
                '&' => ("Digit7", true),
                '*' => ("Digit8", true),
                '(' => ("Digit9", true),
                ')' => ("Digit0", true),
                '-' => ("Minus", false),
                '_' => ("Minus", true),
                '=' => ("Equal", false),
                '+' => ("Equal", true),
                '[' => ("BracketLeft", false),
                '{' => ("BracketLeft", true),
                ']' => ("BracketRight", false),
                '}' => ("BracketRight", true),
                '\\' => ("Backslash", false),
                '|' => ("Backslash", true),
                ';' => ("Semicolon", false),
                ':' => ("Semicolon", true),
                '\'' => ("Quote", false),
                '"' => ("Quote", true),
                ',' => ("Comma", false),
                '<' => ("Comma", true),
                '.' => ("Period", false),
                '>' => ("Period", true),
                '/' => ("Slash", false),
                '?' => ("Slash", true),
                '\n' | '\r' => ("Enter", false),
                '\t' => ("Tab", false),
                _ => return None,
            };
            (code.into(), shift)
        }
    };
    Some((key_for_code(&code)?, shift))
}

/// What `c` types with Shift held on a US layout (`a` → `A`, `1` → `!`,
/// `/` → `?`): the bar's latched Shift on a character the soft keyboard
/// typed. A character already shifted, or one with no key, stays itself
/// (a letter of another script takes its own uppercase).
pub fn shifted(c: char) -> char {
    match key_for_char(c) {
        Some((_, true)) => c,
        Some((key, false)) => {
            if c.is_ascii_lowercase() {
                return c.to_ascii_uppercase();
            }
            // The other character on the same key, the one typed with Shift.
            (' '..='~').find(|&o| key_for_char(o) == Some((key, true))).unwrap_or(c)
        }
        None => {
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        }
    }
}

/// The character a key types without Shift on a US layout (the Kitty
/// protocol's "unshifted" code point), 0 for none.
pub fn unshifted(key: i32) -> u32 {
    let Some(code) = code_for_key(key) else { return 0 };
    if let Some(l) = code.strip_prefix("Key") {
        return l.chars().next().map_or(0, |c| c.to_ascii_lowercase() as u32);
    }
    if let Some(d) = code.strip_prefix("Digit") {
        return d.chars().next().map_or(0, |c| c as u32);
    }
    (match code {
        "Backquote" => '`',
        "Backslash" => '\\',
        "BracketLeft" => '[',
        "BracketRight" => ']',
        "Comma" => ',',
        "Equal" => '=',
        "Minus" => '-',
        "Period" => '.',
        "Quote" => '\'',
        "Semicolon" => ';',
        "Slash" => '/',
        "Space" => ' ',
        _ => return 0,
    }) as u32
}

/// A modifier key's bit, for a key event that is the modifier itself.
pub fn modifier_bit(code: &str) -> Option<u16> {
    Some(match code {
        "ShiftLeft" | "ShiftRight" => mods::SHIFT,
        "ControlLeft" | "ControlRight" => mods::CTRL,
        "AltLeft" | "AltRight" => mods::ALT,
        "MetaLeft" | "MetaRight" => mods::SUPER,
        _ => return None,
    })
}

/// A sticky modifier on the accessory bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Latch {
    /// Not held.
    #[default]
    Off,
    /// Held for the next key only (one tap).
    Once,
    /// Held until tapped again (a second tap while latched).
    Locked,
}

impl Latch {
    /// One tap on the bar's key: off, once, locked, off.
    pub fn tap(self) -> Latch {
        match self {
            Latch::Off => Latch::Once,
            Latch::Once => Latch::Locked,
            Latch::Locked => Latch::Off,
        }
    }

    /// Whether the modifier applies to the next key.
    pub fn held(self) -> bool {
        self != Latch::Off
    }

    /// After a key used it.
    pub fn used(self) -> Latch {
        if self == Latch::Once { Latch::Off } else { self }
    }
}

/// The accessory bar's sticky Ctrl, Alt and Shift.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sticky {
    /// Ctrl.
    pub ctrl: Latch,
    /// Alt.
    pub alt: Latch,
    /// Shift.
    pub shift: Latch,
}

impl Sticky {
    /// The modifier bits the next key gets.
    pub fn mods(self) -> u16 {
        (if self.ctrl.held() { mods::CTRL } else { 0 })
            | (if self.alt.held() { mods::ALT } else { 0 })
            | (if self.shift.held() { mods::SHIFT } else { 0 })
    }

    /// After a key used them: a one-shot latch lets go.
    pub fn used(&mut self) {
        self.ctrl = self.ctrl.used();
        self.alt = self.alt.used();
        self.shift = self.shift.used();
    }
}

/// The accessory bar's keys (mobile/DESIGN.md, "Accessory bar"): the keys a
/// phone keyboard lacks, and its `+` panel's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accessory {
    /// A key by its `KeyboardEvent.code` (`Escape`, `Tab`, `ArrowUp`, `F5`...).
    Key(&'static str),
    /// Characters a phone keyboard hides behind layers (`|`, `~`, `/`, `-`).
    Text(&'static str),
    /// The sticky Ctrl.
    Ctrl,
    /// The sticky Alt.
    Alt,
    /// The sticky Shift: one tap for the next key, a second to lock it, a
    /// third lets it go.
    Shift,
    /// Paste the clipboard.
    Paste,
}

/// The bar, left to right, then the `+` panel.
pub const BAR: &[(&str, Accessory)] = &[
    ("esc", Accessory::Key("Escape")),
    ("tab", Accessory::Key("Tab")),
    ("shift", Accessory::Shift),
    ("ctrl", Accessory::Ctrl),
    ("alt", Accessory::Alt),
    ("left", Accessory::Key("ArrowLeft")),
    ("up", Accessory::Key("ArrowUp")),
    ("down", Accessory::Key("ArrowDown")),
    ("right", Accessory::Key("ArrowRight")),
    ("|", Accessory::Text("|")),
    ("/", Accessory::Text("/")),
    ("~", Accessory::Text("~")),
    ("-", Accessory::Text("-")),
];

/// The `+` panel: the rest of a desktop keyboard's keys.
pub const MORE: &[(&str, Accessory)] = &[
    ("home", Accessory::Key("Home")),
    ("end", Accessory::Key("End")),
    ("pgup", Accessory::Key("PageUp")),
    ("pgdn", Accessory::Key("PageDown")),
    ("ins", Accessory::Key("Insert")),
    ("del", Accessory::Key("Delete")),
    ("f1", Accessory::Key("F1")),
    ("f2", Accessory::Key("F2")),
    ("f3", Accessory::Key("F3")),
    ("f4", Accessory::Key("F4")),
    ("f5", Accessory::Key("F5")),
    ("f6", Accessory::Key("F6")),
    ("f7", Accessory::Key("F7")),
    ("f8", Accessory::Key("F8")),
    ("f9", Accessory::Key("F9")),
    ("f10", Accessory::Key("F10")),
    ("f11", Accessory::Key("F11")),
    ("f12", Accessory::Key("F12")),
    ("_", Accessory::Text("_")),
    ("\\", Accessory::Text("\\")),
    ("`", Accessory::Text("`")),
    ("{", Accessory::Text("{")),
    ("}", Accessory::Text("}")),
    ("[", Accessory::Text("[")),
    ("]", Accessory::Text("]")),
    ("<", Accessory::Text("<")),
    (">", Accessory::Text(">")),
    ("&", Accessory::Text("&")),
    ("paste", Accessory::Paste),
];

/// An accessory key by the name the view sends.
pub fn accessory(name: &str) -> Option<Accessory> {
    BAR.iter().chain(MORE).find(|(n, _)| *n == name).map(|(_, a)| *a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_agrees_with_regina_cores_key_values() {
        // The Ghostty key enum (shared/vendor/ghostty include/ghostty/vt/key.h) names these values
        // and the order here must land on the same numbers.
        for (code, v) in [
            ("Backquote", 1),
            ("Backslash", 2),
            ("Comma", 5),
            ("Digit0", 6),
            ("Equal", 16),
            ("KeyA", 20),
            ("KeyZ", 45),
            ("Minus", 46),
            ("Slash", 50),
            ("Backspace", 53),
            ("Enter", 58),
            ("Space", 63),
            ("Tab", 64),
            ("Delete", 68),
            ("End", 69),
            ("Home", 71),
            ("Insert", 72),
            ("PageDown", 73),
            ("PageUp", 74),
            ("ArrowDown", 75),
            ("ArrowLeft", 76),
            ("ArrowRight", 77),
            ("ArrowUp", 78),
            ("Escape", 120),
            ("F1", 121),
            ("F12", 132),
        ] {
            assert_eq!(key_for_code(code), Some(v), "{code}");
            assert_eq!(code_for_key(v), Some(code));
        }
        assert_eq!(key_for_code("Unidentified"), None);
        assert_eq!(key_for_code("NotAKey"), None);
        assert_eq!(code_for_key(0), None);
        assert_eq!(code_for_key(-1), None);
        assert_eq!(code_for_key(GHOSTTY_KEYS.len() as i32), None);
    }

    #[test]
    fn soft_keyboard_characters_find_their_key() {
        assert_eq!(key_for_char('c'), Some((22, false)));
        assert_eq!(key_for_char('C'), Some((22, true)));
        assert_eq!(key_for_char('|'), key_for_code("Backslash").map(|k| (k, true)));
        assert_eq!(key_for_char('~'), key_for_code("Backquote").map(|k| (k, true)));
        assert_eq!(key_for_char(' '), Some((63, false)));
        assert_eq!(key_for_char('\n'), Some((58, false)));
        assert_eq!(key_for_char('é'), None);
        assert_eq!(unshifted(22), 'c' as u32);
        assert_eq!(unshifted(key_for_code("Digit7").unwrap()), '7' as u32);
        assert_eq!(unshifted(key_for_code("Slash").unwrap()), '/' as u32);
        assert_eq!(unshifted(58), 0);
    }

    #[test]
    fn named_keys_resolve_without_a_code() {
        assert_eq!(key_for_name("Enter"), Some(58));
        assert_eq!(key_for_name("Esc"), Some(120));
        assert_eq!(key_for_name("Up"), Some(78));
        assert_eq!(key_for_name("F5"), Some(125));
        assert_eq!(key_for_name("F26"), None);
        assert_eq!(key_for_name("F"), None);
        assert_eq!(key_for_name("a"), None, "a character is not a named key");
    }

    #[test]
    fn sticky_modifiers_latch_once_lock_and_release() {
        let mut s = Sticky::default();
        assert_eq!(s.mods(), 0);
        s.ctrl = s.ctrl.tap();
        assert_eq!(s.mods(), mods::CTRL);
        s.used();
        assert_eq!(s.mods(), 0, "one tap is one key");
        s.ctrl = s.ctrl.tap().tap();
        s.alt = s.alt.tap();
        assert_eq!(s.mods(), mods::CTRL | mods::ALT);
        s.used();
        assert_eq!(s.mods(), mods::CTRL, "a locked Ctrl stays, a latched Alt goes");
        s.ctrl = s.ctrl.tap();
        assert_eq!(s, Sticky::default());
    }

    /// The owner: "in mobile key shortcuts there is no Shift key". The bar's
    /// Shift latches as Ctrl and Alt do: once, locked, off, and it combines.
    #[test]
    fn sticky_shift_latches_locks_and_combines() {
        let mut s = Sticky::default();
        s.shift = s.shift.tap();
        assert_eq!(s.mods(), mods::SHIFT);
        s.used();
        assert_eq!(s.mods(), 0, "one tap is one key");
        s.shift = s.shift.tap().tap();
        s.ctrl = s.ctrl.tap();
        assert_eq!(s.mods(), mods::SHIFT | mods::CTRL);
        s.used();
        assert_eq!(s.mods(), mods::SHIFT, "a locked Shift stays, a latched Ctrl goes");
        s.shift = s.shift.tap();
        assert_eq!(s, Sticky::default(), "a third tap lets it go");
        assert_eq!(accessory("shift"), Some(Accessory::Shift));
    }

    #[test]
    fn shift_types_the_other_character_of_a_key() {
        for (plain, shifted_) in [('a', 'A'), ('z', 'Z'), ('1', '!'), ('2', '@'), ('0', ')'), ('-', '_'), ('=', '+'), ('[', '{'), ('\\', '|'), (';', ':'), ('\'', '"'), (',', '<'), ('.', '>'), ('/', '?'), ('`', '~')] {
            assert_eq!(shifted(plain), shifted_, "{plain}");
            assert_eq!(shifted(shifted_), shifted_, "{shifted_} is already shifted");
        }
        assert_eq!(shifted(' '), ' ');
        assert_eq!(shifted('é'), 'É', "another script's letter takes its own uppercase");
        assert_eq!(shifted('ß'), 'ß', "no one-character uppercase: as it is");
        assert_eq!(shifted('日'), '日');
    }

    #[test]
    fn the_accessory_bar_names_every_key_once() {
        let mut names: Vec<&str> = BAR.iter().chain(MORE).map(|(n, _)| *n).collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n);
        for (_, a) in BAR.iter().chain(MORE) {
            if let Accessory::Key(code) = a {
                assert!(key_for_code(code).is_some(), "{code}");
            }
        }
        assert_eq!(accessory("esc"), Some(Accessory::Key("Escape")));
        assert_eq!(accessory("paste"), Some(Accessory::Paste));
        assert_eq!(accessory("nope"), None);
        // mobile/DESIGN.md: Esc, Tab, Ctrl, the four arrows, then a `+` for more.
        for need in ["esc", "tab", "shift", "ctrl", "left", "up", "down", "right"] {
            assert!(BAR.iter().any(|(n, _)| *n == need), "{need}");
        }
    }
}
