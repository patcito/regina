//! Peers: cores that dialed in (COMPAT M6), and the calls that cross a
//! line backwards (a far core calling the core that dialed it).

use super::route::{CALLBACKS, Localizer};
use super::store::{self, PeerRec};
use super::{Machine, Machines};
use crate::api::Ctx;
use crate::conn::Conn;
use crate::core::Core;
use regina_proto::{RpcError, RpcResult, ids};
use serde_json::{Value, json};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// A framed hello with `core {id, name}`: this connection is a peer.
pub fn register(ctx: &Ctx, c: &Value, calls_you: Option<&str>) -> Result<(), RpcError> {
    let core = &ctx.core;
    let id = c["id"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| RpcError::invalid("core needs an id"))?.to_string();
    let wanted = c["name"].as_str().unwrap_or_default();
    let ms = &core.machines;
    let name = {
        let mut peers = ms.peers.lock().unwrap();
        let clash = |n: &str| peers.iter().any(|(pid, p)| *pid != id && p.name == n) || ms.find(n).is_some() || n == core.ident.name;
        let name = match ids::clean_name(wanted) {
            Some(n) if !clash(&n) => n,
            _ => id.clone(),
        };
        let e = peers.entry(id.clone()).or_insert_with(|| PeerRec { name: name.clone(), ..Default::default() });
        e.name = name.clone();
        if let Some(cy) = calls_you {
            e.calls_me = Some(cy.to_string());
        }
        store::save_peers(&core.paths.state, &peers);
        name
    };
    {
        let mut info = ctx.conn.info.lock().unwrap();
        info.core = Some((id, wanted.to_string()));
        info.peer_name = Some(name.clone());
    }
    ms.peer_conns.lock().unwrap().insert(name, Arc::downgrade(&ctx.conn));
    Ok(())
}

impl Machines {
    /// A connected peer by name or core id.
    pub fn peer_conn(&self, x: &str) -> Option<(String, Arc<Conn>)> {
        let name = {
            let peers = self.peers.lock().unwrap();
            if peers.values().any(|p| p.name == x) { x.to_string() } else { peers.get(x)?.name.clone() }
        };
        let c = self.peer_conns.lock().unwrap().get(&name).and_then(Weak::upgrade)?;
        (!c.closed.load(std::sync::atomic::Ordering::Relaxed)).then_some((name, c))
    }
}

/// A call to `peer/tN`: only what a far terminal may ask of its parent's core.
pub async fn call_peer(ctx: &Ctx, conn: &Arc<Conn>, name: &str, method: &str, p: Value) -> RpcResult {
    if !CALLBACKS.contains(&method) {
        return Err(RpcError::new("denied", format!("{method} does not reach {name}: only send, get, read and wait do")));
    }
    let timeout = super::route::deadline_ms(method, &p, ctx.core.config.machine_timeout_ms).map(Duration::from_millis).unwrap_or(Duration::from_secs(24 * 3600));
    let mut v = conn.call(method, p, timeout).await?;
    let id = conn.info.lock().unwrap().core.clone().map(|c| c.0).unwrap_or_default();
    Localizer { name, id: &id, our_id: &ctx.core.ident.id, our_name: &ctx.core.ident.name }.value(&mut v);
    Ok(v)
}

/// The callback connection of a machine (calls it makes back run "from" it).
fn cb_conn(m: &Machine) -> Arc<Conn> {
    m.cb_conn
        .get_or_init(|| {
            let c = Conn::new("core", None, false, None, None);
            {
                let mut info = c.info.lock().unwrap();
                info.framed = true;
                info.client = Some("core".into());
            }
            c
        })
        .clone()
}

/// A call the far core makes on our line (M6): send/get/read/wait on a
/// terminal that started work there, notes, orphaned children.
pub async fn serve_callback(core: &Arc<Core>, m: &Arc<Machine>, method: &str, params: Value) -> RpcResult {
    let conn = cb_conn(m);
    {
        let mut info = conn.info.lock().unwrap();
        info.peer_name = Some(m.name());
        info.core = Some((m.id(), m.name()));
    }
    if CALLBACKS.contains(&method) {
        let t = crate::api::need_str(&params, "terminal")?;
        let term = core.find(t)?;
        if !term.lock().rec.afar.contains(&m.id()) {
            return Err(RpcError::new("denied", format!("{t} did not start work on {}", m.name())));
        }
    } else if method != "notes" && method != "$/orphaned" {
        return Err(RpcError::new("denied", format!("{method} is not for calls back")));
    }
    let ctx = Ctx::new(core.clone(), conn, None);
    crate::api::dispatch(&ctx, method, params).await
}

/// A child here finished; its parent lives on a peer: a note goes there.
pub fn note_to_parent(core: &Arc<Core>, parent: &str, child: &str, info: &Value) {
    let Some((peer, tn)) = parent.split_once('/') else { return };
    let Some((_, conn)) = core.machines.peer_conn(peer) else { return };
    if !core.config.notes {
        return;
    }
    let how = match (info["exit_code"].as_i64(), info["signal"].as_i64()) {
        (Some(c), _) => format!("exited {c}"),
        (_, Some(s)) => format!("ended by signal {s}"),
        _ => info["reason"].as_str().unwrap_or("ended").to_string(),
    };
    let who = format!("{}/{child}", core.ident.name);
    conn.notify("notes", json!({"parent": tn, "text": format!("<regina from=\"{who}\">finished: {how}</regina>")}));
}
