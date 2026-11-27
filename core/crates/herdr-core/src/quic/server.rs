//! QUIC server: accepts bi-directional stream 0 for the 9-byte framed protocol
//! plus unreliable datagrams for low-latency `KeyDatagram` / `EchoSyncDatagram`.

use super::cert::{self, Identity};
use super::proto::{Datagram, EchoSyncDatagram, SeqDeduper};
use crate::runtime::Core;
use crate::wire::Conn;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

pub struct QuicServer {
    endpoint: quinn::Endpoint,
    local_addr: SocketAddr,
    identity: Identity,
}

impl QuicServer {
    /// Binds a QUIC server on `addr`, loading or generating its Ed25519 cert in `state_dir`.
    pub fn bind(addr: SocketAddr, state_dir: &Path) -> io::Result<Self> {
        let identity = cert::load_or_generate(state_dir)?;
        Self::bind_with_identity(addr, identity)
    }

    pub fn bind_with_identity(addr: SocketAddr, identity: Identity) -> io::Result<Self> {
        let server_cfg = cert::server_config(&identity)?;
        let endpoint = quinn::Endpoint::server(server_cfg, addr)?;
        let local_addr = endpoint.local_addr()?;
        Ok(Self { endpoint, local_addr, identity })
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
            tokio::spawn(async move {
                match incoming.await {
                    Ok(conn) => {
                        if let Err(e) = serve_connection(core, conn).await {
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

async fn serve_connection(core: Arc<Core>, quic_conn: quinn::Connection) -> io::Result<()> {
    let (send, recv) = quic_conn
        .accept_bi()
        .await
        .map_err(|e| io::Error::other(format!("quic accept_bi: {e}")))?;

    let wire_conn = Arc::new(Conn::default());

    // Spawn datagram loop for low-latency KeyDatagram -> EchoSyncDatagram.
    let dg_core = core.clone();
    let dg_wire = wire_conn.clone();
    let dg_quic = quic_conn.clone();
    let dg_task = tokio::spawn(async move {
        let mut deduper = SeqDeduper::default();
        while let Ok(raw) = dg_quic.read_datagram().await {
            if let Ok(Datagram::Key(k)) = Datagram::decode(&raw) {
                if deduper.accept(k.channel, k.seq) {
                    dg_core.viewer_input_seq(&dg_wire, k.channel, k.seq, &k.bytes);
                }
                let flags = dg_core.viewer_termios_flags(&dg_wire, k.channel);
                let ack = EchoSyncDatagram {
                    channel: k.channel,
                    ack_seq: deduper.last(k.channel),
                    flags,
                    payload: Vec::new(),
                };
                if let Ok(encoded) = ack.encode() {
                    let _ = dg_quic.send_datagram(encoded.into());
                }
            }
        }
    });

    let res = crate::server::serve_framed_io(core, wire_conn, recv, send).await;
    dg_task.abort();
    res
}
