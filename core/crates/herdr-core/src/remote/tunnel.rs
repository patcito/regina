//! A local TCP connection carried over a machine's line to a port there
//! (`hc forward`). Bytes go both ways as DATA on a channel this side picks
//! (`forward::TUNNEL` set, so it never meets the channels the core there
//! hands out); each side sends only what the other granted with CREDIT. The
//! end of what this side writes is an empty DATA, of what the far side
//! writes a CLOSE `eof` (`forward::EOF`); the other way keeps flowing. Any
//! other CLOSE ends it all.

use super::*;
use crate::forward::{CHUNK, EOF, Inbox, TUNNEL, Tunnel};
use tokio::io::AsyncReadExt;

/// A frame from there on a tunnel channel: to the connection it carries.
pub(super) fn frame(line: &Line, channel: u32, kind: u8, payload: Vec<u8>) {
    let mut tunnels = lock(&line.tunnels);
    if let Some(t) = tunnels.get(&channel)
        && !t.give(kind, payload)
    {
        tunnels.remove(&channel); // past its credit: its task sees the end
        let _ = line.frames.send(wire::encode(channel, wire::CLOSE, b""));
    }
}

/// A `tunnel.open` reply as it is read: where that tunnel comes from on the
/// loopback there, known before the caller wakes.
pub(super) fn opened(line: &Line, reply: &Value) {
    let r = &reply["result"];
    if r["channel"].as_u64().is_some_and(|c| c as u32 & TUNNEL != 0)
        && let Some(from) = r["from"].as_u64()
    {
        lock(&line.froms).push(from as u16);
    }
}

/// Removes `.1` from the list `.0` once, when dropped.
struct Listed<'a, T: PartialEq>(&'a Mutex<Vec<T>>, T);

impl<T: PartialEq> Drop for Listed<'_, T> {
    fn drop(&mut self) {
        let mut list = lock(self.0);
        if let Some(i) = list.iter().position(|x| *x == self.1) {
            list.remove(i);
        }
    }
}

/// Forgets the tunnel on the line however the connection ends, and tells
/// the far end: a forward removed (its task aborted) must not leave the
/// service there holding a socket nobody reads. After a clean end the far
/// end has already let go, and ignores it.
struct Mapped<'a>(&'a Line, u32);

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        lock(&self.0.tunnels).remove(&self.1);
        let _ = self.0.frames.send(wire::encode(self.1, wire::CLOSE, b""));
    }
}

/// On a machine that is this host, whether `peer` is one of our own tunnels
/// dialing back in: a forward to the same number with nothing listening
/// there reaches itself, and each connection would open the next without end.
/// Tunnels still opening when it came may be the one: wait for their replies.
async fn reaches_itself(line: &Line, peer: std::net::SocketAddr, deadline: Duration) -> bool {
    if !peer.ip().is_loopback() {
        return false;
    }
    let before = lock(&line.opening).clone();
    let until = tokio::time::Instant::now() + deadline;
    loop {
        if lock(&line.froms).contains(&peer.port()) {
            return true;
        }
        let opening = lock(&line.opening).clone();
        if !before.iter().any(|ch| opening.contains(ch)) || tokio::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// Whether `m` may be this host: its core has our name, or the same machine
/// id (names differ when one core was made before a hostname change).
fn same_host(core: &Core, m: &Machine, line: &Line) -> bool {
    m.host == core.info.name || line.host_id.is_some() && line.host_id == crate::forward::host_id()
}

/// Carries `sock` to 127.0.0.1:`port` on `m` until either end closes.
pub async fn carry(
    core: &Core,
    m: &Machine,
    port: u16,
    sock: tokio::net::TcpStream,
    peer: std::net::SocketAddr,
) -> Result<(), RpcError> {
    let line = line(core, m).await?;
    let deadline =
        crate::config::load(&core.paths.config).unwrap_or_default().machine_timeout() + Duration::from_secs(5);
    if same_host(core, m, &line) && reaches_itself(&line, peer, deadline).await {
        return Err(RpcError::new(
            "refused",
            format!("port {port} on {} is this forward itself: nothing else listens there", m.name),
            "start the server there first",
        ));
    }
    let channel = TUNNEL | (line.next_tunnel.fetch_add(1, Ordering::Relaxed) & !TUNNEL);
    let (tunnel, inbox) = Tunnel::new();
    lock(&line.tunnels).insert(channel, tunnel);
    let _mapped = Mapped(&line, channel);
    lock(&line.opening).push(channel);
    let opening = Listed(&line.opening, channel);
    let opened = line.call(&m.name, "tunnel.open", json!({"port": port, "channel": channel}), deadline).await;
    drop(opening);
    let opened = match opened {
        Err(e) if e.kind == "unknown_method" => {
            return Err(RpcError::new(
                "needs_update",
                format!("{}'s hc cannot forward ports", m.name),
                format!("hc machine update {}", m.name),
            ));
        }
        Err(e) => return Err(e),
        Ok(r) => r,
    };
    let _from = opened["from"].as_u64().map(|f| Listed(&line.froms, f as u16));
    pump(&line, channel, sock, inbox).await;
    Ok(())
}

async fn pump(line: &Line, channel: u32, sock: tokio::net::TcpStream, mut inbox: Inbox) {
    let send = |kind, bytes: &[u8]| line.frames.send(wire::encode(channel, kind, bytes)).is_ok();
    let (mut r, mut w) = sock.into_split();
    let (mut credit, mut reading, mut writing) = (wire::WINDOW, true, true);
    let mut buf = vec![0; CHUNK];
    while reading || writing {
        let room = credit.min(CHUNK);
        tokio::select! {
            n = r.read(&mut buf[..room]), if reading && room > 0 => match n {
                Ok(0) => {
                    reading = false;
                    send(wire::DATA, b""); // our side wrote its last
                }
                Ok(n) => {
                    credit -= n;
                    if !send(wire::DATA, &buf[..n]) {
                        return;
                    }
                }
                Err(_) => return,
            },
            msg = inbox.rx.recv() => match msg {
                None => return, // the line is gone, or the far end went past its credit
                Some((wire::DATA, bytes)) => {
                    let wrote = w.write_all(&bytes).await;
                    inbox.written(bytes.len());
                    if wrote.is_err() {
                        return;
                    }
                    send(wire::CREDIT, &(bytes.len() as u32).to_le_bytes());
                }
                Some((wire::CREDIT, n)) if n.len() == 4 => {
                    credit += u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize;
                }
                Some((wire::CLOSE, reason)) => {
                    let _ = w.shutdown().await;
                    if reason != EOF {
                        return;
                    }
                    writing = false; // the service there wrote its last; ours may still go
                }
                Some(_) => {}
            },
        }
    }
}
