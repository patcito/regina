//! Links a program printed without marking them (no OSC 8): URLs in a row's
//! text, so a tap on one opens it.

/// Schemes recognized in plain text.
const SCHEMES: &[&str] = &["https://", "http://", "file://", "ssh://", "ftp://", "mailto:"];

/// The URLs in one row, as (first column, last column, URL). `cells` is the
/// row's cells (empty for blanks and wide tails), as the frame has them.
pub fn find(cells: &[&str]) -> Vec<(u16, u16, String)> {
    // The row's text with each character's column.
    let mut text = String::new();
    let mut cols: Vec<u16> = Vec::new();
    for (i, c) in cells.iter().enumerate() {
        let s = if c.is_empty() { " " } else { c };
        for _ in s.char_indices() {
            cols.push(i as u16);
        }
        text.push_str(s);
    }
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

fn is_url_char(c: char) -> bool {
    c.is_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c)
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
}
