//! The terminal list kept current from `events.subscribe` (schema/README.md,
//! "Events"), and the home screen's view of it: sessions grouped by
//! workspace. The event application follows the desktop app's
//! (the former desktop app's `EventLines`), so both clients read a core the same way.

use crate::types::{Status, TerminalInfo, Workspace};
use serde_json::Value;
use std::collections::BTreeMap;

/// The desktop app's layout document, whose `spaces` are the workspaces.
pub const LAYOUT_DOC: &str = "regina-app";

#[derive(Default)]
pub struct Terminals {
    /// The last event applied: older ones were in the snapshot.
    pub seq: u64,
    /// Every terminal the stream describes, in its order.
    pub records: Vec<Value>,
    /// Bytes of an event line not complete yet (DATA frames split lines anywhere).
    pending: Vec<u8>,
}

/// What a pushed piece of the event stream changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pushed {
    pub terminals: bool,
    /// The layout document changed, or events were missed: read it again.
    pub layout: bool,
    /// Each notification, for the event history: (type, terminal, data).
    pub events: Vec<(String, Option<String>, Value)>,
    pub heartbeat: bool,
}

impl Terminals {
    /// From `events.subscribe`'s reply.
    pub fn from_snapshot(snapshot: &Value) -> Terminals {
        Terminals {
            seq: snapshot["seq"].as_u64().unwrap_or(0),
            records: snapshot["terminals"].as_array().cloned().unwrap_or_default(),
            pending: Vec::new(),
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Pushed {
        self.pending.extend_from_slice(bytes);
        let mut pushed = Pushed::default();
        while let Some(i) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=i).collect();
            let Ok(msg) = serde_json::from_slice::<Value>(&line[..line.len() - 1]) else { continue };
            let p = &msg["params"];
            match msg["method"].as_str() {
                Some("missed") => {
                    self.records = p["terminals"].as_array().cloned().unwrap_or_default();
                    self.seq = p["seq"].as_u64().unwrap_or(self.seq);
                    pushed.terminals = true;
                    pushed.layout = true;
                    pushed.events.push(("missed".into(), None, Value::Null));
                }
                Some("heartbeat") => pushed.heartbeat = true,
                Some("event") if p["seq"].as_u64().is_none_or(|s| s > self.seq) => {
                    self.seq = p["seq"].as_u64().unwrap_or(self.seq);
                    let kind = p["type"].as_str().unwrap_or_default().to_string();
                    if kind == "doc" {
                        pushed.layout |= p["data"]["name"] == LAYOUT_DOC && p["machine"].is_null();
                    } else {
                        pushed.terminals |= self.apply(p);
                    }
                    pushed.events.push((kind, p["terminal"].as_str().map(str::to_owned), p["data"].clone()));
                }
                _ => {}
            }
        }
        pushed
    }

    /// One event's change to the terminal it names.
    fn apply(&mut self, p: &Value) -> bool {
        let (kind, address, data) = (p["type"].as_str().unwrap_or_default(), &p["terminal"], &p["data"]);
        let at = self.records.iter().position(|t| &t["address"] == address);
        let whole = match kind {
            "created" | "restarted" => Some(data),
            "labels" => data.get("record"),
            _ => None,
        };
        if let Some(record) = whole {
            match at {
                Some(i) => self.records[i] = record.clone(),
                None => self.records.push(record.clone()),
            }
            return true;
        }
        let Some(i) = at else { return false };
        if kind == "removed" {
            self.records.remove(i);
            return true;
        }
        let t = &mut self.records[i];
        let mut set = |keys: &[&str]| keys.iter().for_each(|k| t[*k] = data[*k].clone());
        match kind {
            "finished" | "lost" => {
                set(&["reason", "exit_code", "signal", "finished_ms"]);
                t["state"] = if kind == "lost" { "live" } else { "finished" }.into();
                if kind == "lost" {
                    t["pid"] = Value::Null;
                }
                t.as_object_mut().map(|r| r.remove("foreground"));
            }
            "status" => {
                set(&["status", "records", "reported"]);
                t["status_ms"] = now_ms().into();
            }
            "turn" => set(&["turn"]),
            "title" => set(&["title"]),
            "labels" => set(&["labels"]),
            "name" => set(&["name"]),
            "keep" => {
                set(&["keep"]);
                if data.get("resume_state").is_some() {
                    set(&["resume_state"]);
                }
            }
            "resume_state" => set(&["resume_state"]),
            "size" => set(&["cols", "rows"]),
            "foreground" => t["foreground"] = data.clone(),
            "activity" => set(&["activity"]),
            _ => return false,
        }
        true
    }

    /// Live terminals, as the home screen lists them.
    pub fn live(&self) -> Vec<TerminalInfo> {
        self.records.iter().filter(|t| t["state"] == "live").map(info).collect()
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn status(record: &Value) -> Status {
    match record["status"]["state"].as_str() {
        None => Status::None,
        Some("idle") => Status::Idle,
        Some("working") => Status::Working,
        Some("blocked") => Status::Blocked,
        Some("done") => Status::Done,
        Some("error") => Status::Error,
        Some(_) => Status::Working,
    }
}

fn text(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// A core terminal record as a list row.
pub fn info(t: &Value) -> TerminalInfo {
    let created = t["created_ms"].as_u64().unwrap_or(0);
    TerminalInfo {
        address: t["address"].as_str().unwrap_or_default().to_string(),
        name: t["name"].as_str().unwrap_or_default().to_string(),
        title: t["title"].as_str().unwrap_or_default().to_string(),
        cwd: t["cwd"].as_str().unwrap_or_default().to_string(),
        foreground: text(&t["foreground"]["name"]),
        foreground_cwd: text(&t["foreground"]["cwd"]),
        status: status(t),
        status_message: text(&t["status"]["msg"]).or_else(|| text(&t["status"]["title"])),
        live: t["state"] == "live",
        cols: t["cols"].as_u64().unwrap_or(0) as u16,
        rows: t["rows"].as_u64().unwrap_or(0) as u16,
        last_activity_ms: t["status_ms"].as_u64().unwrap_or(0).max(created),
        space: text(&t["labels"]["regina.space"]),
        raw: t.clone(),
    }
}

fn base_name(folder: &str) -> String {
    let trimmed = folder.trim_end_matches(['/', '\\']);
    match trimmed.rsplit(['/', '\\']).next() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ if folder.is_empty() => "Sessions".to_string(),
        _ => folder.to_string(),
    }
}

/// Sessions grouped by workspace: the desktop app's spaces first, in their
/// order (from the layout document), then one workspace per remaining start
/// folder. Empty desktop spaces are kept (the desktop shows them too).
pub fn workspaces(layout: &Value, terminals: &[TerminalInfo]) -> Vec<Workspace> {
    let mut out: Vec<Workspace> = layout["spaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let id = s["id"].as_str().filter(|id| !id.is_empty())?.to_string();
            let folder = s["folder"].as_str().unwrap_or_default().to_string();
            let name = text(&s["name"]).unwrap_or_else(|| base_name(&folder));
            Some(Workspace { id, name, folder, sessions: Vec::new() })
        })
        .collect();
    let mut by_folder: BTreeMap<String, Vec<TerminalInfo>> = BTreeMap::new();
    for t in terminals {
        match t.space.as_ref().and_then(|space| out.iter_mut().find(|w| &w.id == space)) {
            Some(w) => w.sessions.push(t.clone()),
            None => by_folder.entry(t.cwd.clone()).or_default().push(t.clone()),
        }
    }
    for (folder, sessions) in by_folder {
        out.push(Workspace { id: format!("dir:{folder}"), name: base_name(&folder), folder, sessions });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(v: Value) -> Vec<u8> {
        let mut s = v.to_string().into_bytes();
        s.push(b'\n');
        s
    }

    #[test]
    fn an_activity_event_replaces_the_records_activity() {
        let mut t = Terminals::from_snapshot(&json!({"seq": 1, "terminals": [
            {"address": "t1", "state": "live", "cwd": "/w", "created_ms": 1, "activity": {"doing": "old"}}
        ]}));
        let a = json!({"doing": "Fix the login bug", "doing_from": "title", "notice": {"seq": 1, "source": "osc777", "ms": 5, "body": "Claude needs your permission"}});
        t.push(&line(json!({"method": "event", "params": {"seq": 2, "type": "activity", "terminal": "t1", "data": {"activity": a}}})));
        assert_eq!(t.live()[0].raw["activity"], a);
        // A core without activity (0.1.39) leaves the field out: nothing breaks.
        let old = Terminals::from_snapshot(&json!({"seq": 1, "terminals": [{"address": "t2", "state": "live", "cwd": "/w"}]}));
        assert!(old.live()[0].raw.get("activity").is_none());
    }

    #[test]
    fn events_apply_in_order_and_old_ones_are_ignored() {
        let mut t = Terminals::from_snapshot(&json!({"seq": 5, "terminals": [
            {"address": "t1", "state": "live", "cwd": "/home/a/proj", "created_ms": 10, "title": ""}
        ]}));
        let mut wire = Vec::new();
        wire.extend(line(json!({"method": "event", "params": {"seq": 4, "type": "title", "terminal": "t1", "data": {"title": "old"}}})));
        wire.extend(line(json!({"method": "event", "params": {"seq": 6, "type": "title", "terminal": "t1", "data": {"title": "vim"}}})));
        wire.extend(line(json!({"method": "event", "params": {"seq": 7, "type": "created", "terminal": "t2", "data": {"address": "t2", "state": "live", "cwd": "/srv"}}})));
        wire.extend(line(json!({"method": "event", "params": {"seq": 8, "type": "status", "terminal": "t1", "data": {"status": {"state": "blocked", "msg": "allow?"}, "records": {}, "reported": true}}})));
        wire.extend(line(json!({"method": "heartbeat", "params": {"seq": 8}})));
        // Split the bytes at an awkward place.
        let (a, b) = wire.split_at(37);
        let first = t.push(a);
        let second = t.push(b);
        assert!(second.terminals && second.heartbeat);
        assert_eq!(first.events.len() + second.events.len(), 3, "the stale title is not an event");
        let live = t.live();
        assert_eq!(live.len(), 2);
        assert_eq!(live[0].title, "vim");
        assert_eq!(live[0].status, Status::Blocked);
        assert_eq!(live[0].status_message.as_deref(), Some("allow?"));
        assert!(live[0].last_activity_ms > 10);
        t.push(&line(json!({"method": "event", "params": {"seq": 9, "type": "finished", "terminal": "t2", "data": {"reason": "exited", "exit_code": 0}}})));
        assert_eq!(t.live().len(), 1);
        t.push(&line(
            json!({"method": "event", "params": {"seq": 10, "type": "removed", "terminal": "t2", "data": {}}}),
        ));
        assert_eq!(t.records.len(), 1);
        let p = t.push(&line(json!({"method": "missed", "params": {"seq": 40, "terminals": []}})));
        assert!(p.layout && p.terminals);
        assert!(t.records.is_empty());
        assert_eq!(t.seq, 40);
    }

    #[test]
    fn only_this_cores_layout_document_asks_for_a_reread() {
        let mut t = Terminals::default();
        let p = t.push(&line(json!({"method": "event", "params": {"seq": 1, "type": "doc", "data": {"name": "regina-app", "version": 3}}})));
        assert!(p.layout);
        let p = t.push(&line(json!({"method": "event", "params": {"seq": 2, "type": "doc", "machine": "rohan", "data": {"name": "regina-app"}}})));
        assert!(!p.layout);
        let p =
            t.push(&line(json!({"method": "event", "params": {"seq": 3, "type": "doc", "data": {"name": "other"}}})));
        assert!(!p.layout);
    }

    #[test]
    fn sessions_group_by_desktop_space_then_by_folder() {
        let rec = |a: &str, cwd: &str, space: Option<&str>| {
            info(
                &json!({"address": a, "state": "live", "cwd": cwd, "labels": space.map(|s| json!({"regina.space": s})).unwrap_or(json!({}))}),
            )
        };
        let terminals = vec![
            rec("t1", "/home/p/regina", Some("s1")),
            rec("t2", "/home/p/other", None),
            rec("t3", "/home/p/other", None),
            rec("t4", "/tmp", Some("gone")),
        ];
        let layout = json!({"spaces": [{"id": "s1", "name": "", "folder": "/home/p/regina/"}, {"id": "s2", "name": "Empty", "folder": "/x"}]});
        let w = workspaces(&layout, &terminals);
        let names: Vec<&str> = w.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["regina", "Empty", "other", "tmp"]);
        assert_eq!(w[0].sessions.len(), 1);
        assert_eq!(w[2].sessions.len(), 2);
        assert_eq!(w[3].id, "dir:/tmp");
        assert!(workspaces(&Value::Null, &[]).is_empty());
    }

    #[test]
    fn resume_state_and_keep_events_update_terminal_record() {
        let mut t = Terminals::from_snapshot(&json!({"seq": 1, "terminals": [
            {"address": "t1", "state": "live", "keep": true, "resume_state": "none", "cwd": "/w"}
        ]}));
        assert_eq!(t.live()[0].raw["resume_state"], "none");
        t.push(&line(json!({"method": "event", "params": {"seq": 2, "type": "resume_state", "terminal": "t1", "data": {"resume_state": "saved"}}})));
        assert_eq!(t.live()[0].raw["resume_state"], "saved");
        t.push(&line(json!({"method": "event", "params": {"seq": 3, "type": "keep", "terminal": "t1", "data": {"keep": false, "resume_state": null}}})));
        assert_eq!(t.live()[0].raw["keep"], false);
        assert!(t.live()[0].raw["resume_state"].is_null());
    }
}
