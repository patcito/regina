//! The one host store across app restarts: a host paired (by a scanned code
//! or a `regina://pair` link) is listed again on the next launch, with its
//! token and certificate pin, and a host the person removed stays removed.
//!
//! Each "launch" is a fresh `Regina` and a fresh `Store`, as a new app process
//! gets: the store is opened with the secrets the previous process persisted
//! (the host's snapshot of the kept secrets), and app storage is a real folder
//! on disk that outlives the process, the way Android's `filesDir` and the
//! iOS app container do. Every storage request the data source makes is run
//! against that folder (`fs.readFile`, `fs.atomicWriteFile`, ...), so what is
//! listed after a restart is only what was really written.

use exact_data_seam::{Answer, DataSource, Outcome, Store, Value};
use regina_data::Regina;
use serde_json::json;
use std::path::PathBuf;

const PIN: &str = "882e511b76453d26680e0e54575ca4df684bff47ab4206428760d0a0daef5a4a";
const TOKEN: &str = "restart-test-token-0123456789abcdef";
const SECRET: &str = "regina-hosts";

fn s(v: &str) -> Value {
    Value::str(v)
}

fn field(v: &Value, i: usize) -> &Value {
    match v {
        Value::Record(items) => &items[i],
        other => panic!("not a record: {other:?}"),
    }
}

fn list(v: &Value) -> Vec<Value> {
    match v {
        Value::List(items) => items.iter().cloned().collect(),
        other => panic!("not a list: {other:?}"),
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as f64
}

/// A pairing link as `rgn pair` prints it, for a core that is not running
/// (nothing here needs the connection, only the store).
fn link(port: u16, name: &str) -> String {
    format!(
        "regina://pair?v=1&n={name}&id=c0ffee{port}&q=127.0.0.1%3A{port}&t=127.0.0.1%3A{}&pin={PIN}&tok={TOKEN}",
        port + 1
    )
}

/// App storage on disk: `app:/data`, `app:/cache` and `app:/tmp` are folders
/// under one scratch root that every launch of the test shares.
struct Disk {
    root: PathBuf,
}

impl Disk {
    fn new(tag: &str) -> Disk {
        let root = std::env::temp_dir().join(format!("rgd-restart-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["data", "cache", "tmp"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        Disk { root }
    }

    fn path(&self, app: &str) -> PathBuf {
        let tail = app.strip_prefix("app:/").expect("an app:/ path");
        self.root.join(tail)
    }

    fn hosts_file(&self) -> Option<String> {
        std::fs::read_to_string(self.root.join("data/hosts.json")).ok()
    }

    /// Runs one portable storage request the way a host does, answering its outcome.
    fn run(&self, request: &[u8]) -> Outcome {
        let req: serde_json::Value = serde_json::from_slice(request).unwrap();
        let op = req["op"].as_str().unwrap_or_default();
        let args = &req["args"];
        let path = args["path"].as_str().unwrap_or_default();
        let result: Result<serde_json::Value, String> = (|| {
            if !path.starts_with("app:/") {
                return Err(format!("{op}: not an app path: {path}"));
            }
            let at = self.path(path);
            match op {
                "fs.readFile" => {
                    let bytes = std::fs::read(&at).map_err(|e| e.to_string())?;
                    Ok(json!({ "base64": base64(&bytes) }))
                }
                "fs.writeFile" | "fs.atomicWriteFile" => {
                    let text = args["text"].as_str().ok_or("text only here")?;
                    let tmp = at.with_extension("tmp-write");
                    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
                    std::fs::rename(&tmp, &at).map_err(|e| e.to_string())?;
                    Ok(serde_json::Value::Null)
                }
                "fs.mkdir" => std::fs::create_dir_all(&at).map(|_| serde_json::Value::Null).map_err(|e| e.to_string()),
                _ => Ok(serde_json::Value::Null),
            }
        })();
        let value = match result {
            Ok(v) => v,
            Err(e) => json!({ "error": e }),
        };
        Outcome::Storage(serde_json::to_vec(&value).unwrap())
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// One app process: its data source and the store the host opened for it.
struct Launch<'d> {
    r: Regina,
    store: Store,
    disk: &'d Disk,
}

impl<'d> Launch<'d> {
    /// A launch whose store opens with `secrets` (what the last process persisted).
    fn new(disk: &'d Disk, secrets: Option<String>) -> Launch<'d> {
        std::env::set_var("REGINA_NO_OLD_IMPORT", "1");
        std::env::set_var("REGINA_SETTINGS_FILE", "off");
        let grants = Regina::default().grants().to_string();
        let seed: Vec<(String, Vec<u8>)> = secrets.map(|s| (SECRET.to_string(), s.into_bytes())).into_iter().collect();
        Launch { r: Regina::default(), store: Store::new(&grants, seed), disk }
    }

    /// What this process leaves for the next one: the kept secret (the host persists the store's writes).
    fn quit(self) -> Option<String> {
        self.store.get(SECRET).map(str::to_string)
    }

    fn ask(&mut self, source: &str, args: &[Value]) -> Value {
        let mut answer = self.r.answer(&mut self.store, source, args).unwrap();
        for _ in 0..16 {
            match answer {
                Answer::Now(v) => return v,
                Answer::Later(request) => {
                    let bytes = request.storage.clone().unwrap_or_else(|| panic!("{source}: a request that is not storage"));
                    let outcome = self.disk.run(&bytes);
                    answer = self.r.parse(&mut self.store, source, args, outcome).unwrap();
                }
            }
        }
        panic!("{source} kept answering later");
    }

    /// The host list (Settings > Hosts) as (id, name, endpoint).
    fn hosts(&mut self) -> Vec<(String, String, String)> {
        let rows = self.ask("hosts", &[Value::Number(now()), Value::Bool(false)]);
        list(&rows).iter().map(|h| (text(field(h, 0)), text(field(h, 1)), text(field(h, 2)))).collect()
    }

    fn pair(&mut self, code: &str) -> String {
        let paired = self.ask("pairPayload", &[s(code), Value::Bool(false), Value::Bool(false)]);
        assert_eq!(field(&paired, 0), &Value::Bool(true), "{paired:?}");
        text(field(&paired, 3))
    }
}

fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn a_paired_host_is_listed_again_after_a_restart() {
    let _one = one_at_a_time();
    let disk = Disk::new("paired");

    // First launch: nothing paired. A scanned code (or a deep link) pairs the host.
    let mut first = Launch::new(&disk, None);
    assert!(first.hosts().is_empty());
    let id = first.pair(&link(47811, "remote"));
    assert_eq!(first.hosts().len(), 1);
    let kept = first.quit();

    // What reached disk names the host, and no secret is in it.
    let file = disk.hosts_file().expect("the hosts file was written");
    assert!(file.contains("127.0.0.1"), "{file}");
    assert!(!file.contains(TOKEN), "no token in app storage");
    assert!(kept.as_deref().is_some_and(|s| s.contains(TOKEN) && s.contains(PIN)), "the token and pin are kept as the secret");

    // Second launch: the host is there, with the same id, and its credentials.
    let mut second = Launch::new(&disk, kept);
    let hosts = second.hosts();
    assert_eq!(hosts.len(), 1, "the paired host survives the restart: {hosts:?}");
    assert_eq!(hosts[0].0, id);
    assert_eq!(hosts[0].1, "remote");
    let config = second.r.core().all_configs().into_iter().find(|c| c.id == id).expect("its config is loaded");
    assert_eq!(config.token, TOKEN);
    assert_eq!(config.cert_sha256, PIN);
}

#[test]
fn a_pairing_link_opened_at_a_cold_start_is_kept() {
    // The link opens the app: the pairing is the first thing asked, before any
    // screen has read the hosts file.
    let _one = one_at_a_time();
    let disk = Disk::new("cold");
    let mut first = Launch::new(&disk, None);
    let id = first.pair(&link(47821, "linked"));
    let kept = first.quit();

    let mut second = Launch::new(&disk, kept);
    let hosts = second.hosts();
    assert_eq!(hosts.iter().map(|h| h.0.clone()).collect::<Vec<_>>(), vec![id]);
}

#[test]
fn a_removed_host_stays_removed_after_a_restart() {
    let _one = one_at_a_time();
    let disk = Disk::new("removed");
    let mut first = Launch::new(&disk, None);
    let a = first.pair(&link(47831, "one"));
    let b = first.pair(&link(47841, "two"));
    let kept = first.quit();

    let mut second = Launch::new(&disk, kept);
    assert_eq!(second.hosts().len(), 2);
    let removed = second.ask("removeHost", &[s(&a)]);
    assert_eq!(field(&removed, 0), &Value::Bool(true), "{removed:?}");
    let kept = second.quit();
    assert!(kept.as_deref().is_some_and(|s| !s.contains(&format!("\"{a}\""))), "the removed host's secret is dropped");

    let mut third = Launch::new(&disk, kept);
    let hosts = third.hosts();
    assert_eq!(hosts.iter().map(|h| h.0.clone()).collect::<Vec<_>>(), vec![b], "only the host that was kept");
}

#[test]
fn a_hosts_file_from_an_older_build_still_loads() {
    // A build before the address candidates kept one address per transport.
    let _one = one_at_a_time();
    let disk = Disk::new("older");
    std::fs::write(
        disk.root.join("data/hosts.json"),
        r#"{"version":1,"next_id":2,"hosts":[{"id":"h1","name":"old","address":"127.0.0.1","port":4443,"tcp_address":"127.0.0.1:4444"}]}"#,
    )
    .unwrap();
    let secrets = format!(r#"{{"h1":{{"token":"{TOKEN}","cert":"{PIN}"}}}}"#);
    let mut launch = Launch::new(&disk, Some(secrets));
    let hosts = launch.hosts();
    assert_eq!(hosts.len(), 1, "{hosts:?}");
    assert_eq!(hosts[0].1, "old");
    assert_eq!(launch.r.core().all_configs()[0].token, TOKEN);
}
