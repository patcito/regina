//! `machine.exec`: run one program (or a shell line) on the core's machine or
//! on a machine it reaches, and read what it printed. The core's own types are
//! `herdr-core`'s `ExecParams` and `ExecResult` (core/crates/herdr-core/src/api/types.rs):
//! the output comes base64, the input goes base64. This is the typed front over
//! the generic call: [`ExecCall::params`] is the request body, [`ExecOutput::from_reply`]
//! reads the answer, and [`crate::port::Request::Exec`] runs one on the network's
//! worker thread and answers its [`ExecOutput::to_json_text`].

use serde_json::{Value, json};

/// The core method.
pub const METHOD: &str = "machine.exec";

/// The core's own limit on a run (`timeout`, "at most 600").
pub const MAX_TIMEOUT_SECS: u32 = 600;

/// One run: `argv` (no shell) or a `line` for that machine's shell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecCall {
    pub argv: Vec<String>,
    /// A shell line instead of `argv` (`sh -c` there; `%COMSPEC% /d /s /c` on Windows).
    pub line: Option<String>,
    /// The machine (`rgn machine ls`); `None`: the core's own.
    pub on: Option<String>,
    /// Where it starts (default: the core's folder; with `on`, that machine's home).
    pub cwd: Option<String>,
    /// Set on top of the core's environment.
    pub env: Vec<(String, String)>,
    /// Seconds before it is ended (the core's default is 60, its most 600).
    pub timeout_secs: Option<u32>,
    /// Bytes for its stdin (without: stdin is closed).
    pub input: Option<Vec<u8>>,
}

impl ExecCall {
    /// `git <args>` in `cwd`, on `on`.
    pub fn git(cwd: &str, args: &[&str], on: Option<&str>) -> Self {
        let mut argv = vec!["git".to_string()];
        argv.extend(args.iter().map(|a| a.to_string()));
        ExecCall { argv, cwd: Some(cwd.to_string()).filter(|c| !c.is_empty()), on: on.map(str::to_string), ..Default::default() }
    }

    /// The `machine.exec` body, or why it cannot be sent.
    pub fn params(&self) -> Result<Value, String> {
        let mut p = serde_json::Map::new();
        match (&self.line, self.argv.is_empty()) {
            (Some(line), true) if !line.trim().is_empty() => {
                p.insert("line".into(), json!(line));
            }
            (None, false) => {
                p.insert("argv".into(), json!(self.argv));
            }
            (Some(_), false) => return Err("give argv or a line, not both".into()),
            _ => return Err("nothing to run".into()),
        }
        if let Some(on) = self.on.as_deref().filter(|o| !o.is_empty()) {
            p.insert("on".into(), json!(on));
        }
        if let Some(cwd) = self.cwd.as_deref().filter(|c| !c.is_empty()) {
            p.insert("cwd".into(), json!(cwd));
        }
        if !self.env.is_empty() {
            let env: serde_json::Map<String, Value> = self.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            p.insert("env".into(), Value::Object(env));
        }
        if let Some(t) = self.timeout_secs {
            p.insert("timeout".into(), json!(t.clamp(1, MAX_TIMEOUT_SECS)));
        }
        if let Some(input) = &self.input {
            p.insert("input".into(), json!(b64_encode(input)));
        }
        Ok(Value::Object(p))
    }
}

/// What a run did, its output decoded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOutput {
    /// Its exit code; `None` when a signal ended it.
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// It wrote more than the core kept.
    pub truncated: bool,
    /// It ran out of time and was ended.
    pub timed_out: bool,
    pub ms: u64,
}

impl ExecOutput {
    /// The core's `ExecResult` (stdout and stderr base64).
    pub fn from_reply(v: &Value) -> Result<Self, String> {
        let b = |k: &str| -> Result<Vec<u8>, String> {
            match v.get(k) {
                None | Some(Value::Null) => Ok(Vec::new()),
                Some(Value::String(s)) => b64_decode(s).ok_or_else(|| format!("machine.exec: {k} is not base64")),
                Some(_) => Err(format!("machine.exec: {k} is not text")),
            }
        };
        if !v.is_object() {
            return Err("machine.exec: the answer is not an object".into());
        }
        Ok(ExecOutput {
            code: v.get("code").and_then(Value::as_i64).map(|c| c as i32),
            signal: v.get("signal").and_then(Value::as_i64).map(|c| c as i32),
            stdout: b("stdout")?,
            stderr: b("stderr")?,
            truncated: v.get("truncated").and_then(Value::as_bool).unwrap_or(false),
            timed_out: v.get("timed_out").and_then(Value::as_bool).unwrap_or(false),
            ms: v.get("ms").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    /// It ended by itself with exit code 0.
    pub fn ok(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }

    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    /// The answer the port gives for [`crate::port::Request::Exec`]: the same
    /// fields with stdout and stderr as text (lossy UTF-8), for an app that reads JSON.
    pub fn to_json_text(&self) -> String {
        json!({
            "code": self.code,
            "signal": self.signal,
            "stdout": self.stdout_text(),
            "stderr": self.stderr_text(),
            "truncated": self.truncated,
            "timed_out": self.timed_out,
            "ms": self.ms,
        })
        .to_string()
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace()) {
        if c == b'=' {
            break;
        }
        let v = B64.iter().position(|&b| b == c)? as u32;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_git_call_is_argv_in_its_folder_on_its_machine() {
        let call = ExecCall::git("/srv/api", &["rev-parse", "--abbrev-ref", "HEAD"], Some("vps"));
        assert_eq!(
            call.params().unwrap(),
            json!({"argv": ["git", "rev-parse", "--abbrev-ref", "HEAD"], "on": "vps", "cwd": "/srv/api"})
        );
        // The core's own machine: no `on`; no folder: none sent (the core's, or the machine's home).
        assert_eq!(ExecCall::git("", &["status"], None).params().unwrap(), json!({"argv": ["git", "status"]}));
    }

    #[test]
    fn a_line_env_timeout_and_input_are_sent_as_the_core_takes_them() {
        let call = ExecCall {
            line: Some("printf %s \"$HOME\"".into()),
            env: vec![("LC_ALL".into(), "C".into())],
            timeout_secs: Some(9000),
            input: Some(b"hi\n".to_vec()),
            ..Default::default()
        };
        assert_eq!(
            call.params().unwrap(),
            json!({"line": "printf %s \"$HOME\"", "env": {"LC_ALL": "C"}, "timeout": 600, "input": "aGkK"})
        );
        assert!(ExecCall::default().params().is_err(), "nothing to run");
        assert!(ExecCall { argv: vec!["x".into()], line: Some("y".into()), ..Default::default() }.params().is_err());
    }

    #[test]
    fn the_answer_is_decoded_and_its_failures_named() {
        let out = ExecOutput::from_reply(&json!({
            "code": 0, "signal": null, "stdout": b64_encode("main\n".as_bytes()), "stderr": "",
            "truncated": false, "timed_out": false, "ms": 12
        }))
        .unwrap();
        assert!(out.ok());
        assert_eq!(out.stdout_text(), "main\n");
        assert_eq!(out.ms, 12);
        let text: Value = serde_json::from_str(&out.to_json_text()).unwrap();
        assert_eq!(text["stdout"], "main\n");
        assert_eq!(text["code"], 0);
        // A signal, a timeout: not ok.
        let killed = ExecOutput::from_reply(&json!({"code": null, "signal": 9, "stdout": "", "stderr": ""})).unwrap();
        assert!(!killed.ok() && killed.signal == Some(9));
        let late = ExecOutput::from_reply(&json!({"code": 0, "timed_out": true})).unwrap();
        assert!(!late.ok());
        assert!(ExecOutput::from_reply(&json!({"stdout": "@@@"})).is_err());
        assert!(ExecOutput::from_reply(&json!("no")).is_err());
    }

    #[test]
    fn base64_round_trips_every_length() {
        for n in 0..40u8 {
            let bytes: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37).wrapping_add(200)).collect();
            assert_eq!(b64_decode(&b64_encode(&bytes)).unwrap(), bytes, "{n}");
        }
        assert_eq!(b64_encode(b"Man"), "TWFu");
        assert_eq!(b64_decode("TWE=").unwrap(), b"Ma");
    }
}
