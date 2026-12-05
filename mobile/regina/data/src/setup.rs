//! This computer's core and the app's own updates, for the desktop: what the
//! old app's setup screen and Settings > Updates did.
//!
//! - `coreStatus(now)`: whether `regina-core` is installed, which release, whether it is
//!   running, whether a newer release exists, and what the one background step (install,
//!   start, update, add a machine from this computer) is doing. The answer is a snapshot:
//!   finding the core can start the login shell, so the work is on a thread and a tick
//!   never waits for it.
//! - `coreJob(kind, a, b, c, d)`: starts that step (one at a time). It returns at once.
//! - `appUpdate(now)`: "a newer release exists" from GitHub's releases, checked at launch and
//!   every twelve hours. It never installs anything: the answer says what to run (the AUR
//!   helper on Arch, brew on a Mac).
//!
//! Nothing here runs on a phone: its sources answer an empty, unchecked status.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use regina_app::{app_update, core_local, settings_file};

/// What the core on this computer looks like now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoreInfo {
    pub checked: bool,
    pub found: bool,
    pub bin: String,
    pub version: String,
    pub running: bool,
    pub latest: String,
    pub updatable: bool,
    /// A package manager owns the binary: `rgn update` refuses it, so the hint says what to run.
    pub managed: bool,
    pub hint: String,
}

/// The background step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Job {
    pub busy: bool,
    pub label: String,
    pub error: String,
    pub done: String,
}

#[derive(Default)]
struct State {
    info: CoreInfo,
    refreshed: Option<Instant>,
    refreshing: bool,
    latest: Option<(Instant, String)>,
    job: Job,
}

static STATE: Mutex<State> = Mutex::new(State {
    info: CoreInfo {
        checked: false,
        found: false,
        bin: String::new(),
        version: String::new(),
        running: false,
        latest: String::new(),
        updatable: false,
        managed: false,
        hint: String::new(),
    },
    refreshed: None,
    refreshing: false,
    latest: None,
    job: Job { busy: false, label: String::new(), error: String::new(), done: String::new() },
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How long a snapshot of the core is kept before it is looked at again, and how long when there is
/// no core (finding none starts the login shell, so it is not asked every few seconds).
const STALE: Duration = Duration::from_secs(10);
const STALE_NONE: Duration = Duration::from_secs(60);
/// How long the latest release number is kept.
const LATEST_KEPT: Duration = Duration::from_secs(6 * 3600);

fn home() -> std::path::PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(Into::into).unwrap_or_else(|| "/".into())
}

/// The `core` key of settings.json: a core the person pointed at.
pub(crate) fn configured_core() -> Option<String> {
    let text = std::fs::read_to_string(settings_file::path(&settings_file::app_dir())).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("core")?.as_str().map(str::to_owned).filter(|s| !s.is_empty())
}

/// Whether the package manager owns this binary (a system folder, Homebrew, nix, mise).
pub fn is_managed(bin: &std::path::Path) -> bool {
    let p = bin.to_string_lossy();
    p.starts_with("/usr/") || p.starts_with("/opt/") || p.contains("/Cellar/") || p.contains("/nix/store/") || p.contains("/mise/")
}

/// What to tell a person who has no core, or whose core a package manager owns.
pub fn package_hint(os: &str, installed: bool) -> String {
    match (os, installed) {
        ("linux", false) => "On Arch: yay -S regina-core, or install it here".into(),
        ("linux", true) => "Installed by your package manager: yay -Syu regina-core".into(),
        ("macos", true) => "Installed by Homebrew: brew upgrade regina-core".into(),
        _ => String::new(),
    }
}

/// The newest core release, from the latest release's manifest
/// (`latest/download/regina-core.json`, the one `rgn update` reads).
fn fetch_core_latest() -> Option<String> {
    let base = std::env::var("REGINA_RELEASES_URL").unwrap_or_else(|_| core_local::RELEASES_URL.into());
    let out = std::process::Command::new("curl")
        .args(["-fsSL", "--max-time", "10", &format!("{}/latest/download/regina-core.json", base.trim_end_matches('/'))])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("version")?.as_str().map(str::to_owned)
}

/// One look at the core: where it is, what it runs, whether it answers.
fn look() -> CoreInfo {
    let home = home();
    let found = core_local::locate(configured_core().as_deref(), &home);
    let running = crate::core_socket_live();
    let latest = {
        let kept = state().latest.clone();
        match kept {
            Some((at, v)) if at.elapsed() < LATEST_KEPT => v,
            _ => {
                let v = if std::env::var_os("REGINA_NO_UPDATE_CHECK").is_some() { None } else { fetch_core_latest() };
                let text = v.unwrap_or_default();
                // A failed fetch is kept for a while too: no hammering of a dead link.
                state().latest = Some((Instant::now(), text.clone()));
                text
            }
        }
    };
    let os = std::env::consts::OS;
    match found {
        Some(f) => {
            let managed = is_managed(&f.bin);
            let updatable = !latest.is_empty() && app_update::is_newer(&f.version, &latest);
            CoreInfo {
                checked: true,
                found: true,
                bin: f.bin.display().to_string(),
                version: f.version,
                running,
                updatable,
                managed,
                hint: if managed { package_hint(os, true) } else { String::new() },
                latest,
            }
        }
        None => CoreInfo { checked: true, running, latest, hint: package_hint(os, false), ..Default::default() },
    }
}

/// The last snapshot, looking again on a thread when it is old. A phone, and a
/// build under test, answer an unchecked one.
pub fn status() -> (CoreInfo, Job) {
    if cfg!(any(target_os = "android", target_os = "ios")) {
        return (CoreInfo::default(), Job::default());
    }
    let start = {
        let mut s = state();
        let keep = if s.info.found { STALE } else { STALE_NONE };
        let old = s.refreshed.map_or(true, |at| at.elapsed() > keep);
        let start = old && !s.refreshing;
        if start {
            s.refreshing = true;
        }
        start
    };
    if start {
        let spawned = std::thread::Builder::new().name("regina-core-look".into()).spawn(|| {
            let info = look();
            let mut s = state();
            s.info = info;
            s.refreshed = Some(Instant::now());
            s.refreshing = false;
        });
        if spawned.is_err() {
            state().refreshing = false;
        }
    }
    let s = state();
    (s.info.clone(), s.job.clone())
}

/// Starts a step on a thread: `install`, `start`, `update`, or `add-machine`
/// (`a` target or command, `b` "via" or "", `c` name, `d` "install" or "").
/// Only one runs at a time.
pub fn start_job(kind: &str, a: &str, b: &str, c: &str, d: &str) -> Result<(), String> {
    if cfg!(any(target_os = "android", target_os = "ios")) {
        return Err("This is for a computer.".into());
    }
    let label = match kind {
        "install" => "Installing regina-core".to_string(),
        "start" => "Starting regina-core".to_string(),
        "update" => "Updating regina-core, your terminals keep running".to_string(),
        "add-machine" => format!("Adding {}", if c.is_empty() { a } else { c }),
        other => return Err(format!("unknown step {other}")),
    };
    {
        let mut s = state();
        if s.job.busy {
            return Err("Another step is still running.".into());
        }
        s.job = Job { busy: true, label, error: String::new(), done: String::new() };
    }
    let (kind, a, b, c, d) = (kind.to_string(), a.to_string(), b.to_string(), c.to_string(), d.to_string());
    let spawned = std::thread::Builder::new().name("regina-core-job".into()).spawn(move || {
        let result = run(&kind, &a, &b, &c, &d);
        let mut s = state();
        s.job.busy = false;
        match result {
            Ok(done) => s.job.done = done,
            Err(e) => s.job.error = e,
        }
        // The core is looked at again at once: it may be installed or running now.
        s.refreshed = None;
    });
    if spawned.is_err() {
        state().job = Job { error: "Cannot start a thread for it.".into(), ..Default::default() };
        return Err("Cannot start a thread for it.".into());
    }
    Ok(())
}

fn found() -> Result<core_local::Found, String> {
    core_local::locate(configured_core().as_deref(), &home()).ok_or_else(|| "regina-core is not installed.".to_string())
}

fn run(kind: &str, a: &str, b: &str, c: &str, d: &str) -> Result<String, String> {
    match kind {
        "install" => {
            let bin = core_local::install(&home())?;
            let version = core_local::version(&bin).unwrap_or_default();
            if core_local::start(&bin) {
                Ok(format!("Installed {} and started it.", core_local::bare_version(&version)))
            } else {
                Ok(format!("Installed {}. It did not start: try Start.", core_local::bare_version(&version)))
            }
        }
        "start" => {
            let f = found()?;
            if core_local::start(&f.bin) {
                Ok("regina-core is running.".into())
            } else {
                Err("regina-core did not start. Run regina-core server start in a terminal to see why.".into())
            }
        }
        "update" => {
            let f = found()?;
            let now = core_local::update(&f.bin)?;
            Ok(format!("regina-core is at {now}."))
        }
        "add-machine" => add_machine(a, b == "via", c, d == "install"),
        other => Err(format!("unknown step {other}")),
    }
}

/// `regina-core machine add`, the old app's way: the CLI of this computer's own
/// core, which can also copy rgn to the machine (`--install`), what the core's
/// own RPC does not do.
fn add_machine(target: &str, via: bool, name: &str, install: bool) -> Result<String, String> {
    let args = machine_add_args(target, via, name, install)?;
    let f = found()?;
    let out = std::process::Command::new(&f.bin)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run regina-core: {e}"))?;
    if out.status.success() {
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        let shown = v.get("name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).unwrap_or(target);
        return Ok(format!("Added {shown}."));
    }
    let err: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap_or_default();
    let message = err
        .pointer("/error/message")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_owned());
    Err(regina_app::machines::explain(&message))
}

/// The command line of `machine add`: the `--` keeps a target that looks like an option from being one.
pub fn machine_add_args(target: &str, via: bool, name: &str, install: bool) -> Result<Vec<String>, String> {
    // The same checks as the RPC's, one place for the rules.
    regina_app::machines::add_params(target, via, name, false)?;
    let mut args: Vec<String> = vec!["machine".into(), "add".into(), "--json".into()];
    if install {
        args.push("--install".into());
    }
    if !name.trim().is_empty() {
        args.extend(["--name".into(), name.trim().into()]);
    }
    if via {
        args.extend(["--via".into(), target.trim().into()]);
    } else {
        args.extend(["--".into(), target.trim().into()]);
    }
    Ok(args)
}

// ---- the app's own update ----------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateInfo {
    pub available: bool,
    pub current: String,
    pub version: String,
    pub url: String,
    pub hint: String,
    pub checking: bool,
}

#[derive(Default)]
struct UpdateState {
    at: Option<Instant>,
    checking: bool,
    release: Option<app_update::Release>,
    /// The running version, asked once with the check (it may run `pacman`).
    current: String,
}

static UPDATE: Mutex<UpdateState> = Mutex::new(UpdateState { at: None, checking: false, release: None, current: String::new() });

const UPDATE_EVERY: Duration = Duration::from_secs(12 * 3600);

/// The version this build is: `REGINA_APP_VERSION` (set at build or by a test),
/// else the package manager's record on Arch. None when it cannot tell, and
/// then no notice is made: a wrong "update available" is worse than none.
pub fn app_version() -> Option<String> {
    if let Some(v) = std::env::var("REGINA_APP_VERSION").ok().or_else(|| option_env!("REGINA_APP_VERSION").map(str::to_owned)) {
        return Some(v).filter(|v| !v.is_empty());
    }
    #[cfg(target_os = "linux")]
    for package in ["regina-app", "regina-app-bin"] {
        let out = std::process::Command::new("pacman").args(["-Q", package]).stdin(std::process::Stdio::null()).output().ok();
        if let Some(out) = out.filter(|o| o.status.success()) {
            return parse_pacman(&String::from_utf8_lossy(&out.stdout));
        }
    }
    None
}

/// `regina-app 0.1.31-1` is `0.1.31`.
pub fn parse_pacman(line: &str) -> Option<String> {
    let version = line.split_whitespace().nth(1).filter(|v| v.starts_with(|c: char| c.is_ascii_digit()))?;
    let version = version.rsplit_once('-').map_or(version, |(v, _)| v);
    // An epoch (`1:0.1.31`) is not part of the release.
    Some(version.rsplit(':').next().unwrap_or(version).replace('_', "-")).filter(|v| !v.is_empty())
}

/// What is known about a newer release, asking GitHub on a thread when it has
/// been long enough. `REGINA_NO_UPDATE_CHECK` turns the check off.
pub fn update() -> UpdateInfo {
    if cfg!(any(target_os = "android", target_os = "ios")) || std::env::var_os("REGINA_NO_UPDATE_CHECK").is_some() {
        return UpdateInfo::default();
    }
    let start = {
        let mut s = UPDATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = s.at.map_or(true, |at| at.elapsed() > UPDATE_EVERY);
        let start = old && !s.checking;
        if start {
            s.checking = true;
        }
        start
    };
    if start {
        let spawned = std::thread::Builder::new().name("regina-update-check".into()).spawn(|| {
            let current = app_version();
            let release = current.as_ref().and_then(|current| {
                let api = std::env::var("REGINA_RELEASES_API").unwrap_or_else(|_| app_update::LATEST_URL.into());
                app_update::check(current, &api).ok().flatten()
            });
            let mut s = UPDATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            s.current = current.unwrap_or_default();
            // A failed check keeps what an earlier one found.
            if release.is_some() {
                s.release = release;
            }
            s.at = Some(Instant::now());
            s.checking = false;
        });
        if spawned.is_err() {
            UPDATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).checking = false;
        }
    }
    let s = UPDATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match &s.release {
        Some(r) => UpdateInfo {
            available: true,
            current: s.current.clone(),
            version: r.version.clone(),
            url: r.url.clone(),
            hint: app_update::install_hint(std::env::consts::OS),
            checking: s.checking,
        },
        None => UpdateInfo { checking: s.checking, ..Default::default() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The release version is baked into the binary by build.rs from the core's
    /// manifest (a variable set around Exact's cargo never arrived), so the update
    /// notice knows what it runs on macOS and Windows too.
    #[test]
    fn the_release_version_is_baked_into_the_binary_from_the_core_manifest() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../server/Cargo.toml");
        let Ok(text) = std::fs::read_to_string(manifest) else { return };
        let want = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("version = \"").and_then(|r| r.strip_suffix('"')))
            .expect("the core manifest names its version")
            .to_string();
        match std::env::var("REGINA_APP_VERSION") {
            // A variable set for the build wins over the manifest.
            Ok(v) if !v.trim().is_empty() => assert_eq!(option_env!("REGINA_APP_VERSION"), Some(v.trim())),
            _ => assert_eq!(option_env!("REGINA_APP_VERSION"), Some(want.as_str())),
        }
    }

    #[test]
    fn pacman_says_the_release() {
        assert_eq!(parse_pacman("regina-app 0.1.31-1\n").as_deref(), Some("0.1.31"));
        assert_eq!(parse_pacman("regina-app 1:0.2.0-3").as_deref(), Some("0.2.0"));
        assert_eq!(parse_pacman("error: package 'regina-app' was not found"), None);
        assert_eq!(parse_pacman(""), None);
    }

    #[test]
    fn a_package_manager_owns_the_system_folders() {
        assert!(is_managed(std::path::Path::new("/usr/bin/regina-core")));
        assert!(is_managed(std::path::Path::new("/opt/homebrew/Cellar/regina-core/1/bin/regina-core")));
        assert!(!is_managed(std::path::Path::new("/home/me/.local/bin/regina-core")));
        assert!(package_hint("linux", true).contains("yay -Syu regina-core"));
        assert!(package_hint("linux", false).contains("yay -S regina-core"));
        assert_eq!(package_hint("windows", true), "");
    }

    #[test]
    fn a_machine_add_is_a_safe_command_line() {
        assert_eq!(
            machine_add_args(" vps ", false, "", false).unwrap(),
            ["machine", "add", "--json", "--", "vps"]
        );
        assert_eq!(
            machine_add_args("fly ssh console -a app", true, "app", true).unwrap(),
            ["machine", "add", "--json", "--install", "--name", "app", "--via", "fly ssh console -a app"]
        );
        assert!(machine_add_args("", false, "", false).is_err());
        assert!(machine_add_args("-oProxyCommand=x", false, "", false).is_err());
        assert!(machine_add_args("cmd", true, "", false).is_err());
    }

    #[test]
    fn one_step_runs_at_a_time_and_an_unknown_one_is_refused() {
        assert!(start_job("nope", "", "", "", "").is_err());
        // A step that fails at once (no core in an empty search path) ends with its error.
        std::env::set_var("REGINA_CORE_DIRS", std::env::temp_dir().join("regina-no-core-here"));
        start_job("start", "", "", "", "").unwrap();
        let mut waited = 0;
        while state().job.busy && waited < 200 {
            std::thread::sleep(Duration::from_millis(25));
            waited += 1;
        }
        let job = state().job.clone();
        std::env::remove_var("REGINA_CORE_DIRS");
        assert!(!job.busy);
        assert!(job.error.contains("not installed"), "{job:?}");
    }
}
