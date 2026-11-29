//! A local TCP connection carried over a machine's line to a port there
//! (`rgn forward`). Bytes go both ways as DATA on a channel this side picks
//! (`forward::TUNNEL` set, so it never meets the channels the core there
//! hands out); each side sends only what the other granted with CREDIT. The
//! end of what this side writes is an empty DATA, of what the far side
//! writes a CLOSE `eof` (`forward::EOF`); the other way keeps flowing. Any
//! other CLOSE ends it all.

use super::*;
use crate::forward::{CHUNK, EOF, Inbox, TUNNEL, Tunnel, receive};
use tokio::io::AsyncReadExt;

/// A frame from there on a tunnel channel: to the connection it carries.
pub(super) fn frame(line: &Line, channel: u32, kind: u8, payload: Vec<u8>) {
    let mut tunnels = lock(&line.tunnels);
    if kind == wire::CLOSE && payload != EOF {
        tunnels.remove(&channel);
        return;
    }
    let Some(tunnel) = tunnels.get(&channel) else { return };
    let accepted = match kind {
        wire::DATA if !payload.is_empty() => tunnel.give(payload),
        wire::CLOSE => tunnel.give(Vec::new()), // the remote service's EOF
        wire::CREDIT => {
            let Ok(bytes) = <[u8; 4]>::try_from(payload.as_slice()) else { return };
            tunnel.grant(u32::from_le_bytes(bytes) as usize);
            true
        }
        _ => return,
    };
    if !accepted {
        tunnels.remove(&channel);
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
    match (&line.host_id, crate::forward::host_id()) {
        (Some(there), Some(here)) => *there == here,
        _ => m.host == core.info.name,
    }
}

/// Establishes a line before promising an exact destination.
pub(crate) async fn require_loopback_host(core: &Core, m: &Machine) -> Result<(), RpcError> {
    let line = line(core, m).await?;
    check_loopback_host(&m.name, &line)
}

fn check_loopback_host(machine: &str, line: &Line) -> Result<(), RpcError> {
    if line.features.iter().any(|f| f == crate::forward::LOOPBACK_HOST) {
        Ok(())
    } else {
        Err(RpcError::new(
            "needs_update",
            format!("{machine}'s rgn cannot select a forward loopback address"),
            format!("rgn machine update {machine}"),
        ))
    }
}

/// Carries `sock` to the selected loopback on `m`.
pub async fn carry(
    core: &Core,
    m: &Machine,
    port: u16,
    host: Option<&str>,
    sock: tokio::net::TcpStream,
) -> Result<(), RpcError> {
    let line = line(core, m).await?;
    if matches!(host, Some("127.0.0.1" | "::1")) {
        check_loopback_host(&m.name, &line)?;
    }
    let deadline =
        crate::config::load(&core.paths.config).unwrap_or_default().machine_timeout() + Duration::from_secs(5);
    if same_host(core, m, &line) && crate::forward::listens_on(core, port, host) {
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
    let mut open = json!({"port": port, "channel": channel});
    if let Some(host @ ("127.0.0.1" | "::1")) = host {
        open["host"] = host.into();
    }
    match line.call(&m.name, "tunnel.open", open, deadline).await {
        Err(e) if e.kind == "unknown_method" => {
            return Err(RpcError::new(
                "needs_update",
                format!("{}'s rgn cannot forward ports", m.name),
                format!("rgn machine update {}", m.name),
            ));
        }
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let (read, write) = sock.into_split();
    mapped.finished = pump(&line, channel, read, write, inbox).await;
    Ok(())
}

async fn pump(
    line: &Line,
    channel: u32,
    mut r: impl tokio::io::AsyncRead + Unpin,
    w: impl tokio::io::AsyncWrite + Unpin,
    inbox: Inbox,
) -> bool {
    let Inbox { rx, flow, mut cancelled } = inbox;
    let send_frame = |kind, bytes: &[u8]| {
        line.frames
            .send(wire::encode(channel, kind, bytes))
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::ConnectionAborted))
    };
    let send = async {
        let mut buf = vec![0; CHUNK];
        loop {
            let room = flow.room().await;
            let n = r.read(&mut buf[..room]).await?;
            flow.spent(n);
            send_frame(wire::DATA, &buf[..n])?;
            if n == 0 {
                return Ok(());
            }
        }
    };
    let recv = receive(rx, &flow, w, |n| send_frame(wire::CREDIT, &(n as u32).to_le_bytes()));
    tokio::select! {
        biased;
        _ = &mut cancelled => false,
        result = async { tokio::try_join!(send, recv) } => result.is_ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_peers_cannot_silently_downgrade_an_exact_loopback() {
        for supported in [false, true] {
            let (frames, _) = tokio::sync::mpsc::unbounded_channel();
            let features = if supported { vec![crate::forward::LOOPBACK_HOST] } else { vec![] };
            let line = Line::new(frames, &json!({"features": features}));
            let result = check_loopback_host("rohan", &line);
            if supported {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err().kind, "needs_update");
            }
        }
    }

    #[tokio::test]
    async fn a_blocked_socket_write_does_not_stop_tunnel_reads() {
        let channel = TUNNEL | 2;
        let (frames, mut sent) = mpsc::unbounded_channel();
        let line = Line::new(frames, &json!({}));
        let (tunnel, inbox) = Tunnel::new();
        lock(&line.tunnels).insert(channel, tunnel);
        let (mut app, socket) = tokio::io::duplex(8);
        let (read, write) = tokio::io::split(socket);
        frame(&line, channel, wire::DATA, vec![1; 128]);

        let pump_line = line.clone();
        let task = tokio::spawn(async move { pump(&pump_line, channel, read, write, inbox).await });
        // Observing one byte guarantees the write started. Its remaining bytes
        // cannot fit in this socket before the app reads them.
        assert_eq!(app.read_u8().await.unwrap(), 1);
        app.write_all(b"go").await.unwrap();
        let response = tokio::time::timeout(Duration::from_secs(1), sent.recv()).await.unwrap().unwrap();
        assert_eq!(response, wire::encode(channel, wire::DATA, b"go"));
        frame(&line, channel, wire::CLOSE, Vec::new());
        assert!(!task.await.unwrap());
    }

    #[test]
    fn a_late_open_reply_releases_the_remote_socket_after_cancellation() {
        let channel = TUNNEL | 3;
        let (frames, mut sent) = mpsc::unbounded_channel();
        let line = Line::new(frames, &json!({}));
        line.take_reply(json!({"id": 4, "result": {"channel": channel, "from": 50000}}));
        assert_eq!(sent.try_recv().unwrap(), wire::encode(channel, wire::CLOSE, b""));
    }
}
