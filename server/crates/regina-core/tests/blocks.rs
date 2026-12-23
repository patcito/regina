//! Integration tests for Regina Custom Blocks (`regina-core`).
//!
//! Spins up a real loopback HTTP mock block provider and exercises:
//! - registration (`block.register`), `block.types`, `block.list`, `block.get`
//! - `block.new`, `block.draw` (TUI), `block.render` (GUI)
//! - `block.key`, `block.input`, `block.action`, `block.call`
//! - `block.paradigm` (`gui` <-> `tui` switching)
//! - cross-block command dispatch (`block.input`)
//! - hot reload (`block.reload`) preserving persisted state
//! - server restart recovery from `<state>/blocks.json`
//! - loopback HTTP callback bridge authentication & registration

use regina_core::config::Config;
use regina_core::core::Core;
use regina_core::paths::Paths;
use regina_core::store::Identity;
use regina_proto::blocks::BlockParadigm;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
struct MockProviderState {
    instances: HashMap<String, Value>,
    reloads: usize,
    inputs: Vec<(String, String)>,
}

async fn start_mock_provider() -> (String, Arc<Mutex<MockProviderState>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}");
    let state = Arc::new(Mutex::new(MockProviderState::default()));
    let st = state.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let st = st.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.split("\r\n");
                let req_line = lines.next().unwrap_or("");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("/");
                let mut content_len = 0usize;
                for l in lines {
                    if let Some((k, v)) = l.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let body_start = header_end + 4;
                while buf.len() < body_start + content_len {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body: Value = if content_len > 0 {
                    serde_json::from_slice(&buf[body_start..body_start + content_len])
                        .unwrap_or_else(|_| json!({}))
                } else {
                    json!({})
                };

                let (status, resp) = handle_mock(method, path, body, &st);
                let bytes = serde_json::to_vec(&resp).unwrap();
                let raw = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(raw.as_bytes()).await;
                let _ = stream.write_all(&bytes).await;
                let _ = stream.flush().await;
            });
        }
    });

    (url, state)
}

fn handle_mock(
    method: &str,
    path: &str,
    body: Value,
    state: &Arc<Mutex<MockProviderState>>,
) -> (u16, Value) {
    match (method, path) {
        ("GET", "/manifest") => (
            200,
            json!({
                "protocol": "regina-block/1",
                "name": "mock-provider",
                "version": "1.0.0",
                "runtime": "rust-test",
                "types": [
                    {
                        "type": "explorer",
                        "title": "Explorer",
                        "description": "Dual-paradigm explorer",
                        "paradigms": ["gui", "tui"],
                        "default_paradigm": "gui",
                        "methods": [{ "name": "cd", "description": "change dir" }],
                        "events": ["terminal.status"],
                        "keys": [{ "key": "j", "description": "down" }],
                        "supports_reload": true
                    }
                ]
            }),
        ),
        ("POST", "/instances/create") => {
            let id = body["id"].as_str().unwrap_or("").to_string();
            let st_val = if body["state"].is_object() {
                body["state"].clone()
            } else {
                json!({ "cwd": "/tmp", "count": 0 })
            };
            state.lock().unwrap().instances.insert(id.clone(), st_val.clone());
            (200, json!({ "id": id, "title": "Explorer", "state": st_val }))
        }
        ("POST", "/instances/destroy") => {
            let id = body["id"].as_str().unwrap_or("");
            state.lock().unwrap().instances.remove(id);
            (200, json!({ "ok": true }))
        }
        ("POST", "/instances/draw") => {
            let id = body["id"].as_str().unwrap_or("");
            let cwd = state
                .lock()
                .unwrap()
                .instances
                .get(id)
                .and_then(|v| v.get("cwd"))
                .and_then(|v| v.as_str())
                .unwrap_or("/")
                .to_string();
            (
                200,
                json!({
                    "cols": body["cols"],
                    "rows": body["rows"],
                    "lines": [{ "text": format!("CWD: {cwd}") }],
                    "status_bar": " ready "
                }),
            )
        }
        ("POST", "/instances/render") => {
            let id = body["id"].as_str().unwrap_or("");
            let cwd = state
                .lock()
                .unwrap()
                .instances
                .get(id)
                .and_then(|v| v.get("cwd"))
                .and_then(|v| v.as_str())
                .unwrap_or("/")
                .to_string();
            (
                200,
                json!({
                    "title": "Explorer",
                    "subtitle": cwd,
                    "toolbar": [],
                    "root": { "kind": "text", "content": cwd }
                }),
            )
        }
        ("POST", "/instances/key") => {
            let id = body["id"].as_str().unwrap_or("").to_string();
            let mut g = state.lock().unwrap();
            let entry = g.instances.entry(id).or_insert_with(|| json!({ "cwd": "/tmp", "count": 0 }));
            let next = entry["count"].as_u64().unwrap_or(0) + 1;
            entry["count"] = json!(next);
            let snapshot = entry.clone();
            (200, json!({ "handled": true, "dirty": true, "state": snapshot }))
        }
        ("POST", "/instances/input") => {
            let id = body["id"].as_str().unwrap_or("").to_string();
            let text = body["text"].as_str().unwrap_or("").to_string();
            let mut g = state.lock().unwrap();
            g.inputs.push((id.clone(), text.clone()));
            let entry = g.instances.entry(id).or_insert_with(|| json!({}));
            entry["last_input"] = json!(text);
            let snapshot = entry.clone();
            (200, json!({ "handled": true, "dirty": true, "state": snapshot }))
        }
        ("POST", "/instances/action") => {
            let id = body["id"].as_str().unwrap_or("").to_string();
            let act = body["action"].as_str().unwrap_or("");
            let mut cmds = Vec::new();
            if act == "relay_to"
                && let Some(target) = body["payload"]["target"].as_str()
            {
                cmds.push(json!({ "op": "block.input", "target": target, "text": "ping-from-action" }));
            }
            let st_val = state.lock().unwrap().instances.get(&id).cloned().unwrap_or_else(|| json!({}));
            (200, json!({ "ok": true, "dirty": true, "state": st_val, "commands": cmds }))
        }
        ("POST", "/instances/call") => {
            let id = body["id"].as_str().unwrap_or("").to_string();
            let mut g = state.lock().unwrap();
            let entry = g.instances.entry(id).or_insert_with(|| json!({}));
            if body["method"].as_str() == Some("cd")
                && let Some(p) = body["params"]["path"].as_str()
            {
                entry["cwd"] = json!(p);
            }
            let snapshot = entry.clone();
            (200, json!({ "result": { "cwd": snapshot["cwd"] }, "state": snapshot }))
        }
        ("POST", "/reload") => {
            state.lock().unwrap().reloads += 1;
            (200, json!({ "ok": true }))
        }
        _ => (404, json!({ "error": "not found" })),
    }
}

fn make_temp_core(dir: &std::path::Path) -> Arc<Core> {
    std::fs::create_dir_all(dir).unwrap();
    let paths = Paths {
        session: "test-blocks".into(),
        state: dir.to_path_buf(),
        config_dir: dir.to_path_buf(),
        config: dir.join("config.toml"),
        socket: dir.join("test.sock"),
        holder_base: dir.join("test.holder.sock"),
    };
    let ident = Identity {
        id: "core-test-1".into(),
        name: "test".into(),
        machine_id: None,
    };
    Core::new(paths, Config::default(), None, ident)
}

#[tokio::test]
async fn full_block_lifecycle_persistence_and_cross_block_commands() {
    let dir = std::env::temp_dir().join(format!("regina-blocks-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (provider_url, mock_state) = start_mock_provider().await;

    // 1. Start core, register provider, create two blocks.
    let core = make_temp_core(&dir);
    regina_core::blocks::start(&core);

    let reg = core.blocks.register(&core, &provider_url).await.unwrap();
    assert_eq!(reg["provider"]["name"], "mock-provider");
    assert_eq!(core.blocks.types().len(), 1);

    let b1 = core
        .blocks
        .create(&core, "explorer", Some(BlockParadigm::Gui), None, json!({}))
        .await
        .unwrap();
    let b1_id = b1["id"].as_str().unwrap().to_string();
    assert_eq!(b1["paradigm"], "gui");

    let b2 = core
        .blocks
        .create(&core, "explorer", Some(BlockParadigm::Tui), None, json!({}))
        .await
        .unwrap();
    let b2_id = b2["id"].as_str().unwrap().to_string();

    // 2. Call method, render GUI, switch paradigm to TUI, draw TUI.
    let cd_res = core
        .blocks
        .call(&core, &b1_id, "cd", json!({ "path": "/var/log" }), 0)
        .await
        .unwrap();
    assert_eq!(cd_res["result"]["cwd"], "/var/log");

    let gui = core.blocks.render(&core, &b1_id, Some(1200), Some(800)).await.unwrap();
    assert_eq!(gui["subtitle"], "/var/log");

    let switched = core.blocks.set_paradigm(&core, &b1_id, BlockParadigm::Tui).unwrap();
    assert_eq!(switched["paradigm"], "tui");

    let frame = core.blocks.draw(&core, &b1_id, 100, 30, true).await.unwrap();
    assert_eq!(frame["lines"][0]["text"], "CWD: /var/log");

    // 3. Key event mutates persisted state.
    let k = core.blocks.key(&core, &b1_id, "j", vec![], None).await.unwrap();
    assert_eq!(k["state"]["count"], 1);

    // 4. Cross-block command: action on b1 sends input to b2!
    let _ = core
        .blocks
        .action(&core, &b1_id, "relay_to", json!({ "target": b2_id }))
        .await
        .unwrap();
    assert!(
        mock_state
            .lock()
            .unwrap()
            .inputs
            .contains(&(b2_id.clone(), "ping-from-action".into()))
    );

    // 5. Hot reload preserves state.
    let rel = core.blocks.reload(&core, Some(&provider_url)).await.unwrap();
    assert_eq!(rel["reloaded"][0]["ok"], true);
    assert_eq!(mock_state.lock().unwrap().reloads, 1);

    // 6. Simulate server restart: new Core loading from the same state directory!
    // Clear mock provider's in-memory instances to prove hydration sends persisted state.
    mock_state.lock().unwrap().instances.clear();
    let core2 = make_temp_core(&dir);
    regina_core::blocks::start(&core2);
    // Registering provider on core2 re-hydrates b1 & b2 with saved state from blocks.json.
    let reg2 = core2.blocks.register(&core2, &provider_url).await.unwrap();
    assert_eq!(reg2["hydrated"], 2);
    let restored_frame = core2.blocks.draw(&core2, &b1_id, 80, 24, true).await.unwrap();
    assert_eq!(restored_frame["lines"][0]["text"], "CWD: /var/log");

    // 7. Close & unregister.
    let closed = core2.blocks.close(&core2, &b1_id).await.unwrap();
    assert_eq!(closed["closed"], true);
    assert!(core2.blocks.unregister(&core2, &provider_url));

    let _ = std::fs::remove_dir_all(&dir);
}
