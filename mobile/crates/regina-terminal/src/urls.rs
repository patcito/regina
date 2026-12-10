//! Links a program printed without marking them (no OSC 8): URLs and file
//! paths in a row's text, so a tap on one opens it.

use fancy_regex::Regex;
use std::sync::LazyLock;

/// Schemes recognized in plain text, including the editor and remote ones the
/// desktop app knew.
const SCHEMES: &[&str] = &[
    "https://", "http://", "file://", "ssh://", "ftp://", "mailto:", "git://", "tel:", "magnet:",
    "ipfs://", "ipns://", "gemini://", "gopher://", "news:", "cursor://", "vscode://",
];

/// How much of a row the path pattern looks at.
const MAX_ROW_CHARS: usize = 1000;

/// Ghostty's file path pattern as the desktop app used it, minus the two parts
/// that let a path swallow spaces (in a terminal row that runs away over the
/// prose). It needs lookbehind, so it is not the `regex` crate's.
static PATHS: LazyLock<Regex> = LazyLock::new(|| {
    let path_chars = r"[\w\-.~:\/?#@!$&*+;=%]";
    let no_trailing_colon = r"(?<!:)";
    let dotted = r"(?=[\w\-.~:\/?#@!$&*+;=%]*\.)";
    let undotted = r"(?![\w\-.~:\/?#@!$&*+;=%]*\.)";
    let rooted = r"(?:\.\.\/|\.\/|(?<!\w)~\/|(?:[\w][\w\-.]*\/)*(?<!\w)\$[A-Za-z_]\w*\/|\.[\w][\w\-.]*\/|(?<![\w~\/])\/(?!\/))";
    let rooted_path = format!(
        "{rooted}(?:{dotted}{path_chars}+{no_trailing_colon}|{undotted}{path_chars}+{no_trailing_colon})"
    );
    // `(?<!\$)` where the desktop app had `(?<!\$\d*)`: fancy-regex wants a
    // lookbehind of a fixed width, and the `(?<!\w)` after it already covers a
    // second digit, so the two say the same thing about "12/x" and "$a/x".
    let bare_path = format!(r"{dotted}(?<!\$)(?<!\w)[\w][\w\-.]*\/{path_chars}+{no_trailing_colon}");
    // The bare form for a path with no dot anywhere in it: "and/or" is a path
    // to the desktop app like any other word joined by a slash, and stays one.
    let bare_undotted =
        format!(r"{undotted}(?<!\$)(?<!\w)[\w][\w\-.]*\/{path_chars}+{no_trailing_colon}");
    Regex::new(&format!("{rooted_path}|{bare_path}|{bare_undotted}")).expect("path pattern")
});

/// Whether `text` begins with a URL scheme this module recognizes.
pub(crate) fn starts_with_scheme(text: &str) -> bool {
    SCHEMES.iter().any(|s| text.starts_with(s))
}

/// The row's text with each character's column, in one pass. A blank and a
/// wide character's tail each stand for one column, so columns stay true.
fn row(cells: &[&str]) -> (String, Vec<usize>) {
    let mut text = String::new();
    let mut cols: Vec<usize> = Vec::new();
    for (i, c) in cells.iter().enumerate() {
        let s = if c.is_empty() { " " } else { c };
        for _ in s.char_indices() {
            cols.push(i);
        }
        text.push_str(s);
    }
    (text, cols)
}

/// The URLs in one row, as (first column, last column, URL). `cells` is the
/// row's cells (empty for blanks and wide tails), as the frame has them.
pub fn find(cells: &[&str]) -> Vec<(u16, u16, String)> {
    find_spans(cells).into_iter().map(|(a, b, url)| (a as u16, b as u16, url)).collect()
}

/// The same over any number of cells (a line soft-wrapped over many rows,
/// joined): (first cell, last cell, URL) as indexes into `cells`.
pub fn find_spans(cells: &[&str]) -> Vec<(usize, usize, String)> {
    let (text, cols) = row(cells);
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let rest: String = chars[i..].iter().take(10).collect();
        let Some(scheme) = SCHEMES.iter().find(|s| rest.starts_with(**s)) else {
            i += 1;
            continue;
        };
        // A URL starts at a word boundary.
        if i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_') {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i + scheme.chars().count();
        while end < chars.len() && is_url_char(chars[end]) {
            end += 1;
        }
        // Trailing punctuation is the sentence's, and a closing bracket the
        // text's unless the URL opened one.
        while end > start + scheme.len() {
            let c = chars[end - 1];
            let opens = |o: char| chars[start..end].iter().filter(|x| **x == o).count();
            let closes = |cl: char| chars[start..end].iter().filter(|x| **x == cl).count();
            let unbalanced = match c {
                ')' => closes(')') > opens('('),
                ']' => closes(']') > opens('['),
                _ => false,
            };
            if ".,;:!?'\"".contains(c) || unbalanced {
                end -= 1;
            } else {
                break;
            }
        }
        if end > start + scheme.chars().count() {
            let url: String = chars[start..end].iter().collect();
            out.push((cols[start], cols[end - 1], url));
        }
        i = end.max(i + 1);
    }
    out
}

/// The file paths in one row, as (first column, last column, path): rooted
/// ones (`/a`, `./a`, `../a`, `~/a`, `.dir/a`) and bare relative ones with a
/// slash. A `:line`, `:line:col` or `:line-line` range stays on the text
/// handed back, as the editor's jump target it is.
pub fn find_paths(cells: &[&str]) -> Vec<(u16, u16, String)> {
    // Every path has a slash: most rows have none, and the frame is built for every row every time.
    if !cells.iter().any(|c| c.contains('/')) {
        return Vec::new();
    }
    let (mut text, mut cols) = row(cells);
    if text.chars().count() > MAX_ROW_CHARS {
        text = text.chars().take(MAX_ROW_CHARS).collect();
        cols.truncate(MAX_ROW_CHARS);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    for m in PATHS.find_iter(&text).flatten() {
        let start = text[..m.start()].chars().count();
        let mut end = start + m.as_str().chars().count();
        // Sentence punctuation and a bracket the path did not open are the
        // text's, not the path's.
        while end > start {
            let c = chars[end - 1];
            let unbalanced = match c {
                ')' => closes(chars[start..end].iter().copied(), ')', '('),
                ']' => closes(chars[start..end].iter().copied(), ']', '['),
                _ => false,
            };
            if ",.;'\"".contains(c) || unbalanced {
                end -= 1;
            } else {
                break;
            }
        }
        if end <= start {
            continue;
        }
        let matched: String = chars[start..end].iter().collect();
        // The range is stripped only to judge the match: a path is never just
        // slashes or just dots, which is what an empty match would look like.
        if without_line_suffix(&matched).chars().all(|c| c == '/' || c == '.') {
            continue;
        }
        out.push((cols[start] as u16, cols[end - 1] as u16, matched));
    }
    out
}

/// The URLs in one row plus every path that does not sit inside one, in
/// column order.
pub fn find_all(cells: &[&str]) -> Vec<(u16, u16, String)> {
    let mut out = find(cells);
    for path in find_paths(cells) {
        if out.iter().any(|(first, last, _)| path.0 <= *last && path.1 >= *first) {
            continue;
        }
        out.push(path);
    }
    out.sort_by_key(|link| link.0);
    out
}

/// Whether a character can be part of a URL.
pub(crate) fn is_url_char(c: char) -> bool {
    c.is_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c)
}

/// Whether a closing bracket in `text` has no opener of its own.
fn closes(text: impl Iterator<Item = char>, close: char, open: char) -> bool {
    let mut balance = 0i32;
    for c in text {
        if c == open {
            balance += 1;
        } else if c == close {
            balance -= 1;
        }
    }
    balance < 0
}

/// The path with a trailing `:line`, `:line:col` or `:line-line` removed.
fn without_line_suffix(text: &str) -> &str {
    let b = text.as_bytes();
    let mut cut = b.len();
    for _ in 0..2 {
        let digits = digits_start(b, cut);
        if digits == cut {
            break;
        }
        if digits > 0 && b[digits - 1] == b':' {
            cut = digits - 1;
        } else if digits > 0 && b[digits - 1] == b'-' && cut == b.len() {
            let line = digits_start(b, digits - 1);
            if line < digits - 1 && line > 0 && b[line - 1] == b':' {
                cut = line - 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    &text[..cut]
}

/// Where the digits ending at `end` begin, or `end` itself when there are none.
fn digits_start(b: &[u8], end: usize) -> usize {
    let mut i = end;
    while i > 0 && b[i - 1].is_ascii_digit() {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(s: &str) -> Vec<String> {
        s.chars().map(|c| if c == ' ' { String::new() } else { c.to_string() }).collect()
    }

    fn urls(s: &str) -> Vec<(u16, u16, String)> {
        let c = cells(s);
        find(&c.iter().map(String::as_str).collect::<Vec<_>>())
    }

    fn paths(s: &str) -> Vec<(u16, u16, String)> {
        let c = cells(s);
        find_paths(&c.iter().map(String::as_str).collect::<Vec<_>>())
    }

    fn all(s: &str) -> Vec<(u16, u16, String)> {
        let c = cells(s);
        find_all(&c.iter().map(String::as_str).collect::<Vec<_>>())
    }

    #[test]
    fn urls_are_found_with_their_columns() {
        assert_eq!(urls("see https://example.com/a?b=1 now"), vec![(4, 28, "https://example.com/a?b=1".into())]);
        assert_eq!(urls("(https://x.example/a_(b)) and http://y.example."), vec![
            (1, 23, "https://x.example/a_(b)".into()),
            (30, 45, "http://y.example".into())
        ]);
        assert_eq!(urls("mailto:a@b.example, file:///tmp/x"), vec![
            (0, 17, "mailto:a@b.example".into()),
            (20, 32, "file:///tmp/x".into())
        ]);
        assert!(urls("nohttps://x.example").is_empty(), "not at a word boundary");
        assert!(urls("https:// alone").is_empty());
        assert!(urls("plain text").is_empty());
    }

    #[test]
    fn wide_characters_keep_columns_true() {
        // 中 takes columns 0 and 1 (its tail is an empty cell).
        let c = vec!["中".to_string(), String::new(), String::new(), "h".into()];
        let mut row: Vec<String> = c;
        row.extend("ttps://z.example".chars().map(|c| c.to_string()));
        let found = find(&row.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(found, vec![(3, 19, "https://z.example".into())]);
    }

    #[test]
    fn editor_and_remote_schemes_are_urls() {
        assert_eq!(all("cursor://vscode-remote/ssh/host/a.rs"), vec![
            (0, 35, "cursor://vscode-remote/ssh/host/a.rs".into())
        ]);
        assert_eq!(urls("gemini://x.example/a tel:+15551234"), vec![
            (0, 19, "gemini://x.example/a".into()),
            (21, 33, "tel:+15551234".into())
        ]);
        assert_eq!(urls("git://h.example/r magnet:?xt=urn:x"), vec![
            (0, 16, "git://h.example/r".into()),
            (18, 33, "magnet:?xt=urn:x".into())
        ]);
    }

    #[test]
    fn paths_are_found_with_their_columns() {
        assert_eq!(paths("./a/b.rs"), vec![(0, 7, "./a/b.rs".into())]);
        assert_eq!(paths("../x"), vec![(0, 3, "../x".into())]);
        assert_eq!(paths("~/src/regina/main.rs:42:7"), vec![(0, 24, "~/src/regina/main.rs:42:7".into())]);
        assert_eq!(paths("/etc/hosts"), vec![(0, 9, "/etc/hosts".into())]);
        assert_eq!(paths("src/lib.rs:10"), vec![(0, 12, "src/lib.rs:10".into())]);
        // The comma after a path is the prose's, not the path's.
        assert_eq!(paths("see crates/x/y.rs, then"), vec![(4, 16, "crates/x/y.rs".into())]);
        assert!(paths("a b").is_empty());
        assert!(paths("plain text").is_empty());
    }

    #[test]
    fn a_word_joined_by_a_slash_is_a_path() {
        // "and/or" is a bare path, as it was to the old app: a word, a slash,
        // another word, which a person reading a command line means as a path.
        assert_eq!(paths("and/or"), vec![(0, 5, "and/or".into())]);
    }

    #[test]
    fn a_url_holds_no_path_of_its_own() {
        assert_eq!(all("https://example.com/a/b"), vec![(0, 22, "https://example.com/a/b".into())]);
        assert_eq!(all("src/lib.rs then https://x.example/a"), vec![
            (0, 9, "src/lib.rs".into()),
            (16, 34, "https://x.example/a".into())
        ]);
    }

    #[test]
    fn wide_characters_keep_path_columns_true() {
        // 中 takes columns 0 and 1 (its tail is an empty cell), the blank after
        // it is column 2, and the path starts at column 3.
        let row: Vec<String> = vec!["中".to_string(), String::new(), String::new()]
            .into_iter()
            .chain("src/x.rs".chars().map(|c| c.to_string()))
            .collect();
        let found = find_paths(&row.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(found, vec![(3, 10, "src/x.rs".into())]);
    }
}
