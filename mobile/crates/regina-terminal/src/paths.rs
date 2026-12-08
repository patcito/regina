//! File paths a program printed, as links to the file manager (docs/file-links.md).
//!
//! A path is only a *candidate* here: [`find`] picks out what reads like one in a line's text
//! (absolute, `~/`, `./`, `../`, or a relative `dir/file.ext`), and the session asks the core of the
//! terminal's machine whether it exists there (`terminal.paths`). Only the ones that do become links,
//! so a slash in prose (`and/or`, `1/2`, `origin/main`) never underlines, and neither does a path
//! that is not on that machine.
//!
//! What counts as a candidate:
//! - it starts at the start of the text, after a blank, or after one of `( [ { < = , :` and a quote;
//! - absolute (`/a`), home (`~/a`, `~`-only is not), `./a` and `../a` forms, and bare relative ones
//!   whose last part has a file extension with a letter in it (`src/lib.rs`, not `a/b` or `1.2/1.3`);
//! - a space belongs to it only inside quotes (`"/a b/c"`, `'~/My Files'`) or escaped (`/a\ b`);
//! - trailing `. , ) ] : ; ! ?` and quotes are the sentence's; a `)` or `]` it opened stays;
//! - a `:line`, `:line:col` or `:first-last` suffix is dropped from what is checked and opened;
//! - never inside a URL, never with `://`, `$`, `*`, `?`, braces or a backtick (variables, globs).
//!
//! Lines wrapped over several rows (by the terminal, or by an agent writing up to the edge) are
//! joined the way wrapped URLs are ([`crate::selection`]), so a long path is one link.

use crate::selection::{Point, Rows};
use crate::urls;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Paths asked in one `terminal.paths` call (the core's own cap is 64).
pub const MAX_ASK: usize = 32;
/// How long a path the core confirmed stays a link before it is asked again (the folder a relative
/// path is resolved in can change).
pub const EXISTS_TTL: Duration = Duration::from_secs(60);
/// How long a path the core did not find is not asked again.
pub const MISSING_TTL: Duration = Duration::from_secs(20);
/// An unanswered question is asked again after this long.
pub const ASK_TTL: Duration = Duration::from_secs(5);
/// The screen must have been still this long before its paths are asked: typing never asks.
pub const SETTLE: Duration = Duration::from_millis(250);
/// The most rows one wrapped line is followed over.
const LINE_ROWS: u64 = 64;
/// Candidates remembered at most (the oldest answers go first).
const KNOWN_MAX: usize = 2048;

/// A path the core confirmed: where it is and whether it is a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathInfo {
    /// The absolute path on the terminal's machine.
    pub abs: String,
    /// A folder (opened as it is); a file is shown in its folder.
    pub dir: bool,
}

#[derive(Clone, Debug)]
enum Known {
    Exists(PathInfo, Instant),
    Missing(Instant),
    Asked(Instant),
}

/// What is known of one candidate path now (a Ctrl+click on it says which).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathState {
    /// The core confirmed it (a link).
    Confirmed(PathInfo),
    /// The core said it is not there (or the question failed).
    Missing,
    /// Asked, not answered yet.
    Asked,
    /// Never asked (the screen has not been still yet).
    Unknown,
}

/// What a session knows about the paths on its screen.
#[derive(Debug, Default)]
pub struct PathLinks {
    known: HashMap<String, Known>,
    /// The frame generation last seen, and when it changed.
    seen: Option<(u64, Instant)>,
    /// The generation whose screen was last asked about.
    asked_gen: Option<u64>,
}

impl PathLinks {
    /// The confirmed path a candidate names, while the answer is fresh.
    pub fn confirmed(&self, candidate: &str, now: Instant) -> Option<&PathInfo> {
        match self.known.get(candidate) {
            Some(Known::Exists(info, at)) if now.saturating_duration_since(*at) < EXISTS_TTL => Some(info),
            _ => None,
        }
    }

    /// What is known of `candidate` now.
    pub fn state(&self, candidate: &str, now: Instant) -> PathState {
        match self.known.get(candidate) {
            Some(Known::Exists(info, at)) if now.saturating_duration_since(*at) < EXISTS_TTL => PathState::Confirmed(info.clone()),
            Some(Known::Missing(_)) => PathState::Missing,
            Some(Known::Asked(_)) => PathState::Asked,
            _ => PathState::Unknown,
        }
    }

    /// Whether any path is a link now (else the frame skips looking for them).
    pub fn any_confirmed(&self) -> bool {
        self.known.values().any(|k| matches!(k, Known::Exists(..)))
    }

    /// The confirmed path whose absolute form is `abs` (a `:line:col` after it, as a link carries it,
    /// is passed over).
    pub fn by_abs(&self, abs: &str) -> Option<&PathInfo> {
        let bare = strip_line_suffix(abs);
        let abs = if self.known.values().any(|k| matches!(k, Known::Exists(i, _) if i.abs == abs)) { abs } else { bare };
        self.known.values().find_map(|k| match k {
            Known::Exists(info, _) if info.abs == abs => Some(info),
            _ => None,
        })
    }

    /// The candidates of `found` to ask the core about now: the screen (frame `generation`) has been
    /// still for [`SETTLE`], and each is neither known nor asked recently. Marks them asked.
    pub fn to_ask(&mut self, generation: u64, now: Instant, found: impl FnOnce() -> Vec<String>) -> Vec<String> {
        match self.seen {
            Some((g, _)) if g == generation => {}
            _ => {
                self.seen = Some((generation, now));
                return Vec::new();
            }
        }
        let still = self.seen.is_some_and(|(_, at)| now.saturating_duration_since(at) >= SETTLE);
        if !still || self.asked_gen == Some(generation) {
            return Vec::new();
        }
        self.asked_gen = Some(generation);
        let mut out = Vec::new();
        for c in found() {
            if out.len() >= MAX_ASK {
                // The rest waits for the next still screen.
                self.asked_gen = None;
                break;
            }
            let fresh = match self.known.get(&c) {
                Some(Known::Exists(_, at)) => now.saturating_duration_since(*at) < EXISTS_TTL,
                Some(Known::Missing(at)) => now.saturating_duration_since(*at) < MISSING_TTL,
                Some(Known::Asked(at)) => now.saturating_duration_since(*at) < ASK_TTL,
                None => false,
            };
            if !fresh && !out.contains(&c) {
                out.push(c);
            }
        }
        if self.known.len() + out.len() > KNOWN_MAX {
            self.known.retain(|_, k| matches!(k, Known::Exists(..)));
            if self.known.len() + out.len() > KNOWN_MAX {
                self.known.clear();
            }
        }
        for c in &out {
            self.known.insert(c.clone(), Known::Asked(now));
        }
        out
    }

    /// The core's answer: each asked candidate and where it is, `None` when it does not exist there.
    /// Answers whether a link appeared or went (the frame is drawn again).
    pub fn answer(&mut self, answers: Vec<(String, Option<PathInfo>)>, now: Instant) -> bool {
        let mut changed = false;
        for (c, info) in answers {
            let was = matches!(self.known.get(&c), Some(Known::Exists(..)));
            changed |= was != info.is_some();
            self.known.insert(c, info.map_or(Known::Missing(now), |i| Known::Exists(i, now)));
        }
        changed
    }

    /// A question that failed (a core without `terminal.paths`, a lost line): asked again later.
    pub fn failed(&mut self, asked: &[String], now: Instant) {
        for c in asked {
            self.known.insert(c.clone(), Known::Missing(now));
        }
    }
}

/// The candidate paths in a line's cells (a row, or rows of a wrapped line joined): (first cell, last
/// cell, the path to check and open, without quotes, escapes or a line suffix).
pub fn find(cells: &[&str]) -> Vec<(usize, usize, String, String)> {
    if !cells.iter().any(|c| c.contains('/')) {
        return Vec::new();
    }
    let mut chars: Vec<char> = Vec::new();
    let mut at: Vec<usize> = Vec::new();
    for (i, c) in cells.iter().enumerate() {
        // A wide character's tail (the empty cell after it) is no blank: `/home/u/日本/x` is one path.
        if c.is_empty() && i > 0 && cells[i - 1].chars().last().is_some_and(is_wide) {
            continue;
        }
        let s = if c.is_empty() { " " } else { c };
        for ch in s.chars() {
            chars.push(ch);
            at.push(i);
        }
    }
    let urls: Vec<(usize, usize)> = urls::find_spans(cells).into_iter().map(|(a, b, _)| (a, b)).collect();
    let in_url = |a: usize, b: usize| urls.iter().any(|(ua, ub)| a <= *ub && b >= *ua);
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !starts_token(&chars, i) {
            i += 1;
            continue;
        }
        // A quoted path: everything up to the same quote, spaces and all.
        if matches!(chars[i], '"' | '\'') {
            let q = chars[i];
            if let Some(len) = chars[i + 1..].iter().position(|c| *c == q) {
                let (s, e) = (i + 1, i + 1 + len);
                let text: String = chars[s..e].iter().collect();
                if let Some((target, line)) = candidate(&text, true) {
                    if e > s && !in_url(at[s], at[e - 1]) {
                        out.push((at[s], at[e - 1], target, line));
                    }
                    i = e + 1;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        // An unquoted one: path characters, and a space only right after a backslash.
        let s = i;
        let mut e = i;
        let mut text = String::new();
        while e < chars.len() {
            let c = chars[e];
            if c == '\\' && chars.get(e + 1) == Some(&' ') {
                text.push(' ');
                e += 2;
            } else if is_path_char(c) {
                text.push(c);
                e += 1;
            } else {
                break;
            }
        }
        // The sentence's punctuation after it, and a bracket it did not open.
        while e > s {
            let c = chars[e - 1];
            let opened = |o: char, cl: char| text.chars().filter(|x| *x == o).count() >= text.chars().filter(|x| *x == cl).count();
            let trailing = matches!(c, '.' | ',' | ':' | ';' | '!' | '?' | '\'' | '"')
                || (c == ')' && !opened('(', ')'))
                || (c == ']' && !opened('[', ']'));
            if !trailing || (e >= 2 && chars[e - 2] == '\\') {
                break;
            }
            e -= 1;
            text.pop();
        }
        if e > s
            && let Some((target, line)) = candidate(&text, false)
            && !in_url(at[s], at[e - 1])
        {
            out.push((at[s], at[e - 1], target, line));
        }
        i = e.max(i + 1);
    }
    out
}

/// Whether a candidate may start at `i`: at the text's start, after a blank, an opening bracket, a
/// quote, `=`, `,` or `:` (`--out=/a`, `path:/a`), and not in the middle of a word.
fn starts_token(chars: &[char], i: usize) -> bool {
    let c = chars[i];
    if !(c == '/' || c == '~' || c == '.' || c == '"' || c == '\'' || c.is_alphanumeric() || c == '_') {
        return false;
    }
    match i.checked_sub(1).map(|p| chars[p]) {
        None => true,
        Some(p) => p.is_whitespace() || "([{<\"'=,:`".contains(p) || opens_before(p),
    }
}

/// What an agent's or a TUI's output puts right before a path besides a blank: typographic quotes and
/// brackets (`“/a/b”`, `«/a»`, `「/a」`), a bullet or an arrow (`•/a`, `→/a`), and box-drawing borders
/// (`│/home/x│` in Claude Code's and Gemini's boxes, U+2500 to U+259F).
fn opens_before(p: char) -> bool {
    matches!(p as u32, 0x2500..=0x259F) || "“‘„‚«‹「『【〔（［｛•‣◦▸▹►→⇒⎿·—–".contains(p)
}

/// A character a terminal draws two columns wide (East Asian wide and full-width, emoji): the cell
/// after it is its tail.
fn is_wide(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD)
}

/// Characters an unquoted path is made of.
fn is_path_char(c: char) -> bool {
    c.is_alphanumeric() || "-._~/+@%=,:#!;()".contains(c)
}

/// The path `text` names when it reads like one (see the module's rules), and its line suffix
/// (`:12:3`, or `""`) apart.
fn candidate(text: &str, quoted: bool) -> Option<(String, String)> {
    if text.is_empty() || text.contains("://") || text.chars().any(|c| c.is_control() || "$*?{}`<>|\\".contains(c)) {
        return None;
    }
    if !quoted && text.contains(' ') && !text.contains('/') {
        return None;
    }
    let path = strip_line_suffix(text).trim_end_matches(':');
    let line = text[path.len()..].trim_end_matches(':').to_string();
    if !path.contains('/') {
        return None;
    }
    let rooted = path.starts_with('/') || path.starts_with("~/") || path.starts_with("./") || path.starts_with("../");
    if rooted {
        // Never a lone `/`, `//x`, `./`, or slashes and dots only.
        if path.starts_with("//") || path.chars().all(|c| c == '/' || c == '.' || c == '~') {
            return None;
        }
        return Some((path.to_string(), line));
    }
    if quoted {
        return None;
    }
    // A bare relative path: `dir/file.ext`, with an extension that has a letter, and no part empty.
    let last = path.rsplit('/').next().unwrap_or_default();
    let ext = last.rsplit_once('.');
    let has_ext = ext.is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty() && ext.chars().any(|c| c.is_alphabetic()) && ext.chars().all(|c| c.is_alphanumeric()));
    if !has_ext || path.split('/').any(str::is_empty) || path.starts_with('-') {
        return None;
    }
    Some((path.to_string(), line))
}

/// `text` without a trailing `:line`, `:line:col` or `:first-last`.
fn strip_line_suffix(text: &str) -> &str {
    let mut t = text.trim_end_matches(':');
    for _ in 0..2 {
        match t.rsplit_once(':') {
            Some((head, tail)) if !head.is_empty() && !tail.is_empty() && tail.split('-').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) && tail.split('-').count() <= 2 => t = head,
            _ => break,
        }
    }
    t
}

/// The candidate paths on rows `first..=last` of `rows`, a wrapped line followed over its rows (also
/// above `first` and below `last`): (first cell, last cell, path to check), each once.
pub fn spans(rows: &dyn Rows, first: u64, last: u64) -> Vec<(Point, Point, String, String)> {
    let cols = rows.cols().max(1) as usize;
    let mut out = Vec::new();
    let mut start = first;
    while start > 0 && first - start < LINE_ROWS && crate::selection::url_continues(rows, start - 1) {
        start -= 1;
    }
    let mut r = start;
    while r <= last {
        let mut end = r;
        while end - r < LINE_ROWS && crate::selection::url_continues(rows, end) {
            end += 1;
        }
        let mut text: Vec<String> = Vec::new();
        let mut points: Vec<Point> = Vec::new();
        for row in r..=end {
            let Some((cells, _)) = rows.row(row) else { break };
            for (c, s) in cells.into_iter().take(cols).enumerate() {
                points.push(Point::new(row, c as u16));
                text.push(s);
            }
        }
        let refs: Vec<&str> = text.iter().map(String::as_str).collect();
        for (a, b, path, line) in find(&refs) {
            out.push((points[a], points[b], path, line));
        }
        r = end + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(s: &str) -> Vec<String> {
        s.chars().map(|c| if c == ' ' { String::new() } else { c.to_string() }).collect()
    }

    fn paths(s: &str) -> Vec<String> {
        let c = cells(s);
        find(&c.iter().map(String::as_str).collect::<Vec<_>>()).into_iter().map(|(_, _, p, _)| p).collect()
    }

    fn spans_of(s: &str) -> Vec<(usize, usize, String)> {
        let c = cells(s);
        find(&c.iter().map(String::as_str).collect::<Vec<_>>()).into_iter().map(|(a, b, p, _)| (a, b, p)).collect()
    }

    #[test]
    fn the_forms_a_path_takes() {
        assert_eq!(paths("ls /home/user/regina-viewport-shots/"), vec!["/home/user/regina-viewport-shots/"]);
        assert_eq!(paths("saved /home/user/x/y.png"), vec!["/home/user/x/y.png"]);
        assert_eq!(paths("cd ~/foo"), vec!["~/foo"]);
        assert_eq!(paths("./rel/file and ../up/x"), vec!["./rel/file", "../up/x"]);
        assert_eq!(paths("edit src/lib.rs now"), vec!["src/lib.rs"]);
        assert_eq!(paths("--out=/tmp/a.txt"), vec!["/tmp/a.txt"]);
        assert_eq!(spans_of("see /etc/hosts"), vec![(4, 13, "/etc/hosts".into())]);
    }

    #[test]
    fn wide_characters_are_part_of_a_path() {
        // 日 and 本 each take two cells (their tail is an empty cell): one path, its cells true.
        let row: Vec<String> = "ls /home/u/"
            .chars()
            .map(|c| if c == ' ' { String::new() } else { c.to_string() })
            .chain(["日", "", "本", "", "/", "x", ".", "t", "x", "t"].map(String::from))
            .collect();
        let found = find(&row.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(found.into_iter().map(|(a, b, p, _)| (a, b, p)).collect::<Vec<_>>(), vec![(3, 20, "/home/u/日本/x.txt".into())]);
        // A blank after an accented (narrow) letter still ends a word.
        assert_eq!(paths("café /x/y"), vec!["/x/y"]);
    }

    #[test]
    fn trailing_punctuation_is_the_sentences() {
        assert_eq!(paths("Wrote /tmp/a.txt."), vec!["/tmp/a.txt"]);
        assert_eq!(paths("(see /tmp/a.txt), then"), vec!["/tmp/a.txt"]);
        assert_eq!(paths("[/tmp/a]"), vec!["/tmp/a"]);
        assert_eq!(paths("at /tmp/a.txt: done; /b/c; /d/e!"), vec!["/tmp/a.txt", "/b/c", "/d/e"]);
        assert_eq!(paths("open /srv/f(1).txt."), vec!["/srv/f(1).txt"], "a bracket the path opened stays");
        assert_eq!(spans_of("x /a/b."), vec![(2, 5, "/a/b".into())]);
    }

    #[test]
    fn quotes_and_escapes_carry_spaces() {
        assert_eq!(paths("\"/home/u/My Files/a b.txt\" was saved"), vec!["/home/u/My Files/a b.txt"]);
        assert_eq!(paths("'~/Library/Application Support/x'"), vec!["~/Library/Application Support/x"]);
        assert_eq!(paths("cp /home/u/My\\ Files/a.txt ."), vec!["/home/u/My Files/a.txt"]);
        // Unquoted, a space ends the path (what follows is a candidate of its own, which the core rules out).
        assert_eq!(paths("/home/u/My Files/a.txt"), vec!["/home/u/My", "Files/a.txt"]);
        // The span of a quoted path is its text, without the quotes.
        assert_eq!(spans_of("'/a b/c'"), vec![(1, 6, "/a b/c".into())]);
        // A quoted phrase that is no path is passed over, and what follows is still read.
        assert_eq!(paths("\"hello there\" /x/y"), vec!["/x/y"]);
    }

    #[test]
    fn a_line_suffix_is_not_part_of_the_path() {
        assert_eq!(paths("src/session.rs:42:7: warning"), vec!["src/session.rs"]);
        assert_eq!(paths("/a/b.rs:42"), vec!["/a/b.rs"]);
        assert_eq!(paths("/a/b.rs:3-9"), vec!["/a/b.rs"]);
        // The link still covers the suffix as printed, so the whole thing underlines.
        assert_eq!(spans_of("/a/b.rs:42:7"), vec![(0, 11, "/a/b.rs".into())]);
        // The suffix is kept apart, for an editor that jumps to the line.
        let c = cells("/a/b.rs:42:7: x");
        assert_eq!(find(&c.iter().map(String::as_str).collect::<Vec<_>>())[0].3, ":42:7");
    }

    #[test]
    fn slashes_that_are_no_paths() {
        for not in [
            "and/or", "a/b", "1/2", "12/08/2026", "origin/main", "refs/heads/feature", "feature/x-y", "1.2/1.3", ">=1.0/<2.0",
            "https://example.com/a/b.txt", "http://x.example/y", "see //comment", "$HOME/x", "src/*.rs", "~", "/", "./", "a//b.rs",
            "TCP/IP", "50/50", "km/h", "w/o", "I/O", "x=a/b", "{a,b}/c.rs",
        ] {
            assert!(paths(not).is_empty(), "{not:?}: {:?}", paths(not));
        }
        // Inside a URL, never a path of its own.
        assert!(paths("https://example.com/home/u/a.txt").is_empty());
        // An agent writes paths in backticks: still one.
        assert_eq!(paths("Saved to `/home/u/x.png`."), vec!["/home/u/x.png"]);
        // A path in markdown's link target is still one.
        assert_eq!(paths("[notes](docs/notes.md)"), vec!["docs/notes.md"]);
    }

    /// The forms an agent's markdown output takes (Claude Code, Gemini, Codex): inline code, bullets, a
    /// directory with its trailing slash, the whole row, punctuation right after it, typographic quotes,
    /// box-drawing borders right against it.
    #[test]
    fn paths_in_an_agents_output() {
        let shots = "/home/pat/regina-viewport-shots/";
        for (row, want) in [
            ("Screenshots are in `/home/pat/regina-viewport-shots/` now.", shots),
            ("The screenshots were saved to /home/pat/regina-viewport-shots/, one per screen.", shots),
            ("/home/pat/regina-viewport-shots/", shots),
            ("  - /home/pat/regina-viewport-shots/phone-dark.png", "/home/pat/regina-viewport-shots/phone-dark.png"),
            ("- /home/pat/x/y.png", "/home/pat/x/y.png"),
            ("* /home/pat/x/y.jpeg", "/home/pat/x/y.jpeg"),
            ("1. /home/pat/x/report.pdf", "/home/pat/x/report.pdf"),
            ("(see /home/pat/regina-viewport-shots/)", shots),
            ("saved: /home/pat/regina-viewport-shots/:", shots),
            ("in /home/pat/regina-viewport-shots/; done", shots),
            ("“/home/pat/regina-viewport-shots/”", shots),
            ("‘/home/pat/x/a.txt’", "/home/pat/x/a.txt"),
            ("«/home/pat/x/a.txt»", "/home/pat/x/a.txt"),
            ("│/home/pat/regina-viewport-shots/│", shots),
            ("│ /home/pat/regina-viewport-shots/ │", shots),
            ("╭─/home/pat/x/a.md─╮", "/home/pat/x/a.md"),
            ("  ⎿  Wrote /home/pat/x/notes.md", "/home/pat/x/notes.md"),
            ("● Saved to ~/regina-viewport-shots/", "~/regina-viewport-shots/"),
            ("→/home/pat/x/a.log", "/home/pat/x/a.log"),
        ] {
            assert_eq!(paths(row), vec![want.to_string()], "{row:?}");
        }
        // Raw markdown bold is a glob's `*`: never a path's start (`src/**/x.rs` must not link `/x.rs`).
        assert!(paths("**/home/pat/x/a.log**").is_empty());
        assert!(paths("src/**/x.rs").is_empty());
        // The cells of a bullet's path are the path's, the dash and the blank are not.
        assert_eq!(spans_of("- /a/b.png"), vec![(2, 9, "/a/b.png".into())]);
        // Mid-word slashes in prose are still no paths, a border or a quote does not change that.
        assert!(paths("│ and/or 1/2 │").is_empty());
        assert!(paths("“TCP/IP”").is_empty());
    }

    struct Text(Vec<(Vec<String>, bool)>, u16);

    impl Rows for Text {
        fn cols(&self) -> u16 {
            self.1
        }
        fn row(&self, row: u64) -> Option<(Vec<String>, bool)> {
            self.0.get(row as usize).cloned()
        }
    }

    fn text(cols: u16, lines: &[(&str, bool)]) -> Text {
        Text(
            lines
                .iter()
                .map(|(l, w)| {
                    let mut c = cells(l);
                    c.resize(cols as usize, String::new());
                    (c, *w)
                })
                .collect(),
            cols,
        )
    }

    #[test]
    fn a_path_wrapped_over_rows_is_one() {
        // Soft-wrapped by the terminal.
        let t = text(10, &[("/home/user", true), ("/shots/a.p", true), ("ng done", false)]);
        assert_eq!(spans(&t, 1, 1), vec![(Point::new(0, 0), Point::new(2, 1), "/home/user/shots/a.png".into(), String::new())]);
        // Hard-wrapped at the edge by a program that moves the cursor itself (an agent): the row is full of
        // path characters and the next one goes on with them.
        let t = text(10, &[("see /home/", false), ("user/x.txt", false), ("", false)]);
        assert_eq!(spans(&t, 0, 2), vec![(Point::new(0, 4), Point::new(1, 9), "/home/user/x.txt".into(), String::new())]);
        // Rows that end short are separate lines.
        let t = text(10, &[("/a/b", false), ("/c/d", false)]);
        assert_eq!(spans(&t, 0, 1).len(), 2);
    }

    #[test]
    fn questions_wait_for_a_still_screen_and_are_not_repeated() {
        let mut p = PathLinks::default();
        let t0 = Instant::now();
        let found = || vec!["/a".to_string(), "~/b".to_string()];
        assert!(p.to_ask(1, t0, found).is_empty(), "first sight of a screen");
        assert!(p.to_ask(1, t0 + Duration::from_millis(100), found).is_empty(), "not still yet");
        assert!(p.to_ask(2, t0 + Duration::from_millis(400), found).is_empty(), "it changed (typing): wait again");
        let t1 = t0 + Duration::from_millis(400) + SETTLE;
        assert_eq!(p.to_ask(2, t1, found), vec!["/a".to_string(), "~/b".to_string()]);
        assert!(p.to_ask(2, t1 + SETTLE, found).is_empty(), "the same screen is asked once");
        assert!(p.to_ask(3, t1 + SETTLE, found).is_empty());
        assert!(p.to_ask(3, t1 + SETTLE * 2, found).is_empty(), "both asked and not answered yet");
        let changed = p.answer(vec![("/a".into(), Some(PathInfo { abs: "/a".into(), dir: true })), ("~/b".into(), None)], t1);
        assert!(changed);
        assert_eq!(p.confirmed("/a", t1), Some(&PathInfo { abs: "/a".into(), dir: true }));
        assert_eq!(p.confirmed("~/b", t1), None);
        assert_eq!(p.by_abs("/a").map(|i| i.dir), Some(true));
        assert!(p.confirmed("/a", t1 + EXISTS_TTL).is_none(), "a confirmation expires");
        // After the missing answer's time, it is asked again on a new still screen.
        let t2 = t1 + MISSING_TTL + Duration::from_secs(1);
        p.to_ask(4, t2, found);
        assert_eq!(p.to_ask(4, t2 + SETTLE, found), vec!["~/b".to_string()]);
    }

    #[test]
    fn at_most_max_ask_paths_go_in_one_question() {
        let mut p = PathLinks::default();
        let t0 = Instant::now();
        let many = || (0..80).map(|i| format!("/p{i}")).collect::<Vec<_>>();
        p.to_ask(1, t0, many);
        assert_eq!(p.to_ask(1, t0 + SETTLE, many).len(), MAX_ASK);
        assert_eq!(p.to_ask(1, t0 + SETTLE, many).len(), MAX_ASK, "the rest follows");
    }
}
