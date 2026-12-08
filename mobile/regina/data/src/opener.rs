//! Opens a file link in the system's file manager (docs/file-links.md).
//!
//! Exact's `openURL` hands only http, https, mailto and tel (and an app's declared schemes, on
//! Android) to the shell, and never `file:` (its presenter's `requests/open_url.rs`); Exact has no
//! "show in folder" either (checked at the pinned commit: `openURL`, `showFile`, which shows a file of
//! the app's own `app:/` store, and the share sheet). So the data crate, native code in the desktop's
//! process, asks the desktop itself, as it does for the clipboard ([`crate::clipboard`]). The target
//! is always one argument of a program the system ships, never a shell line.
//!
//! - **Linux**: a file is shown selected in its folder through the freedesktop `FileManager1`
//!   `ShowItems` call, a folder opened with its `ShowFolders` (`gdbus`; Dolphin, Nautilus, Nemo, Caja
//!   and Thunar answer it, also for an `sftp://` item, which they mount over SSH through GIO's gvfs
//!   or KIO). Without it, `gio open`, else `xdg-open`, opens the folder. `gio open` alone cannot open
//!   an `sftp://` folder nothing mounted yet ("The specified location is not mounted"), which is why
//!   the file manager is asked first.
//!
//! The Linux desktop also opens the terminal's URLs here ([`open_url`]): Exact's Linux host has no
//! shell for `openURL` (it journals "openURL unsupported on the headless/DRM host" and opens nothing),
//! so a Ctrl+click on `https://…` did nothing there.
//!
//! Every attempt, its exit status and what the program printed go to the links log
//! ([`crate::links_log`]); a failure is the terminal's notice, with what to install when nothing on
//! the system handles the link's scheme.
//! - **macOS**: `open -R` shows a file of this Mac selected in Finder and `open` opens a folder.
//!   Finder does not mount `sftp://`: such a link goes to whatever app registered the scheme
//!   (Cyberduck, ForkLift, Transmit, Mountain Duck), and with none macOS says it cannot open it.
//! - **Windows**: `explorer /select,` shows a local file; an `sftp://` link goes to the registered
//!   handler (WinSCP registers one) through `explorer <url>`.
//!
//! `REGINA_NO_OPEN=1` (the headless tests) opens nothing: the call answers what it would have done.

use std::process::{Command, Stdio};

/// What [`open`] handed to the desktop (the path or the URL), or why it could not. The desktop's
/// own failure, which comes later, shows as the terminal's notice.
pub type Opened = Result<String, String>;

/// Shows `target` in the file manager: a folder (`dir`) opens, a file is selected in its folder
/// when the file manager can, else its folder (`folder`) opens. `target` and `folder` are both
/// absolute local paths or both URLs (`sftp://…`).
pub fn open(target: &str, folder: &str, dir: bool) -> Opened {
    if !openable(target) || !openable(folder) || target.starts_with('/') != folder.starts_with('/') {
        return Err(format!("not a path or a URL: {target:?}"));
    }
    // A local path the core called a folder is checked again here: what is opened as a folder (with
    // the system's default handler) must be one, and a file is only ever shown, never opened.
    let dir = dir && (!target.starts_with('/') || std::path::Path::new(target).is_dir());
    if std::env::var_os("REGINA_NO_OPEN").is_some_and(|v| v == "1") {
        crate::links_log::line(|| format!("open {target:?} (folder {folder:?}, dir {dir}): REGINA_NO_OPEN, nothing started"));
        return Ok(target.to_string());
    }
    // The opener runs off the view's thread: a file manager can take a moment to answer. A failure
    // shows as the terminal's notice.
    let (t, f) = (target.to_string(), folder.to_string());
    let started = std::thread::Builder::new().name("regina-open".into()).spawn(move || {
        if let Err(e) = imp::open(&t, &f, dir) {
            crate::terminal::set_notice(&redact(&e));
        }
    });
    started.map(|_| target.to_string()).map_err(|e| e.to_string())
}

/// Opens a URL the terminal showed (`https://…`, `mailto:…`) with the system's handler, on a desktop
/// whose Exact host cannot (Linux): `None` elsewhere, where the view's `openURL` does it. A `file://`
/// link is a local path, shown in the file manager like a file path ([`open`]), never run.
pub fn open_url(url: &str) -> Option<Opened> {
    if !cfg!(all(target_os = "linux", not(target_os = "android"))) {
        return None;
    }
    // A local file (`file:///a`, `file://localhost/a`): shown in the file manager, never run.
    if let Some(rest) = url.get(..7).filter(|s| s.eq_ignore_ascii_case("file://")).map(|_| &url[7..]) {
        let path = percent_decode(rest.strip_prefix("localhost").unwrap_or(rest));
        if !path.starts_with('/') {
            crate::links_log::line(|| "open-url refused: a file: link on another machine".to_string());
            return Some(Err("Not opening a file: link of another machine".into()));
        }
        let dir = std::path::Path::new(&path).is_dir();
        return Some(open(&path, &regina_app::file_links::parent(&path), dir));
    }
    let scheme = url_scheme(url);
    if !url_openable(url) {
        crate::links_log::line(|| format!("open-url refused {scheme:?}"));
        return Some(Err(if scheme.is_empty() { "Not opening a link with no scheme".into() } else { format!("Not opening a {scheme}: link") }));
    }
    if std::env::var_os("REGINA_NO_OPEN").is_some_and(|v| v == "1") {
        crate::links_log::line(|| format!("open-url {url:?}: REGINA_NO_OPEN, nothing started"));
        return Some(Ok(redact(url)));
    }
    let u = url.to_string();
    let started = std::thread::Builder::new().name("regina-open-url".into()).spawn(move || {
        if let Err(e) = imp::open_url(&u) {
            crate::terminal::set_notice(&redact(&e));
        }
    });
    Some(started.map(|_| redact(url)).map_err(|e| e.to_string()))
}

/// The longest URL handed to an opener: far over any real link, well under the argument limit.
const MAX_URL: usize = 8192;

/// The scheme of `url`, lowercased (RFC 3986: a letter, then letters, digits, `+`, `-`, `.`), or `""`.
fn url_scheme(url: &str) -> String {
    let Some((s, _)) = url.split_once(':') else { return String::new() };
    let mut b = s.bytes();
    let ok = b.next().is_some_and(|c| c.is_ascii_alphabetic()) && b.all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c));
    if ok { s.to_ascii_lowercase() } else { String::new() }
}

/// Whether a URL the terminal showed (plain text, or an OSC 8 link whose target the program chose
/// and the screen does not show) may go to the system's handler: only what Exact's `openURL` takes
/// on the other desktops (`http`, `https`, `mailto`, `tel`; its presenter's `requests/open_url.rs`),
/// so never script or content (`javascript:`, `data:`), never a scheme whose handler takes a host
/// to connect to or a command (`ssh:`, `sftp:`, `smb:`, an app's own scheme). A web link must name a
/// host. No blank or control character (one argument, read as one link), no leading `-`, at most
/// [`MAX_URL`] bytes.
fn url_openable(url: &str) -> bool {
    let scheme = url_scheme(url);
    if url.is_empty() || url.len() > MAX_URL || url.starts_with('-') || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    match scheme.as_str() {
        "http" | "https" => url[scheme.len() + 1..].strip_prefix("//").is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', '?', '#', '@', ':'])),
        "mailto" | "tel" => url.len() > scheme.len() + 1,
        _ => false,
    }
}

/// `text` with what a URL in it may carry as a secret taken out, for the links log and the toasts: a
/// password (`https://user:pw@host` keeps `user:***@`), the query and the fragment (`?…`). Every
/// `scheme://…` and `mailto:`/`tel:` in the text is redacted, up to the next blank or quote.
pub(crate) fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        // The next URL: a `scheme://`, or a `mailto:`/`tel:`.
        let next = [rest.find("://"), find_ci(rest, "mailto:").map(|i| i + 6), find_ci(rest, "tel:").map(|i| i + 3)].into_iter().flatten().min();
        let Some(colon) = next else {
            out.push_str(rest);
            return out;
        };
        let start = rest[..colon].rfind(|c: char| !(c.is_ascii_alphanumeric() || "+-.".contains(c))).map_or(0, |i| i + rest[i..].chars().next().map_or(1, char::len_utf8));
        let end = rest[colon..].find(|c: char| c.is_whitespace() || "\"'`<>".contains(c)).map_or(rest.len(), |i| colon + i);
        out.push_str(&rest[..start]);
        out.push_str(&redact_url(&rest[start..end]));
        rest = &rest[end..];
    }
}

fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    hay.to_ascii_lowercase().find(needle)
}

/// One URL with its password, query and fragment taken out.
fn redact_url(url: &str) -> String {
    let (head, tail) = match url.find(['?', '#']) {
        Some(i) => (&url[..i], "?…"),
        None => (url, ""),
    };
    let head = match head.split_once("://") {
        Some((scheme, after)) => {
            let auth_end = after.find('/').unwrap_or(after.len());
            let (auth, path) = after.split_at(auth_end);
            match auth.rsplit_once('@') {
                Some((user, host)) if user.contains(':') => format!("{scheme}://{}:***@{host}{path}", user.split(':').next().unwrap_or_default()),
                _ => head.to_string(),
            }
        }
        None => head.to_string(),
    };
    format!("{head}{tail}")
}

/// `%XX` escapes of a `file://` URL's path back to bytes (invalid UTF-8 replaced).
pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = if b[i] == b'%' && i + 2 < b.len() { std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) } else { None };
        if let Some(v) = hex {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What may be handed to an opener as its one argument: an absolute path, or a URL with a
/// well-formed, allowed scheme. Never something that starts with `-` (an option to `gio`, `open`
/// or `xdg-open`), never a NUL or a line break.
fn openable(s: &str) -> bool {
    if s.contains(['\0', '\n', '\r']) {
        return false;
    }
    s.starts_with('/') || regina_app::file_links::scheme_of(s).is_some_and(|sc| sc != "file" && regina_app::file_links::scheme_allowed(&sc))
}

/// Runs `program args` (on the opener's thread) and says whether it succeeded; one still running
/// after half a second (the file manager itself) counts as started and is not waited for. The
/// attempt, its exit status and the first line it printed on stderr go to the links log.
#[allow(dead_code)]
fn run(program: &str, args: &[&str]) -> bool {
    run_why(program, args).is_ok()
}

/// [`run`], with why it failed: the program's last stderr line, or how it ended.
#[allow(dead_code)]
fn run_why(program: &str, args: &[&str]) -> Result<(), String> {
    let mut child = match Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            crate::links_log::line(|| format!("run {program} {args:?}: not started ({e})"));
            return Err(format!("{program} is not installed"));
        }
    };
    for _ in 0..20 {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut e, &mut err);
                }
                let last = err.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default().to_string();
                crate::links_log::line(|| format!("run {program} {args:?}: exit {:?} {last:?}", status.code()));
                return if status.success() { Ok(()) } else { Err(if last.is_empty() { format!("{program} exited with {status}") } else { last }) };
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            Err(e) => return Err(e.to_string()),
        }
    }
    // Still running (the opener itself is the file manager): it started. Its stderr is drained so it
    // never blocks on a full pipe.
    crate::links_log::line(|| format!("run {program} {args:?}: still running after 500 ms, taken as started"));
    std::thread::spawn(move || {
        if let Some(mut e) = child.stderr.take() {
            let _ = std::io::copy(&mut e, &mut std::io::sink());
        }
        let _ = child.wait();
    });
    Ok(())
}

/// Runs `program args` and waits up to `timeout_ms` for it to exit, returning `Ok(())` on exit 0
/// or `Err(last_stderr_line)` on failure/timeout (killing a hung child). Used for `gio mount`,
/// where an SSH handshake can take several seconds and must finish before `gio info`.
#[allow(dead_code)]
fn run_wait(program: &str, args: &[&str], timeout_ms: u64) -> Result<(), String> {
    let mut child = match Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            crate::links_log::line(|| format!("run {program} {args:?}: not started ({e})"));
            return Err(format!("{program} is not installed"));
        }
    };
    let steps = (timeout_ms / 25).max(1);
    for _ in 0..steps {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut e, &mut err);
                }
                let last = err.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default().to_string();
                crate::links_log::line(|| format!("run {program} {args:?}: exit {:?} {last:?}", status.code()));
                return if status.success() { Ok(()) } else { Err(if last.is_empty() { format!("{program} exited with {status}") } else { last }) };
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            Err(e) => return Err(e.to_string()),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    crate::links_log::line(|| format!("run {program} {args:?}: timed out after {timeout_ms} ms"));
    Err(format!("{program} timed out"))
}

/// Runs `program args` and returns its stdout when it exits 0 within `timeout_ms`.
#[allow(dead_code)]
fn run_stdout_timeout(program: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let steps = (timeout_ms / 25).max(1);
    for _ in 0..steps {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut s, &mut out);
                }
                return Some(out);
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            Err(_) => return None,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// Runs `program args` and returns its stdout when it exits 0 within 500 ms.
#[allow(dead_code)]
fn run_stdout(program: &str, args: &[&str]) -> Option<String> {
    run_stdout_timeout(program, args, 500)
}

/// Parses the `local path: /run/user/.../gvfs/...` line from `gio info` output.
#[allow(dead_code)]
fn parse_gio_local_path(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("local path:") {
            let path = rest.trim();
            if path.starts_with('/') && !path.contains(['\0', '\n', '\r']) {
                return Some(path.to_string());
            }
        }
    }
    None
}

/// Validates a `.desktop` application id returned by `xdg-mime` or `gio mime`: a non-empty stem
/// followed by `.desktop`, restricted to `[A-Za-z0-9._-]`, with no leading `-` and no `..`.
#[allow(dead_code)]
fn parse_desktop_id(raw: &str) -> Option<String> {
    let id = raw.trim();
    let stem = id.strip_suffix(".desktop")?;
    if stem.is_empty()
        || id.starts_with('-')
        || id.contains("..")
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return None;
    }
    Some(id.to_string())
}

/// Reads the default `.desktop` id from `gio mime inode/directory`'s first line
/// (`Default application for 'inode/directory': folio.desktop`).
#[allow(dead_code)]
fn parse_gio_mime_default(output: &str) -> Option<String> {
    let first = output.lines().find(|l| !l.trim().is_empty())?;
    let (_, rhs) = first.rsplit_once(':')?;
    parse_desktop_id(rhs)
}

/// The default file manager's `.desktop` id on Linux (`xdg-mime`, else `gio mime` for `inode/directory`).
#[allow(dead_code)]
fn default_file_manager() -> Option<String> {
    if let Some(out) = run_stdout("xdg-mime", &["query", "default", "inode/directory"]) {
        if let Some(id) = parse_desktop_id(&out) {
            return Some(id);
        }
    }
    run_stdout("gio", &["mime", "inode/directory"]).and_then(|out| parse_gio_mime_default(&out))
}

/// What to tell the person when nothing on this system opened `url`: for an `sftp://` link, the
/// package that teaches the file manager SSH.
#[allow(dead_code)]
fn failed_hint(url: &str, why: &str) -> String {
    let scheme = url.split_once("://").map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
    match scheme.as_str() {
        "sftp" | "ssh" | "fish" => format!(
            "No file manager opened {url} ({why}). Install gvfs (Arch, Fedora) or gvfs-backends (Debian, Ubuntu) for Nautilus, Nemo, Caja and Thunar, or kio-extras for Dolphin, or set a File Manager Link in Settings > Terminal"
        ),
        "" => format!("No file manager opened {url} ({why})"),
        _ => format!("Nothing opened {url} ({why}): set a default app for {scheme} links (xdg-settings)"),
    }
}

/// The `file://` URI of a local path, for `ShowItems`.
#[allow(dead_code)]
fn file_uri(path: &str) -> String {
    format!("file://{}", regina_app::file_links::encode_path(path))
}

/// `['item']`, the GVariant text of a one-string array (`ShowItems`' first argument through gdbus):
/// a `\` and a `'` in it are escaped, and a control character cannot occur (URIs are percent-encoded).
#[allow(dead_code)]
fn gvariant_strv(item: &str) -> String {
    format!("['{}']", item.replace('\\', "\\\\").replace('\'', "\\'"))
}

#[cfg(all(target_os = "linux", not(target_os = "android")))]
mod imp {
    use super::*;

    /// Calls `org.freedesktop.FileManager1.ShowFolders` or `ShowItems` via `gdbus`.
    fn file_manager1(uri: &str, dir: bool) -> bool {
        let items = gvariant_strv(uri);
        let method = if dir { "org.freedesktop.FileManager1.ShowFolders" } else { "org.freedesktop.FileManager1.ShowItems" };
        run("gdbus", &["call", "--session", "--dest", "org.freedesktop.FileManager1", "--object-path", "/org/freedesktop/FileManager1", "--method", method, &items, ""])
    }

    /// Opens a local path (on disk or via a GVfs FUSE mount): `FileManager1` with `file://…` first
    /// (selecting a file with `ShowItems`, opening a folder with `ShowFolders`), then `gio open`,
    /// then `xdg-open` on the folder.
    fn open_local(target: &str, folder: &str, dir: bool) -> Opened {
        if file_manager1(&file_uri(target), dir) {
            return Ok(target.to_string());
        }
        let at = if dir { target } else { folder };
        // What `gio open` and `xdg-open` get is a folder, never a file (they would open it with its
        // default app): checked on disk.
        if !std::path::Path::new(at).is_dir() {
            return Err(format!("No file manager opened {target}: {at} is not a folder here"));
        }
        // `--`: whatever follows is the location, never an option (GLib's option parser stops there).
        let gio = run_why("gio", &["open", "--", at]);
        if gio.is_ok() {
            return Ok(at.to_string());
        }
        if let Err(why) = run_why("xdg-open", &[at]) {
            let why = gio.err().filter(|g| !g.is_empty()).unwrap_or(why);
            return Err(format!("No file manager opened {at} ({why})"));
        }
        Ok(at.to_string())
    }

    /// Mounts a remote GVfs location (`sftp://…`), waiting up to 8 s for the SSH handshake to finish.
    /// Exit 0 or an "already mounted" message both mean the mount is ready.
    fn gio_mount(uri: &str) -> Result<(), String> {
        match run_wait("gio", &["mount", "--", uri], 8_000) {
            Ok(()) => Ok(()),
            Err(why) if why.to_ascii_lowercase().contains("already mounted") => Ok(()),
            Err(why) => Err(why),
        }
    }

    /// Resolves a mounted GVfs URI to its local FUSE path (`/run/user/…/gvfs/…`) via `gio info`.
    fn gio_local_path(uri: &str) -> Option<String> {
        let out = run_stdout_timeout("gio", &["info", "--", uri], 2_000)?;
        let local = parse_gio_local_path(&out)?;
        std::path::Path::new(&local).exists().then_some(local)
    }

    pub fn open(target: &str, folder: &str, dir: bool) -> Opened {
        if target.starts_with('/') {
            return open_local(target, folder, dir);
        }
        let at = if dir { target } else { folder };
        // Remote URI (e.g. `sftp://…`): some FileManager1 implementations (such as Folio) only
        // accept local `file://` URLs and silently return D-Bus success without opening a window
        // when handed an `sftp://` URI. Mount via GVfs first and resolve the local FUSE path so
        // FileManager1 / gio / xdg-open receive a real local `file://` path (including `ShowItems`
        // selection for a remote file).
        let mount_err = gio_mount(at).err();
        let resolved = gio_local_path(target)
            .map(|p| (p, dir))
            .or_else(|| (!dir).then(|| gio_local_path(at).map(|p| (p, true))).flatten());
        if let Some((local, local_dir)) = resolved {
            let local_dir = local_dir && std::path::Path::new(&local).is_dir();
            let local_folder = if local_dir { local.clone() } else { regina_app::file_links::parent(&local) };
            crate::links_log::line(|| format!("gvfs local path for {target:?}: {local:?} (dir {local_dir})"));
            if open_local(&local, &local_folder, local_dir).is_ok() {
                return Ok(target.to_string());
            }
        }
        // Fallback when GVfs FUSE is unavailable (e.g. KDE KIO without gvfs-fuse):
        // try `gio open`, then FileManager1 with the remote URI, then the default file manager
        // directly via `gtk-launch`, then `xdg-open`.
        let gio = run_why("gio", &["open", "--", at]);
        if gio.is_ok() {
            return Ok(at.to_string());
        }
        if file_manager1(target, dir) {
            return Ok(target.to_string());
        }
        if let Some(desktop_id) = default_file_manager() {
            if run("gtk-launch", &["--", &desktop_id, at]) {
                return Ok(at.to_string());
            }
        }
        if let Err(why) = run_why("xdg-open", &[at]) {
            let why = gio
                .err()
                .filter(|g| !g.is_empty())
                .or(mount_err)
                .unwrap_or(why);
            return Err(failed_hint(at, &why));
        }
        Ok(at.to_string())
    }

    /// A URL with the system's handler for its scheme: `gio open`, else `xdg-open`.
    pub fn open_url(url: &str) -> Result<(), String> {
        // `--` for gio; xdg-open (a shell script) refuses `--` itself, and a URL here never starts
        // with `-` ([`url_openable`]).
        let gio = run_why("gio", &["open", "--", url]);
        if gio.is_ok() {
            return Ok(());
        }
        run_why("xdg-open", &[url]).map_err(|why| failed_hint(url, &gio.err().filter(|g| !g.is_empty()).unwrap_or(why)))
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    pub fn open(target: &str, folder: &str, dir: bool) -> Opened {
        if !dir && target.starts_with('/') && run("open", &["-R", target]) {
            return Ok(target.to_string());
        }
        let at = if dir || target.starts_with('/') { if dir { target } else { folder } } else { target };
        if run("open", &[at]) {
            return Ok(at.to_string());
        }
        // A folder URL nothing handles: the file's own.
        if at != folder && run("open", &[folder]) {
            return Ok(folder.to_string());
        }
        Err(format!("macOS has no app for {}", at.split(':').next().unwrap_or("this link")))
    }

    #[allow(dead_code)]
    pub fn open_url(url: &str) -> Result<(), String> {
        if run("open", &[url]) { Ok(()) } else { Err(failed_hint(url, "open failed")) }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;

    pub fn open(target: &str, folder: &str, dir: bool) -> Opened {
        if target.contains("://") {
            // The registered handler of the scheme (explorer hands a URL to it).
            let at = if dir { target } else { folder };
            return run_why("explorer.exe", &[at])
                .map(|()| at.to_string())
                .map_err(|why| format!("Windows has no app for {} ({why})", at.split(':').next().unwrap_or("this link")));
        }
        let native = target.replace('/', "\\");
        if dir {
            run("explorer.exe", &[&native]);
            return Ok(target.to_string());
        }
        // explorer answers 1 even when it worked: started is enough.
        run("explorer.exe", &[&format!("/select,{native}")]);
        Ok(target.to_string())
    }

    #[allow(dead_code)]
    pub fn open_url(url: &str) -> Result<(), String> {
        run("explorer.exe", &[url]);
        Ok(())
    }
}

#[cfg(not(any(all(target_os = "linux", not(target_os = "android")), target_os = "macos", target_os = "windows")))]
mod imp {
    use super::*;

    pub fn open(_target: &str, _folder: &str, _dir: bool) -> Opened {
        Err("this device has no file manager to open".into())
    }

    #[allow(dead_code)]
    pub fn open_url(_url: &str) -> Result<(), String> {
        Err("this device opens links itself".into())
    }
}

#[cfg(test)]
mod tests {
    /// The program gets its arguments as they are, never through a shell: `;`, `$( )` and a line
    /// break in a path are bytes of the path (`test -e` finds no such file), not commands.
    #[cfg(unix)]
    #[test]
    fn the_opener_runs_no_shell() {
        assert!(super::run("test", &["-n", "x"]), "the program runs");
        for path in ["/nonexistent;true", "/nonexistent$(true)", "/nonexistent\ntrue", "/nonexistent || true"] {
            assert!(!super::run("test", &["-e", path]), "{path:?} reached a shell");
        }
    }

    #[test]
    fn only_paths_and_urls_are_opened_and_tests_open_nothing() {
        // Set first: a check that wrongly let something through must still start nothing.
        // SAFETY: tests of this module only read it.
        unsafe { std::env::set_var("REGINA_NO_OPEN", "1") };
        assert!(super::open("relative/x", "relative", false).is_err());
        assert!(super::open("/a\0b", "/a", false).is_err());
        // Nothing that an opener would read as an option, run as script, or that is no URL at all.
        for bad in ["-x", "--help", "-a://b", "1x://b", "javascript://x/%0Aalert(1)", "JAVASCRIPT://x", "data://x", "file:///etc/x", " sftp://h/a", "sftp://h/a\nb"] {
            assert!(super::open(bad, bad, false).is_err(), "{bad:?}");
        }
        assert!(super::open("/a", "sftp://h/", false).is_err(), "a target and its folder are both paths or both URLs");
        assert!(super::open("sftp://h/a", "-x", false).is_err(), "the folder is checked too");
        assert_eq!(super::open("sftp://u@h/a%20b.txt", "sftp://u@h/", false), Ok("sftp://u@h/a%20b.txt".into()));
        assert_eq!(super::open("fish://h/a", "fish://h/", true), Ok("fish://h/a".into()));
        assert_eq!(super::open("/", "/", true), Ok("/".into()));
        assert_eq!(super::file_uri("/a b/c"), "file:///a%20b/c");
        assert_eq!(super::file_uri("/it's"), "file:///it's", "a quote is escaped for gdbus, not here");
        assert_eq!(super::gvariant_strv("file:///it's\\x"), "['file:///it\\'s\\\\x']");
    }

    /// The Linux desktop opens a terminal's URL itself (Exact's Linux host has no openURL); elsewhere the
    /// view's openURL does. Only ordinary links; a `file://` one is shown in the file manager, never run.
    #[test]
    fn urls_open_here_on_linux_and_only_ordinary_ones() {
        // SAFETY: tests of this module only read it.
        unsafe { std::env::set_var("REGINA_NO_OPEN", "1") };
        let linux = cfg!(all(target_os = "linux", not(target_os = "android")));
        let got = super::open_url("https://example.com/a?b=1");
        // What it says it opens never shows the query (where a token travels).
        assert_eq!(got, linux.then(|| Ok("https://example.com/a?…".to_string())));
        if linux {
            for bad in [
                "javascript:alert(1)",
                "JavaScript:alert(1)",
                "data:text/html,x",
                "vbscript:x",
                "-x://y",
                "--help",
                "https://a/\nb",
                "https://a/\0b",
                "https://a/ b",
                "https://a/\tb",
                "https://a/\u{1b}]8;;x",
                "ssh://-oProxyCommand=sh/x",
                "ssh://host",
                "sftp://h/a",
                "smb://h/share",
                "magnet:?xt=urn:btih:x",
                "ftp://h/x",
                "news:comp.lang",
                "vscode://file/x",
                "steam://run/1",
                "x-scheme-handler/http:x",
                "https:",
                "https:/a",
                "https://",
                "https:///etc/passwd",
                "https://@h/",
                "mailto:",
                "file://otherhost/etc/passwd",
                "/etc/passwd",
                "",
            ] {
                assert!(super::open_url(bad).unwrap().is_err(), "{bad:?}");
            }
            let long = format!("https://example.com/{}", "a".repeat(super::MAX_URL));
            assert!(super::open_url(&long).unwrap().is_err(), "a URL over the limit");
            for good in ["https://example.com", "HTTP://example.com/a", "https://[2001:db8::1]:8443/x", "https://user@example.com/", "https://bücher.example/ä", "tel:+15551234"] {
                assert!(super::open_url(good).unwrap().is_ok(), "{good:?}");
            }
            assert_eq!(super::open_url("mailto:a@example.com"), Some(Ok("mailto:a@example.com".into())));
            assert_eq!(super::open_url("file:///tmp/a%20b.txt"), Some(Ok("/tmp/a b.txt".into())), "a local file is shown, not opened");
            assert_eq!(super::open_url("FILE://localhost/tmp/x"), Some(Ok("/tmp/x".into())));
            assert!(super::open_url("file:///tmp/a%0Ab").unwrap().is_err(), "a line break decoded from the path");
        }
        assert_eq!(super::percent_decode("/a%20b/%C3%A9%zz%"), "/a b/é%zz%");
    }

    /// The links log and the toasts never carry a URL's password, query or fragment.
    #[test]
    fn urls_are_redacted_for_the_log_and_the_toasts() {
        let r = super::redact;
        assert_eq!(r("open \"https://example.com/cb?code=SECRET&state=1#frag\" now"), "open \"https://example.com/cb?…\" now");
        assert_eq!(r("https://bob:hunter2@example.com/x"), "https://bob:***@example.com/x");
        assert_eq!(r("[\"open\", \"--\", \"https://u:p@h/a?t=1\"]"), "[\"open\", \"--\", \"https://u:***@h/a?…\"]");
        assert_eq!(r("sftp://pat@box/home/pat/a b"), "sftp://pat@box/home/pat/a b", "a user is no secret, a path is kept");
        assert_eq!(r("mailto:a@example.com?subject=x"), "mailto:a@example.com?…");
        assert_eq!(r("gio: HTTPS://h/?k=v: not found"), "gio: HTTPS://h/?… not found");
        assert_eq!(r("é→https://h/?k=v"), "é→https://h/?…", "a URL right after a wide character");
        assert_eq!(r("no link here: a://"), "no link here: a://");
        assert_eq!(r("/home/pat/x?y"), "/home/pat/x?y", "a path is not a URL");
        assert!(!r(&super::failed_hint("https://h/a?token=abc", "gio: https://h/a?token=abc: nope")).contains("abc"));
    }

    /// What the person is told when nothing handles an sftp:// link: what to install.
    #[test]
    fn a_failed_sftp_link_says_what_to_install() {
        let m = super::failed_hint("sftp://pat@box/home/pat/x/", "The specified location is not mounted");
        assert!(m.contains("gvfs (Arch, Fedora)") && m.contains("gvfs-backends (Debian, Ubuntu)") && m.contains("kio-extras") && m.contains("not mounted"), "{m}");
        assert!(!m.contains("gvfs-sftp"), "no such package: Arch's sftp backend is in gvfs itself");
        assert!(super::failed_hint("https://a/", "no").contains("xdg-settings"));
    }

    /// End to end on Linux with stub openers on PATH that only log their arguments (nothing real is
    /// started): a remote `sftp://` link mounts via `gio mount`, resolves its GVfs `local path:` via
    /// `gio info`, and opens that local `file://` path through `FileManager1` (so Folio and other
    /// local-only `FileManager1` implementations open it and select remote files); already-mounted
    /// locations work too; without a GVfs local path, falls back to `gio open`, `FileManager1`,
    /// `gtk-launch -- <default_file_manager>`, and `xdg-open`.
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    fn the_linux_chain_with_stub_openers() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("regina-stub-openers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gvfs_shots = dir.join("gvfs").join("sftp:host=box,user=pat").join("home/pat/shots");
        std::fs::create_dir_all(&gvfs_shots).unwrap();
        let gvfs_file = gvfs_shots.join("a.png");
        std::fs::write(&gvfs_file, b"png").unwrap();
        let log = dir.join("argv.log");
        let stub = |name: &str, code: i32, err: &str| {
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\necho '{err}' >&2\nexit {code}\n", log.display())).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: only this test runs gdbus, gio, xdg-mime, gtk-launch and xdg-open.
        unsafe { std::env::set_var("PATH", format!("{}:{path}", dir.display())) };
        let read = || std::fs::read_to_string(&log).unwrap_or_default();

        // 1. Remote sftp:// folder & file with GVfs FUSE mount: mounts via `gio mount`, resolves
        // `local path:` via `gio info`, and calls FileManager1 with `file://…/gvfs/…` (never raw `sftp://`).
        stub("gdbus", 0, "");
        stub("xdg-open", 4, "xdg-open: no method available");
        let gio_gvfs = dir.join("gio");
        std::fs::write(
            &gio_gvfs,
            format!(
                "#!/bin/sh\necho \"gio $*\" >> '{}'\ncase \"$1\" in\n  mount) exit 0 ;;\n  info)\n    case \"$3\" in\n      */a.png) echo 'display name: a.png'; echo 'local path: {}'; exit 0 ;;\n      *) echo 'display name: shots'; echo 'local path: {}'; exit 0 ;;\n    esac ;;\n  *) echo 'gio: not mounted' >&2; exit 2 ;;\nesac\n",
                log.display(),
                gvfs_file.display(),
                gvfs_shots.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gio_gvfs, std::fs::Permissions::from_mode(0o755)).unwrap();

        let before = read();
        assert_eq!(super::imp::open("sftp://pat@box/home/pat/shots/", "sftp://pat@box/home/pat/", true), Ok("sftp://pat@box/home/pat/shots/".into()));
        let after = read()[before.len()..].to_string();
        assert!(after.contains("gio mount -- sftp://pat@box/home/pat/shots/"), "{after}");
        assert!(after.contains(&format!("org.freedesktop.FileManager1.ShowFolders ['file://{}']", gvfs_shots.display())), "{after}");
        assert!(!after.contains("ShowFolders ['sftp://"), "must pass local file:// URI to FileManager1, not raw sftp://: {after}");

        let before = read();
        assert_eq!(super::imp::open("sftp://pat@box/home/pat/shots/a.png", "sftp://pat@box/home/pat/shots/", false), Ok("sftp://pat@box/home/pat/shots/a.png".into()));
        let after = read()[before.len()..].to_string();
        assert!(after.contains(&format!("org.freedesktop.FileManager1.ShowItems ['file://{}']", gvfs_file.display())), "{after}");
        assert!(!after.contains("ShowItems ['sftp://"), "{after}");

        // 2. Works when `gio mount` exits non-zero with "Location is already mounted".
        std::fs::write(
            &gio_gvfs,
            format!(
                "#!/bin/sh\necho \"gio $*\" >> '{}'\ncase \"$1\" in\n  mount) echo 'gio: sftp://pat@box/home/pat/shots/: Location is already mounted' >&2; exit 1 ;;\n  info) echo 'local path: {}'; exit 0 ;;\n  *) exit 2 ;;\nesac\n",
                log.display(),
                gvfs_shots.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gio_gvfs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let before = read();
        assert_eq!(super::imp::open("sftp://pat@box/home/pat/shots/", "sftp://pat@box/home/pat/", true), Ok("sftp://pat@box/home/pat/shots/".into()));
        let after = read()[before.len()..].to_string();
        assert!(after.contains(&format!("ShowFolders ['file://{}']", gvfs_shots.display())), "{after}");

        // 3. Fallback when `gio info` has no `local path:` (e.g. KDE KIO without gvfs-fuse):
        // FileManager1 answers with the raw sftp:// URI.
        stub("gio", 2, "gio: sftp://pat@box/home/pat/shots/: The specified location is not mounted");
        let before = read();
        assert_eq!(super::imp::open("sftp://pat@box/home/pat/shots/", "sftp://pat@box/home/pat/", true), Ok("sftp://pat@box/home/pat/shots/".into()));
        let after = read()[before.len()..].to_string();
        assert!(after.contains("org.freedesktop.FileManager1.ShowFolders ['sftp://pat@box/home/pat/shots/']"), "{after}");

        // 4. No GVfs local path, no FileManager1 on the bus, nothing mounts or launches:
        // returns gio's own words and what to install.
        stub("gdbus", 1, "Error: GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown");
        stub("xdg-mime", 1, "");
        stub("gtk-launch", 1, "not found");
        let e = super::imp::open("sftp://pat@box/home/pat/shots/", "sftp://pat@box/home/pat/", true).unwrap_err();
        assert!(e.contains("not mounted") && e.contains("gvfs") && e.contains("kio-extras"), "{e}");
        assert!(read().contains("gio open -- sftp://pat@box/home/pat/shots/") && read().contains("xdg-open sftp://pat@box/home/pat/shots/"), "{}", read());

        // 5. No GVfs local path, no FileManager1: default file manager opens via `gtk-launch -- <id> <uri>`.
        let xdg_mime = dir.join("xdg-mime");
        std::fs::write(&xdg_mime, format!("#!/bin/sh\necho \"xdg-mime $*\" >> '{}'\necho 'folio.desktop'\nexit 0\n", log.display())).unwrap();
        std::fs::set_permissions(&xdg_mime, std::fs::Permissions::from_mode(0o755)).unwrap();
        stub("gtk-launch", 0, "");
        let before = read();
        assert_eq!(super::imp::open("sftp://pat@box/home/pat/shots/", "sftp://pat@box/home/pat/", true), Ok("sftp://pat@box/home/pat/shots/".into()));
        let after = read()[before.len()..].to_string();
        assert!(after.contains("gtk-launch -- folio.desktop sftp://pat@box/home/pat/shots/"), "{after}");

        // 6. Parsers for `gio info` local path and `.desktop` ids.
        assert_eq!(
            super::parse_gio_local_path("display name: shots\nlocal path: /run/user/1000/gvfs/sftp:host=box/home/pat/shots\n"),
            Some("/run/user/1000/gvfs/sftp:host=box/home/pat/shots".into())
        );
        assert_eq!(super::parse_gio_local_path("display name: shots\nuri: sftp://box/x\n"), None);
        assert_eq!(super::parse_gio_local_path("local path: relative/path\n"), None);
        assert_eq!(super::parse_desktop_id("folio.desktop\n"), Some("folio.desktop".into()));
        assert_eq!(super::parse_gio_mime_default("Default application for 'inode/directory': org.gnome.Nautilus.desktop\nRegistered applications:\n"), Some("org.gnome.Nautilus.desktop".into()));
        for bad in ["", ".desktop", "-x.desktop", "../evil.desktop", "a/b.desktop", "folio", "a b.desktop", "a$b.desktop"] {
            assert_eq!(super::parse_desktop_id(bad), None, "{bad:?}");
        }

        // 7. A local file whose folder is no folder (a hostile `/home/u/run.sh/x`): nothing gets the
        // `run.sh` to open, only the file manager's ShowItems was asked.
        let file = dir.join("run.sh");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        let before = read();
        let target = format!("{}/x", file.display());
        let e = super::imp::open(&target, &file.display().to_string(), false).unwrap_err();
        assert!(e.contains("is not a folder"), "{e}");
        let after = read()[before.len()..].to_string();
        assert!(after.contains("ShowItems") && !after.contains("gio ") && !after.contains("xdg-open"), "{after}");

        // 8. A URL: gio open, after `--`.
        stub("gio", 0, "");
        assert_eq!(super::imp::open_url("https://example.com/a"), Ok(()));
        assert!(read().contains("gio open -- https://example.com/a"), "{}", read());
        unsafe { std::env::set_var("PATH", path) };
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A program's failure is its own words (the last stderr line), and one that is not installed says so.
    #[cfg(unix)]
    #[test]
    fn a_failed_opener_says_why() {
        assert_eq!(super::run_why("sh", &["-c", "echo first >&2; echo 'gio: x: not mounted' >&2; exit 2"]), Err("gio: x: not mounted".into()));
        assert_eq!(super::run_why("regina-no-such-opener", &[]), Err("regina-no-such-opener is not installed".into()));
        assert!(super::run_why("true", &[]).is_ok());
    }
}
