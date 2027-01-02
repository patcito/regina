//! `settings.json`: the preferences file the desktop app has always kept in its
//! own config folder.
//!
//! The Exact app holds its desktop preferences in the same file, so a file a
//! person hand-edited (or one the old app wrote) keeps working. This module maps
//! the subset of keys the Exact app has and leaves every other key of the file
//! alone: `zoom`, `theme`, `colors`, `sounds`, `telemetry`, `core`,
//! `copy_on_select` and whatever else is in there survive a save byte for byte
//! in meaning, because a save parses the file into a JSON object, edits the keys
//! it owns and writes it back.
//!
//! Values the app cannot use (a font it does not have, a cursor shape, a theme
//! id, the wrong JSON type) count as absent, so the default shows and the file
//! keeps what it said. Numbers are clamped instead: a font size or scrollback
//! out of range is brought to the nearest bound.

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// The config folder the desktop app uses.
///
/// `$REGINA_APP_HOME` wins, then `$XDG_CONFIG_HOME/regina-app`, then
/// `<home>/.config/regina-app` (`$HOME`, or `%USERPROFILE%` on Windows). An
/// environment value that is empty is ignored, as if it were unset.
pub fn app_dir() -> PathBuf {
    app_dir_from(&|name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()))
}

/// [`app_dir`] over a given environment, so the precedence can be tested.
pub fn app_dir_from(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let var = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    if let Some(home) = var("REGINA_APP_HOME") {
        return PathBuf::from(home);
    }
    if let Some(config) = var("XDG_CONFIG_HOME") {
        return PathBuf::from(config).join("regina-app");
    }
    let home = if cfg!(windows) {
        var("USERPROFILE").or_else(|| var("HOME"))
    } else {
        var("HOME").or_else(|| var("USERPROFILE"))
    };
    PathBuf::from(home.unwrap_or_else(|| "/".into())).join(".config").join("regina-app")
}

/// The preferences file in `dir`.
pub fn path(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

/// The Exact app's desktop preferences as the app's own states hold them.
#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    pub font_family: String,
    pub font_size: f64,
    pub cursor_shape: String,
    pub cursor_blink: bool,
    pub scrollback: f64,
    pub echo_prediction: bool,
    pub prediction_underline: bool,
    /// `auto`, `light` or `dark`.
    pub appearance: String,
    pub option_as_alt: bool,
    pub notify: bool,
    pub reconnect: bool,
    pub confirm_close: bool,
    pub theme_id: String,
    /// The theme for the system's light appearance and for its dark one (`theme.light` and `theme.dark` of the old app's pair, "" when the pair is not set): each is used where the appearance is that one, else `theme_id`.
    pub theme_light: String,
    pub theme_dark: String,
    /// A mouse selection is copied to the clipboard when the button is released.
    pub copy_on_select: bool,
    /// A program (OSC 52) may put text on the clipboard.
    pub clipboard_write: bool,
    /// A scroll position thumb at a pane's right edge while the scrollback is not all in view.
    pub pane_scrollbars: bool,
    /// Terminal text is moved to this contrast ratio against its background (1: as the program drew it).
    pub minimum_contrast: f64,
    /// The space between a terminal's edge and its text, in points: the sides, then top and bottom.
    pub padding_x: f64,
    pub padding_y: f64,
    /// The cell is this many times as wide as the font's advance.
    pub cell_width: f64,
    /// Wheel and trackpad scroll multiplier (the old app's `terminal_scroll_speed`).
    pub scroll_speed: f64,
    /// The system tray icon on Linux (`tray`: new here, 0.1.27 had none; on unless turned off).
    pub tray: bool,
    /// Programming ligatures in terminal text (`font_ligatures`; the old app's key, off unless set).
    pub font_ligatures: bool,
    /// Attention sounds on (`sounds.enabled`).
    pub sounds_on: bool,
    /// A sound file for `done` (`sounds.done`): absolute, or relative to the app's config folder; empty is the bundled one.
    pub sound_done: String,
    /// The same for `blocked` (`sounds.blocked`).
    pub sound_blocked: String,
}

impl Default for Prefs {
    fn default() -> Self {
        let terminal = crate::settings::TerminalSettings::default();
        Self {
            font_family: terminal.font_family,
            font_size: terminal.font_size,
            cursor_shape: terminal.cursor_shape,
            cursor_blink: terminal.cursor_blink,
            scrollback: f64::from(terminal.scrollback_lines),
            echo_prediction: terminal.echo_prediction,
            prediction_underline: terminal.prediction_underline,
            appearance: "auto".into(),
            option_as_alt: true,
            notify: true,
            reconnect: true,
            confirm_close: true,
            theme_id: crate::themes::DEFAULT.into(),
            theme_light: String::new(),
            theme_dark: String::new(),
            copy_on_select: true,
            clipboard_write: true,
            pane_scrollbars: true,
            minimum_contrast: 1.0,
            padding_x: 4.0,
            padding_y: 4.0,
            cell_width: 1.0,
            scroll_speed: 1.0,
            tray: true,
            font_ligatures: false,
            sounds_on: true,
            sound_done: String::new(),
            sound_blocked: String::new(),
        }
    }
}

/// settings.json key for each field (the old app's names where it had one), in
/// the order the screens show them.
pub const KEYS: &[(&str, &str)] = &[
    ("font_family", "font"),
    ("font_size", "font_size"),
    ("cursor_shape", "cursor_shape"),
    ("cursor_blink", "cursor_blink"),
    ("scrollback", "scrollback_lines"),
    ("echo_prediction", "echo_prediction"),
    ("prediction_underline", "echo_prediction_underline"),
    ("appearance", "appearance"),
    ("option_as_alt", "option_as_alt"),
    ("notify", "notifications"),
    ("reconnect", "reconnect"),
    ("confirm_close", "confirm_close"),
    ("theme_id", "regina_theme"),
    ("copy_on_select", "copy_on_select"),
    ("clipboard_write", "clipboard_write"),
    ("pane_scrollbars", "pane_scrollbars"),
    ("minimum_contrast", "minimum_contrast"),
    // The old app's `terminal_padding` is one key holding [x, y].
    ("padding_x", "terminal_padding"),
    ("padding_y", "terminal_padding"),
    ("cell_width", "terminal_cell_width"),
    ("scroll_speed", "terminal_scroll_speed"),
    // A dotted key is inside an object of the file (`"sounds": {"enabled": ..}`): its other keys stay.
    ("sounds_on", "sounds.enabled"),
    ("sound_done", "sounds.done"),
    ("sound_blocked", "sounds.blocked"),
    ("font_ligatures", "font_ligatures"),
    ("tray", "tray"),
    // The old app's `theme` is a name or a {light, dark} pair: the pair is read and written here (a plain name there is left as it is).
    ("theme_light", "theme.light"),
    ("theme_dark", "theme.dark"),
];

/// The scroll speed bounds (the old app's: 0.1 to 5).
pub const SCROLL_SPEED: (f64, f64) = (0.1, 5.0);


/// The padding bounds, points.
pub const PADDING: (f64, f64) = (0.0, 64.0);
/// The contrast ratio bounds (1: off).
pub const CONTRAST: (f64, f64) = (1.0, 21.0);
/// The cell width multiplier bounds.
pub const CELL_WIDTH: (f64, f64) = (0.8, 2.0);

/// What one load found: the preferences, which of them the file set, the
/// file's revision, and why it cannot be used (empty when it can).
#[derive(Clone, Debug)]
pub struct Loaded {
    pub prefs: Prefs,
    /// `Prefs` field names whose key is in the file with a usable value.
    pub present: Vec<String>,
    /// `none` when there is no file to read; else `<len>-<fnv1a hex>`.
    pub rev: String,
    /// `""`, or why the file cannot be used.
    pub problem: String,
}

/// Reads settings.json in `dir`. A missing file is not a problem: it loads the
/// defaults. Never panics.
pub fn load(dir: &Path) -> Loaded {
    let file = path(dir);
    let mut out = Loaded { prefs: Prefs::default(), present: Vec::new(), rev: "none".into(), problem: String::new() };
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return out,
        Err(e) => {
            out.problem = format!("{} cannot be read: {e}", file.display());
            return out;
        }
    };
    out.rev = format!("{}-{:016x}", bytes.len(), fnv1a(&bytes));
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(e) => {
            out.problem = format!("{} is not UTF-8: {e}", file.display());
            return out;
        }
    };
    let object = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(object)) => object,
        Ok(_) => {
            out.problem = format!("{} is not a JSON object", file.display());
            return out;
        }
        Err(e) => {
            out.problem = format!("{} is not JSON: {e}", file.display());
            return out;
        }
    };
    for (field, key) in KEYS {
        if let Some(value) = get_path(&object, key).and_then(|v| decode(field, v)) {
            out.present.push((*field).to_string());
            assign(&mut out.prefs, field, &value);
        }
    }
    out
}

/// A colour the file overrides by name (`"colors": {"selection": "#264f78"}`, as the old app's
/// `colors` map), as red, green, blue. `None` when the file has none, or not a `#rrggbb` one.
pub fn color_override(dir: &Path, name: &str) -> Option<(u8, u8, u8)> {
    let text = std::fs::read_to_string(path(dir)).ok()?;
    let object = serde_json::from_str::<Value>(&text).ok()?;
    let hex = object.get("colors")?.get(name)?.as_str()?.strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let part = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some((part(0)?, part(2)?, part(4)?))
}

/// `prediction_mode` of settings.json: how aggressively typing is predicted (`off`, `conservative`,
/// `agents`, `everywhere`; docs/instant-typing.md). Read on its own, so the settings screens' save
/// (which writes the fields of [`Prefs`]) leaves it as the person wrote it. `None`: absent or not
/// one of those words (the default, `agents`).
pub fn prediction_mode(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path(dir)).ok()?;
    let object = serde_json::from_str::<Value>(&text).ok()?;
    let mode = object.get("prediction_mode")?.as_str()?;
    matches!(mode, "off" | "conservative" | "agents" | "everywhere").then(|| mode.to_string())
}

/// `prediction_settle_ms` of settings.json: how long an agent's input line executed in the
/// client that the program does not show stays drawn before it is corrected to the program's
/// (docs/instant-typing.md). Read on its own, as `prediction_mode`. `None`: absent, not a whole
/// number, or outside 300 ..= 10000 (the default, 2000).
pub fn prediction_settle_ms(dir: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(path(dir)).ok()?;
    let object = serde_json::from_str::<Value>(&text).ok()?;
    let ms = object.get("prediction_settle_ms")?.as_u64()?;
    (300..=10_000).contains(&ms).then_some(ms)
}

/// `typing_trace` of settings.json (docs/typing-trace.md): `"on"` records a typing trace of every
/// open terminal, `"marker"` arms the marker phrase, anything else (and absent) records nothing;
/// with `typing_trace_label` and `typing_trace_text` (keep typed text, never at a secret).
pub fn typing_trace(dir: &Path) -> (String, String, bool) {
    let object = std::fs::read_to_string(path(dir)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
    let mode = match object.get("typing_trace").and_then(Value::as_str) {
        Some(m @ ("on" | "marker")) => m.to_string(),
        _ => "off".to_string(),
    };
    let label = object.get("typing_trace_label").and_then(Value::as_str).unwrap_or("").to_string();
    (mode, label, object.get("typing_trace_text").and_then(Value::as_bool).unwrap_or(false))
}

/// Reads persisted network mode and non-secret Headscale preferences from
/// `settings.json` in `dir`. Missing file or missing keys default cleanly to
/// [`crate::network::NetworkMode::Embedded`]. Never panics.
pub fn load_network_prefs(dir: &Path) -> crate::network::NetworkPrefs {
    let mut out = crate::network::NetworkPrefs::default();
    let Ok(text) = std::fs::read_to_string(path(dir)) else {
        return out;
    };
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    if let Some(mode) = object
        .get("network_mode")
        .and_then(Value::as_str)
        .and_then(crate::network::NetworkMode::parse)
    {
        out.network_mode = mode;
    }
    if let Some(hs) = object.get("headscale").and_then(Value::as_object) {
        if let Some(url) = hs.get("control_url").and_then(Value::as_str) {
            out.headscale.control_url = url.trim().to_string();
        }
        if let Some(host) = hs.get("hostname").and_then(Value::as_str) {
            out.headscale.hostname = host.trim().to_string();
        }
        if let Some(has_key) = hs.get("has_auth_key").and_then(Value::as_bool) {
            out.headscale.has_auth_key = has_key;
        }
    }
    out
}

/// Persists `prefs` (`network_mode` and non-secret `headscale` fields) into
/// `settings.json` in `dir`, preserving every other key in the file.
///
/// Pre-auth key material is never written here.
pub fn save_network_prefs(dir: &Path, prefs: &crate::network::NetworkPrefs) -> Result<bool, String> {
    let file = path(dir);
    let mut object = match std::fs::read_to_string(&file) {
        Ok(text) => usable_object(&file, &text)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(format!("{} cannot be read: {e}", file.display())),
    };
    let current = load_network_prefs(dir);
    let has_keys = object.contains_key("network_mode") || object.contains_key("headscale");
    if current == *prefs && (has_keys || *prefs == crate::network::NetworkPrefs::default()) {
        return Ok(false);
    }
    object.insert("network_mode".into(), Value::from(prefs.network_mode.as_str()));
    let mut hs = Map::new();
    hs.insert("control_url".into(), Value::from(prefs.headscale.control_url.trim()));
    hs.insert("hostname".into(), Value::from(prefs.headscale.hostname.trim()));
    hs.insert("has_auth_key".into(), Value::from(prefs.headscale.has_auth_key));
    object.insert("headscale".into(), Value::Object(hs));
    let text = serde_json::to_string_pretty(&Value::Object(object))
        .map_err(|e| format!("settings.json cannot be written: {e}"))?;
    write_atomic(&file, format!("{text}\n").as_bytes())?;
    Ok(true)
}

/// Writes `prefs` into settings.json in `dir`, changing only what differs from
/// what the file already means, and leaving every other key as it was. Returns
/// whether it wrote. A file that exists but is not a JSON object is never
/// overwritten: that is an error.
pub fn save(dir: &Path, prefs: &Prefs) -> Result<bool, String> {
    let file = path(dir);
    let mut object = match std::fs::read_to_string(&file) {
        Ok(text) => usable_object(&file, &text)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(format!("{} cannot be read: {e}", file.display())),
    };
    let default = Prefs::default();
    let mut changed = false;
    for (field, key) in KEYS {
        let want = pref_val(prefs, field);
        match get_path(&object, key).and_then(|v| decode(field, v)) {
            // A key the file has, in a form the app understands: rewrite it
            // only when the setting really differs ("left" stays "left" while
            // option-as-alt is on, "system" stays while appearance is auto).
            Some(have) => {
                if have != want {
                    let mut value = encode(prefs, field);
                    // A file that spells option-as-alt in words keeps writing words.
                    if let (true, Some(Value::String(_)), Value::Bool(on)) = (*field == "option_as_alt", object.get(*key), &value) {
                        value = Value::from(if *on { "on" } else { "off" });
                    }
                    set_path(&mut object, key, value);
                    changed = true;
                }
            }
            // An absent key, or one holding something unusable: add it only
            // when the setting is not the default anyway.
            None => {
                if want != pref_val(&default, field) {
                    set_path(&mut object, key, encode(prefs, field));
                    changed = true;
                }
            }
        }
    }
    if !changed {
        return Ok(false);
    }
    let text = serde_json::to_string_pretty(&Value::Object(object))
        .map_err(|e| format!("settings.json cannot be written: {e}"))?;
    write_atomic(&file, format!("{text}\n").as_bytes())?;
    Ok(true)
}

/// The value at `key`, which may be `outer.inner` for a key inside an object.
fn get_path<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    match key.split_once('.') {
        Some((outer, inner)) => object.get(outer)?.as_object()?.get(inner),
        None => object.get(key),
    }
}

/// Sets `key` (`outer.inner` for a key inside an object, which is made when the
/// file has none and replaced when it holds something else).
fn set_path(object: &mut Map<String, Value>, key: &str, value: Value) {
    match key.split_once('.') {
        Some((outer, inner)) => {
            let slot = object.entry(outer.to_string()).or_insert_with(|| Value::Object(Map::new()));
            if !slot.is_object() {
                *slot = Value::Object(Map::new());
            }
            if let Some(inside) = slot.as_object_mut() {
                inside.insert(inner.to_string(), value);
            }
        }
        None => {
            object.insert(key.to_string(), value);
        }
    }
}

/// The file's JSON object, or why it cannot be used.
fn usable_object(file: &Path, text: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(format!("{} is not a JSON object, so it is left untouched", file.display())),
        Err(e) => Err(format!("{} is not JSON, so it is left untouched: {e}", file.display())),
    }
}

/// A value the app understood, in the app's own terms.
#[derive(Clone, Debug, PartialEq)]
enum Val {
    Text(String),
    Num(f64),
    Flag(bool),
}

/// What `value` under `field`'s key means, or `None` when it is unusable
/// (wrong JSON type, a name the app does not have).
fn decode(field: &str, value: &Value) -> Option<Val> {
    match field {
        "font_family" => {
            let name = value.as_str()?;
            crate::settings::plausible_family(name).then(|| Val::Text(name.trim().to_string()))
        }
        "font_size" => {
            let n = value.as_f64().filter(|n| n.is_finite())?;
            let (lo, hi) = crate::settings::FONT_SIZE;
            Some(Val::Num(n.clamp(lo, hi).round()))
        }
        "cursor_shape" => {
            let name = value.as_str()?;
            crate::settings::CURSOR_SHAPES.contains(&name).then(|| Val::Text(name.to_string()))
        }
        "scrollback" => {
            let n = value.as_f64().filter(|n| n.is_finite())?;
            let (lo, hi) = crate::settings::SCROLLBACK;
            Some(Val::Num(n.clamp(f64::from(lo), f64::from(hi))))
        }
        "appearance" => Some(Val::Text(
            match value.as_str()? {
                "system" | "auto" => "auto",
                "light" => "light",
                "dark" => "dark",
                _ => return None,
            }
            .to_string(),
        )),
        "option_as_alt" => match value {
            Value::Bool(on) => Some(Val::Flag(*on)),
            Value::String(spelling) => match spelling.as_str() {
                "auto" | "on" | "left" | "right" => Some(Val::Flag(true)),
                "off" => Some(Val::Flag(false)),
                _ => None,
            },
            _ => None,
        },
        "theme_id" => {
            let id = value.as_str()?;
            (crate::themes::by_id(id).id == id).then(|| Val::Text(id.to_string()))
        }
        // A pair's half: a theme that exists (a built-in one or a file of themes/), or "" for none.
        "theme_light" | "theme_dark" => {
            let id = value.as_str()?;
            (id.is_empty() || crate::themes::by_id(id).id == id).then(|| Val::Text(id.to_string()))
        }
        "cursor_blink" | "echo_prediction" | "prediction_underline" | "notify" | "reconnect" | "confirm_close" | "copy_on_select"
        | "clipboard_write" | "pane_scrollbars" | "sounds_on" | "font_ligatures" | "tray" => value.as_bool().map(Val::Flag),
        // A sound file is a path: a blank one is the bundled sound.
        "sound_done" | "sound_blocked" => value.as_str().map(|p| Val::Text(p.trim().to_string())),
        "scroll_speed" => {
            let n = value.as_f64().filter(|n| n.is_finite())?;
            Some(Val::Num(n.clamp(SCROLL_SPEED.0, SCROLL_SPEED.1)))
        }
        "minimum_contrast" => {
            let n = value.as_f64().filter(|n| n.is_finite())?;
            Some(Val::Num(n.clamp(CONTRAST.0, CONTRAST.1)))
        }
        "cell_width" => {
            let n = value.as_f64().filter(|n| n.is_finite())?;
            Some(Val::Num(n.clamp(CELL_WIDTH.0, CELL_WIDTH.1)))
        }
        // A number (all four sides) or [x, y].
        "padding_x" | "padding_y" => {
            let n = match value {
                Value::Array(pair) => pair.get(usize::from(field == "padding_y"))?.as_f64()?,
                other => other.as_f64()?,
            };
            n.is_finite().then(|| Val::Num(n.clamp(PADDING.0, PADDING.1)))
        }
        _ => None,
    }
}

/// The setting `field` holds, in the terms [`decode`] uses.
fn pref_val(prefs: &Prefs, field: &str) -> Val {
    match field {
        "font_family" => Val::Text(prefs.font_family.clone()),
        "font_size" => Val::Num(prefs.font_size),
        "cursor_shape" => Val::Text(prefs.cursor_shape.clone()),
        "cursor_blink" => Val::Flag(prefs.cursor_blink),
        "scrollback" => Val::Num(prefs.scrollback),
        "echo_prediction" => Val::Flag(prefs.echo_prediction),
        "prediction_underline" => Val::Flag(prefs.prediction_underline),
        "appearance" => Val::Text(prefs.appearance.clone()),
        "option_as_alt" => Val::Flag(prefs.option_as_alt),
        "notify" => Val::Flag(prefs.notify),
        "reconnect" => Val::Flag(prefs.reconnect),
        "confirm_close" => Val::Flag(prefs.confirm_close),
        "theme_id" => Val::Text(prefs.theme_id.clone()),
        "theme_light" => Val::Text(prefs.theme_light.clone()),
        "theme_dark" => Val::Text(prefs.theme_dark.clone()),
        "copy_on_select" => Val::Flag(prefs.copy_on_select),
        "clipboard_write" => Val::Flag(prefs.clipboard_write),
        "pane_scrollbars" => Val::Flag(prefs.pane_scrollbars),
        "minimum_contrast" => Val::Num(prefs.minimum_contrast),
        "padding_x" => Val::Num(prefs.padding_x),
        "padding_y" => Val::Num(prefs.padding_y),
        "cell_width" => Val::Num(prefs.cell_width),
        "scroll_speed" => Val::Num(prefs.scroll_speed),
        "font_ligatures" => Val::Flag(prefs.font_ligatures),
        "tray" => Val::Flag(prefs.tray),
        "sounds_on" => Val::Flag(prefs.sounds_on),
        "sound_done" => Val::Text(prefs.sound_done.clone()),
        "sound_blocked" => Val::Text(prefs.sound_blocked.clone()),
        _ => Val::Flag(false),
    }
}

/// Puts a decoded value into the setting it belongs to.
fn assign(prefs: &mut Prefs, field: &str, value: &Val) {
    match (field, value) {
        ("font_family", Val::Text(s)) => prefs.font_family = s.clone(),
        ("font_size", Val::Num(n)) => prefs.font_size = *n,
        ("cursor_shape", Val::Text(s)) => prefs.cursor_shape = s.clone(),
        ("cursor_blink", Val::Flag(b)) => prefs.cursor_blink = *b,
        ("scrollback", Val::Num(n)) => prefs.scrollback = *n,
        ("echo_prediction", Val::Flag(b)) => prefs.echo_prediction = *b,
        ("prediction_underline", Val::Flag(b)) => prefs.prediction_underline = *b,
        ("appearance", Val::Text(s)) => prefs.appearance = s.clone(),
        ("option_as_alt", Val::Flag(b)) => prefs.option_as_alt = *b,
        ("notify", Val::Flag(b)) => prefs.notify = *b,
        ("reconnect", Val::Flag(b)) => prefs.reconnect = *b,
        ("confirm_close", Val::Flag(b)) => prefs.confirm_close = *b,
        ("theme_id", Val::Text(s)) => prefs.theme_id = s.clone(),
        ("theme_light", Val::Text(s)) => prefs.theme_light = s.clone(),
        ("theme_dark", Val::Text(s)) => prefs.theme_dark = s.clone(),
        ("copy_on_select", Val::Flag(b)) => prefs.copy_on_select = *b,
        ("clipboard_write", Val::Flag(b)) => prefs.clipboard_write = *b,
        ("pane_scrollbars", Val::Flag(b)) => prefs.pane_scrollbars = *b,
        ("minimum_contrast", Val::Num(n)) => prefs.minimum_contrast = *n,
        ("padding_x", Val::Num(n)) => prefs.padding_x = *n,
        ("padding_y", Val::Num(n)) => prefs.padding_y = *n,
        ("cell_width", Val::Num(n)) => prefs.cell_width = *n,
        ("scroll_speed", Val::Num(n)) => prefs.scroll_speed = *n,
        ("font_ligatures", Val::Flag(b)) => prefs.font_ligatures = *b,
        ("tray", Val::Flag(b)) => prefs.tray = *b,
        ("sounds_on", Val::Flag(b)) => prefs.sounds_on = *b,
        ("sound_done", Val::Text(s)) => prefs.sound_done = s.clone(),
        ("sound_blocked", Val::Text(s)) => prefs.sound_blocked = s.clone(),
        _ => {}
    }
}

/// The JSON a setting is written as.
fn encode(prefs: &Prefs, field: &str) -> Value {
    match field {
        "font_family" => Value::from(prefs.font_family.as_str()),
        "font_size" => number(prefs.font_size),
        "cursor_shape" => Value::from(prefs.cursor_shape.as_str()),
        "cursor_blink" => Value::from(prefs.cursor_blink),
        "scrollback" => number(prefs.scrollback),
        "echo_prediction" => Value::from(prefs.echo_prediction),
        "prediction_underline" => Value::from(prefs.prediction_underline),
        // The old app's own `appearance` has no "auto": "system" says the same
        // thing, so a file the Exact app writes still opens there. The same
        // goes for option-as-alt, which it reads as a word, not a JSON bool.
        "appearance" => Value::from(match prefs.appearance.as_str() {
            "light" => "light",
            "dark" => "dark",
            _ => "system",
        }),
        "option_as_alt" => Value::from(if prefs.option_as_alt { "on" } else { "off" }),
        "notify" => Value::from(prefs.notify),
        "reconnect" => Value::from(prefs.reconnect),
        "confirm_close" => Value::from(prefs.confirm_close),
        "theme_id" => Value::from(prefs.theme_id.as_str()),
        "theme_light" => Value::from(prefs.theme_light.as_str()),
        "theme_dark" => Value::from(prefs.theme_dark.as_str()),
        "copy_on_select" => Value::from(prefs.copy_on_select),
        "clipboard_write" => Value::from(prefs.clipboard_write),
        "pane_scrollbars" => Value::from(prefs.pane_scrollbars),
        "minimum_contrast" => number(prefs.minimum_contrast),
        "padding_x" | "padding_y" => Value::Array(vec![number(prefs.padding_x), number(prefs.padding_y)]),
        "cell_width" => number(prefs.cell_width),
        "scroll_speed" => number(prefs.scroll_speed),
        "font_ligatures" => Value::from(prefs.font_ligatures),
        "tray" => Value::from(prefs.tray),
        "sounds_on" => Value::from(prefs.sounds_on),
        "sound_done" => Value::from(prefs.sound_done.as_str()),
        "sound_blocked" => Value::from(prefs.sound_blocked.as_str()),
        _ => Value::Null,
    }
}

/// A size as a JSON number: whole numbers stay whole (`15`, not `15.0`), so a
/// file reads the way a person would have written it.
fn number(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() <= i64::MAX as f64 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map(Value::Number).unwrap_or(Value::Null)
    }
}

/// Writes `bytes` to `file` through a temp file in the same folder, then
/// renames it into place, so a crash mid-write cannot truncate the settings.
fn write_atomic(file: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = match file.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("{} cannot be created: {e}", dir.display()))?;
    let temp = dir.join(format!(".{}.{}.tmp", file_name(file), unique()));
    if let Err(e) = std::fs::write(&temp, bytes) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("{} cannot be written: {e}", temp.display()));
    }
    if let Err(e) = std::fs::rename(&temp, file) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("{} cannot be replaced: {e}", file.display()));
    }
    Ok(())
}

fn file_name(file: &Path) -> String {
    file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "settings.json".into())
}

/// A name no other write (in this process or another) is using.
fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{}-{stamp}-{n}", std::process::id())
}

/// FNV-1a over the file's bytes: a short revision the screens can compare.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIRS: AtomicU64 = AtomicU64::new(0);

    /// A scratch folder under the temp dir, removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = DIRS.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("regina-settings-{}-{tag}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            TempDir(root)
        }

        fn write(&self, text: &str) -> PathBuf {
            let file = path(&self.0);
            std::fs::write(&file, text).unwrap();
            file
        }

        fn text(&self) -> String {
            std::fs::read_to_string(path(&self.0)).unwrap()
        }

        fn json(&self) -> Value {
            serde_json::from_str(&self.text()).unwrap()
        }
    }

    #[test]
    fn the_prediction_settle_window_is_read_on_its_own_and_bounded() {
        let d = TempDir::new("settle");
        assert_eq!(prediction_settle_ms(&d.0), None, "no file: the default");
        d.write(r#"{"prediction_settle_ms": 1500}"#);
        assert_eq!(prediction_settle_ms(&d.0), Some(1500));
        for bad in [r#"{"prediction_settle_ms": 50}"#, r#"{"prediction_settle_ms": 60000}"#, r#"{"prediction_settle_ms": "2s"}"#, r#"{"prediction_settle_ms": 1.5}"#] {
            d.write(bad);
            assert_eq!(prediction_settle_ms(&d.0), None, "{bad}");
        }
    }

    #[test]
    fn the_typing_trace_setting() {
        let d = TempDir::new("typing-trace");
        assert_eq!(typing_trace(&d.0), ("off".into(), String::new(), false));
        d.write(r#"{"typing_trace": "marker", "typing_trace_text": true}"#);
        assert_eq!(typing_trace(&d.0), ("marker".into(), String::new(), true));
        d.write(r#"{"typing_trace": "on", "typing_trace_label": "agy"}"#);
        assert_eq!(typing_trace(&d.0), ("on".into(), "agy".into(), false));
        d.write(r#"{"typing_trace": "yes"}"#);
        assert_eq!(typing_trace(&d.0).0, "off");
    }

    #[test]
    fn the_prediction_mode_is_read_on_its_own_and_kept_by_a_save() {
        let d = TempDir::new("prediction-mode");
        assert_eq!(prediction_mode(&d.0), None, "no file: the default");
        d.write(r#"{"prediction_mode": "everywhere", "font_size": 15}"#);
        assert_eq!(prediction_mode(&d.0).as_deref(), Some("everywhere"));
        save(&d.0, &Prefs { font_size: 16.0, ..load(&d.0).prefs }).unwrap();
        assert_eq!(d.json()["prediction_mode"], "everywhere", "the screens' save leaves it as written");
        d.write(r#"{"prediction_mode": "fast"}"#);
        assert_eq!(prediction_mode(&d.0), None, "an unknown word is the default");
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn dir_from(pairs: &[(&str, &str)]) -> PathBuf {
        app_dir_from(&|name| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_string()))
    }

    #[test]
    fn app_dir_prefers_its_own_home_then_xdg_then_the_user_home() {
        assert_eq!(
            dir_from(&[("REGINA_APP_HOME", "/tmp/h"), ("XDG_CONFIG_HOME", "/tmp/x"), ("HOME", "/home/u")]),
            PathBuf::from("/tmp/h")
        );
        assert_eq!(
            dir_from(&[("REGINA_APP_HOME", ""), ("XDG_CONFIG_HOME", "/tmp/x"), ("HOME", "/home/u")]),
            PathBuf::from("/tmp/x").join("regina-app")
        );
        assert_eq!(
            dir_from(&[("XDG_CONFIG_HOME", "   "), ("HOME", "/home/u")]),
            PathBuf::from("/home/u").join(".config").join("regina-app")
        );
        assert_eq!(
            dir_from(&[("USERPROFILE", "/profile/u")]),
            PathBuf::from("/profile/u").join(".config").join("regina-app"),
            "USERPROFILE stands in when HOME is unset"
        );
        let home = if cfg!(windows) { PathBuf::from("/profile/u") } else { PathBuf::from("/home/u") };
        assert_eq!(
            dir_from(&[("HOME", "/home/u"), ("USERPROFILE", "/profile/u")]),
            home.join(".config").join("regina-app"),
            "the platform's own home variable wins"
        );
        assert!(dir_from(&[]).ends_with("regina-app"));
        assert_eq!(path(Path::new("/tmp/x")), PathBuf::from("/tmp/x").join("settings.json"));
    }

    #[test]
    fn keys_name_the_fields_in_order() {
        let fields: Vec<&str> = KEYS.iter().map(|(field, _)| *field).collect();
        assert_eq!(
            fields,
            vec![
                "font_family",
                "font_size",
                "cursor_shape",
                "cursor_blink",
                "scrollback",
                "echo_prediction",
                "prediction_underline",
                "appearance",
                "option_as_alt",
                "notify",
                "reconnect",
                "confirm_close",
                "theme_id",
                "copy_on_select",
                "clipboard_write",
                "pane_scrollbars",
                "minimum_contrast",
                "padding_x",
                "padding_y",
                "cell_width",
                "scroll_speed",
                "sounds_on",
                "sound_done",
                "sound_blocked",
                "font_ligatures",
                "tray",
                "theme_light",
                "theme_dark",
            ]
        );
        assert_eq!(KEYS[20].1, "terminal_scroll_speed");
        assert_eq!(KEYS[21].1, "sounds.enabled");
        assert_eq!(KEYS[17].1, "terminal_padding");
        assert_eq!(KEYS[19].1, "terminal_cell_width");
        assert_eq!(KEYS[0].1, "font");
        assert_eq!(KEYS[4].1, "scrollback_lines");
        assert_eq!(KEYS[6].1, "echo_prediction_underline");
        assert_eq!(KEYS[9].1, "notifications");
        assert_eq!(KEYS[12].1, "regina_theme");
    }

    #[test]
    fn the_defaults_are_the_apps_own() {
        let d = Prefs::default();
        assert_eq!(d.font_family, "System Mono");
        assert_eq!(d.font_size, 13.0);
        assert_eq!(d.cursor_shape, "block");
        assert!(d.cursor_blink);
        assert_eq!(d.scrollback, 10_000.0);
        assert!(d.echo_prediction);
        assert!(!d.prediction_underline);
        assert_eq!(d.appearance, "auto");
        assert!(d.option_as_alt);
        assert!(d.notify && d.reconnect && d.confirm_close);
        assert_eq!(d.theme_id, crate::themes::DEFAULT);
    }

    #[test]
    fn a_missing_file_is_not_a_problem() {
        let dir = TempDir::new("missing");
        let loaded = load(&dir.0);
        assert_eq!(loaded.prefs, Prefs::default());
        assert!(loaded.present.is_empty());
        assert_eq!(loaded.rev, "none");
        assert_eq!(loaded.problem, "");
    }

    #[test]
    fn an_empty_object_loads_the_defaults_with_a_revision() {
        let dir = TempDir::new("empty");
        dir.write("{}");
        let loaded = load(&dir.0);
        assert_eq!(loaded.prefs, Prefs::default());
        assert!(loaded.present.is_empty());
        assert_eq!(loaded.problem, "");
        assert!(loaded.rev.ends_with(&format!("-{:016x}", fnv1a(b"{}"))), "{}", loaded.rev);
        assert!(loaded.rev.starts_with("2-"));
    }

    #[test]
    fn the_old_apps_file_maps_its_keys_and_the_rest_is_ignored() {
        let dir = TempDir::new("old");
        dir.write(
            r##"{
  "font": "Menlo",
  "font_size": 15,
  "appearance": "dark",
  "option_as_alt": "left",
  "echo_prediction": false,
  "zoom": 1.5,
  "theme": "graphite",
  "colors": {"a": "#fff"}
}"##,
        );
        let loaded = load(&dir.0);
        assert_eq!(loaded.problem, "");
        let expected = Prefs {
            font_family: "Menlo".into(),
            font_size: 15.0,
            appearance: "dark".into(),
            option_as_alt: true,
            echo_prediction: false,
            ..Prefs::default()
        };
        assert_eq!(loaded.prefs, expected);
        assert_eq!(loaded.present, vec!["font_family", "font_size", "echo_prediction", "appearance", "option_as_alt"]);
        // Nothing the Exact app owns differs from what the file says, and the
        // old app's own keys are not ours to add or remove.
        assert_eq!(save(&dir.0, &loaded.prefs), Ok(false));
        assert_eq!(dir.json()["theme"], Value::from("graphite"));
        assert_eq!(dir.json()["zoom"], Value::from(1.5));
    }

    #[test]
    fn unusable_values_count_as_absent() {
        let dir = TempDir::new("unusable");
        dir.write(
            r#"{
  "font": "Bad\u0007Font",
  "font_size": "big",
  "cursor_shape": "heart",
  "cursor_blink": "yes",
  "scrollback_lines": null,
  "echo_prediction": 1,
  "appearance": "purple",
  "option_as_alt": "both",
  "notifications": "on",
  "regina_theme": "no-such-theme"
}"#,
        );
        let loaded = load(&dir.0);
        assert_eq!(loaded.prefs, Prefs::default());
        assert!(loaded.present.is_empty(), "{:?}", loaded.present);
        assert_eq!(loaded.problem, "");
    }

    #[test]
    fn numbers_are_clamped_and_rounded() {
        let dir = TempDir::new("clamp");
        dir.write(r#"{"font_size": 1, "scrollback_lines": 4000000}"#);
        let low = load(&dir.0);
        assert_eq!(low.prefs.font_size, 8.0);
        assert_eq!(low.prefs.scrollback, 100_000.0);
        assert_eq!(low.present, vec!["font_size", "scrollback"]);

        dir.write(r#"{"font_size": 15.6, "scrollback_lines": 17}"#);
        let high = load(&dir.0);
        assert_eq!(high.prefs.font_size, 16.0);
        assert_eq!(high.prefs.scrollback, 500.0);

        dir.write(r#"{"font_size": 99}"#);
        assert_eq!(load(&dir.0).prefs.font_size, 28.0);
    }

    #[test]
    fn files_that_cannot_be_used_say_why() {
        let dir = TempDir::new("broken");
        dir.write("{ not json");
        let broken = load(&dir.0);
        assert!(!broken.problem.is_empty());
        assert_eq!(broken.prefs, Prefs::default());
        assert!(broken.rev.starts_with("10-"));

        dir.write("[]");
        assert!(!load(&dir.0).problem.is_empty());
        dir.write("null");
        assert!(!load(&dir.0).problem.is_empty());

        // A folder where the file should be cannot be read either.
        let folder = TempDir::new("folder");
        std::fs::create_dir_all(path(&folder.0)).unwrap();
        let unreadable = load(&folder.0);
        assert!(!unreadable.problem.is_empty());
        assert_eq!(unreadable.rev, "none");
    }

    #[test]
    fn a_save_keeps_every_key_it_does_not_own() {
        let dir = TempDir::new("keep");
        let before = r##"{
  "zoom": 1.5,
  "theme": "graphite",
  "colors": {"a": "#fff"},
  "sounds": {"enabled": false, "done": "done.mp3"},
  "core": "/opt/regina-core",
  "copy_on_select": false,
  "telemetry": false,
  "font_size": 15
}"##;
        dir.write(before);
        let old: Value = serde_json::from_str(before).unwrap();
        // copy_on_select is the app's own now: the file says false, so false it stays.
        let prefs = Prefs {
            font_size: 17.0,
            cursor_blink: false,
            copy_on_select: false,
            sounds_on: false,
            sound_done: "done.mp3".into(),
            ..Prefs::default()
        };
        assert_eq!(save(&dir.0, &prefs), Ok(true));
        let after = dir.json();
        for key in ["zoom", "theme", "colors", "sounds", "core", "copy_on_select", "telemetry"] {
            assert_eq!(after[key], old[key], "{key} changed");
        }
        assert_eq!(after["font_size"], Value::from(17));
        assert_eq!(after["cursor_blink"], Value::from(false));
        assert_eq!(after.as_object().unwrap().len(), old.as_object().unwrap().len() + 1);
        assert!(dir.text().ends_with('\n'));
        assert_eq!(load(&dir.0).prefs, prefs);
    }

    #[test]
    fn the_sounds_object_loads_and_saves_key_by_key() {
        let dir = TempDir::new("sounds");
        dir.write(r#"{"sounds": {"enabled": false, "done": " /x/ding.mp3 ", "other": 7}, "terminal_scroll_speed": 40}"#);
        let loaded = load(&dir.0);
        let p = &loaded.prefs;
        assert!(!p.sounds_on);
        assert_eq!((p.sound_done.as_str(), p.sound_blocked.as_str()), ("/x/ding.mp3", ""));
        assert_eq!(p.scroll_speed, 5.0, "numbers are clamped");
        assert!(loaded.present.contains(&"sound_done".to_string()) && !loaded.present.contains(&"sound_blocked".to_string()));
        // A save changes only the keys that differ and keeps the object's other keys.
        let prefs = Prefs { sounds_on: true, sound_done: "/x/ding.mp3".into(), sound_blocked: "bell.mp3".into(), scroll_speed: 5.0, ..Prefs::default() };
        assert_eq!(save(&dir.0, &prefs), Ok(true));
        let json = dir.json();
        assert_eq!(json["sounds"], serde_json::json!({"enabled": true, "done": " /x/ding.mp3 ", "other": 7, "blocked": "bell.mp3"}));
        assert_eq!(json["terminal_scroll_speed"], serde_json::json!(40), "an out-of-range file value that clamps to the same setting is left as written");
        // Defaults write nothing: a file with no sounds key stays without one.
        let clean = TempDir::new("sounds-default");
        clean.write("{}");
        assert_eq!(save(&clean.0, &Prefs::default()), Ok(false));
        // A sounds key holding something else is replaced by an object when a sound is set.
        clean.write(r#"{"sounds": true}"#);
        assert_eq!(save(&clean.0, &Prefs { sounds_on: false, ..Prefs::default() }), Ok(true));
        assert_eq!(clean.json()["sounds"], serde_json::json!({"enabled": false}));
    }

    #[test]
    fn the_terminal_behaviour_keys_load_clamp_and_save_as_the_old_app_wrote_them() {
        let dir = TempDir::new("behaviour");
        // The old app's names: a padding of [x, y], contrast and cell width as numbers.
        dir.write(r#"{"copy_on_select": false, "clipboard_write": false, "pane_scrollbars": false,
            "minimum_contrast": 40, "terminal_padding": [10, 6], "terminal_cell_width": 0.1, "zoom": 1.2}"#);
        let loaded = load(&dir.0);
        let p = &loaded.prefs;
        assert!(!p.copy_on_select && !p.clipboard_write && !p.pane_scrollbars);
        assert_eq!((p.minimum_contrast, p.padding_x, p.padding_y, p.cell_width), (21.0, 10.0, 6.0, 0.8), "numbers are clamped");
        assert_eq!(loaded.present.len(), 7);
        // A lone number is every side; the wrong type is as good as absent.
        dir.write(r#"{"terminal_padding": 12, "minimum_contrast": "high", "copy_on_select": "yes"}"#);
        let p = load(&dir.0).prefs;
        assert_eq!((p.padding_x, p.padding_y, p.minimum_contrast, p.copy_on_select), (12.0, 12.0, 1.0, true));
        // Saving a padding writes the old app's [x, y] and keeps the rest of the file.
        let prefs = Prefs { padding_x: 8.0, padding_y: 2.0, minimum_contrast: 4.5, cell_width: 1.1, ..Prefs::default() };
        assert_eq!(save(&dir.0, &prefs), Ok(true));
        let json = dir.json();
        assert_eq!(json["terminal_padding"], serde_json::json!([8, 2]));
        assert_eq!(json["minimum_contrast"], serde_json::json!(4.5));
        assert_eq!(load(&dir.0).prefs.padding_y, 2.0);
    }

    #[test]
    fn a_colour_the_file_overrides_is_read_by_name() {
        let dir = TempDir::new("colours");
        dir.write(r##"{"colors": {"selection": "#264f78", "bad": "#12", "cursor": 5}}"##);
        assert_eq!(color_override(&dir.0, "selection"), Some((0x26, 0x4f, 0x78)));
        assert_eq!(color_override(&dir.0, "bad"), None);
        assert_eq!(color_override(&dir.0, "cursor"), None);
        assert_eq!(color_override(&dir.0, "missing"), None);
    }

    #[test]
    fn default_settings_do_not_create_a_file() {
        let dir = TempDir::new("create-nothing");
        assert_eq!(save(&dir.0, &Prefs::default()), Ok(false));
        assert!(!path(&dir.0).exists());
        // A file with only the app's other keys is left alone too.
        dir.write(r#"{"zoom": 2.0}"#);
        assert_eq!(save(&dir.0, &Prefs::default()), Ok(false));
        assert_eq!(dir.text(), r#"{"zoom": 2.0}"#);
    }

    #[test]
    fn a_first_save_writes_only_the_changed_keys() {
        let dir = TempDir::new("first-save");
        let fresh = dir.0.join("fresh");
        let prefs = Prefs { font_family: "Menlo".into(), font_size: 15.0, theme_id: "nord".into(), ..Prefs::default() };
        assert_eq!(save(&fresh, &prefs), Ok(true));
        let json: Value = serde_json::from_str(&std::fs::read_to_string(path(&fresh)).unwrap()).unwrap();
        assert_eq!(json, serde_json::json!({"font": "Menlo", "font_size": 15, "regina_theme": "nord"}));
        assert_eq!(load(&fresh).prefs, prefs);
    }

    #[test]
    fn old_spellings_that_mean_the_same_are_kept() {
        let dir = TempDir::new("spelling-keep");
        let before = r#"{"option_as_alt": "left", "appearance": "system"}"#;
        dir.write(before);
        let prefs = Prefs { option_as_alt: true, appearance: "auto".into(), ..Prefs::default() };
        assert_eq!(save(&dir.0, &prefs), Ok(false));
        assert_eq!(dir.text(), before);

        // The same meaning written as a list or a blob.
        dir.write(r#"{"option_as_alt": "auto", "appearance": "auto"}"#);
        assert_eq!(save(&dir.0, &prefs), Ok(false));
        dir.write(r#"{"option_as_alt": true, "appearance": "auto"}"#);
        assert_eq!(save(&dir.0, &prefs), Ok(false));
    }

    #[test]
    fn a_changed_old_spelling_is_written_in_the_old_apps_words() {
        let dir = TempDir::new("spelling-write");
        dir.write(r#"{"option_as_alt": "left", "appearance": "system"}"#);
        let prefs = Prefs { option_as_alt: false, appearance: "dark".into(), ..Prefs::default() };
        assert_eq!(save(&dir.0, &prefs), Ok(true));
        let json = dir.json();
        assert_eq!(json["option_as_alt"], Value::from("off"));
        assert_eq!(json["appearance"], Value::from("dark"));
        assert_eq!(load(&dir.0).prefs, prefs);

        // Back to auto: written as "system", and read back as auto.
        let back = Prefs { option_as_alt: true, appearance: "auto".into(), ..Prefs::default() };
        assert_eq!(save(&dir.0, &back), Ok(true));
        assert_eq!(dir.json()["appearance"], Value::from("system"));
        assert_eq!(dir.json()["option_as_alt"], Value::from("on"));
        assert_eq!(load(&dir.0).prefs, back);
    }

    #[test]
    fn a_broken_file_is_never_overwritten() {
        for broken in ["{", "[]", "null", r#"{"font_size": "big"#] {
            let dir = TempDir::new("refuse");
            let file = dir.write(broken);
            assert!(save(&dir.0, &Prefs { font_size: 20.0, ..Prefs::default() }).is_err(), "{broken}");
            assert_eq!(std::fs::read(&file).unwrap(), broken.as_bytes(), "{broken}");
        }
    }

    #[test]
    fn the_revision_follows_the_bytes() {
        let dir = TempDir::new("rev");
        assert_eq!(load(&dir.0).rev, "none");
        dir.write("{}");
        let first = load(&dir.0).rev;
        dir.write("{\"font_size\": 15}");
        let second = load(&dir.0).rev;
        assert_ne!(first, second);
        assert_eq!(second, load(&dir.0).rev);
        dir.write("{}");
        assert_eq!(load(&dir.0).rev, first);
    }

    #[test]
    fn a_save_with_nothing_to_do_leaves_the_file_alone() {
        let dir = TempDir::new("noop");
        dir.write("{\n  \"zoom\": 1.5,\n  \"font\": \"Menlo\",\n  \"font_size\": 15,\n  \"regina_theme\": \"nord\",\n  \"cursor_blink\": false\n}\n");
        let file = path(&dir.0);
        let before = std::fs::read(&file).unwrap();
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(save(&dir.0, &load(&dir.0).prefs), Ok(false));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), mtime);
    }
}

#[cfg(test)]
mod pair_tests {
    use super::*;

    fn home(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("regina-pair-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_light_and_dark_pair_is_read_from_the_old_apps_theme_key_and_a_plain_name_is_left_alone() {
        let d = home("read");
        std::fs::write(path(&d), r#"{"theme":{"light":"paper","dark":"graphite"},"zoom":1.5}"#).unwrap();
        let l = load(&d);
        assert_eq!((l.prefs.theme_light.as_str(), l.prefs.theme_dark.as_str()), ("paper", "graphite"));
        assert!(l.present.contains(&"theme_light".to_string()));
        // A theme the app has not got is absent, not an error.
        std::fs::write(path(&d), r#"{"theme":{"light":"no-such-theme","dark":"nord"}}"#).unwrap();
        let l = load(&d);
        assert_eq!((l.prefs.theme_light.as_str(), l.prefs.theme_dark.as_str()), ("", "nord"));
        // A plain name is the old app's single theme: not a pair, and a save that changes nothing leaves it.
        std::fs::write(path(&d), r#"{"theme":"graphite"}"#).unwrap();
        let l = load(&d);
        assert_eq!(l.prefs.theme_light, "");
        assert_eq!(save(&d, &l.prefs), Ok(false));
        assert!(std::fs::read_to_string(path(&d)).unwrap().contains("\"graphite\""));
    }

    #[test]
    fn choosing_a_pair_writes_it_where_the_old_app_reads_it_and_keeps_the_other_keys() {
        let d = home("write");
        std::fs::write(path(&d), r##"{"zoom":1.5,"colors":{"selection":"#264f78"}}"##).unwrap();
        let prefs = Prefs { theme_light: "paper".into(), theme_dark: "nord".into(), ..Prefs::default() };
        assert_eq!(save(&d, &prefs), Ok(true));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path(&d)).unwrap()).unwrap();
        assert_eq!((v["theme"]["light"].as_str(), v["theme"]["dark"].as_str()), (Some("paper"), Some("nord")));
        assert_eq!(v["zoom"], 1.5);
        assert_eq!(v["colors"]["selection"], "#264f78");
        let back = load(&d).prefs;
        assert_eq!((back.theme_light.as_str(), back.theme_dark.as_str()), ("paper", "nord"));
    }

    #[test]
    fn network_prefs_default_to_embedded_and_preserve_other_settings_keys() {
        let d = home("network");
        // Missing file -> Embedded default.
        let initial = load_network_prefs(&d);
        assert_eq!(initial.network_mode, crate::network::NetworkMode::Embedded);
        assert!(!initial.headscale.is_configured());

        // Older settings.json without network_mode -> Embedded default.
        std::fs::write(path(&d), r#"{"font_size":15,"zoom":1.2}"#).unwrap();
        let legacy = load_network_prefs(&d);
        assert_eq!(legacy.network_mode, crate::network::NetworkMode::Embedded);

        // Save network prefs -> preserves font_size & zoom, stores only non-secret Headscale fields.
        let updated = crate::network::NetworkPrefs {
            network_mode: crate::network::NetworkMode::System,
            headscale: crate::network::HeadscalePrefs {
                control_url: "https://hs.example.com".into(),
                hostname: "my-laptop".into(),
                has_auth_key: true,
            },
        };
        assert_eq!(save_network_prefs(&d, &updated), Ok(true));
        // Second identical save is a no-op.
        assert_eq!(save_network_prefs(&d, &updated), Ok(false));

        let v: Value = serde_json::from_str(&std::fs::read_to_string(path(&d)).unwrap()).unwrap();
        assert_eq!(v["font_size"], 15);
        assert_eq!(v["zoom"], 1.2);
        assert_eq!(v["network_mode"], "system");
        assert_eq!(v["headscale"]["control_url"], "https://hs.example.com");
        assert_eq!(v["headscale"]["hostname"], "my-laptop");
        assert_eq!(v["headscale"]["has_auth_key"], true);
        assert!(v["headscale"].get("auth_key").is_none());

        // Saving regular Prefs keeps network_mode and headscale intact!
        let mut p = load(&d).prefs;
        p.font_size = 16.0;
        assert_eq!(save(&d, &p), Ok(true));
        let reloaded = load_network_prefs(&d);
        assert_eq!(reloaded, updated);
    }
}
