//! Pairing a device (the phone app) with this core's direct listeners.
//!
//! `pair.begin` (from this machine only) makes a short-lived, single-use
//! pairing secret. The device dials `quic_listen` or `tcp_listen` with it as
//! its REGINA-AUTH token; such a connection may only say `hello` and call
//! `pair.redeem`, which trades the secret for the device's own long-lived
//! token. Only that token's SHA-256 is kept (`devices.json` in the state
//! directory, like `quic_clients` keeps them in config.toml), so the code a
//! camera can see is worthless minutes later, and each device can be revoked
//! on its own (`pair.revoke`) without touching the shared `quic_auth_token`.
//!
//! Secrets live in memory only: a core restart voids every code not yet used.

use crate::api::DirectClient;
use crate::rpc::RpcError;
use regina_wire::auth::constant_time_eq;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

pub const DEVICES_FILE: &str = "devices.json";
/// How long a code works unless asked otherwise.
pub const DEFAULT_TTL_S: u32 = 600;
pub const MAX_TTL_S: u32 = 3600;
/// Codes waiting at once; the oldest goes first.
pub const MAX_PENDING: usize = 8;
pub const MAX_DEVICES: usize = 64;
/// Random bytes in a secret and in a device token (base64url: 43 characters).
const SECRET_BYTES: usize = 32;

/// A paired device as kept on disk: its name and its token's SHA-256.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub token_sha256: String,
    pub created_ms: u64,
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    #[serde(default)]
    devices: Vec<Device>,
}

struct Pending {
    digest: [u8; 32],
    expires_ms: u64,
}

#[derive(Default)]
struct State {
    devices: Vec<(Device, [u8; 32])>,
    pending: Vec<Pending>,
    /// Connections made with each device's key, ended when it is revoked.
    live: Vec<(String, Weak<crate::wire::Conn>)>,
}

/// What a REGINA-AUTH token proved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verified {
    /// The shared `quic_auth_token`.
    Shared,
    /// A `quic_clients` key.
    Client(DirectClient),
    /// A paired device's token.
    Device(DirectClient),
    /// A pairing secret, not used yet: this connection may only redeem it.
    Pairing([u8; 32]),
}

pub struct Devices {
    path: Option<PathBuf>,
    state: Mutex<State>,
}

fn now_ms() -> u64 {
    crate::runtime::now_ms()
}

fn digest(token: &[u8]) -> [u8; 32] {
    Sha256::digest(token).into()
}

fn random_token() -> Result<String, RpcError> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; SECRET_BYTES];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| RpcError::new("internal", "no randomness available", ""))?;
    Ok(base64url(&bytes))
}

/// Unpadded base64url (RFC 4648 §5).
pub fn base64url(bytes: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..chunk.len() + 1 {
            out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// A device name as given, made safe to show and keep: printable, trimmed, at most 64 characters.
fn clean_name(name: &str) -> String {
    let cleaned: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() { "device".into() } else { cleaned.into() }
}

impl Devices {
    /// Paired devices from `state_dir`. A file that does not parse is moved
    /// aside (`devices.json.bad`) with a warning: nobody is admitted by it.
    pub fn load(state_dir: &Path) -> Devices {
        let path = state_dir.join(DEVICES_FILE);
        let file: File = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                let _ = writeln!(io::stderr(), "core: cannot read {DEVICES_FILE}, no device is paired: {e}");
                let _ = std::fs::rename(&path, state_dir.join("devices.json.bad"));
                File::default()
            }),
            Err(_) => File::default(),
        };
        let devices = file
            .devices
            .into_iter()
            .filter_map(|d| regina_wire::pin::parse_sha256_hex(&d.token_sha256).ok().map(|h| (d, h)))
            .collect();
        Devices { path: Some(path), state: Mutex::new(State { devices, ..State::default() }) }
    }

    /// Kept nowhere (tests).
    pub fn in_memory() -> Devices {
        Devices { path: None, state: Mutex::new(State::default()) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn save(&self, st: &State) -> Result<(), RpcError> {
        let Some(path) = &self.path else { return Ok(()) };
        let file = File { devices: st.devices.iter().map(|(d, _)| d.clone()).collect() };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|e| RpcError::new("internal", e.to_string(), ""))?;
        crate::paths::write_atomic(path, &bytes)
            .map_err(|e| RpcError::new("internal", format!("cannot save {DEVICES_FILE}: {e}"), ""))
    }

    pub fn is_empty(&self) -> bool {
        self.lock().devices.is_empty()
    }

    /// A device token or a pairing secret, compared in constant time against
    /// every kept one; None for anything else.
    pub fn verify(&self, token: &[u8]) -> Option<Verified> {
        let d = digest(token);
        let now = now_ms();
        let mut st = self.lock();
        st.pending.retain(|p| p.expires_ms > now);
        let mut found = None;
        for (device, key) in &st.devices {
            if constant_time_eq(&d, key) && found.is_none() {
                found = Some(Verified::Device(DirectClient { name: device.name.clone(), read_only: false }));
            }
        }
        for p in &st.pending {
            if constant_time_eq(&d, &p.digest) && found.is_none() {
                found = Some(Verified::Pairing(p.digest));
            }
        }
        found
    }

    /// A new pairing secret, good for `ttl_s` seconds or one redeem.
    pub fn begin(&self, ttl_s: u32) -> Result<(String, u64), RpcError> {
        if ttl_s == 0 || ttl_s > MAX_TTL_S {
            return Err(RpcError::invalid_params(format!("ttl_s must be 1..={MAX_TTL_S}")));
        }
        let secret = random_token()?;
        let expires_ms = now_ms() + u64::from(ttl_s) * 1000;
        let mut st = self.lock();
        let now = now_ms();
        st.pending.retain(|p| p.expires_ms > now);
        while st.pending.len() >= MAX_PENDING {
            st.pending.remove(0);
        }
        st.pending.push(Pending { digest: digest(secret.as_bytes()), expires_ms });
        Ok((secret, expires_ms))
    }

    /// Trades the secret this connection authenticated with for a device
    /// token. The secret is used up whatever happens next.
    pub fn redeem(&self, secret: &[u8; 32], name: &str) -> Result<(String, String), RpcError> {
        let mut st = self.lock();
        let now = now_ms();
        let was_good = st.pending.iter().any(|p| constant_time_eq(&p.digest, secret) && p.expires_ms > now);
        st.pending.retain(|p| !constant_time_eq(&p.digest, secret) && p.expires_ms > now);
        if !was_good {
            return Err(RpcError::new("expired", "this pairing code was used or has expired", "make a new one: pair"));
        }
        if st.devices.len() >= MAX_DEVICES {
            return Err(RpcError::new(
                "full",
                format!("{MAX_DEVICES} devices are paired"),
                "remove one: pair rm <name>",
            ));
        }
        let base = clean_name(name);
        let mut name = base.clone();
        let mut n = 2;
        while st.devices.iter().any(|(d, _)| d.name == name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        let token = random_token()?;
        let key = digest(token.as_bytes());
        let device = Device { name: name.clone(), token_sha256: regina_wire::pin::hex(&key), created_ms: now };
        st.devices.push((device, key));
        if let Err(e) = self.save(&st) {
            st.devices.pop();
            return Err(e);
        }
        Ok((name, token))
    }

    pub fn list(&self) -> Vec<Device> {
        self.lock().devices.iter().map(|(d, _)| d.clone()).collect()
    }

    /// Forgets a device and ends its open connections.
    pub fn revoke(&self, name: &str) -> Result<Device, RpcError> {
        let mut st = self.lock();
        let at = st
            .devices
            .iter()
            .position(|(d, _)| d.name == name)
            .ok_or_else(|| RpcError::new("not_found", format!("no paired device {name:?}"), "see: pair ls"))?;
        let (device, key) = st.devices.remove(at);
        if let Err(e) = self.save(&st) {
            st.devices.insert(at, (device, key));
            return Err(e);
        }
        st.live.retain(|(n, conn)| {
            if n != name {
                return conn.strong_count() > 0;
            }
            if let Some(conn) = conn.upgrade() {
                conn.end.notify_one();
            }
            false
        });
        Ok(device)
    }

    /// A connection proved itself: remember what it may do.
    pub fn admit(&self, verified: Verified, conn: &Arc<crate::wire::Conn>) {
        match verified {
            Verified::Shared => {}
            Verified::Client(client) => {
                let _ = conn.client.set(client);
            }
            Verified::Device(client) => {
                let mut st = self.lock();
                st.live.retain(|(_, c)| c.strong_count() > 0);
                st.live.push((client.name.clone(), Arc::downgrade(conn)));
                drop(st);
                let _ = conn.client.set(client);
            }
            Verified::Pairing(secret) => {
                let _ = conn.pairing.set(secret);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The API.

#[derive(Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct PairBeginParams {
    /// Seconds the code works (default 600, at most 3600).
    #[serde(default)]
    pub ttl_s: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
pub struct PairBeginResult {
    /// The one-time secret: the device's REGINA-AUTH token for `pair.redeem`.
    pub secret: String,
    pub expires_ms: u64,
    pub core: crate::api::CoreInfo,
    /// The bound QUIC listener (`quic_listen`), as bound.
    pub quic_addr: Option<String>,
    /// The bound TLS-over-TCP listener (`tcp_listen`), as bound.
    pub tcp_addr: Option<String>,
    /// SHA-256 of the listeners' certificate.
    pub cert_sha256: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairRedeemParams {
    /// What to call this device (`Pixel 8`); made unique with a suffix.
    pub name: String,
}

#[derive(Serialize, JsonSchema)]
pub struct PairRedeemResult {
    /// The name it is kept under.
    pub name: String,
    /// This device's own token: its REGINA-AUTH token from now on. Shown once.
    pub token: String,
}

#[derive(Serialize, JsonSchema)]
pub struct DeviceView {
    pub name: String,
    pub created_ms: u64,
}

#[derive(Serialize, JsonSchema)]
pub struct PairListResult {
    pub devices: Vec<DeviceView>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairRevokeParams {
    pub name: String,
}

/// Pairing is set up from this machine: not over a direct connection.
fn local_only(call: &crate::api::Call<'_>) -> Result<(), RpcError> {
    let direct = call
        .conn
        .and_then(|conn| conn.arrived.get().cloned())
        .or_else(|| crate::server::ARRIVED.try_with(Clone::clone).ok());
    match direct {
        Some(_) => Err(RpcError::new("forbidden", "pairing is managed on the core's own machine", "run pair there")),
        None => Ok(()),
    }
}

pub(crate) async fn pair_begin(call: &crate::api::Call<'_>, p: PairBeginParams) -> Result<PairBeginResult, RpcError> {
    local_only(call)?;
    let quic = call.quic_info.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let tcp = call.tcp_info.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let cert = match (&quic, &tcp) {
        (Some((_, sha)), _) | (None, Some((_, sha))) => sha.clone(),
        (None, None) => {
            return Err(RpcError::new(
                "unavailable",
                "no direct listener is bound",
                "set quic_listen (and tcp_listen for networks that drop UDP) with quic_auth_token or quic_clients in config.toml, then restart the core",
            ));
        }
    };
    let (secret, expires_ms) = call.devices.begin(p.ttl_s.unwrap_or(DEFAULT_TTL_S))?;
    Ok(PairBeginResult {
        secret,
        expires_ms,
        core: call.info.clone(),
        quic_addr: quic.map(|q| q.0),
        tcp_addr: tcp.map(|t| t.0),
        cert_sha256: cert,
    })
}

pub(crate) async fn pair_redeem(
    call: &crate::api::Call<'_>,
    p: PairRedeemParams,
) -> Result<PairRedeemResult, RpcError> {
    let Some(secret) = call.conn.and_then(|c| c.pairing.get().copied()) else {
        return Err(RpcError::new(
            "forbidden",
            "only a connection made with a pairing code can redeem one",
            "dial in framed mode with the code's secret as the token",
        ));
    };
    let (name, token) = call.devices.redeem(&secret, &p.name)?;
    let _ = writeln!(io::stderr(), "core: paired device {name:?}");
    Ok(PairRedeemResult { name, token })
}

pub(crate) async fn pair_list(call: &crate::api::Call<'_>, _: crate::api::Empty) -> Result<PairListResult, RpcError> {
    local_only(call)?;
    Ok(PairListResult {
        devices: call
            .devices
            .list()
            .into_iter()
            .map(|d| DeviceView { name: d.name, created_ms: d.created_ms })
            .collect(),
    })
}

pub(crate) async fn pair_revoke(call: &crate::api::Call<'_>, p: PairRevokeParams) -> Result<DeviceView, RpcError> {
    local_only(call)?;
    let d = call.devices.revoke(&p.name)?;
    let _ = writeln!(io::stderr(), "core: removed paired device {:?}", d.name);
    Ok(DeviceView { name: d.name, created_ms: d.created_ms })
}

/// What a pairing connection may call.
pub const PAIRING_METHODS: &[&str] = &["hello", "pair.redeem"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_good_once_and_then_names_a_device() {
        let devices = Devices::in_memory();
        let (secret, expires) = devices.begin(60).unwrap();
        assert!(expires > now_ms());
        assert_eq!(secret.len(), 43);
        let Some(Verified::Pairing(d)) = devices.verify(secret.as_bytes()) else { panic!("a fresh secret verifies") };
        let (name, token) = devices.redeem(&d, "Pixel\u{7} 8 ").unwrap();
        assert_eq!(name, "Pixel 8", "controls and spaces are dropped");
        assert_ne!(token, secret);
        assert_eq!(
            devices.verify(token.as_bytes()),
            Some(Verified::Device(DirectClient { name: "Pixel 8".into(), read_only: false }))
        );
        assert!(devices.verify(secret.as_bytes()).is_none(), "a used secret admits nobody");
        assert_eq!(devices.redeem(&d, "again").unwrap_err().kind, "expired");
        // The same name again gets a suffix.
        let (s2, _) = devices.begin(60).unwrap();
        let Some(Verified::Pairing(d2)) = devices.verify(s2.as_bytes()) else { panic!() };
        assert_eq!(devices.redeem(&d2, "Pixel 8").unwrap().0, "Pixel 8-2");
    }

    #[test]
    fn an_expired_secret_admits_nobody() {
        let devices = Devices::in_memory();
        let (secret, _) = devices.begin(60).unwrap();
        devices.lock().pending[0].expires_ms = now_ms() - 1;
        assert!(devices.verify(secret.as_bytes()).is_none());
        assert_eq!(devices.redeem(&digest(secret.as_bytes()), "x").unwrap_err().kind, "expired");
        assert!(devices.begin(0).is_err());
        assert!(devices.begin(MAX_TTL_S + 1).is_err());
    }

    #[test]
    fn pending_secrets_are_bounded_and_devices_revocable() {
        let devices = Devices::in_memory();
        let first = devices.begin(60).unwrap().0;
        for _ in 0..MAX_PENDING {
            devices.begin(60).unwrap();
        }
        assert!(devices.verify(first.as_bytes()).is_none(), "the oldest code went first");
        let (s, _) = devices.begin(60).unwrap();
        let Some(Verified::Pairing(d)) = devices.verify(s.as_bytes()) else { panic!() };
        let (name, token) = devices.redeem(&d, "tablet").unwrap();
        let conn = Arc::new(crate::wire::Conn::default());
        devices.admit(devices.verify(token.as_bytes()).unwrap(), &conn);
        assert_eq!(conn.client.get().unwrap().name, "tablet");
        assert_eq!(devices.list().len(), 1);
        devices.revoke(&name).unwrap();
        assert!(devices.verify(token.as_bytes()).is_none());
        assert!(devices.list().is_empty());
        assert_eq!(devices.revoke(&name).unwrap_err().kind, "not_found");
        // Its open connection was told to end (a stored permit).
        let ended = futures_lite_now(conn.end.notified());
        assert!(ended, "the revoked device's connection ends");
    }

    #[test]
    fn a_pairing_connection_may_only_say_hello_and_redeem() {
        use serde_json::json;
        let ok = |r: serde_json::Value| crate::quic::pairing_call(&r).is_ok();
        assert!(ok(json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {"framed": true}})));
        assert!(ok(json!({"id": 2, "method": "pair.redeem", "params": {"name": "x"}})));
        assert!(!ok(json!({"id": 1, "method": "hello", "params": {"core": {"id": "x", "name": "y"}}})));
        for m in ["terminal.list", "pair.begin", "pair.list", "terminal.attach", "file.read", "$/cancelRequest"] {
            assert!(!ok(json!({"id": 3, "method": m})), "{m}");
        }
        assert!(!ok(json!({})), "not a request");
        let conn = crate::wire::Conn::default();
        let _ = conn.pairing.set([7; 32]);
        assert!(crate::quic::read_only(&conn), "a pairing connection never types");
        let refused =
            crate::quic::guard_call(&conn, br#"{"jsonrpc":"2.0","id":9,"method":"terminal.run","params":{}}"#);
        let reply = refused.unwrap_err().unwrap();
        assert_eq!(reply["error"]["data"]["kind"], "forbidden");
        assert_eq!(reply["id"], 9);
        assert_eq!(
            crate::quic::guard_call(&conn, br#"{"jsonrpc":"2.0","id":1,"method":"hello","params":{}}"#),
            Ok(None)
        );
    }

    /// Polls a future once.
    fn futures_lite_now(f: impl std::future::Future<Output = ()>) -> bool {
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let mut f = std::pin::pin!(f);
        f.as_mut().poll(&mut cx).is_ready()
    }

    #[test]
    fn devices_persist_as_digests_only_and_a_broken_file_admits_nobody() {
        let dir = std::env::temp_dir().join(format!("hc-pairing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let devices = Devices::load(&dir);
        let (s, _) = devices.begin(60).unwrap();
        let Some(Verified::Pairing(d)) = devices.verify(s.as_bytes()) else { panic!() };
        let (_, token) = devices.redeem(&d, "phone").unwrap();
        let text = std::fs::read_to_string(dir.join(DEVICES_FILE)).unwrap();
        assert!(!text.contains(&token), "the token itself is never written");
        assert!(text.contains(&regina_wire::pin::hex(&digest(token.as_bytes()))));
        let again = Devices::load(&dir);
        assert!(matches!(again.verify(token.as_bytes()), Some(Verified::Device(_))));
        std::fs::write(dir.join(DEVICES_FILE), b"{not json").unwrap();
        let broken = Devices::load(&dir);
        assert!(broken.verify(token.as_bytes()).is_none());
        assert!(dir.join("devices.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
