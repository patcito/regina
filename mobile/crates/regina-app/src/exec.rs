//! `machine.exec` as the app asks for it: the mirror of `regina_client::exec`
//! (this crate does not link the client; `mobile/regina/data/src/wire.rs` maps
//! one onto the other). A run goes through [`crate::Backend::exec`] and its
//! answer comes back as [`crate::BackendEvent::Rpc`], the output already decoded
//! to text by the network's worker thread ([`ExecOutput::parse`] reads it).

use serde_json::Value;

/// One run: `argv` (no shell) or a `line` for that machine's shell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecCall {
    pub argv: Vec<String>,
    pub line: Option<String>,
    /// The machine (`None`: the host core's own).
    pub on: Option<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub timeout_secs: Option<u32>,
    pub input: Option<Vec<u8>>,
}

impl ExecCall {
    /// `git <args>` in `cwd` on `on`.
    pub fn git(cwd: &str, args: &[&str], on: Option<&str>) -> Self {
        let mut argv = vec!["git".to_string()];
        argv.extend(args.iter().map(|a| a.to_string()));
        ExecCall { argv, cwd: Some(cwd.to_string()).filter(|c| !c.is_empty()), on: on.map(str::to_string), ..Default::default() }
    }

    /// A shell line on `on`, from that machine's home.
    pub fn line(line: &str, on: Option<&str>) -> Self {
        ExecCall { line: Some(line.to_string()), on: on.map(str::to_string), ..Default::default() }
    }
}

/// What a run did: its output as text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOutput {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
}

impl ExecOutput {
    /// The port's answer (`regina_client::exec::ExecOutput::to_json_text`).
    pub fn parse(text: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("the run's answer is not JSON: {e}"))?;
        if !v.is_object() {
            return Err("the run's answer is not an object".into());
        }
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        Ok(ExecOutput {
            code: v.get("code").and_then(Value::as_i64).map(|c| c as i32),
            signal: v.get("signal").and_then(Value::as_i64).map(|c| c as i32),
            stdout: s("stdout"),
            stderr: s("stderr"),
            truncated: v.get("truncated").and_then(Value::as_bool).unwrap_or(false),
            timed_out: v.get("timed_out").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// The same answer as text (what a backend that runs it itself, the mock, gives).
    pub fn to_text(&self) -> String {
        serde_json::json!({
            "code": self.code, "signal": self.signal, "stdout": self.stdout, "stderr": self.stderr,
            "truncated": self.truncated, "timed_out": self.timed_out, "ms": 0,
        })
        .to_string()
    }

    pub fn ok(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }

    /// What a failed run said, for a person: its stderr, else its stdout, else how it ended.
    pub fn why(&self) -> String {
        let e = self.stderr.trim();
        let o = self.stdout.trim();
        if !e.is_empty() {
            e.to_string()
        } else if !o.is_empty() {
            o.to_string()
        } else if self.timed_out {
            "it ran out of time".into()
        } else if let Some(s) = self.signal {
            format!("it was ended by signal {s}")
        } else {
            format!("it exited with {}", self.code.unwrap_or(-1))
        }
    }

    /// Exit code 0 and these words on stdout.
    pub fn done(code: i32, stdout: &str) -> Self {
        ExecOutput { code: Some(code), stdout: stdout.to_string(), ..Default::default() }
    }

    /// A failure with these words on stderr.
    pub fn failed(code: i32, stderr: &str) -> Self {
        ExecOutput { code: Some(code), stderr: stderr.to_string(), ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_reads_back_and_says_why_it_failed() {
        let ok = ExecOutput::done(0, "main\n");
        assert_eq!(ExecOutput::parse(&ok.to_text()).unwrap(), ok);
        assert!(ok.ok());
        let bad = ExecOutput::failed(128, "fatal: not a git repository (or any of the parent directories): .git\n");
        assert!(!bad.ok());
        assert!(bad.why().starts_with("fatal: not a git repository"));
        assert_eq!(ExecOutput { timed_out: true, code: Some(0), ..Default::default() }.why(), "it ran out of time");
        assert_eq!(ExecOutput { signal: Some(9), ..Default::default() }.why(), "it was ended by signal 9");
        assert!(ExecOutput::parse("[]").is_err());
        assert!(ExecOutput::parse("no").is_err());
        let call = ExecCall::git("/srv/api", &["status"], Some("vps"));
        assert_eq!(call.argv, ["git", "status"]);
        assert_eq!((call.cwd.as_deref(), call.on.as_deref()), (Some("/srv/api"), Some("vps")));
        assert_eq!(ExecCall::git("", &["x"], None).cwd, None);
    }
}
