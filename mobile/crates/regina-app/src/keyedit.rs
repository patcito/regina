//! The desktop's shortcut editor: keys.json as rows a person can change.
//!
//! Everything here works on the file's own table (`section -> chord -> action`,
//! the 0.1.27 format, string or object actions, `send:` bytes) so an edit
//! touches only the entry it is about. What the editor does not understand
//! (a mod's command, `send:` text, `terminal`, another section, an entry that
//! does not parse) is kept as it is and listed read-only as `custom`.
//!
//! A row is one command with one argument (`pane.go:left`); its keys are the
//! file's entries that run it. An entry is named `section|key` with the key as
//! the file wrote it, so a hand edit and an editor edit see the same thing.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::commands::{self, COMMANDS};
use crate::keymap::{self, Action, Chord};

/// keys.json as written: sections of chords of actions.
pub type Table = BTreeMap<String, BTreeMap<String, Value>>;

/// The sections the app runs commands from.
const EDITABLE: &[&str] = &["global", "terminal"];

/// The groups of the editor, in the order they are listed.
const GROUPS: &[&str] = &["App", "Window", "Space", "Tab", "Pane", "Float", "Layout", "Terminal", "Search", "Agent", "Mod", "Custom"];

/// The values a command that needs a direction is listed with when nothing binds it yet.
fn argument_rows(name: &str) -> &'static [&'static str] {
    match name {
        "pane.split" => &["right", "down"],
        "pane.go" => &["left", "right", "up", "down"],
        "pane.swap" | "pane.resize" => &["left", "right", "up", "down"],
        _ => &[],
    }
}

/// Read keys.json's text as a table; an error says why the file cannot be edited
/// (the editor never rewrites a file it cannot read back whole).
pub fn parse_table(text: &str) -> Result<Table, String> {
    serde_json::from_str::<Table>(text)
        .map_err(|e| format!("keys.json is not in the shape the editor can change ({e}): fix it by hand or use Reset Shortcuts"))
}

/// The shipped keys as a table.
pub fn defaults_table() -> Table {
    serde_json::from_str(keymap::DEFAULTS).unwrap_or_default()
}

/// The file's text for a table: two-space JSON, a final newline.
pub fn render(table: &Table) -> String {
    let mut text = serde_json::to_string_pretty(table).unwrap_or_else(|_| "{}".into());
    text.push('\n');
    text
}

/// Write keys.json whole or not at all: a temporary file beside it, then a rename.
pub fn save(dir: &Path, table: &Table) -> Result<(), String> {
    let path = dir.join("keys.json");
    let tmp = dir.join(format!("keys.json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, render(table)).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// keys.json in `dir` as a table (installing the defaults when it is missing, as the app does).
pub fn load_table(dir: &Path) -> Result<Table, String> {
    let text = keymap::load_text(&dir.join("keys.json"), keymap::DEFAULTS, keymap::shipped())?;
    parse_table(&text)
}

/// A command's row id for the arguments an entry gave it: `pane.go:left`,
/// `tab.select:3`, `layout.resize:{"id":"sidebar","px":240}` when no one-word form says it.
pub fn row_id(name: &str, args: &Value) -> String {
    let empty = match args {
        Value::Null => true,
        Value::Object(m) => m.is_empty(),
        _ => false,
    };
    if empty {
        return name.to_string();
    }
    if let (Some(c), Value::Object(m)) = (commands::find(name), args) {
        if m.len() == 1 {
            let word = match m.values().next() {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            if !word.is_empty() && commands::shorthand(c, &word) == *args {
                return format!("{name}:{word}");
            }
        }
    }
    format!("{name}:{args}")
}

/// The file's action for a row id (the shorthand string, or the object form).
pub fn action_value(row: &str) -> Value {
    match row.split_once(':') {
        None => json!(row),
        Some((name, rest)) if rest.starts_with('{') => match serde_json::from_str::<Value>(rest) {
            Ok(args) => json!({ "command": name, "args": args }),
            Err(_) => json!(row),
        },
        Some(_) => json!(row),
    }
}

/// One entry of the file, as the editor sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub section: String,
    /// The key as the file wrote it.
    pub key: String,
    /// Canonical chord, empty when the key does not parse.
    pub chord: String,
    pub display: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// Runs a command of the table: the row it belongs to.
    Command(String),
    /// Anything else, kept and shown read-only: what to call it.
    Custom(String),
}

impl Entry {
    pub fn id(&self) -> String {
        format!("{}|{}", self.section, self.key)
    }
}

/// `Send Esc b`: a `send:` text with its control characters written out.
fn visible(t: &str) -> String {
    t.chars()
        .map(|c| match c {
            '\u{1b}' => "Esc ".to_string(),
            c if (c as u32) < 0x20 => format!("Ctrl+{} ", (c as u8 + 0x40) as char),
            c => c.to_string(),
        })
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn entries(table: &Table) -> Vec<Entry> {
    let mut out = Vec::new();
    for (section, keys) in table {
        for (key, raw) in keys {
            let parsed = Chord::parse(key);
            let (chord, display) = match &parsed {
                Ok(c) => (c.canonical(), c.display_platform()),
                Err(_) => (String::new(), key.clone()),
            };
            let kind = if parsed.is_err() {
                Kind::Custom(format!("Not a key: {key}"))
            } else if chord == keymap::ESCAPE_HATCH {
                Kind::Custom("Reserved: resets Regina".into())
            } else {
                match keymap::action_of_value(raw) {
                    Ok(Action::Command { name, args }) if EDITABLE.contains(&section.as_str()) => Kind::Command(row_id(&name, &args)),
                    Ok(Action::Command { name, .. }) => Kind::Custom(format!("{name} in {section}")),
                    Ok(Action::Send(t)) => Kind::Custom(format!("Send {}", visible(&t))),
                    Ok(Action::Terminal) => Kind::Custom("The program keeps this key".into()),
                    Ok(Action::Module(name)) => Kind::Custom(name),
                    Err(e) => Kind::Custom(format!("Not understood: {e}")),
                }
            };
            out.push(Entry { section: section.clone(), key: key.clone(), chord, display, kind });
        }
    }
    out
}

/// A row of the editor.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub arg: String,
    pub group: &'static str,
    pub title: String,
    pub about: String,
    pub ready: bool,
    pub readonly: bool,
    /// Whether its keys are not the shipped ones.
    pub changed: bool,
    /// Per key: the entry id, how it is shown, the section.
    pub keys: Vec<(String, String, String)>,
}

fn group_of(name: &str) -> &'static str {
    match name {
        "terminal.search" => "Search",
        _ => match name.split('.').next().unwrap_or("") {
            "app" | "overlay" => "App",
            "window" => "Window",
            "space" => "Space",
            "tab" => "Tab",
            "pane" => "Pane",
            "float" => "Float",
            "layout" => "Layout",
            "terminal" => "Terminal",
            "agent" => "Agent",
            "mod" => "Mod",
            _ => "App",
        },
    }
}

fn group_rank(g: &str) -> usize {
    GROUPS.iter().position(|x| *x == g).unwrap_or(GROUPS.len())
}

/// The title a row is shown with, and the line under it.
fn titles(row: &str) -> (String, String) {
    let (name, arg) = row.split_once(':').map_or((row, ""), |(n, a)| (n, a));
    match commands::find(name) {
        Some(c) => {
            let about = if arg.is_empty() { name.to_string() } else { format!("{name} {arg}") };
            (commands::summary(c).to_string(), about)
        }
        None => (row.to_string(), String::new()),
    }
}

fn order_arg(a: &str) -> (u8, u64, String) {
    match a.parse::<u64>() {
        Ok(n) => (0, n, String::new()),
        Err(_) => (1, 0, a.to_string()),
    }
}

fn pairs(list: &[Entry], row: &str) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = list
        .iter()
        .filter(|e| e.kind == Kind::Command(row.to_string()))
        .map(|e| (e.section.clone(), e.chord.clone()))
        .collect();
    v.sort();
    v
}

/// Every row, narrowed by the words of `query` (all of them anywhere in the row).
pub fn rows(table: &Table, query: &str) -> Vec<Row> {
    let list = entries(table);
    let shipped = entries(&defaults_table());
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut out: Vec<Row> = Vec::new();
    for c in COMMANDS.iter() {
        let mut ids: Vec<String> = list
            .iter()
            .filter_map(|e| match &e.kind {
                Kind::Command(r) if r.split_once(':').map_or(r.as_str(), |(n, _)| n) == c.name => Some(r.clone()),
                _ => None,
            })
            .collect();
        for v in argument_rows(c.name) {
            ids.push(format!("{}:{v}", c.name));
        }
        let needs = c.args.iter().any(|a| a.required);
        if !needs && !ids.iter().any(|i| i.contains(':')) {
            ids.push(c.name.to_string());
        }
        ids.sort_by_key(|r| order_arg(r.split_once(':').map_or("", |(_, a)| a)));
        ids.dedup();
        for id in ids {
            let (title, about) = titles(&id);
            let keys: Vec<(String, String, String)> = list
                .iter()
                .filter(|e| e.kind == Kind::Command(id.clone()))
                .map(|e| (e.id(), e.display.clone(), e.section.clone()))
                .collect();
            let (name, arg) = id.split_once(':').map_or((id.as_str(), ""), |(n, a)| (n, a));
            out.push(Row {
                id: id.clone(),
                name: name.to_string(),
                arg: arg.to_string(),
                group: group_of(c.name),
                title,
                about,
                ready: commands::ready(c.name),
                readonly: false,
                changed: pairs(&list, &id) != pairs(&shipped, &id),
                keys,
            });
        }
    }
    // Stable by group; commands stay in the table's order inside one.
    out.sort_by_key(|r| group_rank(r.group));
    for e in list.iter().filter(|e| matches!(e.kind, Kind::Custom(_))) {
        let Kind::Custom(label) = &e.kind else { continue };
        out.push(Row {
            id: format!("custom:{}", e.id()),
            name: String::new(),
            arg: String::new(),
            group: "Custom",
            title: label.clone(),
            about: format!("{} in {}", e.key, e.section),
            ready: true,
            readonly: true,
            changed: false,
            keys: vec![(e.id(), e.display.clone(), e.section.clone())],
        });
    }
    out.retain(|r| {
        let hay = format!("{} {} {} {} {}", r.title, r.about, r.name, r.group, r.keys.iter().map(|k| k.1.as_str()).collect::<Vec<_>>().join(" ")).to_lowercase();
        words.iter().all(|w| hay.contains(w.as_str()))
    });
    out
}

/// What a chord would run, for a conflict message.
fn label_of(e: &Entry) -> String {
    match &e.kind {
        Kind::Command(r) => {
            let (title, about) = titles(r);
            format!("{title} ({about})")
        }
        Kind::Custom(l) => l.clone(),
    }
}

/// Whether the chord would stop a very common terminal key reaching the program.
pub fn shadow(chord: &str) -> Option<String> {
    let c = Chord::parse(chord).ok()?;
    let shown = c.display_platform();
    let plain = !c.ctrl && !c.alt && !c.cmd;
    let key = c.key.as_str();
    let letter = key.chars().count() == 1 && key.chars().all(|ch| ch.is_alphanumeric());
    if c.ctrl && !c.alt && !c.shift && !c.cmd && matches!(key, "a" | "e" | "w" | "u" | "k" | "c" | "d" | "l" | "r" | "z" | "b" | "f" | "n" | "p" | "h" | "x" | "y" | "t" | "o") {
        return Some(format!("{shown} is a key shells and editors use all the time: it would no longer reach the terminal."));
    }
    if plain && !c.shift && (letter || matches!(key, "space" | "enter" | "tab" | "backspace" | "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" | "delete" | "escape")) {
        return Some(format!("{shown} is typed into the terminal as it is: bound here it would stop working there."));
    }
    if plain && c.shift && letter {
        return Some(format!("{shown} types a capital letter: bound here it would stop working in the terminal."));
    }
    None
}

/// The result of asking whether a chord may be bound.
#[derive(Debug, PartialEq)]
pub struct Check {
    /// The entries already holding the chord (not the row's own), with what they do.
    pub conflicts: Vec<(String, String)>,
    pub risky: Option<String>,
    /// The row already has this chord.
    pub same: bool,
}

fn held<'a>(list: &'a [Entry], chord: &str, keep: &str) -> Vec<&'a Entry> {
    list.iter()
        .filter(|e| EDITABLE.contains(&e.section.as_str()) && !e.chord.is_empty() && e.id() != keep && keymap::same_key(&e.chord, chord))
        .filter(|e| !matches!(&e.kind, Kind::Custom(l) if l == "The program keeps this key"))
        .collect()
}

/// Whether `chord` may go on `row` (replacing entry `replacing`, or a new one when empty).
pub fn check(table: &Table, row: &str, chord: &str, replacing: &str) -> Result<Check, String> {
    let chord = Chord::parse(chord)?.canonical();
    let list = entries(table);
    let mine = Kind::Command(row.to_string());
    let others = held(&list, &chord, replacing);
    let same = others.iter().any(|e| e.kind == mine);
    let conflicts = others.iter().filter(|e| e.kind != mine).map(|e| (e.id(), label_of(e))).collect();
    Ok(Check { conflicts, risky: shadow(&chord), same })
}

/// What a person's request came to.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done(Table, Vec<String>),
    /// Needs a yes: the code (`conflict` or `risky`) and the sentence to ask with.
    Ask(&'static str, String),
}

/// Bind `chord` to `row`: in place of entry `replacing` (empty: as a new key). `replace` says yes
/// to taking the chord from what holds it, `risk` yes to shadowing a terminal key.
pub fn bind(table: &Table, row: &str, replacing: &str, chord: &str, replace: bool, risk: bool) -> Result<Outcome, String> {
    let parsed = Chord::parse(chord)?;
    let chord = parsed.canonical();
    if chord == keymap::ESCAPE_HATCH {
        return Err(format!("{} is reserved: it always resets Regina", parsed.display_platform()));
    }
    let name = row.split_once(':').map_or(row, |(n, _)| n);
    if commands::find(name).is_none() {
        return Err(format!("{row} is not a command"));
    }
    let list = entries(table);
    let check = check(table, row, &chord, replacing)?;
    if check.same && replacing.is_empty() {
        return Ok(Outcome::Done(table.clone(), vec![]));
    }
    if !check.conflicts.is_empty() && !replace {
        let what: Vec<String> = check.conflicts.iter().map(|c| c.1.clone()).collect();
        return Ok(Outcome::Ask("conflict", format!("{} is already {}", parsed.display_platform(), what.join(" and "))));
    }
    if let (Some(why), false) = (&check.risky, risk) {
        return Ok(Outcome::Ask("risky", why.clone()));
    }
    let mut next = table.clone();
    let mut notes = Vec::new();
    // The section a new key goes to: where the row's keys already are.
    let mine = Kind::Command(row.to_string());
    let own: Vec<&Entry> = list.iter().filter(|e| e.kind == mine).collect();
    let section = match list.iter().find(|e| e.id() == replacing) {
        Some(e) => e.section.clone(),
        None if !own.is_empty() && own.iter().all(|e| e.section == "terminal") => "terminal".into(),
        None => "global".into(),
    };
    if let Some(e) = list.iter().find(|e| e.id() == replacing) {
        remove(&mut next, &e.section, &e.key);
    }
    for (id, label) in &check.conflicts {
        if let Some((s, k)) = id.split_once('|') {
            remove(&mut next, s, k);
            notes.push(label.clone());
        }
    }
    next.entry(section).or_default().insert(chord, action_value(row));
    Ok(Outcome::Done(next, notes))
}

fn remove(table: &mut Table, section: &str, key: &str) {
    if let Some(keys) = table.get_mut(section) {
        keys.remove(key);
    }
}

/// Take one entry away (Unbind).
pub fn unbind(table: &Table, entry: &str) -> Result<Table, String> {
    let (section, key) = entry.split_once('|').ok_or("that is not a key of keys.json")?;
    if !table.get(section).is_some_and(|k| k.contains_key(key)) {
        return Err("that key is not in keys.json any more".into());
    }
    let mut next = table.clone();
    remove(&mut next, section, key);
    Ok(next)
}

/// A row back to the shipped keys: its own keys replaced by the shipped ones, which take their
/// chords from anything else that holds them (the names come back).
pub fn reset_row(table: &Table, row: &str) -> (Table, Vec<String>) {
    let mut next = table.clone();
    let mine = Kind::Command(row.to_string());
    for e in entries(table).iter().filter(|e| e.kind == mine) {
        remove(&mut next, &e.section, &e.key);
    }
    let mut notes = Vec::new();
    let shipped = defaults_table();
    for e in entries(&shipped).iter().filter(|e| e.kind == mine) {
        for other in held(&entries(&next), &e.chord, "").into_iter().cloned().collect::<Vec<_>>() {
            remove(&mut next, &other.section, &other.key);
            notes.push(label_of(&other));
        }
        if let Some(raw) = shipped.get(&e.section).and_then(|k| k.get(&e.key)) {
            next.entry(e.section.clone()).or_default().insert(e.key.clone(), raw.clone());
        }
    }
    (next, notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Table {
        parse_table(text).expect("a table")
    }

    fn done(o: Outcome) -> (Table, Vec<String>) {
        match o {
            Outcome::Done(t, n) => (t, n),
            other => panic!("wanted done, got {other:?}"),
        }
    }

    fn row<'a>(rows: &'a [Row], id: &str) -> &'a Row {
        rows.iter().find(|r| r.id == id).unwrap_or_else(|| panic!("no row {id}"))
    }

    #[test]
    fn rows_come_from_the_command_table_with_the_current_keys() {
        let t = defaults_table();
        let all = rows(&t, "");
        assert!(row(&all, "app.palette").keys.iter().any(|k| k.1 == "Ctrl+Shift+P"));
        assert!(row(&all, "tab.select:3").keys.iter().any(|k| k.1 == "Ctrl+3"));
        assert!(row(&all, "pane.split:right").keys.iter().any(|k| k.1 == "Ctrl+Shift+O"));
        // Every command is listed once at least, grouped.
        for c in COMMANDS.iter().filter(|c| c.args.is_empty()) {
            assert!(all.iter().any(|r| r.name == c.name), "{}", c.name);
        }
        assert_eq!(row(&all, "terminal.search").group, "Search");
        assert_eq!(row(&all, "float.hide").group, "Float");
        assert!(all.iter().any(|r| r.group == "Agent") && all.iter().any(|r| r.group == "Layout"));
        // The shipped keys are not "changed".
        assert!(all.iter().all(|r| !r.changed));
        // Search narrows by title, command and key.
        assert!(rows(&t, "palette").iter().any(|r| r.id == "app.palette"));
        assert!(rows(&t, "ctrl+shift+p").iter().any(|r| r.id == "app.palette"));
        assert!(rows(&t, "zzzzzz").is_empty());
    }

    #[test]
    fn what_the_editor_does_not_know_is_listed_read_only_and_kept() {
        let text = r#"{"global":{"ctrl-j":"app.palette","alt-x":"editor.save","ctrl-q":"terminal","f5":{"command":"layout.resize","args":{"id":"sidebar","px":240}},"bogus--":"app.palette"},
                       "terminal":{"ctrl-left":"send:\u001bb"},"mod:editor":{"ctrl-s":"editor.save"}}"#;
        let t = table(text);
        let all = rows(&t, "");
        let custom: Vec<&Row> = all.iter().filter(|r| r.readonly).collect();
        assert!(custom.iter().any(|r| r.title == "Send Esc b"));
        assert!(custom.iter().any(|r| r.title == "editor.save"));
        assert!(custom.iter().any(|r| r.title.starts_with("The program keeps")));
        assert!(row(&all, r#"layout.resize:{"id":"sidebar","px":240}"#).keys.iter().any(|k| k.1 == "F5"));
        // Editing something else leaves all of them as they were.
        let (next, _) = done(bind(&t, "app.palette", "global|ctrl-j", "ctrl-shift-k", false, false).unwrap());
        assert_eq!(next["global"]["alt-x"], json!("editor.save"));
        assert_eq!(next["terminal"]["ctrl-left"], json!("send:\u{1b}b"));
        assert_eq!(next["mod:editor"]["ctrl-s"], json!("editor.save"));
        assert_eq!(next["global"]["f5"], t["global"]["f5"]);
        assert!(!next["global"].contains_key("ctrl-j") && next["global"]["ctrl-shift-k"] == json!("app.palette"));
    }

    #[test]
    fn a_new_chord_replaces_the_old_one_and_the_file_reads_back_the_same() {
        let t = defaults_table();
        let (next, notes) = done(bind(&t, "app.palette", "global|ctrl-shift-p", "ctrl-alt-j", false, false).unwrap());
        assert!(notes.is_empty());
        assert!(!next["global"].contains_key("ctrl-shift-p"));
        assert_eq!(next["global"]["ctrl-alt-j"], json!("app.palette"));
        // Written and read back through the real keymap: the live app sees it.
        let again = table(&render(&next));
        assert_eq!(again, next);
        let map = keymap::Keymap::parse(&render(&next));
        assert!(map.problems.is_empty(), "{:?}", map.problems);
        assert!(map.lookup("global", "ctrl-alt-j").is_some() && map.lookup("global", "ctrl-shift-p").is_none());
        // An argument row writes the shorthand the old app used.
        let (n2, _) = done(bind(&t, "tab.select:3", "", "alt-shift-3", false, false).unwrap());
        assert_eq!(n2["global"]["alt-shift-3"], json!("tab.select:3"));
        let (n3, _) = done(bind(&t, "pane.split:down", "", "ctrl-alt-d", false, false).unwrap());
        assert_eq!(n3["global"]["ctrl-alt-d"], json!("pane.split:down"));
        let args = json!({"id": "sidebar", "px": 240});
        let id = row_id("layout.resize", &args);
        assert_eq!(action_value(&id), json!({"command": "layout.resize", "args": args}));
        assert_eq!(row_id("tab.select", &json!({"index": 3})), "tab.select:3");
        assert_eq!(row_id("app.palette", &Value::Null), "app.palette");
    }

    #[test]
    fn a_chord_that_is_taken_asks_before_it_is_stolen() {
        let t = defaults_table();
        // Ctrl+Shift+N is a space.new: the palette may not take it unasked.
        let Outcome::Ask(code, why) = bind(&t, "app.palette", "", "ctrl-shift-n", false, false).unwrap() else { panic!("asked") };
        assert_eq!(code, "conflict");
        assert!(why.starts_with("Ctrl+Shift+N is already") && why.contains("space.new"), "{why}");
        let (next, notes) = done(bind(&t, "app.palette", "", "ctrl-shift-n", true, false).unwrap());
        assert_eq!(next["global"]["ctrl-shift-n"], json!("app.palette"));
        assert_eq!(notes.len(), 1);
        // A shifted symbol spelled the other way is the same key.
        let c = check(&t, "app.palette", "ctrl-shift-?", "").unwrap();
        assert!(c.conflicts.iter().any(|x| x.1.contains("app.help")));
        // Its own chord again is not a conflict with itself.
        let c = check(&t, "app.palette", "ctrl-shift-p", "").unwrap();
        assert!(c.same && c.conflicts.is_empty());
        let c = check(&t, "app.palette", "ctrl-shift-p", "global|ctrl-shift-p").unwrap();
        assert!(c.conflicts.is_empty());
        // A key a terminal binding holds is held too.
        let c = check(&t, "app.palette", "ctrl-left", "").unwrap();
        assert!(c.conflicts.iter().any(|x| x.1.starts_with("Send Esc b")), "{c:?}");
    }

    #[test]
    fn common_terminal_keys_ask_for_confirmation() {
        for chord in ["ctrl-a", "ctrl-e", "ctrl-w", "ctrl-u", "ctrl-k", "ctrl-c", "ctrl-d", "ctrl-l", "ctrl-r", "space", "a", "7", "left", "up", "shift-q", "enter", "tab"] {
            assert!(shadow(chord).is_some(), "{chord}");
        }
        for chord in ["ctrl-shift-k", "alt-left", "f5", "ctrl-alt-a", "alt-k", "ctrl-shift-a", "ctrl-pageup", "ctrl-1"] {
            assert!(shadow(chord).is_none(), "{chord}");
        }
        let t = defaults_table();
        let Outcome::Ask(code, why) = bind(&t, "app.palette", "", "ctrl-r", false, false).unwrap() else { panic!("asked") };
        assert_eq!(code, "risky");
        assert!(why.contains("Ctrl+R"), "{why}");
        let (next, _) = done(bind(&t, "app.palette", "", "ctrl-r", false, true).unwrap());
        assert_eq!(next["global"]["ctrl-r"], json!("app.palette"));
    }

    #[test]
    fn unbind_and_reset_a_row() {
        let t = defaults_table();
        let next = unbind(&t, "global|ctrl-shift-p").unwrap();
        assert!(!next["global"].contains_key("ctrl-shift-p"));
        assert!(rows(&next, "").iter().find(|r| r.id == "app.palette").is_some_and(|r| r.keys.is_empty() && r.changed));
        assert!(unbind(&next, "global|ctrl-shift-p").is_err());
        // Reset puts the shipped key back and takes it from whatever holds it now.
        let (moved, _) = done(bind(&next, "app.help", "", "ctrl-shift-p", true, false).unwrap());
        let (back, notes) = reset_row(&moved, "app.palette");
        assert_eq!(back["global"]["ctrl-shift-p"], json!("app.palette"));
        assert_eq!(notes.len(), 1);
        assert!(rows(&back, "").iter().find(|r| r.id == "app.palette").is_some_and(|r| !r.changed));
        // The reserved chord cannot be bound.
        assert!(bind(&t, "app.palette", "", keymap::ESCAPE_HATCH, true, true).is_err());
    }

    #[test]
    fn the_file_is_written_whole_and_the_old_one_is_never_half_replaced() {
        let dir = std::env::temp_dir().join(format!("regina-keyedit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = load_table(&dir).unwrap();
        assert!(dir.join("keys.json").exists(), "the defaults are installed on first read");
        let (next, _) = done(bind(&first, "app.palette", "global|ctrl-shift-p", "ctrl-alt-j", false, false).unwrap());
        save(&dir, &next).unwrap();
        assert_eq!(load_table(&dir).unwrap(), next);
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains("tmp")).collect();
        assert!(leftovers.is_empty(), "no temporary file is left");
        // A file the editor cannot read back is refused, never overwritten.
        std::fs::write(dir.join("keys.json"), "{ not json").unwrap();
        assert!(load_table(&dir).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("keys.json")).unwrap(), "{ not json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chords_are_shown_in_the_platforms_words() {
        let c = Chord::parse("ctrl-alt-shift-k").unwrap();
        assert_eq!(c.display_platform(), "Ctrl+Alt+Shift+K");
        if cfg!(target_os = "linux") {
            assert_eq!(Chord::parse("cmd-j").unwrap().display_platform(), "Super+J");
        }
        assert_eq!(Chord::parse("f5").unwrap().display_platform(), "F5");
        assert_eq!(Chord::parse("alt-left").unwrap().display_platform(), "Alt+Left");
        assert_eq!(Chord::parse("Control-Option-X").unwrap().canonical(), "ctrl-alt-x");
    }
}
