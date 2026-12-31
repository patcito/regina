//! `rgn update [--version X] [--from F] [--force]` (COMPAT H7): fetch a
//! release (through `curl` and `tar`, to keep this binary small), check it,
//! swap it in beside the running one and restart a running core.

use crate::Ctx;
use crate::args::{self, Kind::*, usage};
use crate::terminal::no_extra;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use sha2::Digest;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn releases_url() -> String {
    std::env::var("REGINA_RELEASES_URL").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| "https://github.com/patcito/regina/releases".into()).trim_end_matches('/').to_string()
}

/// `linux-x86_64`, `macos-aarch64`, ... for an OS and CPU as `uname -sm` or Rust names them.
pub fn target_name(os: &str, arch: &str) -> String {
    let os = match os.to_lowercase().as_str() {
        "darwin" | "macos" => "macos".to_string(),
        "linux" => "linux".to_string(),
        o if o.starts_with("windows") || o.starts_with("mingw") || o.starts_with("msys") => "windows".to_string(),
        o => o.to_string(),
    };
    let arch = match arch {
        "arm64" | "aarch64" => "aarch64",
        "amd64" | "x86_64" | "x64" => "x86_64",
        a => a,
    };
    format!("{os}-{arch}")
}

pub fn this_target() -> String {
    target_name(std::env::consts::OS, std::env::consts::ARCH)
}

/// Dotted numbers compared as numbers.
pub fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let p = |s: &str| s.trim_start_matches('v').split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    p(a).cmp(&p(b))
}

fn io(e: impl std::fmt::Display) -> RpcError {
    RpcError::new("install_failed", e.to_string())
}

/// Release URLs are https, or plain http only to this machine's loopback (a
/// local mirror or a test server: nothing crosses a network in clear).
fn release_url_ok(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..host_end];
    if authority.contains('@') {
        return false;
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => match v6.split_once(']') {
            Some((h, port)) if port.is_empty() || port.starts_with(':') => h,
            _ => return false,
        },
        None => authority.split(':').next().unwrap_or_default(),
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn curl(url: &str, out: Option<&Path>) -> RpcResult<Vec<u8>> {
    if !release_url_ok(url) {
        return Err(RpcError::invalid(format!("{url}: releases are fetched over https only (plain http only from this machine's loopback)"))
            .hint("set REGINA_RELEASES_URL to an https:// address, or use --from"));
    }
    let mut c = Command::new("curl");
    // https (or loopback http); a redirect may only lead to https.
    c.args(["-fsSL", "--proto", "=https,http", "--proto-redir", "=https", url]);
    if let Some(o) = out {
        c.arg("-o").arg(o);
    }
    let o = c.stderr(Stdio::piped()).output().map_err(|e| RpcError::unavailable(format!("cannot run curl: {e}")))?;
    if !o.status.success() {
        return Err(RpcError::unavailable(format!("cannot download {url}: {}", String::from_utf8_lossy(&o.stderr).trim())));
    }
    Ok(o.stdout)
}

/// The manifest: `latest.json`, or a version's own.
pub fn manifest(version: Option<&str>) -> RpcResult<Value> {
    let url = match version {
        Some(v) => format!("{}/download/v{}/regina-core.json", releases_url(), v.trim_start_matches('v')),
        None => format!("{}/latest/download/regina-core.json", releases_url()),
    };
    serde_json::from_slice(&curl(&url, None)?).map_err(|e| RpcError::unavailable(format!("{url}: not a release manifest: {e}")))
}

/// Downloads and checks a release archive for `target`, returns the regina-core binary inside.
pub fn fetch_binary(m: &Value, target: &str, dir: &Path) -> RpcResult<PathBuf> {
    let t = &m["targets"][target];
    let (Some(url), Some(sum)) = (t["url"].as_str(), t["sha256"].as_str()) else {
        return Err(RpcError::new("unsupported", format!("release {} has no build for {target}", m["version"].as_str().unwrap_or("?"))));
    };
    let archive = dir.join(if url.ends_with(".zip") { "release.zip" } else { "release.tar.gz" });
    curl(url, Some(&archive))?;
    let bytes = std::fs::read(&archive).map_err(io)?;
    if regina_proto::direct::hex(&sha2::Sha256::digest(&bytes)) != sum.to_lowercase() {
        return Err(RpcError::new("install_failed", format!("{url}: the checksum does not match the manifest")));
    }
    let st = Command::new("tar").arg("-xf").arg(&archive).arg("-C").arg(dir).status().map_err(io)?;
    if !st.success() {
        return Err(RpcError::new("install_failed", format!("cannot unpack {url}")));
    }
    let bin = dir.join(if target.starts_with("windows") { "regina-core.exe" } else { "regina-core" });
    if !bin.exists() {
        return Err(RpcError::new("install_failed", format!("{url} holds no regina-core")));
    }
    Ok(bin)
}

/// Why this binary must not replace itself (a package manager owns it), if so.
pub fn installed_by(exe: &Path) -> Option<String> {
    let s = exe.to_string_lossy();
    for (pat, who) in [("/Cellar/", "homebrew"), ("/nix/store/", "nix"), ("/mise/installs/", "mise"), ("/usr/bin/", "the system package manager")] {
        if s.contains(pat) {
            return Some(who.into());
        }
    }
    let dir = exe.parent()?;
    #[cfg(unix)]
    let writable = {
        let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
        unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
    };
    #[cfg(windows)]
    let writable = {
        let probe = dir.join(format!(".regina-core.probe.{}", std::process::id()));
        let ok = std::fs::File::create(&probe).is_ok();
        let _ = std::fs::remove_file(&probe);
        ok
    };
    (!writable).then(|| format!("{} is not writable", dir.display()))
}

/// Puts the staged binary in place of the running one. Windows cannot
/// replace a running executable, only rename it: each of `regina-core.exe`
/// and its `rgn.exe` copy moves aside to `.regina-core.old.<pid>.<name>`
/// (deleted by a later update) and gets the new binary.
pub(crate) fn swap_in(staged: &Path, exe: &Path) -> RpcResult<()> {
    #[cfg(windows)]
    {
        let dir = exe.parent().unwrap_or(Path::new("."));
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(".regina-core.old.") {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let mut targets = vec![exe.to_path_buf()];
        for name in ["regina-core.exe", "rgn.exe"] {
            let p = dir.join(name);
            if p.exists() && !targets.iter().any(|t| t.file_name() == p.file_name()) {
                targets.push(p);
            }
        }
        for t in &targets {
            let name = t.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let old = dir.join(format!(".regina-core.old.{}.{name}", std::process::id()));
            std::fs::rename(t, &old).map_err(io)?;
            if let Err(e) = std::fs::copy(staged, t) {
                let _ = std::fs::rename(&old, t);
                let _ = std::fs::remove_file(staged);
                return Err(io(e));
            }
        }
        let _ = std::fs::remove_file(staged);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(staged, exe).map_err(io)
    }
}

pub(crate) fn version_of(bin: &Path) -> RpcResult<String> {
    let o = Command::new(bin).arg("--version").output().map_err(io)?;
    let s = String::from_utf8_lossy(&o.stdout);
    s.split_whitespace().nth(1).filter(|v| v.starts_with(|c: char| c.is_ascii_digit())).map(String::from).ok_or_else(|| io(format!("{} does not run here", bin.display())))
}

pub fn main(ctx: &mut Ctx, rest: &[String]) -> RpcResult<i32> {
    let p = args::parse(rest, &[("version", None, Value), ("from", None, Value), ("force", None, Flag)], false)?;
    no_extra(&p.pos, 0)?;
    if p.value("version").is_some() && p.value("from").is_some() {
        return Err(usage("the argument '--version' cannot be used with '--from'"));
    }
    let exe = std::env::current_exe().map_err(io)?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let was = regina_proto::VERSION.to_string();
    let prog = ctx.prog;
    let now_line = |v: &str| format!("{prog} {v}");
    if let Some(who) = installed_by(&exe) {
        return Err(RpcError::refused(format!("{} is managed by {who}", exe.display())).hint("update it the way it was installed"));
    }
    let tmp = std::env::temp_dir().join(format!("rgn-update-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(io)?;
    let cleanup = || {
        let _ = std::fs::remove_dir_all(&tmp);
    };
    let mut release = None;
    let new_bin = if let Some(from) = p.value("from") {
        PathBuf::from(from)
    } else {
        let m = manifest(None)?;
        let latest = m["version"].as_str().unwrap_or("").to_string();
        if m["generation"].as_u64().unwrap_or(1) != regina_proto::GENERATION && !p.has("force") {
            cleanup();
            return Err(RpcError::new("incompatible", format!("release {latest} speaks protocol generation {}", m["generation"])).hint("--force to take it anyway"));
        }
        let wanted = p.value("version");
        if let Some(w) = wanted
            && version_cmp(&was, w) != std::cmp::Ordering::Less
            && !p.has("force")
        {
            cleanup();
            let v = json!({"release": w, "now": now_line(&was), "updated": false});
            ctx.print(&v, |_| format!("already {was} (at least {w})"));
            return Ok(0);
        }
        if wanted.is_none() && version_cmp(&was, &latest) != std::cmp::Ordering::Less && !p.has("force") {
            cleanup();
            let v = json!({"release": latest, "now": now_line(&was), "updated": false});
            ctx.print(&v, |_| format!("up to date ({was})"));
            return Ok(0);
        }
        let m = match wanted {
            Some(w) if version_cmp(&latest, w) == std::cmp::Ordering::Less => manifest(Some(w))?,
            _ => m,
        };
        release = m["version"].as_str().map(String::from);
        match fetch_binary(&m, &this_target(), &tmp) {
            Ok(b) => b,
            Err(e) => {
                cleanup();
                return Err(e);
            }
        }
    };
    let new_version = version_of(&new_bin)?;
    if version_cmp(&new_version, &was) == std::cmp::Ordering::Less && !p.has("force") {
        cleanup();
        return Err(RpcError::refused(format!("{new_version} is older than this {was}")).hint("--force to go back anyway"));
    }
    let staged = exe.with_file_name(format!(".regina-core.new.{}{}", std::process::id(), std::env::consts::EXE_SUFFIX));
    std::fs::copy(&new_bin, &staged).map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
    }
    if version_of(&staged).ok().as_deref() != Some(new_version.as_str()) {
        let _ = std::fs::remove_file(&staged);
        cleanup();
        return Err(io("the new binary does not run here"));
    }
    swap_in(&staged, &exe)?;
    cleanup();
    // Keep Claude Code and Codex resume hooks installed/up to date on update.
    let _ = Command::new(&exe).arg("__install-hooks").stdin(Stdio::null()).stdout(Stdio::null()).status();
    // A running core takes it with a planned restart. The binary is already
    // swapped: a session whose paths do not resolve here (a socket path over
    // the OS limit) has no core to restart, and the update stands.
    let (mut restarted, mut pid) = (false, Value::Null);
    if let Ok(paths) = ctx.paths()
        && crate::autostart::connect_existing(&paths).is_some()
    {
        let o = Command::new(&exe).args(["server", "restart", "--json"]).stdin(Stdio::null()).stderr(Stdio::inherit()).output().map_err(io)?;
        if o.status.success() {
            restarted = true;
            pid = serde_json::from_slice::<Value>(&o.stdout).map(|v| v["pid"].clone()).unwrap_or(Value::Null);
        }
    }
    let mut v = json!({"path": exe.to_string_lossy(), "was": now_line(&was), "now": now_line(&new_version), "restarted": restarted, "pid": pid});
    if let Some(r) = release {
        v["release"] = r.into();
    }
    ctx.print(&v, |v| format!("updated {} to {}{}", v["path"].as_str().unwrap_or(""), new_version, if restarted { ", core restarted" } else { "" }));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_and_versions() {
        assert_eq!(target_name("Linux", "x86_64"), "linux-x86_64");
        assert_eq!(target_name("Darwin", "arm64"), "macos-aarch64");
        assert_eq!(version_cmp("0.1.40", "0.1.9"), std::cmp::Ordering::Greater);
        assert_eq!(version_cmp("v0.2.0", "0.2.0"), std::cmp::Ordering::Equal);
        assert_eq!(installed_by(Path::new("/opt/homebrew/Cellar/x/bin/regina-core")).as_deref(), Some("homebrew"));
    }

    #[test]
    fn releases_come_over_https_only() {
        for url in [
            "http://example.invalid/regina-core.json",
            "file:///etc/passwd",
            "ftp://example.invalid/x",
            "http://127.0.0.1.example.invalid/x",
            "http://localhost@example.invalid/x",
            "http://127.0.0.1:80@example.invalid/x",
            "http://[::1].example.invalid/x",
        ] {
            let e = curl(url, None).unwrap_err();
            assert!(e.message.contains("https only"), "{url}: {}", e.message);
        }
        for ok in ["https://github.com/patcito/regina/releases/latest/download/regina-core.json", "http://127.0.0.1:8080/good/x", "http://localhost/x", "http://[::1]:9/x"] {
            assert!(release_url_ok(ok), "{ok}");
        }
    }
}
