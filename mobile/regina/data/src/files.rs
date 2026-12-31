//! The file browser's sources (docs/file-manager.md): `fileList` (a folder of the machine a terminal
//! runs on), `fileView` (a file of it, for the viewer) and `filesDo` (Share, Open, Copy Path, and
//! letting go of what was read). regina-app's `AppCore` makes the calls; this turns what it holds
//! into the screen's shapes. Text is shown as text (the view draws it in a `text`, never as markup),
//! a picture only when its bytes are one, and nothing is run.

use crate::shapes::{ContractValue, Crumb, FileEntry, FileLine, FileList, FileView};
use exact_data_seam::Value;
use regina_app::core::AppCore;
use regina_app::file_browser::{self as fb, Shown};

/// A row of the viewer holds at most this many characters: a line longer than that (minified code)
/// goes on over the next rows, so no row is one enormous text.
const ROW_CHARS: usize = 2000;

/// The last answer of each source and what it was made from. The sources are asked again on every tick (once a second)
/// while the browser is open; while nothing they show changed, the answer made before is given again rather than made
/// once more: a folder of thousands of rows, or a picture of 8 MB as a `data:` URL, is not rebuilt every second.
#[derive(Default)]
pub struct Memo {
    list: Option<(String, Value)>,
    view: Option<(String, Value)>,
}

fn memo(slot: &mut Option<(String, Value)>, sig: String, make: impl FnOnce() -> Value) -> Value {
    if let Some((_, v)) = slot.as_ref().filter(|(s, _)| *s == sig) {
        return v.clone();
    }
    let v = make();
    *slot = Some((sig, v.clone()));
    v
}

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
pub fn list(core: &mut AppCore, memo_of: &mut Memo, key: &str, dir: &str, pages: f64, generation: f64, now: f64) -> Value {
    crate::terminal::clear_pending_browse(key);
    let dir = folder(dir);
    if key.is_empty() || dir.is_empty() {
        return empty_list(&dir, "");
    }
    if !fb::sendable(&dir) {
        return empty_list(&dir, "This is not a path Regina can open.");
    }
    let l = core.files_list(key, &dir, pages.max(1.0) as usize, generation.max(0.0) as u64);
    // What the rows show: the listing as far as it is read (it only grows within a generation), and the minute for "5 min ago".
    let sig = format!(
        "{key}\0{dir}\0{generation}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
        l.path,
        l.entries.len(),
        l.pages,
        l.more,
        l.loading,
        l.error,
        l.total,
        l.truncated,
        (now / 60_000.0).floor()
    );
    memo(&mut memo_of.list, sig, || list_value(&l, &dir, now))
}

fn list_value(l: &regina_app::core::Listing, dir: &str, now: f64) -> Value {
    let path = if l.path.is_empty() { dir.to_string() } else { l.path.clone() };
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
        // The core stops reading a folder at its cap in the order the disk gives: these are some of its items, not the first by name.
        format!("Showing {} items of a larger folder: some are not listed.", l.total)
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
pub fn view(core: &mut AppCore, memo_of: &mut Memo, key: &str, path: &str, want: f64, generation: f64) -> Value {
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
        Shown::Video | Shown::Other => 1,
    };
    let v = core.files_view(key, path, want, generation.max(0.0) as u64);
    let exec = core.files_entry(key, path).is_some_and(|e| e.exec);
    // What the viewer shows changes only with what was read of the file (and what was asked for).
    let sig = format!("{key}\0{path}\0{want}\0{generation}\0{}\0{}\0{}\0{}\0{}\0{exec}", v.bytes.len(), v.size, v.eof, v.loading, v.error);
    memo(&mut memo_of.view, sig, || view_value(blank(&v.error), &v, shown_as, &name, exec))
}

/// The viewer's answer for what was read of a file.
fn view_value(mut out: FileView, v: &regina_app::core::Viewing, shown_as: Shown, name: &str, exec: bool) -> Value {
    out.ready = !v.bytes.is_empty() || v.eof || !v.error.is_empty();
    out.loading = v.loading;
    out.size = v.size as f64;
    out.size_text = fb::size_text(v.size);
    out.open_note = fb::open_refusal(name, exec).unwrap_or_default().into();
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
            // Its header claims more pixels than a phone can decode (or cannot be read): never handed to the decoder.
            Some(_) if !fb::image_fits(&v.bytes) => {
                out.kind = "other".into();
                out.note = match fb::image_size(&v.bytes) {
                    Some((w, h)) => format!("This picture is {w} x {h} pixels, too large to show here. Share or open it instead."),
                    None => "This picture's size cannot be read, so it is not shown here. Share or open it instead.".into(),
                };
            }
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
        Shown::Video => {
            out.kind = "video".into();
        }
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

    /// A source asked again with nothing new to show gives the answer it made before; anything new makes it again.
    #[test]
    fn an_answer_is_made_again_only_when_what_it_shows_changed() {
        let mut slot = None;
        let mut made = 0;
        let mut ask = |sig: &str, made: &mut i32| memo(&mut slot, sig.into(), || {
            *made += 1;
            Value::str(sig)
        });
        assert_eq!(ask("a", &mut made).as_str(), Some("a"));
        assert_eq!(ask("a", &mut made).as_str(), Some("a"));
        assert_eq!(made, 1);
        assert_eq!(ask("b", &mut made).as_str(), Some("b"));
        assert_eq!(made, 2);
    }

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
