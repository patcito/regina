//! The core's shared state: the registry of terminals, documents, holders,
//! clients and the state writer.

use crate::config::Config;
use crate::conn::Conn;
use crate::events::{Events, Filter};
use crate::holder::HolderLink;
use crate::paths::Paths;
use crate::record::RegistryFile;
use crate::store::{self, Identity};
use crate::term::Term;
use regina_proto::{RpcError, ids};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub const RUNNING: u8 = 0;
pub const STOPPING: u8 = 1;
pub const RESTARTING: u8 = 2;

#[derive(Default)]
pub struct Registry {
    pub terms: BTreeMap<u32, Arc<Term>>,
    pub next_id: u64,
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Default, Clone)]
pub struct Direct {
    pub quic_addr: Option<String>,
    pub cert_sha256: Option<String>,
}

pub struct Core {
    pub paths: Paths,
    pub config: Config,
    pub config_error: Option<RpcError>,
    pub ident: Identity,
    pub host_id: String,
    pub pid: u32,
    pub started: Instant,
    pub reg: Mutex<Registry>,
    pub events: Events,
    pub docs: Mutex<crate::docs::Docs>,
    pub holders: Mutex<Vec<Arc<HolderLink>>>,
    holder_start: tokio::sync::Mutex<()>,
    pub clients: Mutex<Vec<Weak<Conn>>>,
    pub state: AtomicU8,
    pub shutdown: Notify,
    dirty: AtomicBool,
    save_wake: Notify,
    save_lock: tokio::sync::Mutex<()>,
    activity: AtomicU64,
    pub direct: Mutex<Direct>,
    pub linger: Mutex<(Option<bool>, Option<String>)>,
    pub puts: Mutex<std::collections::HashMap<String, crate::api::files::PutTransfer>>,
    pub exec_slots: tokio::sync::Semaphore,
    pub complete_slots: tokio::sync::Semaphore,
    /// `terminal.paths`: its slots, rate window and cache (api/paths.rs).
    pub path_checks: crate::api::paths::PathChecks,
    /// `file.list`: its slots and rate window (api/listing.rs).
    pub listings: crate::api::listing::Listings,
    pub machines: crate::machines::Machines,
    pub installed_by: Option<String>,
    /// A previous server's state found at start (H9): offered once, until imported.
    pub previous: Mutex<Option<crate::previous::Found>>,
    /// The `server.import_previous` this core started and that still runs:
    /// the folder it imports (one at a time).
    pub import_running: Mutex<Option<String>>,
    /// Set by `server.restart {for_import}` once this core agreed to hand
    /// over for an import: from then on no terminal starts here (H9).
    pub importing: AtomicBool,
    /// The Telegram bridge (docs/telegram-bridge.md).
    pub telegram: crate::telegram::Bridge,
    /// Custom blocks plugin registry, persistence, and HTTP bridge (docs/blocks.md).
    pub blocks: crate::blocks::Blocks,
    /// Status of automatic agent resume hook installation (Claude Code, Codex).
    pub resume_hooks: Mutex<crate::resume_hooks::ResumeHooksStatus>,
}

impl Core {
    pub fn new(paths: Paths, config: Config, config_error: Option<RpcError>, ident: Identity) -> Arc<Core> {
        let docs = crate::docs::Docs::load(&paths.state);
        let installed_by = crate::platform::installed_by();
        Arc::new(Core {
            paths,
            config,
            config_error,
            ident,
            host_id: store::host_id(),
            pid: std::process::id(),
            started: Instant::now(),
            reg: Mutex::new(Registry { next_id: 1, ..Default::default() }),
            events: Events::default(),
            docs: Mutex::new(docs),
            holders: Mutex::new(Vec::new()),
            holder_start: tokio::sync::Mutex::new(()),
            clients: Mutex::new(Vec::new()),
            state: AtomicU8::new(RUNNING),
            shutdown: Notify::new(),
            dirty: AtomicBool::new(false),
            save_wake: Notify::new(),
            save_lock: tokio::sync::Mutex::new(()),
            activity: AtomicU64::new(1),
            direct: Mutex::new(Direct::default()),
            linger: Mutex::new((None, None)),
            puts: Mutex::new(Default::default()),
            exec_slots: tokio::sync::Semaphore::new(16),
            complete_slots: tokio::sync::Semaphore::new(4),
            path_checks: Default::default(),
            listings: Default::default(),
            machines: crate::machines::Machines::default(),
            installed_by,
            previous: Mutex::new(None),
            import_running: Mutex::new(None),
            importing: AtomicBool::new(false),
            telegram: crate::telegram::Bridge::default(),
            blocks: crate::blocks::Blocks::default(),
            resume_hooks: Mutex::new(crate::resume_hooks::ResumeHooksStatus::default()),
        })
    }

    pub fn stopping(&self) -> bool {
        self.state.load(Ordering::Relaxed) != RUNNING
    }

    pub fn next_activity(&self) -> u64 {
        self.activity.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn core_info(&self) -> Value {
        json!({"id": self.ident.id, "name": self.ident.name})
    }

    // ----------------------------------------------------------- registry

    pub fn term(&self, num: u32) -> Option<Arc<Term>> {
        self.reg.lock().unwrap().terms.get(&num).cloned()
    }

    pub fn terms(&self) -> Vec<Arc<Term>> {
        self.reg.lock().unwrap().terms.values().cloned().collect()
    }

    /// Finds a local terminal by id or name (A5): a name means the live one,
    /// else the newest finished one.
    pub fn find(&self, what: &str) -> Result<Arc<Term>, RpcError> {
        let not_found = || RpcError::not_found(format!("no terminal {what:?}")).hint("see `rgn ls --all`");
        if ids::is_id(what) {
            let n = ids::number(what).ok_or_else(not_found)?;
            return u32::try_from(n).ok().and_then(|n| self.term(n)).ok_or_else(not_found);
        }
        let terms = self.terms();
        let mut best: Option<(bool, u32, Arc<Term>)> = None;
        for t in terms {
            let (name, live) = {
                let st = t.lock();
                (st.rec.name.clone(), st.rec.live())
            };
            if name.as_deref() == Some(what) {
                let key = (live, t.num);
                if best.as_ref().is_none_or(|(l, n, _)| key > (*l, *n)) {
                    best = Some((live, t.num, t));
                }
            }
        }
        best.map(|b| b.2).ok_or_else(not_found)
    }

    /// The next terminal number (never reused, T1).
    pub fn alloc_id(&self) -> Result<u32, RpcError> {
        let mut r = self.reg.lock().unwrap();
        let n = r.next_id.max(1);
        if n > u64::from(u32::MAX) {
            return Err(RpcError::unavailable("this core has used every terminal id"));
        }
        r.next_id = n + 1;
        Ok(n as u32)
    }

    pub fn insert(&self, t: Arc<Term>) {
        self.reg.lock().unwrap().terms.insert(t.num, t);
        self.dirty();
    }

    pub fn remove(&self, t: &Term) {
        self.reg.lock().unwrap().terms.remove(&t.num);
        let _ = std::fs::remove_file(self.paths.state.join("screens").join(format!("{}.snap", t.addr)));
        let _ = std::fs::remove_dir_all(self.paths.state.join("files").join(&t.addr));
        self.dirty();
    }

    pub fn name_taken(&self, name: &str, except: Option<u32>) -> bool {
        self.terms().iter().any(|t| Some(t.num) != except && {
            let st = t.lock();
            st.rec.live() && st.rec.name.as_deref() == Some(name)
        })
    }

    /// Records matching an event filter (subscribe snapshot, `missed`).
    pub fn snapshot(&self, f: &Filter) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .terms()
            .iter()
            .filter_map(|t| {
                let st = t.lock();
                f.matches(&t.addr, st.rec.parent.as_deref(), &st.rec.labels).then(|| st.rec.api())
            })
            .collect();
        if !f.peer && f.docs.is_none() {
            out.extend(self.machines.snapshot(f));
        }
        out
    }

    // -------------------------------------------------------------- state

    /// Something persisted changed: the writer saves soon.
    pub fn dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
        self.save_wake.notify_one();
    }

    pub fn registry_file(&self) -> RegistryFile {
        let r = self.reg.lock().unwrap();
        let mut terminals = BTreeMap::new();
        for (n, t) in &r.terms {
            terminals.insert(n.to_string(), t.record());
        }
        let current = self.holders.lock().unwrap().iter().find(|h| h.current.load(Ordering::Relaxed)).map(|h| h.instance.clone());
        RegistryFile { next_id: r.next_id, holder: current, terminals, drafts: None, replies: None, extra: r.extra.clone() }
    }

    /// Writes terminals.json now.
    pub async fn save(&self) {
        let _g = self.save_lock.lock().await;
        self.dirty.store(false, Ordering::Relaxed);
        let file = self.registry_file();
        let bytes = serde_json::to_vec(&file).unwrap();
        let path = self.paths.file("terminals.json");
        let _ = tokio::task::spawn_blocking(move || store::write_atomic(&path, &bytes)).await;
    }

    /// The state writer: coalesces saves (at most every 2 s, sooner when asked).
    pub fn start_writer(self: &Arc<Self>) {
        let c = self.clone();
        tokio::spawn(async move {
            loop {
                c.save_wake.notified().await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                if c.dirty.load(Ordering::Relaxed) && !c.stopping() {
                    c.save().await;
                }
            }
        });
    }

    /// Loads terminals.json (a corrupt one is set aside, Q-3).
    pub fn load_registry(self: &Arc<Self>) -> Vec<Arc<Term>> {
        let path = self.paths.file("terminals.json");
        let mut file: RegistryFile = store::read_json_or_quarantine(&path).unwrap_or_default();
        let dropped = crate::resume::drop_unless_private(&mut file, &path);
        if dropped > 0 {
            crate::log(&format!("{} can be written by another user: its {dropped} resume records are not used", path.display()));
        }
        let mut r = self.reg.lock().unwrap();
        r.next_id = file.next_id.max(1);
        r.extra = file.extra;
        let mut out = Vec::new();
        for (k, mut rec) in file.terminals {
            let Ok(num) = k.parse::<u32>() else { continue };
            if rec.address.is_empty() {
                rec.address = ids::address(u64::from(num));
            }
            r.next_id = r.next_id.max(u64::from(num) + 1);
            let t = Term::new(self, num, rec, None);
            r.terms.insert(num, t.clone());
            out.push(t);
        }
        out
    }

    // ------------------------------------------------------------ holders

    /// The holder new terminals go to (started on first need).
    pub async fn current_holder(self: &Arc<Self>) -> Result<Arc<HolderLink>, RpcError> {
        if let Some(h) = self.holders.lock().unwrap().iter().find(|h| h.current.load(Ordering::Relaxed) && h.alive.load(Ordering::Relaxed)) {
            return Ok(h.clone());
        }
        let _g = self.holder_start.lock().await;
        if let Some(h) = self.holders.lock().unwrap().iter().find(|h| h.current.load(Ordering::Relaxed) && h.alive.load(Ordering::Relaxed)) {
            return Ok(h.clone());
        }
        let w = crate::holder::start(self).await.map_err(|e| RpcError::new("spawn_failed", format!("cannot start a holder: {e}")))?;
        w.link.current.store(true, Ordering::Relaxed);
        let link = w.link.clone();
        self.holders.lock().unwrap().push(link.clone());
        crate::holder::run_reader(self, link.clone(), w.read, w.dec);
        self.dirty();
        Ok(link)
    }

    /// A holder connection ended without BYE: its programs are gone (or out of reach).
    pub fn holder_lost(self: &Arc<Self>, link: &Arc<HolderLink>) {
        self.holders.lock().unwrap().retain(|h| !Arc::ptr_eq(h, link));
        if self.stopping() {
            return;
        }
        crate::log(&format!("holder {} (pid {}) is gone", link.instance, link.pid));
        let mut scopes = Vec::new();
        for t in self.terms() {
            let mine = t.lock().holder.as_ref().is_some_and(|h| Arc::ptr_eq(h, link));
            if mine {
                if let Some(s) = t.lock().rec.scope.clone() {
                    scopes.push(s);
                }
                t.on_exit(None, None, Some("holder_lost"));
            }
        }
        if !scopes.is_empty() {
            tokio::task::spawn_blocking(move || crate::platform::sweep_scopes(&scopes));
        }
    }

    // ------------------------------------------------------------ clients

    pub fn clients_add(&self, c: &Arc<Conn>) {
        let mut v = self.clients.lock().unwrap();
        v.retain(|w| w.strong_count() > 0);
        v.push(Arc::downgrade(c));
    }

    pub fn clients_remove(&self, c: &Arc<Conn>) {
        self.clients.lock().unwrap().retain(|w| w.upgrade().is_some_and(|x| !Arc::ptr_eq(&x, c)));
    }

    pub fn connections(&self) -> Vec<Arc<Conn>> {
        self.clients.lock().unwrap().iter().filter_map(Weak::upgrade).collect()
    }

    // ----------------------------------------------------------- endings

    /// After a program ended: retention, `rm`, parents, kept replacements.
    pub fn after_exit(self: &Arc<Self>, t: &Arc<Term>) {
        crate::api::agent::after_exit(self, t);
        let (lost, keep, rm, live) = {
            let st = t.lock();
            (st.lost, st.rec.keep, st.rec.rm, st.rec.live())
        };
        if lost && keep && live && !self.stopping() {
            crate::keep::schedule(self, t.clone());
        }
        if !live && rm && !crate::api::agent::parent_waits(self, t) {
            self.remove(t);
            t.emit("removed", json!({}));
        }
        self.prune();
    }

    /// Finished records past 500 or 24 h go (T6).
    pub fn prune(&self) {
        let retain = Duration::from_millis(std::env::var("REGINA_RETAIN_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(86_400_000));
        let now = store::now_ms();
        let mut finished: Vec<(u64, Arc<Term>)> = self
            .terms()
            .into_iter()
            .filter_map(|t| {
                let st = t.lock();
                (!st.rec.live()).then(|| (st.rec.finished_ms.unwrap_or(0), t.clone()))
            })
            .collect();
        finished.sort_by_key(|(f, _)| *f);
        let over = finished.len().saturating_sub(500);
        for (i, (f, t)) in finished.iter().enumerate() {
            if i < over || now.saturating_sub(*f) > retain.as_millis() as u64 {
                self.remove(t);
                t.emit("removed", json!({}));
            }
        }
    }
}
