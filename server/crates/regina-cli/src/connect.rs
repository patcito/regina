//! `rgn connect`: the API over stdin/stdout (C5), what another core or an
//! app reaches over ssh.

use crate::Ctx;
use crate::args::{self, Kind::*};
use crate::terminal::no_extra;
use regina_proto::RpcResult;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

/// How a line from the client changes what is owed: replies it waits for,
/// and whether the connection turns raw (events, framed).
pub fn classify_line(line: &[u8]) -> (i64, bool) {
    let t = line.trim_ascii();
    if t.is_empty() {
        return (0, false);
    }
    let Ok(v) = serde_json::from_slice::<Value>(t) else { return (1, false) };
    if v.get("id").is_none() && v.get("method").is_some() {
        return (0, false);
    }
    let raw = match v["method"].as_str() {
        Some("events.subscribe") => true,
        Some("hello") => v["params"]["framed"] == true,
        _ => false,
    };
    (1, raw)
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("session", None, Value), ("json", None, Flag)], false)?;
    no_extra(&p.pos, 0)?;
    if let Some(s) = p.value("session") {
        // SAFETY: single-threaded at this point.
        unsafe { std::env::set_var("REGINA_SESSION", s) };
    }
    let client = match ctx.client() {
        Ok(c) => c,
        Err(e) => {
            crate::fail(ctx.json, &e);
            return Ok(5);
        }
    };
    let (_r, sock) = client.into_parts();
    let owed = Arc::new(AtomicI64::new(0));
    let raw = Arc::new(AtomicBool::new(false));
    let eof = Arc::new(AtomicBool::new(false));
    let mut up = sock.try_clone().map_err(|e| crate::client::unavailable(e.to_string()))?;
    let mut down = sock.try_clone().map_err(|e| crate::client::unavailable(e.to_string()))?;
    {
        let (owed, raw, eof) = (owed.clone(), raw.clone(), eof.clone());
        let half = sock.try_clone().map_err(|e| crate::client::unavailable(e.to_string()))?;
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = vec![0u8; 64 * 1024];
            let mut line = Vec::new();
            loop {
                let n = match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                if !raw.load(Ordering::SeqCst) {
                    for b in &buf[..n] {
                        if *b == b'\n' {
                            let (o, r) = classify_line(&line);
                            owed.fetch_add(o, Ordering::SeqCst);
                            if r {
                                raw.store(true, Ordering::SeqCst);
                            }
                            line.clear();
                        } else {
                            line.push(*b);
                        }
                    }
                }
                if up.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            if !line.is_empty() && !raw.load(Ordering::SeqCst) {
                owed.fetch_add(classify_line(&line).0, Ordering::SeqCst);
            }
            eof.store(true, Ordering::SeqCst);
            let _ = half.shutdown(Shutdown::Write);
        });
    }
    let mut out = std::io::stdout().lock();
    let mut buf = vec![0u8; 64 * 1024];
    let mut line = Vec::new();
    let _ = down.set_read_timeout(Some(std::time::Duration::from_millis(50)));
    loop {
        let n = match down.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {
                // After stdin ended, a plain connection is done once every reply came.
                if eof.load(Ordering::SeqCst) && !raw.load(Ordering::SeqCst) && owed.load(Ordering::SeqCst) <= 0 {
                    break;
                }
                continue;
            }
            Err(_) => break,
        };
        if out.write_all(&buf[..n]).and_then(|_| out.flush()).is_err() {
            break;
        }
        if !raw.load(Ordering::SeqCst) {
            for b in &buf[..n] {
                if *b == b'\n' {
                    if let Ok(v) = serde_json::from_slice::<Value>(&line)
                        && v.get("method").is_none()
                    {
                        owed.fetch_sub(1, Ordering::SeqCst);
                    }
                    line.clear();
                } else {
                    line.push(*b);
                }
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::classify_line;

    #[test]
    fn owed_replies() {
        assert_eq!(classify_line(b""), (0, false));
        assert_eq!(classify_line(br#"{"jsonrpc":"2.0","method":"terminal.list"}"#), (0, false));
        assert_eq!(classify_line(br#"{"id":1,"method":"hello","params":{"client":"cli"}}"#), (1, false));
        assert_eq!(classify_line(br#"{"id":1,"method":"hello","params":{"framed":true}}"#), (1, true));
        assert_eq!(classify_line(br#"{"id":"x","method":"events.subscribe"}"#), (1, true));
        assert_eq!(classify_line(b"not json"), (1, false));
    }
}
