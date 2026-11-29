//! A local TCP connection carried over a machine's line to a port there
//! (`hc forward`). Bytes go both ways as DATA on a channel this side picks
//! (`forward::TUNNEL` set, so it never meets the channels the core there
//! hands out); each side sends only what the other granted with CREDIT. The
//! end of what this side writes is an empty DATA, of what the far side
//! writes a CLOSE `eof` (`forward::EOF`); the other way keeps flowing. Any
//! other CLOSE ends it all.

use super::*;
use crate::forward::{CHUNK, Inbox, TUNNEL, Tunnel};
use tokio::io::AsyncReadExt;

/// A frame from there on a tunnel channel: to the connection it carries.
pub(super) fn frame(line: &Line, channel: u32, kind: u8, payload: Vec<u8>) {
    let mut tunnels = lock(&line.tunnels);
    if crate::forward::abort_frame(kind, &payload) {
        tunnels.remove(&channel);
        return;
    }
    if !matches!(kind, wire::DATA | wire::CREDIT | wire::CLOSE) {
        return;
    }
    if let Some(t) = tunnels.get(&channel)
        && !t.give(kind, payload)
    {
        tunnels.remove(&channel); // past its credit: its task sees the end
        let _ = line.frames.send(wire::encode(channel, wire::CLOSE, b""));
    }
}

/// Forgets the tunnel on the line however the connection ends, and tells
/// the far end: a forward removed (its task aborted) must not leave the
/// service there holding a socket nobody reads. After a clean end the far
/// end has already let go, and ignores it.
struct Mapped<'a> {
    line: &'a Line,
    channel: u32,
    finished: bool,
}

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        lock(&self.line.tunnels).remove(&self.channel);
        if !self.finished {
            let _ = self.line.frames.send(wire::encode(self.channel, wire::CLOSE, b""));
        }
    }
}

/// Whether `m` may be this host: its core has our name, or the same machine
/// id (names differ when one core was made before a hostname change).
fn same_host(core: &Core, m: &Machine, line: &Line) -> bool {
    m.host == core.info.name || line.host_id.is_some() && line.host_id == crate::forward::host_id()
}

/// Carries `sock` to 127.0.0.1:`port` on `m` until either end closes.
pub async fn carry(core: &Core, m: &Machine, port: u16, sock: tokio::net::TcpStream) -> Result<(), RpcError> {
    let line = line(core, m).await?;
    let deadline =
        crate::config::load(&core.paths.config).unwrap_or_default().machine_timeout() + Duration::from_secs(5);
    if same_host(core, m, &line) && crate::forward::listens_on(core, port) {
        return Err(RpcError::new(
            "refused",
            format!("port {port} on {} is this forward itself: nothing else listens there", m.name),
            "start the server there first",
        ));
    }
    let channel = TUNNEL | (line.next_tunnel.fetch_add(1, Ordering::Relaxed) & !TUNNEL);
    let (tunnel, inbox) = Tunnel::new();
    lock(&line.tunnels).insert(channel, tunnel);
    let mut mapped = Mapped { line: &line, channel, finished: false };
    let opened = line.call(&m.name, "tunnel.open", json!({"port": port, "channel": channel}), deadline).await;
    match opened {
        Err(e) if e.kind == "unknown_method" => {
            return Err(RpcError::new(
                "needs_update",
                format!("{}'s hc cannot forward ports", m.name),
                format!("hc machine update {}", m.name),
            ));
        }
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    mapped.finished = pump(&line, channel, sock, inbox).await;
    Ok(())
}

async fn pump(line: &Line, channel: u32, sock: tokio::net::TcpStream, mut inbox: Inbox) -> bool {
    let send = |kind, bytes: &[u8]| line.frames.send(wire::encode(channel, kind, bytes)).is_ok();
    let (mut r, mut w) = sock.into_split();
    let (mut credit, mut reading, mut writing) = (wire::WINDOW, true, true);
    let mut buf = vec![0; CHUNK];
    while reading || writing {
        let room = credit.min(CHUNK);
        tokio::select! {
            _ = &mut inbox.cancelled => return false,
            n = r.read(&mut buf[..room]), if reading && room > 0 => match n {
                Ok(0) => {
                    reading = false;
                    send(wire::DATA, b""); // our side wrote its last
                }
                Ok(n) => {
                    credit -= n;
                    if !send(wire::DATA, &buf[..n]) {
                        return false;
                    }
                }
                Err(_) => return false,
            },
            msg = inbox.rx.recv() => match msg {
                None => return false, // the line is gone, or the far end went past its credit
                Some((wire::DATA, bytes)) => {
                    let wrote = tokio::select! {
                        _ = &mut inbox.cancelled => return false,
                        result = w.write_all(&bytes) => result,
                    };
                    inbox.consumed(wire::DATA, bytes.len());
                    if wrote.is_err() {
                        return false;
                    }
                    send(wire::CREDIT, &(bytes.len() as u32).to_le_bytes());
                }
                Some((wire::CREDIT, n)) if n.len() == 4 => {
                    inbox.consumed(wire::CREDIT, n.len());
                    credit = credit.saturating_add(u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize).min(wire::WINDOW);
                }
                Some((wire::CLOSE, reason)) => {
                    inbox.consumed(wire::CLOSE, reason.len());
                    let _ = w.shutdown().await;
                    writing = false; // the service there wrote its last; ours may still go
                }
                Some((kind, bytes)) => inbox.consumed(kind, bytes.len()),
            },
        }
    }
    true
}
