//! The phone's file browser (docs/file-manager.md): the files of the machine a terminal runs on,
//! listed with the core's `file.list` and read with `file.read_bytes`. This module is the pure part
//! (the calls' parameters and answers, paths, sizes, times, what a file is shown as and whether it
//! may be handed to the system); `AppCore` runs the calls (core/file_browser.rs).
//!
//! Every path the app sends here is one the core gave it: a confirmed path a terminal printed (its
//! `terminal.paths` answer), a folder's entry joined to that folder, or a folder above it. Nothing is
//! typed, and nothing goes through a shell.

use serde_json::{json, Value};

/// The hello feature of a core that answers [`METHOD`].
pub const FEATURE: &str = "file_list";
/// The core call that lists one page of a folder.
pub const METHOD: &str = "file.list";
/// Entries asked for in one page.
pub const PAGE: usize = 200;
/// The longest path the app sends (the core's own limit).
pub const MAX_PATH: usize = 4096;
/// The viewer's first read of a file, and each "Show More".
pub const VIEW_STEP: u64 = 256 << 10;
/// The most of a file the viewer shows (text or a picture); past it, Share or Open hands the
/// whole file to the system instead.
pub const VIEW_MAX: u64 = 8 << 20;
/// Bytes asked for in one `file.read_bytes` (the core gives at most 1 MiB).
pub const READ_PIECE: u64 = 1 << 20;

/// What an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File,
    Symlink,
    Other,
}

/// One entry of a folder, as the core's `file.list` describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    /// What a link points to: `dir`, `file`, `other`, or `""` for one that leads nowhere.
    pub target: String,
    pub size: u64,
    pub mtime_ms: u64,
    pub mode: String,
    pub exec: bool,
    /// The name is not UTF-8: it is shown, but cannot be asked for by that name.
    pub lossy: bool,
}

impl Entry {
    /// A folder, or a link to one: opening it lists it.
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir || (self.kind == Kind::Symlink && self.target == "dir")
    }

    /// A file that can be read (a regular file, or a link to one).
    pub fn is_file(&self) -> bool {
        self.kind == Kind::File || (self.kind == Kind::Symlink && self.target == "file")
    }

    /// The symbol drawn beside it.
    pub fn icon(&self) -> &'static str {
        if self.is_dir() {
            return "symbol:icon.folder";
        }
        if self.kind == Kind::Symlink && self.target.is_empty() {
            return "symbol:link";
        }
        if !self.is_file() {
            return "symbol:circle";
        }
        match shown_as(&self.name) {
            _ if self.exec => "symbol:package",
            Shown::Image => "symbol:photo",
            Shown::Text => "symbol:article",
            Shown::Other => "symbol:document",
        }
    }
}

/// One page of a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// The folder, absolute and cleaned, as the core resolved it.
    pub path: String,
    pub entries: Vec<Entry>,
    /// The cursor of the next page, `None` after the last.
    pub next: Option<String>,
    /// Entries the core read from the folder.
    pub total: u64,
    /// The folder holds more than the core reads.
    pub truncated: bool,
}

/// Whether `path` may be sent: absolute (or `~`, `~/…`), not too long, no NUL. A path from a
/// terminal's output is untrusted text: anything else is refused before it leaves the phone.
pub fn sendable(path: &str) -> bool {
    !path.is_empty() && path.len() <= MAX_PATH && !path.contains('\0') && (path.starts_with('/') || path == "~" || path.starts_with("~/"))
}

/// `file.list`'s parameters: the folder, the cursor of the page after the last one read, and the
/// machine (`on`) of a `machine/tN` terminal.
pub fn list_params(machine: Option<&str>, path: &str, cursor: Option<&str>) -> String {
    let mut v = json!({"path": path, "limit": PAGE});
    if let Some(c) = cursor {
        v["cursor"] = c.into();
    }
    if let Some(m) = machine {
        v["on"] = m.into();
    }
    v.to_string()
}

/// `file.read_bytes`'s parameters for `len` bytes of `path` from `offset`.
pub fn read_params(machine: Option<&str>, path: &str, offset: u64, len: u64) -> String {
    let mut v = json!({"path": path, "offset": offset, "limit": len.clamp(1, READ_PIECE)});
    if let Some(m) = machine {
        v["on"] = m.into();
    }
    v.to_string()
}

/// Reads an answer of [`METHOD`].
pub fn from_list(text: &str) -> Result<Page, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let path = v["path"].as_str().ok_or("the core named no folder")?.to_string();
    let entries = v["entries"]
        .as_array()
        .ok_or("the core gave no entries")?
        .iter()
        .filter_map(|e| {
            let name = e["name"].as_str()?.to_string();
            // A name that would walk out of its folder is never one a folder holds.
            if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
                return None;
            }
            let kind = match e["kind"].as_str()? {
                "dir" => Kind::Dir,
                "file" => Kind::File,
                "symlink" => Kind::Symlink,
                _ => Kind::Other,
            };
            Some(Entry {
                name,
                kind,
                target: e["target"].as_str().unwrap_or_default().to_string(),
                size: e["size"].as_u64().unwrap_or(0),
                mtime_ms: e["mtime_ms"].as_u64().unwrap_or(0),
                mode: e["mode"].as_str().unwrap_or_default().to_string(),
                exec: e["exec"].as_bool().unwrap_or(false),
                lossy: e["lossy"].as_bool().unwrap_or(false),
            })
        })
        .collect();
    Ok(Page {
        path,
        entries,
        next: v["next"].as_str().map(str::to_string),
        total: v["total"].as_u64().unwrap_or(0),
        truncated: v["truncated"].as_bool().unwrap_or(false),
    })
}

/// The folder a path is in (`/` for `/` itself).
pub fn parent(path: &str) -> String {
    let p = path.trim_end_matches('/');
    match p.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => p[..i].to_string(),
    }
}

/// The last part of a path (`/` for the root).
pub fn base(path: &str) -> String {
    let p = path.trim_end_matches('/');
    match p.rfind('/') {
        Some(i) => p[i + 1..].to_string(),
        None if p.is_empty() => "/".into(),
        None => p.to_string(),
    }
}

/// `name` in `dir`.
pub fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// The path bar: `/` first, then each folder down to `path`, as (name, path).
pub fn crumbs(path: &str) -> Vec<(String, String)> {
    let mut out = vec![("/".to_string(), "/".to_string())];
    let mut at = String::new();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        at.push('/');
        at.push_str(part);
        out.push((part.to_string(), at.clone()));
    }
    out
}

/// A size as people read it: `0 bytes`, `512 bytes`, `1.5 KB`, `12 MB` (1000s, as Files apps show).
pub fn size_text(n: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if n < 1000 {
        return if n == 1 { "1 byte".into() } else { format!("{n} bytes") };
    }
    let mut v = n as f64 / 1000.0;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if v < 10.0 { format!("{v:.1} {}", UNITS[u]) } else { format!("{v:.0} {}", UNITS[u]) }
}

/// When a file last changed, as people read it: `just now`, `5 min ago`, `3 h ago`, else the day
/// (`2026-03-12`, UTC). Unknown (0) is `""`.
pub fn when_text(mtime_ms: u64, now_ms: f64) -> String {
    if mtime_ms == 0 {
        return String::new();
    }
    let ago = (now_ms - mtime_ms as f64).max(0.0) / 1000.0;
    if ago < 60.0 {
        return "just now".into();
    }
    if ago < 3600.0 {
        return format!("{} min ago", (ago / 60.0) as u64);
    }
    if ago < 86_400.0 {
        return format!("{} h ago", (ago / 3600.0) as u64);
    }
    let (y, m, d) = civil((mtime_ms / 86_400_000) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The calendar day of a day number since 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// How the viewer shows a file, by its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// A picture the phone draws itself (PNG, JPEG, GIF, WebP, BMP).
    Image,
    /// Text: code, logs, Markdown, settings. An SVG is text here: it is never drawn as a page.
    Text,
    /// Anything else: offered to Share or Open, never shown.
    Other,
}

fn ext(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() => e.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// How a file is shown, by its name alone (its first bytes decide for a name that does not say).
pub fn shown_as(name: &str) -> Shown {
    const IMAGES: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp"];
    const BINARY: &[&str] = &[
        "pdf", "zip", "gz", "tgz", "xz", "bz2", "zst", "7z", "rar", "tar", "jar", "apk", "aab", "ipa", "exe", "dll", "so", "dylib", "o", "a",
        "class", "wasm", "bin", "iso", "img", "dmg", "deb", "rpm", "mp3", "mp4", "m4a", "mov", "mkv", "avi", "webm", "ogg", "wav", "flac",
        "heic", "heif", "tif", "tiff", "ico", "psd", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "sqlite", "db", "ttf", "otf",
        "woff", "woff2", "pyc",
    ];
    let e = ext(name);
    if IMAGES.contains(&e.as_str()) {
        Shown::Image
    } else if BINARY.contains(&e.as_str()) {
        Shown::Other
    } else {
        Shown::Text
    }
}

/// The type of a picture's bytes, read from its signature (never from its name alone): `None` when
/// they are not a picture the viewer draws.
pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

/// Whether bytes read from the start of a file are text: UTF-8 (the read may end inside a
/// character) with no NUL and few control characters.
pub fn looks_like_text(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(64 << 10)];
    if sample.contains(&0) {
        return false;
    }
    let valid = match std::str::from_utf8(sample) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none() && sample.len() - e.valid_up_to() < 4,
    };
    let controls = sample.iter().filter(|b| **b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t' | 0x1b | 0x0c)).count();
    valid && controls * 100 <= sample.len().max(1)
}

/// The text the viewer shows of `bytes`: invalid UTF-8 replaced, and a character cut by the end of
/// the read left out (the next read starts with it).
pub fn text_of(bytes: &[u8]) -> String {
    let end = match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        Err(_) => bytes.len(),
    };
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Why a file must not be handed to the system's opener (`Open`): a program, an installer or a page
/// that would run code. `None` when it may be opened. Share and the viewer never run anything and
/// stay available.
pub fn open_refusal(name: &str, exec: bool) -> Option<&'static str> {
    const RUNS: &[&str] = &[
        "apk", "aab", "xapk", "apks", "ipa", "exe", "msi", "bat", "cmd", "com", "scr", "ps1", "vbs", "sh", "bash", "zsh", "fish", "command",
        "app", "dmg", "pkg", "deb", "rpm", "appimage", "run", "jar", "js", "mjs", "html", "htm", "xhtml", "svg", "hta", "desktop", "lnk",
    ];
    if exec {
        return Some("It is a program (it can be run): Regina does not open programs. Share it instead.");
    }
    if RUNS.contains(&ext(name).as_str()) {
        return Some("Regina does not open programs, installers or web pages. Share it instead.");
    }
    None
}

/// What a failed call says to the person.
pub fn explain(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("cannot be read by this core") || lower.contains("permission denied") {
        "Permission denied: this machine's user cannot read it.".into()
    } else if lower.contains("does not exist") || lower.contains("no such file") || lower.contains("not found") {
        "It is not there any more.".into()
    } else if lower.contains("did not answer in time") || lower.contains("slow or hung") {
        "The folder did not answer in time (a slow or unreachable disk). Pull down to try again.".into()
    } else if lower.contains("too many") {
        "The machine is busy. Pull down to try again.".into()
    } else if lower.contains("unknown method") || lower.contains("has no file.list") {
        "This machine's Regina core is too old to list folders. Update it to browse its files.".into()
    } else if lower.contains("not a folder") {
        "It is a file, not a folder.".into()
    } else if lower.contains("not connected") || lower.contains("notconnected") {
        "Not connected to the host.".into()
    } else {
        error.trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_answer_is_read_and_names_that_leave_the_folder_are_dropped() {
        let text = r#"{"path":"/w","parent":"/","next":"f/b","total":5,"truncated":false,"entries":[
            {"name":"src","kind":"dir","target":"","size":0,"mtime_ms":1,"mode":"rwxr-xr-x","exec":false,"lossy":false},
            {"name":"ln","kind":"symlink","target":"dir","size":0,"mtime_ms":1,"mode":"rwxr-xr-x","exec":false,"lossy":false},
            {"name":"run.sh","kind":"file","target":"","size":10,"mtime_ms":2,"mode":"rwxr-xr-x","exec":true,"lossy":false},
            {"name":"../etc","kind":"dir","target":"","size":0,"mtime_ms":1,"mode":"","exec":false,"lossy":false},
            {"name":"..","kind":"dir","target":"","size":0,"mtime_ms":1,"mode":"","exec":false,"lossy":false}]}"#;
        let p = from_list(text).unwrap();
        assert_eq!(p.path, "/w");
        assert_eq!(p.next.as_deref(), Some("f/b"));
        assert_eq!(p.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["src", "ln", "run.sh"]);
        assert!(p.entries[1].is_dir() && p.entries[1].icon() == "symbol:icon.folder");
        assert!(p.entries[2].exec && p.entries[2].is_file());
        assert!(from_list("{").is_err());
    }

    #[test]
    fn only_absolute_paths_within_the_limit_are_sent() {
        assert!(sendable("/a b/c"));
        assert!(sendable("~/x") && sendable("~"));
        for bad in ["", "rel", "./a", "~root/x", "/a\0b", "sftp://h/x", "-rf"] {
            assert!(!sendable(bad), "{bad:?}");
        }
        assert!(!sendable(&format!("/{}", "x".repeat(MAX_PATH))));
        assert!(sendable(&format!("/{}", "x".repeat(MAX_PATH - 1))));
    }

    #[test]
    fn the_calls_name_the_machine_and_the_cursor() {
        let v: Value = serde_json::from_str(&list_params(Some("vps"), "/srv", Some("f/a"))).unwrap();
        assert_eq!(v, json!({"path": "/srv", "limit": PAGE, "cursor": "f/a", "on": "vps"}));
        let v: Value = serde_json::from_str(&list_params(None, "/", None)).unwrap();
        assert_eq!(v, json!({"path": "/", "limit": PAGE}));
        let v: Value = serde_json::from_str(&read_params(None, "/a", 5, 10 << 20)).unwrap();
        assert_eq!(v["limit"], READ_PIECE, "never more than a piece");
    }

    #[test]
    fn paths_walk_up_and_the_bar_names_each_folder() {
        assert_eq!(parent("/a/b/c"), "/a/b");
        assert_eq!(parent("/a"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(base("/a/b c"), "b c");
        assert_eq!(base("/"), "/");
        assert_eq!(join("/", "x"), "/x");
        assert_eq!(join("/a/", "x"), "/a/x");
        assert_eq!(crumbs("/home/dev"), vec![("/".into(), "/".into()), ("home".into(), "/home".into()), ("dev".into(), "/home/dev".into())]);
        assert_eq!(crumbs("/"), vec![("/".to_string(), "/".to_string())]);
    }

    #[test]
    fn sizes_and_times_read_as_people_say_them() {
        assert_eq!(size_text(0), "0 bytes");
        assert_eq!(size_text(1), "1 byte");
        assert_eq!(size_text(999), "999 bytes");
        assert_eq!(size_text(1500), "1.5 KB");
        assert_eq!(size_text(12_300_000), "12 MB");
        let now = 1_800_000_000_000.0;
        assert_eq!(when_text(0, now), "");
        assert_eq!(when_text(1_800_000_000_000 - 10_000, now), "just now");
        assert_eq!(when_text(1_800_000_000_000 - 5 * 60_000, now), "5 min ago");
        assert_eq!(when_text(1_800_000_000_000 - 3 * 3_600_000, now), "3 h ago");
        assert_eq!(when_text(1_773_316_800_000, now), "2026-03-12");
    }

    #[test]
    fn what_a_file_is_shown_as_and_what_is_never_opened() {
        assert_eq!(shown_as("a.PNG"), Shown::Image);
        assert_eq!(shown_as("x.svg"), Shown::Text, "an SVG is shown as its text, never drawn as a page");
        assert_eq!(shown_as("notes.md"), Shown::Text);
        assert_eq!(shown_as("Makefile"), Shown::Text);
        assert_eq!(shown_as("a.pdf"), Shown::Other);
        assert_eq!(image_type(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(image_type(b"<svg>"), None);
        assert!(looks_like_text("héllo\n".as_bytes()));
        assert!(looks_like_text(&"é".as_bytes()[..1]), "a read that ends inside a character");
        assert!(!looks_like_text(b"\x7fELF\x02\x01\x01\0\0"));
        assert_eq!(text_of(&"aé".as_bytes()[..2]), "a");
        assert!(open_refusal("app.apk", false).is_some());
        assert!(open_refusal("page.HTML", false).is_some());
        assert!(open_refusal("tool", true).is_some(), "an execute bit is a program");
        assert!(open_refusal("report.pdf", false).is_none());
    }

    #[test]
    fn errors_say_what_happened() {
        assert!(explain("/x cannot be read by this core's user").starts_with("Permission denied"));
        assert!(explain("the folder did not answer in time (a slow or hung mount); ask again later").contains("did not answer"));
        assert!(explain("unknown method \"file.list\"").contains("too old"));
        assert!(explain("/x does not exist").contains("not there"));
    }
}
