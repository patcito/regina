//! keys.json: the old desktop app's key table, without GPUI.
//!
//! ```json
//! {
//!   "global":     { "ctrl-shift-p": "app.palette", "ctrl-1": "tab.select:1" },
//!   "terminal":   { "ctrl-left": "send:\u001bb", "ctrl-v": "terminal.paste_image" },
//!   "mod:editor": { "ctrl-s": "editor.save" }
//! }
//! ```
//!
//! An action is a command (`tab.select:1`: the value fills its first argument,
//! through [`crate::commands::shorthand`]), an object
//! (`{"command":"layout.resize","args":{"id":"sidebar","px":240}}`),
//! `send:<text>` (types into the focused terminal), `terminal` (the program
//! gets the key: the binding is switched off where its section applies), or
//! `<mod>.<command>` (kept for that mod, never run here).
//!
//! Nothing here panics on a person's file: [`Keymap::parse`] keeps every
//! binding it understands and reports the rest in [`Keymap::problems`].

use std::collections::BTreeMap;
use std::path::Path;

use crate::commands::{find, ready, shorthand, validate_args};
use serde_json::{Map, Value, json};

/// The reserved shortcut that restores the default keys (and layout).
pub const ESCAPE_HATCH: &str = "ctrl-alt-shift-escape";

/// The shipped keys: prefix-free; plain ctrl+letter always stays with the
/// program. ctrl+shift here, cmd on macOS (with the Mac terminal editing keys).
#[cfg(target_os = "macos")]
pub const DEFAULTS: &str = include_str!("../defaults/keys.macos.json");
#[cfg(not(target_os = "macos"))]
pub const DEFAULTS: &str = include_str!("../defaults/keys.json");

/// Keys files from release tags, byte for byte: only a file identical to one of
/// these was never touched, so only it may be upgraded to [`DEFAULTS`].
#[cfg(any(not(target_os = "macos"), test))]
const SHIPPED_KEYS: &[&str] = &[
    include_str!("../defaults/shipped/v0.1.4-keys.json"),
    include_str!("../defaults/shipped/v0.1.5-keys.json"),
    include_str!("../defaults/shipped/v0.1.12-keys.json"),
    include_str!("../defaults/shipped/v0.1.18-keys.json"),
];
#[cfg(any(target_os = "macos", test))]
const SHIPPED_MACOS_KEYS: &[&str] = &[
    include_str!("../defaults/shipped/v0.1.4-keys.macos.json"),
    include_str!("../defaults/shipped/v0.1.5-keys.macos.json"),
    include_str!("../defaults/shipped/v0.1.15-keys.macos.json"),
    include_str!("../defaults/shipped/v0.1.18-keys.macos.json"),
];

/// The untouched shipped keys files of this platform, for [`load_text`].
#[cfg(not(target_os = "macos"))]
pub fn shipped() -> &'static [&'static str] {
    SHIPPED_KEYS
}

/// The untouched shipped keys files of this platform, for [`load_text`].
#[cfg(target_os = "macos")]
pub fn shipped() -> &'static [&'static str] {
    SHIPPED_MACOS_KEYS
}

/// A key with its modifiers, parsed from a chord like `ctrl-shift-p`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
    pub key: String,
}

#[derive(Clone, Copy)]
enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Cmd,
}

/// Every accepted spelling of a modifier, with its trailing dash.
const MODIFIER_PREFIXES: &[(&str, Modifier)] = &[
    ("ctrl-", Modifier::Ctrl),
    ("control-", Modifier::Ctrl),
    ("alt-", Modifier::Alt),
    ("option-", Modifier::Alt),
    ("shift-", Modifier::Shift),
    ("cmd-", Modifier::Cmd),
    ("super-", Modifier::Cmd),
    ("win-", Modifier::Cmd),
    ("meta-", Modifier::Cmd),
];

impl Chord {
    /// Read `ctrl-alt-shift-cmd-key`: modifiers are prefixes in any order and
    /// any spelling, repeated until what is left is the key, which may itself
    /// be `-` or `+` (`ctrl--`, `ctrl-+`). Key names are lower-cased and
    /// aliased (`esc` is `escape`, `arrowleft` is `left`).
    pub fn parse(s: &str) -> Result<Chord, String> {
        let mut chord = Chord { ctrl: false, alt: false, shift: false, cmd: false, key: String::new() };
        let mut rest = s.to_lowercase();
        loop {
            // A prefix is only a modifier while something is left after it, so
            // `ctrl--` ends on the `-` key and reads as ctrl plus dash.
            let mut stripped = None;
            for &(prefix, modifier) in MODIFIER_PREFIXES {
                if rest.len() > prefix.len() && rest.starts_with(prefix) {
                    stripped = Some((prefix, modifier));
                    break;
                }
            }
            let Some((prefix, modifier)) = stripped else { break };
            match modifier {
                Modifier::Ctrl => chord.ctrl = true,
                Modifier::Alt => chord.alt = true,
                Modifier::Shift => chord.shift = true,
                Modifier::Cmd => chord.cmd = true,
            }
            rest = rest[prefix.len()..].to_string();
        }
        // Nothing left, or only a modifier's own name with no key after it.
        if rest.is_empty() || MODIFIER_PREFIXES.iter().any(|&(prefix, _)| rest == prefix) {
            return Err(format!("{s:?} has no key after its modifiers"));
        }
        chord.key = key_name(&rest);
        Ok(chord)
    }

    /// The table's spelling: `ctrl-alt-shift-cmd-` in that order, then the key.
    pub fn canonical(&self) -> String {
        let mut out = String::new();
        for (on, prefix) in [(self.ctrl, "ctrl-"), (self.alt, "alt-"), (self.shift, "shift-"), (self.cmd, "cmd-")] {
            if on {
                out.push_str(prefix);
            }
        }
        out.push_str(&self.key.to_lowercase());
        out
    }

    /// How the keys dialog writes it: `Ctrl+Shift+P`, `Ctrl+PageDown`, `F2`.
    pub fn display(&self) -> String {
        let mut out = String::new();
        for (on, name) in [(self.ctrl, "Ctrl"), (self.alt, "Alt"), (self.cmd, "Cmd"), (self.shift, "Shift")] {
            if on {
                out.push_str(name);
                out.push('+');
            }
        }
        out.push_str(&key_display(&self.key));
        out
    }

    /// The platform's own names: `Ctrl+Shift+K`, with `Super` (Windows: `Win`)
    /// where macOS says `Cmd`. What the shortcut editor shows.
    pub fn display_platform(&self) -> String {
        let cmd = if cfg!(target_os = "macos") {
            "Cmd"
        } else if cfg!(target_os = "windows") {
            "Win"
        } else {
            "Super"
        };
        let mut out = String::new();
        for (on, name) in [(self.ctrl, "Ctrl"), (self.alt, "Alt"), (self.shift, "Shift"), (self.cmd, cmd)] {
            if on {
                out.push_str(name);
                out.push('+');
            }
        }
        out.push_str(&key_display(&self.key));
        out
    }
}

/// `esc` and its friends as the table's words.
fn key_name(key: &str) -> String {
    let name = match key {
        "esc" => "escape",
        "return" => "enter",
        "pgup" => "pageup",
        "pgdn" => "pagedown",
        "del" => "delete",
        "ins" => "insert",
        "arrowleft" => "left",
        "arrowright" => "right",
        "arrowup" => "up",
        "arrowdown" => "down",
        // X11 keysym names for the paging keys (a host may name a key by its keysym).
        "prior" | "page_up" | "kp_prior" | "kp_page_up" => "pageup",
        "next" | "page_down" | "kp_next" | "kp_page_down" => "pagedown",
        // Pat's keys.json (the old app named a key it had no word for by its keysym): his Ctrl+Tab
        // and Ctrl+Shift+Tab are written `ctrl-multi_key` and `ctrl-shift-multi_key`, and a Compose key
        // is no shortcut anyone binds, so the name reads as Tab. `iso_left_tab` is Shift+Tab's own name.
        "multi_key" | "iso_left_tab" | "iso_left tab" => "tab",
        "page up" => "pageup",
        "page down" => "pagedown",
        " " => "space",
        other => return other.to_string(),
    };
    name.to_string()
}

/// A key's label: one character upper-cased, a named key capitalised.
fn key_display(key: &str) -> String {
    let lower = key.to_lowercase();
    match lower.as_str() {
        "pageup" => "PageUp".into(),
        "pagedown" => "PageDown".into(),
        "tab" => "Tab".into(),
        "escape" => "Esc".into(),
        "enter" => "Enter".into(),
        "space" => "Space".into(),
        "backspace" => "Backspace".into(),
        "insert" => "Insert".into(),
        "delete" => "Delete".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "left" => "Left".into(),
        "right" => "Right".into(),
        "up" => "Up".into(),
        "down" => "Down".into(),
        "+" => "Plus".into(),
        "-" => "Minus".into(),
        "," => "Comma".into(),
        other => match keysym_label(other) {
            Some(label) => label,
            None => capitalised(other),
        },
    }
}

/// A human label for a key a host names by its raw X11 keysym (or a DOM name that reads like one):
/// `multi_key` is the Compose key, `dead_acute` a dead accent, `iso_level3_shift` AltGr,
/// `xf86audiomute` Mute. `None` for an ordinary key.
pub fn keysym_label(lower: &str) -> Option<String> {
    let fixed = match lower {
        "multi_key" | "compose" => "Compose",
        "iso_level3_shift" | "altgraph" | "alt_gr" | "mode_switch" => "AltGr",
        "iso_level5_shift" => "Level5",
        "iso_left_tab" => "Shift+Tab",
        "menu" | "contextmenu" | "apps" => "Menu",
        "print" | "sys_req" | "printscreen" => "PrintScreen",
        "pause" | "break" => "Pause",
        "scroll_lock" | "scrolllock" => "ScrollLock",
        "num_lock" | "numlock" => "NumLock",
        "caps_lock" | "capslock" => "CapsLock",
        "super_l" | "super_r" | "meta_l" | "meta_r" | "hyper_l" | "hyper_r" => "Super",
        "kp_enter" => "Num Enter",
        "kp_add" => "Num +",
        "kp_subtract" => "Num -",
        "kp_multiply" => "Num *",
        "kp_divide" => "Num /",
        "kp_decimal" | "kp_delete" => "Num .",
        "kp_equal" => "Num =",
        "kp_home" => "Num Home",
        "kp_end" => "Num End",
        "kp_insert" => "Num Insert",
        "kp_left" => "Num Left",
        "kp_right" => "Num Right",
        "kp_up" => "Num Up",
        "kp_down" => "Num Down",
        "kp_begin" => "Num 5",
        "xf86audiomute" | "audiomute" => "Mute",
        "xf86audioraisevolume" | "audiovolumeup" => "Volume Up",
        "xf86audiolowervolume" | "audiovolumedown" => "Volume Down",
        "xf86audioplay" | "mediaplaypause" => "Play",
        "xf86audiopause" => "Pause Media",
        "xf86audionext" | "medianexttrack" => "Next Track",
        "xf86audioprev" | "mediaprevioustrack" => "Previous Track",
        "xf86audiostop" | "mediastop" => "Stop Media",
        "xf86monbrightnessup" | "brightnessup" => "Brightness Up",
        "xf86monbrightnessdown" | "brightnessdown" => "Brightness Down",
        "xf86mail" | "launchmail" => "Mail",
        "xf86homepage" | "browserhome" => "Browser Home",
        "xf86search" | "browsersearch" => "Search",
        "xf86calculator" | "launchcalculator" => "Calculator",
        "xf86sleep" | "standby" => "Sleep",
        "xf86poweroff" | "power" => "Power",
        "xf86back" | "browserback" => "Browser Back",
        "xf86forward" | "browserforward" => "Browser Forward",
        "xf86favorites" | "browserfavorites" => "Favorites",
        "xf86explorer" => "Files",
        "unidentified" => "Unknown Key",
        _ => "",
    };
    if !fixed.is_empty() {
        return Some(fixed.to_string());
    }
    if let Some(rest) = lower.strip_prefix("dead_") {
        return Some(format!("Dead {}", capitalised(&rest.replace('_', " "))));
    }
    if let Some(rest) = lower.strip_prefix("kp_") {
        if rest.chars().count() == 1 {
            return Some(format!("Num {}", rest.to_uppercase()));
        }
    }
    if let Some(rest) = lower.strip_prefix("xf86") {
        return Some(rest.to_string()).filter(|r| !r.is_empty()).map(|r| capitalised(&r));
    }
    // Any other keysym name written with underscores: words, capitalised (`some_key` is `Some Key`).
    if lower.contains('_') && lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Some(lower.split('_').map(capitalised).collect::<Vec<_>>().join(" "));
    }
    None
}

/// `p` is `P`, `f12` is `F12`, `é` is `É`.
fn capitalised(lower: &str) -> String {
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Whether a KeyboardEvent names only a modifier (or a key that produces no
/// chord): the event has no chord of its own.
fn modifier_only(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let base = name.strip_suffix("left").or_else(|| name.strip_suffix("right")).unwrap_or(&name);
    matches!(
        base,
        "control"
            | "ctrl"
            | "shift"
            | "alt"
            | "altgraph"
            | "meta"
            | "super"
            | "os"
            | "hyper"
            | "symbol"
            | "capslock"
            | "numlock"
            | "fn"
            | "unidentified"
    )
}

/// A DOM KeyboardEvent as the chord string the table is keyed by: `key` is
/// `.key`, `code` is `.code`. Space, arrows, paging, Escape and Return get the
/// table's words, letters are lower-cased, and a key that makes no chord
/// (`Dead`, `Process`, a bare modifier) gives `""`.
///
/// The character the event gave is kept as it is, shift flag included: a
/// Ctrl+Shift+/ that arrives as `?` stays `ctrl-shift-?` (or `ctrl-?`), and
/// [`Keymap::lookup`] tries the spellings a shifted symbol needs.
pub fn chord_of_event(key: &str, code: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> String {
    if modifier_only(key) || modifier_only(code) {
        return String::new();
    }
    let lower = key.to_lowercase();
    if matches!(lower.as_str(), "dead" | "process" | "compose" | "spacebar") {
        return String::new();
    }
    let key = key_name(&lower);
    if key.is_empty() {
        return String::new();
    }
    let mut chord = String::new();
    for (on, prefix) in [(ctrl, "ctrl-"), (alt, "alt-"), (shift, "shift-"), (meta, "cmd-")] {
        if on {
            chord.push_str(prefix);
        }
    }
    chord.push_str(&key);
    chord
}

/// What a key does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// A command of [`crate::commands::COMMANDS`]: args is a JSON object (the
    /// shorthand applied) or Null for the argument-free form.
    Command { name: String, args: Value },
    /// `send:<text>`: typed into the focused terminal.
    Send(String),
    /// `terminal`: the program gets the key.
    Terminal,
    /// A `<mod>.<command>` that is not in the table: kept for that mod, never
    /// run here, reported as not ready.
    Module(String),
}

/// One key of keys.json, as the app uses it.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    /// `global`, `terminal`, or another section as written (`layout:x`, `mod:x`).
    pub section: String,
    /// The chord in the table's spelling: `ctrl-shift-p`.
    pub chord: String,
    /// How the keys dialog writes it: `Ctrl+Shift+P`.
    pub display: String,
    pub action: Action,
    /// The action as written, for the help and for errors.
    pub raw: String,
    /// Whether the app runs it yet: commands ask [`crate::commands::ready`].
    pub ready: bool,
}

/// keys.json parsed: what is bound, and what could not be.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keymap {
    pub bindings: Vec<Binding>,
    pub problems: Vec<String>,
}

/// A binding as written: a string action, or an object with typed arguments.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Raw {
    String(String),
    Object(Map<String, Value>),
}

/// Sections by name, and their keys: BTreeMaps, so nothing depends on the
/// order an editor wrote the file's keys in.
type Sections = BTreeMap<String, BTreeMap<String, Raw>>;

impl Keymap {
    /// Parse a keys.json. Never fails: text that is not JSON gives the default
    /// keys and a problem, and every bad entry is left out with a problem of
    /// its own (`section.key: reason`).
    pub fn parse(text: &str) -> Keymap {
        match serde_json::from_str::<Sections>(text) {
            Ok(sections) => build(sections),
            Err(e) => {
                let mut keymap = match serde_json::from_str::<Sections>(DEFAULTS) {
                    Ok(sections) => build(sections),
                    Err(_) => Keymap::default(),
                };
                keymap.problems.insert(0, format!("keys.json is not valid JSON ({e}); using the default keys"));
                keymap
            }
        }
    }

    /// The shipped keys.
    pub fn defaults() -> Keymap {
        Keymap::parse(DEFAULTS)
    }

    /// What a key does in `section` (`global` or `terminal`): the exact chord
    /// first, then the spellings a shifted symbol needs on a US layout — the
    /// chord without shift (`ctrl-shift-?` finds `ctrl-?`) and the unshifted
    /// symbol with shift (`ctrl-?` finds `ctrl-shift-/`). A `terminal` lookup
    /// does not fall back to `global`: the caller tries that itself.
    pub fn lookup(&self, section: &str, chord: &str) -> Option<&Binding> {
        let mut candidates = vec![chord.to_lowercase()];
        candidates.extend(shifted_variants(chord));
        for candidate in &candidates {
            for binding in &self.bindings {
                if binding.section == section && binding.chord == *candidate {
                    return Some(binding);
                }
            }
        }
        None
    }

    /// Every binding of a command, in any section, for the palette's key
    /// column and the help.
    pub fn keys_for(&self, command: &str) -> Vec<&Binding> {
        self.bindings
            .iter()
            .filter(|binding| match &binding.action {
                Action::Command { name, .. } => name == command,
                Action::Send(_) | Action::Terminal | Action::Module(_) => false,
            })
            .collect()
    }
}

/// The other chords an event may have meant: a shifted symbol arrives either
/// spelled out (`ctrl-shift-?`) or as the symbol alone (`ctrl-?`), and the file
/// may have written either the symbol or its unshifted key plus shift.
fn shifted_variants(chord: &str) -> Vec<String> {
    let Ok(parsed) = Chord::parse(chord) else { return Vec::new() };
    let mut out = Vec::new();
    // Ctrl+Shift+/ that came through as "?" without a shift flag, and the like.
    // Only symbols: dropping shift from a letter would make Ctrl+Shift+P a
    // Ctrl+P, which the person may have bound on purpose.
    if parsed.shift && is_symbol(&parsed.key) {
        let mut without = parsed.clone();
        without.shift = false;
        out.push(without.canonical());
    }
    if let Some(base) = unshifted(&parsed.key) {
        let mut shifted = parsed.clone();
        shifted.key = base.to_string();
        shifted.shift = true;
        out.push(shifted.canonical());
    }
    out
}

fn is_symbol(key: &str) -> bool {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => !c.is_alphanumeric(),
        _ => false,
    }
}

/// The key a US layout gives without shift, for a shifted symbol.
fn unshifted(key: &str) -> Option<&'static str> {
    Some(match key {
        "?" => "/",
        "+" => "=",
        "_" => "-",
        "{" => "[",
        "}" => "]",
        "|" => "\\",
        ":" => ";",
        "\"" => "'",
        "<" => ",",
        ">" => ".",
        "~" => "`",
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        _ => return None,
    })
}

/// `global` first, then `terminal`, then the rest by name.
fn section_rank(section: &str) -> (u8, &str) {
    match section {
        "global" => (0, "global"),
        "terminal" => (1, "terminal"),
        other => (2, other),
    }
}

/// Every entry of a parsed file, skipping and reporting what does not work.
fn build(sections: Sections) -> Keymap {
    let mut bindings = Vec::new();
    let mut problems = Vec::new();
    for (section, keys) in &sections {
        for (key, raw) in keys {
            if let Some(entry) = binding(section, key, raw, &mut problems) {
                bindings.push(entry);
            }
        }
    }
    // Two lines that are the same key once spelled the same way (`ctrl-tab` and `ctrl-multi_key`): the
    // line the person wrote wins over the one that is the shipped default, and the clash is reported.
    let shipped = shipped_actions();
    let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut keep: Vec<bool> = vec![true; bindings.len()];
    for (i, b) in bindings.iter().enumerate() {
        match seen.get(&(b.section.clone(), b.chord.clone())).copied() {
            None => {
                seen.insert((b.section.clone(), b.chord.clone()), i);
            }
            Some(j) => {
                let default = shipped.get(&(b.section.clone(), b.chord.clone()));
                let (win, lose) = if default.is_some_and(|d| *d == bindings[j].raw) { (i, j) } else { (j, i) };
                if bindings[win].raw != bindings[lose].raw {
                    problems.push(format!(
                        "{}: {} is written twice, as {} and as {}; using {}",
                        b.section, b.display, bindings[win].raw, bindings[lose].raw, bindings[win].raw
                    ));
                }
                keep[lose] = false;
                seen.insert((b.section.clone(), b.chord.clone()), win);
            }
        }
    }
    let mut at = 0;
    bindings.retain(|_| {
        at += 1;
        keep[at - 1]
    });
    // Within a section the file's own order is not kept (BTreeMap), so the
    // keys dialog and the palette read by chord.
    bindings
        .sort_by(|a, b| section_rank(&a.section).cmp(&section_rank(&b.section)).then_with(|| a.chord.cmp(&b.chord)));
    Keymap { bindings, problems }
}

/// The shipped keys by (section, chord): the action as written.
fn shipped_actions() -> BTreeMap<(String, String), String> {
    let mut out = BTreeMap::new();
    if let Ok(sections) = serde_json::from_str::<Sections>(DEFAULTS) {
        for (section, keys) in sections {
            for (key, raw) in keys {
                if let (Ok(c), Raw::String(text)) = (Chord::parse(&key), raw) {
                    out.insert((section.clone(), c.canonical()), text);
                }
            }
        }
    }
    out
}

/// One entry, or `None` with the reason pushed onto `problems`.
fn binding(section: &str, key: &str, raw: &Raw, problems: &mut Vec<String>) -> Option<Binding> {
    let place = format!("{section}.{key}");
    let chord = match Chord::parse(key) {
        Ok(chord) => chord,
        Err(e) => {
            problems.push(format!("{place}: {e}"));
            return None;
        }
    };
    let canonical = chord.canonical();
    if canonical == ESCAPE_HATCH {
        problems.push(format!("{ESCAPE_HATCH} is reserved for resetting Regina"));
        return None;
    }
    let (action, written) = match raw {
        Raw::String(text) => match action_of_string(text) {
            Ok(action) => (action, text.clone()),
            Err(e) => {
                problems.push(format!("{place}: {e}"));
                return None;
            }
        },
        Raw::Object(object) => match action_of_object(object) {
            Ok(action) => (action, Value::Object(object.clone()).to_string()),
            Err(e) => {
                problems.push(format!("{place}: {e}"));
                return None;
            }
        },
    };
    // A `terminal` binding says "the program gets this key"; globally there is
    // no program, so it is simply not bound.
    if action == Action::Terminal && section == "global" {
        return None;
    }
    let is_ready = match &action {
        Action::Command { name, .. } => ready(name),
        Action::Send(_) | Action::Terminal => true,
        Action::Module(_) => false,
    };
    Some(Binding {
        section: section.to_string(),
        chord: canonical,
        display: chord.display(),
        action,
        raw: written,
        ready: is_ready,
    })
}

/// 0.1.0's words in a keys.json from then (installed once, so still theirs):
/// projects became spaces, contexts tabs, the start popup the new tab.
fn current(action: &str) -> String {
    if action == "mod.open:start" {
        return "tab.new".into();
    }
    let command = |a: &str| find(a.split_once(':').map_or(a, |(name, _)| name)).is_some();
    for (old, new) in [("project.", "space."), ("context.", "tab.")] {
        if let Some(rest) = action.strip_prefix(old) {
            let renamed = format!("{new}{rest}");
            // Only a command that was renamed: a mod named `project` keeps its own.
            if command(&renamed) && !command(action) {
                return renamed;
            }
        }
    }
    action.to_owned()
}

/// A string action: a command with its shorthand value, `send:<text>`,
/// `terminal`, or a mod's command.
fn action_of_string(text: &str) -> Result<Action, String> {
    let action = current(text);
    if action == "terminal" {
        return Ok(Action::Terminal);
    }
    if let Some(sent) = action.strip_prefix("send:") {
        return Ok(Action::Send(sent.to_string()));
    }
    let (name, value) = match action.split_once(':') {
        Some((name, value)) => (name, Some(value)),
        None => (action.as_str(), None),
    };
    if let Some(command) = find(name) {
        let args = match value {
            Some(value) => shorthand(command, value),
            None => Value::Null,
        };
        return Ok(Action::Command { name: command.name.to_string(), args });
    }
    // A mod's own command: kept, never run here, reported not ready.
    if let Some((module, command)) = name.split_once('.') {
        if !module.is_empty() && !command.is_empty() {
            return Ok(Action::Module(name.to_string()));
        }
    }
    Err(format!("unknown action {action:?}"))
}

/// An object action: a command with typed arguments.
fn action_of_object(object: &Map<String, Value>) -> Result<Action, String> {
    if let Some(field) = object.keys().find(|field| !matches!(field.as_str(), "command" | "args")) {
        return Err(format!("unknown key binding field {field:?}; use command and args"));
    }
    let name = object.get("command").and_then(Value::as_str).ok_or("key binding command must be a string")?;
    let name = current(name);
    let command = find(&name).ok_or_else(|| format!("unknown command {name:?}"))?;
    let args = object.get("args").cloned().unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return Err(format!("{name}: key binding args must be an object"));
    }
    validate_args(command, &args)?;
    Ok(Action::Command { name: command.name.to_string(), args })
}


/// An action as the file wrote it (a string or an object), for the shortcut editor.
pub fn action_of_value(raw: &Value) -> Result<Action, String> {
    match raw {
        Value::String(text) => action_of_string(text),
        Value::Object(object) => action_of_object(object),
        _ => Err("an action is a string or an object".into()),
    }
}

/// Whether two chords are the same key: equal, or one is the other's shifted-symbol
/// spelling (`ctrl-?` and `ctrl-shift-/`).
pub fn same_key(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    a == b || shifted_variants(&a).contains(&b) || shifted_variants(&b).contains(&a)
}

/// keys.json in `dir`: written from [`DEFAULTS`] when missing, replaced by it
/// when the file is byte-identical to an untouched shipped one, otherwise read
/// as it is. Returns the text and its revision ("none" when the file could not
/// be read, in which case the default keys are used).
pub fn load(dir: &Path) -> (Keymap, String) {
    let path = dir.join("keys.json");
    match load_text(&path, DEFAULTS, shipped()) {
        Ok(text) => (Keymap::parse(&text), revision_of(text.as_bytes())),
        Err(_) => (Keymap::parse(DEFAULTS), "none".to_string()),
    }
}

/// Read `path`, installing (or upgrading to) `defaults`: a file identical to
/// one of the `originals` was never touched, so it may be replaced; anything
/// else is the person's and stays.
pub fn load_text(path: &Path, defaults: &str, originals: &[&str]) -> Result<String, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::write(path, defaults).map_err(|e| format!("{}: {e}", path.display()))?;
            return Ok(defaults.to_string());
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if text != defaults && originals.contains(&text.as_str()) {
        std::fs::write(path, defaults).map_err(|e| format!("{}: {e}", path.display()))?;
        return Ok(defaults.to_string());
    }
    Ok(text)
}

/// Only the revision of keys.json (cheap, no parse), to notice a hand edit:
/// its length and an FNV-1a hash of its bytes, `none` when it is missing.
pub fn revision(dir: &Path) -> String {
    match std::fs::read(dir.join("keys.json")) {
        Ok(bytes) => revision_of(&bytes),
        Err(_) => "none".to_string(),
    }
}

fn revision_of(bytes: &[u8]) -> String {
    format!("{:x}-{:016x}", bytes.len(), fnv1a(bytes))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The escape hatch: keys.json is kept aside as keys.json.old (an older one is
/// replaced) and the default keys are written.
pub fn reset(dir: &Path) -> Result<(), String> {
    let path = dir.join("keys.json");
    let old = dir.join("keys.json.old");
    if path.exists() {
        if old.exists() {
            std::fs::remove_file(&old).map_err(|e| format!("{}: {e}", old.display()))?;
        }
        std::fs::rename(&path, &old).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    std::fs::write(&path, DEFAULTS).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The keys the lookups test binds: the same chords on every platform, so
    /// the test says what the table does rather than what macOS ships.
    const SAMPLE: &str = r#"{
        "global": {
            "ctrl-shift-p": "app.palette",
            "alt-3": "space.select:3",
            "ctrl-?": "app.help",
            "ctrl-shift-/": "app.help",
            "ctrl-shift-?": "app.help"
        },
        "terminal": { "ctrl-left": "send:\u001bb", "ctrl-v": "terminal.paste_image" }
    }"#;

    /// A fresh directory per call: tests run in parallel, and a rerun must not
    /// find the last run's files.
    fn temp_dir(name: &str) -> std::path::PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("regina-keymap-{}-{n}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temp dir");
        dir
    }

    /// The command a chord runs, for short assertions.
    fn bound(keymap: &Keymap, section: &str, chord: &str) -> Option<String> {
        match &keymap.lookup(section, chord)?.action {
            Action::Command { name, .. } => Some(name.clone()),
            Action::Send(text) => Some(format!("send:{text}")),
            Action::Terminal => Some("terminal".into()),
            Action::Module(name) => Some(format!("module:{name}")),
        }
    }

    #[test]
    fn the_defaults_parse_with_no_problems() {
        let keymap = Keymap::defaults();
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        assert!(!keymap.bindings.is_empty());
    }

    #[test]
    fn every_default_binding_is_bound() {
        let keymap = Keymap::defaults();
        let sections: BTreeMap<String, BTreeMap<String, Value>> =
            serde_json::from_str(DEFAULTS).expect("the defaults are JSON");
        let mut expected = 0;
        for (section, keys) in &sections {
            for (key, action) in keys {
                // A `terminal` action in global is switched off, not bound.
                if section == "global" && action.as_str() == Some("terminal") {
                    continue;
                }
                expected += 1;
                let chord = Chord::parse(key).expect("a default chord").canonical();
                let binding = keymap
                    .bindings
                    .iter()
                    .find(|binding| binding.section == *section && binding.chord == chord)
                    .unwrap_or_else(|| panic!("{section}.{key} is not bound"));
                let written = match action {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                assert_eq!(binding.raw, written, "{section}.{key}");
            }
        }
        assert_eq!(keymap.bindings.len(), expected);
    }

    #[test]
    fn the_defaults_bind_the_palette_and_the_help() {
        // Both shipped files bind these, with their own modifier.
        for command in ["app.palette", "app.help", "app.settings", "tab.next", "space.select"] {
            assert!(!Keymap::defaults().keys_for(command).is_empty(), "{command}");
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_linux_defaults_use_ctrl_shift_p_for_the_palette() {
        assert_eq!(bound(&Keymap::defaults(), "global", "ctrl-shift-p").as_deref(), Some("app.palette"));
        assert_eq!(bound(&Keymap::defaults(), "terminal", "ctrl-left"), Some("send:\u{1b}b".into()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_mac_defaults_use_cmd_shift_p_for_the_palette() {
        assert_eq!(bound(&Keymap::defaults(), "global", "cmd-shift-p").as_deref(), Some("app.palette"));
        assert_eq!(bound(&Keymap::defaults(), "terminal", "alt-left"), Some("send:\u{1b}b".into()));
    }

    #[test]
    fn lookups_find_the_exact_chord_and_its_shorthand_arguments() {
        let keymap = Keymap::parse(SAMPLE);
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        assert_eq!(
            keymap.lookup("global", "ctrl-shift-p").map(|b| b.action.clone()),
            Some(Action::Command { name: "app.palette".into(), args: Value::Null })
        );
        assert_eq!(
            keymap.lookup("global", "alt-3").map(|b| b.action.clone()),
            Some(Action::Command { name: "space.select".into(), args: json!({ "index": 3 }) })
        );
        assert_eq!(bound(&keymap, "terminal", "ctrl-left"), Some("send:\u{1b}b".into()));
        // No fallback between sections: the caller tries global itself.
        assert!(keymap.lookup("global", "ctrl-left").is_none());
        assert!(keymap.lookup("terminal", "ctrl-shift-p").is_none());
        assert!(keymap.lookup("nowhere", "ctrl-shift-p").is_none());
    }

    #[test]
    fn a_shifted_symbol_finds_its_other_spellings() {
        let keymap = Keymap::parse(SAMPLE);
        for chord in ["ctrl-?", "ctrl-shift-?", "ctrl-shift-/"] {
            assert_eq!(bound(&keymap, "global", chord).as_deref(), Some("app.help"), "{chord}");
        }
        // The event the platforms send for Ctrl+Shift+/: the symbol the event
        // gave, with or without the shift flag.
        for shift in [false, true] {
            let event = chord_of_event("?", "Slash", true, false, shift, false);
            assert_eq!(bound(&keymap, "global", &event).as_deref(), Some("app.help"), "{event}");
        }
        // A file that writes only the unshifted symbol plus shift still matches.
        let shifted = Keymap::parse(r#"{"global":{"ctrl-shift-/":"app.help"}}"#);
        for chord in ["ctrl-?", "ctrl-shift-?", "ctrl-shift-/"] {
            assert!(shifted.lookup("global", chord).is_some(), "{chord}");
        }
        // Letters keep their shift: Ctrl+Shift+P is not Ctrl+P.
        let letter = Keymap::parse(r#"{"global":{"ctrl-p":"app.palette"}}"#);
        assert!(letter.lookup("global", "ctrl-shift-p").is_none());
    }

    #[test]
    fn events_become_the_chords_the_table_is_keyed_by() {
        assert_eq!(chord_of_event("ArrowLeft", "ArrowLeft", true, false, false, false), "ctrl-left");
        assert_eq!(chord_of_event("P", "KeyP", true, false, true, false), "ctrl-shift-p");
        assert_eq!(chord_of_event(" ", "Space", false, true, false, false), "alt-space");
        assert_eq!(chord_of_event("PageDown", "PageDown", true, false, false, false), "ctrl-pagedown");
        assert_eq!(chord_of_event("Escape", "Escape", false, false, false, false), "escape");
        assert_eq!(chord_of_event("Return", "Enter", false, false, false, false), "enter");
        assert_eq!(chord_of_event("2", "Digit2", true, false, false, false), "ctrl-2");
        assert_eq!(chord_of_event("Q", "KeyQ", false, false, false, true), "cmd-q");
        // Keys that make no chord of their own.
        for (key, code) in [
            ("Dead", "Quote"),
            ("Process", "KeyP"),
            ("Unidentified", "Unidentified"),
            ("Control", "ControlLeft"),
            ("Shift", "ShiftRight"),
            ("Alt", "AltLeft"),
            ("Meta", "MetaLeft"),
            ("", ""),
        ] {
            assert_eq!(chord_of_event(key, code, true, false, true, true), "", "{key}");
        }
    }

    /// The DOM key a chord's key is typed as.
    fn dom_key(key: &str, shift: bool) -> String {
        match key {
            "left" => "ArrowLeft".into(),
            "right" => "ArrowRight".into(),
            "up" => "ArrowUp".into(),
            "down" => "ArrowDown".into(),
            "space" => " ".into(),
            k if k.chars().count() == 1 => if shift { k.to_uppercase() } else { k.to_string() },
            k => {
                let mut c = k.chars();
                let first = c.next().map(|f| f.to_uppercase().to_string()).unwrap_or_default();
                match k {
                    "pageup" => "PageUp".into(),
                    "pagedown" => "PageDown".into(),
                    k if k.starts_with('f') && k[1..].parse::<u8>().is_ok() => k.to_uppercase(),
                    _ => format!("{first}{}", c.collect::<String>()),
                }
            }
        }
    }

    /// Pat's report: Alt+] / Alt+[ and Ctrl+Tab / Ctrl+Shift+Tab did nothing
    /// although the palette listed them. Every key the defaults bind (the
    /// punctuation, Tab, F-keys, paging, Alt+digits included) must be found
    /// from the event the host delivers for it.
    #[test]
    fn every_default_binding_is_found_from_the_event_that_types_it() {
        let map = Keymap::defaults();
        let mut checked = 0;
        for b in map.bindings.iter().filter(|b| b.section == "global" || b.section == "terminal") {
            let c = Chord::parse(&b.chord).expect("a chord");
            let key = dom_key(&c.key, c.shift);
            let got = chord_of_event(&key, "", c.ctrl, c.alt, c.shift, c.cmd);
            assert!(map.lookup(&b.section, &got).is_some_and(|f| f.chord == b.chord), "{}: the event {key:?} gives {got:?}", b.chord);
            checked += 1;
        }
        assert!(checked > 40, "only {checked} bindings were examined");
        for (key, ctrl, alt, shift, want) in [
            ("]", false, true, false, "alt-]"),
            ("[", false, true, false, "alt-["),
            ("Tab", true, false, false, "ctrl-tab"),
            ("Tab", true, false, true, "ctrl-shift-tab"),
        ] {
            assert_eq!(chord_of_event(key, "", ctrl, alt, shift, false), want);
            assert!(map.lookup("global", want).is_some(), "{want} is bound");
        }
    }

    /// Pat's screenshot: space.next and space.prev showed `Ctrl+Multi_key` and `Ctrl+Shift+Multi_key`,
    /// a raw keysym leaking through. Every such name reads as a key a person knows, whichever
    /// way the file or the host spells it, and an alias keeps the file's own spelling working.
    #[test]
    fn raw_keysym_names_read_as_human_labels() {
        for (chord, shown) in [
            ("ctrl-compose", "Ctrl+Compose"),
            ("ctrl-shift-multi_key", "Ctrl+Shift+Tab"),
            ("ctrl-iso_level3_shift", "Ctrl+AltGr"),
            ("alt-dead_acute", "Alt+Dead Acute"),
            ("ctrl-xf86audiomute", "Ctrl+Mute"),
            ("ctrl-xf86audioraisevolume", "Ctrl+Volume Up"),
            ("kp_add", "Num +"),
            ("ctrl-kp_5", "Ctrl+Num 5"),
            ("ctrl-menu", "Ctrl+Menu"),
            ("ctrl-print", "Ctrl+PrintScreen"),
            ("ctrl-prior", "Ctrl+PageUp"),
            ("ctrl-shift-next", "Ctrl+Shift+PageDown"),
            ("ctrl-page_down", "Ctrl+PageDown"),
            ("ctrl-some_odd_key", "Ctrl+Some Odd Key"),
            ("ctrl-f5", "Ctrl+F5"),
            ("ctrl-é", "Ctrl+É"),
        ] {
            let c = Chord::parse(chord).expect(chord);
            assert_eq!(c.display(), shown, "{chord}");
            assert!(!c.display().contains('_'), "{chord} leaks a raw name: {}", c.display());
        }
        // The paging keysyms are the paging keys: one binding, found from either name.
        assert_eq!(Chord::parse("ctrl-shift-next").unwrap().canonical(), "ctrl-shift-pagedown");
        // The old app's name for his Ctrl+Tab reads as Tab, and a Tab event finds it.
        let map = Keymap::parse(r#"{"global":{"ctrl-multi_key":"space.next","ctrl-shift-multi_key":"space.prev"}}"#);
        assert!(map.problems.is_empty(), "{:?}", map.problems);
        let shown: Vec<String> = map.keys_for("space.next").iter().map(|b| b.display.clone()).collect();
        assert_eq!(shown, vec!["Ctrl+Tab"]);
        assert!(map.lookup("global", &chord_of_event("Tab", "", true, false, false, false)).is_some());
        assert!(map.lookup("global", &chord_of_event("Multi_key", "", true, false, false, false)).is_some());
        assert!(map.lookup("global", &chord_of_event("ISO_Left_Tab", "", true, false, true, false)).is_some());
    }

    /// Pat's own keys.json, whole (tests/fixtures/pat-keys.json): every chord is understood, every
    /// action is one the app runs (but `mod.open:picker`, the old app's mod picker, which Exact has
    /// no counterpart of), and his Ctrl+Tab (written `ctrl-multi_key` by the old app) beats the
    /// shipped `ctrl-tab` line it collides with, with the clash reported rather than hidden.
    #[test]
    fn pats_whole_keys_json_is_understood_and_his_ctrl_tab_wins() {
        let text = include_str!("../tests/fixtures/pat-keys.json");
        let map = Keymap::parse(text);
        let tab = |ctrl: bool, shift: bool| chord_of_event("Tab", "", ctrl, false, shift, false);
        assert_eq!(bound(&map, "global", &tab(true, false)).as_deref(), Some("space.next"));
        assert_eq!(bound(&map, "global", &tab(true, true)).as_deref(), Some("space.prev"));
        assert_eq!(map.problems.len(), 2, "{:?}", map.problems);
        assert!(map.problems.iter().all(|p| p.contains("is written twice")), "{:?}", map.problems);
        let sections: BTreeMap<String, BTreeMap<String, Value>> = serde_json::from_str(text).unwrap();
        let mut not_run = Vec::new();
        let mut checked = 0;
        for (section, keys) in &sections {
            for (key, action) in keys {
                let chord = Chord::parse(key).unwrap_or_else(|e| panic!("{key}: {e}"));
                let want = action.as_str().unwrap();
                let found = map.lookup(section, &chord.canonical()).unwrap_or_else(|| panic!("{section} {key} is not bound"));
                // The two lines the clash dropped are the shipped Tab ones.
                if matches!(key.as_str(), "ctrl-tab" | "ctrl-shift-tab") {
                    assert_ne!(found.raw, want);
                    continue;
                }
                assert_eq!(found.raw, want, "{section} {key}");
                if !found.ready {
                    not_run.push(format!("{key} {want}"));
                }
                checked += 1;
            }
        }
        assert_eq!(checked, 64, "every other line of the file");
        assert_eq!(not_run, vec!["ctrl-shift-k mod.open:picker".to_string()], "the only chord whose action Exact does not run yet");
    }

    #[test]
    fn chords_read_modifiers_in_any_order_and_keep_dash_and_plus() {
        let dash = Chord::parse("ctrl--").expect("a dash key");
        assert_eq!(dash.key, "-");
        assert_eq!(dash.canonical(), "ctrl--");
        assert_eq!(Chord::parse("ctrl-+").expect("a plus key").canonical(), "ctrl-+");
        assert_eq!(Chord::parse("ctrl-=").expect("an equals key").key, "=");
        // Other names for the same modifiers.
        assert_eq!(Chord::parse("shift-cmd-option-p").expect("aliases").canonical(), "alt-shift-cmd-p");
        assert_eq!(Chord::parse("super-x").expect("super").canonical(), "cmd-x");
        assert_eq!(Chord::parse("win-x").expect("win").canonical(), "cmd-x");
        assert_eq!(Chord::parse("meta-x").expect("meta").canonical(), "cmd-x");
        assert_eq!(Chord::parse("control-shift-tab").expect("control").canonical(), "ctrl-shift-tab");
        // Key names are lower-cased and aliased.
        let names = [
            ("esc", "escape"),
            ("return", "enter"),
            ("pgup", "pageup"),
            ("pgdn", "pagedown"),
            ("del", "delete"),
            ("ins", "insert"),
            ("arrowleft", "left"),
            ("arrowright", "right"),
            ("arrowup", "up"),
            ("arrowdown", "down"),
            ("PageUp", "pageup"),
        ];
        for (written, expected) in names {
            assert_eq!(Chord::parse(written).expect(written).key, expected, "{written}");
        }
        assert_eq!(Chord::parse("Ctrl-Shift-P").expect("any case").canonical(), "ctrl-shift-p");
        // A chord needs a key.
        for empty in ["", "ctrl-", "cmd-shift-", "option-"] {
            assert!(Chord::parse(empty).is_err(), "{empty:?}");
        }
    }

    #[test]
    fn chords_display_the_way_the_dialog_writes_them() {
        let display = |chord: &str| Chord::parse(chord).expect(chord).display();
        assert_eq!(display("ctrl-shift-p"), "Ctrl+Shift+P");
        assert_eq!(display("ctrl-pagedown"), "Ctrl+PageDown");
        assert_eq!(display("alt-left"), "Alt+Left");
        assert_eq!(display("f2"), "F2");
        assert_eq!(display("f12"), "F12");
        assert_eq!(display("ctrl-shift-/"), "Ctrl+Shift+/");
        assert_eq!(display("ctrl-?"), "Ctrl+?");
        assert_eq!(display("cmd-shift-p"), "Cmd+Shift+P");
        assert_eq!(display("option-shift-enter"), "Alt+Shift+Enter");
        assert_eq!(display("esc"), "Esc");
        assert_eq!(display("ctrl-shift-tab"), "Ctrl+Shift+Tab");
        assert_eq!(display("space"), "Space");
    }

    #[test]
    fn the_old_words_are_renamed() {
        let keymap = Keymap::parse(
            r#"{"global":{"ctrl-shift-n":"project.new","f3":"context.new","f4":"mod.open:start","f5":"project.close:1"}}"#,
        );
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        assert_eq!(bound(&keymap, "global", "ctrl-shift-n"), Some("space.new".into()));
        assert_eq!(bound(&keymap, "global", "f3"), Some("tab.new".into()));
        assert_eq!(bound(&keymap, "global", "f4"), Some("tab.new".into()));
        assert_eq!(bound(&keymap, "global", "f5"), Some("space.close".into()));
        // The raw action stays as written, for the help.
        assert_eq!(keymap.lookup("global", "ctrl-shift-n").expect("bound").raw, "project.new");
    }

    #[test]
    fn text_that_is_not_json_falls_back_to_the_defaults() {
        let keymap = Keymap::parse("{ this is not json");
        assert_eq!(keymap.bindings, Keymap::defaults().bindings);
        assert_eq!(keymap.problems.len(), 1);
        assert!(keymap.problems[0].contains("not valid JSON"), "{:?}", keymap.problems);
    }

    #[test]
    fn an_unknown_action_is_a_problem_and_that_key_is_not_bound() {
        let keymap = Keymap::parse(r#"{"global":{"ctrl-shift-q":"nonsense","f9":"nonsense.","f10":"app.palette"}}"#);
        assert_eq!(keymap.bindings.len(), 1, "{:?}", keymap.bindings);
        assert_eq!(bound(&keymap, "global", "f10"), Some("app.palette".into()));
        assert_eq!(
            keymap.problems,
            vec![
                "global.ctrl-shift-q: unknown action \"nonsense\"".to_string(),
                "global.f9: unknown action \"nonsense.\"".to_string(),
            ]
        );
    }

    #[test]
    fn the_escape_hatch_is_reserved() {
        let keymap = Keymap::parse(&format!(r#"{{"global":{{"{ESCAPE_HATCH}":"app.reset"}}}}"#));
        assert!(keymap.bindings.is_empty());
        assert_eq!(keymap.problems, vec!["ctrl-alt-shift-escape is reserved for resetting Regina".to_string()]);
        // However the modifiers are written.
        for chord in ["ctrl-alt-shift-escape", "shift-ctrl-alt-escape", "option-control-shift-escape"] {
            let keymap = Keymap::parse(&format!(r#"{{"terminal":{{"{chord}":"app.reset"}}}}"#));
            assert!(keymap.bindings.is_empty(), "{chord}");
            assert!(!keymap.problems.is_empty(), "{chord}");
        }
        // The defaults do not bind it: the app adds it itself.
        assert!(Keymap::defaults().lookup("global", ESCAPE_HATCH).is_none());
    }

    #[test]
    fn a_mod_command_is_kept_but_never_ready() {
        let keymap = Keymap::parse(r#"{"mod:editor":{"ctrl-s":"editor.save","ctrl-shift-s":"editor.save:all"}}"#);
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        let binding = keymap.lookup("mod:editor", "ctrl-s").expect("bound");
        assert_eq!(binding.action, Action::Module("editor.save".into()));
        assert_eq!(binding.section, "mod:editor");
        assert_eq!(binding.display, "Ctrl+S");
        assert!(!binding.ready);
        assert!(keymap.keys_for("editor.save").is_empty(), "a mod's command is not the app's");
    }

    #[test]
    fn keys_for_lists_every_key_of_a_command() {
        let keymap = Keymap::parse(SAMPLE);
        let palette = keymap.keys_for("app.palette");
        assert_eq!(palette.len(), 1);
        assert_eq!(palette[0].chord, "ctrl-shift-p");
        assert_eq!(palette[0].display, "Ctrl+Shift+P");
        let mut help: Vec<&str> = keymap.keys_for("app.help").iter().map(|b| b.chord.as_str()).collect();
        help.sort();
        assert_eq!(help, ["ctrl-?", "ctrl-shift-/", "ctrl-shift-?"]);
        assert!(keymap.keys_for("nonsense").is_empty());
    }

    #[test]
    fn bindings_are_ordered_by_section_then_chord() {
        let keymap = Keymap::parse(
            r#"{"zzz":{"f1":"space.next"},"terminal":{"shift-insert":"terminal.paste","ctrl-shift-c":"terminal.copy"},"global":{"f2":"app.palette","ctrl-1":"tab.select:1"}}"#,
        );
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        let sections: Vec<&str> = keymap.bindings.iter().map(|b| b.section.as_str()).collect();
        assert_eq!(sections, ["global", "global", "terminal", "terminal", "zzz"]);
        let global: Vec<&str> =
            keymap.bindings.iter().filter(|b| b.section == "global").map(|b| b.chord.as_str()).collect();
        assert_eq!(global, ["ctrl-1", "f2"]);
    }

    #[test]
    fn object_bindings_pass_typed_arguments() {
        let keymap = Keymap::parse(r#"{"global":{"f6":{"command":"terminal.pin","args":{"terminal":"t7","pinned":true}}}}"#);
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        let binding = keymap.lookup("global", "f6").expect("bound");
        assert_eq!(
            binding.action,
            Action::Command { name: "terminal.pin".into(), args: json!({ "terminal": "t7", "pinned": true }) }
        );
        // As written, compactly.
        assert_eq!(binding.raw, r#"{"args":{"pinned":true,"terminal":"t7"},"command":"terminal.pin"}"#);
        assert!(!binding.ready);
        // No args at all is the argument-free form.
        let bare = Keymap::parse(r#"{"terminal":{"f6":{"command":"app.palette"}}}"#);
        assert_eq!(
            bare.lookup("terminal", "f6").map(|b| b.action.clone()),
            Some(Action::Command { name: "app.palette".into(), args: json!({}) })
        );
    }

    #[test]
    fn bad_object_bindings_are_reported_not_bound() {
        for text in [
            r#"{"global":{"f6":{"command":"layout.resize","args":{"typo":240}}}}"#,
            r#"{"global":{"f6":{"command":"layout.resize","args":{"id":123}}}}"#,
            r#"{"global":{"f6":{"command":"layout.resize","args":[]}}}"#,
            r#"{"global":{"f6":{"command":"layout.resize","args":null}}}"#,
            r#"{"global":{"f6":{"command":"nonsense"}}}"#,
            r#"{"global":{"f6":{"command":3}}}"#,
            r#"{"global":{"f6":{"args":{}}}}"#,
            r#"{"global":{"f6":{"command":"app.palette","extra":true}}}"#,
            r#"{"global":{"f6":3}}"#,
        ] {
            let keymap = Keymap::parse(text);
            assert!(!keymap.problems.is_empty(), "{text}");
            assert!(keymap.lookup("global", "f6").is_none(), "{text}");
        }
    }

    #[test]
    fn a_terminal_action_means_something_in_terminal_and_nothing_globally() {
        let keymap = Keymap::parse(r#"{"global":{"f7":"terminal"},"terminal":{"f7":"terminal"}}"#);
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        assert!(keymap.lookup("global", "f7").is_none());
        let binding = keymap.lookup("terminal", "f7").expect("bound in the terminal");
        assert_eq!(binding.action, Action::Terminal);
        assert!(binding.ready);
    }

    #[test]
    fn sent_text_and_colon_payloads_stay_literal() {
        let keymap = Keymap::parse(r#"{"terminal":{"ctrl-a":"send:hello:world"},"global":{"f8":"space.new:{work}"}}"#);
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        assert_eq!(
            keymap.lookup("terminal", "ctrl-a").map(|b| b.action.clone()),
            Some(Action::Send("hello:world".into()))
        );
        assert_eq!(
            keymap.lookup("global", "f8").map(|b| b.action.clone()),
            Some(Action::Command { name: "space.new".into(), args: json!({ "name": "{work}" }) })
        );
    }

    #[test]
    fn only_byte_identical_shipped_keys_are_upgraded() {
        let dir = temp_dir("migrate");
        let path = dir.join("keys.json");
        for (defaults, originals) in [
            (include_str!("../defaults/keys.json"), SHIPPED_KEYS),
            (include_str!("../defaults/keys.macos.json"), SHIPPED_MACOS_KEYS),
        ] {
            for original in originals {
                std::fs::write(&path, original).expect("write the original");
                assert_eq!(load_text(&path, defaults, originals).expect("load"), defaults);
                assert_eq!(std::fs::read_to_string(&path).expect("read"), defaults);

                // Even a whitespace-only edit is personal, not an untouched original.
                for edited in [format!("{original}\n"), original.replace("app.help", "app.palette")] {
                    std::fs::write(&path, &edited).expect("write the edit");
                    assert_eq!(load_text(&path, defaults, originals).expect("load"), edited);
                    assert_eq!(std::fs::read_to_string(&path).expect("read"), edited);
                }
            }
            // Already the defaults, and missing altogether.
            std::fs::write(&path, defaults).expect("write the defaults");
            assert_eq!(load_text(&path, defaults, originals).expect("load"), defaults);
            std::fs::remove_file(&path).expect("remove");
            assert_eq!(load_text(&path, defaults, originals).expect("load"), defaults);
            assert_eq!(std::fs::read_to_string(&path).expect("read"), defaults);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_installs_the_defaults_and_leaves_edits_alone() {
        let dir = temp_dir("load");
        let path = dir.join("keys.json");
        // Missing: written from the defaults, and parsed without a problem.
        let (keymap, revision) = load(&dir);
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        assert_eq!(std::fs::read_to_string(&path).expect("keys.json"), DEFAULTS);
        assert!(!revision.is_empty() && revision != "none");
        assert_eq!(revision, super::revision(&dir));

        // An untouched shipped original is replaced by the defaults.
        for original in shipped() {
            std::fs::write(&path, original).expect("write the original");
            let (keymap, _) = load(&dir);
            assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
            assert_eq!(std::fs::read_to_string(&path).expect("keys.json"), DEFAULTS);
        }

        // A person's edit stays, verbatim.
        let edited = format!("{DEFAULTS}\n");
        std::fs::write(&path, &edited).expect("write the edit");
        let (keymap, revision) = load(&dir);
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        assert_eq!(std::fs::read_to_string(&path).expect("keys.json"), edited);
        assert_eq!(revision, super::revision(&dir));

        // So does a changed action.
        let changed = DEFAULTS.replace("app.palette", "tab.overview");
        assert_ne!(changed, DEFAULTS, "the defaults bind the palette");
        std::fs::write(&path, &changed).expect("write the change");
        let _ = load(&dir);
        assert_eq!(std::fs::read_to_string(&path).expect("keys.json"), changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_without_a_directory_does_not_panic() {
        let dir = temp_dir("missing").join("not-there");
        let (keymap, revision) = load(&dir);
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);
        assert_eq!(keymap.bindings, Keymap::defaults().bindings);
        assert_eq!(revision, "none");
    }

    #[test]
    fn the_revision_notices_an_edit() {
        let dir = temp_dir("revision");
        assert_eq!(revision(&dir), "none", "no keys.json yet");
        let _ = load(&dir);
        let before = revision(&dir);
        assert!(before.starts_with(&format!("{:x}-", DEFAULTS.len())), "{before}");
        assert_eq!(before, revision(&dir), "unchanged");

        std::fs::write(dir.join("keys.json"), format!("{DEFAULTS} ")).expect("edit");
        assert_ne!(revision(&dir), before);
        // Two files of the same length still differ: the hash is in there.
        std::fs::write(dir.join("keys.json"), DEFAULTS.replace('a', "b")).expect("edit");
        assert_ne!(revision(&dir), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_keeps_the_old_file_and_restores_the_defaults() {
        let dir = temp_dir("reset");
        let path = dir.join("keys.json");
        let old = dir.join("keys.json.old");
        std::fs::write(&path, r#"{"global":{"f2":"app.palette"}}"#).expect("write");
        std::fs::write(&old, "an older aside").expect("write");

        reset(&dir).expect("reset");
        assert_eq!(std::fs::read_to_string(&path).expect("keys.json"), DEFAULTS);
        assert_eq!(std::fs::read_to_string(&old).expect("keys.json.old"), r#"{"global":{"f2":"app.palette"}}"#);
        let (keymap, _) = load(&dir);
        assert!(keymap.problems.is_empty(), "{:?}", keymap.problems);

        // It works when there is nothing to set aside, and reports I/O trouble.
        std::fs::remove_file(&path).expect("remove");
        reset(&dir).expect("reset with no file");
        assert_eq!(std::fs::read_to_string(&path).expect("keys.json"), DEFAULTS);
        assert!(reset(&dir.join("not-there")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
