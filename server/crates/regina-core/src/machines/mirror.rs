//! A machine's terminals in this core's event stream (COMPAT E2): the line
//! subscribes `events.subscribe {}` there and re-emits here as `machine/tN`.

use super::Machine;
use super::line::{Line, LineChan};
use crate::core::Core;
use crate::events::Subject;
use regina_proto::frame;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

struct Mirror {
    core: Weak<Core>,
    m: Weak<Machine>,
    line: Weak<Line>,
    ch: u32,
    buf: Mutex<Vec<u8>>,
}

impl LineChan for Mirror {
    fn frame(&self, kind: u8, payload: &[u8]) {
        if kind != frame::DATA {
            return;
        }
        if let Some(l) = self.line.upgrade() {
            l.send_frame(self.ch, frame::CREDIT, &(payload.len() as u32).to_le_bytes());
        }
        let (Some(core), Some(m)) = (self.core.upgrade(), self.m.upgrade()) else { return };
        let mut buf = self.buf.lock().unwrap();
        buf.extend_from_slice(payload);
        while let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=nl).collect();
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                on_note(&core, &m, &v);
            }
        }
    }
}

/// Subscribes on a fresh line and reconciles the mirror with its snapshot.
pub async fn subscribe(core: &Arc<Core>, m: &Arc<Machine>, l: &Arc<Line>) {
    let r = l.call("events.subscribe", json!({}), Some(Duration::from_millis(core.config.machine_timeout_ms)), true, None).await;
    let Ok(v) = r else { return };
    if let Some(ch) = v["channel"].as_u64() {
        let ch = ch as u32;
        // The apps' extra window: events must never stall on credit.
        l.send_frame(ch, frame::CREDIT, &(1u32 << 20).to_le_bytes());
        l.adopt_channel(ch, Arc::new(Mirror { core: Arc::downgrade(core), m: Arc::downgrade(m), line: Arc::downgrade(l), ch, buf: Mutex::new(Vec::new()) }));
    }
    reconcile(core, m, v["terminals"].as_array().cloned().unwrap_or_default(), false);
}

fn local(core: &Core, m: &Machine, mut v: Value) -> Value {
    let rec = m.rec.lock().unwrap().clone();
    m.localizer(&rec, core).value(&mut v);
    v
}

fn emit(core: &Core, m: &Machine, ty: &str, remote_addr: &str, data: Value) {
    let rec = m.rec.lock().unwrap().clone();
    let loc = m.localizer(&rec, core);
    let addr = loc.addr(remote_addr);
    let (parent, labels) = {
        let mir = m.mirror.lock().unwrap();
        let r = mir.get(remote_addr);
        let parent = r.and_then(|r| r["parent"].as_str()).map(|p| loc.addr(p));
        let labels: BTreeMap<String, String> = r.and_then(|r| serde_json::from_value(r["labels"].clone()).ok()).unwrap_or_default();
        (parent, labels)
    };
    let mut data = data;
    loc.value(&mut data);
    let record = (ty == "labels").then(|| m.mirror.lock().unwrap().get(remote_addr).cloned().map(|r| local(core, m, r))).flatten();
    core.events.emit(ty, Some(&addr), Subject::Terminal { addr: &addr, parent: parent.as_deref(), labels: &labels }, data, record.as_ref());
}

/// New snapshot: changed ones as `created`, gone ones as `removed`, then `missed`.
fn reconcile(core: &Core, m: &Machine, terminals: Vec<Value>, resub: bool) {
    let fresh: BTreeMap<String, Value> =
        terminals.into_iter().filter_map(|t| t["address"].as_str().map(|a| (a.to_string(), t.clone()))).collect();
    let old = std::mem::take(&mut *m.mirror.lock().unwrap());
    *m.mirror.lock().unwrap() = fresh.clone();
    for (a, r) in &fresh {
        if old.get(a) != Some(r) {
            emit(core, m, "created", a, r.clone());
        }
    }
    for a in old.keys() {
        if !fresh.contains_key(a) {
            emit_gone(core, m, a);
        }
    }
    if !old.is_empty() || resub {
        core.events.missed_where(|f| !f.peer && (f.unfiltered() || f.docs.is_some()));
    }
}

fn emit_gone(core: &Core, m: &Machine, remote_addr: &str) {
    let rec = m.rec.lock().unwrap().clone();
    let addr = m.localizer(&rec, core).addr(remote_addr);
    let labels = BTreeMap::new();
    core.events.emit("removed", Some(&addr), Subject::Terminal { addr: &addr, parent: None, labels: &labels }, json!({}), None);
}

/// Forgetting (or renaming) a machine: its terminals go.
pub fn forget(core: &Core, m: &Machine) {
    let old = std::mem::take(&mut *m.mirror.lock().unwrap());
    for a in old.keys() {
        emit_gone(core, m, a);
    }
}

/// One notification line from the machine's event stream.
fn on_note(core: &Core, m: &Machine, v: &Value) {
    match v["method"].as_str() {
        Some("event") => {
            let p = &v["params"];
            let ty = p["type"].as_str().unwrap_or_default();
            let data = p["data"].clone();
            let Some(t) = p["terminal"].as_str() else {
                if ty == "doc"
                    && let Some(name) = data["name"].as_str()
                {
                    let mut d = data.clone();
                    d["machine"] = json!(m.name());
                    core.events.emit("doc", None, Subject::Doc(name), d, None);
                }
                return;
            };
            apply(m, t, ty, &data);
            if ty == "removed" {
                emit_gone(core, m, t);
                return;
            }
            emit(core, m, ty, t, data);
        }
        Some("missed") => {
            let terms = v["params"]["terminals"].as_array().cloned().unwrap_or_default();
            reconcile(core, m, terms, true);
        }
        _ => {}
    }
}

/// Keeps the mirrored record current (E2's apply column).
fn apply(m: &Machine, t: &str, ty: &str, d: &Value) {
    let mut mir = m.mirror.lock().unwrap();
    match ty {
        "created" | "restarted" => {
            mir.insert(t.to_string(), d.clone());
            return;
        }
        "removed" => {
            mir.remove(t);
            return;
        }
        _ => {}
    }
    let Some(r) = mir.get_mut(t) else { return };
    let set = |r: &mut Value, keys: &[&str]| {
        for k in keys {
            if let Some(x) = d.get(*k) {
                r[*k] = x.clone();
            }
        }
    };
    match ty {
        "finished" => {
            set(r, &["reason", "exit_code", "signal", "finished_ms"]);
            r["state"] = json!("finished");
            r.as_object_mut().map(|o| o.remove("foreground"));
        }
        "lost" => {
            set(r, &["reason", "exit_code", "signal", "finished_ms"]);
            r["pid"] = Value::Null;
            r.as_object_mut().map(|o| o.remove("foreground"));
        }
        "status" => set(r, &["status", "records", "reported"]),
        "turn" => set(r, &["turn"]),
        "title" => set(r, &["title"]),
        "labels" => set(r, &["labels"]),
        "name" => set(r, &["name"]),
        "keep" => set(r, &["keep"]),
        "size" => set(r, &["cols", "rows"]),
        "foreground" => r["foreground"] = d.clone(),
        _ => {}
    }
}
