//! The window's side of the control socket (regina-app's `control`): the
//! commands a script sent arrive in `controlInbox`, polled each second with the
//! view's own state.
//!
//! - The commands that name what they act on (`space.new`, `tab.new`,
//!   `space.rename`, `tab.rename`, `space.close`, `tab.close`, `terminal.kill`)
//!   run here, on the workspace, and are answered at once.
//! - Every other command is the view's (the shown space, tab and pane, the
//!   palette, the theme): it is handed to the contract with the one argument a
//!   key binding would give it, runs through `runCommand` like a key, and is
//!   answered by `controlAck`.
//! - `ls` and `status` are published from here at every poll.

use regina_app::control::{self, Cmd, Hub};
use regina_app::core::{AppCore, PairError, PairOutcome, RunOnCreate};
use regina_app::pairing::{self, PairingInfo};
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static HUB: OnceLock<Option<Arc<Hub>>> = OnceLock::new();

/// The hub of this process's socket, serving it on the first call. `None` where a window is
/// not a desktop's (a phone), when `REGINA_NO_CONTROL=1`, or when another window has this home.
pub fn hub() -> Option<Arc<Hub>> {
    HUB.get_or_init(|| {
        if cfg!(any(target_os = "android", target_os = "ios")) || std::env::var_os("REGINA_NO_CONTROL").is_some_and(|v| v == "1") {
            return None;
        }
        let hub = Hub::new();
        match control::serve(&control::socket_path(), hub.clone()) {
            Ok(()) => Some(hub),
            Err(e) => {
                eprintln!("regina: {e}");
                None
            }
        }
    })
    .clone()
}

/// What the view says about itself at a poll.
pub struct View {
    pub host: String,
    pub route: String,
    pub focus: String,
    pub tab: String,
    pub page: String,
    pub font_size: f64,
}

/// One poll: publishes `ls` and `status`, runs what is the workspace's, answers it, and returns
/// what is the view's as `(seq, name, arg)`: at most one, the contract answers it before the next.
pub fn poll(core: &mut AppCore, hub: &Hub, view: &View, problems: Vec<String>) -> Vec<(u64, String, String)> {
    hub.publish(ls(core, view), status(core, view, problems));
    let mut for_view = Vec::new();
    for Cmd { seq, name, args } in hub.take() {
        match direct(core, view, &name, &args) {
            Some(reply) => hub.ack(seq, reply),
            None => {
                let (arg, given) = control::single_arg(&name, &args);
                if given > 1 {
                    hub.ack(seq, json!({ "error": format!("{name}: the Exact app takes one argument for this command, as a key binding does; {given} were given") }));
                } else if args.get("pane").is_some_and(|v| !v.is_null()) || args.get("terminal").is_some_and(|v| !v.is_null()) {
                    // A target the view cannot aim at: never act on the pane that happens to have the keyboard.
                    hub.ack(seq, json!({ "error": format!("{name}: it acts on the focused pane; --pane and --terminal are not supported for it") }));
                } else if for_view.is_empty() {
                    for_view.push((seq, name, arg));
                } else {
                    // The contract answers one at a time: the rest wait for the next poll.
                    requeue(hub, seq, name, args);
                }
            }
        }
    }
    for_view
}

fn requeue(hub: &Hub, seq: u64, name: String, args: Value) {
    hub.requeue(Cmd { seq, name, args });
}

/// A workspace command that names its target: runs now. `None`: not one of them.
fn direct(core: &mut AppCore, view: &View, name: &str, args: &Value) -> Option<Value> {
    let text = |k: &str| args.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let flag = |k: &str, default: bool| args.get(k).and_then(Value::as_bool).unwrap_or(default);
    let host = view.host.clone();
    let done = |r: Result<(), String>, ok: Value| Some(match r {
        Ok(()) => ok,
        Err(e) => json!({ "error": e }),
    });
    match name {
        "space.new" | "tab.new" => {
            let argv: Vec<String> = match args.get("argv") {
                None | Some(Value::Null) => vec![],
                Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
                Some(_) => return Some(json!({ "error": format!("{name}: argv is a list of strings, such as [\"claude\"]") })),
            };
            let run = RunOnCreate { argv, task: text("task").unwrap_or_default(), focus: flag("focus", true) };
            let folder = text("folder");
            let wanted = text("name").unwrap_or_default();
            let result = if name == "space.new" {
                core.create_space_with(&host, &wanted, folder.as_deref(), text("machine").as_deref(), run)
            } else {
                core.create_tab_with(&host, &text("space").unwrap_or_default(), &wanted, folder.as_deref(), run)
            };
            // The ids are the core's to give: `ls` lists the new one a moment later.
            done(result.map_err(|e| e.to_string()), json!({ "ok": true, "note": "created: it is in `ls` in a moment" }))
        }
        "space.rename" => {
            let Some(id) = text("id").or_else(|| active_space(core, view)) else { return Some(json!({ "error": "space.rename: no space is shown" })) };
            done(core.workspace_op("space.rename", &host, &id, "", args.get("name").and_then(Value::as_str).unwrap_or("")).map_err(|e| e.to_string()), json!({ "ok": true, "space": id }))
        }
        "tab.rename" => {
            let Some(id) = text("id").or_else(|| (!view.tab.is_empty()).then(|| view.tab.clone())) else { return Some(json!({ "error": "tab.rename: no tab is shown" })) };
            let Some(space) = core.space_of_tab(&host, &id) else { return Some(json!({ "error": format!("no tab {id}: `ls` lists them") })) };
            done(core.workspace_op("tab.rename", &host, &space, &id, args.get("name").and_then(Value::as_str).unwrap_or("")).map_err(|e| e.to_string()), json!({ "ok": true, "tab": id }))
        }
        "space.close" => {
            let Some(id) = text("id").or_else(|| active_space(core, view)) else { return Some(json!({ "error": "space.close: no space is shown" })) };
            if !core.spaces(&host).iter().any(|s| s.id == id) {
                return Some(json!({ "error": format!("no space {id}: `ls` lists them") }));
            }
            // A script is the one who asked: no "are you sure" (`confirmed` is accepted and ignored).
            done(core.workspace_op("space.close", &host, &id, "", "").map_err(|e| e.to_string()), json!({ "ok": true, "space": id }))
        }
        "tab.close" => {
            let Some(id) = text("id").or_else(|| (!view.tab.is_empty()).then(|| view.tab.clone())) else { return Some(json!({ "error": "tab.close: no tab is shown" })) };
            let Some(space) = core.space_of_tab(&host, &id) else { return Some(json!({ "error": format!("no tab {id}: `ls` lists them") })) };
            done(core.workspace_op("tab.close", &host, &space, &id, "").map_err(|e| e.to_string()), json!({ "ok": true, "tab": id }))
        }
        n if n.starts_with("layout.") => Some(match regina_app::layouts::run(&regina_app::settings_file::app_dir(), n, args) {
            Ok(o) => json!({ "ok": true, "layout": o.shown }),
            Err(e) => json!({ "error": e }),
        }),
        "terminal.kill" => {
            let Some(id) = text("terminal") else { return Some(json!({ "error": "terminal.kill: name a terminal" })) };
            let key = core.terminal_key_for(&host, &id);
            done(core.close_terminal(&key).map_err(|e| e.to_string()), json!({ "ok": true, "terminal": key }))
        }
        "hosts.list" => Some(hosts_list(core)),
        "hosts.pair" => Some(hosts_pair(core, args)),
        "hosts.remove" => Some(hosts_remove(core, args)),
        _ => None,
    }
}

/// Paired hosts only (never demo hosts, never bearer tokens).
fn hosts_list(core: &AppCore) -> Value {
    let rows = core.host_rows();
    let hosts: Vec<Value> = core
        .paired()
        .iter()
        .map(|h| {
            let row = rows.iter().find(|r| r.id == h.id);
            let state = row.map(|r| r.state_kind.as_str()).unwrap_or("offline");
            let fingerprint = row.map(|r| r.fingerprint.clone()).unwrap_or_else(|| pairing::display_fingerprint(&h.cert_sha256));
            json!({
                "id": h.id,
                "name": h.name,
                "address": h.endpoint(),
                "fingerprint": fingerprint,
                "cert_sha256": h.cert_sha256,
                "core_id": h.core_id,
                "local": !h.local_socket.is_empty(),
                "state": state,
            })
        })
        .collect();
    json!({ "hosts": hosts })
}

fn hosts_pair(core: &mut AppCore, args: &Value) -> Value {
    let Some(info_val) = args.get("info") else {
        return json!({ "error": "pair: missing info" });
    };
    let Ok(info) = serde_json::from_value::<PairingInfo>(info_val.clone()) else {
        return json!({ "error": "pair: invalid pairing info" });
    };
    let replace = args.get("replace").and_then(Value::as_bool).unwrap_or(false);
    match core.pair(info, replace) {
        Ok(outcome) => {
            let (kind, id) = match outcome {
                PairOutcome::Added(id) => {
                    core.connect(&id);
                    ("added", id)
                }
                PairOutcome::Updated(id) => {
                    core.connect(&id);
                    ("updated", id)
                }
                PairOutcome::Unchanged(id) => {
                    core.connect_unless_live(&id);
                    ("unchanged", id)
                }
            };
            let paired = core.paired().iter().find(|h| h.id == id);
            json!({
                "ok": true,
                "outcome": kind,
                "id": id,
                "name": paired.map(|h| h.name.as_str()).unwrap_or(""),
                "address": paired.map(|h| h.endpoint()).unwrap_or_default(),
                "fingerprint": paired.map(|h| pairing::display_fingerprint(&h.cert_sha256)).unwrap_or_default(),
            })
        }
        Err(PairError::PinChanged { host, name }) => json!({
            "error": format!("{name} ({host}) is already paired with another certificate; re-run with --replace to replace it"),
            "code": "pin-changed",
            "id": host,
            "name": name,
        }),
        Err(PairError::Invalid(e)) => json!({ "error": e }),
    }
}

fn hosts_remove(core: &mut AppCore, args: &Value) -> Value {
    let target = args.get("target").and_then(Value::as_str).map(str::trim).unwrap_or("");
    if target.is_empty() {
        return json!({ "error": "hosts remove: specify a host name or id" });
    }
    let resolved = resolve_host(core, target);
    let (id, name) = match resolved {
        Ok(pair) => pair,
        Err(e) => return json!({ "error": e }),
    };
    match core.remove_host(&id) {
        Ok(()) => json!({ "ok": true, "id": id, "name": name }),
        Err(e) => json!({ "error": e }),
    }
}

fn resolve_host(core: &AppCore, target: &str) -> Result<(String, String), String> {
    let paired = core.paired();
    if let Some(h) = paired.iter().find(|h| h.id == target) {
        return Ok((h.id.clone(), h.name.clone()));
    }
    let exact: Vec<_> = paired.iter().filter(|h| h.name == target).collect();
    if exact.len() == 1 {
        return Ok((exact[0].id.clone(), exact[0].name.clone()));
    }
    if exact.len() > 1 {
        let ids: Vec<&str> = exact.iter().map(|h| h.id.as_str()).collect();
        return Err(format!("multiple hosts are named {target:?} ({}); pass the host id instead", ids.join(", ")));
    }
    let ci: Vec<_> = paired.iter().filter(|h| h.name.eq_ignore_ascii_case(target)).collect();
    if ci.len() == 1 {
        return Ok((ci[0].id.clone(), ci[0].name.clone()));
    }
    if ci.len() > 1 {
        let ids: Vec<&str> = ci.iter().map(|h| h.id.as_str()).collect();
        return Err(format!("multiple hosts match {target:?} ({}); pass the host id instead", ids.join(", ")));
    }
    Err(format!("no paired host matches {target:?}; run `regina-app hosts list` to see them"))
}

fn active_space(core: &AppCore, view: &View) -> Option<String> {
    let key = if view.focus.is_empty() { &view.route } else { &view.focus };
    if key.is_empty() {
        return None;
    }
    let space = core.terminal(key).space;
    (!space.is_empty()).then_some(space)
}

/// `ls`: the hosts, each with its spaces, their tabs and terminals; `spaces` is the shown host's, as 0.1.27's.
fn ls(core: &AppCore, view: &View) -> Value {
    let shown = view.focus.clone();
    let hosts: Vec<Value> = core
        .all_configs()
        .into_iter()
        .map(|c| {
            let spaces: Vec<Value> = core
                .spaces(&c.id)
                .into_iter()
                .map(|s| {
                    let tabs: Vec<Value> = s
                        .tabs
                        .iter()
                        .map(|t| {
                            let terminals: Vec<Value> = t
                                .terminals
                                .iter()
                                .map(|k| {
                                    let v = core.terminal_base(k);
                                    json!({
                                        "terminal": k.split_once('~').map_or(k.as_str(), |(_, id)| id),
                                        "key": k,
                                        "status": format!("{:?}", v.status).to_lowercase(),
                                        "app": format!("{:?}", v.app).to_lowercase(),
                                        "name": v.title,
                                        "cwd": v.cwd,
                                        "focused": *k == shown,
                                    })
                                })
                                .collect();
                            json!({ "id": t.id, "name": t.name, "label": t.label, "active": t.id == view.tab, "settled": t.settled, "terminals": terminals })
                        })
                        .collect();
                    json!({ "id": s.id, "name": s.name, "folder": s.folder, "machine": s.machine, "tabs": tabs })
                })
                .collect();
            json!({ "id": c.id, "name": c.name, "spaces": spaces })
        })
        .collect();
    let current = hosts.iter().find(|h| h["id"] == view.host.as_str()).and_then(|h| h.get("spaces")).cloned().unwrap_or_else(|| json!([]));
    json!({ "spaces": current, "hosts": hosts })
}

fn status(core: &AppCore, view: &View, problems: Vec<String>) -> Value {
    let space = active_space(core, view);
    json!({
        "font_size": view.font_size,
        "space": space,
        "tab": (!view.tab.is_empty()).then_some(&view.tab),
        "focused_pane": (!view.focus.is_empty()).then_some(&view.focus),
        "page": view.page,
        "host": view.host,
        "layout": "main",
        "errors": problems,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_command_with_two_arguments_is_refused_and_one_with_a_pane_target_never_aims_at_another_pane() {
        let hub = Hub::new();
        let mut core = AppCore::default();
        let view = View { host: "h1".into(), route: String::new(), focus: String::new(), tab: String::new(), page: "home".into(), font_size: 13.0 };
        let h = hub.clone();
        let t = std::thread::spawn(move || {
            let two = h.handle(&json!({"do": "pane.split", "args": {"direction": "right", "pane": "p1"}}));
            let one = h.handle(&json!({"do": "pane.zoom", "args": {"pane": "p1"}}));
            let fine = h.handle(&json!({"do": "space.next"}));
            (two, one, fine)
        });
        let mut seen = Vec::new();
        let start = std::time::Instant::now();
        while seen.is_empty() && start.elapsed() < std::time::Duration::from_secs(3) {
            for (seq, name, arg) in poll(&mut core, &hub, &view, vec![]) {
                hub.ack(seq, json!({"ok": true}));
                seen.push((name, arg));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let (two, one, fine) = t.join().unwrap();
        assert!(two["error"].as_str().unwrap().contains("one argument"), "{two}");
        assert!(one["error"].as_str().unwrap().contains("focused pane"), "{one}");
        assert_eq!(fine["ok"], true);
        assert_eq!(seen, vec![("space.next".to_string(), String::new())]);
    }

    #[test]
    fn space_new_names_the_target_it_needs_and_reports_why_it_cannot() {
        let mut core = AppCore::default();
        let view = View { host: "nobody".into(), route: String::new(), focus: String::new(), tab: String::new(), page: String::new(), font_size: 13.0 };
        let r = direct(&mut core, &view, "space.new", &json!({"name": "x"})).unwrap();
        assert!(r["error"].is_string(), "no such host: {r}");
        let r = direct(&mut core, &view, "space.new", &json!({"argv": "claude"})).unwrap();
        assert!(r["error"].as_str().unwrap().contains("argv is a list"), "{r}");
        assert!(direct(&mut core, &view, "space.next", &Value::Null).is_none(), "the view's commands are not ours");
        let r = direct(&mut core, &view, "tab.close", &json!({"id": "nope"})).unwrap();
        assert!(r["error"].as_str().unwrap().contains("no tab"), "{r}");
    }

    #[test]
    fn hosts_pair_list_and_remove_persist_and_never_leak_tokens() {
        let mut core = AppCore::default();
        let view = View { host: String::new(), route: String::new(), focus: String::new(), tab: String::new(), page: "home".into(), font_size: 13.0 };
        let token = "secret-bearer-token-0123456789abcdef";
        let fp1 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let fp2 = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let info = PairingInfo {
            address: "studio.example".into(),
            port: 4433,
            cert_sha256: fp1.into(),
            token: token.into(),
            name: "studio".into(),
            tcp_address: String::new(),
            quic: vec!["studio.example:4433".into()],
            tcp: vec![],
            core_id: "core-abc".into(),
        };

        // Initially empty.
        let listed = direct(&mut core, &view, "hosts.list", &Value::Null).unwrap();
        assert_eq!(listed["hosts"].as_array().unwrap().len(), 0);

        // Pair adds the host, marks dirty for persistence, and never leaks the token.
        let paired = direct(&mut core, &view, "hosts.pair", &json!({ "info": info, "replace": false })).unwrap();
        assert_eq!(paired["ok"], true, "{paired}");
        assert_eq!(paired["outcome"], "added");
        assert_eq!(paired["name"], "studio");
        assert_eq!(paired["address"], "studio.example:4433");
        assert!(!paired.to_string().contains(token), "pair reply must never contain token");
        assert!(core.hosts_dirty && core.secrets_dirty);
        let id = paired["id"].as_str().unwrap().to_string();

        // Listing shows id, name, address, fingerprint, and never the token.
        let listed = direct(&mut core, &view, "hosts.list", &Value::Null).unwrap();
        assert!(!listed.to_string().contains(token), "hosts.list reply must never contain token");
        let hosts = listed["hosts"].as_array().unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0]["id"], id);
        assert_eq!(hosts[0]["name"], "studio");
        assert_eq!(hosts[0]["address"], "studio.example:4433");
        assert_eq!(hosts[0]["cert_sha256"], fp1);

        // Re-pairing with the same info is unchanged.
        let again = direct(&mut core, &view, "hosts.pair", &json!({ "info": info, "replace": false })).unwrap();
        assert_eq!(again["outcome"], "unchanged");

        // Changing the pin without --replace is refused; with --replace it updates.
        let mut rotated = info.clone();
        rotated.cert_sha256 = fp2.into();
        let refused = direct(&mut core, &view, "hosts.pair", &json!({ "info": rotated, "replace": false })).unwrap();
        assert_eq!(refused["code"], "pin-changed");
        assert!(!refused.to_string().contains(token));
        let updated = direct(&mut core, &view, "hosts.pair", &json!({ "info": rotated, "replace": true })).unwrap();
        assert_eq!(updated["outcome"], "updated");
        assert!(!updated.to_string().contains(token));

        // Remove by name (case-insensitive) succeeds and marks dirty.
        core.hosts_dirty = false;
        core.secrets_dirty = false;
        let removed = direct(&mut core, &view, "hosts.remove", &json!({ "target": "STUDIO" })).unwrap();
        assert_eq!(removed["ok"], true, "{removed}");
        assert_eq!(removed["id"], id);
        assert!(core.hosts_dirty && core.secrets_dirty);
        assert!(core.paired().is_empty());

        // Removing again reports not found.
        let missing = direct(&mut core, &view, "hosts.remove", &json!({ "target": "studio" })).unwrap();
        assert!(missing["error"].as_str().unwrap().contains("no paired host"), "{missing}");
    }

    #[test]
    fn hosts_remove_refuses_ambiguous_name_and_accepts_id() {
        let mut core = AppCore::default();
        let view = View { host: String::new(), route: String::new(), focus: String::new(), tab: String::new(), page: "home".into(), font_size: 13.0 };
        let fp = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        for addr in ["a.example", "b.example"] {
            let info = PairingInfo {
                address: addr.into(),
                port: 4433,
                cert_sha256: fp.into(),
                token: "secret-bearer-token-0123456789abcdef".into(),
                name: "dup".into(),
                quic: vec![format!("{addr}:4433")],
                ..Default::default()
            };
            let r = direct(&mut core, &view, "hosts.pair", &json!({ "info": info, "replace": false })).unwrap();
            assert_eq!(r["ok"], true);
        }
        let err = direct(&mut core, &view, "hosts.remove", &json!({ "target": "dup" })).unwrap();
        assert!(err["error"].as_str().unwrap().contains("multiple hosts"), "{err}");
        let first_id = core.paired()[0].id.clone();
        let ok = direct(&mut core, &view, "hosts.remove", &json!({ "target": first_id })).unwrap();
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(core.paired().len(), 1);
    }
}
