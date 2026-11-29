//! `terminal.ports`: the sockets a terminal's programs listen on, and a
//! `ports` event when that set changes, naming the process that changed it.
//!
//! A terminal's programs are the processes carrying its cleanup token (see
//! `sweep`), its root program and their descendants. The event comes from a
//! poll that runs only while someone subscribes to terminal events: one look
//! at the process table plus each member's socket list every `HC_PORTS_MS`
//! (default 2000) for all terminals together.

use crate::api::Call;
use crate::rpc::RpcError;
use crate::runtime::Core;
use crate::sweep::Group;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// A socket as the OS has it, before it is tied to a process name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Socket {
    /// `tcp` or `udp`.
    pub proto: String,
    pub address: String,
    pub port: u16,
}

/// One listening socket and the process holding it.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Listener {
    /// `tcp`, or `udp` (only with `udp`).
    pub proto: String,
    /// The local address it listens on as the OS reports it (`127.0.0.1`,
    /// `0.0.0.0`, `::`; macOS `*` for any).
    pub address: String,
    pub port: u16,
    /// The process holding the socket.
    pub pid: i32,
    /// Its name as the OS has it (`node`, `python3`).
    pub process: String,
}

#[derive(clap::Args, Serialize, Deserialize, JsonSchema)]
pub struct PortsParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    #[arg(default_value = "", hide_default_value = true)]
    pub terminal: String,
    /// Also bound UDP sockets that are not connected anywhere.
    #[arg(long)]
    #[serde(default)]
    pub udp: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct PortsResult {
    /// Sorted by protocol, address and port.
    pub ports: Vec<Listener>,
}

pub(crate) async fn terminal_ports(core: &Call<'_>, p: PortsParams) -> Result<PortsResult, RpcError> {
    let id = crate::api::resolve(core, &p.terminal)?;
    let t = crate::api::record(core, id)?;
    if !t.is_live() {
        return Err(RpcError::new(
            "finished",
            format!("{} has finished", crate::terminals::address(id)),
            "only a live terminal listens",
        ));
    }
    let group = (t.scope.into_iter().collect(), t.pid.map(|p| p as i32));
    let udp = p.udp;
    let found = tokio::task::spawn_blocking(move || scan(&[group], udp)).await;
    let mut found = found.map_err(|e| RpcError::internal(e.to_string()))?.map_err(unsupported)?;
    Ok(PortsResult { ports: found.remove(0) })
}

fn unsupported(why: String) -> RpcError {
    RpcError::new("unsupported", why, "")
}

/// Each group's (tokens, root pid) listening sockets, sorted.
fn scan(groups: &[Group], udp: bool) -> Result<Vec<Vec<Listener>>, String> {
    let trees = crate::sweep::trees(groups);
    let mut names: HashMap<i32, String> = HashMap::new();
    trees
        .iter()
        .map(|pids| {
            let mut out: Vec<Listener> = crate::platform::listening(pids, udp)?
                .into_iter()
                .map(|(pid, s)| {
                    let process = names
                        .entry(pid)
                        .or_insert_with(|| crate::foreground::about(pid).map(|f| f.name).unwrap_or_default())
                        .clone();
                    Listener { proto: s.proto, address: s.address, port: s.port, pid, process }
                })
                .collect();
            out.sort();
            out.dedup();
            Ok(out)
        })
        .collect()
}

/// What appeared in `now` and what went from `was`, each with the process
/// that opened or closed it.
pub fn changes(was: &[Listener], now: &[Listener]) -> (Vec<Listener>, Vec<Listener>) {
    let added = now.iter().filter(|l| !was.contains(l)).cloned().collect();
    let removed = was.iter().filter(|l| !now.contains(l)).cloned().collect();
    (added, removed)
}

/// Terminals that listened at the last look and are no longer live, with
/// what they listened on (all of it went with them); forgotten here.
fn ended(known: &mut HashMap<u32, Vec<Listener>>, live: &HashSet<u32>) -> Vec<(u32, Vec<Listener>)> {
    let gone: Vec<u32> = known.keys().filter(|id| !live.contains(id)).copied().collect();
    gone.into_iter()
        .filter_map(|id| known.remove(&id).map(|was| (id, was)))
        .filter(|(_, was)| !was.is_empty())
        .collect()
}

impl Core {
    /// Emits `ports` when a terminal's listening TCP sockets change, while
    /// anyone subscribes; a terminal that ends reports all of its as removed.
    /// The first look after a quiet spell reports what changed since the last
    /// look (at first: everything, as added).
    pub async fn watch_ports(self: Arc<Self>) {
        let ms = std::env::var("HC_PORTS_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2000);
        let mut known: HashMap<u32, Vec<Listener>> = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            let live: Vec<(u32, crate::sweep::Group)> = {
                let mut st = self.lock();
                if !self.watched(&st) {
                    continue; // nobody to tell: nothing read, nothing copied
                }
                let live: Vec<_> = st
                    .reg
                    .terminals
                    .values()
                    .filter(|t| t.is_live())
                    .map(|t| (t.id(), (t.scope.clone().into_iter().collect(), t.pid.map(|p| p as i32))))
                    .collect();
                let ids: HashSet<u32> = live.iter().map(|(id, _)| *id).collect();
                for (id, was) in ended(&mut known, &ids) {
                    self.emit(&mut st, "ports", id, json!({"ports": [], "added": [], "removed": was}));
                }
                live
            };
            if live.is_empty() {
                continue;
            }
            let groups: Vec<_> = live.iter().map(|(_, g)| g.clone()).collect();
            let Ok(Ok(scanned)) = tokio::task::spawn_blocking(move || scan(&groups, false)).await else { continue };
            let mut st = self.lock();
            for ((id, _), now) in live.iter().zip(scanned) {
                let was = known.entry(*id).or_default();
                let (added, removed) = changes(was, &now);
                // Ended meanwhile: its record still says what it listened on; the next look reports the rest.
                if !added.is_empty() || !removed.is_empty() {
                    self.emit(&mut st, "ports", *id, json!({"ports": now, "added": added, "removed": removed}));
                }
                *was = now;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(port: u16, pid: i32) -> Listener {
        Listener { proto: "tcp".into(), address: "127.0.0.1".into(), port, pid, process: "x".into() }
    }

    #[test]
    fn a_terminal_that_ended_reports_what_it_listened_on_once() {
        let mut known = HashMap::from([(1, vec![l(80, 10)]), (2, vec![l(81, 11)]), (3, vec![])]);
        let live = HashSet::from([2]);
        assert_eq!(ended(&mut known, &live), vec![(1, vec![l(80, 10)])], "3 listened on nothing");
        assert!(ended(&mut known, &live).is_empty(), "forgotten once reported");
        assert!(known.contains_key(&2));
    }

    #[test]
    fn finding_ended_terminals_is_linear_in_the_terminals() {
        // A pass that searched the live list for each known terminal took
        // seconds here; this must stay a hash lookup each.
        let n = 50_000u32;
        let mut known: HashMap<u32, Vec<Listener>> = (0..n).map(|id| (id, vec![l(1, 1)])).collect();
        let live: HashSet<u32> = (1..n).collect();
        let start = std::time::Instant::now();
        assert_eq!(ended(&mut known, &live).len(), 1);
        assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
    }

    #[test]
    fn changes_name_what_came_and_went_with_its_process() {
        let (added, removed) = changes(&[l(1, 10), l(2, 10)], &[l(2, 10), l(3, 11)]);
        assert_eq!((added, removed), (vec![l(3, 11)], vec![l(1, 10)]));
        let (added, removed) = changes(&[l(2, 10)], &[l(2, 12)]);
        assert_eq!((added, removed), (vec![l(2, 12)], vec![l(2, 10)]), "another process took the port");
        assert_eq!(changes(&[l(1, 1)], &[l(1, 1)]), (vec![], vec![]));
    }
}
