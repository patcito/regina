//! Direct connections (COMPAT D): QUIC and TLS over TCP. Both present the
//! same pinned self-signed identity, take the `REGINA-AUTH` preamble, then
//! speak the plain/framed protocol of the local socket.

pub mod identity;

use crate::conn::{self, Conn, QuicExtra, QuicSink};
use crate::core::Core;
use identity::{Identity, Keys, Who};
use regina_proto::direct::{self as d, ALPN, AUTH_MAGIC};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

/// How long a client has to present its token.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);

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
    sc.transport_config(Arc::new(tc));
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
async fn read_preamble<R: AsyncRead + Unpin>(r: &mut R, keys: &Keys) -> Option<Who> {
    let mut magic = [0u8; 12];
    r.read_exact(&mut magic).await.ok()?;
    if !d::ct_eq(&magic, AUTH_MAGIC) {
        return None;
    }
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await.ok()?;
    let len = u32::from_le_bytes(len);
    if !d::token_len_ok(len) {
        return None;
    }
    let mut token = vec![0u8; len as usize];
    r.read_exact(&mut token).await.ok()?;
    keys.check(&token)
}

fn who_parts(who: Who) -> (bool, Option<String>) {
    match who {
        Who::Shared => (false, None),
        Who::Named { name, read_only } => (read_only, Some(name)),
    }
}

async fn quic_accept(core: Arc<Core>, keys: Arc<Keys>, ep: quinn::Endpoint) {
    while let Some(incoming) = ep.accept().await {
        if core.stopping() {
            incoming.refuse();
            continue;
        }
        tokio::spawn(quic_conn(core.clone(), keys.clone(), incoming));
    }
}

async fn quic_conn(core: Arc<Core>, keys: Arc<Keys>, incoming: quinn::Incoming) {
    let Ok(qc) = incoming.await else { return };
    let peer = qc.remote_address();
    let auth = async {
        let (send, mut recv) = qc.accept_bi().await.ok()?;
        let who = read_preamble(&mut recv, &keys).await?;
        Some((who, send, recv))
    };
    let (who, send, recv) = tokio::select! {
        r = tokio::time::timeout(AUTH_TIMEOUT, auth) => match r {
            Ok(Some(x)) => x,
            Ok(None) => {
                qc.close(1u32.into(), b"unauthorized");
                return;
            }
            Err(_) => {
                qc.close(1u32.into(), b"auth timeout");
                return;
            }
        },
        // A datagram before the token: not a client of ours.
        _ = qc.read_datagram() => {
            qc.close(1u32.into(), b"unauthorized");
            return;
        }
    };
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
    loop {
        let Ok((s, peer)) = l.accept().await else { continue };
        if core.stopping() {
            continue;
        }
        let _ = s.set_nodelay(true);
        let (core, keys, acceptor) = (core.clone(), keys.clone(), acceptor.clone());
        tokio::spawn(async move {
            let Ok(Ok(mut tls)) = tokio::time::timeout(AUTH_TIMEOUT, acceptor.accept(s)).await else { return };
            let who = match tokio::time::timeout(AUTH_TIMEOUT, read_preamble(&mut tls, &keys)).await {
                Ok(Some(w)) => w,
                _ => {
                    // Refused: the stream ends before any reply.
                    let _ = tls.shutdown().await;
                    return;
                }
            };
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
