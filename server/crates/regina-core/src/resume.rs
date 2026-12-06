//! OSC 7577 resume records (COMPAT T8): a program in a kept terminal names
//! the command that resumes it. Authenticated with the per-terminal token.
//! Body: `pid=P:time=T:argv=B64,B64..[:cwd=B64]:mac=<sha256 hex>`.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Digest;

const MAX: usize = 8192;

/// A kept terminal's resume state as `terminals.json` keeps it (the record's
/// `resume`, COMPAT S3): the token its program was given and the last
/// verified record. Saved with the registry, so a core restart (the program
/// keeps running and may report again with the same token) and a reboot (the
/// next core starts the recorded command) both still have it. Never shown in
/// any API reply.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Saved {
    /// `OSC7577_TOKEN` of the running program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The verified record: the command that resumes the program...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    /// ...and its folder (empty: the terminal's).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    /// The process that reported it (the agent): a record whose process
    /// ended while the terminal still runs is forgotten ([`owner_gone`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    /// Fields of the previous server's format (`user`, `root`, `words`,
    /// `launch`, `rearmed`), read once by [`Saved::command`] and dropped at
    /// the next change.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Reads a record's `resume` without ever failing the whole registry: a
/// value of an unexpected shape is dropped (the terminal then just has no
/// resume record), never a reason to set `terminals.json` aside.
pub fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Saved>, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

impl Saved {
    /// The (argv, cwd) to resume, if a record was verified. A registry the
    /// previous server wrote (`rgn migrate`) names it in `words`: the latest
    /// record whose owner no other record is an ancestor of.
    pub fn command(&self) -> Option<(Vec<String>, String)> {
        if let Some(argv) = self.argv.as_ref().filter(|a| !a.is_empty()) {
            return Some((argv.clone(), self.cwd.clone()));
        }
        let words = self.extra.get("words")?.as_object()?;
        let records: Vec<(u64, &Value)> =
            words.values().filter_map(|w| Some((w["offset"].as_u64().unwrap_or(0), w.get("record").filter(|r| r.is_object())?))).collect();
        let outer = |r: &Value| {
            let anc = r["ancestors"].as_array();
            !records.iter().any(|(_, o)| anc.is_some_and(|a| a.contains(&o["owner"])))
        };
        let (_, r) = records.iter().filter(|(_, r)| outer(r)).max_by_key(|(off, _)| *off)?;
        let argv: Vec<String> = r["argv"].as_array()?.iter().map(|x| x.as_str().map(String::from)).collect::<Option<_>>()?;
        if argv.is_empty() {
            return None;
        }
        let cwd = r["reported_cwd"].as_str().or_else(|| r["owner_cwd"].as_str()).unwrap_or("").to_string();
        Some((argv, cwd))
    }

    /// A new program got `token`: what an earlier one reported still stands
    /// until it is used (or replaced by the new program's own record).
    pub fn set_token(&mut self, token: String) {
        let cmd = self.command();
        *self = Saved { token: Some(token), ..Saved::default() };
        if let Some((argv, cwd)) = cmd {
            self.argv = Some(argv);
            self.cwd = cwd;
        }
    }

    /// A verified record replaces the previous one.
    pub fn set_command(&mut self, argv: Vec<String>, cwd: String, pid: i32) {
        self.extra.clear();
        self.argv = Some(argv);
        self.cwd = cwd;
        self.pid = Some(i64::from(pid));
    }

    /// The record was used (or its program is gone): forget it.
    pub fn clear_command(&mut self) {
        self.extra.clear();
        self.argv = None;
        self.cwd.clear();
        self.pid = None;
    }
}

/// The (argv, cwd, reporting pid) a valid record names.
pub fn verify(body: &[u8], token: Option<&str>, root: Option<i64>) -> Option<(Vec<String>, String, i32)> {
    let token = token?;
    if body.len() > MAX {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    let (before, mac) = text.rsplit_once(":mac=")?;
    let want = regina_proto::direct::hex(&sha2::Sha256::digest(format!("{before}:{token}").as_bytes()));
    if !regina_proto::direct::ct_eq(want.as_bytes(), mac.trim().as_bytes()) {
        return None;
    }
    let b64 = base64::engine::general_purpose::STANDARD;
    let (mut pid, mut time, mut argv, mut cwd) = (None, None, None, String::new());
    for kv in before.split(':') {
        let (k, v) = kv.split_once('=')?;
        match k {
            "pid" => pid = v.parse::<i32>().ok(),
            "time" => time = v.parse::<i64>().ok(),
            "argv" => {
                let words: Option<Vec<String>> =
                    v.split(',').map(|w| b64.decode(w).ok().and_then(|b| String::from_utf8(b).ok())).collect();
                argv = words.filter(|w| !w.is_empty());
            }
            "cwd" => cwd = String::from_utf8(b64.decode(v).ok()?).ok()?,
            _ => {}
        }
    }
    let now = crate::store::now_ms() as i64 / 1000;
    if (now - time?).abs() > 60 {
        return None;
    }
    let pid = pid?;
    if !owned_descendant(pid, root?) {
        return None;
    }
    Some((argv?, cwd, pid))
}

/// How long the reporting process must have been gone, with the terminal
/// still running, before its record is forgotten. A host shutdown ends the
/// agent a moment before its shell and holder: that must not cost the
/// record the next boot resumes from.
pub const OWNER_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// One look at the reporting process (`alive`) while the terminal runs:
/// true once it has been gone for [`OWNER_GRACE`] (the agent exited and the
/// terminal went on: nothing to resume any more). `gone` holds when it was
/// first seen gone.
pub fn owner_gone(gone: &mut Option<std::time::Instant>, alive: bool, now: std::time::Instant) -> bool {
    if alive {
        *gone = None;
        return false;
    }
    let since = *gone.get_or_insert(now);
    now.duration_since(since) >= OWNER_GRACE
}

/// The process is alive, ours, and under the terminal's root process.
pub(crate) fn owned_descendant(pid: i32, root: i64) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(md) = std::fs::metadata(format!("/proc/{pid}")) else { return false };
        use std::os::unix::fs::MetadataExt;
        if md.uid() != unsafe { libc::getuid() } {
            return false;
        }
        let mut p = pid;
        for _ in 0..64 {
            if i64::from(p) == root {
                return true;
            }
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{p}/stat")) else { return false };
            let Some(after) = stat.rsplit_once(')').map(|x| x.1) else { return false };
            let Some(pp) = after.split_whitespace().nth(1).and_then(|x| x.parse::<i32>().ok()) else { return false };
            if pp <= 1 {
                return false;
            }
            p = pp;
        }
        false
    }
    #[cfg(windows)]
    {
        if pid <= 0 || !regina_holder::pipe::same_user(pid as u32) {
            return false;
        }
        let mut p = pid;
        for _ in 0..64 {
            if i64::from(p) == root {
                return true;
            }
            match crate::platform::parent_pid(p) {
                Some(pp) if pp > 0 && pp != p => p = pp,
                _ => return false,
            }
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        let me = unsafe { libc::getuid() };
        if !crate::platform::parent_and_uid(pid).is_some_and(|(_, uid)| uid == me) {
            return false;
        }
        let mut p = pid;
        for _ in 0..64 {
            if i64::from(p) == root {
                return true;
            }
            match crate::platform::parent_and_uid(p) {
                Some((pp, _)) if pp > 1 && pp != p => p = pp,
                _ => return false,
            }
        }
        false
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (pid, root);
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mac_is_checked() {
        let token = "0123456789abcdef0123456789abcdef";
        let me = std::process::id();
        let body = format!("pid={me}:time={}:argv=Y2xhdWRl,LS1yZXN1bWU=", crate::store::now_ms() / 1000);
        let mac = regina_proto::direct::hex(&<sha2::Sha256 as sha2::Digest>::digest(format!("{body}:{token}").as_bytes()));
        let ok = format!("{body}:mac={mac}");
        let r = super::verify(ok.as_bytes(), Some(token), Some(i64::from(me)));
        assert_eq!(r, Some((vec!["claude".into(), "--resume".into()], String::new(), me as i32)));
        assert!(super::verify(ok.as_bytes(), Some("wrong-token"), Some(i64::from(me))).is_none());
        assert!(super::verify(ok.as_bytes(), Some(token), Some(1)).is_none(), "not under the root");
    }

    use super::Saved;
    use crate::record::{Record, RegistryFile};
    use serde_json::json;

    fn reg(resume: serde_json::Value) -> RegistryFile {
        serde_json::from_value(json!({"next_id": 2, "terminals": {"1": {"address": "t1", "state": "live", "keep": true, "resume": resume}}})).unwrap()
    }

    /// The resume record and the token survive the registry round trip a
    /// core restart or a reboot goes through.
    #[test]
    fn saved_survives_the_registry() {
        let mut rec = Record { address: "t1".into(), state: "live".into(), keep: true, ..Default::default() };
        rec.resume.get_or_insert_default().set_token("ab".repeat(16));
        rec.resume.as_mut().unwrap().set_command(vec!["claude".into(), "--resume".into(), "s1".into()], "/w".into(), 42);
        let mut file = RegistryFile::default();
        file.terminals.insert("1".into(), rec);
        let text = serde_json::to_string(&file).unwrap();
        let back: RegistryFile = serde_json::from_str(&text).unwrap();
        let r = back.terminals["1"].resume.clone().unwrap();
        assert_eq!(r.token.as_deref(), Some("abababababababababababababababab"));
        assert_eq!(r.command(), Some((vec!["claude".into(), "--resume".into(), "s1".into()], "/w".into())));
        assert!(back.terminals["1"].api().get("resume").is_none(), "never in an API reply");
        assert!(!back.terminals["1"].api().to_string().contains("abababab"), "the token is never shown");
    }

    /// A new program (the resumed one) gets a new token; the record stands
    /// until it was used, then it is gone.
    #[test]
    fn token_and_command_lifecycle() {
        let mut s = Saved::default();
        s.set_token("t1".into());
        assert_eq!(s.command(), None);
        s.set_command(vec!["codex".into(), "resume".into(), "x".into()], String::new(), 7);
        s.set_token("t2".into());
        assert_eq!(s.token.as_deref(), Some("t2"));
        assert_eq!(s.command(), Some((vec!["codex".into(), "resume".into(), "x".into()], String::new())));
        s.clear_command();
        assert_eq!(s.command(), None);
        assert_eq!(s.token.as_deref(), Some("t2"));
    }

    /// The previous server's format (`rgn migrate`): the outermost, latest record.
    #[test]
    fn reads_the_previous_servers_words() {
        let id = |pid: u32| json!({"pid": pid, "start": 1});
        let r = reg(json!({
            "token": "cd".repeat(16), "user": "1000", "root": id(10), "launch": null, "rearmed": false,
            "words": {
                "20": {"time": 1, "offset": 5, "record": {"owner": id(20), "ancestors": [id(10)], "argv": ["claude", "--resume", "s"], "reported_cwd": "/p", "owner_cwd": "/q", "gone_since": null}},
                "30": {"time": 2, "offset": 9, "record": {"owner": id(30), "ancestors": [id(20), id(10)], "argv": ["inner"], "reported_cwd": null, "owner_cwd": "/i", "gone_since": null}},
                "40": {"time": 3, "offset": 12, "record": null}
            }
        }));
        let mut s = r.terminals["1"].resume.clone().unwrap();
        assert_eq!(s.token.as_deref(), Some("cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"));
        assert_eq!(s.command(), Some((vec!["claude".into(), "--resume".into(), "s".into()], "/p".into())));
        // Kept across a new token until used; the old fields go.
        s.set_token("new".into());
        assert!(s.extra.is_empty());
        assert_eq!(s.command().unwrap().0[0], "claude");
    }

    /// A `resume` of any other shape never costs the registry.
    #[test]
    fn odd_shapes_are_dropped_not_fatal() {
        assert!(reg(json!("x")).terminals["1"].resume.is_none());
        assert!(reg(json!({"token": 7})).terminals["1"].resume.is_none());
        assert!(reg(json!(null)).terminals["1"].resume.is_none());
        let r = reg(json!({"words": {"1": {"record": {"argv": [1]}}}}));
        assert_eq!(r.terminals["1"].resume.as_ref().unwrap().command(), None);
    }

    /// An agent that exited while its terminal goes on is forgotten, but only
    /// after the grace: a shutdown that ends it just before the rest keeps it.
    #[test]
    fn a_gone_owner_is_forgotten_after_the_grace() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let mut gone = None;
        assert!(!super::owner_gone(&mut gone, true, t0));
        assert!(!super::owner_gone(&mut gone, false, t0), "first seen gone");
        assert!(!super::owner_gone(&mut gone, false, t0 + Duration::from_millis(1900)));
        assert!(super::owner_gone(&mut gone, false, t0 + super::OWNER_GRACE));
        let mut gone = None;
        assert!(!super::owner_gone(&mut gone, false, t0));
        assert!(!super::owner_gone(&mut gone, true, t0 + Duration::from_secs(1)), "back (a new report): reset");
        assert!(!super::owner_gone(&mut gone, false, t0 + Duration::from_secs(3)));
        assert!(super::owner_gone(&mut gone, false, t0 + Duration::from_secs(5)));
    }
}
