//! Dialing one direct connection: QUIC or pinned TLS over TCP, the auth
//! preamble, the `hello` exchange, and what each failure means.
//!
//! One attempt races every candidate of a host: each address on each
//! transport, each with a budget of its own (QUIC a few seconds, because a
//! carrier or a VPN that black-holes UDP answers nothing at all), TCP starting
//! a short head start behind QUIC so a dead UDP path costs a fraction of a
//! second, and the first handshake that completes (`hello` included) wins.

use crate::mesh::{
    MeshDialer, MeshRelay, SshMeshTarget, is_tailnet_ip, parse_ssh_target_for_mesh,
    should_fallback_to_mesh_on_dns_err, should_use_mesh,
};
use crate::types::{Error, ErrorKind, SshRoute, Transport};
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
    /// Something that must outlive the link but is none of its business: the
    /// `ssh` child whose stdio this link reads and writes.
    pub guard: Option<Box<dyn std::any::Any + Send>>,
    /// `ordered_key_datagrams` offered and confirmed.
    pub mixed: bool,
    /// `per_channel_streams` offered and confirmed.
    pub per_channel_streams: bool,
}

/// What this client says in `hello`.
pub(crate) fn hello_params(client: &str, transport: Transport, datagrams: bool) -> (Value, bool) {
    let mut extra = json!({"framed": true, "client": client});
    if transport == Transport::Quic {
        let mut features = vec![hello::PER_CHANNEL_STREAMS];
        if datagrams {
            features.push(hello::ORDERED_KEY_DATAGRAMS);
        }
        extra["features"] = json!(features);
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

/// The core refused the QUIC connection before the handshake
/// (CONNECTION_REFUSED): it is busy, with too many connections still
/// authenticating, or it throttles this network's address after wrong tokens
/// from it (COMPAT D3). Another device behind the same address may be the one
/// that failed, so this is retried with backoff, never taken as a refusal of
/// this device's token (that is the `unauthorized` close after the token).
pub(crate) fn refused_as_busy(e: &quinn::ConnectionError) -> bool {
    matches!(e, quinn::ConnectionError::ConnectionClosed(c) if c.error_code == quinn::TransportErrorCode::CONNECTION_REFUSED)
}

fn quic_handshake_error(addr: &str, e: quinn::ConnectionError) -> Error {
    if refused_as_busy(&e) {
        return Error::new(ErrorKind::Unreachable, format!("the core at {addr} is busy (too many connection attempts from this network): retrying"));
    }
    handshake_error(Transport::Quic, addr, e)
}

pub(crate) fn transport_name(transport: Transport) -> &'static str {
    match transport {
        Transport::Quic => "QUIC",
        Transport::TcpTls => "TLS-over-TCP",
        Transport::Local => "local socket",
        Transport::Ssh => "ssh",
    }
}

/// Reads one line into `buf`, leaving later bytes in `buf` (they are either
/// the next line's own or, once the reply is in, the framed stream's).
async fn read_line(reader: &mut Reader, buf: &mut Vec<u8>, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(i) = buf.iter().position(|b| *b == b'\n') {
            // `buf` keeps what came behind the line: a banner and the reply
            // often arrive in one read.
            let rest = buf.split_off(i + 1);
            return Ok(std::mem::replace(buf, rest));
        }
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "closed before hello"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > limit {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "hello reply too long"));
        }
    }
}

/// Auth preamble (when there is a token), hello request, hello reply. `timeout`
/// is what is left of the attempt's budget, so a slow handshake cannot double
/// the attempt's length.
///
/// `skip_noise` drops whatever comes back before the reply: a local socket and
/// an ssh session may print a banner (a shell profile, sshd's own line) first,
/// and the reply is the first line that is JSON with our `"id":1`.
#[allow(clippy::too_many_arguments)]
async fn handshake(
    transport: Transport,
    addr: &str,
    mut reader: Reader,
    mut writer: Writer,
    token: Option<&str>,
    skip_noise: bool,
    params: Value,
    timeout: Duration,
    auth_closed: impl Fn(&std::io::Error) -> bool,
) -> Result<(Reader, Writer, Vec<u8>, Value), Error> {
    let lost =
        |e: std::io::Error| Error::new(ErrorKind::Unreachable, format!("{} to {addr}: {e}", transport_name(transport)));
    let preamble = match token {
        Some(token) => {
            regina_wire::auth::preamble(token).map_err(|e| Error::new(ErrorKind::AuthRejected, e.to_string()))?
        }
        // A local socket and ssh carry no auth preamble: the line is already ours.
        None => Vec::new(),
    };
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": params});
    let mut first = preamble;
    first.extend_from_slice(format!("{req}\n").as_bytes());
    writer.write_all(&first).await.map_err(lost)?;
    writer.flush().await.map_err(lost)?;
    crate::logcat::info(&format!("hello sent to {addr} over {}", transport_name(transport)));
    let read = async {
        let mut rest: Vec<u8> = Vec::new();
        let mut noise = 0usize;
        loop {
            let line = read_line(&mut reader, &mut rest, 1 << 20).await?;
            if !skip_noise {
                return Ok((line, std::mem::take(&mut rest)));
            }
            if serde_json::from_slice::<Value>(&line).is_ok_and(|v| v["id"].as_u64() == Some(1)) {
                return Ok((line, std::mem::take(&mut rest)));
            }
            // Bounded: a remote that never stops printing must not hold the dial.
            noise += line.len();
            if noise > 64 * 1024 {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "no hello reply in 64 KiB"));
            }
        }
    };
    let (line, rest) = match tokio::time::timeout(timeout, read).await {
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
    crate::logcat::info(&format!(
        "hello reply from {addr}: version {:?}, framed {}, generation {:?}, features {:?}",
        result["version"].as_str().unwrap_or_default(),
        result["framed"],
        result["generation"].as_u64(),
        result["features"],
    ));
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
    /// The candidate as the link wrote it (`host:port`, a name or a literal, a
    /// socket path, an ssh target): kept as the host's last-good address, so a
    /// name is resolved afresh.
    pub name: &'a str,
    /// The address actually dialled (after resolution). `None` for the
    /// transports that have nothing to resolve: a local socket and ssh.
    pub addr: Option<SocketAddr>,
    pub pin: &'a str,
    pub token: &'a str,
    pub client: &'a str,
    pub datagrams: bool,
    pub timeout: Duration,
    /// The route of an ssh dial (its `ssh` plans carry nothing else).
    pub ssh: Option<&'a SshRoute>,
    /// Whether this attempt should dial through `mesh` instead of direct OS sockets.
    pub use_mesh: bool,
    /// Optional embedded Headscale userspace mesh dialer.
    pub mesh: Option<Arc<dyn MeshDialer>>,
}

/// [`One`] with the whole attempt bounded: a QUIC handshake that hangs (a
/// carrier or a VPN black-holing UDP) costs its budget and no more.
async fn try_one(d: &One<'_>) -> Result<Link, Error> {
    // ssh waits for a login banner and reports why it failed: it bounds itself,
    // and a plain timeout would throw that reason away.
    if d.transport == Transport::Ssh {
        return handshake_one(d).await;
    }
    let where_ = d.addr.map_or_else(|| d.name.to_string(), |a| a.to_string());
    let timed_out =
        || Error::new(ErrorKind::Timeout, format!("{} handshake with {where_} timed out", transport_name(d.transport)));
    match tokio::time::timeout(d.timeout, handshake_one(d)).await {
        Ok(r) => r,
        Err(_) => Err(timed_out()),
    }
}

async fn handshake_one(d: &One<'_>) -> Result<Link, Error> {
    match d.transport {
        Transport::Quic => dial_quic(d).await,
        Transport::TcpTls => dial_tcp(d).await,
        Transport::Local => dial_local(d.name, d.client, d.timeout).await,
        Transport::Ssh => {
            dial_ssh_with_mesh(
                d.ssh.expect("an ssh dial carries its route"),
                d.client,
                d.timeout,
                None,
                d.mesh.clone(),
            )
            .await
        }
    }
}

async fn dial_quic(d: &One<'_>) -> Result<Link, Error> {
    let (remote, display_addr, relay_guard): (SocketAddr, String, Option<MeshRelay>) = if d.use_mesh {
        let mesh = d
            .mesh
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::Unreachable, "mesh dialer is not configured"))?;
        let target = d.addr.map_or_else(|| d.name.to_string(), |a| a.to_string());
        let target_for_call = target.clone();
        let mesh = Arc::clone(mesh);
        let timeout = d.timeout;
        let relay = tokio::task::spawn_blocking(move || mesh.open_udp_relay(&target_for_call, timeout))
            .await
            .map_err(|e| Error::new(ErrorKind::Unreachable, format!("mesh UDP relay task failed for {target}: {e}")))?
            .map_err(|e| Error::new(ErrorKind::Unreachable, format!("mesh UDP relay to {target}: {e}")))?;
        let local = relay.local_addr;
        crate::logcat::info(&format!("QUIC mesh UDP relay opened for {target} -> {local}"));
        (local, target, Some(relay))
    } else {
        let remote = d.addr.expect("a QUIC dial has a resolved address");
        (remote, remote.to_string(), None)
    };
    let addr = display_addr;
    let mut config = regina_wire::quic::client_config(d.pin)
        .map_err(|e| Error::new(ErrorKind::CertMismatch, format!("bad certificate pin: {e}")))?;
    // Notice a dead path (a core that stopped without a word, a lost network)
    // in about 12 s instead of the core's 30.
    config.transport_config(regina_wire::quic::transport_config_with(QUIC_KEEP_ALIVE, QUIC_IDLE));
    let bind = match remote.ip() {
        IpAddr::V4(ip) if ip.is_loopback() => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        IpAddr::V6(ip) if ip.is_loopback() => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
        IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let mut endpoint = quinn::Endpoint::client(bind)
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("cannot open a UDP socket: {e}")))?;
    endpoint.set_default_client_config(config);
    let connecting = endpoint
        .connect(remote, regina_wire::SERVER_NAME)
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("QUIC connect to {addr}: {e}")))?;
    let began = std::time::Instant::now();
    let connection = match tokio::time::timeout(d.timeout, connecting).await {
        Err(_) => {
            return Err(Error::new(ErrorKind::Timeout, format!("QUIC handshake with {addr} timed out")));
        }
        Ok(Err(e)) => return Err(quic_handshake_error(&addr, e)),
        Ok(Ok(c)) => c,
    };
    crate::logcat::info(&format!("QUIC handshake with {addr} done in {} ms", began.elapsed().as_millis()));
    let (send, recv) = connection
        .open_bi()
        .await
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("QUIC stream to {addr}: {e}")))?;
    let (params, offered) = hello_params(d.client, Transport::Quic, d.datagrams);
    let offered_per_channel = hello::per_channel_streams_hello(&params);
    let conn = connection.clone();
    // The core closes the whole connection with code 1 "unauthorized" when the
    // token is wrong; reading the hello then fails with that close.
    let refused = move |_: &std::io::Error| matches!(conn.close_reason(), Some(quinn::ConnectionError::ApplicationClosed(ref c)) if &c.reason[..] == b"unauthorized");
    let (reader, writer, leftover, hello) = handshake(
        Transport::Quic,
        &addr,
        Box::new(recv),
        Box::new(send),
        Some(d.token),
        false,
        params,
        d.timeout,
        refused,
    )
    .await?;
    let mixed = hello::mixed_confirmed(offered, &hello);
    let per_channel_streams = hello::per_channel_streams_confirmed(offered_per_channel, &hello);
    Ok(Link {
        transport: Transport::Quic,
        addr: d.name.to_string(),
        reader,
        writer,
        leftover,
        hello,
        quic: Some(connection),
        _endpoint: Some(endpoint),
        guard: relay_guard.map(|r| Box::new(r) as Box<dyn std::any::Any + Send>),
        mixed,
        per_channel_streams,
    })
}

async fn dial_tcp(d: &One<'_>) -> Result<Link, Error> {
    let (remote, display_addr, relay_guard): (SocketAddr, String, Option<MeshRelay>) = if d.use_mesh {
        let mesh = d
            .mesh
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::Unreachable, "mesh dialer is not configured"))?;
        let target = d.addr.map_or_else(|| d.name.to_string(), |a| a.to_string());
        let target_for_call = target.clone();
        let mesh = Arc::clone(mesh);
        let timeout = d.timeout;
        let relay = tokio::task::spawn_blocking(move || mesh.open_tcp_relay(&target_for_call, timeout))
            .await
            .map_err(|e| Error::new(ErrorKind::Unreachable, format!("mesh TCP relay task failed for {target}: {e}")))?
            .map_err(|e| Error::new(ErrorKind::Unreachable, format!("mesh TCP relay to {target}: {e}")))?;
        let local = relay.local_addr;
        crate::logcat::info(&format!("TLS-over-TCP mesh relay opened for {target} -> {local}"));
        (local, target, Some(relay))
    } else {
        let remote = d.addr.expect("a TCP dial has a resolved address");
        (remote, remote.to_string(), None)
    };
    let addr = display_addr;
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
    crate::logcat::info(&format!("TLS handshake with {addr} done"));
    if stream.get_ref().1.alpn_protocol() != Some(regina_wire::ALPN) {
        return Err(Error::new(ErrorKind::Incompatible, format!("{addr} does not speak regina/1")));
    }
    let (read, write) = tokio::io::split(stream);
    let (params, _) = hello_params(d.client, Transport::TcpTls, false);
    // A wrong token: the core shuts the TLS stream down before any reply.
    let refused = |e: &std::io::Error| e.kind() == std::io::ErrorKind::UnexpectedEof;
    let (reader, writer, leftover, hello) = handshake(
        Transport::TcpTls,
        &addr,
        Box::new(read),
        Box::new(write),
        Some(d.token),
        false,
        params,
        d.timeout,
        refused,
    )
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
        guard: relay_guard.map(|r| Box::new(r) as Box<dyn std::any::Any + Send>),
        mixed: false,
        per_channel_streams: false,
    })
}

/// A local core's socket. A refused or missing socket is the caller's to word
/// (both mean "nothing is listening there").
#[cfg(unix)]
async fn local_stream(path: &str) -> std::io::Result<tokio::net::UnixStream> {
    tokio::net::UnixStream::connect(path).await
}

#[cfg(windows)]
async fn local_stream(path: &str) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    match ClientOptions::new().open(path) {
        // ERROR_PIPE_BUSY: the core is mid-accept, which Windows expects a
        // caller to wait out briefly rather than treat as gone.
        Err(e) if e.raw_os_error() == Some(231) => {
            tokio::time::sleep(Duration::from_millis(50)).await;
            ClientOptions::new().open(path)
        }
        other => other,
    }
}

/// A core on this machine, over its unix socket (or Windows named pipe): the
/// same protocol as a direct connection, minus TLS and minus the auth preamble.
#[cfg(any(unix, windows))]
pub(crate) async fn dial_local(path: &str, client: &str, timeout: Duration) -> Result<Link, Error> {
    let no_core = || Error::new(ErrorKind::Unreachable, format!("no core is listening at {path}"));
    let stream = local_stream(path).await.map_err(|_| no_core())?;
    let (read, write) = tokio::io::split(stream);
    // Nothing to pin or authenticate: the socket's own permissions are the auth.
    let (params, _) = hello_params(client, Transport::TcpTls, false);
    let (reader, writer, leftover, hello) = handshake(
        Transport::Local,
        path,
        Box::new(read),
        Box::new(write),
        None,
        false,
        params,
        timeout,
        |_: &std::io::Error| false,
    )
    .await?;
    Ok(Link {
        transport: Transport::Local,
        addr: path.to_string(),
        reader,
        writer,
        leftover,
        hello,
        quic: None,
        _endpoint: None,
        guard: None,
        mixed: false,
        per_channel_streams: false,
    })
}

#[cfg(not(any(unix, windows)))]
pub(crate) async fn dial_local(path: &str, client: &str, timeout: Duration) -> Result<Link, Error> {
    let _ = (path, client, timeout);
    Err(Error::new(ErrorKind::Unreachable, "no local sockets here"))
}

// --- A core over ssh -------------------------------------------------------

/// What a remote line says when the core is not installed there.
const NOT_HERE: &str = "regina-core is not installed here";

/// A session name the core can use: one path-free word (`[A-Za-z0-9._-]+`,
/// never `.` or `..`, which name its own folders).
fn session_ok(session: &str) -> bool {
    !session.is_empty()
        && session != "."
        && session != ".."
        && session.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The shell line that runs there: `regina-core connect`, found on PATH, else in
/// `~/.local/bin`. Copied word for word from the old core's `pipe()`: a line
/// this client sends must mean there exactly what the core's own line means.
fn remote_line(session: Option<&str>) -> Result<String, Error> {
    let env = match session.filter(|s| !s.is_empty()) {
        Some(session) => {
            if !session_ok(session) {
                return Err(Error::new(ErrorKind::Incompatible, format!("bad session name {session:?}")));
            }
            format!("REGINA_SESSION={session} ")
        }
        None => String::new(),
    };
    Ok(format!(
        "sh -c 'p=$(command -v regina-core) || p=$HOME/.local/bin/regina-core; [ -x \"$p\" ] || p=$(command -v rgn) || p=$HOME/.local/bin/rgn; [ -x \"$p\" ] || {{ echo \"{NOT_HERE}\" >&2; exit 127; }}; {env}exec \"$p\" connect'"
    ))
}

/// A Windows command line as words: double quotes group, and `\"` is a quote
/// inside them. Kept checkable on every platform (only Windows calls it).
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_words(target: &str) -> Result<Vec<String>, Error> {
    let bad = || Error::new(ErrorKind::Incompatible, "bad ssh target");
    // CommandLineToArgvW would read a leading space as an empty argv[0].
    let target = target.trim_start_matches(' ');
    if target.is_empty() || target.chars().any(char::is_control) {
        return Err(bad());
    }
    let (mut words, mut word) = (Vec::new(), String::new());
    let (mut quoted, mut any) = (false, false);
    let mut chars = target.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => match chars.next() {
                Some('"') => {
                    word.push('"');
                    any = true;
                }
                Some(other) => {
                    word.push('\\');
                    word.push(other);
                    any = true;
                }
                None => word.push('\\'),
            },
            c if c.is_whitespace() && !quoted => {
                if any {
                    words.push(std::mem::take(&mut word));
                    any = false;
                }
            }
            c => {
                word.push(c);
                any = true;
            }
        }
    }
    if quoted {
        return Err(bad());
    }
    if any {
        words.push(word);
    }
    if words.first().is_none_or(|word| word.is_empty()) {
        return Err(bad());
    }
    Ok(words)
}

/// The program and arguments that put `regina-core connect`'s stdio on our end:
/// either ssh to a target, or a `via` command line that runs the line itself.
/// Pure, so what goes to the OS can be checked without an OS.
pub(crate) fn ssh_argv(route: &SshRoute) -> Result<(String, Vec<String>), Error> {
    let line = remote_line(route.session.as_deref())?;
    let target = route.target.as_str();
    if route.via {
        // One local command line: the line to run there is its last argument.
        if target.trim().is_empty() || target.chars().any(char::is_control) {
            return Err(Error::new(ErrorKind::Incompatible, "bad ssh target"));
        }
        #[cfg(windows)]
        {
            let words = windows_words(target)?;
            let mut args = words[1..].to_vec();
            args.push(line);
            return Ok((words[0].clone(), args));
        }
        #[cfg(not(windows))]
        {
            // `sh -c '<command> "$1"' sh <line>`: the target never goes near a
            // shell parser, it is one program line with the line as its word.
            return Ok(("sh".into(), vec!["-c".into(), format!("{target} \"$1\""), "sh".into(), line]));
        }
    }
    // An ssh target goes to ssh as one argument: never an option (no leading
    // `-`), never two words.
    if target.is_empty() || target.starts_with('-') || target.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(Error::new(ErrorKind::Incompatible, "bad ssh target"));
    }
    // BatchMode: never prompt (a prompt would hang the dial); short connect
    // timeout; keep-alives so a dead line is noticed like the core's own.
    let args = [
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=4",
        target,
        &line,
    ];
    Ok(("ssh".into(), args.iter().map(|a| (*a).to_string()).collect()))
}

/// Why an ssh dial failed, from what ssh itself said. Only the last stderr line
/// is ever passed on: the rest may name keys, hosts or env nobody chose to share.
fn ssh_failure(route: &SshRoute, exit_code: Option<i32>, stderr: &str) -> Error {
    let target = route.target.as_str();
    let lower = stderr.to_ascii_lowercase();
    // The remote line says so itself, and exits 127 like a missing command.
    if stderr.contains(NOT_HERE) || exit_code == Some(127) {
        return Error::new(ErrorKind::Rpc("core_missing".into()), format!("regina-core is not installed on {target}"));
    }
    // A host key nobody has accepted yet: only a person at a terminal can.
    if stderr.contains("Host key verification failed") || stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        return Error::new(
            ErrorKind::NeedsLogin,
            format!("ssh does not trust {target}'s host key yet: run ssh {target} in a terminal once"),
        );
    }
    // No usable key, a passphrase, a password or a code: a person must log in
    // once. Retrying only burns sshd's MaxAuthTries and gets the address banned.
    let methods = ["publickey", "keyboard-interactive", "password"].iter().any(|m| lower.contains(m));
    if (lower.contains("permission denied") && methods) || stderr.contains("Too many authentication failures") {
        return Error::new(
            ErrorKind::NeedsLogin,
            format!("ssh to {target} needs you to log in once: run ssh {target} in a terminal"),
        );
    }
    if lower.contains("unsupported_generation") {
        return Error::new(ErrorKind::Incompatible, "the core speaks another protocol generation");
    }
    match stderr.lines().map(str::trim).rfind(|line| !line.is_empty()) {
        Some(why) => Error::new(
            ErrorKind::Unreachable,
            format!("cannot reach {target}: {}", why.chars().take(200).collect::<String>()),
        ),
        None => Error::new(ErrorKind::Unreachable, format!("cannot reach {target}: the connection closed")),
    }
}

/// The exit code and stderr of a child that failed, bounded (2 s, 8 KiB): a
/// wrapper that never stops printing must not hold the dial.
async fn child_report(child: &mut tokio::process::Child) -> (Option<i32>, String) {
    let mut text: Vec<u8> = Vec::new();
    if let Some(mut err) = child.stderr.take() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut buf = [0u8; 1024];
        while text.len() < 8 * 1024 {
            match tokio::time::timeout_at(deadline, err.read(&mut buf)).await {
                Ok(Ok(n)) if n > 0 => text.extend_from_slice(&buf[..n.min(8 * 1024 - text.len())]),
                _ => break,
            }
        }
    }
    let code = tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .and_then(|status| status.code());
    (code, String::from_utf8_lossy(&text).into_owned())
}

/// `ssh` arguments when connecting through a local loopback TCP mesh relay:
/// keeps the same BatchMode / timeout / keep-alive / remote-line invariants and
/// sets `-o HostKeyAlias=<original_host>` so `known_hosts` still verifies the
/// real host key rather than `127.0.0.1:<relay_port>`.
pub(crate) fn ssh_mesh_argv(
    route: &SshRoute,
    target: &SshMeshTarget,
    relay_port: u16,
) -> Result<(String, Vec<String>), Error> {
    let line = remote_line(route.session.as_deref())?;
    let dest = match &target.user {
        Some(user) => format!("{user}@127.0.0.1"),
        None => "127.0.0.1".to_string(),
    };
    let args = vec![
        "-T".to_string(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        "-o".into(),
        "ServerAliveInterval=15".into(),
        "-o".into(),
        "ServerAliveCountMax=4".into(),
        "-o".into(),
        format!("HostKeyAlias={}", target.host_key_alias),
        "-p".into(),
        relay_port.to_string(),
        dest,
        line,
    ];
    Ok(("ssh".into(), args))
}

#[allow(dead_code)]
pub(crate) async fn dial_ssh(route: &SshRoute, client: &str, timeout: Duration) -> Result<Link, Error> {
    dial_ssh_with_mesh(route, client, timeout, None, None).await
}

/// [`dial_ssh`] with the program replaced: tests run a stand-in for ssh while
/// the arguments stay exactly the ones ssh would get.
#[allow(dead_code)]
pub(crate) async fn dial_ssh_with(
    route: &SshRoute,
    client: &str,
    timeout: Duration,
    program_override: Option<&str>,
) -> Result<Link, Error> {
    dial_ssh_with_mesh(route, client, timeout, program_override, None).await
}

/// [`dial_ssh_with`] with optional embedded mesh TCP relay support for explicit
/// tailnet SSH targets (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`, `*.ts.net`, or
/// `*.<tailnet_suffix>`).
pub(crate) async fn dial_ssh_with_mesh(
    route: &SshRoute,
    client: &str,
    timeout: Duration,
    program_override: Option<&str>,
    mesh: Option<Arc<dyn MeshDialer>>,
) -> Result<Link, Error> {
    let mesh_target = if !route.via {
        mesh.as_ref().and_then(|m| {
            parse_ssh_target_for_mesh(&route.target, m.tailnet_suffix().as_deref(), m.is_active())
        })
    } else {
        None
    };

    let (program, args, relay_guard): (String, Vec<String>, Option<MeshRelay>) =
        if let (Some(mesh_dialer), Some(target)) = (mesh, mesh_target) {
            let remote_addr = target.remote_addr.clone();
            let remote_for_err = remote_addr.clone();
            let relay = tokio::task::spawn_blocking(move || mesh_dialer.open_tcp_relay(&remote_addr, timeout))
                .await
                .map_err(|e| {
                    Error::new(ErrorKind::Unreachable, format!("mesh SSH relay task failed for {remote_for_err}: {e}"))
                })?
                .map_err(|e| Error::new(ErrorKind::Unreachable, format!("mesh SSH relay to {remote_for_err}: {e}")))?;
            crate::logcat::info(&format!(
                "SSH mesh TCP relay opened for {} -> {}",
                target.remote_addr, relay.local_addr
            ));
            let (program, args) = ssh_mesh_argv(route, &target, relay.local_addr.port())?;
            (program, args, Some(relay))
        } else {
            let (program, args) = ssh_argv(route)?;
            (program, args, None)
        };
    let mut cmd = tokio::process::Command::new(program_override.unwrap_or(&program));
    cmd.args(&args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // A pipe from a background app must not open a console of its own.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return Err(ssh_failure(route, None, &e.to_string())),
    };
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(ssh_failure(route, None, "its pipes could not be opened"));
    };
    // No token over ssh: the login is the auth, exactly as over a local socket.
    let (params, _) = hello_params(client, Transport::TcpTls, false);
    let dial = handshake(
        Transport::Ssh,
        &route.target,
        Box::new(stdout),
        Box::new(stdin),
        None,
        // A shell profile there may print before the reply: skip what is not it.
        true,
        params,
        timeout,
        |_: &std::io::Error| false,
    );
    let dialed = match tokio::time::timeout(timeout, dial).await {
        Ok(dialed) => dialed,
        Err(_) => Err(Error::new(ErrorKind::Timeout, format!("no hello over ssh to {}", route.target))),
    };
    match dialed {
        Ok((reader, writer, leftover, hello)) => {
            // ssh's own warnings go to stderr for the whole session: read them
            // away, or a full pipe would one day stall the child.
            if let Some(mut err) = child.stderr.take() {
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut err, &mut tokio::io::sink()).await;
                });
            }
            let guard: Box<dyn std::any::Any + Send> = match relay_guard {
                Some(relay) => Box::new((child, relay)),
                None => Box::new(child),
            };
            Ok(Link {
                transport: Transport::Ssh,
                addr: route.target.clone(),
                reader,
                writer,
                leftover,
                hello,
                quic: None,
                _endpoint: None,
                // The child (and optional mesh TCP relay) die with the link.
                guard: Some(guard),
                mixed: false,
                per_channel_streams: false,
            })
        }
        Err(e) => {
            // A core that answered and refused (an error reply, another
            // generation) is a real answer: ssh did its job, keep it.
            if matches!(e.kind, ErrorKind::Incompatible | ErrorKind::Rpc(_)) {
                return Err(e);
            }
            let (code, stderr) = child_report(&mut child).await;
            Err(ssh_failure(route, code, &stderr))
        }
    }
}

/// One planned attempt: a transport at an address, started after `delay`, with
/// `timeout` of its own.
pub(crate) struct Plan {
    pub delay: Duration,
    pub transport: Transport,
    pub addr: String,
    pub timeout: Duration,
    /// The route of an `ssh` plan (a local socket plan needs only its path).
    pub ssh: Option<SshRoute>,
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
#[allow(clippy::too_many_arguments)]
pub(crate) async fn race(
    plans: Vec<Plan>,
    pin: &str,
    token: &str,
    client: &str,
    datagrams: bool,
    resolve_timeout: Duration,
    since: Instant,
    mesh: Option<Arc<dyn MeshDialer>>,
) -> (Result<Link, Error>, Vec<Tried>, JoinSet<Joined>) {
    let mut tried: Vec<(usize, Tried)> = Vec::new();
    let mesh_active = mesh.as_ref().is_some_and(|m| m.is_active());
    let tailnet_suffix = if mesh_active {
        mesh.as_ref().and_then(|m| m.tailnet_suffix())
    } else {
        None
    };
    // What each candidate resolves to, in the plan's order: a name with both
    // families is two attempts, and the plan's delay sends both together.
    // A plan with nothing to resolve (a socket path, an ssh target, or a mesh
    // target resolved by tsnet MagicDNS) is one attempt with no OS SocketAddr.
    let mut attempts: Vec<(usize, Plan, Option<SocketAddr>, bool)> = Vec::new();
    // Every candidate is resolved at once: a name whose lookup hangs costs its
    // own budget, not every later candidate's (literal addresses answer at once).
    let mut lookups = JoinSet::new();
    for (at, plan) in plans.into_iter().enumerate() {
        if matches!(plan.transport, Transport::Local | Transport::Ssh) {
            attempts.push((at, plan, None, false));
            continue;
        }
        let literal_ip = plan.addr.parse::<SocketAddr>().ok().map(|s| s.ip());
        if should_use_mesh(&plan.addr, literal_ip, tailnet_suffix.as_deref(), mesh_active) {
            attempts.push((at, plan, None, true));
            continue;
        }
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
                    let use_mesh = mesh_active && is_tailnet_ip(addr.ip());
                    attempts.push((
                        at,
                        Plan {
                            delay: plan.delay,
                            transport: plan.transport,
                            addr: plan.addr.clone(),
                            timeout: plan.timeout,
                            ssh: plan.ssh.clone(),
                        },
                        Some(addr),
                        use_mesh,
                    ));
                }
            }
            Err(e) => {
                if should_fallback_to_mesh_on_dns_err(&plan.addr, mesh_active) {
                    crate::logcat::info(&format!(
                        "OS DNS failed for {} ({e}); falling back to embedded mesh",
                        plan.addr
                    ));
                    attempts.push((at, plan, None, true));
                } else {
                    tried.push((
                        at,
                        Tried {
                            transport: plan.transport,
                            addr: plan.addr.clone(),
                            duration: Duration::ZERO,
                            elapsed: since.elapsed(),
                            outcome: Outcome::Failed,
                            error: Some(e),
                        },
                    ));
                }
            }
        }
    }
    if attempts.is_empty() {
        return (Err(best_error(&tried)), tried.into_iter().map(|(_, t)| t).collect(), JoinSet::new());
    }
    let mut tasks = JoinSet::new();
    // Set when one attempt wins: an attempt still waiting for its head start or
    // its stagger does not dial a core something already reached.
    let won = Arc::new(std::sync::atomic::AtomicBool::new(false));
    for (at, plan, addr, use_mesh) in attempts {
        let (pin, token, client) = (pin.to_owned(), token.to_owned(), client.to_owned());
        let won = won.clone();
        let mesh = mesh.clone();
        tasks.spawn(async move {
            if !plan.delay.is_zero() {
                tokio::time::sleep(plan.delay).await;
            }
            // A local socket, an ssh target, and a mesh target name themselves.
            let name = addr.map_or_else(|| plan.addr.clone(), |a| a.to_string());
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
                ssh: plan.ssh.as_ref(),
                use_mesh,
                mesh,
            };
            let r = try_one(&one).await;
            let mut link = match r {
                Ok(l) => l,
                Err(e) => {
                    let t = Tried {
                        transport: plan.transport,
                        addr: name,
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
                addr: name,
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
    let errors = || tried.iter().filter_map(|(_, t)| t.error.as_ref());
    // An ssh login that needs a person only ends the attempts when nothing else
    // could ever work: a host that also has a direct path must keep retrying it
    // (the network may just be down), so `NeedsLogin` ranks last.
    let fatal = errors().find(|e| !e.retryable() && e.kind != ErrorKind::NeedsLogin).cloned();
    fatal
        .or_else(|| errors().find(|e| e.kind != ErrorKind::NeedsLogin).cloned())
        .or_else(|| errors().next().cloned())
        .unwrap_or_else(|| Error::new(ErrorKind::Unreachable, "no address to dial"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder under the system temp dir, removed when the test ends.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("regina-client-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("a scratch folder");
            TempDir(dir)
        }

        fn join(&self, name: &str) -> std::path::PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn route(target: &str) -> SshRoute {
        SshRoute { target: target.into(), ..SshRoute::default() }
    }

    /// A framed hello reply, as a core sends it.
    fn framed_reply() -> String {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"framed\":true,\"generation\":{},\"core\":{{\"id\":\"x\",\"name\":\"fake\"}},\"version\":\"rgn 0.1.27\",\"features\":[]}}}}\n",
            regina_wire::GENERATION
        )
    }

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
            (
                0,
                Tried {
                    transport: Transport::Quic,
                    addr: "1.2.3.4:9".into(),
                    duration: Duration::from_secs(3),
                    elapsed: Duration::from_secs(3),
                    outcome: Outcome::Failed,
                    error: Some(Error::new(ErrorKind::Timeout, "QUIC handshake with 1.2.3.4:9 timed out")),
                },
            ),
            (
                1,
                Tried {
                    transport: Transport::TcpTls,
                    addr: "1.2.3.4:10".into(),
                    duration: Duration::from_millis(20),
                    elapsed: Duration::from_secs(3),
                    outcome: Outcome::Failed,
                    error: Some(Error::new(ErrorKind::CertMismatch, "the server's certificate does not match")),
                },
            ),
        ];
        assert_eq!(best_error(&tried).kind, ErrorKind::CertMismatch);
        let only_timeouts: Vec<_> =
            tried.iter().filter(|(at, _)| *at == 0).cloned().collect();
        assert_eq!(best_error(&only_timeouts).kind, ErrorKind::Timeout, "the first attempt's own reason");
        assert_eq!(best_error(&[]).kind, ErrorKind::Unreachable);
    }

    #[test]
    fn an_ssh_login_only_ends_the_attempts_when_nothing_else_could_work() {
        let failed = |transport, kind, text: &str| Tried {
            transport,
            addr: "x".into(),
            duration: Duration::ZERO,
            elapsed: Duration::ZERO,
            outcome: Outcome::Failed,
            error: Some(Error::new(kind, text)),
        };
        let quic = failed(Transport::Quic, ErrorKind::Timeout, "QUIC timed out");
        let ssh = failed(Transport::Ssh, ErrorKind::NeedsLogin, "log in once");
        // The direct path may only be down: its reason wins, so the host retries.
        let both = vec![(0, quic.clone()), (1, ssh.clone())];
        assert_eq!(best_error(&both).kind, ErrorKind::Timeout);
        assert!(best_error(&both).retryable());
        // A wrong pin is still final, whatever ssh said.
        let pin = failed(Transport::TcpTls, ErrorKind::CertMismatch, "wrong pin");
        assert_eq!(best_error(&[(0, ssh.clone()), (1, pin)]).kind, ErrorKind::CertMismatch);
        // ssh alone: the person must log in.
        assert_eq!(best_error(&[(0, ssh)]).kind, ErrorKind::NeedsLogin);
    }

    /// The remote line is the old core's own: the same words mean the same
    /// thing there, wherever the line was built.
    #[test]
    fn the_remote_line_is_the_old_cores_own_words() {
        assert_eq!(
            remote_line(None).unwrap(),
            "sh -c 'p=$(command -v regina-core) || p=$HOME/.local/bin/regina-core; [ -x \"$p\" ] || p=$(command -v rgn) || p=$HOME/.local/bin/rgn; [ -x \"$p\" ] || { echo \"regina-core is not installed here\" >&2; exit 127; }; exec \"$p\" connect'"
        );
        assert_eq!(
            remote_line(Some("work")).unwrap(),
            "sh -c 'p=$(command -v regina-core) || p=$HOME/.local/bin/regina-core; [ -x \"$p\" ] || p=$(command -v rgn) || p=$HOME/.local/bin/rgn; [ -x \"$p\" ] || { echo \"regina-core is not installed here\" >&2; exit 127; }; REGINA_SESSION=work exec \"$p\" connect'"
        );
        // No session and an empty one are the same thing.
        assert_eq!(remote_line(Some("")).unwrap(), remote_line(None).unwrap());
    }

    /// A session names one of the core's own folders: one word, no paths.
    #[test]
    fn a_session_name_that_could_leave_the_cores_folder_is_refused() {
        for bad in ["a/b", "..", ".", "../x", "a b", "", "a\0b"] {
            let r = SshRoute { session: Some(bad.into()), ..route("box") };
            assert!(remote_line(Some(bad)).is_err() || bad.is_empty(), "{bad:?}");
            if !bad.is_empty() {
                assert!(ssh_argv(&r).is_err(), "{bad:?}");
            }
        }
        for good in ["work", "t.1", "a_b-c", "9"] {
            assert!(session_ok(good), "{good}");
        }
    }

    /// A session goes into the line, right before `exec`, and nowhere else.
    #[test]
    fn a_session_goes_into_the_remote_line() {
        let r = SshRoute { target: "box".into(), session: Some("work".into()), ..SshRoute::default() };
        let (_, args) = ssh_argv(&r).unwrap();
        let line = args.last().unwrap();
        assert!(line.contains("; REGINA_SESSION=work exec \"$p\" connect'"), "{line}");
        assert!(!remote_line(None).unwrap().contains("REGINA_SESSION"));
    }

    /// An ssh target is one argument: never an option, never two words.
    #[test]
    fn an_ssh_target_goes_to_ssh_as_one_argument_behind_batch_mode() {
        let (program, args) = ssh_argv(&route("can@rohan")).unwrap();
        assert_eq!(program, "ssh");
        assert_eq!(
            args,
            vec![
                "-T".to_string(),
                "-o".into(),
                "BatchMode=yes".into(),
                "-o".into(),
                "ConnectTimeout=10".into(),
                "-o".into(),
                "ServerAliveInterval=15".into(),
                "-o".into(),
                "ServerAliveCountMax=4".into(),
                "can@rohan".into(),
                remote_line(None).unwrap(),
            ]
        );
        // The port form people write is the same one ssh takes.
        assert_eq!(ssh_argv(&route("ssh://u@h:2222")).unwrap().1[9], "ssh://u@h:2222");
        // Both of these would change what ssh runs.
        for bad in ["-oProxyCommand=sh", "box uptime", "", "box\nrm -rf /", "box\t"] {
            let e = ssh_argv(&route(bad)).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Incompatible, "{bad:?}");
            assert_eq!(e.message, "bad ssh target");
        }
    }

    /// A `via` machine is one local command line with the remote line as its
    /// last word: the target never goes through a shell's parser here.
    #[cfg(unix)]
    #[test]
    fn a_via_target_runs_the_line_through_its_own_command() {
        let r = SshRoute { target: "docker exec -i box".into(), via: true, session: None };
        let (program, args) = ssh_argv(&r).unwrap();
        assert_eq!(program, "sh");
        assert_eq!(
            args,
            vec!["-c".to_string(), "docker exec -i box \"$1\"".into(), "sh".into(), remote_line(None).unwrap()]
        );
        // A newline would make it two command lines.
        assert!(ssh_argv(&SshRoute { target: "a\nb".into(), via: true, ..SshRoute::default() }).is_err());
        assert!(ssh_argv(&SshRoute { target: "   ".into(), via: true, ..SshRoute::default() }).is_err());
    }

    /// Windows reads its own command lines: quotes group, `\"` escapes.
    #[test]
    fn a_windows_via_command_line_is_split_into_words() {
        assert_eq!(
            windows_words(r#"  "C:\Program Files\bridge.exe" -d "Ubuntu Test" -e sh -c"#).unwrap(),
            [r"C:\Program Files\bridge.exe", "-d", "Ubuntu Test", "-e", "sh", "-c"]
        );
        assert_eq!(
            windows_words(r#"bridge.exe "C:\folder" "a\"b" """#).unwrap(),
            ["bridge.exe", "C:\\folder", "a\"b", ""]
        );
        assert!(windows_words("").is_err());
        assert!(windows_words("bridge.exe\narg").is_err());
        assert!(windows_words(r#"" arg"#).is_err(), "an unterminated quote");
        assert!(windows_words(r#""" arg"#).is_err(), "an empty executable");
    }

    /// Only the last line of what ssh said is passed on, classified: a person
    /// must log in (not retried), the core is missing, or the host is far away.
    #[test]
    fn ssh_failures_are_classified_from_what_ssh_says() {
        let r = route("can@rohan");
        let e = ssh_failure(&r, Some(1), &format!("sh: regina-core: not found\n{NOT_HERE}\n"));
        assert_eq!(e.kind, ErrorKind::Rpc("core_missing".into()));
        assert_eq!(e.message, "regina-core is not installed on can@rohan");
        assert_eq!(
            ssh_failure(&r, Some(127), "").kind,
            ErrorKind::Rpc("core_missing".into()),
            "the exit code says it too"
        );

        let e = ssh_failure(&r, Some(255), "can@rohan: Permission denied (publickey).\n");
        assert_eq!(e.kind, ErrorKind::NeedsLogin);
        assert_eq!(e.message, "ssh to can@rohan needs you to log in once: run ssh can@rohan in a terminal");
        assert!(!e.retryable(), "the supervisor must stop, not hammer sshd");
        assert_eq!(
            ssh_failure(&r, Some(255), "Permission denied (publickey,keyboard-interactive).\n").kind,
            ErrorKind::NeedsLogin
        );
        assert_eq!(ssh_failure(&r, Some(255), "Permission denied (password).\n").kind, ErrorKind::NeedsLogin);
        assert_eq!(ssh_failure(&r, Some(255), "Too many authentication failures\n").kind, ErrorKind::NeedsLogin);

        let e = ssh_failure(&r, Some(255), "Host key verification failed.\n");
        assert_eq!(e.kind, ErrorKind::NeedsLogin);
        assert_eq!(e.message, "ssh does not trust can@rohan's host key yet: run ssh can@rohan in a terminal once");
        assert_eq!(
            ssh_failure(&r, Some(255), "@@@@@@@@\nREMOTE HOST IDENTIFICATION HAS CHANGED!\n@@@@@@@@\n").kind,
            ErrorKind::NeedsLogin
        );

        // A banner, then the reason: only the last line goes into the error.
        let e = ssh_failure(
            &r,
            Some(255),
            "Warning: Permanently added 'rohan' to the list of known hosts.\nssh: connect to host rohan port 22: Connection timed out\n",
        );
        assert_eq!(e.kind, ErrorKind::Unreachable);
        assert_eq!(e.message, "cannot reach can@rohan: ssh: connect to host rohan port 22: Connection timed out");
        assert!(!e.message.contains("Permanently added"));
        assert!(e.retryable());

        let e = ssh_failure(&r, None, "");
        assert_eq!(e.kind, ErrorKind::Unreachable);
        assert_eq!(e.message, "cannot reach can@rohan: the connection closed");
        // A long line is trimmed, and nothing else of it is kept.
        let e = ssh_failure(&r, None, &format!("{}\n", "x".repeat(500)));
        assert_eq!(e.message.chars().count(), "cannot reach can@rohan: ".chars().count() + 200);
        assert_eq!(
            ssh_failure(&r, None, "{\"error\":{\"data\":{\"kind\":\"unsupported_generation\"}}}").kind,
            ErrorKind::Incompatible
        );
    }

    /// A shell profile on the far end may print before the reply: the reply is
    /// the first line that is our JSON, and the frames behind it are kept.
    #[tokio::test]
    async fn a_login_banner_before_the_reply_is_skipped() {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(client);
        let (mut sr, mut sw) = tokio::io::split(server);
        let reply = framed_reply();
        let remote = tokio::spawn(async move {
            let mut hello = Vec::new();
            let mut chunk = [0u8; 1024];
            while !hello.contains(&b'\n') {
                let n = sr.read(&mut chunk).await.expect("the hello line");
                assert!(n > 0);
                hello.extend_from_slice(&chunk[..n]);
            }
            // A banner, a foreign JSON line, then the reply, all in one write
            // (they do arrive together), with a frame byte behind the reply.
            sw.write_all(format!("Welcome to box\n{{\"x\":1}}\n{reply}").as_bytes()).await.expect("the banner");
            sw.write_all(b"\x02\x00\x00").await.expect("a frame");
            sw.flush().await.expect("flushed");
            hello
        });
        let (params, _) = hello_params("test-client", Transport::Ssh, false);
        let (_, _, leftover, hello) = handshake(
            Transport::Ssh,
            "box",
            Box::new(cr),
            Box::new(cw),
            None,
            true,
            params,
            Duration::from_secs(5),
            |_| false,
        )
        .await
        .expect("the reply sits behind the banner");
        assert_eq!(hello["framed"], true);
        assert_eq!(hello["core"]["name"], "fake");
        assert_eq!(leftover, b"\x02\x00\x00".to_vec(), "frame bytes behind the reply are kept");
        let written = String::from_utf8_lossy(&remote.await.expect("the remote end")).into_owned();
        assert!(written.contains("\"method\":\"hello\""), "{written}");
    }

    /// A local socket and ssh carry no auth preamble: the login (or the
    /// socket's permissions) is the auth.
    #[tokio::test]
    async fn a_handshake_without_a_token_writes_no_auth_preamble() {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(client);
        let (mut sr, mut sw) = tokio::io::split(server);
        let reply = framed_reply();
        let remote = tokio::spawn(async move {
            let mut got = Vec::new();
            let mut chunk = [0u8; 1024];
            while !got.contains(&b'\n') {
                let n = sr.read(&mut chunk).await.expect("the hello line");
                assert!(n > 0);
                got.extend_from_slice(&chunk[..n]);
            }
            sw.write_all(reply.as_bytes()).await.expect("the reply");
            sw.flush().await.expect("flushed");
            got
        });
        let (params, _) = hello_params("test-client", Transport::TcpTls, false);
        handshake(
            Transport::Local,
            "/tmp/regina.sock",
            Box::new(cr),
            Box::new(cw),
            None,
            false,
            params,
            Duration::from_secs(5),
            |_| false,
        )
        .await
        .expect("the reply");
        let written = remote.await.expect("the remote end");
        assert!(!written.starts_with(regina_wire::auth::AUTH_MAGIC), "no preamble without a token");
        let written = String::from_utf8_lossy(&written).into_owned();
        assert!(written.contains("\"method\":\"hello\""), "{written}");
    }

    /// A core on this machine is dialled over its socket: no TLS, no preamble,
    /// and a socket nothing listens on is "no core is listening there".
    #[cfg(unix)]
    #[tokio::test]
    async fn a_local_socket_is_dialled_without_tls_or_a_preamble() {
        let dir = TempDir::new("local");
        let path = dir.join("core.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("a listener");
        let reply = framed_reply();
        let core = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("a client");
            let mut hello = Vec::new();
            let mut chunk = [0u8; 1024];
            while !hello.contains(&b'\n') {
                let n = sock.read(&mut chunk).await.expect("the hello line");
                if n == 0 {
                    break;
                }
                hello.extend_from_slice(&chunk[..n]);
            }
            assert!(hello.starts_with(b"{"), "the line starts with the hello request");
            sock.write_all(reply.as_bytes()).await.expect("the reply");
            sock.flush().await.expect("flushed");
            // Stay open until the link is dropped.
            let _ = sock.read(&mut chunk).await;
        });
        let path = path.to_str().expect("a UTF-8 scratch path");
        let link = dial_local(path, "test-client", Duration::from_secs(5)).await.expect("the local core answers");
        assert_eq!(link.transport, Transport::Local);
        assert_eq!(link.addr, path);
        assert_eq!(link.hello["framed"], true);
        assert!(link.guard.is_none(), "a socket needs nothing kept alive");
        drop(link);
        core.abort();

        // Nothing listening there: the core is not running.
        let gone = dir.join("gone.sock");
        let e = dial_local(gone.to_str().unwrap(), "test-client", Duration::from_secs(2))
            .await
            .err()
            .expect("no core there");
        assert_eq!(e.kind, ErrorKind::Unreachable);
        assert_eq!(e.message, format!("no core is listening at {}", gone.to_str().unwrap()));
        assert!(e.retryable(), "starting the core fixes it");
    }

    /// A stand-in for ssh: it ignores its arguments and acts as the far end.
    #[cfg(unix)]
    fn fake_core_script(dir: &TempDir) -> std::path::PathBuf {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-ssh");
        let reply = framed_reply().trim_end().to_string();
        let body = format!(
            "#!/bin/sh\n# a stand-in for ssh: the far end of the line\nread hello\nprintf 'Welcome to box\\n'\nprintf '%s\\n' '{reply}'\ncat\n"
        );
        let mut file = std::fs::File::create(&path).expect("the script");
        file.write_all(body.as_bytes()).expect("the script's body");
        drop(file);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("executable");
        path
    }

    /// A stand-in for ssh that fails the way sshd makes it fail.
    #[cfg(unix)]
    fn failing_script(dir: &TempDir, name: &str, stderr: &str, code: i32) -> std::path::PathBuf {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let body = format!("#!/bin/sh\nprintf '%s\\n' '{stderr}' >&2\nexit {code}\n");
        let mut file = std::fs::File::create(&path).expect("the script");
        file.write_all(body.as_bytes()).expect("the script's body");
        drop(file);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("executable");
        path
    }

    /// ssh runs the line; the child's stdio is the link, the banner in front of
    /// the reply is skipped, and the child rides with the link.
    #[cfg(unix)]
    #[tokio::test]
    async fn ssh_reaches_the_core_and_keeps_its_child_alive() {
        let dir = TempDir::new("ssh-ok");
        let script = fake_core_script(&dir);
        let route = route("can@rohan");
        let link = dial_ssh_with(&route, "test-client", Duration::from_secs(10), Some(script.to_str().unwrap()))
            .await
            .expect("the far end answers");
        assert_eq!(link.transport, Transport::Ssh);
        assert_eq!(link.addr, "can@rohan");
        assert_eq!(link.hello["framed"], true);
        assert_eq!(link.hello["core"]["name"], "fake");
        assert!(link.guard.is_some(), "the ssh child must outlive the link");
        assert!(link.leftover.is_empty(), "nothing but the banner came before the reply");
        drop(link);
    }

    /// A login only a person can give stops the supervisor instead of
    /// retrying (each retry burns sshd's MaxAuthTries).
    #[cfg(unix)]
    #[tokio::test]
    async fn an_ssh_login_a_person_must_give_is_not_retried() {
        let dir = TempDir::new("ssh-denied");
        let script = failing_script(&dir, "denied", "can@rohan: Permission denied (publickey).", 255);
        let e =
            dial_ssh_with(&route("can@rohan"), "test-client", Duration::from_secs(10), Some(script.to_str().unwrap()))
                .await
                .err()
                .expect("ssh refuses");
        assert_eq!(e.kind, ErrorKind::NeedsLogin);
        assert_eq!(e.message, "ssh to can@rohan needs you to log in once: run ssh can@rohan in a terminal");
        assert!(!e.retryable());
    }

    /// No core there: the remote line says so itself, and the error says that.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_ssh_host_without_a_core_says_so() {
        let dir = TempDir::new("ssh-missing");
        let script = failing_script(&dir, "missing", NOT_HERE, 127);
        let e =
            dial_ssh_with(&route("can@rohan"), "test-client", Duration::from_secs(10), Some(script.to_str().unwrap()))
                .await
                .err()
                .expect("nothing to connect to");
        assert_eq!(e.kind, ErrorKind::Rpc("core_missing".into()));
        assert_eq!(e.message, "regina-core is not installed on can@rohan");
    }

    // --- Embedded mesh routing tests ---------------------------------------

    fn test_tls_server() -> (String, rustls::ServerConfig) {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
        let cert = rcgen::CertificateParams::new(vec![regina_wire::SERVER_NAME.into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let pin = regina_wire::pin::cert_sha256_hex(cert.der());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
                    key.serialize_der(),
                )),
            )
            .unwrap();
        tls.alpn_protocols = vec![regina_wire::ALPN.to_vec()];
        (pin, tls)
    }

    async fn read_auth_and_hello(r: &mut (impl tokio::io::AsyncRead + Unpin)) -> (String, Vec<u8>) {
        let mut head = [0u8; 16];
        r.read_exact(&mut head).await.expect("auth header");
        assert_eq!(&head[..12], regina_wire::auth::AUTH_MAGIC);
        let len = u32::from_le_bytes(head[12..16].try_into().unwrap()) as usize;
        let mut tok = vec![0u8; len];
        r.read_exact(&mut tok).await.expect("auth token");
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        while b[0] != b'\n' {
            r.read_exact(&mut b).await.expect("hello byte");
            line.push(b[0]);
        }
        (String::from_utf8(tok).unwrap(), line)
    }

    struct MockMesh {
        active: bool,
        suffix: Option<String>,
        udp_target: Option<SocketAddr>,
        tcp_target: Option<SocketAddr>,
        udp_calls: std::sync::Mutex<Vec<String>>,
        tcp_calls: std::sync::Mutex<Vec<String>>,
        open_relays: Arc<std::sync::atomic::AtomicUsize>,
        dropped_relays: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl MockMesh {
        fn new(active: bool, suffix: Option<&str>, udp_target: Option<SocketAddr>, tcp_target: Option<SocketAddr>) -> Arc<Self> {
            Arc::new(Self {
                active,
                suffix: suffix.map(str::to_string),
                udp_target,
                tcp_target,
                udp_calls: std::sync::Mutex::new(Vec::new()),
                tcp_calls: std::sync::Mutex::new(Vec::new()),
                open_relays: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                dropped_relays: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            })
        }

        fn make_relay(&self, local_addr: SocketAddr) -> MeshRelay {
            self.open_relays.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let open = Arc::clone(&self.open_relays);
            let dropped = Arc::clone(&self.dropped_relays);
            MeshRelay::with_drop(local_addr, move || {
                open.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                dropped.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })
        }
    }

    impl MeshDialer for MockMesh {
        fn is_active(&self) -> bool {
            self.active
        }

        fn tailnet_suffix(&self) -> Option<String> {
            self.suffix.clone()
        }

        fn open_udp_relay(&self, remote_addr: &str, _timeout: Duration) -> Result<MeshRelay, String> {
            self.udp_calls.lock().unwrap().push(remote_addr.to_string());
            let addr = self.udp_target.ok_or_else(|| "no mock udp target".to_string())?;
            Ok(self.make_relay(addr))
        }

        fn open_tcp_relay(&self, remote_addr: &str, _timeout: Duration) -> Result<MeshRelay, String> {
            self.tcp_calls.lock().unwrap().push(remote_addr.to_string());
            let addr = self.tcp_target.ok_or_else(|| "no mock tcp target".to_string())?;
            Ok(self.make_relay(addr))
        }
    }

    #[tokio::test]
    async fn dial_quic_routes_via_mesh_relay_and_drops_guard_on_close() {
        let (pin, tls) = test_tls_server();
        let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
        let mut server_cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
        server_cfg.transport_config(regina_wire::quic::transport_config());
        let endpoint = quinn::Endpoint::server(server_cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
        let server_addr = endpoint.local_addr().unwrap();

        let token = "mesh-quic-token-0123456789abcdef";
        let reply = framed_reply();
        let server = tokio::spawn(async move {
            let incoming = endpoint.accept().await.expect("incoming quic");
            let conn = incoming.await.expect("quic handshake");
            let (mut send, mut recv) = conn.accept_bi().await.expect("bi stream");
            let (got_tok, _) = read_auth_and_hello(&mut recv).await;
            assert_eq!(got_tok, token);
            send.write_all(reply.as_bytes()).await.unwrap();
            send.flush().await.unwrap();
            // Keep stream open until client drops.
            let mut buf = [0u8; 16];
            let _ = recv.read(&mut buf).await;
        });

        let mesh = MockMesh::new(true, Some("tail.internal"), Some(server_addr), None);
        let plans = vec![Plan {
            delay: Duration::ZERO,
            transport: Transport::Quic,
            addr: "100.64.0.7:4433".into(),
            timeout: Duration::from_secs(5),
            ssh: None,
        }];
        let (res, _, mut strays) = race(
            plans,
            &pin,
            token,
            "test-client",
            true,
            Duration::from_secs(2),
            Instant::now(),
            Some(mesh.clone()),
        )
        .await;
        strays.abort_all();

        let link = res.expect("QUIC via mesh relay should connect");
        assert_eq!(link.transport, Transport::Quic);
        assert_eq!(link.addr, "100.64.0.7:4433");
        assert_eq!(link.hello["framed"], true);
        assert_eq!(*mesh.udp_calls.lock().unwrap(), vec!["100.64.0.7:4433".to_string()]);
        assert_eq!(mesh.open_relays.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(mesh.dropped_relays.load(std::sync::atomic::Ordering::SeqCst), 0);

        drop(link);
        assert_eq!(mesh.open_relays.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(mesh.dropped_relays.load(std::sync::atomic::Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn dial_tcp_routes_via_mesh_relay_and_falls_back_on_os_dns_failure() {
        let (pin, tls) = test_tls_server();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_addr = listener.local_addr().unwrap();

        let token = "mesh-tcp-token-0123456789abcdef";
        let reply = framed_reply();
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(sock).await.unwrap();
            let (got_tok, _) = read_auth_and_hello(&mut stream).await;
            assert_eq!(got_tok, token);
            stream.write_all(reply.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            let mut buf = [0u8; 16];
            let _ = stream.read(&mut buf).await;
        });

        // Custom Headscale MagicDNS domain not in tailnet_suffix: OS DNS fails
        // and race() automatically falls back to the active mesh dialer!
        let mesh = MockMesh::new(true, None, None, Some(server_addr));
        let plans = vec![Plan {
            delay: Duration::ZERO,
            transport: Transport::TcpTls,
            addr: "devbox.nonexistent.headscale.invalid:4433".into(),
            timeout: Duration::from_secs(5),
            ssh: None,
        }];
        let (res, _, mut strays) = race(
            plans,
            &pin,
            token,
            "test-client",
            false,
            Duration::from_secs(2),
            Instant::now(),
            Some(mesh.clone()),
        )
        .await;
        strays.abort_all();

        let link = res.expect("TCP via mesh fallback should connect");
        assert_eq!(link.transport, Transport::TcpTls);
        assert_eq!(link.addr, "devbox.nonexistent.headscale.invalid:4433");
        assert_eq!(
            *mesh.tcp_calls.lock().unwrap(),
            vec!["devbox.nonexistent.headscale.invalid:4433".to_string()]
        );
        assert_eq!(mesh.open_relays.load(std::sync::atomic::Ordering::SeqCst), 1);

        drop(link);
        assert_eq!(mesh.open_relays.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(mesh.dropped_relays.load(std::sync::atomic::Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn inactive_mesh_bypasses_relay_and_dials_os_directly() {
        let (pin, tls) = test_tls_server();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_addr = listener.local_addr().unwrap();

        let token = "direct-tcp-token-0123456789abcdef";
        let reply = framed_reply();
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(sock).await.unwrap();
            let (got_tok, _) = read_auth_and_hello(&mut stream).await;
            assert_eq!(got_tok, token);
            stream.write_all(reply.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            let mut buf = [0u8; 16];
            let _ = stream.read(&mut buf).await;
        });

        let mesh = MockMesh::new(false, Some("tail.internal"), Some(server_addr), Some(server_addr));
        let plans = vec![Plan {
            delay: Duration::ZERO,
            transport: Transport::TcpTls,
            addr: server_addr.to_string(),
            timeout: Duration::from_secs(5),
            ssh: None,
        }];
        let (res, _, mut strays) = race(
            plans,
            &pin,
            token,
            "test-client",
            false,
            Duration::from_secs(2),
            Instant::now(),
            Some(mesh.clone()),
        )
        .await;
        strays.abort_all();

        let link = res.expect("direct OS dial should succeed when mesh is inactive");
        assert!(link.guard.is_none(), "no mesh relay guard for direct OS dial");
        assert!(mesh.tcp_calls.lock().unwrap().is_empty());
        assert!(mesh.udp_calls.lock().unwrap().is_empty());
        drop(link);
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ssh_tailnet_target_routes_via_mesh_with_host_key_alias_and_drops_relay() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("ssh-mesh");
        let args_log = dir.join("args.txt");
        let script = dir.join("fake-ssh-mesh");
        let reply = framed_reply().trim_end().to_string();
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nread hello\nprintf '%s\\n' '{reply}'\ncat\n",
            args_log.display()
        );
        let mut f = std::fs::File::create(&script).unwrap();
        f.write_all(body.as_bytes()).unwrap();
        drop(f);
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let relay_addr: SocketAddr = "127.0.0.1:41234".parse().unwrap();
        let mesh = MockMesh::new(true, None, None, Some(relay_addr));
        let link = dial_ssh_with_mesh(
            &route("alice@100.64.0.5"),
            "test-client",
            Duration::from_secs(10),
            Some(script.to_str().unwrap()),
            Some(mesh.clone()),
        )
        .await
        .expect("ssh via mesh relay should connect");

        assert_eq!(link.transport, Transport::Ssh);
        assert_eq!(link.addr, "alice@100.64.0.5");
        assert_eq!(*mesh.tcp_calls.lock().unwrap(), vec!["100.64.0.5:22".to_string()]);
        assert_eq!(mesh.open_relays.load(std::sync::atomic::Ordering::SeqCst), 1);

        let passed = std::fs::read_to_string(&args_log).unwrap();
        let lines: Vec<&str> = passed.lines().collect();
        assert!(lines.contains(&"HostKeyAlias=100.64.0.5"), "missing HostKeyAlias: {lines:?}");
        assert!(lines.contains(&"-p"), "missing -p: {lines:?}");
        assert!(lines.contains(&"41234"), "missing relay port: {lines:?}");
        assert!(lines.contains(&"alice@127.0.0.1"), "missing loopback dest: {lines:?}");

        drop(link);
        assert_eq!(mesh.open_relays.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(mesh.dropped_relays.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
