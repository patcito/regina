//! machine.exec, file.*, doc.*, terminal.put* (COMPAT A5, E3).

use super::{Ctx, need_str, secs_param, str_param, strings_param, target, u64_param};
use base64::Engine;
use regina_proto::holder as hp;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const MAX_PUT: usize = 8 << 20;
const MAX_PIECE: usize = 1 << 20;
const MAX_READ: u64 = 8_000_000;

fn b64_param(p: &Value, k: &str) -> Result<Option<Vec<u8>>, RpcError> {
    match str_param(p, k)? {
        None => Ok(None),
        Some(s) => B64.decode(s).map(Some).map_err(|_| RpcError::invalid(format!("{k} is not base64"))),
    }
}

fn io_err(what: &str, path: &Path, e: std::io::Error) -> RpcError {
    let kind = if e.kind() == std::io::ErrorKind::NotFound { "not_found" } else { "io" };
    RpcError::new(kind, format!("cannot {what} {}: {e}", path.display()))
}

/// Opens a file to read, only if it is a regular file: a FIFO would hang the
/// call (and a worker thread) forever, a device like /dev/zero reports size
/// 0 and never ends. O_NONBLOCK keeps the open itself from waiting for a
/// FIFO's writer; it changes nothing for a regular file.
async fn open_regular(path: &Path) -> Result<(tokio::fs::File, std::fs::Metadata), RpcError> {
    let mut o = tokio::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    o.custom_flags(libc::O_NONBLOCK);
    let f = o.open(path).await.map_err(|e| io_err("read", path, e))?;
    let md = f.metadata().await.map_err(|e| io_err("read", path, e))?;
    if !md.is_file() {
        let what = if md.is_dir() { "a folder" } else { "not a regular file" };
        return Err(RpcError::invalid(format!("cannot read {}: {what}", path.display())));
    }
    Ok((f, md))
}

/// A path as the caller meant it: absolute, else under `cwd`, else under
/// $HOME (another machine) or the core's folder.
fn resolve(ctx: &Ctx, path: &str, cwd: Option<&str>) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let base = match cwd {
        Some(c) if !c.is_empty() => PathBuf::from(c),
        _ if ctx.peer().is_some() => crate::paths::home(),
        _ => std::env::current_dir().unwrap_or_else(|_| crate::paths::home()),
    };
    base.join(p)
}

// ------------------------------------------------------------------ exec

pub async fn exec(ctx: &Ctx, p: &Value) -> RpcResult {
    let argv = strings_param(p, "argv")?;
    let line = str_param(p, "line")?;
    let argv = match (argv, line) {
        (Some(_), Some(_)) => return Err(RpcError::invalid("give argv or line, not both")),
        (Some(a), None) if !a.is_empty() => a,
        (None, Some(l)) => crate::platform::line_argv(l),
        _ => return Err(RpcError::invalid("give argv or line")),
    };
    let timeout = secs_param(p, "timeout")?.unwrap_or(60_000);
    if timeout == 0 || timeout > 600_000 {
        return Err(RpcError::invalid("timeout must be more than 0 and at most 600 seconds"));
    }
    let input = b64_param(p, "input")?;
    let _slot = ctx.core.exec_slots.try_acquire().map_err(|_| RpcError::unavailable("too many commands at once here"))?;
    let cwd = resolve(ctx, ".", str_param(p, "cwd")?);
    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(&cwd).kill_on_drop(true);
    for k in ["REGINA_TERMINAL_ID", "REGINA_TERMINAL_SOCKET", "OSC7577_TOKEN", "REGINA_RUNTIME"] {
        cmd.env_remove(k);
    }
    let scope = super::terminal::new_scope();
    cmd.env("REGINA_SCOPE", &scope);
    if let Some(env) = p.get("env").and_then(Value::as_object) {
        for (k, v) in env {
            if let Some(v) = v.as_str() {
                cmd.env(k, v);
            }
        }
    }
    cmd.stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() });
    cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);
    let t0 = Instant::now();
    let mut child = cmd.spawn().map_err(|e| RpcError::new("spawn_failed", format!("cannot start {:?}: {e}", argv[0])))?;
    let pid = child.id().map(|p| p as i32);
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        tokio::spawn(async move {
            let _ = stdin.write_all(&data).await;
        });
    }
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let truncated = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cap = |mut r: Box<dyn tokio::io::AsyncRead + Send + Unpin>, limit: usize, tr: std::sync::Arc<std::sync::atomic::AtomicBool>| async move {
        let mut buf = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        while let Ok(n) = r.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            let room = limit.saturating_sub(buf.len());
            if n > room {
                tr.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            buf.extend_from_slice(&chunk[..n.min(room)]);
        }
        buf
    };
    let so = tokio::spawn(cap(Box::new(out), 8 << 20, truncated.clone()));
    let se = tokio::spawn(cap(Box::new(err), 1 << 20, truncated.clone()));
    let mut timed_out = false;
    let status = tokio::select! {
        s = child.wait() => s.ok(),
        _ = tokio::time::sleep(Duration::from_millis(timeout)) => {
            timed_out = true;
            if let Some(pid) = pid {
                crate::platform::signal_group(pid, hp::SIGTERM);
            }
            let s = tokio::time::timeout(Duration::from_secs(2), child.wait()).await.ok().and_then(|s| s.ok());
            if let Some(pid) = pid {
                crate::platform::signal_group(pid, hp::SIGKILL);
            }
            let sc = scope.clone();
            tokio::task::spawn_blocking(move || crate::platform::sweep_scopes(&[sc]));
            match s { Some(s) => Some(s), None => child.wait().await.ok() }
        }
        _ = ctx.cancelled() => {
            if let Some(pid) = pid {
                crate::platform::signal_group(pid, hp::SIGKILL);
            }
            return Err(RpcError::new("cancelled", "exec cancelled"));
        }
    };
    let stdout = so.await.unwrap_or_default();
    let stderr = se.await.unwrap_or_default();
    let (code, signal) = match status {
        Some(s) => (s.code(), exit_signal(&s)),
        None => (None, None),
    };
    Ok(json!({
        "code": code, "signal": signal, "stdout": B64.encode(&stdout), "stderr": B64.encode(&stderr),
        "truncated": truncated.load(std::sync::atomic::Ordering::Relaxed), "timed_out": timed_out,
        "ms": t0.elapsed().as_millis() as u64,
    }))
}

// ----------------------------------------------------------------- files

pub async fn read(ctx: &Ctx, p: &Value) -> RpcResult {
    let path = resolve(ctx, need_str(p, "path")?, str_param(p, "cwd")?);
    let offset = u64_param(p, "offset")?.unwrap_or(1).max(1) as usize;
    let limit = u64_param(p, "limit")?.map(|l| l as usize);
    let (f, md) = open_regular(&path).await?;
    let too_big = |n: u64| RpcError::new("too_big", format!("{} is {n} bytes; file.read takes at most 8 MB (use file.read_bytes)", path.display()));
    if md.len() > MAX_READ {
        return Err(too_big(md.len()));
    }
    let mut bytes = Vec::with_capacity(md.len() as usize);
    f.take(MAX_READ + 1).read_to_end(&mut bytes).await.map_err(|e| io_err("read", &path, e))?;
    if bytes.len() as u64 > MAX_READ {
        return Err(too_big(bytes.len() as u64));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let total = lines.len();
    let first = offset.min(total + 1);
    let end = match limit {
        Some(l) => (first - 1 + l).min(total),
        None => total,
    };
    let picked: String = lines.get(first - 1..end).map(|s| s.concat()).unwrap_or_default();
    Ok(json!({"text": picked, "first": first, "last": end, "lines": total, "path": path.to_string_lossy(), "bytes": md.len()}))
}

pub async fn read_bytes(ctx: &Ctx, p: &Value) -> RpcResult {
    let path = resolve(ctx, need_str(p, "path")?, str_param(p, "cwd")?);
    let offset = u64_param(p, "offset")?.unwrap_or(0);
    let limit = u64_param(p, "limit")?.unwrap_or(MAX_PIECE as u64).min(MAX_PIECE as u64);
    let (mut f, md) = open_regular(&path).await?;
    use tokio::io::AsyncSeekExt;
    f.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| io_err("read", &path, e))?;
    let mut buf = vec![0u8; limit as usize];
    let mut n = 0;
    while n < buf.len() {
        let k = f.read(&mut buf[n..]).await.map_err(|e| io_err("read", &path, e))?;
        if k == 0 {
            break;
        }
        n += k;
    }
    buf.truncate(n);
    let modified = md.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
    Ok(json!({
        "data": B64.encode(&buf), "eof": offset + n as u64 >= md.len(), "size": md.len(),
        "modified_ms": modified, "offset": offset, "bytes": n,
    }))
}

async fn write_whole(path: &Path, data: Vec<u8>) -> Result<(), RpcError> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| io_err("make", dir, e))?;
    }
    let p = path.to_path_buf();
    #[cfg(unix)]
    let mode = tokio::fs::metadata(path).await.ok().map(|m| {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode()
    });
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let tmp = p.with_file_name(format!(".{}.rgn-write-{}", p.file_name().unwrap_or_default().to_string_lossy(), crate::store::random_hex(4)));
        std::fs::write(&tmp, &data)?;
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(m));
        }
        std::fs::rename(&tmp, &p)
    })
    .await
    .map_err(|_| RpcError::internal("write failed"))?
    .map_err(|e| io_err("write", path, e))
}

pub async fn write(ctx: &Ctx, p: &Value) -> RpcResult {
    let path = resolve(ctx, need_str(p, "path")?, str_param(p, "cwd")?);
    let data = b64_param(p, "data")?.ok_or_else(|| RpcError::invalid("missing data"))?;
    let n = data.len();
    write_whole(&path, data).await?;
    Ok(json!({"path": path.to_string_lossy(), "bytes": n}))
}

pub async fn write_bytes(ctx: &Ctx, p: &Value) -> RpcResult {
    let path = resolve(ctx, need_str(p, "path")?, str_param(p, "cwd")?);
    let transfer = need_str(p, "transfer")?;
    if transfer.is_empty() || transfer.len() > 64 || !transfer.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(RpcError::invalid("transfer must be 1-64 of A-Za-z0-9-_"));
    }
    let part = path.with_file_name(format!(".{}.rgn-part-{transfer}", path.file_name().unwrap_or_default().to_string_lossy()));
    if super::bool_param(p, "abort")? {
        let _ = tokio::fs::remove_file(&part).await;
        return Ok(json!({"path": path.to_string_lossy(), "bytes": 0}));
    }
    let data = b64_param(p, "data")?.unwrap_or_default();
    if data.len() > MAX_PIECE {
        return Err(RpcError::invalid("a piece is at most 1 MiB"));
    }
    let offset = u64_param(p, "offset")?.unwrap_or(0);
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| io_err("make", dir, e))?;
    }
    let have = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
    if offset != have {
        return Err(RpcError::invalid(format!("offset {offset} does not follow the {have} bytes received")));
    }
    let mut f = tokio::fs::OpenOptions::new().create(true).append(true).open(&part).await.map_err(|e| io_err("write", &part, e))?;
    f.write_all(&data).await.map_err(|e| io_err("write", &part, e))?;
    f.flush().await.map_err(|e| io_err("write", &part, e))?;
    let total = have + data.len() as u64;
    if super::bool_param(p, "last")? {
        tokio::fs::rename(&part, &path).await.map_err(|e| io_err("write", &path, e))?;
    }
    Ok(json!({"path": path.to_string_lossy(), "bytes": total}))
}

pub async fn edit(ctx: &Ctx, p: &Value) -> RpcResult {
    let path = resolve(ctx, need_str(p, "path")?, str_param(p, "cwd")?);
    let edits = p.get("edits").and_then(Value::as_array).ok_or_else(|| RpcError::invalid("edits must be a list of {old, new}"))?;
    let (mut f, _) = open_regular(&path).await?;
    let mut text = String::new();
    f.read_to_string(&mut text).await.map_err(|e| io_err("read", &path, e))?;
    drop(f);
    for (i, e) in edits.iter().enumerate() {
        let old = e["old"].as_str().ok_or_else(|| RpcError::invalid(format!("edits[{i}].old must be a string")))?;
        let new = e["new"].as_str().ok_or_else(|| RpcError::invalid(format!("edits[{i}].new must be a string")))?;
        if old.is_empty() {
            return Err(RpcError::invalid(format!("edits[{i}].old is empty")));
        }
        match text.matches(old).count() {
            1 => text = text.replacen(old, new, 1),
            0 => return Err(RpcError::new("edit_failed", format!("edits[{i}]: the old text is not in {}", path.display()))),
            n => return Err(RpcError::new("edit_failed", format!("edits[{i}]: the old text is in {} {n} times; give more context", path.display()))),
        }
    }
    let n = text.len();
    write_whole(&path, text.into_bytes()).await?;
    Ok(json!({"path": path.to_string_lossy(), "bytes": n}))
}

pub async fn copy(ctx: &Ctx, p: &Value) -> RpcResult {
    let from = p.get("from").filter(|v| v.is_object()).ok_or_else(|| RpcError::invalid("from must be {path, on?, cwd?}"))?;
    let to = p.get("to").filter(|v| v.is_object()).ok_or_else(|| RpcError::invalid("to must be {path, on?, cwd?}"))?;
    if from.get("on").is_some_and(|v| !v.is_null()) || to.get("on").is_some_and(|v| !v.is_null()) {
        return crate::machines::copy(ctx, from, to).await;
    }
    let src = resolve(ctx, need_str(from, "path")?, str_param(from, "cwd")?);
    let dst = resolve(ctx, need_str(to, "path")?, str_param(to, "cwd")?);
    if let Some(dir) = dst.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| io_err("make", dir, e))?;
    }
    let n = tokio::fs::copy(&src, &dst).await.map_err(|e| io_err("copy", &src, e))?;
    Ok(json!({"bytes": n, "from": src.to_string_lossy(), "to": dst.to_string_lossy()}))
}

// ------------------------------------------------------------------ docs

pub async fn doc_get(ctx: &Ctx, p: &Value) -> RpcResult {
    ctx.core.docs.lock().unwrap().get(need_str(p, "name")?)
}

pub async fn doc_set(ctx: &Ctx, p: &Value) -> RpcResult {
    let name = need_str(p, "name")?;
    let value = p.get("value").cloned().ok_or_else(|| RpcError::invalid("missing value"))?;
    let version = u64_param(p, "version")?.ok_or_else(|| RpcError::invalid("missing version"))?;
    let v = ctx.core.docs.lock().unwrap().set(name, value, version)?;
    ctx.core.events.emit("doc", None, crate::events::Subject::Doc(name), json!({"name": name, "version": v}), None);
    Ok(json!({"version": v}))
}

// ------------------------------------------------------------------ puts

/// A chunked put in progress (bound to its connection).
pub struct PutTransfer {
    pub conn: u64,
    pub term: String,
    pub name: String,
    pub bytes: u64,
    pub got: u64,
    pub part: PathBuf,
}

/// Where an uploaded file lands: `<state>/files/tN/<safe name>`, never replacing.
fn landing(core: &crate::core::Core, addr: &str, name: &str) -> PathBuf {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut safe: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
    while safe.starts_with('.') {
        safe.remove(0);
    }
    if safe.is_empty() {
        safe = "file".into();
    }
    let dir = core.paths.state.join("files").join(addr);
    let _ = crate::paths::mkdir_private(&dir);
    let (stem, ext) = match safe.rfind('.') {
        Some(i) if i > 0 => (safe[..i].to_string(), safe[i..].to_string()),
        _ => (safe.clone(), String::new()),
    };
    let mut p = dir.join(&safe);
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem}-{n}{ext}"));
        n += 1;
    }
    p
}

pub async fn put(ctx: &Ctx, p: &Value) -> RpcResult {
    let t = target(ctx, p)?;
    let name = need_str(p, "name")?;
    let data = b64_param(p, "data")?.ok_or_else(|| RpcError::invalid("missing data"))?;
    if data.len() > MAX_PUT {
        return Err(RpcError::new("too_big", format!("{} bytes; terminal.put takes at most 8 MiB", data.len())));
    }
    let path = landing(&ctx.core, &t.addr, name);
    let n = data.len();
    write_whole(&path, data).await?;
    Ok(json!({"path": path.to_string_lossy(), "bytes": n}))
}

fn transfer_ok(s: &str) -> bool {
    (16..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub async fn put_begin(ctx: &Ctx, p: &Value) -> RpcResult {
    if !ctx.framed() {
        return Err(RpcError::new("needs_framed", "chunked puts need a framed connection").hint("send hello with framed: true first"));
    }
    let t = target(ctx, p)?;
    let name = need_str(p, "name")?.to_string();
    let bytes = u64_param(p, "bytes")?.ok_or_else(|| RpcError::invalid("missing bytes"))?;
    let transfer = need_str(p, "transfer")?.to_string();
    if !transfer_ok(&transfer) {
        return Err(RpcError::invalid("transfer must be 16-64 hex characters"));
    }
    if bytes > MAX_PUT as u64 {
        return Err(RpcError::new("too_big", format!("{bytes} bytes; a put is at most 8 MiB")));
    }
    let dir = ctx.core.paths.state.join("files").join(&t.addr);
    crate::paths::mkdir_private(&dir).map_err(|e| io_err("make", &dir, e))?;
    let part = dir.join(format!(".rgn-put-{transfer}"));
    {
        let mut puts = ctx.core.puts.lock().unwrap();
        if puts.len() >= 16 && !puts.contains_key(&transfer) {
            return Err(RpcError::unavailable("too many puts at once here"));
        }
        puts.insert(transfer.clone(), PutTransfer { conn: ctx.conn.id, term: t.addr.clone(), name, bytes, got: 0, part: part.clone() });
    }
    let _ = tokio::fs::remove_file(&part).await;
    tokio::fs::File::create(&part).await.map_err(|e| io_err("write", &part, e))?;
    Ok(json!({"transfer": transfer}))
}

pub async fn put_chunk(ctx: &Ctx, p: &Value) -> RpcResult {
    let transfer = need_str(p, "transfer")?;
    let offset = u64_param(p, "offset")?.ok_or_else(|| RpcError::invalid("missing offset"))?;
    let data = b64_param(p, "data")?.ok_or_else(|| RpcError::invalid("missing data"))?;
    if data.len() > MAX_PIECE {
        return Err(RpcError::invalid("a piece is at most 1 MiB"));
    }
    let (part, got, bytes) = {
        let puts = ctx.core.puts.lock().unwrap();
        let t = puts.get(transfer).filter(|t| t.conn == ctx.conn.id).ok_or_else(|| RpcError::not_found(format!("no put {transfer:?} here")))?;
        (t.part.clone(), t.got, t.bytes)
    };
    if offset != got {
        return Err(RpcError::invalid(format!("offset {offset} does not follow the {got} bytes received")));
    }
    if got + data.len() as u64 > bytes {
        return Err(RpcError::invalid(format!("more than the {bytes} bytes announced")));
    }
    let mut f = tokio::fs::OpenOptions::new().append(true).open(&part).await.map_err(|e| io_err("write", &part, e))?;
    f.write_all(&data).await.map_err(|e| io_err("write", &part, e))?;
    let now = got + data.len() as u64;
    if let Some(t) = ctx.core.puts.lock().unwrap().get_mut(transfer) {
        t.got = now;
    }
    Ok(json!({"bytes": now}))
}

pub async fn put_finish(ctx: &Ctx, p: &Value) -> RpcResult {
    let transfer = need_str(p, "transfer")?;
    let t = {
        let mut puts = ctx.core.puts.lock().unwrap();
        match puts.get(transfer) {
            Some(t) if t.conn == ctx.conn.id => puts.remove(transfer).unwrap(),
            _ => return Err(RpcError::not_found(format!("no put {transfer:?} here"))),
        }
    };
    if t.got != t.bytes {
        let _ = tokio::fs::remove_file(&t.part).await;
        return Err(RpcError::invalid(format!("got {} of the {} bytes announced", t.got, t.bytes)));
    }
    let path = landing(&ctx.core, &t.term, &t.name);
    tokio::fs::rename(&t.part, &path).await.map_err(|e| io_err("write", &path, e))?;
    Ok(json!({"path": path.to_string_lossy(), "bytes": t.got}))
}

pub async fn put_abort(ctx: &Ctx, p: &Value) -> RpcResult {
    let transfer = need_str(p, "transfer")?;
    let t = ctx.core.puts.lock().unwrap().remove(transfer);
    if let Some(t) = t {
        let _ = tokio::fs::remove_file(&t.part).await;
    }
    Ok(json!({}))
}

/// The signal that ended a program (Windows has none).
fn exit_signal(s: &std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        s.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = s;
        None
    }
}
