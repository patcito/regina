//! Finding herdr-core (`rgn`, `hc` up to 0.1.26) on this machine, starting it
//! and updating it. The app carries no core of its own: it runs the one people
//! installed, or the core's own release.
//!
//! Where it looks, in order: the `core` setting the caller passes, the PATH the
//! caller passes, the person's login shell's PATH (a launcher does not inherit
//! it), then the usual install places, with the Arch `regina-core` package's
//! `/usr/bin` first on Linux. A candidate counts only if `--version` says
//! `hc -` or `rgn -` and a release: some window managers ship an unrelated
//! `hc` and another program may be called `rgn`.
//!
//! Nothing here reads the person's settings: `home` and the PATH arrive as
//! arguments, so the tests decide both. The only environment lookups are the
//! installers' (`HERDR_RELEASES_URL`, `HC_INSTALL_DIR`) and the tests'
//! `HERDR_CORE_DIRS`, which replaces every place when it is set.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The core's command line, as people type it (herdr-core has its own,
/// `herdr_core::CLI`).
pub const CLI: &str = "rgn";

/// The command line's name up to 0.1.26: cores from then answer to it, and
/// mods and scripts still call it.
pub const LEGACY_CLI: &str = "hc";

/// Where the core's releases live, unless `HERDR_RELEASES_URL` says otherwise.
pub const RELEASES_URL: &str = "https://releases.herdr.dev";

/// A core found on this machine: where it is, and the release it runs
/// (`hc 0.1.26` is `0.1.26`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub bin: PathBuf,
    pub version: String,
}

/// The release in a core's `--version` line, whichever name printed it
/// (`hc 0.1.26`, `rgn 0.1.27`): `0.1.26`. None when it is not a core's.
pub fn release(version: &str) -> Option<&str> {
    let version = version.trim();
    let rest = [CLI, LEGACY_CLI].iter().find_map(|name| version.strip_prefix(name)?.strip_prefix(' '))?;
    rest.starts_with(|c: char| c.is_ascii_digit()).then_some(rest)
}

/// A version as the core or a person gave it, without the name in front:
/// `hc 0.1.26` and `rgn 0.1.26` are `0.1.26`, anything else stays as it is.
pub fn bare_version(version: &str) -> &str {
    release(version).unwrap_or(version.trim())
}

/// `hc X.Y.Z` (`rgn X.Y.Z` run as `rgn`) if this binary is herdr-core and runs.
pub fn version(bin: &Path) -> Option<String> {
    let out = Command::new(bin).arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && release(&text).is_some()).then_some(text)
}

/// The first herdr-core found, or None. `configured` is the `core` setting
/// (a path, `~/` allowed), `env_path` the PATH to search.
pub fn find(configured: Option<&str>, home: &Path, env_path: &std::ffi::OsStr) -> Option<PathBuf> {
    let pick = |candidates: Vec<PathBuf>| candidates.into_iter().filter(|c| c.is_file()).find(|c| version(c).is_some());
    if let Some(found) = pick(configured.map(|c| vec![expand(c, home)]).unwrap_or_default()) {
        return Some(found);
    }
    // Tests: HERDR_CORE_DIRS replaces every place Herdr would look.
    if let Some(dirs) = std::env::var_os("HERDR_CORE_DIRS") {
        return pick(std::env::split_paths(&dirs).flat_map(|d| names(&d)).collect());
    }
    // The quick places first, the login shell (slow) only if they have none.
    let quick: Vec<PathBuf> = dirs_on(env_path).chain(usual_dirs(home)).flat_map(|d| names(&d)).collect();
    pick(quick).or_else(|| pick(dirs_on(&login_shell_path()?).flat_map(|d| names(&d)).collect()))
}

/// The first herdr-core found on the real PATH, with the release it runs.
pub fn locate(configured: Option<&str>, home: &Path) -> Option<Found> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let bin = find(configured, home, &path)?;
    let line = version(&bin)?;
    Some(Found { bin, version: bare_version(&line).to_string() })
}

/// Starts the core's server (`<bin> server start`) and answers whether it
/// started. The core detaches and keeps running, so a start still in flight at
/// the deadline (8 s) is killed rather than waited for.
pub fn start(bin: &Path) -> bool {
    let mut cmd = Command::new(bin);
    cmd.args(["server", "start"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A background start must not open a console of its own.
        cmd.creation_flags(0x0800_0000);
    }
    let Ok(mut child) = cmd.spawn() else { return false };
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn expand(p: &str, home: &Path) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(p),
    }
}

fn names(dir: &Path) -> [PathBuf; 3] {
    let exe = std::env::consts::EXE_SUFFIX;
    [dir.join(format!("herdr-core{exe}")), dir.join(format!("{CLI}{exe}")), dir.join(format!("{LEGACY_CLI}{exe}"))]
}

fn dirs_on(path: &std::ffi::OsStr) -> impl Iterator<Item = PathBuf> + '_ {
    std::env::split_paths(path)
}

/// Where herdr-core gets installed: its own installer and Regina 1.x's
/// (~/.local/bin), the Arch package's /usr/bin, Homebrew, mise, Nix, cargo.
fn usual_dirs(home: &Path) -> Vec<PathBuf> {
    if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData/Local"));
        return vec![local.join("Programs/herdr-core"), home.join(".cargo/bin")];
    }
    let mut dirs = Vec::new();
    if cfg!(target_os = "linux") {
        // The Arch regina-core package installs /usr/bin/herdr-core.
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/opt/regina/bin"));
    }
    dirs.extend([
        home.join(".local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".local/share/mise/shims"),
        home.join(".nix-profile/bin"),
        PathBuf::from("/run/current-system/sw/bin"),
        home.join(".cargo/bin"),
    ]);
    if cfg!(target_os = "macos") {
        dirs.push(home.join(".local/share/herdr-core/current/Contents/MacOS"));
        // Older installers placed the bundle directly in herdr-core.
        dirs.push(home.join(".local/share/herdr-core/Herdr Core.app/Contents/MacOS"));
    }
    dirs
}

/// The PATH the person's login shell sets up, or None if it doesn't answer
/// within 3 s (a slow or interactive profile must not hold up the app).
fn login_shell_path() -> Option<std::ffi::OsString> {
    if cfg!(windows) {
        return None;
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let mut child = Command::new(shell)
        .args(["-lc", "printf 'herdr-path[%s]herdr-path' \"$PATH\""])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if child.try_wait().ok()?.is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    login_path_answer(&out)
}

/// The PATH inside the probe's frame: a chatty profile prints around it, and a
/// shell that doesn't speak sh (nushell) answers an error, nothing, or `$PATH`
/// literally.
fn login_path_answer(out: &str) -> Option<std::ffi::OsString> {
    let (_, rest) = out.split_once("herdr-path[")?;
    let (path, _) = rest.rsplit_once("]herdr-path")?;
    (!path.is_empty() && path != "$PATH").then(|| path.into())
}

/// The command that runs the core's own installer, and its arguments. Pure so
/// the caller's platform decides (`windows`), not this build's.
pub fn installer_command(releases: &str, windows: bool) -> (String, Vec<String>) {
    let releases = releases.trim_end_matches('/');
    if windows {
        let script = format!("irm {releases}/core/install.ps1 | iex");
        ("powershell".into(), vec!["-NoProfile".into(), "-Command".into(), script])
    } else {
        let script = format!("curl -fsSL {releases}/core/install.sh | sh");
        ("sh".into(), vec!["-c".into(), script])
    }
}

/// Where the core's installer puts it.
fn install_dir(home: &Path) -> PathBuf {
    if cfg!(windows) { usual_dirs(home).remove(0) } else { home.join(".local/bin") }
}

/// The core's releases base, as `HERDR_RELEASES_URL` gives it.
fn releases_url() -> String {
    std::env::var("HERDR_RELEASES_URL").unwrap_or_else(|_| RELEASES_URL.into())
}

/// Installs the core's latest release with its own installer (into
/// ~/.local/bin, or `HC_INSTALL_DIR`), then checks it runs. Err: what went
/// wrong.
pub fn install(home: &Path) -> Result<PathBuf, String> {
    let (program, args) = installer_command(&releases_url(), cfg!(windows));
    let out = Command::new(&program)
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run the installer: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() { "the installer failed".into() } else { err });
    }
    let dir = std::env::var_os("HC_INSTALL_DIR").map(PathBuf::from).unwrap_or_else(|| install_dir(home));
    let bin = dir.join(format!("herdr-core{}", std::env::consts::EXE_SUFFIX));
    version(&bin).map(|_| bin).ok_or_else(|| "installed, but herdr-core doesn't run".into())
}

/// Updates the core at `bin` to its latest release (`rgn update`: same
/// generation only, terminals kept). Ok: the version it runs now. Err: what it
/// said, for example "belongs to Homebrew (brew upgrade herdr-core)".
pub fn update(bin: &Path) -> Result<String, String> {
    update_to(bin, None)
}

/// `rgn update --version X`: at least X (a newer core stays). Cores before
/// 0.1.5 lack it.
pub fn update_to(bin: &Path, at_least: Option<&str>) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.args(["update", "--json"]);
    if let Some(v) = at_least {
        cmd.args(["--version", v]);
    }
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| format!("cannot run hc update: {e}"))?;
    update_outcome(out.status.success(), &out.stdout, &out.stderr)
}

/// What `update --json` answered: the release now running, or the reason it is
/// not (`{"error":{"message":"…","hint":"…"}}` becomes "message (hint)", and
/// anything else is said as it came).
fn update_outcome(status_ok: bool, stdout: &[u8], stderr: &[u8]) -> Result<String, String> {
    if status_ok {
        let reply: serde_json::Value = serde_json::from_slice(stdout).unwrap_or_default();
        let now = reply.get("now").and_then(|v| v.as_str()).unwrap_or("the latest").to_owned();
        return Ok(now);
    }
    let err: serde_json::Value = serde_json::from_slice(stderr).unwrap_or_default();
    let message = err.pointer("/error/message").and_then(|v| v.as_str()).map(str::to_owned);
    let hint = err.pointer("/error/hint").and_then(|v| v.as_str()).map(|h| format!(" ({h})")).unwrap_or_default();
    Err(message.map(|m| m + &hint).unwrap_or_else(|| String::from_utf8_lossy(stderr).trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_shell_answer_is_the_path_inside_the_frame() {
        for path in [
            "/opt/homebrew/bin:/usr/bin::/bin",
            ".:/custom/agents/bin:/usr/bin",
            "~/bin:/opt/$x/bin:bin",
            ":/usr/bin:",
            ":",
        ] {
            let framed = format!("Welcome!\nherdr-path[{path}]herdr-path\nbye\n");
            assert_eq!(login_path_answer(&framed).as_deref(), Some(std::ffi::OsStr::new(path)), "{path:?}");
        }
        // What nushell answers, a shell that printed nothing, and an unexpanded PATH.
        for garbage in [
            "Error: nu::parser::missing_flag_param",
            "",
            "/usr/bin:/bin",
            "herdr-path[]herdr-path",
            "herdr-path[$PATH]herdr-path",
        ] {
            assert_eq!(login_path_answer(garbage), None, "{garbage:?}");
        }
    }

    #[test]
    fn a_core_answers_to_either_name_and_another_program_does_not_count() {
        assert_eq!(release("hc 0.1.26"), Some("0.1.26"));
        assert_eq!(release("rgn 0.1.27-dev\n"), Some("0.1.27-dev"));
        assert_eq!(release("rgn version 1.7.4"), None, "another program called rgn");
        assert_eq!(release("rc version 1.7.4"), None, "the rc shell");
        assert_eq!(release("herbstclient 0.9.5"), None);
        assert_eq!(bare_version("rgn 0.1.27"), "0.1.27");
        assert_eq!(bare_version("hc 0.1.26"), "0.1.26");
        assert_eq!(bare_version("0.1.26"), "0.1.26");
    }

    #[test]
    fn the_installer_is_the_cores_own_script() {
        let (program, args) = installer_command("https://releases.example", false);
        assert_eq!(program, "sh");
        assert_eq!(args, ["-c", "curl -fsSL https://releases.example/core/install.sh | sh"]);
        let (program, args) = installer_command("https://releases.example", true);
        assert_eq!(program, "powershell");
        assert_eq!(args, ["-NoProfile", "-Command", "irm https://releases.example/core/install.ps1 | iex"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_looks_in_usr_bin_first() {
        let dirs = usual_dirs(Path::new("/home/test"));
        assert_eq!(dirs[..2], [PathBuf::from("/usr/bin"), PathBuf::from("/opt/regina/bin")]);
        assert_eq!(names(&dirs[0])[0], PathBuf::from("/usr/bin/herdr-core"));
    }

    /// A temp root for one test, empty at the start.
    fn temp_root(test: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("regina-core-local-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// An executable shell script standing in for a binary.
    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn only_a_binary_that_says_hc_or_rgn_counts() {
        let root = temp_root("says-hc");
        // A window manager's `hc` prints its own name and version: not a core.
        assert_eq!(version(&script(&root, "hc", "#!/bin/sh\necho hc version 4.2\n")), None);
        // A core that exits nonzero does not count either.
        assert_eq!(version(&script(&root, "rgn", "#!/bin/sh\necho rgn 0.1.32\nexit 1\n")), None);
        let core = script(&root, "herdr-core", "#!/bin/sh\necho 'rgn 0.1.32'\n");
        assert_eq!(version(&core).as_deref(), Some("rgn 0.1.32"));
        assert_eq!(find(Some(core.to_str().unwrap()), &root, std::ffi::OsStr::new("")), Some(core));
    }

    #[cfg(unix)]
    #[test]
    fn find_takes_the_settings_core_then_the_callers_path() {
        let root = temp_root("find-order");
        let home = root.join("home");
        let bins = home.join(".local/bin");
        std::fs::create_dir_all(&bins).unwrap();
        let installed = script(&bins, "herdr-core", "#!/bin/sh\necho 'hc 0.1.26'\n");
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        // A window manager's `hc`, earlier on PATH: a file, but not a core.
        script(&other, "hc", "#!/bin/sh\necho hc version 4.2\n");
        let local = root.join("local");
        std::fs::create_dir_all(&local).unwrap();
        let chosen = script(&local, "herdr-core", "#!/bin/sh\necho 'rgn 0.1.32'\n");
        let custom = home.join(".local/share/core");
        std::fs::create_dir_all(&custom).unwrap();
        let mine = script(&custom, "herdr-core", "#!/bin/sh\necho 'rgn 0.1.30'\n");

        // The settings' core wins over every other place, `~/` is the home passed in.
        let path = std::env::join_paths([&other, &local]).unwrap();
        assert_eq!(find(Some(mine.to_str().unwrap()), &home, &path), Some(mine.clone()));
        assert_eq!(find(Some("~/.local/share/core/herdr-core"), &home, &path), Some(mine.clone()));
        // A candidate that is not a core is skipped, then PATH wins over the usual places.
        let path = std::env::join_paths([&other, &local, &bins]).unwrap();
        assert_eq!(find(None, &home, &path), Some(chosen.clone()));
        // Nothing usable on PATH: the usual install places answer.
        let path = std::env::join_paths([&other]).unwrap();
        assert_eq!(find(None, &home, &path), Some(installed));
    }

    #[test]
    fn an_update_says_the_release_or_why_not() {
        assert_eq!(update_outcome(true, br#"{"now":"0.1.32"}"#, b""), Ok("0.1.32".into()));
        assert_eq!(update_outcome(true, b"not json", b""), Ok("the latest".into()));
        assert_eq!(
            update_outcome(
                false,
                b"",
                br#"{"error":{"message":"belongs to Homebrew","hint":"brew upgrade herdr-core"}}"#
            ),
            Err("belongs to Homebrew (brew upgrade herdr-core)".into())
        );
        assert_eq!(update_outcome(false, b"", br#"{"error":{"message":"no network"}}"#), Err("no network".into()));
        assert_eq!(update_outcome(false, b"", b"  boom\n"), Err("boom".into()));
    }
}
