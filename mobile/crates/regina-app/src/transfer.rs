//! Files between this computer and a terminal's machine: a pasted image or
//! dropped file sent there (`terminal.put`), a file of that machine saved into
//! this computer's Downloads folder (`file.read_bytes`, a piece at a time).
//!
//! Behaviour is 0.1.27's (`terminal.rs`, `download.rs`, `drag_paths.rs`): a
//! terminal on this computer reads the clipboard itself, one on another machine
//! gets the file copied beside it and its path pasted, quoted, with a trailing
//! space and never Enter. This module is the pure part (names, quoting,
//! requests, answers); `AppCore` runs the calls (core.rs).

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Raw bytes one `terminal.put` carries (the core's own limit).
pub const MAX_PUT: usize = 8 << 20;
/// Bytes one `file.read_bytes` gives.
pub const PIECE: usize = 1 << 20;
/// The most a phone keeps of a downloaded file to hand it to the share sheet (written back in pieces).
pub const MAX_KEEP: usize = 24 << 20;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

pub fn b64_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in text {
        acc = acc << 6 | B64.iter().position(|b| b == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Whether this terminal's program runs on another machine than this
/// computer: a host with no socket here, or a terminal of one of a core's
/// machines (`machine/t7`).
pub fn is_remote(host_has_local_socket: bool, terminal: &str) -> bool {
    !host_has_local_socket || terminal.contains('/')
}

/// The machine a terminal id names (`vps/t7` -> `vps`).
pub fn machine_of(terminal: &str) -> Option<&str> {
    terminal.split_once('/').map(|(m, _)| m)
}

/// Why a path cannot be pasted at all (0.1.27's `validate_paths`): even inside
/// shell quotes a newline becomes Enter in an unbracketed paste.
pub fn validate(paths: &[String]) -> Result<(), &'static str> {
    if paths.is_empty() {
        return Err("No files were dropped");
    }
    if paths.iter().any(|p| p.is_empty() || p.chars().any(char::is_control)) {
        return Err("Paths containing control characters cannot be pasted safely");
    }
    Ok(())
}

/// Paths as the destination shell reads them, with a trailing space, never Enter.
pub fn quote_paths(paths: &[String]) -> Result<String, &'static str> {
    validate(paths)?;
    let quote = |p: &String| {
        if p.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+=:@%~,".contains(c)) {
            return p.clone();
        }
        format!("'{}'", p.replace('\'', "'\\''"))
    };
    let mut out = paths.iter().map(quote).collect::<Vec<_>>().join(" ");
    out.push(' ');
    Ok(out)
}

/// A program and its arguments as one line a POSIX shell reads back as they are.
pub fn shell_words(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+=:@%~,".contains(c)) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The extension of an image's bytes, by what they start with.
pub fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF8") {
        Some("gif")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.starts_with(b"BM") {
        Some("bmp")
    } else {
        None
    }
}

/// The file's name, for messages and to make a local name from.
pub fn name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or(path)
}

/// A file name safe to make here from another machine's path.
pub fn local_name(path: &str) -> String {
    let name = name(path).replace(['/', '\\'], "_");
    let name = name.trim_matches(|c: char| c.is_control()).to_string();
    if name.is_empty() || name == "." || name == ".." {
        "download".into()
    } else {
        name
    }
}

/// The files a phone's picker chose: one `name<TAB>app path` per line. The
/// name is what the person knows the file by (the copy at the path is named
/// after nothing), made safe to make on the other machine and to type into a
/// shell; a line with no path is dropped.
pub fn parse_picked(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (name, path) = l.split_once('\t')?;
            let path = path.trim();
            if path.is_empty() || path.chars().any(char::is_control) {
                return None;
            }
            Some((local_name(name), path.to_string()))
        })
        .collect()
}

/// A picked file's bytes from `fs.readFile`'s answer (`{"base64": ...}`), or why not.
pub fn picked_bytes(result: Result<String, String>) -> Result<Vec<u8>, String> {
    let text = result?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let data = v.get("base64").and_then(Value::as_str).ok_or("the file could not be read")?;
    b64_decode(data).ok_or_else(|| "the file's bytes are not base64".to_string())
}

/// What to tell a person whose paste of the clipboard was refused (`@exact/clipboard`'s error `code`).
pub fn clipboard_refusal(code: &str, message: &str) -> String {
    match code {
        "NotAllowedError" => "Allow pasting from the clipboard, then try again".into(),
        "DataError" => "That clipboard image is too large or not a picture".into(),
        "NotReadableError" => "The clipboard could not be read, try again".into(),
        "NotSupportedError" => "This device cannot paste an image".into(),
        _ if message.is_empty() => "Couldn't read the clipboard".into(),
        _ => format!("Couldn't read the clipboard: {message}"),
    }
}

/// The Downloads folder here: `XDG_DOWNLOAD_DIR` (the environment, then
/// `user-dirs.dirs`) on Linux, else `~/Downloads`.
pub fn downloads_folder() -> PathBuf {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
    if cfg!(target_os = "linux") {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        let dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).ok();
        if let Some(dir) = std::env::var("XDG_DOWNLOAD_DIR").ok().or_else(|| dirs.as_deref().and_then(user_dirs_download)) {
            if let Some(dir) = expand_home(&dir, &home) {
                return dir;
            }
        }
    }
    home.join("Downloads")
}

fn user_dirs_download(text: &str) -> Option<String> {
    text.lines().find_map(|l| Some(l.trim().strip_prefix("XDG_DOWNLOAD_DIR=")?.trim().trim_matches('"').to_owned()))
}

fn expand_home(dir: &str, home: &Path) -> Option<PathBuf> {
    let dir = match dir.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(dir),
    };
    (dir.is_absolute() && dir != home).then_some(dir)
}

/// `terminal.put`'s parameters.
pub fn put_params(terminal: &str, name: &str, bytes: &[u8]) -> Value {
    json!({"terminal": terminal, "name": name, "data": b64_encode(bytes)})
}

/// The path a `terminal.put` answered, or why it refused.
pub fn put_answer(result: Result<String, String>) -> Result<String, String> {
    let text = result?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    match v.get("path").and_then(Value::as_str) {
        Some(p) => Ok(p.to_owned()),
        None => Err("the core gave no path".into()),
    }
}

/// `file.read_bytes` of `path` on `machine` (a relative path from `cwd` there, `~/` its home).
pub fn read_params(machine: Option<&str>, path: &str, cwd: Option<&str>, offset: u64) -> Value {
    // The core has no `~`: a relative path on a machine starts at its home.
    let (path, cwd) = match path.strip_prefix("~/") {
        Some(rest) => (rest, None),
        None => (path, cwd),
    };
    let mut v = json!({"path": path, "offset": offset, "limit": PIECE});
    if let Some(m) = machine {
        v["on"] = m.into();
    }
    if let Some(cwd) = cwd.filter(|c| !c.is_empty() && !path.starts_with('/')) {
        v["cwd"] = cwd.into();
    }
    v
}

/// One piece of a read: its bytes, whether it is the last, the file's size.
pub fn read_answer(result: Result<String, String>) -> Result<(Vec<u8>, bool, u64), String> {
    let v: Value = serde_json::from_str(&result?).map_err(|e| e.to_string())?;
    let data = v.get("data").and_then(Value::as_str).ok_or("the core gave no data")?;
    let bytes = b64_decode(data).ok_or("the core's bytes are not base64")?;
    Ok((bytes, v.get("eof").and_then(Value::as_bool).unwrap_or(false), v.get("size").and_then(Value::as_u64).unwrap_or(0)))
}

/// A part file in `dir` that no one else has, private to this user.
pub fn part_file(dir: &Path, seq: u64) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let part = dir.join(format!(".regina-download-{}-{seq}", std::process::id()));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(&part)?;
    Ok(part)
}

/// The finished part becomes `name` (or `name-2.ext`, ...) without replacing anything.
pub fn publish(part: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let (stem, ext) = match name.rsplit_once('.').filter(|(s, _)| !s.is_empty()) {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.to_string(), String::new()),
    };
    for n in 1.. {
        let to = dir.join(if n == 1 { name.to_string() } else { format!("{stem}-{n}{ext}") });
        match std::fs::hard_link(part, &to) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(to);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// What the person is told when a terminal's put or download ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Done {
    /// The terminal key (`host~terminal`).
    pub key: String,
    /// Paths to paste into it (quoted by the caller), each as that terminal's program sees it.
    pub paste: Vec<String>,
    /// A line for the person: what landed, or why it did not.
    pub notice: String,
    /// A file kept in memory for the share sheet (a phone has no Downloads folder): its name and bytes.
    pub file: Option<(String, Vec<u8>)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for len in 0..40usize {
            let bytes: Vec<u8> = (0..len as u8).map(|b| b.wrapping_mul(37)).collect();
            assert_eq!(b64_decode(&b64_encode(&bytes)).unwrap(), bytes, "{len}");
        }
        assert_eq!(b64_encode(b"hello"), "aGVsbG8=");
        assert!(b64_decode("a!b").is_none());
    }

    #[test]
    fn dropped_paths_are_typed_as_the_shell_reads_them() {
        let q = |v: &[&str]| quote_paths(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
        assert_eq!(q(&["/tmp/shot.png"]), "/tmp/shot.png ");
        assert_eq!(q(&["/tmp/my shot.png", "/a/b"]), "'/tmp/my shot.png' /a/b ");
        assert_eq!(q(&["/tmp/it's.png"]), "'/tmp/it'\\''s.png' ");
        assert_eq!(q(&["/tmp/a,b.txt"]), "/tmp/a,b.txt ");
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        for bad in ["/work/a\nb", "/work/a\rb", "/work/\x1b[201~", "/work/\tfile", "/work/\x7ffile", ""] {
            assert!(quote_paths(&[bad.to_string()]).is_err(), "{bad:?}");
        }
        assert!(quote_paths(&[]).is_err());
    }

    #[test]
    fn a_terminal_is_remote_unless_its_host_is_this_computers_and_it_is_not_a_machines() {
        assert!(!is_remote(true, "t7"));
        assert!(is_remote(false, "t7"));
        assert!(is_remote(true, "vps/t7"));
        assert_eq!(machine_of("vps/t7"), Some("vps"));
        assert_eq!(machine_of("t7"), None);
    }

    #[test]
    fn an_argv_is_one_shell_line_that_reads_back_as_it_was() {
        let w = |v: &[&str]| shell_words(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(w(&["claude", "--model", "opus"]), "claude --model opus");
        assert_eq!(w(&["echo", "a b", "it's", ""]), r#"echo 'a b' 'it'\''s' ''"#);
    }

    #[test]
    fn images_are_known_by_their_first_bytes() {
        assert_eq!(image_ext(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(image_ext(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpg"));
        assert_eq!(image_ext(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(image_ext(b"not an image"), None);
    }

    #[test]
    fn a_pickers_files_are_named_as_the_person_knows_them() {
        let lines = "IMG 0042.jpg\tapp:/tmp/picked/3-1.jpg\n../../evil.sh\tapp:/tmp/picked/3-2.sh\nno path\n\tapp:/tmp/picked/3-3.bin\nbad\tapp:/tmp/x\u{1b}y";
        let got = parse_picked(lines);
        assert_eq!(
            got,
            vec![
                ("IMG 0042.jpg".to_string(), "app:/tmp/picked/3-1.jpg".to_string()),
                ("evil.sh".to_string(), "app:/tmp/picked/3-2.sh".to_string()),
                ("download".to_string(), "app:/tmp/picked/3-3.bin".to_string()),
            ]
        );
    }

    #[test]
    fn a_picked_files_bytes_come_from_the_storage_answer() {
        assert_eq!(picked_bytes(Ok(format!(r#"{{"base64":"{}"}}"#, b64_encode(b"photo")))).unwrap(), b"photo");
        assert!(picked_bytes(Ok("{}".into())).is_err());
        assert!(picked_bytes(Err("denied".into())).is_err());
    }

    #[test]
    fn a_refused_clipboard_read_is_said_plainly() {
        assert_eq!(clipboard_refusal("NotAllowedError", "x"), "Allow pasting from the clipboard, then try again");
        assert!(clipboard_refusal("DataError", "").contains("too large"));
        assert_eq!(clipboard_refusal("Other", ""), "Couldn't read the clipboard");
        assert_eq!(clipboard_refusal("Other", "boom"), "Couldn't read the clipboard: boom");
    }

    #[test]
    fn a_remote_path_makes_a_safe_local_name() {
        assert_eq!(local_name("/srv/app/report.pdf"), "report.pdf");
        assert_eq!(local_name("/srv/app/"), "app");
        assert_eq!(local_name(".."), "download");
        assert_eq!(local_name("a\\b"), "b");
    }

    #[test]
    fn read_params_start_relative_paths_in_the_terminals_folder_and_tilde_at_home() {
        let v = read_params(Some("vps"), "out.log", Some("/srv/app"), 0);
        assert_eq!((v["on"].as_str(), v["cwd"].as_str(), v["path"].as_str()), (Some("vps"), Some("/srv/app"), Some("out.log")));
        let v = read_params(None, "~/notes.txt", Some("/srv/app"), 4);
        assert_eq!((v["path"].as_str(), v.get("cwd"), v["offset"].as_u64()), (Some("notes.txt"), None, Some(4)));
        let v = read_params(None, "/etc/hosts", Some("/srv/app"), 0);
        assert!(v.get("cwd").is_none());
    }

    #[test]
    fn answers_are_read_and_refusals_say_why() {
        assert_eq!(put_answer(Ok(r#"{"path":"/s/files/t7/a.png","bytes":3}"#.into())).unwrap(), "/s/files/t7/a.png");
        assert!(put_answer(Err("too big".into())).is_err());
        let (bytes, eof, size) = read_answer(Ok(format!(r#"{{"data":"{}","eof":true,"size":5}}"#, b64_encode(b"hello")))).unwrap();
        assert_eq!((bytes.as_slice(), eof, size), (&b"hello"[..], true, 5));
    }

    #[test]
    fn a_download_never_replaces_a_file() {
        let dir = std::env::temp_dir().join(format!("regina-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (i, body) in ["one", "two"].iter().enumerate() {
            let part = part_file(&dir, i as u64).unwrap();
            std::fs::write(&part, body).unwrap();
            let landed = publish(&part, &dir, "r.txt").unwrap();
            assert_eq!(std::fs::read_to_string(&landed).unwrap(), *body);
            assert!(!part.exists());
        }
        assert_eq!(std::fs::read_to_string(dir.join("r-2.txt")).unwrap(), "two");
        assert_eq!(std::fs::read_to_string(dir.join("r.txt")).unwrap(), "one");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
