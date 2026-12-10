//! Small, format-keeping edits of agent configuration files: one member of a JSON (or JSONC: comments and
//! trailing commas) object, or one `theme` line of a TOML file. Everything else in the file stays byte for
//! byte as it was; every edit is read back before it is used.

use serde_json::Value;

/// One `"key": value` member of an object: where it starts and where its value is.
#[derive(Debug, Clone)]
pub struct Member {
    pub key: String,
    /// The key's opening quote.
    pub start: usize,
    pub value_start: usize,
    pub value_end: usize,
}

/// A tolerant scanner over JSON text (with `//` and `/* */` comments and trailing commas when `jsonc`).
pub struct Json<'a> {
    s: &'a [u8],
    jsonc: bool,
}

impl<'a> Json<'a> {
    pub fn new(text: &'a str, jsonc: bool) -> Json<'a> {
        Json { s: text.as_bytes(), jsonc }
    }

    fn ws(&self, mut i: usize) -> usize {
        loop {
            while i < self.s.len() && matches!(self.s[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            if self.jsonc && self.s[i..].starts_with(b"//") {
                while i < self.s.len() && self.s[i] != b'\n' {
                    i += 1;
                }
            } else if self.jsonc && self.s[i..].starts_with(b"/*") {
                match self.s[i + 2..].windows(2).position(|w| w == b"*/") {
                    Some(p) => i += 2 + p + 2,
                    None => return self.s.len(),
                }
            } else {
                return i;
            }
        }
    }

    /// `i` at a `"`: the index after its closing quote.
    fn string_end(&self, mut i: usize) -> Option<usize> {
        i += 1;
        while i < self.s.len() {
            match self.s[i] {
                b'\\' => i += 2,
                b'"' => return Some(i + 1),
                _ => i += 1,
            }
        }
        None
    }

    /// `i` at a value: the index after it.
    fn value_end(&self, i: usize) -> Option<usize> {
        match *self.s.get(i)? {
            b'"' => self.string_end(i),
            b'{' | b'[' => {
                let mut depth = 0usize;
                let mut j = i;
                while j < self.s.len() {
                    match self.s[j] {
                        b'"' => {
                            j = self.string_end(j)?;
                            continue;
                        }
                        b'/' if self.jsonc && matches!(self.s.get(j + 1), Some(b'/' | b'*')) => {
                            j = self.ws(j);
                            continue;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth -= 1;
                            if depth == 0 {
                                return Some(j + 1);
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                None
            }
            b',' | b'}' | b']' | b':' => None,
            _ => {
                let mut j = i;
                while j < self.s.len() && !matches!(self.s[j], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
                    j += 1;
                }
                (j > i).then_some(j)
            }
        }
    }

    /// The top-level object's `{` (a UTF-8 byte order mark before it is allowed).
    pub fn root(&self) -> Option<usize> {
        let start = if self.s.starts_with(b"\xef\xbb\xbf") { 3 } else { 0 };
        let i = self.ws(start);
        (self.s.get(i) == Some(&b'{')).then_some(i)
    }

    /// The members of the object whose `{` is at `obj`, and the index of its `}`.
    pub fn members(&self, obj: usize) -> Option<(Vec<Member>, usize)> {
        let mut out = Vec::new();
        let mut i = self.ws(obj + 1);
        loop {
            match *self.s.get(i)? {
                b'}' => return Some((out, i)),
                b'"' => {}
                _ => return None,
            }
            let ke = self.string_end(i)?;
            let key: String = serde_json::from_slice(&self.s[i..ke]).ok()?;
            let colon = self.ws(ke);
            if self.s.get(colon) != Some(&b':') {
                return None;
            }
            let vs = self.ws(colon + 1);
            let ve = self.value_end(vs)?;
            out.push(Member { key, start: i, value_start: vs, value_end: ve });
            i = self.ws(ve);
            match *self.s.get(i)? {
                b',' => i = self.ws(i + 1),
                b'}' => return Some((out, i)),
                _ => return None,
            }
        }
    }

    /// The object holding `path`'s last key (its `{`) and that key's member, when present. None when the
    /// text is not an object or a parent on the path is missing or is not an object.
    pub fn find(&self, path: &[&str]) -> Option<(usize, Option<Member>)> {
        let mut obj = self.root()?;
        for (n, key) in path.iter().enumerate() {
            let (members, _) = self.members(obj)?;
            let m = members.into_iter().rfind(|m| m.key == *key);
            if n + 1 == path.len() {
                return Some((obj, m));
            }
            let m = m?;
            if self.s.get(m.value_start) != Some(&b'{') {
                return None;
            }
            obj = m.value_start;
        }
        None
    }

    /// The string at `path`: `Ok(None)` when it is absent, an error when the file cannot be read as an
    /// object or the value is there but is not a string.
    pub fn string_at(&self, path: &[&str]) -> Result<Option<String>, String> {
        let root = self.root().ok_or("not a JSON object")?;
        self.members(root).ok_or("not a JSON object")?;
        // A missing parent object reads as absent.
        let Some((_, Some(m))) = self.find(path) else { return Ok(None) };
        match serde_json::from_slice::<Value>(&self.s[m.value_start..m.value_end]) {
            Ok(Value::String(v)) => Ok(Some(v)),
            Ok(Value::Null) => Ok(None),
            _ => Err(format!("{} is not a string", path.join("."))),
        }
    }
}

fn quoted(v: &str) -> String {
    serde_json::to_string(v).expect("a string serializes")
}

/// `text` with the string at `path` set to `value`: the value replaced in place, or a new member put first
/// in its object, indented as the object's first member. None when the parent object is missing.
pub fn json_set(text: &str, jsonc: bool, path: &[&str], value: &str) -> Option<String> {
    let j = Json::new(text, jsonc);
    let (obj, m) = j.find(path)?;
    let key = path.last()?;
    let out = match m {
        Some(m) => format!("{}{}{}", &text[..m.value_start], quoted(value), &text[m.value_end..]),
        None => {
            let (members, _) = j.members(obj)?;
            match members.first() {
                Some(first) => {
                    let line_start = text[..first.start].rfind('\n').map(|n| n + 1);
                    let sep = match line_start {
                        Some(ls) if text[ls..first.start].chars().all(|c| c == ' ' || c == '\t') => {
                            format!(",\n{}", &text[ls..first.start])
                        }
                        _ => ", ".to_string(),
                    };
                    format!("{}{}: {}{}{}", &text[..first.start], quoted(key), quoted(value), sep, &text[first.start..])
                }
                None => format!("{}{}: {}{}", &text[..obj + 1], quoted(key), quoted(value), &text[obj + 1..]),
            }
        }
    };
    // Read back: the edit must leave a file that says exactly that.
    (Json::new(&out, jsonc).string_at(path).ok()?.as_deref() == Some(value)).then_some(out)
}

/// `text` without the member at `path` (and its comma). Unchanged text when it is absent.
pub fn json_remove(text: &str, jsonc: bool, path: &[&str]) -> Option<String> {
    let j = Json::new(text, jsonc);
    let (obj, m) = j.find(path)?;
    let Some(m) = m else { return Some(text.to_string()) };
    let (members, _) = j.members(obj)?;
    let at = members.iter().position(|x| x.start == m.start)?;
    let out = if let Some(next) = members.get(at + 1) {
        format!("{}{}", &text[..m.start], &text[next.start..])
    } else if at > 0 {
        format!("{}{}", &text[..members[at - 1].value_end], &text[m.value_end..])
    } else {
        // The only member: drop it and a trailing comma, keep the braces.
        let mut end = m.value_end;
        let after = j.ws(end);
        if text.as_bytes().get(after) == Some(&b',') {
            end = after + 1;
        }
        format!("{}{}", &text[..m.start], &text[end..])
    };
    Json::new(&out, jsonc).string_at(path).ok()?.is_none().then_some(out)
}

// ------------------------------------------------------------------ TOML

/// Which table a TOML line sits in: `None` before any header, else the header's name (`[[x]]` is `[[x]]`).
/// Lines inside a multi-line string are left out. (A heuristic: every edit is checked by parsing.)
fn toml_tables(text: &str) -> Vec<(usize, usize, Option<String>)> {
    let mut out = Vec::new();
    let mut table: Option<String> = None;
    let mut at = 0;
    let mut open: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        let (start, end) = (at, at + line.len());
        at = end;
        if let Some(d) = open {
            if line.contains(d) {
                open = None;
            }
            continue;
        }
        for d in ["'''", "\"\"\""] {
            if line.matches(d).count() % 2 == 1 {
                open = Some(d);
            }
        }
        let t = line.trim();
        if t.starts_with("[[") {
            table = Some(t.to_string());
        } else if let Some(rest) = t.strip_prefix('[') {
            let name = rest.split(']').next().unwrap_or("").trim().trim_matches('"').to_string();
            table = Some(name);
        }
        out.push((start, end, table.clone()));
    }
    out
}

/// The `theme` line of `table` (`None`: the top level): the byte range of its value token.
fn toml_theme_value(text: &str, table: Option<&str>) -> Option<(usize, usize, usize, usize)> {
    for (start, end, t) in toml_tables(text) {
        if t.as_deref() != table {
            continue;
        }
        let line = &text[start..end];
        let lead = line.len() - line.trim_start().len();
        let rest = &line[lead..];
        let Some(after) = rest.strip_prefix("theme") else { continue };
        let eq = after.len() - after.trim_start().len();
        if !after[eq..].starts_with('=') {
            continue;
        }
        let vpos = start + lead + 5 + eq + 1;
        let v = &text[vpos..end];
        let vs = vpos + (v.len() - v.trim_start().len());
        let q = text.as_bytes().get(vs).copied()?;
        if q != b'"' && q != b'\'' {
            return None;
        }
        let close = text[vs + 1..end].find(q as char)? + vs + 1;
        return Some((start, end, vs, close + 1));
    }
    None
}

/// The TOML document's `theme` at the top level and in `[ui]`.
pub fn toml_themes(doc: &toml::Table) -> (Option<String>, Option<String>) {
    let top = doc.get("theme").and_then(|v| v.as_str()).map(String::from);
    let ui = doc.get("ui").and_then(|u| u.get("theme")).and_then(|v| v.as_str()).map(String::from);
    (top, ui)
}

/// `text` with every `theme` (top level and `[ui]`) set to `value`, or a top-level `theme` line added after
/// the leading comments when there is none. The result must parse as `doc` with only those values changed.
pub fn toml_set(text: &str, value: &str) -> Option<String> {
    let doc: toml::Table = toml::from_str(text).ok()?;
    let (top, ui) = toml_themes(&doc);
    let q = quoted(value);
    let mut out = text.to_string();
    let mut expect = doc.clone();
    if top.is_none() && ui.is_none() {
        let insert = out
            .split_inclusive('\n')
            .take_while(|l| {
                let t = l.trim();
                t.is_empty() || t.starts_with('#')
            })
            .map(str::len)
            .sum::<usize>();
        let nl = if insert > 0 && !out[..insert].ends_with('\n') { "\n" } else { "" };
        out = format!("{}{nl}theme = {q}\n{}", &out[..insert], &out[insert..]);
        expect.insert("theme".into(), toml::Value::String(value.into()));
    } else {
        for table in [None, Some("ui")] {
            let present = if table.is_none() { top.is_some() } else { ui.is_some() };
            if !present {
                continue;
            }
            let (_, _, vs, ve) = toml_theme_value(&out, table)?;
            out = format!("{}{q}{}", &out[..vs], &out[ve..]);
            match table {
                None => {
                    expect.insert("theme".into(), toml::Value::String(value.into()));
                }
                Some(t) => {
                    expect.get_mut(t)?.as_table_mut()?.insert("theme".into(), toml::Value::String(value.into()));
                }
            }
        }
    }
    let got: toml::Table = toml::from_str(&out).ok()?;
    (got == expect).then_some(out)
}

/// `text` without its top-level `theme` line (the one Regina added). The result must parse as `doc` minus it.
pub fn toml_remove_top(text: &str) -> Option<String> {
    let doc: toml::Table = toml::from_str(text).ok()?;
    let Some((start, end, _, _)) = toml_theme_value(text, None) else { return Some(text.to_string()) };
    let out = format!("{}{}", &text[..start], &text[end..]);
    let mut expect = doc;
    expect.remove("theme");
    let got: toml::Table = toml::from_str(&out).ok()?;
    (got == expect).then_some(out)
}
