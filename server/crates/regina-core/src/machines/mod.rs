//! Core to core (COMPAT M): machines this core dialed, peers that dialed
//! in, relayed attaches, forwards and tunnels.

use crate::api::Ctx;
use crate::conn::Conn;
use crate::core::Core;
use crate::events::Filter;
use regina_proto::frame::Frame;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Default)]
pub struct Machines {}

impl Machines {
    /// Mirrored terminals of added machines for a snapshot.
    pub fn snapshot(&self, _f: &Filter) -> Vec<Value> {
        Vec::new()
    }
}

/// Dials the saved machines.
pub fn start(_core: &Arc<Core>) {}

/// Calls that belong to another machine (`on`, `machine/...`); None: local.
pub async fn route(_ctx: &Ctx, _method: &str, _p: &Value) -> Option<RpcResult> {
    None
}

/// `machine/tN` naming this core: the local part.
pub fn local_part<'a>(core: &Core, addr: &'a str) -> Option<&'a str> {
    let (m, rest) = addr.split_once('/')?;
    (m == core.ident.id || m == core.ident.name).then_some(rest)
}

pub fn register_peer(_ctx: &Ctx, _core: &Value, _calls_you: Option<&str>) -> Result<(), RpcError> {
    Ok(())
}

pub async fn call(_ctx: &Ctx, method: &str, _p: &Value) -> RpcResult {
    match method {
        "machine.list" => Ok(json!({"machines": []})),
        "forward.list" => Ok(json!({"forwards": []})),
        _ => Err(RpcError::new("machine_unknown", "no machines yet").hint("no machines yet: rgn machine add <ssh-target>")),
    }
}

pub async fn list_terminals(_ctx: &Ctx, _all: bool, _labels: &BTreeMap<String, String>) -> (Vec<Value>, Vec<Value>) {
    (Vec::new(), Vec::new())
}

pub fn tunnel_frame(_core: &Arc<Core>, _conn: &Arc<Conn>, _f: Frame) {}

pub fn late_reply(_core: &Arc<Core>, _conn: &Arc<Conn>, _id: &Value, _v: &Value) {}

pub async fn copy(_ctx: &Ctx, _from: &Value, _to: &Value) -> RpcResult {
    Err(RpcError::new("machine_unknown", "no machines yet"))
}

pub fn parent_finished(_core: &Arc<Core>, _addr: &str) {}

pub fn note_to_parent(_core: &Arc<Core>, _parent: &str, _child: &str, _info: &Value) {}
