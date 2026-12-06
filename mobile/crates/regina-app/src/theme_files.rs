//! Theme files, 0.1.27's: `themes/<name>.json` in the app's folder is a terminal
//! palette (`background`, `foreground`, `selection`, an optional `cursor`, and
//! the 16 `ansi` colours as `#rrggbb`), plus an optional `colors` table for the
//! old app's own chrome that the Exact app has no use for and leaves alone. A file
//! is a theme named after it, next to the built-in ones, in the Themes page and
//! for `theme` in settings.json. The two themes 0.1.27 shipped
//! (`atom-one-dark`, `win98`) are written on first use and never over a file that
//! is there.

use crate::themes::TerminalTheme;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// What 0.1.27 shipped, by name.
pub const SHIPPED: &[(&str, &str)] = &[
    (
        "atom-one-dark",
        r##"{
  "background": "#21252b",
  "foreground": "#abb2bf",
  "selection": "#323844",
  "cursor": "#abb2bf",
  "ansi": [
    "#454c59", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#abb2bf",
    "#767676", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#abb2bf"
  ]
}
"##,
    ),
    (
        "win98",
        r##"{
  "background": "#ffffff",
  "foreground": "#c0c0c0",
  "selection": "#000080",
  "cursor": "#c0c0c0",
  "ansi": [
    "#000000", "#aa0000", "#00aa00", "#aa5500", "#0000aa", "#aa00aa", "#00aaaa", "#aaaaaa",
    "#555555", "#ff5555", "#55ff55", "#ffff55", "#5555ff", "#ff55ff", "#55ffff", "#ffffff"
  ],
  "colors": {
    "foreground": "#000000",
    "surface": "#c0c0c0",
    "popover": "#c0c0c0",
    "raised": "#dfdfdf",
    "hover": "#dfdfdf",
    "border": "#808080",
    "input": "#ffffff",
    "muted": "#404040",
    "dim": "#808080",
    "accent": "#000080",
    "accent_foreground": "#ffffff",
    "ring": "#000000",
    "working": "#808000",
    "blocked": "#ff0000",
    "done": "#0000ff",
    "idle": "#808080",
    "unknown": "#808080"
  }
}
"##,
    ),
];

pub fn dir(home: &Path) -> PathBuf {
    home.join("themes")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Writes the shipped theme files that are not there yet.
pub fn install(home: &Path) -> Result<(), String> {
    let d = dir(home);
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    for (name, text) in SHIPPED {
        let p = d.join(format!("{name}.json"));
        if !p.exists() {
            std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
            // A listing read in the last second (before the folder had this file) is read again.
            *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
    Ok(())
}

fn hex6(name: &str, key: &str, v: &str) -> Result<u32, String> {
    let h = v.trim().trim_start_matches('#');
    (h.len() == 6)
        .then(|| u32::from_str_radix(h, 16).ok())
        .flatten()
        .ok_or_else(|| format!("themes/{name}.json: {key} {v:?} is not #rrggbb"))
}

fn hex(c: u32) -> String {
    format!("#{c:06x}")
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    [16u32, 8, 0].iter().fold(0, |acc, s| {
        let (x, y) = (((a >> s) & 255) as f32, ((b >> s) & 255) as f32);
        acc | (((x * (1.0 - t) + y * t).round() as u32) << s)
    })
}

fn is_light(c: u32) -> bool {
    let ch = |s: u32| ((c >> s) & 255) as f32 / 255.0;
    0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0) > 0.5
}

/// A name that lives as long as the program: a theme's id is `&'static str` in the app's types, and a
/// file's name is made static once (the same name is the same string), so a theme edited a hundred times
/// costs one allocation.
fn intern(s: &str) -> &'static str {
    static NAMES: Mutex<BTreeMap<String, &'static str>> = Mutex::new(BTreeMap::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = names.get(s) {
        return n;
    }
    let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
    names.insert(s.to_string(), leaked);
    leaked
}

/// One theme file's text as a theme named `name`.
pub fn parse(name: &str, text: &str) -> Result<TerminalTheme, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("themes/{name}.json: {e}"))?;
    let obj = v.as_object().ok_or_else(|| format!("themes/{name}.json: not a JSON object"))?;
    let field = |k: &str| obj.get(k).and_then(Value::as_str).ok_or_else(|| format!("themes/{name}.json: {k} is missing or not text"));
    let bg = hex6(name, "background", field("background")?)?;
    let fg = hex6(name, "foreground", field("foreground")?)?;
    let selection = hex6(name, "selection", field("selection")?)?;
    let cursor = match obj.get("cursor").and_then(Value::as_str) {
        Some(c) => hex6(name, "cursor", c)?,
        None => fg,
    };
    let ansi = obj.get("ansi").and_then(Value::as_array).ok_or_else(|| format!("themes/{name}.json: ansi is missing or not a list"))?;
    if ansi.len() != 16 {
        return Err(format!("themes/{name}.json: ansi has {} colours, it takes 16", ansi.len()));
    }
    let mut palette: [String; 16] = Default::default();
    for (i, c) in ansi.iter().enumerate() {
        let s = c.as_str().ok_or_else(|| format!("themes/{name}.json: ansi[{i}] is not text"))?;
        palette[i] = hex(hex6(name, &format!("ansi[{i}]"), s)?);
    }
    Ok(TerminalTheme {
        id: intern(name),
        name: intern(name),
        light: is_light(bg),
        bg: hex(bg),
        fg: hex(fg),
        dim: hex(mix(fg, bg, 0.45)),
        cursor: hex(cursor),
        selection: hex(selection),
        palette,
    })
}

struct Cache {
    dir: PathBuf,
    at: Instant,
    stamp: Vec<(String, SystemTime)>,
    themes: Vec<TerminalTheme>,
    problems: Vec<String>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

fn files(d: &Path) -> Vec<(String, SystemTime)> {
    let mut out: Vec<(String, SystemTime)> = std::fs::read_dir(d)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.strip_suffix(".json")?.to_string();
            valid_name(&name).then(|| (name, e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)))
        })
        .collect();
    out.sort();
    out
}

fn read_all(d: &Path, names: &[(String, SystemTime)]) -> (Vec<TerminalTheme>, Vec<String>) {
    let (mut themes, mut problems) = (Vec::new(), Vec::new());
    for (name, _) in names {
        match std::fs::read_to_string(d.join(format!("{name}.json"))).map_err(|e| format!("themes/{name}.json: {e}")).and_then(|t| parse(name, &t)) {
            Ok(t) => themes.push(t),
            Err(e) => problems.push(e),
        }
    }
    (themes, problems)
}

/// The themes of `home`'s `themes/` folder, by name, the files that are not a theme left out (`problems`
/// says why). Read again when a file changed, looked at most once a second.
pub fn load(home: &Path) -> Vec<TerminalTheme> {
    with_cache(home, |c| c.themes.clone())
}

/// What is wrong with the theme files, one line each.
pub fn problems(home: &Path) -> Vec<String> {
    with_cache(home, |c| c.problems.clone())
}

fn with_cache<T>(home: &Path, f: impl FnOnce(&Cache) -> T) -> T {
    let d = dir(home);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = guard.as_ref().is_some_and(|c| c.dir == d && c.at.elapsed() < Duration::from_secs(1));
    if !fresh {
        let stamp = files(&d);
        let same = guard.as_ref().is_some_and(|c| c.dir == d && c.stamp == stamp);
        if same {
            if let Some(c) = guard.as_mut() {
                c.at = Instant::now();
            }
        } else {
            let (themes, problems) = read_all(&d, &stamp);
            *guard = Some(Cache { dir: d, at: Instant::now(), stamp, themes, problems });
        }
    }
    f(guard.as_ref().expect("cache"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r##"{"background":"#ffffff","foreground":"#222222","selection":"#cfe0ff","cursor":"#ff0000","ansi":["#000000","#111111","#222222","#333333","#444444","#555555","#666666","#777777","#888888","#999999","#aaaaaa","#bbbbbb","#cccccc","#dddddd","#eeeeee","#ffffff"],"colors":{"accent":"#000080"}}"##;

    #[test]
    fn a_theme_file_is_a_palette_named_after_it() {
        let t = parse("paper-ish", GOOD).unwrap();
        assert_eq!((t.id, t.name), ("paper-ish", "paper-ish"));
        assert!(t.light, "light by its background");
        assert_eq!((t.bg.as_str(), t.fg.as_str(), t.cursor.as_str(), t.selection.as_str()), ("#ffffff", "#222222", "#ff0000", "#cfe0ff"));
        assert_eq!(t.palette[1], "#111111");
        // The cursor is optional: the foreground.
        let no_cursor = GOOD.replace(r##""cursor":"#ff0000","##, "");
        assert_eq!(parse("x", &no_cursor).unwrap().cursor, "#222222");
        assert!(!parse("dark", &GOOD.replace("#ffffff\",\"foreground", "#101010\",\"foreground")).unwrap().light);
    }

    #[test]
    fn a_file_that_is_not_a_theme_says_what_is_wrong() {
        for (text, wants) in [
            ("{ nope", "themes/t.json"),
            ("[]", "not a JSON object"),
            (r##"{"background":"red","foreground":"#000000","selection":"#000000","ansi":[]}"##, "background"),
            (&GOOD.replace("\"#ffffff\"]", "\"#fff\"]"), "ansi[15]"),
            (&GOOD.replace("\"ansi\":[", "\"ansi\":[\"#000000\","), "17 colours"),
            (&GOOD.replace("\"selection\":\"#cfe0ff\",", ""), "selection"),
        ] {
            let e = parse("t", text).unwrap_err();
            assert!(e.contains(wants), "{e} wants {wants}");
        }
    }

    #[test]
    fn the_shipped_themes_parse_and_are_written_once_never_over_a_file() {
        for (name, text) in SHIPPED {
            parse(name, text).unwrap_or_else(|e| panic!("{e}"));
        }
        let home = std::env::temp_dir().join(format!("regina-themes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        install(&home).unwrap();
        assert_eq!(std::fs::read_to_string(dir(&home).join("win98.json")).unwrap(), SHIPPED[1].1);
        std::fs::write(dir(&home).join("win98.json"), GOOD).unwrap();
        install(&home).unwrap();
        assert_eq!(std::fs::read_to_string(dir(&home).join("win98.json")).unwrap(), GOOD, "the person's edit stays");
        let names: Vec<&str> = load(&home).iter().map(|t| t.id).collect();
        assert_eq!(names, ["atom-one-dark", "win98"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_edited_file_is_read_again_and_a_broken_one_is_named_not_shown() {
        let home = std::env::temp_dir().join(format!("regina-themes-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(dir(&home)).unwrap();
        std::fs::write(dir(&home).join("mine.json"), GOOD).unwrap();
        std::fs::write(dir(&home).join("broken.json"), "{").unwrap();
        std::fs::write(dir(&home).join("not a name.json"), GOOD).unwrap();
        assert_eq!(load(&home).iter().map(|t| t.id).collect::<Vec<_>>(), ["mine"]);
        assert!(problems(&home).iter().any(|p| p.contains("broken.json")));
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(dir(&home).join("mine.json"), GOOD.replace("#222222\",\"selection", "#333333\",\"selection")).unwrap();
        // Same second-and-a-bit later the stamp differs (or the content is re-read): the new colour shows.
        let t = (0..20).find_map(|_| {
            std::thread::sleep(Duration::from_millis(150));
            Some(load(&home)).filter(|v| v[0].fg == "#333333")
        });
        assert!(t.is_some(), "the edit is seen");
        let _ = std::fs::remove_dir_all(&home);
    }
}
