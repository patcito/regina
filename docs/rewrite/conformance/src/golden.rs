//! Golden fixtures captured from the legacy server (`REGINA_CAPTURE=1`).
//!
//! A fixture keeps the *shape* of a reply (keys and JSON types) and one
//! normalized example. A server conforms when every key the fixture has is
//! there with the same type; it may add keys. A `null` in the fixture means
//! "this field may be null": any value (or absence) passes.

use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures")
}

pub fn capturing() -> bool {
    std::env::var_os("REGINA_CAPTURE").is_some()
}

pub fn shape(v: &Value) -> Value {
    match v {
        Value::Null => Value::Null,
        Value::Bool(_) => json!("bool"),
        Value::Number(_) => json!("number"),
        Value::String(_) => json!("string"),
        Value::Array(a) => match a.iter().find(|x| !x.is_null()) {
            Some(x) => json!([shape(x)]),
            None => json!([]),
        },
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), shape(v))).collect()),
    }
}

/// Differences that break a client reading `want` from `got` (empty: conforms).
pub fn missing(want: &Value, got: &Value, at: &str, out: &mut Vec<String>) {
    match (want, got) {
        (Value::Null, _) => {}
        (Value::Object(w), Value::Object(g)) => {
            for (k, wv) in w {
                match g.get(k) {
                    Some(gv) => missing(wv, gv, &format!("{at}.{k}"), out),
                    None if wv.is_null() => {}
                    None => out.push(format!("{at}.{k}: missing")),
                }
            }
        }
        (Value::Array(w), Value::Array(g)) => {
            if let (Some(we), Some(ge)) = (w.first(), g.first()) {
                missing(we, ge, &format!("{at}[]"), out);
            }
        }
        (Value::String(w), g) => {
            let ok = match w.as_str() {
                "bool" => g.is_boolean(),
                "number" => g.is_number(),
                "string" => g.is_string(),
                _ => true,
            };
            if !ok {
                out.push(format!("{at}: want {w}, got {g}"));
            }
        }
        (w, g) => out.push(format!("{at}: want {w}, got {g}")),
    }
}

/// Replaces what differs from run to run with placeholders.
pub fn normalize(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            let mut m = Map::new();
            for (k, x) in o {
                let x = match (k.as_str(), x) {
                    (_, Value::Number(_)) if k == "pid" || k == "ms" || k.ends_with("_ms") || k == "uid" => json!(0),
                    ("id" | "host_id" | "machine_id", Value::String(_)) => json!("<id>"),
                    ("host" | "name", Value::String(s)) if Some(s.as_str()) == hostname().as_deref() => json!("<host>"),
                    _ => normalize(x),
                };
                m.insert(k.clone(), x);
            }
            Value::Object(m)
        }
        Value::Array(a) => Value::Array(a.iter().map(normalize).collect()),
        Value::String(s) if hostname().is_some_and(|h| !h.is_empty() && s.contains(&h)) => {
            normalize(&json!(s.replace(&hostname().unwrap(), "<host>")))
        }
        Value::String(s) if s.starts_with("/tmp/rgc-") => json!("<root>"),
        Value::String(s) if s.contains("/tmp/rgc-") => {
            let at = s.find("/tmp/rgc-").unwrap();
            json!(format!("{}<root>", &s[..at]))
        }
        _ => v.clone(),
    }
}

fn hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|s| s.trim().split('.').next().unwrap_or("").to_string())
}

/// Checks `got` against fixture `wire/<name>.json` (or writes it when capturing).
pub fn check(name: &str, got: &Value) {
    let path = fixtures().join("wire").join(format!("{name}.json"));
    if capturing() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let doc = json!({"shape": shape(got), "example": normalize(got)});
        std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap() + "\n").unwrap();
        return;
    }
    let doc: Value = serde_json::from_str(
        &std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("fixture {}: {e}", path.display())),
    )
    .unwrap();
    let mut out = Vec::new();
    missing(&doc["shape"], got, name, &mut out);
    assert!(out.is_empty(), "{name} does not match its golden shape:\n  {}\ngot: {got}", out.join("\n  "));
}

/// Checks exact bytes against `wire/<name>.hex` (or writes it when capturing).
pub fn check_bytes(name: &str, got: &[u8]) {
    let path = fixtures().join("wire").join(format!("{name}.hex"));
    let hex: String = got.iter().map(|b| format!("{b:02x}")).collect();
    if capturing() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, hex + "\n").unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("fixture {}: {e}", path.display()));
    assert_eq!(hex, want.trim(), "{name}: bytes differ from the golden fixture");
}
