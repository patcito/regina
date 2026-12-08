//! The file browser's sources (docs/file-manager.md): `fileList` (a folder of the machine a terminal
//! runs on), `fileView` (a file of it, for the viewer) and `filesDo` (Share, Open, Copy Path, and
//! letting go of what was read). regina-app's `AppCore` makes the calls; this turns what it holds
//! into the screen's shapes. Text is shown as text (the view draws it in a `text`, never as markup),
//! a picture only when its bytes are one, and nothing is run.

use crate::shapes::{ContractValue, Crumb, FileEntry, FileLine, FileList, FileView};
use exact_runner::Value;
use regina_app::core::AppCore;
use regina_app::file_browser::{self as fb, Shown};

/// A row of the viewer holds at most this many characters: a line longer than that (minified code)
/// goes on over the next rows, so no row is one enormous text.
const ROW_CHARS: usize = 2000;

/// The folder a request names, without a trailing `/` (but `/` itself).
pub fn folder(dir: &str) -> String {
    let d = dir.trim_end_matches('/');
    if d.is_empty() && dir.starts_with('/') { "/".into() } else { d.to_string() }
}

pub fn empty_list(dir: &str, error: &str) -> Value {
    FileList {
        ready: !error.is_empty(),
        loading: false,
        error: error.into(),
        dir: dir.into(),
        name: fb::base(dir),
        parent: String::new(),
        crumbs: vec![],
        entries: vec![],
        more: false,
        total: 0.0,
        note: String::new(),
    }
    .to_value()
}

/// The viewer before it shows anything (the bake's answer).
pub fn empty_view() -> Value {
    FileView {
        ready: false,
        loading: false,
        error: String::new(),
        name: String::new(),
        path: String::new(),
        kind: String::new(),
        lines: vec![],
        image: String::new(),
        size: 0.0,
        shown: 0.0,
        size_text: String::new(),
        more: false,
        note: String::new(),
        open_note: String::new(),
    }
    .to_value()
}

/// What a row says under an entry's name.
fn detail(e: &fb::Entry, now: f64) -> String {
    let when = fb::when_text(e.mtime_ms, now);
    let what = if e.is_dir() {
        "Folder".to_string()
    } else if e.kind == fb::Kind::Symlink && e.target.is_empty() {
        "Broken link".to_string()
    } else if !e.is_file() {
        "Special file".to_string()
    } else {
        fb::size_text(e.size)
    };
    if when.is_empty() { what } else { format!("{what} · {when}") }
}

/// `fileList (key, dir, pages, generation, now)`: the folder as far as it is listed.
pub fn list(core: &mut AppCore, key: &str, dir: &str, pages: f64, generation: f64, now: f64) -> Value {
    let dir = folder(dir);
    if key.is_empty() || dir.is_empty() {
        return empty_list(&dir, "");
    }
    if !fb::sendable(&dir) {
        return empty_list(&dir, "This is not a path Regina can open.");
    }
    let l = core.files_list(key, &dir, pages.max(1.0) as usize, generation.max(0.0) as u64);
    let path = if l.path.is_empty() { dir.clone() } else { l.path.clone() };
    let entries: Vec<FileEntry> = l
        .entries
        .iter()
        .map(|e| {
            let p = fb::join(&path, &e.name);
            FileEntry { key: p.clone(), name: e.name.clone(), path: p, icon: e.icon().into(), detail: detail(e, now), dir: e.is_dir() && !e.lossy, file: e.is_file() && !e.lossy, lossy: e.lossy }
        })
        .collect();
    let n = entries.len();
    let note = if l.truncated {
        format!("Showing the first {} items of a larger folder.", l.total)
    } else if !l.more && l.error.is_empty() && l.pages > 0 {
        match n {
            0 => "This folder is empty.".into(),
            1 => "1 item".into(),
            n => format!("{n} items"),
        }
    } else {
        String::new()
    };
    FileList {
        ready: l.pages > 0 || !l.error.is_empty(),
        loading: l.loading,
        error: l.error.clone(),
        dir: path.clone(),
        name: fb::base(&path),
        parent: if path == "/" { String::new() } else { fb::parent(&path) },
        crumbs: fb::crumbs(&path).into_iter().map(|(name, path)| Crumb { name, path }).collect(),
        entries,
        more: l.more && l.error.is_empty(),
        total: l.total as f64,
        note,
    }
    .to_value()
}

/// The rows of the viewer: one per line, a long line over several.
fn rows(text: &str) -> Vec<FileLine> {
    let mut out = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            out.push(FileLine { n: out.len() as f64, text: String::new() });
        }
        for chunk in chars.chunks(ROW_CHARS) {
            out.push(FileLine { n: out.len() as f64, text: chunk.iter().collect() });
        }
    }
    // The text's last newline ends its last line; it starts no empty one.
    if text.ends_with('\n') {
        out.pop();
    }
    out
}

/// `fileView (key, path, want, generation)`: the file as far as it is read. A picture is read whole (up to the viewer's
/// cap), text up to `want` bytes (Show More asks for more), anything else only far enough to know its size.
pub fn view(core: &mut AppCore, key: &str, path: &str, want: f64, generation: f64) -> Value {
    let name = fb::base(path);
    let blank = |error: &str| FileView {
        ready: !error.is_empty(),
        loading: false,
        error: error.into(),
        name: name.clone(),
        path: path.into(),
        kind: String::new(),
        lines: vec![],
        image: String::new(),
        size: 0.0,
        shown: 0.0,
        size_text: String::new(),
        more: false,
        note: String::new(),
        open_note: String::new(),
    };
    if key.is_empty() || path.is_empty() {
        return blank("").to_value();
    }
    if !fb::sendable(path) {
        return blank("This is not a path Regina can open.").to_value();
    }
    let shown_as = fb::shown_as(&name);
    let want = match shown_as {
        // A picture is drawn whole: its first piece says its size, and one past the viewer's cap is not read further.
        Shown::Image => {
            let first = core.files_view(key, path, fb::READ_PIECE, generation.max(0.0) as u64);
            if first.size > 0 && first.size <= fb::VIEW_MAX { fb::VIEW_MAX } else { fb::READ_PIECE }
        }
        Shown::Text => (want.max(0.0) as u64).max(fb::VIEW_STEP),
        Shown::Other => 1,
    };
    let v = core.files_view(key, path, want, generation.max(0.0) as u64);
    let exec = core.files_entry(key, path).is_some_and(|e| e.exec);
    let mut out = blank(&v.error);
    out.ready = !v.bytes.is_empty() || v.eof || !v.error.is_empty();
    out.loading = v.loading;
    out.size = v.size as f64;
    out.size_text = fb::size_text(v.size);
    out.open_note = fb::open_refusal(&name, exec).unwrap_or_default().into();
    if !v.error.is_empty() || !out.ready {
        return out.to_value();
    }
    let have = v.bytes.len() as u64;
    let whole = v.eof || have >= v.size;
    match shown_as {
        Shown::Image if v.size > fb::VIEW_MAX => {
            out.kind = "other".into();
            out.note = format!("This picture is {}, too large to show here. Share or open it instead.", fb::size_text(v.size));
        }
        Shown::Image if !whole => out.ready = false,
        Shown::Image => match fb::image_type(&v.bytes) {
            Some(mime) => {
                out.kind = "image".into();
                out.image = format!("data:{mime};base64,{}", regina_app::transfer::b64_encode(&v.bytes));
                out.shown = have as f64;
            }
            None => {
                out.kind = "other".into();
                out.note = "This file's name says it is a picture, but it is not one the phone can show.".into();
            }
        },
        Shown::Text if fb::looks_like_text(&v.bytes) => {
            let text = fb::text_of(&v.bytes);
            out.kind = "text".into();
            out.shown = text.len() as f64;
            out.lines = rows(&text);
            out.more = !whole && have < fb::VIEW_MAX;
            if !whole {
                out.note = if have >= fb::VIEW_MAX {
                    format!("Showing the first {} of {}. Share or open the file to see all of it.", fb::size_text(have), fb::size_text(v.size))
                } else {
                    format!("Showing {} of {}.", fb::size_text(text.len() as u64), fb::size_text(v.size))
                };
            }
        }
        _ => {
            out.kind = "other".into();
            out.note = format!("{} · this kind of file is not shown here. Share it, or open it in another app.", fb::size_text(v.size));
        }
    }
    out.to_value()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_named_without_its_trailing_slash() {
        assert_eq!(folder("/a/b/"), "/a/b");
        assert_eq!(folder("/"), "/");
        assert_eq!(folder("///"), "/");
        assert_eq!(folder(""), "");
    }

    #[test]
    fn text_is_shown_a_line_a_row_and_a_long_line_over_several() {
        let r = rows("a\r\n\nb\n");
        assert_eq!(r.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["a", "", "b"]);
        let long = "x".repeat(ROW_CHARS * 2 + 3);
        let r = rows(&long);
        assert_eq!(r.len(), 3);
        assert_eq!(r[2].text.len(), 3);
        assert!(r.iter().enumerate().all(|(i, l)| l.n == i as f64));
        // Markup is text: the viewer draws it as characters.
        assert_eq!(rows("<script>alert(1)</script>")[0].text, "<script>alert(1)</script>");
    }
}
