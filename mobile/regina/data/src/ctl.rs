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

use regina_app::core::AppCore;
use regina_app::control::{self, Cmd, Hub};
use regina_app::core::RunOnCreate;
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
        _ => None,
    }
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
                                    let v = core.terminal(k);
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
        while seen.len() < 1 && start.elapsed() < std::time::Duration::from_secs(3) {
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
}
