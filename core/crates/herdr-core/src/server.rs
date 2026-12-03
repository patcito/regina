//! The core daemon: one per session, guarded by a lock, serving a local socket
//! (a named pipe on Windows).

use crate::api::{self, CoreInfo};
use crate::paths::Paths;
use crate::platform::{self, AsyncListener};
use crate::rpc::{self, RpcError};
use crate::runtime::Core;
use crate::wire::{self, Conn};
use serde_json::Value;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use wire::LazyBuf;

tokio::task_local! {
    pub(crate) static SEND_CANCELLED: Arc<std::sync::atomic::AtomicBool>;
    /// A plain-mode call from a direct network client: how it came and from where.
    pub(crate) static ARRIVED: (String, String);
    /// A direct connection's plain-mode call: where it comes from, since the
    /// call itself runs without the connection.
    pub(crate) static PLAIN_PEER: std::net::SocketAddr;
}

pub(crate) fn check_cancelled() -> Result<(), RpcError> {
    if SEND_CANCELLED.try_with(|c| c.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(false) {
        Err(RpcError::new("cancelled", "send cancelled before typing", "send again if still needed"))
    } else {
        Ok(())
    }
}

pub(crate) async fn send_cancelled() -> RpcError {
    if SEND_CANCELLED.try_with(|_| ()).is_err() {
        return std::future::pending().await;
    }
    loop {
        if let Err(err) = check_cancelled() {
            return err;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// Holds no read buffer while its connection is quiet.
type Reader = LazyBuf<platform::AsyncRead>;
type Writer = platform::AsyncWrite;

pub fn serve() -> io::Result<()> {
    platform::raise_nofile_limit();
    let paths = Paths::from_env().map_err(|e| io::Error::other(e.message))?;
    paths.create_dirs()?;
    let mut lock =
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(paths.state.join("core.lock"))?;
    // Someone else holds the lock: they serve (or are handing over to whoever
    // starts the next core). Waiting here would start an unwanted core after a stop.
    if !platform::try_lock(&lock) {
        return Ok(());
    }
    // A core of another state on this socket (another HOME or XDG_STATE_HOME):
    // adopting would take its holders and end their programs.
    if crate::client::connect_existing(&paths).is_some() {
        return Err(io::Error::other(format!("another core already listens at {}", paths.socket.display())));
    }
    // Where we listen, for clients whose env points elsewhere.
    lock.set_len(0)?;
    io::Write::write_all(&mut lock, paths.socket.as_os_str().as_encoded_bytes())?;
    // The winning serve is still single-threaded, including when launched by an old holder.
    let _ = platform::login_session();
    unsafe { crate::restart::restore(&paths) };
    let info = load_identity(&paths.state, platform::machine_id())?;
    let socket = paths.socket.clone();
    let _shutdown_watch = platform::monitor_host_shutdown();
    // Adopt the holder's terminals before anyone can talk to us.
    let core = Core::start(paths, info)?;
    let bound = AsyncListener::bind(&socket)?;

    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let mut listener = AsyncListener::serve(bound)?;
        platform::start_logout_linger();
        crate::restart::discard(&core.paths);
        let kept = core.clone();
        tokio::spawn(async move {
            kept.clone().recover_kept(true).await;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                kept.clone().recover_kept(false).await;
            }
        });
        if let Some(jobs) = core.jobs_rx.lock().unwrap_or_else(|p| p.into_inner()).take() {
            tokio::spawn(core.clone().run_jobs(jobs));
        }
        crate::remote::start_all(&core);
        bind_remote_listeners(&core, &core.settings()).await;
        tokio::spawn(core.clone().watch_foreground());
        tokio::spawn(core.clone().watch_ports());
        tokio::spawn(core.clone().save_when_due());
        tokio::spawn(core.clone().expire_image_answers());
        tokio::spawn(crate::files::sweep_copies(core.clone()));
        tokio::spawn(core.clone().park_when_idle());
        let term = platform::termination();
        tokio::pin!(term);
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (read, write) = accepted?;
                    tokio::spawn(connection(core.clone(), read, write));
                }
                _ = core.stop.notified() => break,
                // Keep programs/screens, but only an explicit restart preserves environment.
                _ = &mut term => {
                    crate::restart::on_sigterm(&core);
                    break;
                }
            }
        }
        platform::remove_endpoint(&socket);
        finish(&core).await
    })
}

async fn bind_remote_listeners(core: &Arc<Core>, settings: &crate::config::Config) {
    let auth_token = if settings.quic_listen.is_some() || settings.tcp_listen.is_some() {
        // Whoever may change config.toml could give itself a key.
        let clients = match crate::platform::writable_by_others(&core.paths.config) {
            Some(why) if !settings.quic_clients.is_empty() => {
                let _ = writeln!(io::stderr(), "core: ignoring quic_clients: config.toml {why}");
                &[][..]
            }
            _ => &settings.quic_clients[..],
        };
        match crate::quic::cert::Auth::new(settings.quic_auth_token.as_deref(), clients) {
            Ok((auth, warnings)) => {
                for warning in warnings {
                    let _ = writeln!(io::stderr(), "core: {warning}");
                }
                Some(Arc::new(auth))
            }
            Err(e) => {
                let _ = writeln!(io::stderr(), "core: refusing to bind remote listeners: {e}");
                None
            }
        }
    } else {
        None
    };

    if let Some(listen) = &settings.quic_listen {
        if let Some(token) = &auth_token {
            match listen.parse::<std::net::SocketAddr>() {
                Ok(addr) => match crate::quic::server::QuicServer::bind(addr, &core.paths.state, token.clone()) {
                    Ok(server) => {
                        let advertised = server.local_addr().to_string();
                        let sha = server.cert_sha256().to_string();
                        *core.quic_info.lock().unwrap_or_else(|p| p.into_inner()) = Some((advertised, sha));
                        *core.quic_endpoint.lock().unwrap_or_else(|p| p.into_inner()) = Some(server.endpoint().clone());
                        tokio::spawn(server.run(core.clone()));
                    }
                    Err(e) => {
                        let _ = writeln!(io::stderr(), "core: cannot bind quic_listen {listen:?}: {e}");
                    }
                },
                Err(e) => {
                    let _ = writeln!(io::stderr(), "core: invalid quic_listen {listen:?}: {e}");
                }
            }
        } else {
            let _ = writeln!(
                io::stderr(),
                "core: refusing to bind quic_listen {listen:?}: quic_auth_token (at least 16 chars) or quic_clients must be configured"
            );
        }
    }

    if let Some(listen) = &settings.tcp_listen {
        if let Some(token) = &auth_token {
            match listen.parse::<std::net::SocketAddr>() {
                Ok(addr) => match crate::quic::tcp::TcpTlsServer::bind(addr, &core.paths.state, token.clone()).await {
                    Ok(server) => {
                        tokio::spawn(server.run(core.clone()));
                    }
                    Err(e) => {
                        let _ = writeln!(io::stderr(), "core: cannot bind tcp_listen {listen:?}: {e}");
                    }
                },
                Err(e) => {
                    let _ = writeln!(io::stderr(), "core: invalid tcp_listen {listen:?}: {e}");
                }
            }
        } else {
            let _ = writeln!(
                io::stderr(),
                "core: refusing to bind tcp_listen {listen:?}: quic_auth_token (at least 16 chars) or quic_clients must be configured"
            );
        }
    }
}

/// Finish queued registry work before the runtime cancels its tasks (which still own Core).
pub(crate) async fn finish(core: &Core) -> io::Result<()> {
    // Tell QUIC clients the core is going, so they reconnect now instead of
    // after the idle timeout (a new process cannot answer the old connections).
    let endpoint = core.quic_endpoint.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(endpoint) = endpoint {
        endpoint.close(0u32.into(), b"core stopping");
        let _ = tokio::time::timeout(std::time::Duration::from_millis(300), endpoint.wait_idle()).await;
    }
    if core.restart.load(std::sync::atomic::Ordering::SeqCst) {
        core.handover().await?;
    }
    if let Err(e) = core.flush_saved().await {
        let _ = writeln!(io::stderr(), "core: final registry flush failed: {}", e.message);
    }
    Ok(())
}

/// core.json: the identity, and the system's machine id it was made on.
#[derive(serde::Serialize, serde::Deserialize)]
struct Identity {
    #[serde(flatten)]
    info: CoreInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine_id: Option<String>,
}

/// What a copy of another machine's disk must not bring along: that
/// machine's terminals, screens, files, execs and the cores that dialed it.
/// Kept: the machines it reaches and the clients' docs (settings, not life).
const CLONE_FORGETS: &[&str] = &["terminals.json", "peers.json", "screens", "files", "execs"];

/// Permanent core identity: created on first start, kept until state is
/// wiped, or until the disk turns up under another machine id (a snapshot,
/// an image): then this is a new machine, with a new id and none of the
/// old one's life. A hostname change is no clone: people rename machines.
/// A file from before machine ids adopts the current one; with none
/// readable, the id stays.
fn load_identity(state: &Path, machine_id: Option<String>) -> io::Result<CoreInfo> {
    let path = state.join("core.json");
    let saved: Option<Identity> = crate::paths::read_state(&path)?;
    let info = match saved {
        Some(saved) if saved.machine_id.is_some() && machine_id.is_some() && saved.machine_id != machine_id => {
            let _ = writeln!(
                io::stderr(),
                "core: this disk came from another machine: a new identity, its terminals forgotten"
            );
            // All gone before the new identity is written, or the next start tries again.
            for name in CLONE_FORGETS {
                let p = state.join(name);
                let gone = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
                if let Err(e) = gone.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
                    return Err(io::Error::new(e.kind(), format!("forgetting the copied {name}: {e}")));
                }
            }
            CoreInfo { id: platform::random_hex(), name: hostname() }
        }
        Some(saved) if saved.machine_id == machine_id || machine_id.is_none() => return Ok(saved.info),
        Some(saved) => saved.info,
        None => CoreInfo { id: platform::random_hex(), name: hostname() },
    };
    let identity = Identity { info, machine_id };
    crate::paths::write_atomic(&path, &serde_json::to_vec_pretty(&identity).map_err(io::Error::other)?)?;
    Ok(identity.info)
}

fn hostname() -> String {
    let name = platform::hostname();
    crate::addr::clean_name(name.split('.').next().unwrap_or_default())
}

/// A connection starts in plain mode (one JSON-RPC message per line);
/// a successful `hello` with `framed: true` switches it to frames.
async fn connection(core: Arc<Core>, read: platform::AsyncRead, mut write: Writer) -> io::Result<()> {
    let mut read = LazyBuf::new(read);
    let mut line = String::new();
    let plain = std::sync::Mutex::new(None);
    let mut ahead = Vec::new(); // what came while an exec ran
    let mut hello = Value::Null; // what the caller said it is, for `server.clients`
    loop {
        line.clear();
        match ahead.iter().position(|b| *b == b'\n') {
            Some(at) => line = String::from_utf8_lossy(&ahead.drain(..=at).collect::<Vec<u8>>()).into_owned(),
            None => {
                if read.read_line(&mut line).await? == 0 && ahead.is_empty() {
                    return Ok(());
                }
                line.insert_str(0, &String::from_utf8_lossy(&std::mem::take(&mut ahead)));
            }
        }
        if line.trim().is_empty() {
            continue;
        }
        let handling = handle(&core, None, Some(&plain), line.as_bytes());
        // An exec ends when its caller goes away.
        let request = serde_json::from_str::<Value>(&line).unwrap_or_default();
        let method = request["method"].as_str().map(String::from);
        if method.as_deref() == Some("hello") {
            hello = request["params"].clone();
        }
        let handled = match method.as_deref() {
            Some("machine.exec") => tokio::select! {
                handled = handling => handled,
                () = closed(&mut read, &mut ahead) => return Ok(()),
            },
            // A put ends only once its reply can't arrive: a caller done
            // sending (`printf … | rgn connect`) still waits for its path.
            Some("terminal.put") => tokio::select! {
                handled = handling => handled,
                () = async {
                    closed(&mut read, &mut ahead).await;
                    platform::reply_closed(read.get_ref()).await;
                } => return Ok(()),
            },
            Some("terminal.send") => {
                let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let handling = SEND_CANCELLED.scope(cancelled.clone(), handling);
                tokio::pin!(handling);
                tokio::select! {
                    handled = &mut handling => handled,
                    () = async {
                        closed(&mut read, &mut ahead).await;
                        platform::reply_closed(read.get_ref()).await;
                    } => {
                        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                        handling.await;
                        return Ok(());
                    }
                }
            }
            _ => handling.await,
        };
        let wrote = match &handled.reply {
            Some(reply) => write.write_all(format!("{reply}\n").as_bytes()).await,
            None => Ok(()),
        };
        // Even if the caller is gone: `rgn server stop` typed in one of our
        // terminals ends its own caller before the reply.
        handled.after(&core);
        wrote?;
        let sub = plain.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(sub) = sub {
            let token = Arc::new(());
            let key = Arc::as_ptr(&token) as usize;
            core.client_joined(key, &hello, "local", true);
            let result = plain_events(&core, sub, read, write).await;
            core.client_left(key);
            return result;
        }
        if handled.framed {
            break;
        }
    }
    let conn = Arc::new(Conn::default());
    let mut writer = tokio::spawn(write_frames(core.clone(), conn.clone(), write));
    let pinger = tokio::spawn(rtt_ping_loop(core.clone(), conn.clone()));
    // Another core dialing in says who it is in its hello.
    let hello: Value = serde_json::from_str(&line).unwrap_or_default();
    crate::remote::peer_joined(&core, &conn, &hello["params"]);
    core.client_joined(crate::remote::conn_key(&conn), &hello["params"], "local", false);
    // It ends when it closes, can't be written to, or stopped reading so long
    // that its replies passed `MAX_CONTROL`.
    let result = tokio::select! {
        result = read_frames(&core, &conn, &mut read) => result,
        _ = &mut writer => Ok(()),
        () = conn.end.notified() => Ok(()),
        () = conn.overflowed.notified() => {
            let _ = writeln!(io::stderr(), "core: a client stopped reading its replies: disconnected");
            Ok(())
        }
    };
    conn.gone.store(true, std::sync::atomic::Ordering::SeqCst);
    pinger.abort();
    crate::forward::conn_gone(&conn);
    core.detach(&conn, None);
    crate::remote::conn_gone(&core, &conn);
    crate::remote::peer_left(&core, &conn);
    core.client_left(crate::remote::conn_key(&conn));
    let key = crate::remote::conn_key(&conn);
    crate::api::forget_puts(&mut core.lock(), |t| t.conn == key);
    writer.abort();
    result
}

/// Returns once a plain connection is closed; what it sends meanwhile is
/// kept in `ahead` (up to a frame's worth, then it stops looking).
async fn closed(read: &mut Reader, ahead: &mut Vec<u8>) {
    while ahead.len() <= wire::MAX_PAYLOAD {
        let n = match read.fill_buf().await {
            Ok([]) | Err(_) => return,
            Ok(bytes) => {
                ahead.extend_from_slice(bytes);
                bytes.len()
            }
        };
        read.consume(n);
    }
    std::future::pending().await
}

pub fn heartbeat_every() -> std::time::Duration {
    let ms = std::env::var("HC_HEARTBEAT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(15_000);
    std::time::Duration::from_millis(ms)
}

pub(crate) fn ping_every() -> std::time::Duration {
    let ms = std::env::var("HC_PING_INTERVAL_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2_000);
    std::time::Duration::from_millis(ms.max(10))
}

/// Sends periodic control-channel `PING` probes on non-QUIC framed transports
/// (TCP-TLS, SSH/local) so `LinkHealth.degraded` and 250ms background terminal
/// pacing engage whenever RTT >= 150ms.
async fn rtt_ping_loop(core: Arc<Core>, conn: Arc<Conn>) {
    let mut tick = tokio::time::interval(ping_every());
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Wait one full interval before the first probe so immediate post-hello RPCs
    // and short-lived framed requests never observe an unsolicited PING first.
    tick.tick().await;
    loop {
        tick.tick().await;
        if conn.gone.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let (nonce, overdue) = conn.next_ping(std::time::Instant::now());
        if let Some(health) = overdue {
            core.set_conn_link_health(&conn, health);
        }
        conn.with(|out| out.control(wire::encode(0, wire::PING, &wire::encode_ping(nonce))));
    }
}

/// A plain connection after `events.subscribe`: notifications only, until it closes.
async fn plain_events(core: &Arc<Core>, mut sub: api::PlainSub, mut read: Reader, mut write: Writer) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    let stuck = std::time::Duration::from_secs(30);
    let mut tick = tokio::time::interval(heartbeat_every());
    tick.tick().await;
    let mut ignored = String::new();
    loop {
        let line = tokio::select! {
            line = sub.rx.recv() => match line {
                Some(line) => line,
                None => return Ok(()),
            },
            _ = tick.tick() => crate::events::heartbeat_line(core.lock().events.seq),
            n = read.read_line(&mut ignored) => {
                ignored.clear();
                if n? == 0 { return Ok(()) }
                continue;
            }
        };
        let mut lines = vec![line];
        if sub.behind.swap(false, Ordering::SeqCst) {
            while sub.rx.try_recv().is_ok() {}
            lines = vec![core.missed_line(&sub.filter)];
        }
        for line in lines {
            // A client that stops reading for this long is dropped.
            match tokio::time::timeout(stuck, write.write_all(line.as_bytes())).await {
                Ok(result) => result?,
                Err(_) => return Ok(()),
            }
        }
    }
}

/// Heartbeats on a framed event channel until it is gone.
pub fn heartbeat(core: Arc<Core>, conn: Arc<Conn>, channel: u32) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(heartbeat_every()).await;
            let st = core.lock();
            if !core.subscribed(&st, &conn, channel) {
                return;
            }
            let line = crate::events::heartbeat_line(st.events.seq);
            // Only into an empty queue: queued events already say it's alive, and a
            // full queue must overflow on an event (which brings `missed`).
            conn.with(|out| {
                if out.queued(channel) == 0 {
                    out.data(channel, line.as_bytes());
                }
            });
        }
    });
}

/// Serves a framed connection over arbitrary async streams (used by TCP-TLS and tests).
pub(crate) async fn serve_framed_io<R, W>(
    core: Arc<Core>,
    conn: Arc<Conn>,
    read: R,
    write: W,
    quic: bool,
) -> io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    serve_framed_io_inner(core, conn, read, write, quic, None).await
}

/// Serves a framed QUIC connection on stream 0, optionally opening prioritized
/// per-channel unidirectional QUIC streams when the client negotiates `per_channel_streams`.
pub(crate) async fn serve_framed_io_with_quic<R, W>(
    core: Arc<Core>,
    conn: Arc<Conn>,
    read: R,
    write: W,
    quic_conn: Option<quinn::Connection>,
) -> io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let quic = quic_conn.is_some();
    serve_framed_io_inner(core, conn, read, write, quic, quic_conn).await
}

async fn serve_framed_io_inner<R, W>(
    core: Arc<Core>,
    conn: Arc<Conn>,
    read: R,
    mut write: W,
    quic: bool,
    quic_conn: Option<quinn::Connection>,
) -> io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let mut read = LazyBuf::new(read);
    let mut line = String::new();
    loop {
        line.clear();
        if read.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        match crate::quic::guard_call(&conn, line.as_bytes()) {
            Ok(None) => {}
            Ok(Some(call)) => line = String::from_utf8(call).unwrap_or_default() + "\n",
            Err(refusal) => {
                if let Some(reply) = refusal {
                    write.write_all(format!("{reply}\n").as_bytes()).await?;
                }
                continue;
            }
        }
        let mut handled = match (conn.arrived.get().cloned(), conn.peer_addr.get().copied()) {
            (Some(arrived), Some(peer)) => {
                ARRIVED.scope(arrived, PLAIN_PEER.scope(peer, handle(&core, None, None, line.as_bytes()))).await
            }
            (Some(arrived), None) => ARRIVED.scope(arrived, handle(&core, None, None, line.as_bytes())).await,
            (None, Some(peer)) => PLAIN_PEER.scope(peer, handle(&core, None, None, line.as_bytes())).await,
            (None, None) => handle(&core, None, None, line.as_bytes()).await,
        };
        if let Some(reply) = handled.reply.as_mut() {
            if quic && handled.framed {
                let request: Value = serde_json::from_str(&line)?;
                let mixed = crate::quic::mixed_input_hello(&request["params"]);
                conn.mixed_input.store(mixed, std::sync::atomic::Ordering::Release);
                let per_channel = crate::quic::per_channel_streams_hello(&request["params"]);
                conn.per_channel_streams.store(per_channel, std::sync::atomic::Ordering::Release);
                if mixed || per_channel {
                    let features = reply
                        .pointer_mut("/result/features")
                        .and_then(Value::as_array_mut)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "framed hello lacks features"))?;
                    if mixed {
                        features.push(crate::quic::ORDERED_KEY_DATAGRAMS.into());
                    }
                    if per_channel {
                        features.push(crate::quic::PER_CHANNEL_STREAMS.into());
                    }
                }
            }
            // The handler saw no connection yet: who this one is goes in here.
            if let Some(client) = conn.client.get()
                && serde_json::from_str::<Value>(&line).is_ok_and(|r| r["method"] == "hello")
                && let Some(result) = reply.get_mut("result").and_then(Value::as_object_mut)
            {
                result.insert("client".into(), serde_json::to_value(client).unwrap_or_default());
            }
            write.write_all(format!("{reply}\n").as_bytes()).await?;
        }
        handled.after(&core);
        if handled.framed {
            break;
        }
    }
    let mut writer = if let Some(qc) = quic_conn.filter(|_| conn.per_channel_streams.load(std::sync::atomic::Ordering::Acquire)) {
        tokio::spawn(write_frames_quic(core.clone(), conn.clone(), write, qc))
    } else {
        tokio::spawn(write_frames_io(core.clone(), conn.clone(), write))
    };
    let pinger = (!quic).then(|| tokio::spawn(rtt_ping_loop(core.clone(), conn.clone())));
    let hello: Value = serde_json::from_str(&line).unwrap_or_default();
    // Refused at hello already; a read-only connection is never a peer line.
    if !crate::quic::read_only(&conn) {
        crate::remote::peer_joined(&core, &conn, &hello["params"]);
    }
    core.client_joined(crate::remote::conn_key(&conn), &hello["params"], if quic { "quic" } else { "tcp" }, false);
    let result = tokio::select! {
        result = read_frames_io(&core, &conn, &mut read) => result,
        _ = &mut writer => Ok(()),
        () = conn.end.notified() => Ok(()),
        () = conn.overflowed.notified() => {
            let _ = writeln!(io::stderr(), "core: a client stopped reading its replies: disconnected");
            Ok(())
        }
    };
    conn.gone.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Some(pinger) = pinger {
        pinger.abort();
    }
    crate::forward::conn_gone(&conn);
    core.detach(&conn, None);
    crate::remote::conn_gone(&core, &conn);
    crate::remote::peer_left(&core, &conn);
    core.client_left(crate::remote::conn_key(&conn));
    let key = crate::remote::conn_key(&conn);
    crate::api::forget_puts(&mut core.lock(), |t| t.conn == key);
    writer.abort();
    result
}

/// Sends whatever the outbox hands out: control first, then streams by credit.
async fn write_frames(core: Arc<Core>, conn: Arc<Conn>, write: Writer) -> io::Result<()> {
    write_frames_io(core, conn, write).await
}

async fn write_frames_io<W: tokio::io::AsyncWrite + Unpin>(
    core: Arc<Core>,
    conn: Arc<Conn>,
    mut write: W,
) -> io::Result<()> {
    loop {
        core.prepare_repaints(&conn);
        core.prepare_history(&conn);
        let mut wrote = false;
        let pace_deadline = loop {
            let (next, deadline) = {
                let mut out = conn.outbox();
                let next = out.next_frame();
                let deadline = if next.is_none() { out.next_pace_deadline() } else { None };
                (next, deadline)
            };
            match next {
                Some(frame) => {
                    wrote = true;
                    write.write_all(&frame).await?
                }
                None => break deadline,
            }
        };
        write.flush().await?;
        // What went out (READY, a chunk) may have made room for the next history chunk.
        if wrote && conn.history.load(std::sync::atomic::Ordering::SeqCst) {
            continue;
        }
        match pace_deadline {
            Some(deadline) => {
                tokio::select! {
                    () = conn.wake.notified() => {}
                    () = tokio::time::sleep_until(deadline.into()) => {}
                }
            }
            None => conn.wake.notified().await,
        }
    }
}

/// Bounded per-channel QUIC stream queue: up to 32 in-flight frames (<= 512 KiB
/// at 16 KiB/frame, comfortably above one 256 KiB credit window) plus 1 reserved
/// slot so `UniMsg::Close` always fits without blocking `write_frames_quic`.
const UNI_CHANNEL_CAPACITY: usize = 33;

enum UniMsg {
    Frame(Vec<u8>),
    Close(Option<Vec<u8>>),
}

struct UniChannel {
    tx: tokio::sync::mpsc::Sender<UniMsg>,
    prio: tokio::sync::watch::Sender<i32>,
    /// Set when `write_frames_quic` skips this channel because its bounded queue is
    /// full; `run_uni_channel` clears it and wakes `conn.wake` when a slot frees up.
    blocked: Arc<std::sync::atomic::AtomicBool>,
}

impl UniChannel {
    fn has_room(&self) -> bool {
        if self.tx.is_closed() {
            return true;
        }
        if self.tx.capacity() > 1 {
            return true;
        }
        self.blocked.store(true, std::sync::atomic::Ordering::SeqCst);
        // Re-check after setting `blocked` so a concurrent `rx.recv()` cannot miss the wake.
        self.tx.capacity() > 1
    }
}

fn channel_priority(focused: bool) -> i32 {
    if focused { crate::quic::STREAM_PRIORITY_FOCUSED } else { crate::quic::STREAM_PRIORITY_BACKGROUND }
}

async fn run_uni_channel(
    quic: quinn::Connection,
    conn: Arc<Conn>,
    channel: u32,
    mut rx: tokio::sync::mpsc::Receiver<UniMsg>,
    mut prio_rx: tokio::sync::watch::Receiver<i32>,
    blocked: Arc<std::sync::atomic::AtomicBool>,
) {
    let Ok(mut send) = quic.open_uni().await else { return };
    let initial = *prio_rx.borrow_and_update();
    if send.set_priority(initial).is_ok() {
        conn.record_stream_priority(channel, initial);
    }
    loop {
        let msg = tokio::select! {
            biased;
            Ok(()) = prio_rx.changed() => {
                let prio = *prio_rx.borrow_and_update();
                if send.set_priority(prio).is_ok() {
                    conn.record_stream_priority(channel, prio);
                }
                continue;
            }
            msg = rx.recv() => msg,
        };
        match msg {
            Some(UniMsg::Frame(frame)) => {
                if blocked.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    conn.wake.notify_one();
                }
                let mut off = 0;
                while off < frame.len() {
                    tokio::select! {
                        biased;
                        Ok(()) = prio_rx.changed() => {
                            let prio = *prio_rx.borrow_and_update();
                            if send.set_priority(prio).is_ok() {
                                conn.record_stream_priority(channel, prio);
                            }
                        }
                        res = send.write(&frame[off..]) => match res {
                            Ok(n) => off += n,
                            Err(_) => {
                                drop(rx);
                                conn.clear_stream_priority(channel);
                                if blocked.swap(false, std::sync::atomic::Ordering::SeqCst) {
                                    conn.wake.notify_one();
                                }
                                return;
                            }
                        },
                    }
                }
            }
            Some(UniMsg::Close(frame)) => {
                if let Some(frame) = frame {
                    let _ = send.write_all(&frame).await;
                }
                let _ = send.finish();
                conn.clear_stream_priority(channel);
                return;
            }
            None => {
                let _ = send.finish();
                conn.clear_stream_priority(channel);
                return;
            }
        }
    }
}

/// QUIC writer when `per_channel_streams` is negotiated: channel 0 stays on stream 0,
/// while each channel `ch != 0` gets its own unidirectional QUIC stream whose transport
/// priority tracks `FOCUS` / `SCHED_FOCUS` via `quinn::SendStream::set_priority`.
async fn write_frames_quic<W: tokio::io::AsyncWrite + Unpin>(
    core: Arc<Core>,
    conn: Arc<Conn>,
    mut write0: W,
    quic: quinn::Connection,
) -> io::Result<()> {
    let mut uni: std::collections::HashMap<u32, UniChannel> = std::collections::HashMap::new();
    loop {
        core.prepare_repaints(&conn);
        core.prepare_history(&conn);
        // Sync stream priorities for any focus changes before draining frames.
        if !uni.is_empty() {
            let out = conn.outbox();
            for (&ch, u) in &uni {
                let want = channel_priority(out.is_focused(ch));
                u.prio.send_if_modified(|cur| {
                    if *cur != want {
                        *cur = want;
                        true
                    } else {
                        false
                    }
                });
            }
        }
        let mut wrote = false;
        let mut wrote_ctrl = false;
        let pace_deadline = loop {
            let (next, deadline) = {
                let mut out = conn.outbox();
                let next = out.next_frame_where(|ch| ch == 0 || uni.get(&ch).is_none_or(UniChannel::has_room));
                let deadline = if next.is_none() {
                    out.next_pace_deadline_where(|ch| uni.get(&ch).is_none_or(UniChannel::has_room))
                } else {
                    None
                };
                (next, deadline)
            };
            match next {
                Some(frame) => {
                    wrote = true;
                    let ch = u32::from_le_bytes(frame[0..4].try_into().unwrap());
                    let kind = frame[4];
                    if ch == 0 {
                        write0.write_all(&frame).await?;
                        wrote_ctrl = true;
                    } else if kind == wire::CLOSE {
                        if let Some(u) = uni.remove(&ch) {
                            let _ = u.tx.try_send(UniMsg::Close(Some(frame)));
                        } else {
                            write0.write_all(&frame).await?;
                            wrote_ctrl = true;
                        }
                    } else {
                        if wrote_ctrl {
                            write0.flush().await?;
                            wrote_ctrl = false;
                        }
                        let entry = uni.entry(ch).or_insert_with(|| {
                            let initial = channel_priority(conn.outbox().is_focused(ch));
                            let (tx, rx) = tokio::sync::mpsc::channel(UNI_CHANNEL_CAPACITY);
                            let (prio, prio_rx) = tokio::sync::watch::channel(initial);
                            let blocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
                            tokio::spawn(run_uni_channel(
                                quic.clone(),
                                conn.clone(),
                                ch,
                                rx,
                                prio_rx,
                                blocked.clone(),
                            ));
                            UniChannel { tx, prio, blocked }
                        });
                        if entry.tx.try_send(UniMsg::Frame(frame)).is_err() {
                            uni.remove(&ch);
                        }
                    }
                }
                None => break deadline,
            }
        };
        if wrote_ctrl {
            write0.flush().await?;
        }
        if wrote && conn.history.load(std::sync::atomic::Ordering::SeqCst) {
            continue;
        }
        match pace_deadline {
            Some(deadline) => {
                tokio::select! {
                    () = conn.wake.notified() => {}
                    () = tokio::time::sleep_until(deadline.into()) => {}
                }
            }
            None => conn.wake.notified().await,
        }
    }
}

async fn read_frames(core: &Arc<Core>, conn: &Arc<Conn>, read: &mut Reader) -> io::Result<()> {
    read_frames_io(core, conn, read).await
}

async fn read_frames_io<R: tokio::io::AsyncRead + Unpin>(
    core: &Arc<Core>,
    conn: &Arc<Conn>,
    read: &mut R,
) -> io::Result<()> {
    let u16_at = |p: &[u8], i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
    // Execs and puts running for this connection by request id: they end when it
    // closes, or when it gives up on one (`$/cancelRequest`).
    let mut execs = Execs::default();
    let mut sends = Sends::default();
    while let Some((channel, kind, payload)) = wire::read_frame(read).await? {
        // A read-only client never types, resizes or focuses: it only takes output.
        if channel != 0 && crate::quic::read_only(conn) && !matches!(kind, wire::CREDIT | wire::CLOSE) {
            continue;
        }
        if crate::forward::tunnel_in(conn, channel, kind, &payload) {
            continue;
        }
        if channel != 0 && crate::remote::relay_in(core, conn, channel, kind, &payload) {
            continue;
        }
        match (channel, kind) {
            // Calls run side by side so a slow one (kill, wait) never holds up typing.
            (0, wire::DATA) => {
                // A peer's reply to a call of ours, not a call.
                if let Ok(reply) = serde_json::from_slice::<Value>(&payload)
                    && reply.get("method").is_none()
                    && crate::remote::reply_in(core, conn, reply)
                {
                    continue;
                }
                let request = serde_json::from_slice::<Value>(&payload).unwrap_or_default();
                if request["method"] == "$/cancelRequest" {
                    let id = request["params"]["id"].to_string();
                    execs.0.iter().filter(|(of, _)| *of == id).for_each(|(_, exec)| exec.abort());
                    sends.cancel(Some(&id));
                    continue;
                }
                let payload = match crate::quic::guard_call(conn, &payload) {
                    Ok(None) => payload,
                    Ok(Some(call)) => call,
                    Err(refusal) => {
                        if let Some(reply) = refusal {
                            conn.with(|out| out.control(wire::encode(0, wire::DATA, reply.to_string().as_bytes())));
                        }
                        continue;
                    }
                };
                let cancelled = sends.track(&request);
                let pending = crate::api::begin_read(conn, &request);
                let (core, conn) = (core.clone(), conn.clone());
                let call = async move {
                    let handled = SEND_CANCELLED.scope(cancelled, handle(&core, Some(&conn), None, &payload)).await;
                    drop(pending);
                    if let Some(reply) = &handled.reply {
                        conn.with(|out| {
                            out.control(wire::encode(0, wire::DATA, reply.to_string().as_bytes()));
                            if let Some(channel) = reply["result"]["channel"].as_u64() {
                                out.resume(channel as u32);
                            }
                        });
                    }
                    if handled.stop {
                        // Give the writer a moment to put the reply on the wire before we exit.
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                    handled.after(&core);
                };
                // Abort only affects begins already read on this connection. Its
                // local handler never waits for a piece or for the network.
                if request["method"] == "terminal.put_abort" {
                    call.await;
                    continue;
                }
                let task = tokio::spawn(call);
                if matches!(request["method"].as_str(), Some("machine.exec" | "terminal.put" | "terminal.attach")) {
                    execs.0.retain(|(_, exec)| !exec.is_finished());
                    execs.0.push((request["id"].to_string(), task.abort_handle()));
                }
            }
            (0, wire::PING) if payload.len() == 8 => {
                conn.with(|out| out.control(wire::encode(0, wire::PONG, &payload)));
            }
            (0, wire::PONG) if payload.len() == 8 => {
                if let Some(nonce) = wire::decode_ping(&payload)
                    && let Some(health) = conn.on_pong(nonce, std::time::Instant::now())
                {
                    core.set_conn_link_health(conn, health);
                }
            }
            (0, _) => {}
            (ch, wire::DATA) => core.viewer_input(conn, ch, &payload, false),
            (ch, wire::AUTOMATIC_INPUT) => core.viewer_input(conn, ch, &payload, true),
            (ch, wire::INPUT_SEQ) => {
                if let Some((seq, bytes)) = wire::decode_input_seq(&payload) {
                    core.viewer_input_seq_stream(conn, ch, seq, bytes);
                }
            }
            (ch, wire::CREDIT) if payload.len() == 4 => {
                let n = u32::from_le_bytes(payload[..4].try_into().unwrap()) as usize;
                conn.with(|out| out.credit(ch, n));
            }
            (ch, wire::RESIZE) if payload.len() == 4 => {
                core.viewer_resize(conn, ch, u16_at(&payload, 0), u16_at(&payload, 2))
            }
            (ch, wire::SCHED_FOCUS) if payload.len() == 1 => {
                core.viewer_schedule_focus(conn, ch, payload[0] == 1);
            }
            (ch, wire::FOCUS) => core.viewer_focus(conn, ch, payload.first() == Some(&1)),
            (ch, wire::FACTS) => {
                if let Ok(display) = serde_json::from_slice(&payload) {
                    core.viewer_facts(conn, ch, display);
                }
            }
            (ch, wire::CLOSE) => {
                core.detach(conn, Some(ch));
                conn.with(|out| out.close(ch, b""));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Only the draft hold observes cancellation; input already being typed must finish.
#[derive(Default)]
pub(crate) struct Sends(Vec<(String, std::sync::Weak<std::sync::atomic::AtomicBool>)>);

impl Sends {
    pub(crate) fn track(&mut self, request: &Value) -> Arc<std::sync::atomic::AtomicBool> {
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if request["method"] == "terminal.send" {
            self.0.retain(|(_, flag)| flag.strong_count() > 0);
            self.0.push((request["id"].to_string(), Arc::downgrade(&cancelled)));
        }
        cancelled
    }

    pub(crate) fn cancel(&self, id: Option<&str>) {
        for (of, flag) in &self.0 {
            if id.is_none_or(|id| id == of)
                && let Some(flag) = flag.upgrade()
            {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

impl Drop for Sends {
    fn drop(&mut self) {
        self.cancel(None);
    }
}

/// A connection's running execs by request id, ended with it.
#[derive(Default)]
struct Execs(Vec<(String, tokio::task::AbortHandle)>);

impl Drop for Execs {
    fn drop(&mut self) {
        self.0.iter().for_each(|(_, exec)| exec.abort());
    }
}

struct Handled {
    reply: Option<Value>,
    framed: bool,
    stop: bool,
}

impl Handled {
    /// Effects that must follow the reply on the wire.
    fn after(&self, core: &Core) {
        if self.stop {
            core.stop.notify_one();
        }
    }
}

async fn handle(
    core: &Arc<Core>,
    conn: Option<&Arc<Conn>>,
    plain: Option<&std::sync::Mutex<Option<api::PlainSub>>>,
    message: &[u8],
) -> Handled {
    let reply = |reply| Handled { reply: Some(reply), framed: false, stop: false };
    let request: Value = match serde_json::from_slice(message) {
        Ok(v) => v,
        Err(e) => return reply(rpc::response(Value::Null, Err(RpcError::parse_error(e.to_string())))),
    };
    let Some(method) = request["method"].as_str() else {
        let err = RpcError::invalid_request("missing method");
        return reply(rpc::response(request["id"].clone(), Err(err)));
    };
    let call = api::Call { core, conn, plain };
    let params = crate::remote::from_peer(core, conn, request["params"].clone());
    let result = match crate::remote::route(core, method, &params) {
        _ if method == "$/orphaned" => crate::remote::orphaned(core, conn, &params).await,
        Ok(Some((crate::remote::To::Machine(machine), params))) if method == "terminal.attach" => match conn {
            Some(conn) => crate::remote::attach(core, conn, &machine, params).await,
            None => Err(RpcError::new(
                "needs_framed",
                "attach needs a framed connection",
                "send hello with framed: true first, or use `rgn attach`",
            )),
        },
        Ok(Some((to, params))) => crate::remote::forward_to(core, &to, method, params).await,
        Ok(None) => api::dispatch(&call, method, params).await,
        Err(e) => Err(e),
    };
    let ok = result.is_ok();
    let framed = ok && method == "hello" && result.as_ref().is_ok_and(|r| r["framed"] == true);
    let stop = ok && (method == "server.stop" || method == "server.restart");
    // Requests without an id are notifications: no reply.
    let reply = request.get("id").map(|id| rpc::response(id.clone(), result));
    Handled { reply, framed, stop }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_under_another_machine_id_is_a_new_machine_without_the_old_ones_life() {
        let dir = std::env::temp_dir().join(format!("hc-identity-{}", platform::random_hex()));
        std::fs::create_dir_all(dir.join("screens")).unwrap();
        let id = |m: Option<&str>| load_identity(&dir, m.map(String::from)).unwrap().id;
        let first = id(Some("a"));
        assert_eq!(id(Some("a")), first, "the same machine keeps its id");
        assert_eq!(id(None), first, "none readable: kept");

        for f in ["terminals.json", "peers.json", "machines.json", "docs.json"] {
            std::fs::write(dir.join(f), "{}").unwrap();
        }
        let copy = id(Some("b"));
        assert_ne!(copy, first, "a copy is another machine");
        assert_eq!(id(Some("b")), copy);
        let left = |f: &str| dir.join(f).exists();
        assert!(!left("terminals.json") && !left("peers.json") && !left("screens"), "its life forgotten");
        assert!(left("machines.json") && left("docs.json"), "its settings kept");

        // A core.json from before machine ids adopts the current one, same id.
        std::fs::write(dir.join("core.json"), r#"{"id":"old","name":"x"}"#).unwrap();
        assert_eq!(id(Some("c")), "old");
        assert_eq!(id(Some("c")), "old");
        assert_ne!(id(Some("d")), "old", "and from then on a copy is told apart");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn remote_listeners_require_valid_auth_token_and_bind_both_quic_and_tcp_tls() {
        let root = crate::test_tmp().join(format!("hc-listeners-{}", platform::random_hex()));
        let paths = Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, CoreInfo { id: "srv-test".into(), name: "srv-test".into() }).unwrap();

        // Missing / short tokens refuse both QUIC and TCP-TLS listeners.
        for bad in [None, Some(String::new()), Some("short-token".into())] {
            let cfg = crate::config::Config {
                quic_listen: Some("127.0.0.1:0".into()),
                tcp_listen: Some("127.0.0.1:0".into()),
                quic_auth_token: bad,
                ..Default::default()
            };
            bind_remote_listeners(&core, &cfg).await;
            assert!(core.quic_info.lock().unwrap().is_none(), "quic_listen must not bind without valid token");
        }

        // Valid token binds both QUIC and TCP-TLS listeners.
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_addr = probe.local_addr().unwrap();
        drop(probe);
        let token = "valid-remote-listener-token-1234";
        let cfg = crate::config::Config {
            quic_listen: Some("127.0.0.1:0".into()),
            tcp_listen: Some(tcp_addr.to_string()),
            quic_auth_token: Some(token.into()),
            ..Default::default()
        };
        bind_remote_listeners(&core, &cfg).await;

        let (quic_addr, sha) = core.quic_info.lock().unwrap().clone().expect("quic_info set");
        let qd = crate::quic::client::dial(&quic_addr, &sha, token, serde_json::json!({"framed": true}))
            .await
            .expect("authenticated QUIC dial succeeds");
        assert_eq!(qd.hello["core"]["id"], "srv-test");
        qd.connection.close(0u32.into(), b"done");

        let td = crate::quic::tcp::dial_framed(&tcp_addr.to_string(), &sha, token, serde_json::json!({"framed": true}))
            .await
            .expect("authenticated TCP-TLS dial succeeds");
        assert_eq!(td.hello["core"]["id"], "srv-test");

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn whoami_tells_a_direct_network_client_how_it_came() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let root = crate::test_tmp().join(format!("hc-whoami-direct-{}", platform::random_hex()));
        let paths = Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, CoreInfo { id: "who-test".into(), name: "who-test".into() }).unwrap();
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_addr = probe.local_addr().unwrap().to_string();
        drop(probe);
        let token = "valid-remote-listener-token-1234";
        let cfg = crate::config::Config {
            quic_listen: Some("127.0.0.1:0".into()),
            tcp_listen: Some(tcp_addr.clone()),
            quic_auth_token: Some(token.into()),
            ..Default::default()
        };
        bind_remote_listeners(&core, &cfg).await;
        let (quic_addr, sha) = core.quic_info.lock().unwrap().clone().expect("quic_info set");
        let whoami = r#"{"jsonrpc":"2.0","id":2,"method":"server.whoami","params":{}}"#;
        let first_hop = |reply: &str| -> serde_json::Value {
            let v: serde_json::Value = serde_json::from_str(reply).unwrap();
            v["result"]["route"][0].clone()
        };

        // Plain mode over QUIC: before any frame, the call has no connection of its own.
        let mut qd = crate::quic::client::dial(&quic_addr, &sha, token, serde_json::json!({})).await.unwrap();
        qd.send.write_all(format!("{whoami}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        qd.recv.read_line(&mut line).await.unwrap();
        let hop = first_hop(&line);
        assert_eq!(hop["kind"], "quic", "{line}");
        assert_eq!(hop["addr"], qd.endpoint.local_addr().unwrap().to_string().replace("0.0.0.0", "127.0.0.1"));
        qd.connection.close(0u32.into(), b"done");

        // Framed over TLS: the call runs on its own task, the connection says how it came.
        let mut td = crate::quic::tcp::dial_framed(&tcp_addr, &sha, token, serde_json::json!({"framed": true}))
            .await
            .unwrap();
        td.send.write_all(&wire::encode(0, wire::DATA, whoami.as_bytes())).await.unwrap();
        let reply = loop {
            let (channel, kind, payload) = wire::read_frame(&mut td.recv).await.unwrap().unwrap();
            if (channel, kind) == (0, wire::DATA) {
                break String::from_utf8(payload).unwrap();
            }
        };
        let hop = first_hop(&reply);
        assert_eq!(hop["kind"], "tls", "{reply}");
        assert!(hop["addr"].as_str().unwrap().starts_with("127.0.0.1:"), "{reply}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn writer_wakes_at_250ms_pace_deadline_for_degraded_background_stream() {
        let root = crate::test_tmp().join(format!("hc-pace-wake-{}", platform::random_hex()));
        let paths = Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            state: root.clone(),
            config: root.join("config.toml"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, CoreInfo { id: "pace-test".into(), name: "pace-test".into() }).unwrap();

        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let conn = Arc::new(Conn::default());
        conn.with(|out| {
            out.open(1);
            out.set_link_health(wire::LinkHealth { rtt_ms: 250, loss_bps: 400, degraded: true });
            assert!(out.data(1, &vec![b'b'; 20 * 1024])); // 16 KiB chunk 1 + 4 KiB chunk 2
        });
        let writer = tokio::spawn(write_frames_io(core, conn.clone(), server_io));

        let mut reader = client_io;
        let (ch1, kind1, p1) = wire::read_frame(&mut reader).await.unwrap().unwrap();
        assert_eq!((ch1, kind1, p1.len()), (1, wire::DATA, 16 * 1024));

        // Second chunk must arrive promptly after ~250ms without any external wake signal.
        let started = std::time::Instant::now();
        let (ch2, kind2, p2) = tokio::time::timeout(std::time::Duration::from_millis(700), wire::read_frame(&mut reader))
            .await
            .expect("paced chunk must wake without waiting for 1s health tick")
            .unwrap()
            .unwrap();
        assert_eq!((ch2, kind2, p2.len()), (1, wire::DATA, 4 * 1024));
        assert!(started.elapsed() >= std::time::Duration::from_millis(200));

        writer.abort();
        let _ = std::fs::remove_dir_all(root);
    }
}
