//! What differs between Unix (Linux, macOS) and Windows, behind one small
//! surface: connections, terminals, process trees, the console, files.
//! Everything above it is shared.

mod session;
pub use session::{LoginSession, holder_current};

mod ports;
pub use ports::listening;

mod login;
pub use login::{LoginEntry, login_end, login_start};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(unix)]
mod unix_resume;
#[cfg(unix)]
pub(crate) use unix_resume::*;
#[cfg(windows)]
mod windows_resume;
#[cfg(windows)]
pub(crate) use windows_resume::*;

pub(crate) struct ResumeProcess {
    pub identity: crate::resume::Identity,
    pub parent: u32,
    pub user: String,
}

pub(crate) enum ProcessState {
    Alive(ResumeProcess),
    Gone,
    Unknown,
}

pub(crate) fn resume_env(key: &std::ffi::OsStr) -> bool {
    environment_key_eq(key, crate::resume::TOKEN)
}

pub(crate) fn resume_executable() -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    if exe.is_file() {
        return Ok(exe);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Some(path) = exe.as_os_str().as_bytes().strip_suffix(b" (deleted)") {
            let path = std::path::Path::new(std::ffi::OsStr::from_bytes(path));
            if path.is_file() {
                return Ok(path.to_path_buf());
            }
        }
    }
    Err(std::io::ErrorKind::NotFound.into())
}

#[cfg(target_os = "linux")]
mod linux_login;
#[cfg(target_os = "linux")]
pub mod systemd;

/// Only a new SSH-started Linux core imports login settings; holders inherit the core.
#[allow(unused_variables)]
pub fn core_environment(cmd: &mut std::process::Command, state: &std::path::Path) {
    #[cfg(target_os = "linux")]
    linux_login::apply(cmd, state);
}

#[cfg(target_os = "macos")]
mod macos_appkit;
#[cfg(target_os = "macos")]
mod macos_bundle;
#[cfg(target_os = "macos")]
mod macos_launchd;
#[cfg(target_os = "macos")]
mod macos_responsibility;
#[cfg(target_os = "macos")]
mod macos_session;
#[cfg(target_os = "macos")]
mod macos_shutdown;

/// Whether this core's systemd user manager stays alive after the last logout,
/// and the account an administrator can enable lingering for.
pub fn logout_linger() -> (Option<bool>, Option<String>) {
    #[cfg(target_os = "linux")]
    {
        systemd::logout_linger()
    }
    #[cfg(not(target_os = "linux"))]
    {
        (None, None)
    }
}

/// The names the CLI answers to on PATH: [`crate::CLI`], then the name it had
/// before ([`crate::LEGACY_CLI`]), which scripts and other machines still call.
pub const CLI_NAMES: [&str; 2] = [crate::CLI, crate::LEGACY_CLI];

/// The files a folder on PATH can hold for the CLI name `name`, the first
/// being the one [`cli_dir`] writes. Windows: a `.cmd` shim, since a copy of
/// the binary would not find the ConPTY files beside the real one.
pub fn cli_files(name: &str) -> Vec<String> {
    if cfg!(windows) { vec![format!("{name}.cmd"), format!("{name}.exe")] } else { vec![name.into()] }
}

/// What `dir` holds under the CLI name `name`: None when nothing the shell
/// runs, else whether every such file runs a herdr-core. Either name can
/// belong to another program (some window managers ship an `hc`, and any
/// program may be called `rgn`), and one of those must not count as the CLI
/// being there.
pub fn cli_named(dir: &std::path::Path, name: &str) -> Option<bool> {
    let found: Vec<std::path::PathBuf> = cli_files(name)
        .iter()
        .map(|file| dir.join(file))
        .filter(|path| {
            let Ok(meta) = std::fs::metadata(path) else { return false };
            #[cfg(unix)]
            {
                meta.is_file() && unix::is_executable(path)
            }
            #[cfg(windows)]
            {
                meta.is_file()
            }
        })
        .collect();
    (!found.is_empty()).then(|| found.iter().all(|path| runs_a_core(path)))
}

/// Whether `dir` has a CLI called `name` the shell can run, and it is a
/// herdr-core (see [`cli_named`]).
pub fn has_cli_named(dir: &std::path::Path, name: &str) -> bool {
    cli_named(dir, name) == Some(true)
}

/// Whether the file at `path` runs a herdr-core: a link to a file of that
/// name (every installer and package links the CLI that way), or on Windows
/// a hard link to the `herdr-core.exe` beside it or [`cli_dir`]'s shim.
/// Anything else (a real binary of that name) is another program. Checked
/// without running it: this is asked for every terminal started.
fn runs_a_core(path: &std::path::Path) -> bool {
    let core = format!("herdr-core{}", std::env::consts::EXE_SUFFIX);
    let real = path.canonicalize().ok();
    if real.as_deref().and_then(std::path::Path::file_name).is_some_and(|n| n.eq_ignore_ascii_case(&core))
        || real
            .is_some_and(|real| std::env::current_exe().and_then(|exe| exe.canonicalize()).is_ok_and(|exe| exe == real))
    {
        return true;
    }
    #[cfg(windows)]
    {
        let is = |ext: &str| path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext));
        if is("cmd") {
            return std::fs::read_to_string(path).ok().as_deref() == Some(windows::HC_SHIM);
        }
        if is("exe")
            && let (Some(dir), Ok(meta)) = (path.parent(), std::fs::metadata(path))
            && let Ok(beside) = std::fs::metadata(dir.join(&core))
        {
            return file_identity(&meta) == file_identity(&beside);
        }
    }
    false
}

/// A folder where every name in [`CLI_NAMES`] runs this build: its own folder
/// when that has them all, else `<state>/bin`, holding a link to it per name
/// (Unix) or a `.cmd` per name that runs it (Windows). An install from before
/// the rename has only `hc` beside the binary: its terminals get both names
/// from `<state>/bin`.
pub fn cli_dir(exe: &std::path::Path, state: &std::path::Path) -> Option<std::path::PathBuf> {
    let dir = exe.parent()?;
    let named = |name: &str| exe.file_name().is_some_and(|n| cli_files(name).iter().any(|f| n == f.as_str()));
    if CLI_NAMES.iter().all(|name| named(name) || has_cli_named(dir, name)) {
        return Some(dir.into());
    }
    let bin = state.join("bin");
    for name in CLI_NAMES {
        let shim = bin.join(&cli_files(name)[0]);
        #[cfg(unix)]
        let current = std::fs::read_link(&shim).ok().as_deref() == Some(exe);
        #[cfg(windows)]
        let current = std::fs::read_to_string(&shim).ok().as_deref() == Some(windows::HC_SHIM);
        if !current {
            std::fs::create_dir_all(&bin).ok()?;
            let tmp = bin.join(format!(".hc-{}", random_hex()));
            #[cfg(unix)]
            std::os::unix::fs::symlink(exe, &tmp).ok()?;
            #[cfg(windows)]
            std::fs::write(&tmp, windows::HC_SHIM).ok()?;
            std::fs::rename(&tmp, &shim).inspect_err(|_| drop(std::fs::remove_file(&tmp))).ok()?;
        }
    }
    Some(bin)
}

/// After `exe` was swapped in by an update: a folder an older installer set
/// up with only `hc` linked to it gets [`crate::CLI`] too, the same kind of
/// link. Never replaces a file that is there; best effort.
pub fn link_cli_beside(exe: &std::path::Path) {
    let Some(dir) = exe.parent() else { return };
    let same = |path: &std::path::Path| path.canonicalize().ok().as_deref() == Some(exe);
    for (old, new) in cli_files(crate::LEGACY_CLI).iter().zip(cli_files(crate::CLI)) {
        let (old, new) = (dir.join(old), dir.join(new));
        if std::fs::symlink_metadata(&new).is_ok() || !same(&old) {
            continue;
        }
        #[cfg(unix)]
        let _ = match std::fs::read_link(&old) {
            Ok(target) => std::os::unix::fs::symlink(target, &new),
            Err(_) => std::fs::hard_link(exe, &new),
        };
        #[cfg(windows)]
        let _ = std::fs::hard_link(exe, &new);
    }
}

#[cfg(all(test, unix))]
mod cli_tests {
    use std::os::unix::fs::PermissionsExt;

    fn root(what: &str) -> std::path::PathBuf {
        let root = crate::test_tmp().join(format!("hc-{what}-{}", super::random_hex()));
        std::fs::create_dir_all(root.join("bin")).unwrap();
        root
    }

    fn executable(path: &std::path::Path) {
        std::fs::write(path, "").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn cli_dir_is_the_builds_folder_when_it_has_both_names_else_links_under_state() {
        let root = root("dir");
        let (bin, state) = (root.join("bin"), root.join("state"));
        let exe = bin.join("herdr-core");
        executable(&exe);
        let shim = super::cli_dir(&exe, &state).unwrap();
        assert_eq!(shim, state.join("bin"));
        assert_eq!(std::fs::read_link(shim.join("rgn")).unwrap(), exe);
        assert_eq!(std::fs::read_link(shim.join("hc")).unwrap(), exe, "the old name too");
        // A plain file called rgn that can't run is no rgn.
        std::fs::write(bin.join("rgn"), "").unwrap();
        assert_eq!(super::cli_named(&bin, "rgn"), None);
        assert_eq!(super::cli_dir(&exe, &state).unwrap(), state.join("bin"));
        // One that runs but is another program (a script called rgn, a window manager's hc) is not ours.
        std::fs::set_permissions(bin.join("rgn"), std::fs::Permissions::from_mode(0o755)).unwrap();
        executable(&bin.join("hc"));
        assert_eq!(super::cli_named(&bin, "rgn"), Some(false));
        assert!(!super::has_cli_named(&bin, "rgn"));
        assert_eq!(super::cli_dir(&exe, &state).unwrap(), state.join("bin"), "other programs' rgn and hc");
        // Links to the core, as installers and packages make them.
        std::fs::remove_file(bin.join("rgn")).unwrap();
        std::os::unix::fs::symlink("herdr-core", bin.join("rgn")).unwrap();
        assert!(super::has_cli_named(&bin, "rgn"));
        assert_eq!(super::cli_dir(&exe, &state).unwrap(), state.join("bin"), "rgn alone: hc is another program");
        std::fs::remove_file(bin.join("hc")).unwrap();
        std::os::unix::fs::symlink("herdr-core", bin.join("hc")).unwrap();
        assert_eq!(super::cli_dir(&exe, &state).unwrap(), bin, "its own rgn and hc win");
        // Another build path: the links follow it.
        let other = root.join("other-herdr-core");
        std::fs::write(&other, "").unwrap();
        let shim = super::cli_dir(&other, &state).unwrap();
        assert_eq!(std::fs::read_link(shim.join("rgn")).unwrap(), other);
        assert_eq!(std::fs::read_link(shim.join("hc")).unwrap(), other);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_install_from_before_the_rename_gets_both_names_from_state() {
        // 0.1.26's installer: herdr-core with hc beside it, no rgn.
        let root = root("old-install");
        let (bin, state) = (root.join("bin"), root.join("state"));
        let exe = bin.join("herdr-core");
        executable(&exe);
        std::os::unix::fs::symlink("herdr-core", bin.join("hc")).unwrap();
        let dir = super::cli_dir(&exe, &state).unwrap();
        assert_eq!(dir, state.join("bin"));
        assert!(super::has_cli_named(&dir, "rgn") && super::has_cli_named(&dir, "hc"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_update_links_rgn_beside_an_hc_that_is_this_build() {
        let root = root("link");
        let bin = root.join("bin");
        let exe = bin.join("herdr-core");
        executable(&exe);
        let exe = exe.canonicalize().unwrap();
        std::os::unix::fs::symlink("herdr-core", bin.join("hc")).unwrap();
        super::link_cli_beside(&exe);
        assert_eq!(std::fs::read_link(bin.join("rgn")).unwrap(), std::path::Path::new("herdr-core"));
        // An rgn that is something else (a person's script) stays.
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let theirs = other.join("herdr-core");
        executable(&theirs);
        std::os::unix::fs::symlink("herdr-core", other.join("hc")).unwrap();
        std::fs::write(other.join("rgn"), "#!/bin/sh\n").unwrap();
        super::link_cli_beside(&theirs.canonicalize().unwrap());
        assert_eq!(std::fs::read_to_string(other.join("rgn")).unwrap(), "#!/bin/sh\n");
        // An hc that is not this build (a window manager's): nothing is added.
        let wm = root.join("wm");
        std::fs::create_dir_all(&wm).unwrap();
        let core = wm.join("herdr-core");
        executable(&core);
        executable(&wm.join("hc"));
        super::link_cli_beside(&core.canonicalize().unwrap());
        assert!(std::fs::symlink_metadata(wm.join("rgn")).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// The account this process runs as: its name and (Unix) uid. None when unknown.
pub fn user() -> (Option<String>, Option<u32>) {
    #[cfg(unix)]
    {
        // getpwuid_r: simultaneous requests never share libc's buffer.
        let uid = unsafe { libc::getuid() };
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut buffer = vec![0u8; 16384];
        let mut result = std::ptr::null_mut();
        let error =
            unsafe { libc::getpwuid_r(uid, entry.as_mut_ptr(), buffer.as_mut_ptr().cast(), buffer.len(), &mut result) };
        let name = (error == 0 && !result.is_null())
            .then(|| unsafe { std::ffi::CStr::from_ptr((*result).pw_name) }.to_string_lossy().into_owned());
        (name, Some(uid))
    }
    #[cfg(windows)]
    {
        (std::env::var("USERNAME").ok().filter(|u| !u.is_empty()), None)
    }
}

/// Refresh logout survival away from request handling.
pub fn start_logout_linger() {
    #[cfg(target_os = "linux")]
    systemd::start_logout_linger();
}

/// Why another account could change `path` (owner or group/other write bits),
/// if it could. A missing file is nobody's. Windows: per-user profile ACLs.
pub fn writable_by_others(path: &std::path::Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        if meta.uid() != unsafe { libc::geteuid() } {
            return Some(format!("is owned by uid {}", meta.uid()));
        }
        (meta.mode() & 0o022 != 0).then(|| format!("is writable by others (mode {:o})", meta.mode() & 0o777))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Whether `X:` at the start of a path can be a drive (Windows).
pub fn drive_letters() -> bool {
    cfg!(windows)
}

/// Whether foreground observations can distinguish a shell from its jobs.
pub fn foreground_tracks_jobs() -> bool {
    cfg!(unix)
}

/// Run before threads or runtime setup: a launchd launcher forks the core here.
pub fn daemon_startup() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_bundle::installer_startup();
        macos_responsibility::holder_startup();
        macos_launchd::startup()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// A parsed serve may have come from an older updater's direct spawn.
pub fn prepare_core() {
    #[cfg(target_os = "macos")]
    macos_launchd::prepare_core();
}

/// Complete the holder's background-app registration before starting threads or terminals.
pub fn prepare_holder() {
    #[cfg(target_os = "macos")]
    if let Err(error) = macos_appkit::check_in() {
        eprintln!("holder: background app registration unavailable: {error}");
    }
}

pub fn login_session() -> Option<LoginSession> {
    #[cfg(target_os = "macos")]
    {
        macos_session::current()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

pub fn connect_for_app(paths: &crate::paths::Paths) -> Result<Stream, crate::rpc::RpcError> {
    #[cfg(target_os = "macos")]
    {
        macos_session::connect(paths)
    }
    #[cfg(not(target_os = "macos"))]
    crate::client::connect_or_start(paths)
}

#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn holder_can_start_core(session: Option<LoginSession>) -> bool {
    #[cfg(target_os = "macos")]
    if let Some(id) = macos_session::graphic_session()
        .ok()
        .flatten()
        .or_else(|| session.filter(|s| s.gui == Some(true)).map(|s| s.id))
    {
        return macos_appkit::gui_session_usable(id);
    }
    true
}

/// Daemons must not keep launchd's 256-fd or systemd's 1024-fd soft limit.
pub(crate) fn raise_nofile_limit() {
    #[cfg(unix)]
    if let Err(error) = unix::raise_nofile_limit() {
        eprintln!("cannot raise open file limit; using inherited limit: {error}");
    }
}

pub fn core_executable(exe: &std::path::Path) -> std::path::PathBuf {
    #[cfg(target_os = "macos")]
    {
        macos_bundle::core_executable(exe)
    }
    #[cfg(not(target_os = "macos"))]
    exe.to_path_buf()
}

pub fn prefer_release_bundle() -> bool {
    #[cfg(target_os = "macos")]
    {
        std::env::current_exe().is_ok_and(|exe| macos_bundle::bundle_destination(&exe))
    }
    #[cfg(not(target_os = "macos"))]
    true
}

pub fn needs_bundle_update() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_bundle::needs_bundle_update()
    }
    #[cfg(not(target_os = "macos"))]
    false
}

#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn legacy_bundle_notice(state: &std::path::Path) {
    #[cfg(target_os = "macos")]
    macos_bundle::legacy_notice(state);
}

#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn verify_release_bundle(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    if macos_bundle::source_is_bundle(path) {
        let local = std::env::var("HERDR_RELEASES_URL")
            .is_ok_and(|url| url.trim_end_matches('/') != "https://releases.herdr.dev");
        macos_bundle::verify(path.parent().unwrap().parent().unwrap().parent().unwrap(), local)?;
    }
    Ok(())
}

/// macOS cores leave the app's process coalition; holders inherit the core's.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn spawn_core_job(cmd: &mut std::process::Command, log: &std::path::Path) -> bool {
    #[cfg(target_os = "macos")]
    if cmd.get_args().next() == Some(std::ffi::OsStr::new("serve")) {
        return macos_launchd::spawn(cmd, log);
    }
    false
}

pub fn update_source(path: &std::path::Path) -> std::path::PathBuf {
    #[cfg(target_os = "macos")]
    if path.is_dir() {
        return path.join(macos_bundle::EXECUTABLE);
    }
    path.to_path_buf()
}

pub fn bundle_update_hint() -> Option<&'static str> {
    cfg!(target_os = "macos")
        .then_some("use rgn update, or --from 'Herdr Core.app' (its Contents/MacOS/herdr-core also works)")
}

#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn privacy_upgrade_notice(previous_exe: &std::path::Path) -> &'static str {
    #[cfg(target_os = "macos")]
    if !macos_bundle::source_is_bundle(previous_exe) {
        return "; recreate terminals started before the Herdr Core.app upgrade if macOS privacy access is broken (they were not stopped)";
    }
    ""
}

/// Keep the early shutdown watch alive for the core's lifetime.
pub fn monitor_host_shutdown() -> impl Sized {
    #[cfg(target_os = "macos")]
    {
        macos_shutdown::monitor()
    }
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::HC_SHIM_EXE;
#[cfg(windows)]
pub use windows::*;
#[cfg(windows)]
mod windows_exec;
#[cfg(windows)]
pub use windows_exec::*;
#[cfg(windows)]
mod windows_env;
#[cfg(windows)]
mod windows_foreground;
#[cfg(windows)]
mod windows_session;

/// Whether the host is shutting down (Windows also includes logout).
pub fn host_shutdown_in_progress() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
        // Keep USER32 statically linked: first loading it during shutdown can interrupt exit recording.
        unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
    }
    #[cfg(target_os = "macos")]
    {
        macos_shutdown::in_progress()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

/// What marks a process as an ssh login's.
pub const SSH_LOGIN: &[&str] = &["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"];

/// This process's environment, without what isn't UTF-8.
pub fn utf8_vars() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
}

pub(crate) fn environment_key_eq(key: &std::ffi::OsStr, name: &str) -> bool {
    if cfg!(windows) { key.eq_ignore_ascii_case(std::ffi::OsStr::new(name)) } else { key == name }
}

/// Application settings survive a restart; session paths and lifecycle marks do not move.
pub(crate) fn restored_environment(
    saved: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    current: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    fresh: bool,
) -> std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString> {
    use std::ffi::OsStr;
    let current: std::collections::BTreeMap<_, _> = current.into_iter().collect();
    #[allow(unused_mut)]
    let mut saved: Vec<_> = saved.into_iter().collect();
    #[cfg(target_os = "linux")]
    let service = fresh
        && current.contains_key(OsStr::new("INVOCATION_ID"))
        && current.get(OsStr::new("XDG_RUNTIME_DIR")).is_some_and(|dir| dir == systemd::runtime_dir().as_os_str());
    #[cfg(target_os = "linux")]
    let ssh = service && saved.iter().any(|(k, _)| SSH_LOGIN.iter().any(|name| k == name));
    #[cfg(target_os = "linux")]
    if service {
        let utf8 =
            saved.into_iter().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
        saved = systemd::service_env(utf8).into_iter().map(|(k, v)| (k.into(), v.into())).collect();
    }
    #[cfg(not(target_os = "linux"))]
    let _ = fresh;
    #[cfg(target_os = "macos")]
    // A logged-out login leaves its agent socket on disk with nobody listening.
    let stale_agent = saved
        .iter()
        .any(|(key, value)| key == "SSH_AUTH_SOCK" && std::os::unix::net::UnixStream::connect(value).is_err());
    // An SSH launcher's agent is forwarded: it ends with that connection.
    #[cfg(target_os = "macos")]
    let forwarded = SSH_LOGIN.iter().any(|name| current.contains_key(OsStr::new(name)));
    let named = environment_key_eq;
    let local = |key: &OsStr| {
        let paths = [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_STATE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
            "HC_SESSION",
            "HC_SOCKET",
        ];
        #[allow(unused_mut)]
        let mut keep = paths.iter().any(|name| named(key, name));
        #[cfg(target_os = "linux")]
        {
            keep |= systemd::SERVICE.iter().any(|name| named(key, name));
            keep |= ssh && systemd::SESSION.iter().any(|name| named(key, name));
        }
        #[cfg(target_os = "macos")]
        {
            keep |= named(key, "XPC_SERVICE_NAME");
            keep |= stale_agent && named(key, "SSH_AUTH_SOCK");
        }
        keep
    };
    let discarded = |key: &OsStr| {
        #[cfg(target_os = "macos")]
        if named(key, "XPC_FLAGS") {
            return true;
        }
        [
            crate::sweep::VAR,
            crate::sweep::RUNTIME,
            "HC_LAUNCHD_DIRECT",
            "HC_LAUNCHD_DETACH",
            "_HC_RESPONSIBLE_PID",
            crate::resume::TOKEN,
        ]
        .iter()
        .any(|name| named(key, name))
    };
    let mut env: std::collections::BTreeMap<_, _> =
        saved.into_iter().filter(|(key, _)| !local(key) && !discarded(key)).collect();
    env.extend(current.into_iter().filter(|(key, _)| local(key) && !discarded(key)));
    #[cfg(target_os = "macos")]
    if stale_agent && forwarded {
        env.remove(OsStr::new("SSH_AUTH_SOCK"));
    }
    env.insert(crate::sweep::RUNTIME.into(), "1".into());
    env
}

/// The core's environment as programs get it: never an ssh login's marks,
/// and on Linux the login session as the user manager has it now.
pub async fn program_env() -> std::collections::BTreeMap<String, String> {
    #[allow(unused_mut)]
    let mut env: std::collections::BTreeMap<String, String> = utf8_vars().collect();
    #[cfg(target_os = "linux")]
    {
        env.retain(|k, _| !systemd::SERVICE.contains(&k.as_str()));
        if let Ok(Some(manager)) = tokio::task::spawn_blocking(systemd::manager_env).await {
            systemd::apply_session(&mut env, &manager);
        }
    }
    #[cfg(windows)]
    {
        env = tokio::task::spawn_blocking(move || {
            if let Err(error) = windows_env::refresh(&mut env) {
                eprintln!("cannot refresh Windows environment; using inherited settings: {error}");
            }
            env
        })
        .await
        .expect("environment reader panicked");
    }
    #[cfg(target_os = "macos")]
    env.remove("XPC_FLAGS");
    env.retain(|k, _| !SSH_LOGIN.contains(&k.as_str()));
    drop_unreachable_displays(&mut env);
    env
}

/// 32 random hex digits (ids, socket and folder names).
pub fn random_hex() -> String {
    let mut bytes = [0u8; 16];
    random_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Signal numbers as the holder protocol carries them (the Unix ones; the
/// Windows holder maps them onto its own means).
pub mod signal {
    pub const HUP: i32 = 1;
    pub const INT: i32 = 2;
    pub const KILL: i32 = 9;
    pub const TERM: i32 = 15;
}

#[cfg(test)]
#[path = "environment_tests.rs"]
mod environment_tests;

/// The identity of this host's loopback. Linux network namespaces have
/// separate loopbacks even when they share a kernel and boot ID.
pub fn host_identity() -> Option<String> {
    #[cfg(target_os = "linux")]
    if let Ok(id) = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        && !id.trim().is_empty()
        && let Ok(net) = std::fs::read_link("/proc/self/ns/net")
    {
        return Some(format!("{}:{}", id.trim(), net.display()));
    }
    machine_id()
}
