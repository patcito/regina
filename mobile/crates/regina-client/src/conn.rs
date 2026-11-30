//! Dialing one direct connection: QUIC or pinned TLS over TCP, the auth
//! preamble, the `hello` exchange, and what each failure means.
//!
//! One attempt races every candidate of a host: each address on each
//! transport, each with a budget of its own (QUIC a few seconds, because a
//! carrier or a VPN that black-holes UDP answers nothing at all), TCP starting
//! a short head start behind QUIC so a dead UDP path costs a fraction of a
//! second, and the first handshake that completes (`hello` included) wins.

use crate::types::{Error, ErrorKind, Transport};
use regina_wire::hello;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::task::JoinSet;

pub(crate) const QUIC_KEEP_ALIVE: Duration = Duration::from_secs(3);
pub(crate) const QUIC_IDLE: Duration = Duration::from_secs(12);

pub(crate) type Reader = Box<dyn AsyncRead + Unpin + Send>;
pub(crate) type Writer = Box<dyn AsyncWrite + Unpin + Send>;

/// A connection past `hello`, switched to framed mode.
pub(crate) struct Link {
    pub transport: Transport,
    /// The `host:port` that answered (the one that won the race).
    pub addr: String,
    pub reader: Reader,
    pub writer: Writer,
    /// Frame bytes that arrived behind the hello reply.
    pub leftover: Vec<u8>,
    /// The hello `result`.
    pub hello: Value,
    pub quic: Option<quinn::Connection>,
    /// Kept so the UDP socket lives as long as the connection.
    pub _endpoint: Option<quinn::Endpoint>,
    /// `ordered_key_datagrams` offered and confirmed.
    pub mixed: bool,
}

/// What this client says in `hello`.
pub(crate) fn hello_params(client: &str, transport: Transport, datagrams: bool) -> (Value, bool) {
    let mut extra = json!({"framed": true, "client": client});
    if transport == Transport::Quic && datagrams {
        extra["features"] = json!([hello::ORDERED_KEY_DATAGRAMS]);
    }
    hello::direct_params(&extra)
}
/// Every address `addr` resolves to, IPv6 and IPv4 interleaved so a phone
/// never spends its budget on the family its network cannot route.
pub(crate) async fn resolve(addr: &str, timeout: Duration) -> Result<Vec<SocketAddr>, Error> {
    let found = match tokio::time::timeout(timeout, tokio::net::lookup_host(addr)).await {
        Err(_) => return Err(Error::new(ErrorKind::Timeout, format!("resolving {addr} timed out"))),
        Ok(Err(e)) => return Err(Error::new(ErrorKind::Unreachable, format!("cannot resolve {addr}: {e}"))),
        Ok(Ok(found)) => found.collect::<Vec<_>>(),
    };
    if found.is_empty() {
        return Err(Error::new(ErrorKind::Unreachable, format!("{addr} resolved to no address")));
    }
    Ok(interleave(found))
}

/// `v6, v4, v6, v4, ...`: the order the resolved addresses of one candidate are
/// dialled in (a name for a dual-stack core often answers on both).
pub(crate) fn interleave(all: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let (mut v6, mut v4): (Vec<SocketAddr>, Vec<SocketAddr>) = all.into_iter().partition(SocketAddr::is_ipv6);
    let mut out = Vec::with_capacity(v6.len() + v4.len());
    while !v6.is_empty() || !v4.is_empty() {
        if !v6.is_empty() {
            out.push(v6.remove(0));
        }
        if !v4.is_empty() {
            out.push(v4.remove(0));
        }
    }
    out
}

/// A TLS or QUIC handshake failure, classified.
fn handshake_error(transport: Transport, addr: &str, e: impl std::fmt::Display) -> Error {
    let text = e.to_string();
    // rustls reports a refused pin as an invalid certificate (BadSignature),
    // on both transports, in its Display text.
    let kind = if text.contains("BadSignature") || text.contains("invalid peer certificate") {
        ErrorKind::CertMismatch
    } else if text.contains("no application protocol") || text.contains("ALPN") {
        ErrorKind::Incompatible
    } else {
        ErrorKind::Unreachable
    };
    let what = match kind {
        ErrorKind::CertMismatch => "the server's certificate does not match the paired fingerprint".to_string(),
        _ => format!("{} handshake with {addr} failed: {text}", transport_name(transport)),
    };
    Error::new(kind, what)
}

pub(crate) fn transport_name(transport: Transport) -> &'static str {
    match transport {
        Transport::Quic => "QUIC",
        Transport::TcpTls => "TLS-over-TCP",
    }
}

/// Reads the hello reply line byte by byte, leaving later frame bytes unread
/// in `rest` (they belong to the framed stream).
async fn read_line(reader: &mut Reader, limit: usize) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "closed before hello"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.iter().position(|b| *b == b'\n') {
            let rest = buf.split_off(i + 1);
            return Ok((buf, rest));
        }
        if buf.len() > limit {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "hello reply too long"));
        }
    }
}

/// Auth preamble, hello request, hello reply. `timeout` is what is left of the
/// attempt's budget, so a slow handshake cannot double the attempt's length.
#[allow(clippy::too_many_arguments)]
async fn handshake(
    transport: Transport,
    addr: &str,
    mut reader: Reader,
    mut writer: Writer,
    token: &str,
    params: Value,
    timeout: Duration,
    auth_closed: impl Fn(&std::io::Error) -> bool,
) -> Result<(Reader, Writer, Vec<u8>, Value), Error> {
    let lost = |e: std::io::Error| Error::new(ErrorKind::Unreachable, format!("{} to {addr}: {e}", transport_name(transport)));
    let preamble =
        regina_wire::auth::preamble(token).map_err(|e| Error::new(ErrorKind::AuthRejected, e.to_string()))?;
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": params});
    let mut first = preamble;
    first.extend_from_slice(format!("{req}\n").as_bytes());
    writer.write_all(&first).await.map_err(lost)?;
    writer.flush().await.map_err(lost)?;
    let (line, rest) = match tokio::time::timeout(timeout, read_line(&mut reader, 1 << 20)).await {
        Err(_) => return Err(Error::new(ErrorKind::Timeout, format!("no hello from {addr}"))),
        Ok(Err(e)) if auth_closed(&e) => {
            return Err(Error::new(ErrorKind::AuthRejected, "the core refused this device's token"));
        }
        Ok(Err(e)) => return Err(lost(e)),
        Ok(Ok(got)) => got,
    };
    let reply: Value = serde_json::from_slice(&line)
        .map_err(|_| Error::new(ErrorKind::Incompatible, format!("{addr} did not answer hello in JSON")))?;
    if let Some(e) = reply.get("error") {
        let kind = e["data"]["kind"].as_str().unwrap_or("error");
        if kind == "unsupported_generation" {
            return Err(Error::new(ErrorKind::Incompatible, "the core speaks another protocol generation"));
        }
        return Err(Error::new(
            ErrorKind::Rpc(kind.into()),
            e["message"].as_str().unwrap_or("hello refused").to_string(),
        ));
    }
    let result = reply["result"].clone();
    if result["framed"] != true {
        return Err(Error::new(ErrorKind::Incompatible, "the core did not switch to framed mode"));
    }
    if result["generation"].as_u64().is_some_and(|g| g != u64::from(regina_wire::GENERATION)) {
        return Err(Error::new(ErrorKind::Incompatible, "the core speaks another protocol generation"));
    }
    Ok((reader, writer, rest, result))
}

/// One dial: a candidate address on one transport, with its own budget.
pub(crate) struct One<'a> {
    pub transport: Transport,
    /// The candidate as the link wrote it (`host:port`, a name or a literal):
    /// kept as the host's last-good address, so a name is resolved afresh.
    pub name: &'a str,
    /// The address actually dialled (after resolution).
    pub addr: SocketAddr,
    pub pin: &'a str,
    pub token: &'a str,
    pub client: &'a str,
    pub datagrams: bool,
    pub timeout: Duration,
}

/// [`One`] with the whole attempt bounded: a QUIC handshake that hangs (a
/// carrier or a VPN black-holing UDP) costs its budget and no more.
async fn try_one(d: &One<'_>) -> Result<Link, Error> {
    let timed_out =
        || Error::new(ErrorKind::Timeout, format!("{} handshake with {} timed out", transport_name(d.transport), d.addr));
    match tokio::time::timeout(d.timeout, handshake_one(d)).await {
        Ok(r) => r,
        Err(_) => Err(timed_out()),
    }
}

async fn handshake_one(d: &One<'_>) -> Result<Link, Error> {
    match d.transport {
        Transport::Quic => dial_quic(d).await,
        Transport::TcpTls => dial_tcp(d).await,
    }
}

async fn dial_quic(d: &One<'_>) -> Result<Link, Error> {
    let remote = d.addr;
    let addr = remote.to_string();
    let mut config = regina_wire::quic::client_config(d.pin)
        .map_err(|e| Error::new(ErrorKind::CertMismatch, format!("bad certificate pin: {e}")))?;
    // Notice a dead path (a core that stopped without a word, a lost network)
    // in about 12 s instead of the core's 30.
    config.transport_config(regina_wire::quic::transport_config_with(QUIC_KEEP_ALIVE, QUIC_IDLE));
    let bind = match remote.ip() {
        IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let mut endpoint = quinn::Endpoint::client(bind)
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("cannot open a UDP socket: {e}")))?;
    endpoint.set_default_client_config(config);
    let connecting = endpoint
        .connect(remote, regina_wire::SERVER_NAME)
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("QUIC connect to {addr}: {e}")))?;
    let connection = match tokio::time::timeout(d.timeout, connecting).await {
        Err(_) => {
            return Err(Error::new(ErrorKind::Timeout, format!("QUIC handshake with {addr} timed out")));
        }
        Ok(Err(e)) => return Err(handshake_error(Transport::Quic, &addr, e)),
        Ok(Ok(c)) => c,
    };
    let (send, recv) = connection
        .open_bi()
        .await
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("QUIC stream to {addr}: {e}")))?;
    let (params, offered) = hello_params(d.client, Transport::Quic, d.datagrams);
    let conn = connection.clone();
    // The core closes the whole connection with code 1 "unauthorized" when the
    // token is wrong; reading the hello then fails with that close.
    let refused = move |_: &std::io::Error| matches!(conn.close_reason(), Some(quinn::ConnectionError::ApplicationClosed(ref c)) if &c.reason[..] == b"unauthorized");
    let (reader, writer, leftover, hello) =
        handshake(Transport::Quic, &addr, Box::new(recv), Box::new(send), d.token, params, d.timeout, refused).await?;
    let mixed = hello::mixed_confirmed(offered, &hello);
    Ok(Link {
        transport: Transport::Quic,
        addr: d.name.to_string(),
        reader,
        writer,
        leftover,
        hello,
        quic: Some(connection),
        _endpoint: Some(endpoint),
        mixed,
    })
}

async fn dial_tcp(d: &One<'_>) -> Result<Link, Error> {
    let remote = d.addr;
    let addr = remote.to_string();
    let tls = regina_wire::pin::tls_client_config(d.pin)
        .map_err(|e| Error::new(ErrorKind::CertMismatch, format!("bad certificate pin: {e}")))?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
    let tcp = match tokio::time::timeout(d.timeout, tokio::net::TcpStream::connect(remote)).await {
        Err(_) => return Err(Error::new(ErrorKind::Timeout, format!("TCP connect to {addr} timed out"))),
        Ok(Err(e)) => return Err(Error::new(ErrorKind::Unreachable, format!("TCP connect to {addr}: {e}"))),
        Ok(Ok(tcp)) => tcp,
    };
    let _ = tcp.set_nodelay(true);
    let server = rustls::pki_types::ServerName::try_from(regina_wire::SERVER_NAME).expect("a valid server name");
    let stream = match tokio::time::timeout(d.timeout, connector.connect(server, tcp)).await {
        Err(_) => return Err(Error::new(ErrorKind::Timeout, format!("TLS handshake with {addr} timed out"))),
        Ok(Err(e)) => return Err(handshake_error(Transport::TcpTls, &addr, e)),
        Ok(Ok(s)) => s,
    };
    if stream.get_ref().1.alpn_protocol() != Some(regina_wire::ALPN) {
        return Err(Error::new(ErrorKind::Incompatible, format!("{addr} does not speak regina/1")));
    }
    let (read, write) = tokio::io::split(stream);
    let (params, _) = hello_params(d.client, Transport::TcpTls, false);
    // A wrong token: the core shuts the TLS stream down before any reply.
    let refused = |e: &std::io::Error| e.kind() == std::io::ErrorKind::UnexpectedEof;
    let (reader, writer, leftover, hello) =
        handshake(Transport::TcpTls, &addr, Box::new(read), Box::new(write), d.token, params, d.timeout, refused)
            .await?;
    Ok(Link {
        transport: Transport::TcpTls,
        addr: d.name.to_string(),
        reader,
        writer,
        leftover,
        hello,
        quic: None,
        _endpoint: None,
        mixed: false,
    })
}

/// One planned attempt: a transport at an address, started after `delay`, with
/// `timeout` of its own.
pub(crate) struct Plan {
    pub delay: Duration,
    pub transport: Transport,
    pub addr: String,
    pub timeout: Duration,
}

/// What became of one attempt.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The handshake completed.
    Connected,
    /// It failed, for the reason in `error`.
    Failed,
    /// Another attempt connected while this one was still waiting to start.
    Skipped,
}

/// One attempt as it ended, for the connection log.
#[derive(Clone)]
pub(crate) struct Tried {
    pub transport: Transport,
    /// The socket actually dialled (`ip:port`), which is what a log wants.
    pub addr: String,
    pub duration: Duration,
    /// Time since the attempt began (its address list, transports and all).
    pub elapsed: Duration,
    pub outcome: Outcome,
    pub error: Option<Error>,
}

/// One task's end: its plan index, what it became, and the link if it won.
type Joined = (usize, Tried, Result<Link, Error>);

/// Dials every planned attempt (each after its delay), and answers the first
/// whose handshake completes. The attempts still in flight are handed back in
/// the [`JoinSet`]: they keep their own budget and report what became of them
/// when they end (the log names a QUIC timeout even when TCP won first), and a
/// late success is closed rather than leaked.
///
/// Failing everything, the reason is the one retrying cannot fix when there is
/// one (a wrong pin, a refused token), else the preferred attempt's own (QUIC
/// first, the link's first address first).
pub(crate) async fn race(
    plans: Vec<Plan>,
    pin: &str,
    token: &str,
    client: &str,
    datagrams: bool,
    resolve_timeout: Duration,
    since: Instant,
) -> (Result<Link, Error>, Vec<Tried>, JoinSet<Joined>) {
    let mut tried: Vec<(usize, Tried)> = Vec::new();
    // What each candidate resolves to, in the plan's order: a name with both
    // families is two attempts, and the plan's delay sends both together.
    let mut attempts: Vec<(usize, Plan, SocketAddr)> = Vec::new();
    // Every candidate is resolved at once: a name whose lookup hangs costs its
    // own budget, not every later candidate's (literal addresses answer at once).
    let mut lookups = JoinSet::new();
    for (at, plan) in plans.into_iter().enumerate() {
        lookups.spawn(async move {
            let found = resolve(&plan.addr, resolve_timeout).await;
            (at, plan, found)
        });
    }
    let mut resolved = Vec::new();
    while let Some(joined) = lookups.join_next().await {
        if let Ok(r) = joined {
            resolved.push(r);
        }
    }
    resolved.sort_by_key(|r| r.0);
    for (at, plan, found) in resolved {
        match found {
            Ok(addrs) => {
                for addr in addrs {
                    attempts.push((
                        at,
                        Plan {
                            delay: plan.delay,
                            transport: plan.transport,
                            addr: plan.addr.clone(),
                            timeout: plan.timeout,
                        },
                        addr,
                    ));
                }
            }
            Err(e) => tried.push((
                at,
                Tried {
                    transport: plan.transport,
                    addr: plan.addr.clone(),
                    duration: Duration::ZERO,
                    elapsed: since.elapsed(),
                    outcome: Outcome::Failed,
                    error: Some(e),
                },
            )),
        }
    }
    if attempts.is_empty() {
        return (Err(best_error(&tried)), tried.into_iter().map(|(_, t)| t).collect(), JoinSet::new());
    }
    let mut tasks = JoinSet::new();
    // Set when one attempt wins: an attempt still waiting for its head start or
    // its stagger does not dial a core something already reached.
    let won = Arc::new(std::sync::atomic::AtomicBool::new(false));
    for (at, plan, addr) in attempts {
        let (pin, token, client) = (pin.to_owned(), token.to_owned(), client.to_owned());
        let won = won.clone();
        tasks.spawn(async move {
            if !plan.delay.is_zero() {
                tokio::time::sleep(plan.delay).await;
            }
            if won.load(std::sync::atomic::Ordering::Relaxed) {
                let t = Tried {
                    transport: plan.transport,
                    addr: plan.addr,
                    duration: Duration::ZERO,
                    elapsed: since.elapsed(),
                    outcome: Outcome::Skipped,
                    error: None,
                };
                let skipped = Error::new(ErrorKind::NotConnected, "another attempt connected first");
                return (at, t, Err(skipped));
            }
            let started = Instant::now();
            let one = One {
                transport: plan.transport,
                name: &plan.addr,
                addr,
                pin: &pin,
                token: &token,
                client: &client,
                datagrams,
                timeout: plan.timeout,
            };
            let r = try_one(&one).await;
            let mut link = match r {
                Ok(l) => l,
                Err(e) => {
                    let t = Tried {
                        transport: plan.transport,
                        addr: addr.to_string(),
                        duration: started.elapsed(),
                        elapsed: since.elapsed(),
                        outcome: Outcome::Failed,
                        error: Some(e.clone()),
                    };
                    return (at, t, Err(e));
                }
            };
            link.addr = plan.addr;
            let t = Tried {
                transport: plan.transport,
                addr: addr.to_string(),
                duration: started.elapsed(),
                elapsed: since.elapsed(),
                outcome: Outcome::Connected,
                error: None,
            };
            (at, t, Ok(link))
        });
    }
    let mut winner = None;
    while let Some(joined) = tasks.join_next().await {
        let Ok((at, t, r)) = joined else { continue };
        let ok = r.is_ok();
        tried.push((at, t));
        if ok {
            won.store(true, std::sync::atomic::Ordering::Relaxed);
            winner = Some(r);
            break;
        }
    }
    tried.sort_by_key(|a| a.0);
    let result = match winner {
        Some(r) => r,
        None => Err(best_error(&tried)),
    };
    (result, tried.into_iter().map(|(_, t)| t).collect(), tasks)
}

/// The reason a connection attempt with nothing to show reports.
fn best_error(tried: &[(usize, Tried)]) -> Error {
    let fatal = tried
        .iter()
        .filter_map(|(_, t)| t.error.as_ref())
        .find(|e| !e.retryable())
        .cloned();
    fatal
        .or_else(|| tried.iter().find_map(|(_, t)| t.error.clone()))
        .unwrap_or_else(|| Error::new(ErrorKind::Unreachable, "no address to dial"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolved_addresses_are_dialled_v6_then_v4_alternating() {
        let a = |s: &str| s.parse::<SocketAddr>().unwrap();
        let all = vec![a("1.2.3.4:9"), a("1.2.3.5:9"), a("[::1]:9"), a("[2001:db8::1]:9")];
        assert_eq!(
            interleave(all).iter().map(SocketAddr::to_string).collect::<Vec<_>>(),
            ["[::1]:9", "1.2.3.4:9", "[2001:db8::1]:9", "1.2.3.5:9"]
        );
    }

    #[test]
    fn a_connection_nothing_could_fix_is_reported_over_a_timeout() {
        let tried = vec![
            (0, Tried {
                transport: Transport::Quic,
                addr: "1.2.3.4:9".into(),
                duration: Duration::from_secs(3),
                elapsed: Duration::from_secs(3),
                outcome: Outcome::Failed,
                error: Some(Error::new(ErrorKind::Timeout, "QUIC handshake with 1.2.3.4:9 timed out")),
            }),
            (1, Tried {
                transport: Transport::TcpTls,
                addr: "1.2.3.4:10".into(),
                duration: Duration::from_millis(20),
                elapsed: Duration::from_secs(3),
                outcome: Outcome::Failed,
                error: Some(Error::new(ErrorKind::CertMismatch, "the server's certificate does not match")),
            }),
        ];
        assert_eq!(best_error(&tried).kind, ErrorKind::CertMismatch);
        let only_timeouts: Vec<_> =
            tried.iter().filter(|(at, _)| *at == 0).cloned().collect();
        assert_eq!(best_error(&only_timeouts).kind, ErrorKind::Timeout, "the first attempt's own reason");
        assert_eq!(best_error(&[]).kind, ErrorKind::Unreachable);
    }
}
