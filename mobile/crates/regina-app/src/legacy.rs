//! What a previous install (the earlier desktop app and its core) left on this
//! computer, read once on a first launch and folded into this app's host store
//! and settings. The places default to the current layout (where `rgn migrate`
//! puts a previous server's state); an installer that knows where a previous
//! install kept its files passes them in `REGINA_IMPORT_STATE` (the core's
//! state folder for the session), `REGINA_IMPORT_CONFIG` (its config.toml) and
//! `REGINA_IMPORT_SETTINGS` (the app's settings.json).
//!
//! The old app had a core on every machine, and reached the others over
//! ssh (or QUIC when it had recorded the address and the certificate pin). It
//! kept:
//!
//! - `<state>/regina-core/<session>/machines.json`: the machines it reached,
//!   each with its name, its ssh target, and, when it had one, its QUIC
//!   `host:port` and pinned certificate.
//! - `<state>/regina-core/<session>/core.json`: this computer's own core (its
//!   permanent id and hostname).
//! - `<state>/regina-core/<session>/quic-cert.der`: this computer's core's
//!   certificate; its pin is the SHA-256 of those bytes.
//! - `<state>/regina-core/<session>/core.lock`: the socket path the running core
//!   wrote there, for clients whose environment points elsewhere.
//! - `<config>/regina-core/config.toml`: where that core listens, the socket it
//!   was told to use, and the shared `quic_auth_token` a client authenticates
//!   with.
//! - `<config>/regina-app/settings.json` (or `$REGINA_APP_HOME`): the app's look.
//!
//! What can be carried over is what this app can reach:
//!
//! - a machine the old core reached over ssh: `regina-core connect`'s stdio on
//!   the other end of `ssh <target>` (or of a `via` command line, which runs a
//!   shell line there). This is every machine the old core had, so nothing is
//!   left behind;
//! - a machine with a recorded QUIC address and pin, with the local core's
//!   `quic_auth_token` (the shared-token design: the old core authenticated
//!   with its own token too). It keeps both routes: the direct one first, ssh
//!   behind it;
//! - this computer's own core, at the socket it answers on (the old app showed
//!   it there, with no pairing at all). When no socket answers, it is carried
//!   over its loopback QUIC listener instead, as before.
//!
//! The settings are mapped onto this app's own, and what has no equivalent is
//! **not** carried, on purpose: sounds (this app has haptics and
//! notifications, a different thing), the app zoom, `ui_font`, font weights,
//! ligatures, line height, cell width and scroll speed, keybindings (this app
//! has no remappable keys), custom colours and themes, and mods.
//!
//! [`OldStore::read`] is the only I/O in this crate. Nothing here logs,
//! `Debug`-prints or returns a token: the config file's text holds it, so it
//! is only ever parsed, never shown. The socket the store found is printed as
//! a presence only, like the token.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::core::LegacyHost;
use crate::pairing;
use crate::settings;
use crate::themes;

/// What each file is read up to: a `machines.json` of a full machine list, a
/// `settings.json` no larger, and a certificate (a few hundred bytes).
const FILE_CAP: u64 = 1024 * 1024;
const CERT_CAP: u64 = 64 * 1024;

/// The reasons a machine or the local core is left out. Fixed text: an error
/// from a parser can quote the file it choked on, and one of those files holds
/// the token.
const NO_TOKEN: &str = "no quic_auth_token in this computer's config";
const NO_LISTENER: &str = "no direct listener in this computer's config";
const NO_CERT: &str = "no certificate yet";
const NO_TARGET: &str = "its target is not an ssh target";
const NO_ADDRESS: &str = "its QUIC certificate has no address";
const NO_PIN: &str = "no pinned certificate for its QUIC address";
const BAD_ADDRESS: &str = "its QUIC address is not a host:port address";
const BAD_PIN: &str = "its QUIC certificate pin is not a SHA-256 fingerprint";
const SOCKET_INSTEAD: &str = "reached over its local socket instead";

// ---- where the old app kept things ------------------------------------------

/// The three places the old app left files: the core's state folder, the
/// core's config file, and the app's settings. Plus where the core's socket
/// was, as far as the environment alone says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Locations {
    pub state: PathBuf,
    pub config_file: PathBuf,
    pub app_settings: PathBuf,
    /// `REGINA_SOCKET`, when the environment names one: the first place the old
    /// app's own process looked, before the config file or any default.
    pub env_socket: Option<String>,
    /// Where the core listens when the environment names no socket, in the
    /// order it looks: the runtime dir, then its state folder (`\\.\pipe\...`
    /// on Windows). Only one of these exists on any machine; the live one is
    /// the core.
    pub socket_candidates: Vec<String>,
}

impl Locations {
    /// Reads the variables the old app and its core went by. Pure (the caller
    /// passes `get`, the environment or a test's map); `windows` picks the
    /// fallbacks, as the old core's platform module did. `None` when there is
    /// no home to look under, or `REGINA_SESSION` cannot be a folder name (the old
    /// core refused to run then, so nothing was written).
    pub fn from_env(get: &dyn Fn(&str) -> Option<String>, windows: bool) -> Option<Locations> {
        let var = |k: &str| get(k).filter(|v| !v.is_empty());
        // The old app read `HOME` on every OS for the app's own folder, the
        // core read the platform's data directories.
        let home = PathBuf::from(var("HOME").or_else(|| var("USERPROFILE"))?);
        let (state_dir, config_dir) = if windows {
            let local = var("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData").join("Local"));
            let roaming = var("APPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData").join("Roaming"));
            (local, roaming)
        } else {
            (home.join(".local").join("state"), home.join(".config"))
        };
        let state_dir = var("XDG_STATE_HOME").map(PathBuf::from).unwrap_or(state_dir);
        let config_dir = var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or(config_dir);
        // `REGINA_SESSION` named an isolated core (`rgn -s work`): its state is its own folder.
        let session = match var("REGINA_SESSION").map(|s| s.trim().to_string()) {
            Some(s) if !s.is_empty() => {
                if s.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || s == "." || s == ".." {
                    return None;
                }
                s
            }
            _ => "default".to_string(),
        };
        // The app's folder: `$REGINA_APP_HOME`, else `$XDG_CONFIG_HOME/regina-app`,
        // else `~/.config/regina-app` (`home().join(".config")`, on every OS).
        let app_config = var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        let app_dir = var("REGINA_APP_HOME").map(PathBuf::from).unwrap_or_else(|| app_config.join("regina-app"));
        let state = state_dir.join("regina-core").join(&session);
        let mut socket_candidates = Vec::new();
        if windows {
            // The old core's pipes carried the user, so two users' cores never met.
            let user: String =
                get("USERNAME").unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            socket_candidates.push(format!(r"\\.\pipe\regina-core-{user}-{session}.sock"));
        } else {
            match var("XDG_RUNTIME_DIR") {
                Some(run) => {
                    socket_candidates.push(run_dir(&run, &session));
                }
                None => {
                    // A login without XDG_RUNTIME_DIR (some ssh setups) still has the
                    // runtime dir when the user is logged in; the core checks the same.
                    if let Some(uid) = unix_uid() {
                        socket_candidates.push(format!("/run/user/{uid}/regina-core/{session}.sock"));
                    }
                    // The core's own last resort: its state folder, inside this user's home.
                    socket_candidates.push(state.join(format!("{session}.sock")).to_string_lossy().into_owned());
                }
            }
        }
        // A previous install somewhere else: the installer names its files.
        let state = var("REGINA_IMPORT_STATE").map(PathBuf::from).unwrap_or(state);
        Some(Locations {
            state,
            config_file: var("REGINA_IMPORT_CONFIG")
                .map(PathBuf::from)
                .unwrap_or_else(|| config_dir.join("regina-core").join("config.toml")),
            app_settings: var("REGINA_IMPORT_SETTINGS").map(PathBuf::from).unwrap_or_else(|| app_dir.join("settings.json")),
            env_socket: var("REGINA_SOCKET").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            socket_candidates,
        })
    }
}

/// The socket a core started with this `XDG_RUNTIME_DIR` listens on.
fn run_dir(run: &str, session: &str) -> String {
    let dir = Path::new(run).join("regina-core");
    dir.join(format!("{session}.sock")).to_string_lossy().into_owned()
}

/// This process's user id, from `/proc/self`'s owner: the runtime dir is
/// `/run/user/<uid>`. Only Linux has `/proc`; elsewhere the core had a runtime
/// dir variable or fell back to its state folder.
fn unix_uid() -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata("/proc/self").ok().map(|m| m.uid())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

// ---- what is there ------------------------------------------------------------

/// The old app's files as they were found. A missing file is `None`; a file
/// that cannot be read, or is larger than its cap, is `None` too (and nothing
/// else happens: an import never fails a launch).
#[derive(Clone, Default)]
pub struct OldStore {
    pub machines: Option<String>,
    /// The core's config: it holds `quic_auth_token`, so its text is never
    /// printed or logged.
    pub config_toml: Option<String>,
    pub core_json: Option<String>,
    pub cert_der: Option<Vec<u8>>,
    pub settings: Option<String>,
    /// This computer's core's socket, when something answers on one now: the
    /// old app's own route to it, with no pairing and no token.
    pub local_socket: Option<String>,
}

/// Presence and sizes only: `config_toml` holds the token, and where the core
/// answers is not the import's to print either.
impl std::fmt::Debug for OldStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OldStore")
            .field("machines", &self.machines.as_ref().map(String::len))
            .field("config_toml", &self.config_toml.as_ref().map(String::len))
            .field("core_json", &self.core_json.as_ref().map(String::len))
            .field("cert_der", &self.cert_der.as_ref().map(Vec::len))
            .field("settings", &self.settings.as_ref().map(String::len))
            .field("local_socket", &self.local_socket.as_ref().map(|_| "<a socket>"))
            .finish()
    }
}

impl OldStore {
    /// Whether a core ever ran on this computer under this session: it leaves
    /// its permanent identity (`core.json`) in its state folder. A computer
    /// that never had one has nothing to start.
    pub fn had_core(&self) -> bool {
        self.core_json.is_some()
    }

    /// Reads the old app's files under `at`. The only I/O in this crate: a
    /// small, bounded read of a few known paths, on the launch that asks.
    pub fn read(at: &Locations) -> OldStore {
        let config_toml = read_text(&at.config_file, FILE_CAP);
        let locked = read_text(&at.state.join("core.lock"), FILE_CAP);
        OldStore {
            local_socket: live_socket(at, config_toml.as_deref(), locked.as_deref()),
            machines: read_text(&at.state.join("machines.json"), FILE_CAP),
            config_toml,
            core_json: read_text(&at.state.join("core.json"), FILE_CAP),
            cert_der: read_bytes(&at.state.join("quic-cert.der"), CERT_CAP),
            settings: read_text(&at.app_settings, FILE_CAP),
        }
    }
}

/// This computer's core's socket: the first candidate that answers now. The
/// order is the core's own — `REGINA_SOCKET`, the config's `socket`, the path the
/// running core wrote in its lock file, then the defaults for this session —
/// because a core started from another shell (or by the old app's own service)
/// listens where *its* environment said, and only one of these is live.
fn live_socket(at: &Locations, config_toml: Option<&str>, locked: Option<&str>) -> Option<String> {
    let from_config = config_toml.and_then(socket_of_config);
    // The running core truncates this file and writes its own path there.
    let from_lock = locked.map(str::trim).filter(|p| !p.is_empty() && !p.contains('\n')).map(str::to_string);
    let candidates = at
        .env_socket
        .iter()
        .cloned()
        .chain(from_config)
        .chain(from_lock)
        .chain(at.socket_candidates.iter().cloned());
    candidates.into_iter().find(|path| socket_live(path))
}

/// Whether something answers at a socket path right now. On unix that is a
/// connect (an immediate local call, closed at once); on Windows a named pipe
/// exists only while its server is up.
fn socket_live(path: &str) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(path).is_ok()
    }
    #[cfg(windows)]
    {
        Path::new(path).exists()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        false
    }
}

/// A file's text, capped; a read error, a directory, non-UTF-8 or too large is
/// `None`.
fn read_text(path: &Path, cap: u64) -> Option<String> {
    String::from_utf8(read_bytes(path, cap)?).ok()
}

fn read_bytes(path: &Path, cap: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(cap.saturating_add(1)).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > cap {
        return None;
    }
    Some(bytes)
}

// ---- what can be carried over -------------------------------------------------

/// One old machine, as the old core stored it (`machines.json`).
#[allow(dead_code)]
#[derive(Deserialize)]
struct OldMachine {
    #[serde(default)]
    name: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    via: bool,
    #[serde(default)]
    temporary: bool,
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    id: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    keeps_running_after_logout: Option<bool>,
    #[serde(default)]
    logout_linger_user: Option<String>,
    #[serde(default)]
    quic_addr: Option<String>,
    #[serde(default)]
    quic_cert_sha256: Option<String>,
}

/// Something left out, and why: `what` is a machine's name (or `This
/// computer`, or the file), `why` is one of this module's fixed lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub what: String,
    pub why: String,
}

/// What an import would take, and what it refuses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// The old app left something here (so a launch may mark the import done).
    pub found: bool,
    pub hosts: Vec<LegacyHost>,
    pub skipped: Vec<Skipped>,
}

/// A machine that may be carried over QUIC, before the token is known to be
/// usable.
struct Candidate {
    address: String,
    pin: String,
    core_id: Option<String>,
}

/// A machine's ssh route: `regina-core connect`'s stdio at the other end.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SshRoute {
    target: String,
    via: bool,
    session: Option<String>,
}

/// One machine of the old core's list, with whatever routes it recorded.
struct Machine {
    name: String,
    quic: Option<Candidate>,
    ssh: Option<SshRoute>,
}

/// The three top-level `config.toml` keys the import reads, and the socket the
/// core was told to use.
#[derive(Clone, Default, PartialEq, Eq)]
struct Config {
    quic_listen: Option<String>,
    tcp_listen: Option<String>,
    quic_auth_token: Option<String>,
    socket: Option<String>,
}

/// Reads the old store: the machines and the local core this app can reach
/// with what it has, and a [`Skipped`] for everything else. Pure.
pub fn plan(store: &OldStore) -> Plan {
    let found = store.machines.is_some() || store.config_toml.is_some() || store.core_json.is_some();
    let config = store.config_toml.as_deref().map(parse_config).unwrap_or_default();
    // The core's own long-lived token is what the old core authenticated with
    // on every machine it reached over QUIC.
    let token = config
        .quic_auth_token
        .as_deref()
        .map(str::trim)
        .filter(|t| pairing::check_token(t).is_ok())
        .map(str::to_string);
    let mut plan = Plan { found, hosts: vec![], skipped: vec![] };
    let machines = store.machines.as_deref().map(|text| read_machines(text, &mut plan.skipped)).unwrap_or_default();
    for machine in machines {
        let Machine { name, quic, ssh } = machine;
        let Some(quic) = quic else {
            // Nothing over QUIC to record: it is carried over ssh when it has
            // a target (read_machines said why when it has neither).
            if let Some(ssh) = ssh {
                plan.hosts.push(ssh_host(name, ssh));
            }
            continue;
        };
        match token.as_deref() {
            Some(token) => plan.hosts.push(LegacyHost {
                name,
                address: quic.address,
                tcp_address: None,
                cert_pin: quic.pin,
                token: token.to_string(),
                core_id: quic.core_id,
                // Both ways in: the direct one leads, ssh is behind it.
                local_socket: None,
                ssh_target: ssh.as_ref().map(|s| s.target.clone()),
                ssh_via: ssh.as_ref().is_some_and(|s| s.via),
                ssh_session: ssh.and_then(|s| s.session),
            }),
            // No usable token: without QUIC it is still reachable over ssh.
            None => match ssh {
                Some(ssh) => plan.hosts.push(ssh_host(name, ssh)),
                None => plan.skipped.push(Skipped { what: name, why: NO_TOKEN.into() }),
            },
        }
    }
    // This computer's own core: the old app showed it over its socket, with no
    // pairing, so when that socket answers it is carried that way. The loopback
    // listener entry for the same core is left out: it is the same core.
    let identity = store
        .core_json
        .as_deref()
        .map(read_core)
        .unwrap_or_else(|| Identity { name: LOCAL_NAME.to_string(), id: None });
    if let Some(socket) = store.local_socket.as_deref() {
        plan.hosts.push(LegacyHost {
            name: LOCAL_NAME.to_string(),
            local_socket: Some(socket.to_string()),
            // The id is not enforced: an earlier import of this very core over
            // its loopback listener is the same core, and the socket wins.
            core_id: None,
            ..Default::default()
        });
        plan.skipped.push(Skipped { what: identity.name, why: SOCKET_INSTEAD.into() });
    } else if store.config_toml.is_some() || store.core_json.is_some() {
        let what = LOCAL_NAME.to_string();
        let address =
            config.quic_listen.as_deref().and_then(dial).or_else(|| config.tcp_listen.as_deref().and_then(dial));
        let tcp_address = config.tcp_listen.as_deref().and_then(dial).map(|(h, p)| endpoint(&h, p));
        let pin = store.cert_der.as_deref().map(cert_pin);
        match (address, &token, pin) {
            (None, _, _) => plan.skipped.push(Skipped { what, why: NO_LISTENER.into() }),
            (Some(_), None, _) => plan.skipped.push(Skipped { what, why: NO_TOKEN.into() }),
            (Some(_), Some(_), None) => plan.skipped.push(Skipped { what, why: NO_CERT.into() }),
            (Some((host, port)), Some(token), Some(pin)) => {
                plan.hosts.push(LegacyHost {
                    name: identity.name,
                    address: endpoint(&host, port),
                    tcp_address,
                    cert_pin: pin,
                    token: token.clone(),
                    core_id: identity.id,
                    ..Default::default()
                });
            }
        }
    }
    plan
}

/// A host reached over ssh only.
fn ssh_host(name: String, route: SshRoute) -> LegacyHost {
    LegacyHost {
        name,
        ssh_target: Some(route.target),
        ssh_via: route.via,
        ssh_session: route.session,
        ..Default::default()
    }
}

/// A machine's ssh target, when ssh can take it. ssh reads its target as one
/// word, and an option (`-oProxyCommand=…`) as an option: neither is a target.
/// A `via` target is a command line, so spaces belong there, but never a
/// control character (it would end the line the core runs).
fn ssh_target(target: &str, via: bool) -> Option<String> {
    let target = target.trim();
    if target.is_empty() || target.chars().any(char::is_control) {
        return None;
    }
    if !via && (target.starts_with('-') || target.chars().any(char::is_whitespace)) {
        return None;
    }
    Some(target.to_string())
}

/// `machines.json`: a JSON array of machines, each read on its own, so one
/// damaged entry never drops the rest. A machine whose entry cannot be dialled
/// any way is a [`Skipped`], with the fixed reason it was left out.
fn read_machines(text: &str, skipped: &mut Vec<Skipped>) -> Vec<Machine> {
    let entries = match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(entries)) => entries,
        _ => {
            skipped.push(Skipped { what: "machines.json".into(), why: "machines.json unreadable".into() });
            return vec![];
        }
    };
    let mut machines = Vec::new();
    for entry in entries {
        let m: OldMachine = match serde_json::from_value(entry) {
            Ok(m) => m,
            // Never the parser's own text: it can quote the file.
            Err(_) => {
                skipped.push(Skipped { what: "a machine".into(), why: "its entry is not a machine".into() });
                continue;
            }
        };
        let name = if m.name.trim().is_empty() { m.target.trim().to_string() } else { m.name.trim().to_string() };
        let name = if name.is_empty() { "a machine".to_string() } else { name };
        if m.temporary {
            skipped.push(Skipped { what: name, why: "it was a short-lived sandbox".into() });
            continue;
        }
        // How the old core reached it: over ssh for every machine, and over
        // QUIC for the ones it had recorded an address and a pin for.
        let ssh = ssh_target(&m.target, m.via).map(|target| SshRoute {
            target,
            via: m.via,
            session: m.session.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        });
        // A damaged QUIC half costs only that half when ssh is there.
        let mut why = NO_TARGET;
        let mut quic = None;
        match (m.quic_addr.as_deref(), m.quic_cert_sha256.as_deref()) {
            (None, None) => {}
            (Some(addr), pin) => match split_listener(addr) {
                Some((host, port)) => match pin {
                    None => why = NO_PIN,
                    Some(pin) => match pairing::normalize_fingerprint(pin) {
                        Ok(pin) if !pin.is_empty() => {
                            quic = Some(Candidate {
                                address: endpoint(&host, port),
                                pin,
                                core_id: Some(m.id.trim().to_string()).filter(|id| !id.is_empty()),
                            })
                        }
                        _ => why = BAD_PIN,
                    },
                },
                None => why = BAD_ADDRESS,
            },
            (None, Some(_)) => why = NO_ADDRESS,
        }
        if quic.is_none() && ssh.is_none() {
            // Neither route: nothing ssh can take, and no QUIC record to use.
            skipped.push(Skipped { what: name, why: why.into() });
            continue;
        }
        machines.push(Machine { name, quic, ssh });
    }
    machines
}

/// `core.json`: this computer's core's name and permanent id.
#[derive(Default)]
struct Identity {
    name: String,
    id: Option<String>,
}

/// The name this computer's core is imported under when `core.json` names none.
const LOCAL_NAME: &str = "This computer";

fn read_core(text: &str) -> Identity {
    let value = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
    let field = |k: &str| value.get(k).and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
    let name = match field("name") {
        n if !n.is_empty() => n,
        _ => LOCAL_NAME.to_string(),
    };
    Identity { name, id: Some(field("id")).filter(|id| !id.is_empty()) }
}

/// This computer's core, as the launch code needs it on every launch: the
/// socket it answers on now, and its permanent id from `core.json` (the whole
/// point of the id: a host already imported for that core is the same one).
pub fn local_core(store: &OldStore) -> Option<(String, Option<String>)> {
    let socket = store.local_socket.clone()?;
    let id = store.core_json.as_deref().and_then(|text| read_core(text).id);
    Some((socket, id))
}

/// The pin of a certificate: lowercase hex SHA-256 of its DER bytes.
fn cert_pin(der: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let digest = Sha256::digest(der);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// `host:port` split, with no control characters or spaces and a real port.
fn split_host_port_strict(text: &str) -> Option<(String, u16)> {
    let text = text.trim();
    if text.len() > pairing::MAX_LABEL_LEN || text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let (host, port) = pairing::split_host_port(text).ok()?;
    Some((host.trim().to_string(), port?))
}

/// A machine's QUIC address, or a listener's: `host:port`, checked. A
/// wildcard bind is not an address anyone can dial.
fn split_listener(text: &str) -> Option<(String, u16)> {
    let (host, port) = split_host_port_strict(text)?;
    if host.is_empty() || matches!(host.as_str(), "0.0.0.0" | "::" | "[::]") || pairing::check_address(&host).is_err() {
        return None;
    }
    Some((host, port))
}

/// A listener's dial address. A wildcard bind (`0.0.0.0`, an empty host,
/// `::`) is this computer, dialled on the loopback.
fn dial(text: &str) -> Option<(String, u16)> {
    let (host, port) = split_host_port_strict(text)?;
    let host = match host.as_str() {
        "" | "0.0.0.0" => "127.0.0.1".to_string(),
        "::" | "[::]" => "[::1]".to_string(),
        other => {
            pairing::check_address(other).ok()?;
            other.to_string()
        }
    };
    Some((host, port))
}

/// `host:port`, with an IPv6 literal in brackets (what the host store splits).
fn endpoint(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// The top-level keys of `config.toml` the import needs, and nothing else:
/// `key = "value"` lines with basic strings, `#` comments, stopping at the
/// first `[table]` header.
fn parse_config(text: &str) -> Config {
    let mut config = Config::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            break;
        }
        let Some((key, rest)) = line.split_once('=') else { continue };
        let Some(value) = basic_string(rest.trim()) else { continue };
        match key.trim() {
            "quic_listen" => config.quic_listen = Some(value),
            "tcp_listen" => config.tcp_listen = Some(value),
            "quic_auth_token" => config.quic_auth_token = Some(value),
            "socket" => config.socket = Some(value),
            _ => {}
        }
    }
    config
}

/// The socket the old core was told to use (`socket = "..."` in its config),
/// when the file names one. Pure, so it is checkable without a file.
pub fn socket_of_config(text: &str) -> Option<String> {
    parse_config(text).socket.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// A TOML basic string: `"..."`, with `\"` and `\\`. Anything else (a literal
/// string, an array, an escape this reader does not know) is not a value it
/// can trust, so `None`.
fn basic_string(text: &str) -> Option<String> {
    let mut chars = text.strip_prefix('"')?.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                _ => return None,
            },
            c => out.push(c),
        }
    }
    None
}

// ---- settings -----------------------------------------------------------------

/// The old app's settings this app has an equivalent for, as the app's own
/// values. `found` says the old app had a settings file; `""` and `0` say a
/// value was not carried.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LegacySettings {
    pub found: bool,
    pub theme_id: String,
    pub appearance: String,
    pub font_family: String,
    pub font_size: f64,
    pub echo_prediction: String,
    pub prediction_underline: String,
    pub option_as_alt: String,
}

/// Maps the old app's settings onto this app's. Pure.
pub fn settings_plan(store: &OldStore) -> LegacySettings {
    let mut out = LegacySettings::default();
    let Some(text) = store.settings.as_deref() else { return out };
    let Ok(Value::Object(kept)) = serde_json::from_str::<Value>(text) else { return out };
    out.found = true;
    let appearance = kept.get("appearance").and_then(Value::as_str).unwrap_or_default();
    out.appearance = match appearance {
        "light" => "light",
        "dark" => "dark",
        "system" => "auto",
        _ => "",
    }
    .to_string();
    out.theme_id = theme_of(kept.get("theme"), appearance);
    out.font_family = font_of(kept.get("font"));
    out.font_size = match kept.get("font_size").and_then(Value::as_f64) {
        Some(size) if size.is_finite() => size.clamp(settings::FONT_SIZE.0, settings::FONT_SIZE.1).round(),
        _ => 0.0,
    };
    out.echo_prediction = on_off(kept.get("echo_prediction"));
    out.prediction_underline = on_off(kept.get("echo_prediction_underline"));
    out.option_as_alt = match kept.get("option_as_alt").and_then(Value::as_str) {
        Some("on" | "left" | "right") => "on",
        Some("off") => "off",
        _ => "",
    }
    .to_string();
    out
}

/// The old theme (one name, or a pair the appearance picks from) as one of
/// this app's theme ids, or `""` when it has none (`win98`, a custom file).
fn theme_of(choice: Option<&Value>, appearance: &str) -> String {
    let name = match choice {
        Some(Value::String(name)) => name.as_str(),
        Some(Value::Object(pair)) => {
            // A pair: the dark one, unless the person chose light.
            let pick = if appearance == "light" { "light" } else { "dark" };
            match pair.get(pick).and_then(Value::as_str) {
                Some(name) => name,
                None => return String::new(),
            }
        }
        _ => return String::new(),
    };
    theme_named(name)
}

fn theme_named(name: &str) -> String {
    match name {
        // The old app's own dark presets: this app's dark is the same ground.
        "graphite" | "ink" | "moss" | "atom-one-dark" => themes::DEFAULT.to_string(),
        "paper" => "regina-light".to_string(),
        // A theme this app also ships, under the same name.
        other if themes::all().iter().any(|t| t.id == other) => other.to_string(),
        _ => String::new(),
    }
}

/// A font the old app named, when this app ships it (matched without case,
/// answered with this app's spelling).
fn font_of(value: Option<&Value>) -> String {
    let Some(name) = value.and_then(Value::as_str) else { return String::new() };
    let wanted = name.trim().to_lowercase();
    // The spelling this app has for one it ships, else the name as the old file gave it.
    settings::FONT_FAMILIES.iter().find(|f| f.to_lowercase() == wanted).map(|f| f.to_string()).or_else(|| settings::plausible_family(name).then(|| name.trim().to_string())).unwrap_or_default()
}

fn on_off(value: Option<&Value>) -> String {
    match value.and_then(Value::as_bool) {
        Some(true) => "on".into(),
        Some(false) => "off".into(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k: &str| pairs.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone())
    }

    #[test]
    fn locations_follow_the_old_app_on_unix() {
        let at = Locations::from_env(&map(&[("HOME", "/home/ann")]), false).unwrap();
        assert_eq!(at.state, PathBuf::from("/home/ann/.local/state/regina-core/default"));
        assert_eq!(at.config_file, PathBuf::from("/home/ann/.config/regina-core/config.toml"));
        assert_eq!(at.app_settings, PathBuf::from("/home/ann/.config/regina-app/settings.json"));
        // XDG overrides, for both the core and the app.
        let xdg = Locations::from_env(
            &map(&[
                ("HOME", "/home/ann"),
                ("XDG_STATE_HOME", "/state"),
                ("XDG_CONFIG_HOME", "/conf"),
                ("REGINA_APP_HOME", "/app"),
            ]),
            false,
        )
        .unwrap();
        assert_eq!(xdg.state, PathBuf::from("/state/regina-core/default"));
        assert_eq!(xdg.config_file, PathBuf::from("/conf/regina-core/config.toml"));
        assert_eq!(xdg.app_settings, PathBuf::from("/app/settings.json"));
        // An isolated core's state is its own folder; a blank one is the default.
        let isolated = Locations::from_env(&map(&[("HOME", "/home/ann"), ("REGINA_SESSION", "  work  ")]), false).unwrap();
        assert_eq!(isolated.state, PathBuf::from("/home/ann/.local/state/regina-core/work"));
        let blank = Locations::from_env(&map(&[("HOME", "/home/ann"), ("REGINA_SESSION", " ")]), false).unwrap();
        assert_eq!(blank.state, PathBuf::from("/home/ann/.local/state/regina-core/default"));
        // A session that cannot be a folder name: the old core never ran, so is no location.
        assert!(Locations::from_env(&map(&[("HOME", "/home/ann"), ("REGINA_SESSION", "../up")]), false).is_none());
        // No home at all.
        assert!(Locations::from_env(&map(&[]), false).is_none());
        // A previous install elsewhere: the installer names its files.
        let given = Locations::from_env(
            &map(&[
                ("HOME", "/home/ann"),
                ("REGINA_IMPORT_STATE", "/old/state/default"),
                ("REGINA_IMPORT_CONFIG", "/old/config.toml"),
                ("REGINA_IMPORT_SETTINGS", "/old/app/settings.json"),
            ]),
            false,
        )
        .unwrap();
        assert_eq!(given.state, PathBuf::from("/old/state/default"));
        assert_eq!(given.config_file, PathBuf::from("/old/config.toml"));
        assert_eq!(given.app_settings, PathBuf::from("/old/app/settings.json"));
    }

    /// Where the core's socket is, from the environment alone: the runtime dir
    /// it was started with, else the state folder it falls back to, and
    /// `REGINA_SOCKET` when someone said so.
    #[test]
    fn socket_candidates_follow_the_old_core() {
        // XDG_RUNTIME_DIR: the core's runtime folder for this session's socket.
        let at = Locations::from_env(&map(&[("HOME", "/home/ann"), ("XDG_RUNTIME_DIR", "/run/user/1234")]), false)
            .unwrap();
        assert_eq!(at.socket_candidates, vec!["/run/user/1234/regina-core/default.sock".to_string()]);
        assert_eq!(at.env_socket, None);
        // No runtime dir: the state folder, beside this session's core files.
        let at = Locations::from_env(&map(&[("HOME", "/home/ann")]), false).unwrap();
        let last = at.socket_candidates.last().expect("a fallback");
        assert_eq!(last, "/home/ann/.local/state/regina-core/default/default.sock", "the state folder's own socket");
        // An isolated core's socket is its own.
        let at = Locations::from_env(
            &map(&[("HOME", "/home/ann"), ("XDG_RUNTIME_DIR", "/run/user/1234"), ("REGINA_SESSION", "work")]),
            false,
        )
        .unwrap();
        assert_eq!(at.socket_candidates, vec!["/run/user/1234/regina-core/work.sock".to_string()]);
        // REGINA_SOCKET names the socket itself: it is not a candidate, it is the answer.
        let at = Locations::from_env(
            &map(&[("HOME", "/home/ann"), ("XDG_RUNTIME_DIR", "/run/user/1234"), ("REGINA_SOCKET", " /tmp/core.sock ")]),
            false,
        )
        .unwrap();
        assert_eq!(at.env_socket.as_deref(), Some("/tmp/core.sock"));
        assert_eq!(at.socket_candidates, vec!["/run/user/1234/regina-core/default.sock".to_string()]);
        let blank = Locations::from_env(&map(&[("HOME", "/home/ann"), ("REGINA_SOCKET", " ")]), false).unwrap();
        assert_eq!(blank.env_socket, None, "a blank REGINA_SOCKET names nothing");
    }

    #[test]
    fn locations_follow_the_old_app_on_windows() {
        let profile = PathBuf::from(r"C:\Users\ann");
        let at = Locations::from_env(&map(&[("USERPROFILE", r"C:\Users\ann")]), true).unwrap();
        assert_eq!(at.state, profile.join("AppData").join("Local").join("regina-core").join("default"));
        assert_eq!(at.config_file, profile.join("AppData").join("Roaming").join("regina-core").join("config.toml"));
        // The old app's own folder was `home().join(".config")` on every OS.
        assert_eq!(at.app_settings, profile.join(".config").join("regina-app").join("settings.json"));
        // Pipes live in their own namespace and carry the user, so two users'
        // cores never meet: `\\.\pipe\regina-core-<user>-<session>.sock`.
        assert_eq!(at.socket_candidates, vec![r"\\.\pipe\regina-core--default.sock".to_string()]);
        let env = Locations::from_env(
            &map(&[
                ("USERPROFILE", r"C:\Users\ann"),
                ("LOCALAPPDATA", r"C:\Local"),
                ("APPDATA", r"C:\Roaming"),
                ("USERNAME", "Ann.Example"),
                ("REGINA_SESSION", "work"),
            ]),
            true,
        )
        .unwrap();
        assert_eq!(env.state, PathBuf::from(r"C:\Local").join("regina-core").join("work"));
        assert_eq!(env.config_file, PathBuf::from(r"C:\Roaming").join("regina-core").join("config.toml"));
        // A user name a pipe name can hold: letters and digits only.
        assert_eq!(env.socket_candidates, vec![r"\\.\pipe\regina-core-AnnExample-work.sock".to_string()]);
    }

    #[test]
    fn the_config_reader_takes_its_strings_and_stops_at_a_table() {
        let text = concat!(
            "# this computer's core\n",
            "socket = \"/run/user/1000/regina-core.sock\"\n",
            "quic_listen = \"0.0.0.0:4433\" # every interface\n",
            "detach_key = \"ctrl+\\\\\"\n",
            "tcp_listen = \"[::]:4434\"\n",
            "quic_auth_token = \"fixture-token-0123456789abcdef\"\n",
            "notes = true\n",
            "\n",
            "[quic_clients.phone]\n",
            "name = \"phone\"\n",
            "quic_listen = \"203.0.113.9:9999\"\n",
            "quic_auth_token = \"not this one\"\n",
        );
        let c = parse_config(text);
        assert_eq!(c.quic_listen.as_deref(), Some("0.0.0.0:4433"));
        assert_eq!(c.tcp_listen.as_deref(), Some("[::]:4434"));
        assert_eq!(c.quic_auth_token.as_deref(), Some("fixture-token-0123456789abcdef"));
        assert_eq!(c.socket.as_deref(), Some("/run/user/1000/regina-core.sock"));
        // A quote inside a string, and a `#` inside one, are the string's.
        let c = parse_config("quic_auth_token = \"a \\\"b\\\" #c\"\n");
        assert_eq!(c.quic_auth_token.as_deref(), Some("a \"b\" #c"));
        // Missing keys, an unknown escape, a literal string, an empty file.
        assert_eq!(parse_config("").quic_listen, None);
        assert_eq!(parse_config("quic_listen = 'a'\n").quic_listen, None);
        assert_eq!(parse_config("quic_listen = \"a\\nb\"\n").quic_listen, None);
        // A table header first: every top-level key after it is a table's.
        assert_eq!(parse_config("[a]\nquic_listen = \"a:1\"\n").quic_listen, None);
        assert_eq!(parse_config("[a]\nquic_auth_token = \"t\"\n").quic_auth_token, None);
        // The socket key on its own, as the store reads it.
        assert_eq!(socket_of_config("socket = \"/tmp/a.sock\"\n").as_deref(), Some("/tmp/a.sock"));
        assert_eq!(socket_of_config("socket = \"  \"\n"), None);
        assert_eq!(socket_of_config("quic_listen = \"a:1\"\n"), None);
        assert_eq!(socket_of_config("[a]\nsocket = \"/tmp/b.sock\"\n"), None, "a table's key is the table's");
        assert_eq!(socket_of_config("socket = 'literal'\n"), None);
    }

    #[test]
    fn wildcard_binds_dial_the_loopback() {
        assert_eq!(dial("0.0.0.0:4433"), Some(("127.0.0.1".into(), 4433)));
        assert_eq!(dial(":4433"), Some(("127.0.0.1".into(), 4433)));
        assert_eq!(dial("[::]:4433"), Some(("[::1]".into(), 4433)));
        assert_eq!(dial("::"), None, "a listener needs its port");
        assert_eq!(dial("192.0.2.10:4433"), Some(("192.0.2.10".into(), 4433)));
        assert_eq!(dial("[2001:db8::10]:4433"), Some(("2001:db8::10".into(), 4433)));
        assert_eq!(dial("studio.local:0"), None);
        assert_eq!(dial("studio.local:70000"), None);
        assert_eq!(dial("bad host:4433"), None);
        assert_eq!(dial("studio.local"), None);
        assert_eq!(dial("studio.local:44\u{7}3"), None);
        // ...and a wildcard bind is no address to dial for a machine.
        assert_eq!(split_listener("0.0.0.0:4433"), None);
        assert_eq!(split_listener("[::]:4433"), None);
        assert_eq!(split_listener("192.0.2.10:4433"), Some(("192.0.2.10".into(), 4433)));
        assert_eq!(endpoint("2001:db8::10", 4433), "[2001:db8::10]:4433");
        assert_eq!(endpoint("192.0.2.10", 4433), "192.0.2.10:4433");
    }

    /// One machine, in the order and with the fields the old core's
    /// `machines.json` had (`quic_*` left out when they were `None`).
    fn machine(name: &str, target: &str, flags: &str, quic: &str) -> String {
        format!(
            "{{\"name\":{name:?},\"target\":{target:?},{flags}\"session\":null,\"id\":\"id-{name}\",\
             \"host\":\"h\",\"version\":\"0.1.30\"{quic}}}"
        )
    }

    fn quic(addr: &str, pin: &str) -> String {
        format!(",\"quic_addr\":{addr:?},\"quic_cert_sha256\":{pin:?}")
    }

    /// The flags of a machine that is not `via` and not temporary.
    const PLAIN: &str = "\"via\":false,\"temporary\":false,";

    const PIN: &str = "5c1b7f0e2a9d4c3b8e6f1a0d9c8b7a6f5e4d3c2b1a09f8e7d6c5b4a392817060";
    const TOKEN: &str = "fixture-token-0123456789abcdef";

    #[test]
    fn pins_are_lowercased_and_the_token_is_never_printed() {
        let entry = machine("Lab", "192.0.2.10", PLAIN, &quic("192.0.2.10:4433", &PIN.to_uppercase()));
        let store = OldStore {
            machines: Some(format!("[{entry}]")),
            config_toml: Some(format!("quic_auth_token = \"{TOKEN}\"\n")),
            ..Default::default()
        };
        let planned = plan(&store);
        assert!(planned.found, "{planned:?}");
        // The config names this computer's core but no listener for it.
        assert_eq!(planned.skipped.len(), 1, "{planned:?}");
        assert_eq!(planned.skipped[0].what, LOCAL_NAME);
        assert_eq!(planned.hosts.len(), 1);
        assert_eq!(planned.hosts[0].cert_pin, PIN);
        assert_eq!(planned.hosts[0].address, "192.0.2.10:4433");
        assert_eq!(planned.hosts[0].token, TOKEN);
        // Nothing shown about the store or the plan carries the token.
        let shown = format!("{store:?} {planned:?}");
        assert!(!shown.contains(TOKEN), "{shown}");
        // A pin that is not a SHA-256 fingerprint is not a pin: the QUIC half
        // is dropped, and the machine is carried over ssh, which needs neither.
        let bad = machine("Lab", "192.0.2.10", PLAIN, &quic("192.0.2.10:4433", "abc"));
        let store = OldStore {
            machines: Some(format!("[{bad}]")),
            config_toml: Some(format!("quic_auth_token = \"{TOKEN}\"\n")),
            ..Default::default()
        };
        let planned = plan(&store);
        assert_eq!(planned.hosts.len(), 1, "{planned:?}");
        let host = &planned.hosts[0];
        assert_eq!((host.address.as_str(), host.cert_pin.as_str(), host.token.as_str()), ("", "", ""));
        assert_eq!(host.ssh_target.as_deref(), Some("192.0.2.10"));
        // A machine whose QUIC half is damaged and which has no target at all
        // says which half was wrong.
        let nowhere = machine("Lab", "", PLAIN, &quic("192.0.2.10:4433", "abc"));
        let store = OldStore {
            machines: Some(format!("[{nowhere}]")),
            config_toml: Some(format!("quic_auth_token = \"{TOKEN}\"\n")),
            ..Default::default()
        };
        let planned = plan(&store);
        assert!(planned.hosts.is_empty(), "{planned:?}");
        // The bad pin, and this computer's core (no listener in the config).
        assert_eq!(planned.skipped.len(), 2, "{planned:?}");
        assert!(planned.skipped[0].why.contains("pin"), "{planned:?}");
    }

    /// Every machine the old core could reach is carried: over ssh when that is
    /// all it had, over QUIC and ssh when it had both, and left out only when
    /// it has no way in at all.
    #[test]
    fn every_machine_the_old_core_could_reach_is_planned() {
        let temp = machine("Sandbox", "192.0.2.10", "\"via\":false,\"temporary\":true,", "");
        let via = machine("Via", "192.0.2.10", "\"via\":true,\"temporary\":false,", "");
        let ssh = machine("Old box", "192.0.2.10", PLAIN, "");
        let page = machine("Studio", "192.0.2.10", PLAIN, &quic("198.51.100.4:4433", PIN));
        let store = OldStore {
            machines: Some(format!("[{page},{temp},{via},{ssh},\"not a machine\",123]")),
            config_toml: Some(format!("quic_auth_token = \"{TOKEN}\"\n")),
            ..Default::default()
        };
        let planned = plan(&store);
        let named: Vec<(&str, &str)> =
            planned.hosts.iter().map(|h| (h.name.as_str(), h.ssh_target.as_deref().unwrap_or(""))).collect();
        assert_eq!(
            named,
            vec![("Studio", "192.0.2.10"), ("Via", "192.0.2.10"), ("Old box", "192.0.2.10")],
            "{planned:?}"
        );
        // Both ways in for the QUIC machine: the direct one leads.
        assert_eq!(planned.hosts[0].address, "198.51.100.4:4433");
        assert_eq!(planned.hosts[0].token, TOKEN);
        // Four skips: the temporary one, two damaged entries, and this
        // computer's core (no listener in the config).
        assert_eq!(planned.skipped.len(), 4, "{planned:?}");
        assert!(planned.skipped.iter().any(|s| s.why.contains("short-lived")), "{planned:?}");
        // A `via` machine is a command line, and is carried as one.
        let codespace =
            machine("Codespace", "gh codespace ssh -c abc --", "\"via\":true,\"temporary\":false,", "");
        let store = OldStore { machines: Some(format!("[{codespace}]")), ..Default::default() };
        let planned = plan(&store);
        assert_eq!(planned.hosts[0].ssh_target.as_deref(), Some("gh codespace ssh -c abc --"), "{planned:?}");
        assert!(planned.hosts[0].ssh_via);
        // Without a usable token a QUIC machine is still reachable over ssh.
        let no_token = OldStore { machines: Some(format!("[{page}]")), ..Default::default() };
        let planned = plan(&no_token);
        assert_eq!(planned.hosts.len(), 1, "{planned:?}");
        assert!(planned.hosts[0].address.is_empty() && planned.hosts[0].token.is_empty());
        assert_eq!(planned.hosts[0].ssh_target.as_deref(), Some("192.0.2.10"));
        // A machine with neither route left says so.
        let lost = machine("Lost", "", PLAIN, "");
        let store = OldStore { machines: Some(format!("[{lost}]")), ..Default::default() };
        let planned = plan(&store);
        assert!(planned.hosts.is_empty());
        assert_eq!(planned.skipped[0].why, NO_TARGET);
        // ssh takes its target as one word, and an option is not a target.
        assert_eq!(ssh_target("can@box", false).as_deref(), Some("can@box"));
        assert_eq!(ssh_target(" two words", false), None);
        assert_eq!(ssh_target("-oProxyCommand=bad", false), None);
        assert_eq!(ssh_target("", false), None);
        assert_eq!(ssh_target("gh codespace ssh -c abc --", true).as_deref(), Some("gh codespace ssh -c abc --"));
        assert_eq!(ssh_target("two\nlines", true), None);
        // The file as a whole damaged: one skip, never a parser's text.
        let broken = OldStore { machines: Some("[{".into()), ..Default::default() };
        let planned = plan(&broken);
        assert!(planned.found && planned.hosts.is_empty());
        assert_eq!(
            planned.skipped,
            vec![Skipped { what: "machines.json".into(), why: "machines.json unreadable".into() }]
        );
    }

    /// A machine with half a QUIC record and no target is left out with the
    /// half that is missing named, not dropped silently.
    #[test]
    fn half_a_quic_record_says_which_half_is_missing() {
        let no_pin = machine("Lab", "", PLAIN, ",\"quic_addr\":\"192.0.2.10:4433\"");
        let no_address =
            machine("Lab", "", PLAIN, &format!(",\"quic_cert_sha256\":\"{PIN}\""));
        let store = OldStore { machines: Some(format!("[{no_pin},{no_address}]")), ..Default::default() };
        let planned = plan(&store);
        assert!(planned.hosts.is_empty(), "{planned:?}");
        assert_eq!(
            planned.skipped.iter().map(|s| s.why.as_str()).collect::<Vec<_>>(),
            vec![NO_PIN, NO_ADDRESS],
            "{planned:?}"
        );
    }

    #[test]
    fn the_local_core_is_carried_when_it_listens_and_else_says_what_is_missing() {
        let cert = vec![7u8; 100];
        let core = Some("{\"id\":\"0123456789abcdef\",\"name\":\"studio\",\"machine_id\":\"m\"}".to_string());
        let store = OldStore {
            config_toml: Some(format!(
                "quic_listen = \"0.0.0.0:4433\"\ntcp_listen = \"0.0.0.0:4434\"\nquic_auth_token = \"{TOKEN}\"\n"
            )),
            core_json: core.clone(),
            cert_der: Some(cert.clone()),
            ..Default::default()
        };
        let planned = plan(&store);
        assert_eq!(planned.hosts.len(), 1, "{planned:?}");
        let host = &planned.hosts[0];
        assert_eq!((host.name.as_str(), host.address.as_str()), ("studio", "127.0.0.1:4433"));
        assert_eq!(host.tcp_address.as_deref(), Some("127.0.0.1:4434"));
        assert_eq!(host.cert_pin, cert_pin(&cert));
        assert_eq!(host.core_id.as_deref(), Some("0123456789abcdef"));
        // The certificate's pin is the SHA-256 of its bytes, lowercase hex.
        assert_eq!(host.cert_pin.len(), 64);
        assert!(host.cert_pin.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
        // Each missing piece names itself; the name falls back to "This computer".
        let no_listener = OldStore { config_toml: Some(format!("quic_auth_token = \"{TOKEN}\"\n")), ..store.clone() };
        let planned = plan(&no_listener);
        assert!(planned.hosts.is_empty() && planned.skipped[0].why == NO_LISTENER, "{planned:?}");
        let no_token = OldStore { config_toml: Some("quic_listen = \"0.0.0.0:4433\"\n".into()), ..store.clone() };
        let planned = plan(&no_token);
        assert!(planned.hosts.is_empty() && planned.skipped[0].why == NO_TOKEN, "{planned:?}");
        let no_cert = OldStore { cert_der: None, ..store.clone() };
        let planned = plan(&no_cert);
        assert!(planned.hosts.is_empty() && planned.skipped[0].why == NO_CERT, "{planned:?}");
        let unnamed = OldStore { core_json: None, ..store };
        assert_eq!(plan(&unnamed).hosts[0].name, "This computer");
        // Only the machines' file (no core here): no local skip for a core that never ran.
        let machines_only = OldStore { machines: Some("[]".into()), ..Default::default() };
        assert!(plan(&machines_only).found && plan(&machines_only).skipped.is_empty());
    }

    /// A core that answers on its socket is carried over it: no certificate, no
    /// token, and its listener is not imported a second time.
    #[test]
    fn a_live_socket_carries_this_computer_without_its_listener() {
        let store = OldStore {
            local_socket: Some("/run/user/1000/regina-core/default.sock".into()),
            config_toml: Some(format!("quic_listen = \"0.0.0.0:4433\"\nquic_auth_token = \"{TOKEN}\"\n")),
            core_json: Some("{\"id\":\"0123456789abcdef\",\"name\":\"studio\"}".into()),
            cert_der: Some(vec![7u8; 100]),
            ..Default::default()
        };
        let planned = plan(&store);
        assert_eq!(planned.hosts.len(), 1, "{planned:?}");
        let host = &planned.hosts[0];
        assert_eq!(host.name, LOCAL_NAME);
        assert_eq!(host.local_socket.as_deref(), Some("/run/user/1000/regina-core/default.sock"));
        assert!(host.address.is_empty() && host.cert_pin.is_empty() && host.token.is_empty());
        assert_eq!(host.core_id, None, "the id is not enforced: it is this very core");
        // The loopback listener entry is the same core: it says so instead.
        assert_eq!(planned.skipped, vec![Skipped { what: "studio".into(), why: SOCKET_INSTEAD.into() }]);
        // The pair the launch code needs on every launch: the socket and the core's id.
        assert_eq!(
            local_core(&store),
            Some(("/run/user/1000/regina-core/default.sock".to_string(), Some("0123456789abcdef".to_string())))
        );
        assert_eq!(local_core(&OldStore::default()), None, "no socket, no core to add");
        // The socket is presence only in a Debug line, like the token.
        let shown = format!("{store:?}");
        assert!(!shown.contains("regina-core/default.sock") && shown.contains("<a socket>"), "{shown}");
        assert!(!shown.contains(TOKEN), "{shown}");
    }

    #[test]
    fn the_old_settings_map_onto_this_apps() {
        let s = |json: &str| settings_plan(&OldStore { settings: Some(json.into()), ..Default::default() });
        // Nothing there: nothing found, nothing carried.
        let none = settings_plan(&OldStore::default());
        assert!(!none.found && none == LegacySettings::default());
        // The old dark presets, the paper one, and a theme this app also has.
        for name in ["graphite", "ink", "moss", "atom-one-dark"] {
            assert_eq!(s(&format!("{{\"theme\":\"{name}\"}}")).theme_id, "regina-dark", "{name}");
        }
        assert_eq!(s("{\"theme\":\"paper\"}").theme_id, "regina-light");
        assert_eq!(s("{\"theme\":\"nord\"}").theme_id, "nord");
        assert_eq!(s("{\"theme\":\"win98\"}").theme_id, "");
        assert_eq!(s("{\"theme\":{\"light\":\"paper\",\"dark\":\"ink\"}}").theme_id, "regina-dark");
        assert_eq!(
            s("{\"theme\":{\"light\":\"paper\",\"dark\":\"ink\"},\"appearance\":\"light\"}").theme_id,
            "regina-light"
        );
        assert_eq!(s("{\"theme\":{\"light\":\"paper\"}}").theme_id, "");
        assert_eq!(s("{\"theme\":null}").theme_id, "");
        // Appearance, font (this app's spelling), size (clamped and rounded), switches.
        assert_eq!(s("{\"appearance\":\"system\"}").appearance, "auto");
        assert_eq!(s("{\"appearance\":\"light\"}").appearance, "light");
        assert_eq!(s("{\"appearance\":\"dark\"}").appearance, "dark");
        assert_eq!(s("{\"appearance\":\"purple\"}").appearance, "");
        assert_eq!(s("{\"font\":\"jetbrains mono\"}").font_family, "JetBrains Mono");
        assert_eq!(s("{\"font\":\"\"}").font_family, "");
        assert_eq!(s("{\"font\":\"Comic Sans\"}").font_family, "Comic Sans", "any installed family may be named");
        assert_eq!(s("{\"font_size\":15.4}").font_size, 15.0);
        assert_eq!(s("{\"font_size\":99}").font_size, settings::FONT_SIZE.1);
        assert_eq!(s("{\"font_size\":\"big\"}").font_size, 0.0);
        assert_eq!(s("{\"echo_prediction\":true}").echo_prediction, "on");
        assert_eq!(s("{\"echo_prediction\":false}").echo_prediction, "off");
        assert_eq!(s("{}").echo_prediction, "");
        assert_eq!(s("{\"echo_prediction_underline\":true}").prediction_underline, "on");
        assert_eq!(s("{\"option_as_alt\":\"left\"}").option_as_alt, "on");
        assert_eq!(s("{\"option_as_alt\":\"right\"}").option_as_alt, "on");
        assert_eq!(s("{\"option_as_alt\":\"on\"}").option_as_alt, "on");
        assert_eq!(s("{\"option_as_alt\":\"off\"}").option_as_alt, "off");
        assert_eq!(s("{\"option_as_alt\":\"auto\"}").option_as_alt, "");
        // A file that is not an object is not a settings file.
        assert!(!s("[]").found && !s("{not json").found);
    }
}
