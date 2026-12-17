//! Core to core (COMPAT M): machines this core dialed, peers that dialed
//! in, relayed attaches, forwards and tunnels.

mod forward;
mod line;
mod mirror;
mod peer;
mod quic;
mod relay;
mod route;
mod store;

use crate::api::Ctx;
use crate::conn::Conn;
use crate::core::Core;
use crate::events::Filter;
use line::Line;
use regina_proto::frame::Frame;
use regina_proto::{RpcError, RpcResult, ids};
use route::{Dest, Localizer};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use store::MachineRec;
use tokio::sync::{Notify, watch};

pub use forward::tunnel_open;

#[derive(Default)]
pub struct Machines {
    core: OnceLock<Weak<Core>>,
    list: Mutex<Vec<Arc<Machine>>>,
    peers: Mutex<BTreeMap<String, store::PeerRec>>,
    peer_conns: Mutex<HashMap<String, Weak<Conn>>>,
    forwards: Mutex<Vec<Arc<forward::Forward>>>,
    transfers: Mutex<HashMap<String, Weak<Machine>>>,
}

struct MState {
    state: &'static str,
    since_ms: u64,
    why: Option<String>,
    line: Option<Arc<Line>>,
}

pub struct Machine {
    pub rec: Mutex<MachineRec>,
    st: Mutex<MState>,
    changed: watch::Sender<u64>,
    /// The machine's terminals as its own core names them (`t1`).
    pub mirror: Mutex<BTreeMap<String, Value>>,
    forgotten: AtomicBool,
    kick: Notify,
    relays: Mutex<Vec<Weak<relay::Relay>>>,
    /// The connection calls back from that core run on.
    cb_conn: OnceLock<Arc<Conn>>,
}

impl Machine {
    fn new(rec: MachineRec) -> Arc<Machine> {
        Arc::new(Machine {
            rec: Mutex::new(rec),
            st: Mutex::new(MState { state: "connecting", since_ms: crate::store::now_ms(), why: None, line: None }),
            changed: watch::channel(0).0,
            mirror: Mutex::new(BTreeMap::new()),
            forgotten: AtomicBool::new(false),
            kick: Notify::new(),
            relays: Mutex::new(Vec::new()),
            cb_conn: OnceLock::new(),
        })
    }

    pub fn name(&self) -> String {
        self.rec.lock().unwrap().name.clone()
    }

    pub fn id(&self) -> String {
        self.rec.lock().unwrap().id.clone()
    }

    fn set_state(&self, state: &'static str, why: Option<String>, line: Option<Arc<Line>>) {
        {
            let mut st = self.st.lock().unwrap();
            if st.state != state {
                st.since_ms = crate::store::now_ms();
            }
            st.state = state;
            st.why = why;
            st.line = line;
        }
        self.changed.send_modify(|v| *v += 1);
    }

    pub fn line(&self) -> Option<Arc<Line>> {
        let st = self.st.lock().unwrap();
        st.line.clone().filter(|l| l.alive.load(Ordering::Relaxed))
    }

    pub fn view(&self) -> Value {
        let mut v = self.rec.lock().unwrap().api();
        let st = self.st.lock().unwrap();
        v["state"] = json!(st.state);
        v["since_ms"] = json!(crate::store::now_ms().saturating_sub(st.since_ms));
        v["why"] = json!(st.why);
        v
    }

    fn localizer<'a>(&'a self, rec: &'a MachineRec, core: &'a Core) -> Localizer<'a> {
        Localizer { name: &rec.name, id: &rec.id, our_id: &core.ident.id, our_name: &core.ident.name }
    }

    /// The line, waiting for a (re)connect up to the machine timeout (M4).
    pub async fn wait_line(&self, timeout: Duration) -> Result<Arc<Line>, RpcError> {
        let mut rx = self.changed.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(l) = self.line() {
                return Ok(l);
            }
            if tokio::time::timeout_at(deadline, rx.changed()).await.is_err() {
                break;
            }
        }
        let name = self.name();
        let st = self.st.lock().unwrap();
        Err(match st.state {
            "needs_login" => RpcError::unavailable(format!("{name} needs a login typed by a person")).hint(format!("rgn machine login {name}")),
            "needs_update" => RpcError::new("needs_update", format!("{name} needs an update: {}", st.why.clone().unwrap_or_default())).hint(format!("rgn machine update {name}")),
            "unreachable" => RpcError::unavailable(format!("{name} is unreachable: {}", st.why.clone().unwrap_or_default())),
            _ => RpcError::unavailable(format!("still connecting to {name}")),
        })
    }
}

impl Machines {
    fn core(&self) -> Option<Arc<Core>> {
        self.core.get().and_then(Weak::upgrade)
    }

    pub fn is_empty(&self) -> bool {
        self.list.lock().unwrap().is_empty()
    }

    pub fn all(&self) -> Vec<Arc<Machine>> {
        self.list.lock().unwrap().clone()
    }

    /// A machine by name or core id.
    pub fn find(&self, x: &str) -> Option<Arc<Machine>> {
        self.all().into_iter().find(|m| {
            let r = m.rec.lock().unwrap();
            r.name == x || r.id == x
        })
    }

    /// Mirrored terminals of added machines for a snapshot.
    pub fn snapshot(&self, f: &Filter) -> Vec<Value> {
        let mut out = Vec::new();
        let Some(core) = self.core() else { return out };
        for m in self.all() {
            let rec = m.rec.lock().unwrap().clone();
            let loc = m.localizer(&rec, &core);
            for r in m.mirror.lock().unwrap().values() {
                let mut r = r.clone();
                loc.value(&mut r);
                let addr = r["address"].as_str().unwrap_or_default().to_string();
                let labels: BTreeMap<String, String> = serde_json::from_value(r["labels"].clone()).unwrap_or_default();
                if f.matches(&addr, r["parent"].as_str(), &labels) {
                    out.push(r);
                }
            }
        }
        out
    }

    fn save(&self) {
        let Some(core) = self.core() else { return };
        let list: Vec<MachineRec> = self.all().iter().map(|m| m.rec.lock().unwrap().clone()).collect();
        store::save(&core.paths.state, &list);
    }

    /// Where a machine/peer prefix points.
    fn dest(&self, core: &Core, x: &str) -> Result<Dest, RpcError> {
        if x == core.ident.id || x == core.ident.name {
            return Ok(Dest::Local);
        }
        if let Some(m) = self.find(x) {
            return Ok(Dest::Machine(m));
        }
        if let Some((name, c)) = self.peer_conn(x) {
            return Ok(Dest::Peer(c, name));
        }
        Err(route::unknown(self, x))
    }
}

/// Dials the saved machines.
pub fn start(core: &Arc<Core>) {
    let _ = core.machines.core.set(Arc::downgrade(core));
    *core.machines.peers.lock().unwrap() = store::load_peers(&core.paths.state);
    for rec in store::load(&core.paths.state) {
        let m = Machine::new(rec);
        core.machines.list.lock().unwrap().push(m.clone());
        tokio::spawn(supervise(core.clone(), m, None));
    }
    // Saved forwards listen again at once; connections wait for the lines.
    forward::restore(core);
}

fn dial_of(m: &Machine) -> line::Dial {
    let r = m.rec.lock().unwrap();
    line::Dial {
        name: r.name.clone(),
        target: r.target.clone(),
        via: r.via,
        session: r.session.clone(),
        quic_addrs: r.all_quic_addrs(),
        tcp_addrs: r.all_tcp_addrs(),
        quic_cert_sha256: r.quic_cert_sha256.clone(),
        quic_token: r.quic_token.clone(),
    }
}

fn state_of(e: &RpcError) -> &'static str {
    match e.kind.as_str() {
        "needs_login" => "needs_login",
        "core_missing" | "incompatible" | "needs_update" => "needs_update",
        _ => "unreachable",
    }
}

/// Keeps a machine's line up (M4): back-off on failures, redial at once
/// after a line that was up drops.
async fn supervise(core: Arc<Core>, m: Arc<Machine>, mut first: Option<Arc<Line>>) {
    let mut backoff = Duration::from_millis(250);
    let mut login_step = 0usize;
    loop {
        if m.forgotten.load(Ordering::Relaxed) || core.stopping() {
            return;
        }
        let r = match first.take() {
            Some(l) => Ok(l),
            None => {
                m.set_state("connecting", None, None);
                line::connect(&core, &dial_of(&m), callback(&core, &m)).await.and_then(|l| check_id(&m, &l).map(|_| l))
            }
        };
        match r {
            Ok(l) => {
                backoff = Duration::from_millis(250);
                login_step = 0;
                learn(&core, &m, &l);
                m.set_state("connected", None, Some(l.clone()));
                mirror::subscribe(&core, &m, &l).await;
                relay::reattach_all(&core, &m, &l);
                tokio::select! {
                    _ = l.gone.notified() => {}
                    _ = m.kick.notified() => {}
                }
                l.close();
                if m.forgotten.load(Ordering::Relaxed) {
                    return;
                }
                // Up before: redial at once.
                continue;
            }
            Err(e) => {
                let state = state_of(&e);
                m.set_state(state, Some(e.message.clone()), None);
                let wait = if state == "needs_login" {
                    let w = [120, 300, 600][login_step.min(2)];
                    login_step += 1;
                    Duration::from_secs(w)
                } else {
                    let w = backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                    w
                };
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = m.kick.notified() => {}
                }
            }
        }
    }
}

fn check_id(m: &Machine, l: &Line) -> Result<(), RpcError> {
    let got = l.hello["core"]["id"].as_str().unwrap_or_default().to_string();
    let want = m.id();
    if !want.is_empty() && got != want {
        l.close();
        return Err(RpcError::new("unreachable", format!("a different core answers there ({got})")));
    }
    Ok(())
}

/// What a hello tells about the machine (version refreshed, QUIC pins learned once).
fn learn(core: &Core, m: &Machine, l: &Line) {
    let h = &l.hello;
    let changed = {
        let mut r = m.rec.lock().unwrap();
        let before = r.clone();
        if r.id.is_empty() {
            r.id = h["core"]["id"].as_str().unwrap_or_default().to_string();
        }
        r.host = h["core"]["name"].as_str().map(String::from).or(r.host.clone());
        r.version = h["version"].as_str().map(String::from);
        r.keeps_running_after_logout = h["keeps_running_after_logout"].as_bool();
        r.logout_linger_user = h["logout_linger_user"].as_str().map(String::from);
        if r.quic_addr.is_none() && r.quic_cert_sha256.is_none() {
            r.quic_addr = h["quic_addr"].as_str().map(String::from);
            r.quic_cert_sha256 = h["quic_cert_sha256"].as_str().map(String::from);
        }
        *r != before
    };
    if changed {
        core.machines.save();
    }
}

/// Calls the far core makes back on a line (M6).
fn callback(core: &Arc<Core>, m: &Arc<Machine>) -> line::Callback {
    let (core, m) = (Arc::downgrade(core), Arc::downgrade(m));
    Arc::new(move |l: Arc<Line>, id: Option<Value>, method: String, params: Value| {
        let (Some(core), Some(m)) = (core.upgrade(), m.upgrade()) else { return };
        tokio::spawn(async move {
            let r = peer::serve_callback(&core, &m, &method, params).await;
            if let Some(id) = id {
                l.send_json(&match r {
                    Ok(v) => regina_proto::rpc::reply_ok(&id, v),
                    Err(e) => regina_proto::rpc::reply_err(&id, &e),
                });
            }
        });
    })
}

// ---------------------------------------------------------------- routing

/// Calls that belong to another machine (`on`, `machine/...`); None: local.
pub async fn route(ctx: &Ctx, method: &str, p: &Value) -> Option<RpcResult> {
    let core = &ctx.core;
    let machines = &core.machines;
    if matches!(method, "terminal.put_chunk" | "terminal.put_finish" | "terminal.put_abort")
        && let Some(t) = p["transfer"].as_str()
    {
        let m = machines.transfers.lock().unwrap().get(t).and_then(Weak::upgrade);
        if let Some(m) = m {
            if method != "terminal.put_chunk" {
                machines.transfers.lock().unwrap().remove(t);
            }
            return Some(forward_call(ctx, &m, method, p.clone()).await);
        }
        return None;
    }
    if route::ON_METHODS.contains(&method) {
        let on = p["on"].as_str().filter(|s| !s.is_empty())?;
        let dest = match if ctx.peer().is_some() && on != core.ident.id && on != core.ident.name {
            Err(route::unknown(machines, on))
        } else {
            machines.dest(core, on)
        } {
            Ok(d) => d,
            Err(e) => return Some(Err(e)),
        };
        let mut p = p.clone();
        p.as_object_mut().map(|o| o.remove("on"));
        return match dest {
            Dest::Local => None,
            Dest::Machine(m) => Some(forward_call(ctx, &m, method, p).await),
            Dest::Peer(..) => Some(Err(RpcError::new("denied", format!("{method} cannot run on a core that dialed in")))),
        };
    }
    let t = p["terminal"].as_str()?;
    let (prefix, rest) = t.split_once('/')?;
    let dest = if ctx.peer().is_some() && prefix != core.ident.id && prefix != core.ident.name {
        // A peer reaches only this core's own terminals (and calls back to its own).
        match machines.peer_conn(prefix) {
            Some((n, c)) => Dest::Peer(c, n),
            None => return Some(Err(route::unknown(machines, prefix))),
        }
    } else {
        match machines.dest(core, prefix) {
            Ok(d) => d,
            Err(e) => return Some(Err(e)),
        }
    };
    let mut p = p.clone();
    p["terminal"] = json!(rest);
    match dest {
        Dest::Local => None,
        Dest::Machine(m) => Some(match method {
            "terminal.attach" => relay::attach(ctx, &m, p).await,
            "terminal.put" => forward::put(ctx, &m, p).await,
            _ => forward_call(ctx, &m, method, p).await,
        }),
        Dest::Peer(c, name) => Some(peer::call_peer(ctx, &c, &name, method, p).await),
    }
}

/// Forwards one call over a machine's line, with the M3 gates and M5 localization.
pub async fn forward_call(ctx: &Ctx, m: &Arc<Machine>, method: &str, mut p: Value) -> RpcResult {
    let core = &ctx.core;
    let mt = core.config.machine_timeout_ms;
    let l = m.wait_line(Duration::from_millis(mt)).await?;
    let name = m.name();
    if method == "terminal.run" {
        if p.get("argv").is_none_or(Value::is_null) && p.get("line").is_none_or(Value::is_null) && !l.has("shell") {
            return Err(RpcError::new("needs_update", format!("{name}'s rgn is older and cannot start a shell")).hint(format!("rgn machine update {name}")));
        }
        let outlive = p["outlive_parent"] == true;
        p["die_with_parent"] = json!(!outlive);
        // Work started there by a local terminal: it may call back (afar).
        if let Some(c) = p["caller"].as_str().and_then(|c| core.find(c).ok()) {
            let id = m.id();
            let mut st = c.lock();
            if !st.rec.afar.contains(&id) {
                st.rec.afar.push(id);
            }
        }
    }
    // A local caller travels as `<our core id>/tN` (M6), as 0.1.39 dialers
    // send it: a 0.1.39 machine takes a bare `tN` for one of its own
    // terminals, and would make it the parent.
    if let Some(c) = p["caller"].as_str().filter(|c| !c.starts_with("ppid:")).and_then(|c| core.find(c).ok()) {
        p["caller"] = json!(format!("{}/{}", core.ident.id, c.addr));
    }
    if method == "terminal.put_begin"
        && let Some(t) = p["transfer"].as_str()
    {
        core.machines.transfers.lock().unwrap().insert(t.to_string(), Arc::downgrade(m));
    }
    let deadline = route::deadline_ms(method, &p, mt).map(Duration::from_millis);
    let r = l.call(method, p, deadline, false, Some(ctx.cancel.clone())).await;
    let mut v = r.map_err(|e| {
        if e.kind == "unknown_method" {
            RpcError::new("needs_update", format!("{name}'s rgn is older and has no {method}")).hint(format!("rgn machine update {name}"))
        } else {
            e
        }
    })?;
    if !method.starts_with("doc.") {
        let rec = m.rec.lock().unwrap().clone();
        m.localizer(&rec, core).value(&mut v);
    }
    Ok(v)
}

/// `machine/tN` naming this core: the local part.
pub fn local_part<'a>(core: &Core, addr: &'a str) -> Option<&'a str> {
    let (m, rest) = addr.split_once('/')?;
    (m == core.ident.id || m == core.ident.name).then_some(rest)
}

pub fn register_peer(ctx: &Ctx, c: &Value, calls_you: Option<&str>) -> Result<(), RpcError> {
    peer::register(ctx, c, calls_you)
}

// ---------------------------------------------------------------- methods

pub async fn call(ctx: &Ctx, method: &str, p: &Value) -> RpcResult {
    match method {
        "machine.add" => add(ctx, p).await,
        "machine.list" => Ok(json!({"machines": ctx.core.machines.all().iter().map(|m| m.view()).collect::<Vec<_>>()})),
        "machine.connect" => connect(ctx, p).await,
        "machine.rename" => rename(ctx, p).await,
        "machine.rm" => rm(ctx, p).await,
        "forward.add" => forward::add(ctx, p).await,
        "forward.list" => forward::list(ctx).await,
        "forward.rm" => forward::rm(ctx, p).await,
        "tunnel.open" => forward::tunnel_open(ctx, p).await,
        _ => Err(regina_proto::rpc::unknown_method(method)),
    }
}

fn machine_param(ctx: &Ctx, p: &Value) -> Result<Arc<Machine>, RpcError> {
    let x = crate::api::need_str(p, "machine")?;
    ctx.core.machines.find(x).ok_or_else(|| route::unknown(&ctx.core.machines, x))
}

fn str_list_param(p: &Value, key: &str) -> Result<Vec<String>, RpcError> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                let s = v.as_str().ok_or_else(|| RpcError::invalid(format!("{key} must be a list of strings")))?;
                let s = s.trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
            Ok(out)
        }
        Some(_) => Err(RpcError::invalid(format!("{key} must be a list of strings"))),
    }
}

fn unique_name(core: &Core, machines: &Machines, base: &str) -> String {
    let base = ids::clean_name(base).unwrap_or_else(|| "machine".into());
    let mut n = base.clone();
    let mut i = 2;
    while machines.find(&n).is_some() || n == core.ident.name {
        n = format!("{base}-{i}");
        i += 1;
    }
    n
}

async fn add(ctx: &Ctx, p: &Value) -> RpcResult {
    let core = &ctx.core;
    let target = crate::api::str_param(p, "target")?;
    let via = crate::api::str_param(p, "via")?;
    let (target, is_via) = match (target, via) {
        (_, Some(v)) if !v.trim().is_empty() => (v.to_string(), true),
        (Some(t), _) if !t.trim().is_empty() => (t.to_string(), false),
        _ => (String::new(), false),
    };

    let quic_addr_param = crate::api::str_param(p, "quic_addr")?.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let mut quic_addrs = str_list_param(p, "quic_addrs")?;
    if let Some(a) = &quic_addr_param
        && !quic_addrs.iter().any(|x| x.eq_ignore_ascii_case(a))
    {
        quic_addrs.insert(0, a.clone());
    }
    let quic_addr = quic_addrs.first().cloned();

    let tcp_addr_param = crate::api::str_param(p, "tcp_addr")?.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let mut tcp_addrs = str_list_param(p, "tcp_addrs")?;
    if let Some(a) = &tcp_addr_param
        && !tcp_addrs.iter().any(|x| x.eq_ignore_ascii_case(a))
    {
        tcp_addrs.insert(0, a.clone());
    }
    let tcp_addr = tcp_addrs.first().cloned();

    let quic_cert_sha256 = match crate::api::str_param(p, "quic_cert_sha256")?.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(regina_proto::direct::normalize_pin(raw).ok_or_else(|| RpcError::invalid("bad quic_cert_sha256 fingerprint"))?),
        None => None,
    };
    let quic_token = match crate::api::str_param(p, "quic_token")?.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            if !regina_proto::direct::token_ok(raw) {
                return Err(RpcError::invalid("bad quic_token"));
            }
            Some(raw.to_string())
        }
        None => None,
    };

    let is_direct_only = target.is_empty();
    if is_direct_only && ((quic_addr.is_none() && tcp_addr.is_none()) || quic_cert_sha256.is_none() || quic_token.is_none()) {
        return Err(RpcError::invalid("give target, via, or pairing credentials (quic_addr, quic_cert_sha256, quic_token)"));
    }

    let replace = crate::api::bool_param(p, "replace")?;
    let offline_ok = crate::api::bool_param(p, "offline_ok")?;
    let core_id = crate::api::str_param(p, "core_id")?
        .or(crate::api::str_param(p, "id")?)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_default();

    let raw_name = crate::api::str_param(p, "name")?.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let name = match raw_name {
        Some(n) if ids::name_ok(&n) => Some(n),
        Some(n) if is_direct_only => ids::clean_name(&n),
        Some(n) => return Err(ids::bad_name(&n)),
        None => None,
    };

    let machines = &core.machines;
    if !core_id.is_empty() && core_id == core.ident.id {
        return Err(RpcError::refused("that is this core").hint("add another machine"));
    }

    // For direct/paired machines, check whether this host is already known (by core_id or quic_addr).
    if is_direct_only {
        let existing = machines.all().into_iter().find(|m| {
            let r = m.rec.lock().unwrap();
            (!core_id.is_empty() && !r.id.is_empty() && r.id == core_id)
                || quic_addr
                    .as_deref()
                    .is_some_and(|qa| r.all_quic_addrs().iter().any(|x| x.eq_ignore_ascii_case(qa)))
        });
        if let Some(other) = existing {
            let pin_changed = {
                let r = other.rec.lock().unwrap();
                r.quic_cert_sha256.is_some() && r.quic_cert_sha256 != quic_cert_sha256
            };
            if pin_changed && !replace {
                return Err(RpcError::new("pin_changed", format!("{} is already paired with another certificate", other.name()))
                    .hint("re-run with --replace to replace it"));
            }
            {
                let mut r = other.rec.lock().unwrap();
                if r.id.is_empty() && !core_id.is_empty() {
                    r.id = core_id.clone();
                }
                r.quic_addr = quic_addr.clone();
                r.quic_addrs = quic_addrs.clone();
                r.tcp_addr = tcp_addr.clone();
                r.tcp_addrs = tcp_addrs.clone();
                r.quic_cert_sha256 = quic_cert_sha256.clone();
                r.quic_token = quic_token.clone();
            }
            machines.save();
            other.kick.notify_one();
            return Ok(other.rec.lock().unwrap().api());
        }
    }

    let session = crate::api::str_param(p, "session")?.filter(|s| !s.is_empty()).map(String::from);
    let mut rec = MachineRec {
        name: name.clone().unwrap_or_else(|| "machine".into()),
        target,
        via: is_via,
        temporary: crate::api::bool_param(p, "temporary")?,
        session,
        id: core_id.clone(),
        quic_addr,
        quic_cert_sha256,
        quic_token,
        quic_addrs,
        tcp_addr,
        tcp_addrs,
        ..Default::default()
    };

    if is_direct_only && offline_ok {
        let chosen = match name {
            Some(n) if machines.find(&n).is_none() && n != core.ident.name => n,
            Some(n) => unique_name(core, machines, &n),
            None => unique_name(core, machines, rec.quic_addr.as_deref().unwrap_or("host")),
        };
        rec.name = chosen;
        let m = Machine::new(rec);
        machines.list.lock().unwrap().push(m.clone());
        machines.save();
        let v = m.rec.lock().unwrap().api();
        tokio::spawn(supervise(core.clone(), m, None));
        return Ok(v);
    }

    let m = Machine::new(rec.clone());
    let l = line::connect(core, &dial_of(&m), callback(core, &m)).await?;
    let id = l.hello["core"]["id"].as_str().unwrap_or_default().to_string();
    if id == core.ident.id {
        l.close();
        return Err(RpcError::refused("that is this core").hint("add another machine"));
    }
    if !core_id.is_empty() && !id.is_empty() && id != core_id {
        l.close();
        return Err(RpcError::new("unreachable", format!("a different core answers there ({id})")));
    }
    if let Some(other) = machines.find(&id) {
        if replace && is_direct_only {
            {
                let mut r = other.rec.lock().unwrap();
                r.quic_addr = rec.quic_addr.clone();
                r.quic_addrs = rec.quic_addrs.clone();
                r.tcp_addr = rec.tcp_addr.clone();
                r.tcp_addrs = rec.tcp_addrs.clone();
                r.quic_cert_sha256 = rec.quic_cert_sha256.clone();
                r.quic_token = rec.quic_token.clone();
            }
            learn(core, &other, &l);
            machines.save();
            l.close();
            other.kick.notify_one();
            return Ok(other.rec.lock().unwrap().api());
        }
        l.close();
        let label = if rec.target.is_empty() { rec.quic_addr.as_deref().unwrap_or(&id) } else { &rec.target };
        return Err(RpcError::new("already_added", format!("{label} is already added as {:?}", other.name())));
    }
    let name = match name {
        Some(n) => {
            if machines.find(&n).is_some() || n == core.ident.name {
                if is_direct_only {
                    unique_name(core, machines, &n)
                } else {
                    l.close();
                    return Err(RpcError::new("name_taken", format!("a machine is already named {n:?}")));
                }
            } else {
                n
            }
        }
        None => {
            let base = l.hello["core"]["name"].as_str().unwrap_or("machine");
            unique_name(core, machines, base)
        }
    };
    rec.name = name;
    rec.id = id;
    *m.rec.lock().unwrap() = rec;
    learn(core, &m, &l);
    machines.list.lock().unwrap().push(m.clone());
    machines.save();
    let v = m.rec.lock().unwrap().api();
    tokio::spawn(supervise(core.clone(), m, Some(l)));
    Ok(v)
}

async fn connect(ctx: &Ctx, p: &Value) -> RpcResult {
    let m = machine_param(ctx, p)?;
    if m.line().is_none() {
        m.kick.notify_one();
        let _ = m.wait_line(Duration::from_millis(ctx.core.config.machine_timeout_ms)).await;
    }
    Ok(m.view())
}

async fn rename(ctx: &Ctx, p: &Value) -> RpcResult {
    let m = machine_param(ctx, p)?;
    let new = crate::api::need_str(p, "new_name")?;
    if !ids::name_ok(new) {
        return Err(ids::bad_name(new));
    }
    if ctx.core.machines.find(new).is_some_and(|o| !Arc::ptr_eq(&o, &m)) || new == ctx.core.ident.name {
        return Err(RpcError::new("name_taken", format!("a machine is already named {new:?}")));
    }
    mirror::forget(&ctx.core, &m);
    m.rec.lock().unwrap().name = new.to_string();
    ctx.core.machines.save();
    forward::renamed(&ctx.core);
    if let Some(l) = m.line() {
        mirror::subscribe(&ctx.core, &m, &l).await;
    }
    Ok(m.rec.lock().unwrap().api())
}

async fn rm(ctx: &Ctx, p: &Value) -> RpcResult {
    let m = machine_param(ctx, p)?;
    m.forgotten.store(true, Ordering::SeqCst);
    ctx.core.machines.list.lock().unwrap().retain(|x| !Arc::ptr_eq(x, &m));
    m.kick.notify_one();
    if let Some(l) = m.line() {
        l.close();
    }
    mirror::forget(&ctx.core, &m);
    forward::drop_machine(&ctx.core, &m);
    ctx.core.machines.save();
    Ok(json!({"removed": m.name()}))
}

/// terminal.list: every machine's terminals (3 s cap each) and a summary.
pub async fn list_terminals(ctx: &Ctx, all: bool, labels: &BTreeMap<String, String>) -> (Vec<Value>, Vec<Value>) {
    let mut terms = Vec::new();
    let mut views = Vec::new();
    let machines = ctx.core.machines.all();
    let mut calls = Vec::new();
    for m in machines {
        views.push(m.view());
        let Some(l) = m.line() else { continue };
        let p = json!({"all": all, "labels": labels});
        calls.push(tokio::spawn(async move {
            let r = l.call("terminal.list", p, Some(Duration::from_secs(3)), false, None).await;
            (m, r)
        }));
    }
    for c in calls {
        let Ok((m, Ok(v))) = c.await else { continue };
        let rec = m.rec.lock().unwrap().clone();
        let loc = m.localizer(&rec, &ctx.core);
        for mut t in v["terminals"].as_array().cloned().unwrap_or_default() {
            loc.value(&mut t);
            terms.push(t);
        }
    }
    (terms, views)
}

pub fn tunnel_frame(_core: &Arc<Core>, _conn: &Arc<Conn>, _f: Frame) {}

pub fn late_reply(_core: &Arc<Core>, _conn: &Arc<Conn>, _id: &Value, _v: &Value) {}

/// file.copy where a side is on a machine: pieces of read_bytes / write_bytes.
pub async fn copy(ctx: &Ctx, from: &Value, to: &Value) -> RpcResult {
    forward::copy(ctx, from, to).await
}

/// A local terminal ended: children it started on machines may die with it.
pub fn parent_finished(core: &Arc<Core>, addr: &str) {
    let Ok(t) = core.find(addr) else { return };
    let afar = t.lock().rec.afar.clone();
    for id in afar {
        if let Some(m) = core.machines.find(&id)
            && let Some(l) = m.line()
        {
            l.send_json(&regina_proto::rpc::notification("$/orphaned", json!({"parent": format!("{}/{addr}", core.ident.id)})));
        }
    }
}

/// A child whose parent lives on the core that dialed in: the note goes there.
pub fn note_to_parent(core: &Arc<Core>, parent: &str, child: &str, info: &Value) {
    peer::note_to_parent(core, parent, child, info);
}

/// `$/orphaned` names the parent by the dialer's core id; children here
/// name it by the peer's name.
pub fn peer_parent(core: &Core, ctx_peer: Option<&str>, parent: &str) -> String {
    let Some(peer) = ctx_peer else { return parent.to_string() };
    if let Some((p, rest)) = parent.split_once('/') {
        let peers = core.machines.peers.lock().unwrap();
        if peers.get(p).is_some_and(|r| r.name == peer) {
            return format!("{peer}/{rest}");
        }
    }
    parent.to_string()
}
