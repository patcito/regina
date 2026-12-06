//! A project's icon on the desktop sidebar: the core's `project.icon` answer (it searches where
//! the files are, on the space's machine, as prettymux does; see the core's `project_icon`
//! module) turned into the picture the sidebar draws. Everything here is pure; the calls are
//! made and answered by [`crate::core::AppCore`].
//!
//! An answer is used only when it is what the core promises: a PNG, WebP or SVG of at most
//! [`MAX_ICON_BYTES`] whose bytes match its type (and an SVG with nothing that runs or loads),
//! sent on as a `data:` URL. Anything else, an old core (no `project_icon` feature) or a machine
//! too old for the method, leaves the space's letter.

/// The feature a core lists in its hello when it answers `project.icon`.
pub const FEATURE: &str = "project_icon";
/// The method.
pub const METHOD: &str = "project.icon";
/// How often a place's icon is asked again (a new folder is asked at once).
pub const REFRESH_MS: f64 = 300_000.0;
/// Places asked together per host.
pub const AT_ONCE: usize = 4;
/// The most an icon may weigh (raw bytes), as the core sends them.
pub const MAX_ICON_BYTES: usize = 64 * 1024;

/// The params of a call for `cwd` on `on` (`None`: the host core's own machine).
pub fn params(cwd: &str, on: Option<&str>) -> String {
    let mut p = serde_json::json!({ "cwd": cwd });
    if let Some(on) = on.filter(|o| !o.is_empty()) {
        p["on"] = on.into();
    }
    p.to_string()
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 (padding optional), or `None` for anything else.
pub fn unbase64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = B64.iter().position(|b| *b == c)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Whether the bytes are what `mime` says, and small.
pub fn plausible(mime: &str, b: &[u8]) -> bool {
    if b.is_empty() || b.len() > MAX_ICON_BYTES {
        return false;
    }
    match mime {
        "image/png" => b.starts_with(b"\x89PNG\r\n\x1a\n") && b.get(12..16) == Some(b"IHDR"),
        "image/webp" => b.len() >= 16 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP",
        "image/svg+xml" => match std::str::from_utf8(b) {
            Ok(t) => {
                let l = t.to_ascii_lowercase();
                l.contains("<svg")
                    && !["<script", "<!entity", "<!doctype", "<foreignobject", "javascript:", "@import"].iter().any(|x| l.contains(x))
            }
            Err(_) => false,
        },
        _ => false,
    }
}

/// A `project.icon` answer as the sidebar's picture: `Ok(Some(data URL))`, `Ok(None)` when the
/// project has none (or the folder is nobody's), `Err` when the answer is not one.
pub fn from_answer(text: &str) -> Result<Option<String>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    if !v.is_object() {
        return Err("not an object".into());
    }
    let icon = &v["icon"];
    if icon.is_null() {
        return Ok(None);
    }
    let mime = icon["mime"].as_str().unwrap_or_default();
    let data = icon["data"].as_str().unwrap_or_default();
    // Base64 of MAX_ICON_BYTES, with room for padding.
    if data.len() > MAX_ICON_BYTES.div_ceil(3) * 4 {
        return Ok(None);
    }
    match unbase64(data) {
        Some(bytes) if plausible(mime, &bytes) => Ok(Some(format!("data:{mime};base64,{data}"))),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    #[test]
    fn an_answer_becomes_a_data_url_only_when_its_bytes_match_its_type() {
        let ok = format!(r#"{{"root":"/srv/app","icon":{{"mime":"image/png","data":"{PNG_1X1}","name":"favicon.ico","bytes":70}}}}"#);
        assert_eq!(from_answer(&ok), Ok(Some(format!("data:image/png;base64,{PNG_1X1}"))));
        // Fields this app does not know are ignored (a newer core may add some).
        let more = format!(r#"{{"root":"/a","later":1,"icon":{{"mime":"image/png","data":"{PNG_1X1}","name":"x","bytes":70,"size":[1,1]}}}}"#);
        assert!(from_answer(&more).unwrap().is_some());
        assert_eq!(from_answer(r#"{"root":"/srv/app","icon":null}"#), Ok(None));
        assert_eq!(from_answer(r#"{"root":null,"icon":null}"#), Ok(None));
        // A PNG's bytes said to be an SVG, an unknown type, broken base64, a script: no icon.
        let lie = format!(r#"{{"icon":{{"mime":"image/svg+xml","data":"{PNG_1X1}"}}}}"#);
        assert_eq!(from_answer(&lie), Ok(None));
        let gif = r#"{"icon":{"mime":"image/gif","data":"R0lGODlhAQABAAAAACw="}}"#;
        assert_eq!(from_answer(gif), Ok(None));
        assert_eq!(from_answer(r#"{"icon":{"mime":"image/png","data":"!!!"}}"#), Ok(None));
        let script = r#"{"icon":{"mime":"image/svg+xml","data":"PHN2Zz48c2NyaXB0Lz48L3N2Zz4="}}"#;
        assert_eq!(from_answer(script), Ok(None));
        let svg = r#"{"icon":{"mime":"image/svg+xml","data":"PHN2ZyB2aWV3Qm94PSIwIDAgOCA4Ij48cmVjdCB3aWR0aD0iOCIgaGVpZ2h0PSI4Ii8+PC9zdmc+"}}"#;
        assert!(from_answer(svg).unwrap().unwrap().starts_with("data:image/svg+xml;base64,"));
        // Too big to be one, whatever it holds.
        let big = format!(r#"{{"icon":{{"mime":"image/png","data":"{}"}}}}"#, "A".repeat(MAX_ICON_BYTES * 2));
        assert_eq!(from_answer(&big), Ok(None));
        assert!(from_answer("[]").is_err());
        assert!(from_answer("no").is_err());
    }

    #[test]
    fn base64_decodes_and_refuses_other_alphabets() {
        assert_eq!(unbase64("aGk="), Some(b"hi".to_vec()));
        assert_eq!(unbase64("aGk"), Some(b"hi".to_vec()));
        assert_eq!(unbase64(""), Some(vec![]));
        assert_eq!(unbase64("a-_k"), None);
        assert_eq!(unbase64("aG k="), None);
    }

    #[test]
    fn params_name_the_machine_only_when_there_is_one() {
        assert_eq!(params("/srv/app", None), r#"{"cwd":"/srv/app"}"#);
        assert_eq!(params("/srv/app", Some("")), r#"{"cwd":"/srv/app"}"#);
        let p: serde_json::Value = serde_json::from_str(&params("~/x", Some("vps"))).unwrap();
        assert_eq!(p, serde_json::json!({"cwd": "~/x", "on": "vps"}));
    }
}
