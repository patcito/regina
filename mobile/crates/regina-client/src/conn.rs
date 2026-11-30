//! Dialing one direct connection: QUIC or pinned TLS over TCP, the auth
//! preamble, the `hello` exchange, and what each failure means.

use crate::types::{Error, ErrorKind, Transport};
use regina_wire::hello;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(crate) const QUIC_KEEP_ALIVE: Duration = Duration::from_secs(3);
pub(crate) const QUIC_IDLE: Duration = Duration::from_secs(12);

pub(crate) type Reader = Box<dyn AsyncRead + Unpin + Send>;
pub(crate) type Writer = Box<dyn AsyncWrite + Unpin + Send>;

/// A connection past `hello`, switched to framed mode.
pub(crate) struct Link {
    pub transport: Transport,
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

async fn resolve(addr: &str) -> Result<SocketAddr, Error> {
    let mut found = tokio::net::lookup_host(addr)
        .await
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("cannot resolve {addr}: {e}")))?;
    found.next().ok_or_else(|| Error::new(ErrorKind::Unreachable, format!("{addr} resolved to no address")))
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
        _ => format!("{} handshake with {addr} failed: {text}", name(transport)),
    };
    Error::new(kind, what)
}

pub(crate) fn name(transport: Transport) -> &'static str {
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

/// Auth preamble, hello request, hello reply.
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
    let lost = |e: std::io::Error| Error::new(ErrorKind::Unreachable, format!("{} to {addr}: {e}", name(transport)));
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

pub(crate) struct Dial<'a> {
    pub addr: &'a str,
    pub pin: &'a str,
    pub token: &'a str,
    pub client: &'a str,
    pub datagrams: bool,
    pub timeout: Duration,
}

pub(crate) async fn dial(transport: Transport, d: &Dial<'_>) -> Result<Link, Error> {
    match transport {
        Transport::Quic => dial_quic(d).await,
        Transport::TcpTls => dial_tcp(d).await,
    }
}

async fn dial_quic(d: &Dial<'_>) -> Result<Link, Error> {
    let remote = resolve(d.addr).await?;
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
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("QUIC connect to {}: {e}", d.addr)))?;
    let connection = match tokio::time::timeout(d.timeout, connecting).await {
        Err(_) => return Err(Error::new(ErrorKind::Unreachable, format!("QUIC handshake with {} timed out", d.addr))),
        Ok(Err(e)) => return Err(handshake_error(Transport::Quic, d.addr, e)),
        Ok(Ok(c)) => c,
    };
    let (send, recv) = connection
        .open_bi()
        .await
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("QUIC stream to {}: {e}", d.addr)))?;
    let (params, offered) = hello_params(d.client, Transport::Quic, d.datagrams);
    let conn = connection.clone();
    // The core closes the whole connection with code 1 "unauthorized" when the
    // token is wrong; reading the hello then fails with that close.
    let refused = move |_: &std::io::Error| matches!(conn.close_reason(), Some(quinn::ConnectionError::ApplicationClosed(ref c)) if &c.reason[..] == b"unauthorized");
    let (reader, writer, leftover, hello) =
        handshake(Transport::Quic, d.addr, Box::new(recv), Box::new(send), d.token, params, d.timeout, refused).await?;
    let mixed = hello::mixed_confirmed(offered, &hello);
    Ok(Link {
        transport: Transport::Quic,
        reader,
        writer,
        leftover,
        hello,
        quic: Some(connection),
        _endpoint: Some(endpoint),
        mixed,
    })
}

async fn dial_tcp(d: &Dial<'_>) -> Result<Link, Error> {
    let remote = resolve(d.addr).await?;
    let tls = regina_wire::pin::tls_client_config(d.pin)
        .map_err(|e| Error::new(ErrorKind::CertMismatch, format!("bad certificate pin: {e}")))?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
    let tcp = match tokio::time::timeout(d.timeout, tokio::net::TcpStream::connect(remote)).await {
        Err(_) => return Err(Error::new(ErrorKind::Unreachable, format!("TCP connect to {} timed out", d.addr))),
        Ok(Err(e)) => return Err(Error::new(ErrorKind::Unreachable, format!("TCP connect to {}: {e}", d.addr))),
        Ok(Ok(tcp)) => tcp,
    };
    let _ = tcp.set_nodelay(true);
    let name = rustls::pki_types::ServerName::try_from(regina_wire::SERVER_NAME).expect("a valid server name");
    let stream = match tokio::time::timeout(d.timeout, connector.connect(name, tcp)).await {
        Err(_) => return Err(Error::new(ErrorKind::Unreachable, format!("TLS handshake with {} timed out", d.addr))),
        Ok(Err(e)) => return Err(handshake_error(Transport::TcpTls, d.addr, e)),
        Ok(Ok(s)) => s,
    };
    if stream.get_ref().1.alpn_protocol() != Some(regina_wire::ALPN) {
        return Err(Error::new(ErrorKind::Incompatible, format!("{} does not speak regina/1", d.addr)));
    }
    let (read, write) = tokio::io::split(stream);
    let (params, _) = hello_params(d.client, Transport::TcpTls, false);
    // A wrong token: the core shuts the TLS stream down before any reply.
    let refused = |e: &std::io::Error| e.kind() == std::io::ErrorKind::UnexpectedEof;
    let (reader, writer, leftover, hello) =
        handshake(Transport::TcpTls, d.addr, Box::new(read), Box::new(write), d.token, params, d.timeout, refused)
            .await?;
    Ok(Link {
        transport: Transport::TcpTls,
        reader,
        writer,
        leftover,
        hello,
        quic: None,
        _endpoint: None,
        mixed: false,
    })
}
