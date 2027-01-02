//! The desktop's files, the old app's two: `keys.json` (the keymap) and
//! `settings.json`, in the app's folder (`$REGINA_APP_HOME`, else
//! `~/.config/regina-app`: an earlier install's files keep working). The logic
//! is regina-app's (`keymap`, `commands`, `settings_file`); this module answers
//! the view's sources from it.
//!
//! - `keysRev(now)`: the keys file's revision and what is wrong with it. The
//!   view asks every tick, so a hand edit is noticed within a second.
//! - `keymap(rev)`: every binding, with the chords a shifted symbol arrives as
//!   (the event for Ctrl+? is `ctrl-shift-?`) added, so the view looks a key up
//!   by an exact match.
//! - `commandList(rev, query)`: the palette's rows.
//! - `settingsFile(now)` and `settingsSave(..)`: the preferences the Exact app
//!   has, read from and written to the file, everything else in it left alone.
//! - `keysReset()`: the escape hatch, the old keys file set aside.
//! - `soundPlay(kind, file)` and `alertNotify(title, body, token)`: an attention
//!   sound (the built-in one, or the file the settings name) and, on Linux, the
//!   desktop's own notification (Exact has no notification module there). Both
//!   return at once: the work is on a thread. A click on that notification comes
//!   back through `notifyClicks(now)` (the oldest, `TrayIn` with the token as
//!   `arg`) until `notifyClickAck(seq)`.

use exact_runner::{DataError, Value};
use regina_app::attention;
use regina_app::keyedit;
use regina_app::keymap::{self, Action, Binding, Chord};
use regina_app::settings_file::{self, Prefs};
use regina_app::{commands, themes};
use serde_json::Value as Json;

use crate::shapes::{Bind, Cmd, ContractValue, FileSettings, KeysRev, LayoutItem, LayoutView, Reply, Short, Theme, TrayIn};
use crate::{flag, number, text};

pub const SOURCES: &[&str] =
    &["keysRev", "keymap", "keysHelp", "commandList", "settingsFile", "settingsSave", "keysReset", "keyRows", "keyEdit", "soundPlay", "alertNotify", "notifyClicks", "notifyClickAck", "fontFamilies", "windowSave", "themeFiles", "systemAppearance", "layoutView", "layoutList", "layoutDo"];

/// Whether the source reads or writes the files (the bake must not).
pub fn is_source(source: &str) -> bool {
    SOURCES.contains(&source)
}

/// What the bake and a first frame (no clock yet) see: nothing read.
pub fn placeholder(source: &str) -> Option<Value> {
    Some(match source {
        "keysRev" => KeysRev { rev: String::new(), problem: String::new() }.to_value(),
        "keymap" | "keysHelp" | "commandList" | "keyRows" => Value::list(vec![]),
        "keyEdit" => reply(true, ""),
        "systemAppearance" => Value::str(""),
        "fontFamilies" => Value::list(vec![]),
        "windowSave" => reply(true, ""),
        "themeFiles" => Value::list(vec![]),
        "layoutView" => layout_view(&regina_app::layouts::Effective { name: "main".into(), tree: serde_json::from_str(regina_app::layouts::SHIPPED[0].1).expect("valid"), problem: String::new() }),
        "layoutList" => Value::list(vec![]),
        "notifyClicks" => TrayIn { seq: 0.0, action: String::new(), arg: String::new() }.to_value(),
        "settingsFile" => file_settings(&settings_file::Loaded { prefs: Prefs::default(), present: vec![], rev: String::new(), problem: String::new() }, String::new()),
        _ => return None,
    })
}

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

fn install_once(seen: &OnceLock<Mutex<HashSet<PathBuf>>>, dir: &Path, install: impl FnOnce(&Path)) {
    let set = seen.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = set.lock().unwrap_or_else(|e| e.into_inner());
    if guard.insert(dir.to_path_buf()) {
        drop(guard);
        install(dir);
    }
}

fn ensure_themes_installed(dir: &Path) {
    static SEEN: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    install_once(&SEEN, dir, |d| {
        let _ = regina_app::theme_files::install(d);
    });
}

fn ensure_layouts_installed(dir: &Path) {
    static SEEN: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    install_once(&SEEN, dir, |d| {
        let _ = regina_app::layouts::install(d);
    });
}

pub fn answer(source: &str, args: &[Value]) -> Option<Result<Value, DataError>> {
    let dir = settings_file::app_dir();
    Some(Ok(match source {
        "keysRev" => {
            if number(args, 0) == 0.0 {
                return placeholder(source).map(Ok);
            }
            // The file is made (the defaults) or migrated on the first read.
            let (map, rev) = keymap::load(&dir);
            KeysRev { rev, problem: map.problems.join("; ") }.to_value()
        }
        "fontFamilies" => Value::list(regina_app::fonts::choices(&text(args, 1)).into_iter().map(|n| Value::str(n.as_str())).collect()),
        "windowSave" => match crate::window::save(number(args, 0), number(args, 1)) {
            Ok(()) => reply(true, ""),
            Err(e) => reply(false, &e),
        },
        "themeFiles" => {
            if number(args, 0) == 0.0 {
                return placeholder(source).map(Ok);
            }
            ensure_themes_installed(&dir);
            Value::list(
                themes::custom()
                    .into_iter()
                    .map(|t| {
                        let mut swatches = vec![t.fg.clone()];
                        swatches.extend([1, 2, 3, 4, 5, 6].iter().map(|&i| t.palette[i].clone()));
                        Theme { id: t.id.into(), name: t.name.into(), light: t.light, background: t.bg.clone(), foreground: t.fg.clone(), swatches }.to_value()
                    })
                    .collect(),
            )
        }
        "systemAppearance" => {
            if number(args, 0) == 0.0 {
                return placeholder(source).map(Ok);
            }
            Value::str(if crate::appearance::system_dark() { "dark" } else { "light" })
        }
        "layoutView" => {
            if number(args, 0) == 0.0 {
                return placeholder(source).map(Ok);
            }
            ensure_layouts_installed(&dir);
            layout_view(&regina_app::layouts::load(&dir, &regina_app::layouts::active(&dir)))
        }
        "layoutList" => {
            ensure_layouts_installed(&dir);
            let shown = regina_app::layouts::active(&dir);
            Value::list(
                regina_app::layouts::names(&dir)
                    .into_iter()
                    .map(|n| {
                        let note = match (regina_app::layouts::is_shipped(&n), regina_app::layouts::fully_supported(&dir, &n)) {
                            (_, false) => "uses mods this app cannot run".to_string(),
                            (true, _) => "shipped".to_string(),
                            (false, _) => "yours".to_string(),
                        };
                        LayoutItem { active: n == shown, name: n, note }.to_value()
                    })
                    .collect(),
            )
        }
        "layoutDo" => {
            let name = text(args, 0);
            // An argument as JSON (`{"id":"sidebar","px":300}`, a drag's) is the command's whole arguments; any other text its first.
            let arg = text(args, 1);
            let given = match serde_json::from_str::<serde_json::Value>(&arg) {
                Ok(v @ serde_json::Value::Object(_)) => v,
                _ => regina_app::commands::find(&name).map(|c| regina_app::commands::shorthand(c, &arg)).unwrap_or(serde_json::Value::Null),
            };
            // The Agents panel's drag gives its share of the lists: the `agents` weight beside the `spaces` one.
            let given = match given.get("share").and_then(serde_json::Value::as_f64) {
                Some(share) => {
                    let tree = regina_app::layouts::load(&dir, &regina_app::layouts::active(&dir)).tree;
                    serde_json::json!({ "id": given["id"].clone(), "weight": regina_app::layouts::agents_weight_for(&tree, share) })
                }
                None => given,
            };
            match regina_app::layouts::run(&dir, &name, &given) {
                Ok(o) => Reply { ok: true, error: String::new(), code: String::new(), id: o.shown }.to_value(),
                Err(e) => reply(false, &e),
            }
        }
        "keymap" => {
            if text(args, 0).is_empty() {
                return Some(Ok(Value::list(vec![])));
            }
            let (map, _) = keymap::load(&dir);
            Value::list(binds(&map).into_iter().map(|b| b.to_value()).collect())
        }
        "keysHelp" => {
            if text(args, 0).is_empty() {
                return Some(Ok(Value::list(vec![])));
            }
            let (map, _) = keymap::load(&dir);
            Value::list(help(&map, &text(args, 1)).into_iter().map(|c| c.to_value()).collect())
        }
        "commandList" => {
            if text(args, 0).is_empty() {
                return Some(Ok(Value::list(vec![])));
            }
            let (map, _) = keymap::load(&dir);
            Value::list(palette(&map, &text(args, 1)).into_iter().map(|c| c.to_value()).collect())
        }
        "settingsFile" => {
            if number(args, 0) == 0.0 {
                return placeholder(source).map(Ok);
            }
            let loaded = if settings_on() {
                settings_file::load(&dir)
            } else {
                settings_file::Loaded { prefs: Prefs::default(), present: vec![], rev: "none".into(), problem: String::new() }
            };
            file_settings(&loaded, dir.display().to_string())
        }
        "settingsSave" => {
            let prefs = Prefs {
                font_family: text(args, 0),
                font_size: number(args, 1),
                cursor_shape: text(args, 2),
                cursor_blink: flag(args, 3),
                scrollback: number(args, 4),
                echo_prediction: flag(args, 5),
                prediction_underline: flag(args, 6),
                appearance: text(args, 7),
                option_as_alt: flag(args, 8),
                notify: flag(args, 9),
                reconnect: flag(args, 10),
                confirm_close: flag(args, 11),
                theme_id: text(args, 12),
                copy_on_select: flag(args, 13),
                clipboard_write: flag(args, 14),
                pane_scrollbars: flag(args, 15),
                minimum_contrast: number(args, 16),
                padding_x: number(args, 17),
                padding_y: number(args, 18),
                cell_width: number(args, 19),
                scroll_speed: number(args, 20),
                sounds_on: flag(args, 21),
                sound_done: text(args, 22),
                sound_blocked: text(args, 23),
                font_ligatures: flag(args, 24),
                tray: flag(args, 25),
                theme_light: text(args, 26),
                theme_dark: text(args, 27),
            };
            if !settings_on() {
                return Some(Ok(reply(true, "")));
            }
            match settings_file::save(&dir, &prefs) {
                Ok(_) => reply(true, ""),
                Err(e) => reply(false, &e),
            }
        }
        "soundPlay" => {
            let kind = if text(args, 0) == "blocked" { attention::Kind::Blocked } else { attention::Kind::Done };
            attention::play(kind, Some(text(args, 1).as_str()), &dir);
            reply(true, "")
        }
        "alertNotify" => {
            // (title, body, token): the token comes back through notifyClicks when the person clicks it.
            // REGINA_NOTIFY_CLICKED=1 (notify.test.contract): every notification counts as clicked at once.
            if std::env::var_os("REGINA_NOTIFY_CLICKED").is_some() {
                attention::record_click(&text(args, 2));
            } else {
                attention::desktop_notify_clickable(&text(args, 0), &text(args, 1), &text(args, 2));
            }
            reply(true, "")
        }
        "notifyClicks" => {
            if number(args, 0) == 0.0 {
                return placeholder(source).map(Ok);
            }
            let (seq, arg) = attention::clicks_peek().unwrap_or_default();
            TrayIn { seq: seq as f64, action: if arg.is_empty() { String::new() } else { "notified".into() }, arg }.to_value()
        }
        "notifyClickAck" => {
            attention::clicks_ack(number(args, 0).max(0.0) as u64);
            reply(true, "")
        }
        "keyRows" => {
            if text(args, 0).is_empty() {
                return Some(Ok(Value::list(vec![])));
            }
            match keyedit::load_table(&dir) {
                Ok(table) => Value::list(keyedit::rows(&table, &text(args, 1)).into_iter().map(|r| short(&r).to_value()).collect()),
                Err(_) => Value::list(vec![]),
            }
        }
        // keyEdit(op, row, entry, chord, force): op is bind, unbind or reset; force is "replace",
        // "risky" or both (comma between), what the person already said yes to.
        // No edit named (the bake, a first frame): nothing is read or written, and the answer is the placeholder's.
        // Reading the table here wrote the default keys.json and answered "unknown edit".
        "keyEdit" if text(args, 0).is_empty() => return placeholder(source).map(Ok),
        "keyEdit" => key_edit(&dir, &text(args, 0), &text(args, 1), &text(args, 2), &text(args, 3), &text(args, 4)),
        "keysReset" => match keymap::reset(&dir) {
            Ok(()) => reply(true, ""),
            Err(e) => reply(false, &e),
        },
        _ => return None,
    }))
}

/// `REGINA_SETTINGS_FILE=off` leaves settings.json alone: the screens' own test run (every
/// test writes settings, and the file would carry one test's choice into the next).
fn settings_on() -> bool {
    std::env::var("REGINA_SETTINGS_FILE").map_or(true, |v| v != "off")
}

fn reply(ok: bool, error: &str) -> Value {
    Reply { ok, error: error.into(), code: if ok { String::new() } else { "refused".into() }, id: String::new() }.to_value()
}

fn file_settings(l: &settings_file::Loaded, dir: String) -> Value {
    let p = &l.prefs;
    FileSettings {
        rev: l.rev.clone(),
        dir,
        problem: l.problem.clone(),
        present: l.present.iter().map(|f| camel(f)).collect(),
        font_family: p.font_family.clone(),
        font_size: p.font_size,
        cursor_shape: p.cursor_shape.clone(),
        cursor_blink: p.cursor_blink,
        scrollback: p.scrollback,
        echo_prediction: p.echo_prediction,
        prediction_underline: p.prediction_underline,
        appearance: p.appearance.clone(),
        option_as_alt: p.option_as_alt,
        notify: p.notify,
        reconnect: p.reconnect,
        confirm_close: p.confirm_close,
        theme_id: p.theme_id.clone(),
        copy_on_select: p.copy_on_select,
        clipboard_write: p.clipboard_write,
        pane_scrollbars: p.pane_scrollbars,
        minimum_contrast: p.minimum_contrast,
        padding_x: p.padding_x,
        padding_y: p.padding_y,
        cell_width: p.cell_width,
        sounds_on: p.sounds_on,
        sound_done: p.sound_done.clone(),
        sound_blocked: p.sound_blocked.clone(),
        scroll_speed: p.scroll_speed,
        font_ligatures: p.font_ligatures,
        tray: p.tray,
        theme_light: p.theme_light.clone(),
        theme_dark: p.theme_dark.clone(),
    }
    .to_value()
}

/// `font_size` as the view's `fontSize`.
fn camel(snake: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for c in snake.chars() {
        if c == '_' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// The shifted symbol each US-layout key types: the event for Ctrl+? has the
/// key `?` and shift held, whichever way keys.json spells it.
const SHIFTED: &[(&str, &str)] = &[
    ("/", "?"), ("=", "+"), ("-", "_"), (";", ":"), ("'", "\""), (",", "<"), (".", ">"), ("[", "{"), ("]", "}"),
    ("\\", "|"), ("`", "~"), ("1", "!"), ("2", "@"), ("3", "#"), ("4", "$"), ("5", "%"), ("6", "^"), ("7", "&"),
    ("8", "*"), ("9", "("), ("0", ")"),
];

/// The other chord the same key arrives as, when the binding names a symbol.
fn alias(b: &Binding) -> Option<String> {
    let c = Chord::parse(&b.chord).ok()?;
    let other = if c.shift {
        SHIFTED.iter().find(|(base, _)| *base == c.key).map(|(_, s)| Chord { key: (*s).into(), ..c.clone() })?
    } else {
        SHIFTED.iter().find(|(_, s)| *s == c.key).map(|(_, s)| Chord { shift: true, key: (*s).into(), ..c.clone() })?
    };
    Some(other.canonical())
}

fn short(r: &keyedit::Row) -> Short {
    Short {
        id: r.id.clone(),
        name: r.name.clone(),
        arg: r.arg.clone(),
        group: r.group.into(),
        title: r.title.clone(),
        about: r.about.clone(),
        ready: r.ready,
        readonly: r.readonly,
        changed: r.changed,
        keys: r.keys.iter().map(|k| k.1.clone()).collect(),
        ids: r.keys.iter().map(|k| k.0.clone()).collect(),
        sections: r.keys.iter().map(|k| k.2.clone()).collect(),
    }
}

/// One edit of keys.json from the shortcut editor. An answer that needs a yes is a refusal with
/// the code `conflict` or `risky` and the sentence to ask with; a done edit may say, in `error`,
/// what it took a chord from.
fn key_edit(dir: &std::path::Path, op: &str, row: &str, entry: &str, chord: &str, force: &str) -> Value {
    let table = match keyedit::load_table(dir) {
        Ok(t) => t,
        Err(e) => return reply(false, &e),
    };
    let yes = |w: &str| force.split(',').any(|f| f == w);
    let (next, notes) = match op {
        // check: the same answer as bind, written nowhere. A done check names the chord as it is shown.
        "check" => match keyedit::bind(&table, row, entry, chord, yes("replace"), yes("risky")) {
            Ok(keyedit::Outcome::Done(..)) => {
                let shown = regina_app::keymap::Chord::parse(chord).map(|c| c.display_platform()).unwrap_or_default();
                return Reply { ok: true, error: String::new(), code: String::new(), id: shown }.to_value();
            }
            Ok(keyedit::Outcome::Ask(code, why)) => {
                let shown = regina_app::keymap::Chord::parse(chord).map(|c| c.display_platform()).unwrap_or_default();
                return Reply { ok: false, error: why, code: code.into(), id: shown }.to_value();
            }
            Err(e) => return Reply { ok: false, error: e, code: "error".into(), id: String::new() }.to_value(),
        },
        "bind" => match keyedit::bind(&table, row, entry, chord, yes("replace"), yes("risky")) {
            Ok(keyedit::Outcome::Done(t, n)) => (t, n),
            Ok(keyedit::Outcome::Ask(code, why)) => return Reply { ok: false, error: why, code: code.into(), id: String::new() }.to_value(),
            Err(e) => return Reply { ok: false, error: e, code: "error".into(), id: String::new() }.to_value(),
        },
        "unbind" => match keyedit::unbind(&table, entry) {
            Ok(t) => (t, vec![]),
            Err(e) => return reply(false, &e),
        },
        "reset" => keyedit::reset_row(&table, row),
        _ => return reply(false, &format!("unknown edit {op:?}")),
    };
    if next != table {
        if let Err(e) = keyedit::save(dir, &next) {
            return reply(false, &e);
        }
    }
    let note = if notes.is_empty() { String::new() } else { format!("Took the key from {}", notes.join(", ")) };
    Reply { ok: true, error: note, code: String::new(), id: String::new() }.to_value()
}

fn first_arg(args: &Json) -> String {
    match args {
        Json::Object(m) => match m.values().next() {
            Some(Json::String(s)) => s.clone(),
            Some(Json::Null) | None => String::new(),
            Some(v) => v.to_string(),
        },
        _ => String::new(),
    }
}

fn bind(b: &Binding, chord: &str) -> Bind {
    let (kind, command, arg, text, label) = match &b.action {
        Action::Command { name, args } => {
            let label = commands::find(name).map(commands::summary).unwrap_or(name.as_str());
            ("command", name.clone(), first_arg(args), String::new(), label.to_string())
        }
        Action::Send(t) => ("send", String::new(), String::new(), t.clone(), format!("Send {}", visible(t))),
        Action::Terminal => ("terminal", String::new(), String::new(), String::new(), "Keep for the program".into()),
        Action::Module(name) => ("module", name.clone(), String::new(), String::new(), name.clone()),
    };
    Bind {
        section: b.section.clone(),
        chord: chord.into(),
        // The file's key as the shortcut editor writes it (keyedit's `display_platform`: Super, or Win, where
        // macOS says Cmd), for Go to...'s hints; an alias shows the key the file names.
        display: Chord::parse(&b.chord).map(|c| c.display_platform()).unwrap_or_else(|_| b.display.clone()),
        label,
        kind: kind.into(),
        command,
        arg,
        text,
        ready: b.ready,
    }
}

/// Control characters of a `send:` text, written so a row can show them.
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

/// Every binding of the map as the view's rows, then the extra chords.
pub fn binds(map: &keymap::Keymap) -> Vec<Bind> {
    let mut out: Vec<Bind> = map.bindings.iter().map(|b| bind(b, &b.chord)).collect();
    for b in &map.bindings {
        if let Some(a) = alias(b) {
            if !map.bindings.iter().any(|o| o.section == b.section && o.chord == a) {
                out.push(bind(b, &a));
            }
        }
    }
    // The escape hatch is the app's, not the file's: it always works, whatever keys.json says.
    out.push(Bind {
        section: "global".into(),
        chord: keymap::ESCAPE_HATCH.into(),
        display: Chord::parse(keymap::ESCAPE_HATCH).map(|c| c.display_platform()).unwrap_or_default(),
        label: "Set keys.json aside and restore the default keys".into(),
        kind: "command".into(),
        command: "app.reset".into(),
        arg: String::new(),
        text: String::new(),
        ready: true,
    });
    out
}

/// The keys dialog's rows for one section: `global` by command, in the table's order, each with
/// all its keys; `terminal` by key.
pub fn help(map: &keymap::Keymap, section: &str) -> Vec<Cmd> {
    let shown = |b: &&Binding| b.section == section && b.ready;
    let keys_of = |list: &[&Binding]| {
        let mut shown: Vec<String> = Vec::new();
        for b in list {
            if !shown.contains(&b.display) {
                shown.push(b.display.clone());
            }
        }
        shown.join(", ")
    };
    let mut rows = Vec::new();
    if section == "global" {
        for c in commands::COMMANDS {
            let mut args: Vec<String> = Vec::new();
            for b in map.bindings.iter().filter(shown) {
                if let Action::Command { name, args: a } = &b.action {
                    let arg = first_arg(a);
                    if name == c.name && !args.contains(&arg) {
                        args.push(arg);
                    }
                }
            }
            for arg in args {
                let of: Vec<&Binding> = map
                    .bindings
                    .iter()
                    .filter(shown)
                    .filter(|b| matches!(&b.action, Action::Command { name, args } if name == c.name && first_arg(args) == arg))
                    .collect();
                rows.push(Cmd {
                    id: if arg.is_empty() { c.name.into() } else { format!("{}:{arg}", c.name) },
                    name: c.name.into(),
                    title: commands::summary(c).into(),
                    about: if arg.is_empty() { c.name.into() } else { format!("{} {arg}", c.name) },
                    keys: keys_of(&of),
                    arg,
                });
            }
        }
        rows.push(Cmd {
            id: "escape-hatch".into(),
            name: "app.reset".into(),
            title: "Set keys.json aside and restore the default keys".into(),
            about: "Always works, whatever keys.json says".into(),
            keys: Chord::parse(keymap::ESCAPE_HATCH).map(|c| c.display()).unwrap_or_default(),
            arg: String::new(),
        });
    } else {
        for b in map.bindings.iter().filter(shown) {
            let row = bind(b, &b.chord);
            rows.push(Cmd {
                id: b.chord.clone(),
                name: String::new(),
                title: row.label,
                about: String::new(),
                keys: b.display.clone(),
                arg: String::new(),
            });
        }
    }
    rows
}

/// The values a command that needs one argument is offered with in the palette (one row each).
fn argument_rows(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "pane.split" => Some(&["right", "down"]),
        "pane.go" => Some(&["left", "right", "up", "down", "next", "prev"]),
        "pane.swap" | "pane.resize" => Some(&["left", "right", "up", "down"]),
        "terminal.adjust_selection" => Some(&["left", "right", "up", "down", "page_up", "page_down", "home", "end", "line_start", "line_end"]),
        _ => None,
    }
}

/// The palette: the commands the app runs, with their keys, narrowed by the
/// words of `query` (all of them anywhere in the name or text). `app.theme`
/// is one row per theme.
pub fn palette(map: &keymap::Keymap, query: &str) -> Vec<Cmd> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let keys = |name: &str| {
        {
            let mut shown: Vec<String> = Vec::new();
            for b in map.keys_for(name).iter().filter(|b| b.ready) {
                if !shown.contains(&b.display) && shown.len() < 2 {
                    shown.push(b.display.clone());
                }
            }
            shown.join(", ")
        }
    };
    let mut rows = Vec::new();
    for c in commands::COMMANDS.iter().filter(|c| commands::ready(c.name)) {
        if c.name == "app.theme" {
            for t in themes::all() {
                rows.push(Cmd {
                    id: format!("app.theme:{}", t.id),
                    name: c.name.into(),
                    title: format!("app.theme {}", t.name),
                    about: format!("Use the {} theme.", t.name),
                    keys: String::new(),
                    arg: t.id.into(),
                });
            }
        } else if let Some(values) = argument_rows(c.name) {
            // A command that needs a direction is one row per direction, with the keys bound to it.
            for value in values {
                let mut shown: Vec<String> = Vec::new();
                for b in map.keys_for(c.name).into_iter().filter(|b| b.ready) {
                    let Action::Command { args, .. } = &b.action else { continue };
                    if first_arg(args) == *value && !shown.contains(&b.display) && shown.len() < 2 {
                        shown.push(b.display.clone());
                    }
                }
                rows.push(Cmd {
                    id: format!("{}:{value}", c.name),
                    name: c.name.into(),
                    title: format!("{} {value}", c.name),
                    about: commands::summary(c).into(),
                    keys: shown.join(", "),
                    arg: (*value).into(),
                });
            }
        } else if !c.args.iter().any(|a| a.required) {
            rows.push(Cmd {
                id: c.name.into(),
                name: c.name.into(),
                title: c.name.into(),
                about: commands::summary(c).into(),
                keys: keys(c.name),
                arg: String::new(),
            });
        }
    }
    rows.retain(|r| {
        let hay = format!("{} {} {}", r.title, r.about, r.keys).to_lowercase();
        words.iter().all(|w| hay.contains(w.as_str()))
    });
    rows
}

fn layout_view(e: &regina_app::layouts::Effective) -> Value {
    let v = regina_app::layouts::view(e);
    LayoutView {
        name: v.name,
        sidebar_shown: v.sidebar_shown,
        sidebar_px: v.sidebar_px,
        tabs_shown: v.tabs_shown,
        tabs_vertical: v.tabs_vertical,
        tabs_px: v.tabs_px,
        agents_share: v.agents_share,
        theme_light: v.theme_light,
        theme_dark: v.theme_dark,
        font_size: v.font_size,
        unsupported: v.unsupported.join(", "),
        problem: v.problem,
    }
    .to_value()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The app's folder is an environment variable: tests that set it take turns.
    static HOME: Mutex<()> = Mutex::new(());

    fn with_home<T>(tag: &str, f: impl FnOnce(&std::path::Path) -> T) -> T {
        let _turn = HOME.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("regina-desk-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("REGINA_APP_HOME", &dir);
        let out = f(&dir);
        std::env::remove_var("REGINA_APP_HOME");
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    fn ask(source: &str, args: &[Value]) -> Value {
        answer(source, args).expect("a desk source").expect("answers")
    }

    /// Field `i` of a record, in the order the contract's shape declares them.
    fn at(v: &Value, i: usize) -> &Value {
        match v {
            Value::Record(r) => &r[i],
            other => panic!("not a record: {other:?}"),
        }
    }
    // KeysRev: rev, problem. Reply: ok, error, code, id.
    // FileSettings: rev, dir, problem, present, fontFamily, fontSize, cursorShape, cursorBlink, scrollback,
    // echoPrediction, ...

    #[test]
    fn nothing_is_read_before_the_first_tick() {
        with_home("bake", |dir| {
            assert_eq!(at(&ask("keysRev", &[Value::Number(0.0)]), 0).as_str(), Some(""));
            assert_eq!(at(&ask("settingsFile", &[Value::Number(0.0)]), 0).as_str(), Some(""));
            assert!(!dir.join("keys.json").exists(), "the bake writes nothing");
        });
    }

    #[test]
    fn the_shortcut_editor_changes_keys_json_and_follows_a_hand_edit() {
        with_home("editor", |dir| {
            let key = Value::str("x");
            // Nothing is read or written by the bake.
            let Value::List(none) = ask("keyRows", &[Value::str(""), Value::str("")]) else { panic!() };
            assert!(none.is_empty());
            assert_eq!(at(&ask("keyEdit", &[]), 0).as_bool(), Some(true), "the bake's edit does nothing");
            assert!(!dir.join("keys.json").exists());
            // Short: id, name, arg, group, title, about, ready, readonly, changed, keys, ids, sections.
            let Value::List(rows) = ask("keyRows", &[key.clone(), Value::str("palette")]) else { panic!() };
            let r = rows.iter().find(|r| at(r, 0).as_str() == Some("app.palette")).expect("the palette row");
            assert_eq!(at(r, 3).as_str(), Some("App"));
            assert!(dir.join("keys.json").exists(), "the defaults are written on the first read");
            let bind = |row: &str, entry: &str, chord: &str, force: &str| {
                ask("keyEdit", &[Value::str("bind"), Value::str(row), Value::str(entry), Value::str(chord), Value::str(force)])
            };
            // Reply: ok, error, code, id. A taken chord asks, writes nothing, and then replaces.
            let before = std::fs::read_to_string(dir.join("keys.json")).unwrap();
            let asked = bind("app.palette", "", "ctrl-shift-n", "");
            assert_eq!((at(&asked, 0).as_bool(), at(&asked, 2).as_str()), (Some(false), Some("conflict")));
            assert!(at(&asked, 1).as_str().unwrap().starts_with("Ctrl+Shift+N is already"));
            assert_eq!(std::fs::read_to_string(dir.join("keys.json")).unwrap(), before);
            let risky = bind("app.palette", "", "ctrl-r", "");
            assert_eq!(at(&risky, 2).as_str(), Some("risky"));
            assert_eq!(at(&bind("app.palette", "", "ctrl-r", "risky"), 0).as_bool(), Some(true));
            // A check answers like a bind and writes nothing: the chord as shown, or the question.
            let check = |row: &str, entry: &str, chord: &str, force: &str| {
                ask("keyEdit", &[Value::str("check"), Value::str(row), Value::str(entry), Value::str(chord), Value::str(force)])
            };
            let before = std::fs::read_to_string(dir.join("keys.json")).unwrap();
            let c = check("app.palette", "", "ctrl-shift-n", "");
            assert_eq!((at(&c, 2).as_str(), at(&c, 3).as_str()), (Some("conflict"), Some("Ctrl+Shift+N")));
            let c = check("app.palette", "", "ctrl-shift-n", "replace");
            assert_eq!((at(&c, 0).as_bool(), at(&c, 3).as_str()), (Some(true), Some("Ctrl+Shift+N")));
            assert_eq!(at(&check("app.palette", "", "ctrl-alt-shift-escape", ""), 2).as_str(), Some("error"));
            assert_eq!(std::fs::read_to_string(dir.join("keys.json")).unwrap(), before, "a check writes nothing");
            let done = bind("app.palette", "global|ctrl-shift-p", "ctrl-shift-n", "replace");
            assert_eq!(at(&done, 0).as_bool(), Some(true));
            assert!(at(&done, 1).as_str().unwrap().starts_with("Took the key from"));
            // The running keymap reads it: the revision moved, the new chord is bound, the old one is not.
            let (map, _) = keymap::load(dir);
            assert!(map.lookup("global", "ctrl-shift-n").is_some_and(|b| matches!(&b.action, Action::Command { name, .. } if name == "app.palette")));
            assert!(map.lookup("global", "ctrl-shift-p").is_none() && map.problems.is_empty());
            // A hand edit shows up in the editor, and what the editor does not know is kept.
            std::fs::write(dir.join("keys.json"), r#"{"global":{"ctrl-j":"app.palette","alt-x":"editor.save"},"terminal":{"ctrl-left":"send:\u001bb"}}"#).unwrap();
            let Value::List(rows) = ask("keyRows", &[Value::str("y"), Value::str("")]) else { panic!() };
            let palette = rows.iter().find(|r| at(r, 0).as_str() == Some("app.palette")).unwrap();
            assert_eq!(Vec::<String>::from_value(at(palette, 9)).unwrap(), vec!["Ctrl+J"]);
            assert!(rows.iter().any(|r| at(r, 7).as_bool() == Some(true) && at(r, 4).as_str() == Some("editor.save")));
            ask("keyEdit", &[Value::str("bind"), Value::str("app.help"), Value::str(""), Value::str("alt-shift-9"), Value::str("")]);
            let text = std::fs::read_to_string(dir.join("keys.json")).unwrap();
            assert!(text.contains("editor.save") && text.contains("\\u001bb") && text.contains("alt-shift-9"), "{text}");
            // A file that is not JSON is never overwritten by an edit.
            std::fs::write(dir.join("keys.json"), "{ nope").unwrap();
            let refused = bind("app.palette", "", "alt-shift-8", "");
            assert_eq!(at(&refused, 0).as_bool(), Some(false));
            assert_eq!(std::fs::read_to_string(dir.join("keys.json")).unwrap(), "{ nope");
        });
    }

    #[test]
    fn the_keys_file_is_made_read_and_followed() {
        with_home("keys", |dir| {
            let first = at(&ask("keysRev", &[Value::Number(1000.0)]), 0).clone();
            assert_ne!(first.as_str(), Some("none"));
            assert!(dir.join("keys.json").exists(), "the defaults are written on the first read");
            let Value::List(rows) = ask("keymap", std::slice::from_ref(&first)) else { panic!() };
            assert!(rows.len() > 60);
            // A hand edit changes the revision and the table.
            std::fs::write(dir.join("keys.json"), r#"{"global": {"ctrl-j": "app.palette"}}"#).unwrap();
            let second = at(&ask("keysRev", &[Value::Number(2000.0)]), 0).clone();
            assert_ne!(first, second);
            let Value::List(rows) = ask("keymap", std::slice::from_ref(&second)) else { panic!() };
            assert_eq!(rows.len(), 2, "the edit, and the escape hatch the app always keeps");
            // The escape hatch sets the edit aside and restores the defaults.
            assert_eq!(at(&ask("keysReset", &[]), 0).as_bool(), Some(true));
            assert!(dir.join("keys.json.old").exists());
            let Value::List(rows) = ask("keymap", &[Value::str("x")]) else { panic!() };
            assert!(rows.len() > 60);
        });
    }

    #[test]
    fn the_settings_file_is_read_and_written_back_without_losing_its_other_keys() {
        with_home("settings", |dir| {
            std::fs::write(dir.join("settings.json"), r#"{"font_size": 17, "echo_prediction": false, "zoom": 1.5}"#).unwrap();
            let v = ask("settingsFile", &[Value::Number(1000.0)]);
            assert_eq!(at(&v, 5).as_number(), Some(17.0));
            assert_eq!(at(&v, 9).as_bool(), Some(false));
            let Value::List(present) = at(&v, 3) else { panic!() };
            assert_eq!(present.iter().filter_map(Value::as_str).collect::<Vec<_>>(), vec!["fontSize", "echoPrediction"]);
            let args = [
                Value::str("System Mono"), Value::Number(18.0), Value::str("block"), Value::Bool(true), Value::Number(10000.0),
                Value::Bool(false), Value::Bool(false), Value::str("auto"), Value::Bool(true), Value::Bool(true),
                Value::Bool(true), Value::Bool(true), Value::str(regina_app::themes::DEFAULT),
                Value::Bool(true), Value::Bool(true), Value::Bool(true), Value::Number(1.0), Value::Number(4.0),
                Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(true), Value::str(""), Value::str(""),
            ];
            assert_eq!(at(&ask("settingsSave", &args), 0).as_bool(), Some(true));
            let after: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
            assert_eq!(after["font_size"], 18);
            assert_eq!(after["zoom"], 1.5);
            // The screens' own test run turns the file off.
            std::env::set_var("REGINA_SETTINGS_FILE", "off");
            let off = ask("settingsFile", &[Value::Number(1000.0)]);
            std::env::remove_var("REGINA_SETTINGS_FILE");
            assert!(matches!(at(&off, 3), Value::List(p) if p.is_empty()));
        });
    }

    #[test]
    fn camel_names_match_the_views_states() {
        assert_eq!(camel("font_size"), "fontSize");
        assert_eq!(camel("prediction_underline"), "predictionUnderline");
        assert_eq!(camel("notify"), "notify");
    }

    #[test]
    fn a_shifted_symbol_is_found_by_the_chord_the_event_makes() {
        let map = keymap::Keymap::defaults();
        let rows = binds(&map);
        let find = |chord: &str| rows.iter().find(|b| b.section == "global" && b.chord == chord).map(|b| b.command.clone());
        // keys.json: ctrl-? and ctrl-shift-/ and ctrl-shift-? are all app.help; the event is ctrl-shift-?.
        assert_eq!(find("ctrl-shift-?").as_deref(), Some("app.help"));
        assert_eq!(find("ctrl-shift-p").as_deref(), Some("app.palette"));
        // ctrl-+ and ctrl-= zoom in: the event for + is ctrl-shift-+.
        assert_eq!(find("ctrl-shift-+").as_deref(), Some("app.zoom_in"));
        assert_eq!(find("ctrl-=").as_deref(), Some("app.zoom_in"));
        assert_eq!(find("ctrl-0").as_deref(), Some("app.zoom_reset"));
        // Whatever keys.json says, the escape hatch resets it.
        assert_eq!(find("ctrl-alt-shift-escape").as_deref(), Some("app.reset"));
    }

    #[test]
    fn the_keys_dialog_has_a_row_per_command_with_all_its_keys() {
        let map = keymap::Keymap::defaults();
        let global = help(&map, "global");
        let row = |id: &str| global.iter().find(|c| c.id == id);
        assert_eq!(row("app.help").map(|c| c.keys.as_str()), Some("Ctrl+?, Ctrl+Shift+/, Ctrl+Shift+?"));
        assert_eq!(row("app.zoom_in").map(|c| c.keys.as_str()), Some("Ctrl+Plus, Ctrl+="));
        assert!(row("escape-hatch").is_some());
        assert!(row("pane.split:right").is_some_and(|c| c.keys == "Ctrl+Shift+O"), "a split is listed by its direction");
        assert!(row("mod.open:picker").is_none() && row("mod.open").is_none(), "not run yet: not listed");
        let ids: Vec<&str> = global.iter().map(|c| c.id.as_str()).collect();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(ids.len(), unique.len(), "one row each");
        let terminal = help(&map, "terminal");
        let left = terminal.iter().find(|c| c.id == "ctrl-left").unwrap();
        assert_eq!((left.title.as_str(), left.keys.as_str()), ("Send Esc b", "Ctrl+Left"));
        assert!(terminal.iter().any(|c| c.id == "ctrl-v" && c.keys == "Ctrl+V"), "Ctrl+V pastes an image (or is the program's)");
    }

    #[test]
    fn the_palette_lists_what_runs_with_its_keys_and_filters() {
        let map = keymap::Keymap::defaults();
        let all = palette(&map, "");
        let row = |id: &str| all.iter().find(|c| c.id == id);
        assert_eq!(row("app.palette").map(|c| c.keys.as_str()), Some("Ctrl+Shift+P"));
        assert!(row("app.help").is_some_and(|c| c.keys.contains("Ctrl+")));
        assert!(row("pane.split:right").is_some_and(|c| c.keys.contains("Ctrl+Shift+O")) && row("pane.split").is_none(), "one row per direction");
        assert!(row("pane.go:left").is_some() && row("mod.open:picker").is_none() && row("mod.open").is_none(), "a command the app does not run yet is not offered");
        assert!(all.iter().any(|c| c.name == "app.theme" && !c.arg.is_empty()), "one row per theme");
        let q = palette(&map, "PALETTE toggle");
        assert_eq!(q.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["app.palette"]);
        assert!(palette(&map, "zzzz").is_empty());
    }

    #[test]
    fn a_binding_row_says_what_it_does() {
        let map = keymap::Keymap::defaults();
        let rows = binds(&map);
        let left = rows.iter().find(|b| b.section == "terminal" && b.chord == "ctrl-left").unwrap();
        assert_eq!((left.kind.as_str(), left.text.as_str(), left.label.as_str()), ("send", "\u{1b}b", "Send Esc b"));
        let new = rows.iter().find(|b| b.section == "global" && b.chord == "ctrl-shift-t").unwrap();
        assert_eq!((new.kind.as_str(), new.command.as_str(), new.ready), ("command", "tab.new", true));
        let split = rows.iter().find(|b| b.section == "global" && b.chord == "ctrl-shift-o").unwrap();
        assert!(split.ready, "a split runs now");
        let float = rows.iter().find(|b| b.section == "global" && b.chord == "ctrl-shift-k").unwrap();
        assert!(!float.ready);
    }
}
