//! Direct connections (COMPAT D): QUIC and TLS over TCP. Both present the
//! same pinned self-signed identity, take the `REGINA-AUTH` preamble, then
//! speak the plain/framed protocol of the local socket.

pub mod gate;
pub mod identity;

use crate::conn::{self, Conn, QuicExtra, QuicSink};
use crate::core::Core;
use gate::{Admit, Gate, Ticket};
use identity::{Identity, Keys, Who};
use regina_proto::direct::{self as d, ALPN, AUTH_MAGIC};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

/// How long a client has to present its token.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);

/// Clients open exactly one bidirectional stream (stream 0, D5) and never a
/// unidirectional one: the server opens those (D7), under the client's limit.
const CLIENT_BIDI_STREAMS: u32 = 1;
/// Receive window of stream 0, and of the whole connection (D3 leaves them
/// open; a few MiB keep a fast upload going without letting one peer park
/// unbounded memory in the core).
const STREAM_RECEIVE_WINDOW: u32 = 4 << 20;
const CONNECTION_RECEIVE_WINDOW: u32 = 6 << 20;
/// The connection window until the token checks out: room for the preamble
/// and the first calls, not for a peer that parks data in a pending handshake.
const UNAUTHENTICATED_RECEIVE_WINDOW: u32 = 64 << 10;
/// Handshakes the endpoint keeps waiting at once, and what it buffers for them.
const MAX_INCOMING: usize = 1024;
const INCOMING_BUFFER: u64 = 64 << 10;
const INCOMING_BUFFER_TOTAL: u64 = 8 << 20;
/// Pause after a failed accept (EMFILE and the like) instead of spinning.
pub const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

static ENDPOINT: Mutex<Option<quinn::Endpoint>> = Mutex::new(None);

#[allow(deprecated)] // the ring provider: the one the clients use too
fn tls_config(id: &Identity) -> Result<rustls::ServerConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cert = rustls::pki_types::CertificateDer::from(id.cert.clone());
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(id.key.clone()));
    let mut c = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|e| e.to_string())?;
    c.alpn_protocols = vec![ALPN.to_vec()];
    Ok(c)
}

fn quic_config(id: &Identity) -> Result<quinn::ServerConfig, String> {
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls_config(id)?).map_err(|e| e.to_string())?;
    let mut sc = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    let mut tc = quinn::TransportConfig::default();
    tc.initial_mtu(1200);
    tc.min_mtu(1200);
    tc.mtu_discovery_config(None);
    tc.keep_alive_interval(Some(Duration::from_secs(5)));
    tc.max_idle_timeout(Some(Duration::from_secs(30).try_into().expect("idle timeout")));
    tc.datagram_receive_buffer_size(Some(64 * 1024));
    tc.max_concurrent_bidi_streams(CLIENT_BIDI_STREAMS.into());
    tc.max_concurrent_uni_streams(0u32.into());
    tc.stream_receive_window(STREAM_RECEIVE_WINDOW.into());
    tc.receive_window(UNAUTHENTICATED_RECEIVE_WINDOW.into());
    sc.transport_config(Arc::new(tc));
    sc.max_incoming(MAX_INCOMING);
    sc.incoming_buffer_size(INCOMING_BUFFER);
    sc.incoming_buffer_size_total(INCOMING_BUFFER_TOTAL);
    Ok(sc)
}

/// Binds the configured listeners (D1). Read once at start.
pub async fn start(core: &Arc<Core>) {
    let cfg = &core.config;
    if core.config_error.is_some() || (cfg.quic_listen.is_none() && cfg.tcp_listen.is_none()) {
        return;
    }
    let trusted = if cfg.quic_clients.is_empty() { Ok(()) } else { identity::config_trusted(&core.paths.config) };
    if let Err(why) = &trusted {
        crate::log(why);
    }
    let keys = Keys::from_config(cfg.quic_auth_token.as_deref(), &cfg.quic_clients, trusted.is_ok(), &mut |l| crate::log(&l));
    let listeners = [("quic_listen", cfg.quic_listen.as_deref()), ("tcp_listen", cfg.tcp_listen.as_deref())];
    if !keys.any() {
        for (k, v) in listeners {
            if let Some(v) = v {
                crate::log(&format!("refusing to bind {k} {v:?}: quic_auth_token (at least 16 chars) or quic_clients must be configured"));
            }
        }
        return;
    }
    let keys = Arc::new(keys);
    let mut id: Option<Arc<Identity>> = None;
    let mut ident = |core: &Core| -> Option<Arc<Identity>> {
        if id.is_none() {
            match identity::load_or_create(&core.paths.state) {
                Ok(i) => id = Some(Arc::new(i)),
                Err(e) => crate::log(&format!("cannot make the direct-connection certificate: {e}")),
            }
        }
        id.clone()
    };
    if let Some(v) = &cfg.quic_listen {
        match v.parse::<SocketAddr>() {
            Err(e) => crate::log(&format!("cannot bind quic_listen {v:?}: {e}")),
            Ok(addr) => {
                if let Some(i) = ident(core) {
                    match quic_config(&i).map_err(std::io::Error::other).and_then(|sc| quinn::Endpoint::server(sc, addr)) {
                        Ok(ep) => {
                            let bound = ep.local_addr().map(|a| a.to_string()).unwrap_or_else(|_| v.clone());
                            {
                                let mut dir = core.direct.lock().unwrap();
                                dir.quic_addr = Some(bound);
                                dir.cert_sha256 = Some(i.pin());
                            }
                            *ENDPOINT.lock().unwrap() = Some(ep.clone());
                            tokio::spawn(quic_accept(core.clone(), keys.clone(), ep));
                        }
                        Err(e) => crate::log(&format!("cannot bind quic_listen {v:?}: {e}")),
                    }
                }
            }
        }
    }
    if let Some(v) = &cfg.tcp_listen {
        match v.parse::<SocketAddr>() {
            Err(e) => crate::log(&format!("cannot bind tcp_listen {v:?}: {e}")),
            Ok(addr) => {
                if let Some(i) = ident(core) {
                    match (tls_config(&i), tokio::net::TcpListener::bind(addr).await) {
                        (Ok(tc), Ok(l)) => {
                            tokio::spawn(tcp_accept(core.clone(), keys.clone(), l, tokio_rustls::TlsAcceptor::from(Arc::new(tc))));
                        }
                        (Err(e), _) => crate::log(&format!("cannot bind tcp_listen {v:?}: {e}")),
                        (_, Err(e)) => crate::log(&format!("cannot bind tcp_listen {v:?}: {e}")),
                    }
                }
            }
        }
    }
}

/// Tells QUIC clients the core stops (code 0, `core stopping`) and gives
/// them up to 300 ms to hear it (D1).
pub async fn stop(_core: &Arc<Core>) {
    let ep = ENDPOINT.lock().unwrap().take();
    if let Some(ep) = ep {
        ep.close(0u32.into(), b"core stopping");
        let _ = tokio::time::timeout(Duration::from_millis(300), ep.wait_idle()).await;
    }
}

/// Reads the preamble (D4): the magic, a token length, the token.
/// `Err(true)`: refused (bad magic, length or token); `Err(false)`: the
/// client went away before it finished.
async fn read_preamble<R: AsyncRead + Unpin>(r: &mut R, keys: &Keys) -> Result<Who, bool> {
    let mut magic = [0u8; 12];
    r.read_exact(&mut magic).await.map_err(|_| false)?;
    if !d::ct_eq(&magic, AUTH_MAGIC) {
        return Err(true);
    }
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await.map_err(|_| false)?;
    let len = u32::from_le_bytes(len);
    if !d::token_len_ok(len) {
        return Err(true);
    }
    let mut token = vec![0u8; len as usize];
    r.read_exact(&mut token).await.map_err(|_| false)?;
    keys.check(&token).ok_or(true)
}

fn who_parts(who: Who) -> (bool, Option<String>) {
    match who {
        Who::Shared => (false, None),
        Who::Named { name, read_only } => (read_only, Some(name)),
    }
}

async fn quic_accept(core: Arc<Core>, keys: Arc<Keys>, ep: quinn::Endpoint) {
    let gate = Gate::default();
    while let Some(incoming) = ep.accept().await {
        if core.stopping() {
            incoming.refuse();
            continue;
        }
        // The source address counts once it is proven (D3): a Retry proves it.
        match gate.admit(incoming.remote_address().ip(), incoming.remote_address_validated()) {
            // Busy: refused before any crypto (CONNECTION_REFUSED); clients retry.
            Admit::Busy => incoming.refuse(),
            Admit::Validate => {
                if incoming.may_retry() {
                    let _ = incoming.retry().map_err(|e| e.into_incoming().refuse());
                } else {
                    // It carried a Retry token that did not prove its address.
                    incoming.refuse();
                }
            }
            Admit::Check(t) => {
                tokio::spawn(quic_conn(core.clone(), keys.clone(), incoming, t));
            }
        }
    }
}

async fn quic_conn(core: Arc<Core>, keys: Arc<Keys>, incoming: quinn::Incoming, ticket: Ticket) {
    // The handshake counts against the same 10 s as the token.
    let deadline = tokio::time::Instant::now() + AUTH_TIMEOUT;
    let qc = tokio::select! {
        r = tokio::time::timeout_at(deadline, incoming) => match r {
            Ok(Ok(qc)) => qc,
            _ => return,
        },
        // Its slot went to a newer connection (the gate was full).
        _ = ticket.evicted() => return,
    };
    let peer = qc.remote_address();
    // Err(true): a refusal that counts towards a ban; Err(false): the client left.
    let auth = async {
        let (send, mut recv) = qc.accept_bi().await.map_err(|_| false)?;
        let who = read_preamble(&mut recv, &keys).await?;
        Ok((who, send, recv))
    };
    let (who, send, recv) = tokio::select! {
        r = tokio::time::timeout_at(deadline, auth) => match r {
            Ok(Ok(x)) => x,
            Ok(Err(counts)) => {
                if counts {
                    ticket.failed();
                }
                qc.close(1u32.into(), b"unauthorized");
                return;
            }
            Err(_) => {
                qc.close(1u32.into(), b"auth timeout");
                return;
            }
        },
        _ = ticket.evicted() => {
            qc.close(1u32.into(), b"auth timeout");
            return;
        }
        // A datagram before the token: not a client of ours.
        d = qc.read_datagram() => {
            if d.is_ok() {
                ticket.failed();
            }
            qc.close(1u32.into(), b"unauthorized");
            return;
        }
    };
    ticket.passed();
    qc.set_receive_window(CONNECTION_RECEIVE_WINDOW.into());
    let (read_only, key) = who_parts(who);
    if let Some(name) = &key {
        crate::log(&format!("quic client {name:?} connected from {peer}"));
    }
    let _ = send.set_priority(10);
    let c = Conn::new("quic", Some(peer.to_string()), read_only, key, Some(QuicExtra { conn: qc.clone() }));
    tokio::spawn(datagrams(c.clone(), qc.clone()));
    let sink = QuicSink { conn: qc, uni: HashMap::new() };
    conn::serve(core, c, Box::new(recv), Box::new(send), Some(sink)).await;
}

/// Key datagrams (D6): each accepted one is answered at once with an EchoSync.
async fn datagrams(c: Arc<Conn>, qc: quinn::Connection) {
    while let Ok(dg) = qc.read_datagram().await {
        if c.closed.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if c.read_only || !c.info.lock().unwrap().mixed_input {
            continue;
        }
        let Some(d::Datagram::Key { channel, seq, bytes }) = d::parse_datagram(&dg) else { continue };
        let chan = c.chans.lock().unwrap().get(&channel).cloned();
        let Some(chan) = chan else { continue };
        if let Some((ack, flags)) = chan.key_datagram(seq, bytes) {
            let _ = qc.send_datagram(bytes::Bytes::copy_from_slice(&d::echo_sync(channel, ack, flags)));
        }
    }
}

async fn tcp_accept(core: Arc<Core>, keys: Arc<Keys>, l: tokio::net::TcpListener, acceptor: tokio_rustls::TlsAcceptor) {
    let gate = Gate::default();
    let mut logged = false;
    loop {
        let (s, peer) = match l.accept().await {
            Ok(x) => {
                logged = false;
                x
            }
            Err(e) => {
                // Out of descriptors (EMFILE) and the like: wait instead of spinning.
                if !logged {
                    crate::log(&format!("tcp_listen: accept failed: {e} (retrying)"));
                    logged = true;
                }
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        if core.stopping() {
            continue;
        }
        let ticket = match gate.admit(peer.ip(), true) {
            // Busy: dropped before TLS; the client sees the connection end and retries.
            Admit::Busy | Admit::Validate => continue,
            Admit::Check(t) => t,
        };
        let _ = s.set_nodelay(true);
        let (core, keys, acceptor) = (core.clone(), keys.clone(), acceptor.clone());
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + AUTH_TIMEOUT;
            let handshake = async {
                let Ok(Ok(mut tls)) = tokio::time::timeout_at(deadline, acceptor.accept(s)).await else { return None };
                let who = tokio::time::timeout_at(deadline, read_preamble(&mut tls, &keys)).await.unwrap_or(Err(false));
                Some((tls, who))
            };
            let (mut tls, who) = tokio::select! {
                r = handshake => match r {
                    Some(x) => x,
                    None => return,
                },
                // Its slot went to a newer connection (the gate was full).
                _ = ticket.evicted() => return,
            };
            let Ok(who) = who else {
                if who == Err(true) {
                    ticket.failed();
                }
                // Refused: the stream ends before any reply.
                let _ = tls.shutdown().await;
                return;
            };
            ticket.passed();
            let (read_only, key) = who_parts(who);
            if let Some(name) = &key {
                crate::log(&format!("tcp-tls client {name:?} connected from {peer}"));
            }
            let (r, w) = tokio::io::split(tls);
            let c = Conn::new("tls", Some(peer.to_string()), read_only, key, None);
            conn::serve(core, c, Box::new(r), Box::new(w), None).await;
        });
    }
}
