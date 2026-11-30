//! `rgn file …`: read, write and edit files here or on a machine.

use super::*;
use crate::api::{Edit, FileAt, FileEditParams, FileReadParams, FileWriteParams};

#[derive(Subcommand)]
pub(super) enum FileCmd {
    /// Print a text file, or lines of it (--offset, --limit).
    Read(FileReadParams),
    /// Write what is piped in as the file, making missing folders.
    Write(FileWriteParams),
    /// Replace exact text found once (--old X --new Y, repeatable); all or none.
    Edit(FileEditParams),
}

/// What is piped into rgn, at most `max` bytes.
pub(super) fn piped(max: usize) -> Result<Vec<u8>, RpcError> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(RpcError::new("usage", "nothing piped in", "pipe it in: rgn ... < file"));
    }
    let mut bytes = Vec::new();
    stdin.lock().take(max as u64 + 1).read_to_end(&mut bytes).map_err(|e| RpcError::internal(e.to_string()))?;
    if bytes.len() > max {
        return Err(RpcError::invalid_params(format!("at most {} MB piped in", max >> 20)));
    }
    Ok(bytes)
}

/// `file read --bytes`: the file's bytes to stdout, a piece per call; it
/// must not change meanwhile.
fn download(at: &FileAt, call: &impl Fn(&str, Value) -> Result<Value, RpcError>) -> Result<(), RpcError> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let (mut offset, mut first): (u64, Option<(Value, Value)>) = (0, None);
    loop {
        let mut ask = to(at);
        ask["offset"] = offset.into();
        let r = call("file.read_bytes", ask)?;
        let now = (r["size"].clone(), r["modified_ms"].clone());
        if first.get_or_insert_with(|| now.clone()) != &now {
            return Err(RpcError::new("changed", format!("{} changed while it was read", at.path), "read it again"));
        }
        let bytes = crate::put::decode(r["data"].as_str().unwrap_or_default()).unwrap_or_default();
        out.write_all(&bytes).map_err(|e| RpcError::internal(e.to_string()))?;
        offset += bytes.len() as u64;
        if r["eof"] == true {
            return out.flush().map_err(|e| RpcError::internal(e.to_string()));
        }
    }
}

/// The prefix `rgn cp` would read as a machine in `text` (`machine:path`).
pub(super) fn machine_prefix(text: &str) -> Option<&str> {
    text.split_once(':').map(|(m, _)| m).filter(|m| !m.is_empty() && !m.contains(['/', '\\']))
}

/// `rgn cp` names a side `machine:path` (as scp), else a path here. Where
/// `X:` can be a drive (`drives`, Windows), a one-letter prefix is one unless
/// it names a machine (`known`); elsewhere any prefix is a machine, one-letter
/// aliases too.
pub(super) fn side(text: &str, drives: bool, known: &dyn Fn(&str) -> bool) -> FileAt {
    let mut at = match machine_prefix(text) {
        Some(m) if !(drives && m.len() == 1 && !known(m)) => {
            FileAt { path: text[m.len() + 1..].into(), on: Some(m.into()), cwd: None }
        }
        _ => FileAt { path: text.into(), on: None, cwd: None },
    };
    here_unless_on(&mut at);
    at
}

/// The caller's folder for a path here (the core's may be elsewhere).
fn here_unless_on(at: &mut FileAt) {
    if at.on.is_none() {
        at.cwd = from_here(at.cwd.take());
    }
}

pub(super) fn file(
    action: FileCmd,
    asked: bool,
    call: impl Fn(&str, Value) -> Result<Value, RpcError>,
) -> Result<Option<Out>, RpcError> {
    Ok(Some(match action {
        FileCmd::Read(mut p) => {
            here_unless_on(&mut p.at);
            if p.bytes {
                download(&p.at, &call)?;
                return Ok(None);
            }
            let r = call("file.read", to(&p))?;
            if asked {
                return Ok(Some(Out { json: r, human: String::new() }));
            }
            // Text, even when piped, as `rgn read` does.
            use std::io::Write;
            let _ = std::io::stdout().write_all(r["text"].as_str().unwrap_or_default().as_bytes());
            let (first, last, lines) = (r["first"].as_u64(), r["last"].as_u64(), r["lines"].as_u64());
            if first > Some(1) || last < lines {
                eprintln!("[rgn] lines {}-{} of {}", r["first"], r["last"], r["lines"]);
            }
            return Ok(None);
        }
        FileCmd::Write(mut p) => {
            here_unless_on(&mut p.at);
            p.data = crate::put::encode(&piped(crate::files::MAX_BYTES)?);
            let r = call("file.write", to(&p))?;
            let human = format!("wrote {} ({} bytes)", r["path"].as_str().unwrap_or_default(), r["bytes"]);
            Out { json: r, human }
        }
        FileCmd::Edit(mut p) => {
            here_unless_on(&mut p.at);
            if p.old.len() != p.new.len() {
                return Err(RpcError::new("usage", "give a --new for each --old", "--old X --new Y"));
            }
            p.edits = p.old.drain(..).zip(p.new.drain(..)).map(|(old, new)| Edit { old, new }).collect();
            let r = call("file.edit", to(&p))?;
            let human = format!("edited {}", r["path"].as_str().unwrap_or_default());
            Out { json: r, human }
        }
    }))
}
