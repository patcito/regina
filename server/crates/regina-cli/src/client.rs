//! Talking to the core: plain JSON-RPC (one message per line) over the local
//! socket, and the framed mode for attach.

use regina_proto::rpc::{self, Incoming};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

/// The local socket to the core: a Unix socket, or on Windows a named pipe.
#[cfg(unix)]
pub type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
pub type Stream = regina_holder::pipe::PipeStream;

/// Connects to the core's socket (on Windows: a pipe served by this user).
pub fn connect_stream(socket: &Path) -> std::io::Result<Stream> {
    #[cfg(unix)]
    {
        Stream::connect(socket)
    }
    #[cfg(windows)]
    regina_holder::pipe::connect(socket)
}

pub struct Client {
    read: BufReader<Stream>,
    write: Stream,
    next_id: u64,
}

pub fn unavailable(msg: impl Into<String>) -> RpcError {
    RpcError::unavailable(msg).hint("see `rgn server status`")
}

impl Client {
    /// Connects without starting a core.
    pub fn connect(socket: &Path) -> std::io::Result<Client> {
        let s = connect_stream(socket)?;
        Ok(Client { read: BufReader::new(s.try_clone()?), write: s, next_id: 1 })
    }

    pub fn stream(&self) -> &Stream {
        &self.write
    }

    pub fn into_parts(self) -> (BufReader<Stream>, Stream) {
        (self.read, self.write)
    }

    pub fn send_line(&mut self, v: &Value) -> RpcResult<()> {
        let mut line = serde_json::to_vec(v).unwrap();
        line.push(b'\n');
        self.write.write_all(&line).map_err(|e| unavailable(format!("lost the core: {e}")))
    }

    /// The next non-blank line exactly as sent, without its newline.
    pub fn next_raw_line(&mut self) -> RpcResult<Option<String>> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.read.read_line(&mut line).map_err(|e| unavailable(format!("lost the core: {e}")))?;
            if n == 0 {
                return Ok(None);
            }
            let t = line.trim_end_matches(['\n', '\r']);
            if !t.trim().is_empty() {
                return Ok(Some(t.to_string()));
            }
        }
    }

    /// Like `next_raw_line`, but gives up after `ms` without data (Ok(None) then
    /// too; `closed` tells the end of the stream apart).
    pub fn poll_raw_line(&mut self, ms: i32, closed: &mut bool) -> RpcResult<Option<String>> {
        #[cfg(unix)]
        if self.read.buffer().is_empty() {
            use std::os::fd::AsRawFd;
            let mut pfd = libc::pollfd { fd: self.write.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut pfd, 1, ms) } <= 0 {
                return Ok(None);
            }
        }
        #[cfg(windows)]
        if self.read.buffer().is_empty() && !self.write.wait_readable(ms.max(0) as u64) {
            return Ok(None);
        }
        let l = self.next_raw_line()?;
        *closed = l.is_none();
        Ok(l)
    }

    /// The next line as JSON (None at end of stream).
    pub fn next_line(&mut self) -> RpcResult<Option<Value>> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.read.read_line(&mut line).map_err(|e| unavailable(format!("lost the core: {e}")))?;
            if n == 0 {
                return Ok(None);
            }
            if line.trim().is_empty() {
                continue;
            }
            return serde_json::from_str(&line).map(Some).map_err(|e| RpcError::internal(format!("the core sent a line that is not JSON: {e}")));
        }
    }

    /// Calls a method and waits for its reply (notifications in between are skipped).
    pub fn call(&mut self, method: &str, params: Value) -> RpcResult<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.send_line(&rpc::request(&json!(id), method, params))?;
        loop {
            let Some(v) = self.next_line()? else {
                return Err(unavailable(format!("the core closed the connection during {method}")));
            };
            if v.get("method").is_some() || v["id"] != json!(id) {
                continue;
            }
            let bytes = serde_json::to_vec(&v).unwrap();
            return match rpc::classify(&bytes) {
                Incoming::Reply { result, .. } => result,
                _ => Err(RpcError::internal("a reply without result or error")),
            };
        }
    }
}

/// A framed connection (W1): hello as a plain line, then frames.
pub struct Framed {
    pub read: Stream,
    pub write: Stream,
    pub hello: Value,
    /// Frame bytes that arrived with the hello reply.
    pub early: Vec<u8>,
}

impl Framed {
    pub fn open(socket: &Path, client: &str) -> RpcResult<Framed> {
        let s = connect_stream(socket).map_err(|e| unavailable(format!("cannot reach the core at {}: {e}", socket.display())))?;
        let mut w = s.try_clone().map_err(|e| unavailable(e.to_string()))?;
        let mut line = serde_json::to_vec(&rpc::request(&json!(0), "hello", json!({"generation": 1, "framed": true, "client": client}))).unwrap();
        line.push(b'\n');
        w.write_all(&line).map_err(|e| unavailable(e.to_string()))?;
        let mut r = s;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let nl = loop {
            if let Some(i) = buf.iter().position(|b| *b == b'\n') {
                break i;
            }
            let n = r.read(&mut chunk).map_err(|e| unavailable(e.to_string()))?;
            if n == 0 {
                return Err(unavailable("the core closed the connection"));
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        let reply: Value = serde_json::from_slice(&buf[..nl]).map_err(|e| RpcError::internal(e.to_string()))?;
        if let Some(e) = reply.get("error") {
            return Err(RpcError::from_json(e));
        }
        Ok(Framed { read: r, write: w, hello: reply["result"].clone(), early: buf[nl + 1..].to_vec() })
    }
}
