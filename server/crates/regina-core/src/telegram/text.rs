//! What the bridge sends, as text: redaction of secrets, Telegram's HTML
//! escaping, splitting at its 4096-character limit, and the new lines of a
//! screen since the last look (docs/telegram-bridge.md, "Output"). No I/O.

use regex_lite::Regex;

/// Telegram's limit on one message's text, in UTF-16 code units after
/// entities are parsed. Kept under it for the `<pre>` tags and a header.
pub const MESSAGE_MAX: usize = 4096;
const CHUNK_MAX: usize = 3800;
/// More messages than this for one batch of screen text: send a file.
pub const FILE_AFTER: usize = 3;
/// A file's caption (1024 at Telegram).
const CAPTION_MAX: usize = 900;
/// User patterns: how many, how long.
pub const PATTERNS_MAX: usize = 32;
pub const PATTERN_LEN_MAX: usize = 200;

const REDACTED: &str = "[redacted]";

/// Built-in secret patterns (on unless turned off). Each match is replaced;
/// a pattern with a group `(?P<keep>…)` keeps that part (a key's name), and
/// `(?P<tail>…)` the part after it.
pub const DEFAULT_PATTERNS: &[&str] = &[
    // Private key blocks, also one cut off by the end of the text.
    // (`PGP PRIVATE KEY BLOCK` too.)
    r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY[A-Z ]*-----(?s:.*?)(?:-----END [A-Z0-9 ]*PRIVATE KEY[A-Z ]*-----|\z)",
    // OpenAI, Anthropic and the like (sk-..., sk-ant-..., sk-proj-...).
    r"\bsk-[A-Za-z0-9_-]{16,}",
    // Stripe.
    r"\b(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{16,}",
    // GitHub.
    r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}",
    r"\bgithub_pat_[A-Za-z0-9_]{30,}",
    // GitLab, npm, Hugging Face.
    r"\bglpat-[A-Za-z0-9_-]{20,}",
    r"\bnpm_[A-Za-z0-9]{36}",
    r"\bhf_[A-Za-z0-9]{30,}",
    // AWS access key ids.
    r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b",
    // Slack.
    r"\bxox[abposr]-[A-Za-z0-9-]{10,}",
    // Google API keys.
    r"\bAIza[0-9A-Za-z_-]{35}",
    // Telegram bot tokens.
    r"\b[0-9]{6,12}:[A-Za-z0-9_-]{30,}",
    // JSON web tokens.
    r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
    // 32-byte hex secrets (an Ethereum private key; transaction hashes look the same).
    r"\b0x[0-9a-fA-F]{64}\b",
    // Bearer tokens.
    r"(?i)(?P<keep>\bbearer\s+)[A-Za-z0-9._~+/-]{16,}=*",
    // A password in a URL.
    r"(?P<keep>[a-z][a-z0-9+.-]*://[^/\s:@]+:)[^/\s@]+(?P<tail>@)",
    // password=..., "api_key": "...", TOKEN: ..., and the names of an .env
    // file or `env` dump (DB_PASSWORD=..., AWS_SECRET_ACCESS_KEY=..., GITHUB_TOKEN=...).
    r#"(?i)(?P<keep>(?:\b|_)(?:password|passwd|pwd|secret|token|api[_-]?key|apikey|access[_-]?key|secret[_-]?key|private[_-]?key|client[_-]?secret|auth)["']?\s*[:=]\s*["']?)[^\s"',;]{4,}"#,
];

/// The redaction in force: the built-in patterns (unless off), the user's
/// patterns, and the bot tokens this core knows (always).
pub struct Redactor {
    patterns: Vec<Regex>,
    literals: Vec<String>,
}

impl Redactor {
    /// Builds it. A user pattern that does not compile is skipped (they are
    /// checked with [`check_pattern`] when set).
    pub fn new(defaults: bool, user: &[String], literals: Vec<String>) -> Redactor {
        let mut patterns = Vec::new();
        if defaults {
            patterns.extend(DEFAULT_PATTERNS.iter().filter_map(|p| Regex::new(p).ok()));
        }
        patterns.extend(user.iter().take(PATTERNS_MAX).filter_map(|p| Regex::new(p).ok()));
        let mut literals: Vec<String> = literals.into_iter().filter(|l| l.len() >= 8).collect();
        literals.sort_by_key(|l| std::cmp::Reverse(l.len()));
        literals.dedup();
        Redactor { patterns, literals }
    }

    pub fn apply(&self, text: &str) -> String {
        let mut s = text.to_string();
        for l in &self.literals {
            if s.contains(l.as_str()) {
                s = s.replace(l.as_str(), REDACTED);
            }
        }
        for re in &self.patterns {
            if !re.is_match(&s) {
                continue;
            }
            s = re
                .replace_all(&s, |c: &regex_lite::Captures| {
                    let part = |n: &str| c.name(n).map(|m| m.as_str()).unwrap_or("");
                    format!("{}{REDACTED}{}", part("keep"), part("tail"))
                })
                .into_owned();
        }
        s
    }
}

/// Whether a user's redaction pattern is acceptable (compiles, not too long,
/// cannot match the empty string: that would redact between every letter).
pub fn check_pattern(p: &str) -> Result<(), String> {
    if p.is_empty() || p.len() > PATTERN_LEN_MAX {
        return Err(format!("a pattern is 1 to {PATTERN_LEN_MAX} characters"));
    }
    let re = Regex::new(p).map_err(|e| format!("not a regular expression: {}", crate::activity::clean(&e.to_string(), 200)))?;
    if re.is_match("") {
        return Err("a pattern must not match empty text".into());
    }
    Ok(())
}

/// Length as Telegram counts it.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// `&`, `<`, `>` for Telegram's HTML parse mode.
pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            c => o.push(c),
        }
    }
    o
}

/// Cuts `text` into pieces of at most `max` UTF-16 units each, at line ends
/// where possible (a line longer than `max` is cut inside).
pub fn split(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0;
    for line in text.split('\n') {
        let mut line = line;
        loop {
            let len = utf16_len(line);
            let need = if cur.is_empty() { len } else { len + 1 };
            if cur_len + need <= max {
                if !cur.is_empty() {
                    cur.push('\n');
                }
                cur.push_str(line);
                cur_len += need;
                break;
            }
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                cur_len = 0;
                continue;
            }
            // One line longer than a message: cut it at a character.
            let mut n = 0;
            let mut at = line.len();
            for (i, c) in line.char_indices() {
                if n + c.len_utf16() > max {
                    at = i;
                    break;
                }
                n += c.len_utf16();
            }
            out.push(line[..at].to_string());
            line = &line[at..];
            if line.is_empty() {
                break;
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// One message as it goes to Telegram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// Plain text (no parse mode).
    Plain(String),
    /// Telegram HTML (already escaped).
    Html(String),
    /// A text file with a caption.
    File { name: String, bytes: Vec<u8>, caption: String },
}

/// Screen text as messages: `<pre>` blocks under a header, or a file when it
/// would take more than [`FILE_AFTER`] messages. `text` is redacted already.
pub fn screen_messages(header: &str, text: &str) -> Vec<Body> {
    let header = &quiet_mentions(header);
    let budget = CHUNK_MAX.saturating_sub(utf16_len(header) + 16);
    // Escaped line by line (an entity is never cut), then gathered into messages.
    let mut sized: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0;
    for line in text.split('\n') {
        let e = escape(line);
        let parts = if utf16_len(&e) <= budget { vec![e] } else { split(line, budget / 5).iter().map(|p| escape(p)).collect() };
        for part in parts {
            let len = utf16_len(&part);
            if !cur.is_empty() && cur_len + 1 + len > budget {
                sized.push(std::mem::take(&mut cur));
                cur_len = 0;
            }
            if !cur.is_empty() {
                cur.push('\n');
                cur_len += 1;
            }
            cur.push_str(&part);
            cur_len += len;
        }
    }
    if !cur.is_empty() {
        sized.push(cur);
    }
    if sized.len() > FILE_AFTER {
        let caption_lines: String = text.lines().take(8).collect::<Vec<_>>().join("\n");
        // A caption is plain text: its mentions are live.
        let mut caption = quiet_mentions(&format!("{header}\n{caption_lines}"));
        if utf16_len(&caption) > CAPTION_MAX {
            caption = split(&caption, CAPTION_MAX).into_iter().next().unwrap_or_default();
        }
        return vec![Body::File { name: "output.txt".into(), bytes: text.as_bytes().to_vec(), caption }];
    }
    let n = sized.len();
    sized
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            let h = if n > 1 { format!("{} ({}/{n})", escape(header), i + 1) } else { escape(header) };
            Body::Html(format!("<b>{h}</b>\n<pre>{e}</pre>"))
        })
        .collect()
}

/// `@name` at the start of a word with a word joiner after the `@`: Telegram
/// then sees no mention, so an agent's words never tag (notify) a person or
/// address another bot. Addresses (`me@example.com`) are left as they are.
/// Screen text needs none of this: inside `<pre>` Telegram finds no mentions.
pub fn quiet_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev: Option<char> = None;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        out.push(c);
        if c == '@' && prev.is_none_or(|p| !(p.is_alphanumeric() || p == '_')) && it.peek().is_some_and(|n| n.is_ascii_alphanumeric() || *n == '_') {
            out.push('\u{2060}');
        }
        prev = Some(c);
    }
    out
}

/// A plain message, cut to Telegram's limit, its mentions quieted.
pub fn plain(text: &str) -> Body {
    let text = &quiet_mentions(text);
    let t = if utf16_len(text) > MESSAGE_MAX - 8 { format!("{}…", split(text, MESSAGE_MAX - 8).into_iter().next().unwrap_or_default()) } else { text.to_string() };
    Body::Plain(t)
}

// ------------------------------------------------------------ screen diff

/// Lines compared at most (the end of the text).
pub const DIFF_LINES: usize = 400;
/// Rows at the bottom where a line changed in place is a status line.
const CHROME_ROWS: usize = 4;

/// The lines of `cur` that are new since `prev`: not matched by a longest
/// common subsequence of the two. A line among the last rows that only
/// replaces the line at the same distance from the bottom (a footer, a
/// counter, a spinner line) is not new. Blank runs are squeezed and the
/// result trimmed.
pub fn new_lines(prev: &[String], cur: &[String]) -> Vec<String> {
    let prev = &prev[prev.len().saturating_sub(DIFF_LINES)..];
    let cur = &cur[cur.len().saturating_sub(DIFF_LINES)..];
    let (n, m) = (prev.len(), cur.len());
    // lcs[i][j]: LCS length of prev[i..] and cur[j..].
    let w = m + 1;
    let mut lcs = vec![0u16; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i * w + j] = if prev[i] == cur[j] { lcs[(i + 1) * w + j + 1] + 1 } else { lcs[(i + 1) * w + j].max(lcs[i * w + j + 1]) };
        }
    }
    let mut matched_cur = vec![false; m];
    let mut matched_prev = vec![false; n];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if prev[i] == cur[j] {
            matched_prev[i] = true;
            matched_cur[j] = true;
            i += 1;
            j += 1;
        } else if lcs[(i + 1) * w + j] >= lcs[i * w + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    let mut out: Vec<String> = Vec::new();
    for (j, line) in cur.iter().enumerate() {
        if matched_cur[j] {
            continue;
        }
        let from_bottom = m - 1 - j;
        if from_bottom < CHROME_ROWS && n > from_bottom && !matched_prev[n - 1 - from_bottom] {
            continue;
        }
        if line.trim().is_empty() && out.last().is_none_or(|l: &String| l.trim().is_empty()) {
            continue;
        }
        out.push(line.clone());
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.split('\n').map(String::from).collect()
    }

    #[test]
    fn secrets_are_redacted() {
        let r = Redactor::new(true, &[], vec!["123456789:SECRETSECRETSECRETSECRETSECRETxx".into()]);
        let cases = [
            ("key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123 here", "key [redacted] here"),
            ("ghp_abcdefghijklmnopqrstuvwxyz0123456789", "[redacted]"),
            ("AKIAIOSFODNN7EXAMPLE", "[redacted]"),
            ("xoxb-1234567890-abcdefghij", "[redacted]"),
            ("bot 987654321:AAbbccddeeffgghhiijjkkllmmnnooppqq", "bot [redacted]"),
            ("Authorization: Bearer abcdefghijklmnop1234", "Authorization: Bearer [redacted]"),
            ("password=hunter2hunter", "password=[redacted]"),
            ("\"api_key\": \"zzzzzzzzzzzz\"", "\"api_key\": \"[redacted]\""),
            ("https://me:s3cretpw@example.com/x", "https://me:[redacted]@example.com/x"),
            ("0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318", "[redacted]"),
            ("123456789:SECRETSECRETSECRETSECRETSECRETxx", "[redacted]"),
        ];
        for (input, want) in cases {
            assert_eq!(r.apply(input), want, "{input}");
        }
        // An .env file or an `env` dump: the names end in the word, after an underscore.
        for (input, want) in [
            ("AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEY", "AWS_SECRET_ACCESS_KEY=[redacted]"),
            ("DB_PASSWORD=correcthorse", "DB_PASSWORD=[redacted]"),
            ("export GITHUB_TOKEN=\"abcd1234efgh\"", "export GITHUB_TOKEN=\"[redacted]\""),
            ("max_tokens: 4096", "max_tokens: 4096"),
        ] {
            assert_eq!(r.apply(input), want, "{input}");
        }
        assert_eq!(r.apply("-----BEGIN PGP PRIVATE KEY BLOCK-----\nlQOYBF\n-----END PGP PRIVATE KEY BLOCK-----"), "[redacted]");
        let pem = "a\n-----BEGIN RSA PRIVATE KEY-----\nMIIE\nabc\n-----END RSA PRIVATE KEY-----\nb";
        assert_eq!(r.apply(pem), "a\n[redacted]\nb");
        assert_eq!(r.apply("x -----BEGIN PRIVATE KEY-----\nMIIE cut"), "x [redacted]");
        assert_eq!(r.apply("plain words, nothing secret, sk-short"), "plain words, nothing secret, sk-short");
    }

    #[test]
    fn defaults_off_keeps_tokens_and_user_patterns() {
        let r = Redactor::new(false, &["internal-[0-9]+".into()], vec!["123456789:SECRETSECRETSECRETSECRETSECRETxx".into()]);
        assert_eq!(r.apply("ghp_abcdefghijklmnopqrstuvwxyz0123456789"), "ghp_abcdefghijklmnopqrstuvwxyz0123456789");
        assert_eq!(r.apply("host internal-42 up"), "host [redacted] up");
        assert_eq!(r.apply("t=123456789:SECRETSECRETSECRETSECRETSECRETxx"), "t=[redacted]", "known tokens always");
        assert!(check_pattern("a*").is_err(), "matches empty");
        assert!(check_pattern("(").is_err());
        assert!(check_pattern(&"a".repeat(201)).is_err());
        assert!(check_pattern("sk-[a-z]+").is_ok());
    }

    #[test]
    fn mentions_in_plain_text_are_quieted() {
        assert_eq!(quiet_mentions("ask @pat and @other_bot, mail me@example.com, (@x)"), "ask @\u{2060}pat and @\u{2060}other_bot, mail me@example.com, (@\u{2060}x)");
        assert_eq!(quiet_mentions("a @ b, @"), "a @ b, @");
        assert_eq!(plain("✅ done: thanks @pat"), Body::Plain("✅ done: thanks @\u{2060}pat".into()));
    }

    #[test]
    fn splitting_respects_the_limit_and_lines() {
        let text = (0..300).map(|i| format!("line {i} {}", "é".repeat(20))).collect::<Vec<_>>().join("\n");
        let parts = split(&text, 1000);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| utf16_len(p) <= 1000));
        assert_eq!(parts.join("\n"), text, "nothing lost");
        // A single long line, with astral characters (two UTF-16 units each).
        let long = "😀".repeat(3000);
        let parts = split(&long, 4096);
        assert!(parts.iter().all(|p| utf16_len(p) <= 4096));
        assert_eq!(parts.concat(), long);
    }

    #[test]
    fn screen_text_is_escaped_and_long_text_becomes_a_file() {
        let m = screen_messages("t1", "a <b> & c");
        assert_eq!(m, vec![Body::Html("<b>t1</b>\n<pre>a &lt;b&gt; &amp; c</pre>".into())]);
        let big = (0..2000).map(|i| format!("{i}: {}", "x".repeat(60))).collect::<Vec<_>>().join("\n");
        match &screen_messages("t1", &big)[..] {
            [Body::File { name, bytes, caption }] => {
                assert_eq!(name, "output.txt");
                assert_eq!(bytes, big.as_bytes());
                assert!(caption.starts_with("t1\n0: "));
            }
            other => panic!("{other:?}"),
        }
        let mid = (0..40).map(|i| format!("{i}: {}", "<".repeat(60))).collect::<Vec<_>>().join("\n");
        let m = screen_messages("t1", &mid);
        assert!(m.len() > 1 && m.len() <= FILE_AFTER, "{}", m.len());
        for b in m {
            let Body::Html(h) = b else { panic!() };
            assert!(utf16_len(&h) <= MESSAGE_MAX);
        }
    }

    #[test]
    fn only_new_lines_are_reported() {
        let prev = lines("$ ls\na\nb\n$ ");
        let cur = lines("$ ls\na\nb\n$ make\nbuilding\ndone\n$ ");
        assert_eq!(new_lines(&prev, &cur), lines("$ make\nbuilding\ndone"));
        // Scrolled: old lines left the top, new ones came at the bottom.
        let prev = lines("1\n2\n3\n4\n5\n6\n7\n8");
        let cur = lines("4\n5\n6\n7\n8\n9\n10\n11");
        assert_eq!(new_lines(&prev, &cur), lines("9\n10\n11"));
        // Nothing changed.
        assert!(new_lines(&prev, &prev).is_empty());
    }

    #[test]
    fn a_status_line_changing_in_place_is_not_new() {
        let prev = lines("answer one\n\n> \n tokens: 100 · esc to interrupt");
        let cur = lines("answer one\nanswer two\n\n> \n tokens: 250 · esc to interrupt");
        assert_eq!(new_lines(&prev, &cur), lines("answer two"));
        let prev = lines("a\nb\nc\nd\ne\nf\nstatus 1");
        let cur = lines("a\nb\nc\nd\ne\nf\nstatus 2");
        assert!(new_lines(&prev, &cur).is_empty());
        // Higher up, a changed line is news.
        let prev = lines("x\na\nb\nc\nd\ne\nf");
        let cur = lines("y\na\nb\nc\nd\ne\nf");
        assert_eq!(new_lines(&prev, &cur), lines("y"));
    }
}
