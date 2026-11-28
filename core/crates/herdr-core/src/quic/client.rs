//! QUIC client: dials a remote core with pinned SHA-256 cert verification,
//! opens stream 0 for the framed protocol, and manages `KeyDatagram`
//! retransmission until acknowledged by `EchoSyncDatagram`.

use super::proto::{EchoSyncDatagram, KeyDatagram, MAX_DATAGRAM_BYTES};
use super::{ORDERED_KEY_DATAGRAMS, cert};
use crate::rpc::RpcError;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};

const RETRANSMIT_INTERVAL: Duration = Duration::from_millis(75);
const MAX_RETRANSMITS: u8 = 8;

/// An open QUIC connection to a remote core, past its `hello` handshake.
pub struct QuicDialed {
    pub endpoint: quinn::Endpoint,
    pub connection: quinn::Connection,
    pub send: quinn::SendStream,
    pub recv: BufReader<quinn::RecvStream>,
    pub hello: Value,
    mixed_input: bool,
}

/// Unacked `KeyDatagram` tracker for retransmission over QUIC datagrams.
#[derive(Default)]
pub struct RetransmitQueue {
    /// Per-channel queue of (datagram, last_sent, attempts).
    pending: HashMap<u32, VecDeque<(KeyDatagram, Instant, u8)>>,
    /// Datagrams whose retransmit budget elapsed without ACK, retained for ordered fallback.
    exhausted: HashMap<u32, VecDeque<KeyDatagram>>,
}

impl RetransmitQueue {
    pub fn push(&mut self, dg: KeyDatagram, now: Instant) {
        self.pending.entry(dg.channel).or_default().push_back((dg, now, 1));
    }

    /// Removes all pending and exhausted datagrams for `channel` with `seq <= ack_seq`.
    pub fn ack(&mut self, channel: u32, ack_seq: u64) {
        if let Some(q) = self.pending.get_mut(&channel) {
            while q.front().is_some_and(|(d, _, _)| d.seq <= ack_seq) {
                q.pop_front();
            }
            if q.is_empty() {
                self.pending.remove(&channel);
            }
        }
        if let Some(q) = self.exhausted.get_mut(&channel) {
            while q.front().is_some_and(|d| d.seq <= ack_seq) {
                q.pop_front();
            }
            if q.is_empty() {
                self.exhausted.remove(&channel);
            }
        }
    }

    /// Returns datagrams due for retransmission at `now` and moves any that
    /// exceeded `MAX_RETRANSMITS` into `exhausted` for ordered stream fallback.
    pub fn due(&mut self, now: Instant, interval: Duration) -> Vec<KeyDatagram> {
        let mut out = Vec::new();
        let exhausted = &mut self.exhausted;
        self.pending.retain(|&channel, q| {
            q.retain_mut(|(dg, last_sent, attempts)| {
                if *attempts >= MAX_RETRANSMITS {
                    exhausted.entry(channel).or_default().push_back(dg.clone());
                    return false;
                }
                if now.duration_since(*last_sent) >= interval {
                    *last_sent = now;
                    *attempts += 1;
                    out.push(dg.clone());
                }
                true
            });
            !q.is_empty()
        });
        out
    }

    pub fn take_exhausted(&mut self, channel: u32) -> Vec<KeyDatagram> {
        self.exhausted.remove(&channel).map(Vec::from).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.pending.values().map(VecDeque::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Handle for sending keystrokes as QUIC datagrams with automatic retransmit.
#[derive(Clone)]
pub struct DatagramClient {
    connection: quinn::Connection,
    queue: Arc<Mutex<RetransmitQueue>>,
}

impl DatagramClient {
    /// Offer ordered key datagrams on a direct framed connection. If the receiver
    /// omits the feature, the returned stream is still usable and the handle is None.
    pub async fn dial(addr: &str, cert_sha256: &str, auth_token: &str) -> Result<(QuicDialed, Option<Self>), RpcError> {
        let hello = json!({"framed": true, "features": [ORDERED_KEY_DATAGRAMS]});
        let peer = dial(addr, cert_sha256, auth_token, hello).await?;
        let keys = Self::from_dialed(&peer);
        Ok((peer, keys))
    }

    /// Construct only when both sides opted in during the original handshake.
    pub fn from_dialed(peer: &QuicDialed) -> Option<Self> {
        peer.mixed_input.then(|| Self::new(peer.connection.clone()))
    }

    pub(super) fn new(connection: quinn::Connection) -> Self {
        Self { connection, queue: Arc::new(Mutex::new(RetransmitQueue::default())) }
    }

    /// Sends a `KeyDatagram` immediately and tracks it for retransmission until acked.
    /// Returns `false` if the datagram exceeds the MTU payload cap or fails to send.
    pub fn send_key(&self, dg: KeyDatagram) -> bool {
        let Ok(encoded) = dg.encode() else { return false };
        if encoded.len() > MAX_DATAGRAM_BYTES {
            return false;
        }
        let mut queue = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        if self.connection.send_datagram(encoded.into()).is_err() {
            return false;
        }
        queue.push(dg, Instant::now());
        true
    }

    pub fn on_ack(&self, ack: &EchoSyncDatagram) {
        self.queue.lock().unwrap_or_else(|p| p.into_inner()).ack(ack.channel, ack.ack_seq);
    }

    /// Drains datagrams whose retransmission budget elapsed without ACK so a caller
    /// can resend them over the reliable stream.
    pub fn take_exhausted(&self, channel: u32) -> Vec<KeyDatagram> {
        self.queue.lock().unwrap_or_else(|p| p.into_inner()).take_exhausted(channel)
    }

    /// Spawns the retransmit timer loop; terminates when the QUIC connection closes.
    pub fn spawn_retransmit(&self) -> tokio::task::JoinHandle<()> {
        let conn = self.connection.clone();
        let queue = self.queue.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(RETRANSMIT_INTERVAL);
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let due = queue.lock().unwrap_or_else(|p| p.into_inner()).due(Instant::now(), RETRANSMIT_INTERVAL);
                        for dg in due {
                            if let Ok(encoded) = dg.encode() {
                                let _ = conn.send_datagram(encoded.into());
                            }
                        }
                    }
                    _ = conn.closed() => break,
                }
            }
        })
    }
}

/// Dials a remote QUIC endpoint, verifies its pinned SHA-256 cert, opens stream 0,
/// authenticates with `auth_token`, and performs the `hello` JSON-RPC handshake.
pub async fn dial(addr: &str, cert_sha256: &str, auth_token: &str, hello: Value) -> Result<QuicDialed, RpcError> {
    let remote: SocketAddr = tokio::net::lookup_host(addr)
        .await
        .map_err(|e| RpcError::new("unreachable", format!("cannot resolve quic_addr {addr:?}: {e}"), ""))?
        .next()
        .ok_or_else(|| RpcError::new("unreachable", format!("quic_addr {addr:?} resolved to no address"), ""))?;

    let client_cfg = cert::client_config(cert_sha256)
        .map_err(|e| RpcError::new("unreachable", format!("invalid quic cert pin: {e}"), ""))?;

    let bind_addr = match remote.ip() {
        IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let mut endpoint = quinn::Endpoint::client(bind_addr)
        .map_err(|e| RpcError::new("unreachable", format!("cannot bind QUIC UDP socket: {e}"), ""))?;
    endpoint.set_default_client_config(client_cfg);

    let connecting = endpoint
        .connect(remote, "regina.local")
        .map_err(|e| RpcError::new("unreachable", format!("QUIC connect error: {e}"), ""))?;
    let connection = tokio::time::timeout(Duration::from_secs(10), connecting)
        .await
        .map_err(|_| RpcError::new("unreachable", format!("QUIC handshake to {addr} timed out"), ""))?
        .map_err(|e| RpcError::new("unreachable", format!("QUIC handshake to {addr} failed: {e}"), ""))?;

    let (mut send, recv) = connection
        .open_bi()
        .await
        .map_err(|e| RpcError::new("unreachable", format!("QUIC open_bi failed: {e}"), ""))?;

    cert::write_auth_preamble(&mut send, auth_token)
        .await
        .map_err(|e| RpcError::new("unreachable", format!("QUIC auth write failed: {e}"), ""))?;

    let mut params = json!({"generation": crate::api::GENERATION});
    params.as_object_mut().unwrap().extend(hello.as_object().cloned().unwrap_or_default());
    let offer = super::mixed_input_hello(&params);
    // Receivers predating positive opt-in may assume mixed mode for a plain direct hello.
    if !offer
        && params["framed"] == true
        && params["core"].is_null()
        && !super::has_feature(&params, "stream_input_only")
    {
        if params["features"].is_null() {
            params["features"] = json!([]);
        }
        if let Some(features) = params["features"].as_array_mut() {
            features.push("stream_input_only".into());
        }
    }
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": params});
    send.write_all(format!("{req}\n").as_bytes())
        .await
        .map_err(|e| RpcError::new("unreachable", format!("QUIC hello write failed: {e}"), ""))?;

    let mut lines = BufReader::new(recv);
    let reply = tokio::time::timeout(Duration::from_secs(10), async {
        let mut line = String::new();
        loop {
            line.clear();
            match lines.read_line(&mut line).await {
                Ok(1..) => match serde_json::from_str::<Value>(&line) {
                    Ok(reply) if reply["id"] == 1 => return Some(reply),
                    _ => continue,
                },
                _ => return None,
            }
        }
    })
    .await
    .map_err(|_| RpcError::new("unreachable", format!("QUIC hello from {addr} timed out"), ""))?
    .ok_or_else(|| RpcError::new("unreachable", format!("QUIC stream to {addr} closed before hello"), ""))?;

    match reply.get("error") {
        Some(e) if e["data"]["kind"] == "unsupported_generation" => Err(RpcError::new(
            "incompatible",
            format!("regina core on {addr} speaks another protocol generation"),
            "",
        )),
        Some(e) => Err(RpcError::from_json(e)),
        None => {
            let hello = &reply["result"];
            let mixed_input = offer && hello["framed"] == true && super::has_feature(hello, ORDERED_KEY_DATAGRAMS);
            Ok(QuicDialed { endpoint, connection, send, recv: lines, hello: hello.clone(), mixed_input })
        }
    }
}
