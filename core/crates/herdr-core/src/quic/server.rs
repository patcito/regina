//! QUIC server: accepts bi-directional stream 0 for the 9-byte framed protocol
//! plus unreliable datagrams for low-latency `KeyDatagram` / `EchoSyncDatagram`.

use super::cert::{self, Identity};
use super::proto::{Datagram, EchoSyncDatagram};
use crate::runtime::Core;
use crate::wire::{Conn, LinkHealth};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const LINK_HEALTH_INTERVAL: Duration = Duration::from_secs(1);
const DEGRADED_RTT_MS: u32 = crate::wire::DEGRADED_RTT_MS;
const DEGRADED_LOSS_BPS: u32 = 200;

fn sample_link_health(rtt: Duration, delta_sent: u64, delta_lost: u64) -> LinkHealth {
    let rtt_ms = rtt.as_millis().min(u128::from(u32::MAX)) as u32;
    let loss_bps = if delta_sent > 0 {
        ((delta_lost as u128 * 10_000) / delta_sent as u128).min(10_000) as u32
    } else if delta_lost > 0 {
        10_000
    } else {
        0
    };
    let degraded = rtt_ms >= DEGRADED_RTT_MS || loss_bps >= DEGRADED_LOSS_BPS;
    LinkHealth { rtt_ms, loss_bps, degraded }
}

pub struct QuicServer {
    endpoint: quinn::Endpoint,
    local_addr: SocketAddr,
    identity: Identity,
    auth: Arc<cert::Auth>,
}

impl QuicServer {
    /// Binds a QUIC server on `addr`, loading or generating its Ed25519 cert in `state_dir`.
    pub fn bind(addr: SocketAddr, state_dir: &Path, auth: Arc<cert::Auth>) -> io::Result<Self> {
        let identity = cert::load_or_generate(state_dir)?;
        Self::bind_with_auth(addr, identity, auth)
    }

    /// Requires a non-empty `auth_token` of at least 16 characters.
    pub fn bind_with_identity(addr: SocketAddr, identity: Identity, auth_token: &str) -> io::Result<Self> {
        Self::bind_with_auth(addr, identity, Arc::new(cert::Auth::shared(auth_token)?))
    }

    pub fn bind_with_auth(addr: SocketAddr, identity: Identity, auth: Arc<cert::Auth>) -> io::Result<Self> {
        let server_cfg = cert::server_config(&identity)?;
        let endpoint = quinn::Endpoint::server(server_cfg, addr)?;
        let local_addr = endpoint.local_addr()?;
        Ok(Self { endpoint, local_addr, identity, auth })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn cert_sha256(&self) -> &str {
        &self.identity.sha256
    }

    pub fn endpoint(&self) -> &quinn::Endpoint {
        &self.endpoint
    }

    /// Runs the accept loop, wiring each accepted QUIC connection into `Core`.
    pub async fn run(self, core: Arc<Core>) {
        while let Some(incoming) = self.endpoint.accept().await {
            let core = core.clone();
            let auth = self.auth.clone();
            tokio::spawn(async move {
                match incoming.await {
                    Ok(conn) => {
                        if let Err(e) = serve_connection(core, conn, auth).await {
                            let _ = writeln!(io::stderr(), "core: quic connection ended: {e}");
                        }
                    }
                    Err(e) => {
                        let _ = writeln!(io::stderr(), "core: quic handshake failed: {e}");
                    }
                }
            });
        }
    }
}

async fn serve_connection(core: Arc<Core>, quic_conn: quinn::Connection, keys: Arc<cert::Auth>) -> io::Result<()> {
    // Reject any datagram or stream RPC before pre-RPC bearer token authentication succeeds.
    let auth = tokio::time::timeout(AUTH_TIMEOUT, async {
        let accept_and_auth = async {
            let (send, mut recv) =
                quic_conn.accept_bi().await.map_err(|e| io::Error::other(format!("quic accept_bi: {e}")))?;
            let client = cert::read_and_verify_auth_preamble(&mut recv, &keys).await?;
            Ok::<_, io::Error>((send, recv, client))
        };
        tokio::pin!(accept_and_auth);
        tokio::select! {
            biased;
            res = &mut accept_and_auth => res,
            dg = quic_conn.read_datagram() => match dg {
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "unauthenticated QUIC datagram rejected",
                )),
                Err(e) => Err(io::Error::other(format!("quic closed before auth: {e}"))),
            }
        }
    })
    .await;

    let (send, recv, client) = match auth {
        Ok(Ok(streams)) => streams,
        Ok(Err(e)) => {
            quic_conn.close(1u32.into(), b"unauthorized");
            return Err(e);
        }
        Err(_) => {
            quic_conn.close(1u32.into(), b"auth timeout");
            return Err(io::Error::new(io::ErrorKind::TimedOut, "QUIC client auth timed out"));
        }
    };

    let wire_conn = Arc::new(Conn::default());
    let _ = wire_conn.arrived.set(("quic".into(), quic_conn.remote_address().to_string()));
    let _ = wire_conn.peer_addr.set(quic_conn.remote_address());
    if let Some(client) = client {
        let _ =
            writeln!(io::stderr(), "core: quic client {:?} connected from {}", client.name, quic_conn.remote_address());
        let _ = wire_conn.client.set(client);
    }

    // Spawn datagram loop for low-latency KeyDatagram -> EchoSyncDatagram using the shared contiguous ledger.
    let dg_core = core.clone();
    let dg_wire = wire_conn.clone();
    let dg_quic = quic_conn.clone();
    let dg_task = tokio::spawn(async move {
        while let Ok(raw) = dg_quic.read_datagram().await {
            // A read-only client never types.
            if dg_wire.client.get().is_some_and(|c| c.read_only) {
                continue;
            }
            if let Ok(Datagram::Key(k)) = Datagram::decode(&raw)
                && let Some((flags, ack_seq)) = dg_core.viewer_input_seq(&dg_wire, k.channel, k.seq, &k.bytes)
            {
                let ack = EchoSyncDatagram {
                    channel: k.channel,
                    ack_seq,
                    flags,
                    payload: Vec::new(),
                };
                if let Ok(encoded) = ack.encode() {
                    let _ = dg_quic.send_datagram(encoded.into());
                }
            }
        }
    });

    // Spawn 1 Hz link-health telemetry sampler pushing RTT/loss into Outbox.
    let health_core = core.clone();
    let health_wire = wire_conn.clone();
    let health_quic = quic_conn.clone();
    let health_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(LINK_HEALTH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let initial = health_quic.stats().path;
        let mut prev_sent = initial.sent_packets;
        let mut prev_lost = initial.lost_packets;
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let stats = health_quic.stats();
                    let delta_sent = stats.path.sent_packets.saturating_sub(prev_sent);
                    let delta_lost = stats.path.lost_packets.saturating_sub(prev_lost);
                    prev_sent = stats.path.sent_packets;
                    prev_lost = stats.path.lost_packets;
                    let health = sample_link_health(health_quic.rtt(), delta_sent, delta_lost);
                    health_core.set_conn_link_health(&health_wire, health);
                }
                _ = health_quic.closed() => break,
            }
        }
    });

    let _ = send.set_priority(super::STREAM_PRIORITY_CONTROL);
    let res = crate::server::serve_framed_io_with_quic(core, wire_conn, recv, send, Some(quic_conn.clone())).await;
    dg_task.abort();
    health_task.abort();
    res
}
