//! `rgn attach [t] [--observe] [--history N]`: puts this tty on a terminal
//! through a framed connection (C3).

use crate::Ctx;
use crate::args::{self, Kind::*, usage};
use crate::client::{Framed, unavailable};
use crate::terminal::no_extra;
use regina_proto::frame::{self, Decoder};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::io::{IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

static WINCH: AtomicBool = AtomicBool::new(false);

extern "C" fn on_winch(_: libc::c_int) {
    WINCH.store(true, Ordering::SeqCst);
}

fn tty_size() -> (u16, u16) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
        (ws.ws_col, ws.ws_row)
    } else {
        (80, 24)
    }
}

/// Restores the tty's settings when dropped.
struct Raw(Option<libc::termios>);

impl Raw {
    fn on() -> Raw {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(0, &mut t) } != 0 {
            return Raw(None);
        }
        let mut raw = t;
        unsafe {
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
        }
        Raw(Some(t))
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, t) };
        }
    }
}

const PATTERNS: [(&[u8], &[u8]); 3] = [(b"\x1b[?1004l", b"\x1b[?1004h"), (b"\x1b[?9001h", b""), (b"\x1b[?9001l", b"")];

/// Rewrites what the outer terminal must not get (focus reports stay on,
/// win32-input-mode is dropped), across reads.
#[derive(Default)]
pub struct Filter {
    carry: Vec<u8>,
}

impl Filter {
    pub fn apply(&mut self, input: &[u8]) -> Vec<u8> {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(input);
        let mut out = Vec::with_capacity(buf.len());
        let mut i = 0;
        'outer: while i < buf.len() {
            if buf[i] == 0x1b {
                for (pat, rep) in PATTERNS {
                    let rest = &buf[i..];
                    if rest.starts_with(pat) {
                        out.extend_from_slice(rep);
                        i += pat.len();
                        continue 'outer;
                    }
                    if rest.len() < pat.len() && pat.starts_with(rest) {
                        self.carry = rest.to_vec();
                        return out;
                    }
                }
            }
            out.push(buf[i]);
            i += 1;
        }
        out
    }
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("observe", None, Flag), ("history", None, Value)], false)?;
    no_extra(&p.pos, 1)?;
    let observe = p.has("observe");
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if !tty && !observe {
        return Err(usage("attach needs a terminal here (or --observe to just watch)"));
    }
    let detach = regina_core::config::detach_byte(&ctx.config.detach_key).ok_or_else(|| {
        RpcError::new("config", format!("bad detach_key {:?}: use ctrl+<a-z@[\\]^_>", ctx.config.detach_key)).hint("fix ~/.config/regina-core/config.toml")
    })?;
    let history = p.num::<u64>("history")?.unwrap_or(0);
    let t = match p.pos(0) {
        Some(t) => t.to_string(),
        None if tty => crate::terminal::pick(ctx, false)?.ok_or_else(|| RpcError::new("cancelled", "nothing picked"))?,
        None => return Err(RpcError::new("needs_target", "no terminal given").hint("pass an address like t7 or a name")),
    };
    // Starts a core if none answers.
    drop(ctx.client()?);
    let paths = ctx.paths()?;
    let caller = ctx.caller();
    let f = Framed::open(&paths.socket, "cli")?;
    let (cols, rows) = tty_size();
    let w = Arc::new(Mutex::new(f.write));
    let send = |w: &Arc<Mutex<std::os::unix::net::UnixStream>>, ch: u32, kind: u8, payload: &[u8]| -> bool {
        w.lock().unwrap().write_all(&frame::encode(ch, kind, payload)).is_ok()
    };
    let req = regina_proto::rpc::request(
        &json!(1),
        "terminal.attach",
        json!({"terminal": t, "cols": cols, "rows": rows, "history": history, "observe": observe, "caller": caller}),
    );
    send(&w, 0, frame::DATA, &serde_json::to_vec(&req).unwrap());
    let mut read = f.read;
    let mut dec = Decoder::default();
    dec.push(&f.early);
    let mut buf = vec![0u8; 64 * 1024];
    // The reply first.
    let mut early = Vec::new();
    let channel = loop {
        let fr = match dec.next_frame() {
            Ok(Some(fr)) => fr,
            Ok(None) => {
                let n = read.read(&mut buf).map_err(|e| unavailable(e.to_string()))?;
                if n == 0 {
                    return Err(unavailable("the core closed the connection"));
                }
                dec.push(&buf[..n]);
                continue;
            }
            Err(e) => return Err(RpcError::internal(e.to_string())),
        };
        if fr.channel == 0 && fr.kind == frame::PING {
            send(&w, 0, frame::PONG, &fr.payload);
        } else if fr.channel == 0 && fr.kind == frame::DATA {
            let v: Value = serde_json::from_slice(&fr.payload).unwrap_or(Value::Null);
            if v["id"] == json!(1) {
                if let Some(e) = v.get("error") {
                    return Err(RpcError::from_json(e));
                }
                break v["result"]["channel"].as_u64().unwrap_or(0) as u32;
            }
        } else if fr.channel != 0 {
            early.push(fr);
        }
    };
    let addr = t.clone();
    let raw = if tty { Some(Raw::on()) } else { None };
    if tty {
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_winch as *const () as usize;
            libc::sigaction(libc::SIGWINCH, &sa, std::ptr::null_mut());
        }
    }
    let detached = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    if tty {
        let (w, detached, done) = (w.clone(), detached.clone(), done.clone());
        std::thread::spawn(move || {
            let mut b = [0u8; 4096];
            let fd = std::io::stdin().as_raw_fd();
            while !done.load(Ordering::SeqCst) {
                if WINCH.swap(false, Ordering::SeqCst) && !observe {
                    let (c, r) = tty_size();
                    send(&w, channel, frame::RESIZE, &frame::size_payload(c, r));
                }
                let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                if unsafe { libc::poll(&mut pfd, 1, 100) } <= 0 {
                    continue;
                }
                let n = match std::io::stdin().read(&mut b) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let chunk = &b[..n];
                if let Some(i) = chunk.iter().position(|x| *x == detach) {
                    if i > 0 && !observe {
                        send(&w, channel, frame::DATA, &chunk[..i]);
                    }
                    detached.store(true, Ordering::SeqCst);
                    send(&w, channel, frame::CLOSE, b"");
                    break;
                }
                if !observe {
                    send(&w, channel, frame::DATA, chunk);
                }
            }
        });
    }
    let mut out = std::io::stdout();
    let mut filter = Filter::default();
    let mut ended: Option<String> = None;
    let mut handle = |fr: frame::Frame, out: &mut std::io::Stdout, ended: &mut Option<String>| -> bool {
        if fr.channel == 0 {
            if fr.kind == frame::PING {
                send(&w, 0, frame::PONG, &fr.payload);
            }
            return true;
        }
        if fr.channel != channel {
            return true;
        }
        match fr.kind {
            frame::DATA => {
                let _ = out.write_all(&filter.apply(&fr.payload));
                let _ = out.flush();
                send(&w, channel, frame::CREDIT, &(fr.payload.len() as u32).to_le_bytes());
            }
            frame::HISTORY => {
                send(&w, channel, frame::CREDIT, &(fr.payload.len() as u32 + 6).to_le_bytes());
            }
            frame::CLOSE => {
                if !fr.payload.is_empty() {
                    let v: Value = serde_json::from_slice(&fr.payload).unwrap_or(Value::Null);
                    *ended = Some(v["reason"].as_str().filter(|r| !r.is_empty()).unwrap_or("closed").to_string());
                }
                return false;
            }
            _ => {}
        }
        true
    };
    let mut open = true;
    for fr in early {
        open &= handle(fr, &mut out, &mut ended);
    }
    let mut lost = false;
    while open {
        match dec.next_frame() {
            Ok(Some(fr)) => open = handle(fr, &mut out, &mut ended),
            Ok(None) => match read.read(&mut buf) {
                Ok(0) | Err(_) => {
                    lost = !detached.load(Ordering::SeqCst);
                    break;
                }
                Ok(n) => dec.push(&buf[..n]),
            },
            Err(_) => {
                lost = true;
                break;
            }
        }
    }
    done.store(true, Ordering::SeqCst);
    if tty {
        let _ = out.write_all(b"\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1004l\x1b[<u\x1b[?25h\x1b[0m\r\n");
        let _ = out.flush();
    }
    drop(raw);
    match (ended, lost) {
        (Some(reason), _) => eprintln!("[{addr} finished: {reason}]"),
        (None, true) => eprintln!("[lost the core; it keeps {addr} running: rgn attach {addr}]"),
        _ => eprintln!("[detached from {addr}]"),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::Filter;

    #[test]
    fn rewrites_across_reads() {
        let mut f = Filter::default();
        let mut got = f.apply(b"a\x1b[?10");
        got.extend(f.apply(b"04lb\x1b[?9001hc\x1b[?9001"));
        got.extend(f.apply(b"ld\x1b[1m"));
        assert_eq!(got, b"a\x1b[?1004hbcd\x1b[1m");
    }
}
