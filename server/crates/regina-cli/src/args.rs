//! A small argument parser: options declared per command, positionals,
//! `--` to end options, and (for `run` and `exec`) everything after the
//! first positional taken as the program's own words.

use regina_proto::RpcError;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// `--flag`
    Flag,
    /// `--opt value` or `--opt=value`, the last one wins (or all, with `many`).
    Value,
}

/// One declared option: long name, short alias, kind.
pub type Opt = (&'static str, Option<char>, Kind);

#[derive(Debug, Default, Clone)]
pub struct Parsed {
    pub flags: Vec<String>,
    pub values: HashMap<String, Vec<String>>,
    pub pos: Vec<String>,
}

impl Parsed {
    pub fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).and_then(|v| v.last()).map(String::as_str)
    }
    pub fn all(&self, name: &str) -> Vec<String> {
        self.values.get(name).cloned().unwrap_or_default()
    }
    pub fn pos(&self, i: usize) -> Option<&str> {
        self.pos.get(i).map(String::as_str)
    }
    /// A numeric option.
    pub fn num<T: std::str::FromStr>(&self, name: &str) -> Result<Option<T>, RpcError> {
        match self.value(name) {
            None => Ok(None),
            Some(v) => v.parse().map(Some).map_err(|_| usage(format!("invalid value '{v}' for '--{name}'"))),
        }
    }
}

pub fn usage(msg: impl Into<String>) -> RpcError {
    RpcError::usage(msg).hint("see `rgn --help`")
}

/// Parses `args` (the words after the command). `trailing`: after the first
/// positional, every word is positional (a program and its arguments).
pub fn parse(args: &[String], opts: &[Opt], trailing: bool) -> Result<Parsed, RpcError> {
    let mut p = Parsed::default();
    let mut i = 0;
    let mut only_pos = false;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if only_pos || (trailing && !p.pos.is_empty()) {
            p.pos.push(a.clone());
            continue;
        }
        if a == "--" {
            only_pos = true;
            continue;
        }
        // Global, accepted anywhere (B6).
        if a == "--json" {
            p.flags.push("json".into());
            continue;
        }
        let (name, inline): (String, Option<String>) = if let Some(rest) = a.strip_prefix("--") {
            match rest.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (rest.to_string(), None),
            }
        } else if a.len() >= 2 && a.starts_with('-') && !a[1..].starts_with(|c: char| c.is_ascii_digit()) {
            let c = a[1..].chars().next().unwrap();
            let Some(o) = opts.iter().find(|o| o.1 == Some(c)) else {
                return Err(usage(format!("unexpected argument '{a}' found")));
            };
            let rest = &a[1 + c.len_utf8()..];
            (o.0.to_string(), (!rest.is_empty()).then(|| rest.to_string()))
        } else {
            p.pos.push(a.clone());
            continue;
        };
        let Some(o) = opts.iter().find(|o| o.0 == name) else {
            return Err(usage(format!("unexpected argument '{a}' found")));
        };
        match o.2 {
            Kind::Flag => {
                if inline.is_some() {
                    return Err(usage(format!("unexpected value for '--{name}'")));
                }
                p.flags.push(name);
            }
            Kind::Value => {
                let v = match inline {
                    Some(v) => v,
                    None => {
                        let Some(v) = args.get(i) else {
                            return Err(usage(format!("a value is required for '--{name}' but none was supplied")));
                        };
                        i += 1;
                        v.clone()
                    }
                };
                p.values.entry(name).or_default().push(v);
            }
        }
    }
    Ok(p)
}

/// `k=v` words into a JSON object (labels, env).
pub fn kv_map(words: &[String], what: &str) -> Result<serde_json::Map<String, serde_json::Value>, RpcError> {
    let mut m = serde_json::Map::new();
    for w in words {
        let Some((k, v)) = w.split_once('=') else {
            return Err(usage(format!("{what} {w:?}: use key=value")));
        };
        m.insert(k.to_string(), v.into());
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    const OPTS: &[Opt] = &[("name", None, Kind::Value), ("bg", None, Kind::Flag), ("stdin", Some('i'), Kind::Flag), ("label", None, Kind::Value)];

    #[test]
    fn options_and_positionals() {
        let p = parse(&s(&["--name", "w", "--bg", "--label=a=b", "--label", "c=d", "x"]), OPTS, false).unwrap();
        assert_eq!(p.value("name"), Some("w"));
        assert!(p.has("bg"));
        assert_eq!(p.all("label"), s(&["a=b", "c=d"]));
        assert_eq!(p.pos, s(&["x"]));
    }

    #[test]
    fn trailing_words_and_double_dash() {
        let p = parse(&s(&["--bg", "sh", "-c", "echo --name"]), OPTS, true).unwrap();
        assert_eq!(p.pos, s(&["sh", "-c", "echo --name"]));
        let p = parse(&s(&["--", "--bg"]), OPTS, false).unwrap();
        assert_eq!(p.pos, s(&["--bg"]));
        assert!(!p.has("bg"));
        let p = parse(&s(&["-i", "--json", "cat"]), OPTS, true).unwrap();
        assert!(p.has("stdin") && p.has("json"));
    }

    #[test]
    fn errors_are_usage() {
        let e = parse(&s(&["--bogus"]), OPTS, false).unwrap_err();
        assert_eq!(e.kind, "usage");
        assert_eq!(e.message, "unexpected argument '--bogus' found");
        assert!(parse(&s(&["--name"]), OPTS, false).is_err());
        assert!(parse(&s(&["--bg=1"]), OPTS, false).is_err());
        assert!(parse(&s(&["-z"]), OPTS, false).is_err());
        assert_eq!(kv_map(&s(&["a=b=c"]), "label").unwrap()["a"], "b=c");
        assert!(kv_map(&s(&["ab"]), "label").is_err());
    }
}
