//! Regina Custom Blocks manager (`regina-core`).
//!
//! Manages runtime-registered external block providers speaking the
//! JSON-over-HTTP Block Protocol (`regina-block/1`), persists open block
//! instances and their `state` across server restarts in `<state>/blocks.json`,
//! routes TUI `draw` / GUI `render` / `key` / `input` / `action` / `call` /
//! `event` / `reload` requests, and executes cross-block and terminal commands.

pub mod http;
pub mod store;

use crate::core::Core;
use crate::events::Subject;
use crate::term::Term;
use regina_proto::blocks::{
    BLOCK_PROTOCOL_VERSION, BlockCommand, BlockInstanceRecord, BlockParadigm, BlockTypeManifest,
    ProviderManifest, parse_loopback_url, valid_block_type_name,
};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

const MAX_COMMAND_DEPTH: u8 = 4;

#[derive(Debug, Clone)]
pub struct ProviderEntry {
    pub url: String,
    pub manifest: ProviderManifest,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    providers: BTreeMap<String, ProviderEntry>,
    /// block_type -> (provider_url, manifest)
    types: BTreeMap<String, (String, BlockTypeManifest)>,
    instances: BTreeMap<String, BlockInstanceRecord>,
    /// Tracks which persisted instances have been hydrated on their provider in this core run.
    hydrated: HashMap<String, bool>,
    bridge_url: Option<String>,
    bridge_token: Option<String>,
}

pub struct Blocks {
    inner: Mutex<Inner>,
}

impl Default for Blocks {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                next_id: 1,
                ..Default::default()
            }),
        }
    }
}

/// Start the blocks subsystem on core boot: load persisted state, start the
/// loopback HTTP callback bridge, attach event forwarding, and attempt to
/// re-connect any previously registered providers in the background.
pub fn start(core: &Arc<Core>) {
    let saved = store::load(&core.paths.state);
    let saved_providers = saved.providers.clone();
    {
        let mut g = core.blocks.inner.lock().unwrap();
        g.next_id = saved.next_id.max(1);
        g.instances = saved.instances;
    }

    // Attach event tap so terminal / core events are forwarded to subscribed blocks.
    let weak = Arc::downgrade(core);
    core.events.set_tap(Box::new(move |ty, terminal, data| {
        // Avoid infinite loops from our own block lifecycle events unless explicitly subscribed.
        if ty == "block.updated" || ty == "block.types_changed" {
            return;
        }
        let Some(core) = weak.upgrade() else {
            return;
        };
        let event_name = normalize_event_name(ty, terminal.is_some());
        let targets = core.blocks.matching_instances(&event_name);
        if targets.is_empty() {
            return;
        }
        let payload = json!({
            "type": event_name,
            "raw_type": ty,
            "terminal": terminal,
            "data": data,
        });
        for id in targets {
            let c = core.clone();
            let ev = payload.clone();
            tokio::spawn(async move {
                let _ = c.blocks.dispatch_event(&c, &id, ev, 0).await;
            });
        }
    }));

    let c = core.clone();
    tokio::spawn(async move {
        if let Some((url, token)) = http::start_bridge(c.clone()).await {
            let mut g = c.blocks.inner.lock().unwrap();
            g.bridge_url = Some(url);
            g.bridge_token = Some(token);
        }
        // Best-effort re-registration of providers from previous run.
        for url in saved_providers {
            let _ = c.blocks.register(&c, &url).await;
        }
    });
}

fn normalize_event_name(ty: &str, has_terminal: bool) -> String {
    if ty.contains('.') {
        ty.to_string()
    } else if has_terminal {
        format!("terminal.{ty}")
    } else {
        ty.to_string()
    }
}

impl Blocks {
    pub fn bridge_info(&self) -> Value {
        let g = self.inner.lock().unwrap();
        json!({
            "url": g.bridge_url,
            "token": g.bridge_token,
        })
    }

    fn persist(&self, core: &Core) {
        let saved = {
            let g = self.inner.lock().unwrap();
            store::SavedBlocks {
                next_id: g.next_id,
                providers: g.providers.keys().cloned().collect(),
                instances: g.instances.clone(),
            }
        };
        store::save(&core.paths.state, &saved);
    }

    fn matching_instances(&self, event_name: &str) -> Vec<String> {
        let g = self.inner.lock().unwrap();
        g.instances
            .values()
            .filter(|inst| {
                g.types
                    .get(&inst.block_type)
                    .is_some_and(|(_, m)| m.subscribes_to(event_name))
            })
            .map(|inst| inst.id.clone())
            .collect()
    }

    /// Register a loopback HTTP block provider by fetching `GET /manifest` and
    /// re-hydrating any persisted instances of its block types.
    pub async fn register(&self, core: &Arc<Core>, raw_url: &str) -> RpcResult {
        let url = raw_url.trim().trim_end_matches('/').to_string();
        if parse_loopback_url(&url).is_none() {
            return Err(RpcError::invalid(format!(
                "provider url must be an http:// loopback URL (e.g. http://127.0.0.1:4321), got {raw_url:?}"
            )));
        }

        let manifest_val = http::get_json(&url, "/manifest")
            .await
            .map_err(|e| RpcError::unavailable(format!("failed to fetch manifest from {url}: {e}")))?;
        let manifest: ProviderManifest = serde_json::from_value(manifest_val)
            .map_err(|e| RpcError::invalid(format!("invalid provider manifest from {url}: {e}")))?;

        if manifest.protocol != BLOCK_PROTOCOL_VERSION {
            return Err(RpcError::invalid(format!(
                "unsupported block protocol {:?} (expected {BLOCK_PROTOCOL_VERSION:?})",
                manifest.protocol
            )));
        }
        if manifest.types.is_empty() {
            return Err(RpcError::invalid("provider manifest declares no block types"));
        }
        for t in &manifest.types {
            if !valid_block_type_name(&t.block_type) {
                return Err(RpcError::invalid(format!("invalid block type name {:?}", t.block_type)));
            }
            if t.paradigms.is_empty() {
                return Err(RpcError::invalid(format!(
                    "block type {:?} must declare at least one paradigm (tui or gui)",
                    t.block_type
                )));
            }
        }

        let registered_types: Vec<String> = manifest.types.iter().map(|t| t.block_type.clone()).collect();
        let to_hydrate: Vec<BlockInstanceRecord> = {
            let mut g = self.inner.lock().unwrap();
            // Remove old types owned by this provider URL before inserting fresh ones.
            g.types.retain(|_, (u, _)| u != &url);
            for t in &manifest.types {
                g.types.insert(t.block_type.clone(), (url.clone(), t.clone()));
            }
            g.providers.insert(
                url.clone(),
                ProviderEntry {
                    url: url.clone(),
                    manifest: manifest.clone(),
                },
            );
            // Update provider_url on any persisted instances of these types and collect for hydration.
            let Inner {
                types, instances, ..
            } = &mut *g;
            let mut list = Vec::new();
            for inst in instances.values_mut() {
                if registered_types.contains(&inst.block_type) {
                    inst.provider_url = url.clone();
                    if let Some((_, tm)) = types.get(&inst.block_type) {
                        inst.paradigms = tm.paradigms.clone();
                    }
                    list.push(inst.clone());
                }
            }
            list
        };

        self.persist(core);

        // Re-hydrate persisted instances on the provider so they survive restarts.
        let mut hydrated_count = 0usize;
        for inst in to_hydrate {
            if self.hydrate_instance(core, &inst).await.is_ok() {
                hydrated_count += 1;
            }
        }

        core.events.emit(
            "block.types_changed",
            None,
            Subject::Core,
            json!({
                "provider": url,
                "types": registered_types,
            }),
            None,
        );

        Ok(json!({
            "provider": {
                "url": url,
                "name": manifest.name,
                "version": manifest.version,
                "runtime": manifest.runtime,
            },
            "types": manifest.types,
            "hydrated": hydrated_count,
        }))
    }

    pub fn unregister(&self, core: &Core, raw_url: &str) -> bool {
        let url = raw_url.trim().trim_end_matches('/');
        let removed = {
            let mut g = self.inner.lock().unwrap();
            let existed = g.providers.remove(url).is_some();
            g.types.retain(|_, (u, _)| u != url);
            existed
        };
        if removed {
            self.persist(core);
            core.events.emit(
                "block.types_changed",
                None,
                Subject::Core,
                json!({"provider": url, "removed": true}),
                None,
            );
        }
        removed
    }

    /// List all registered block types.
    pub fn types(&self) -> Vec<Value> {
        let g = self.inner.lock().unwrap();
        g.types
            .values()
            .map(|(url, m)| {
                let mut v = serde_json::to_value(m).unwrap_or_else(|_| json!({}));
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("provider_url".into(), json!(url));
                    if let Some(p) = g.providers.get(url) {
                        obj.insert("provider_name".into(), json!(p.manifest.name));
                        obj.insert("runtime".into(), json!(p.manifest.runtime));
                    }
                }
                v
            })
            .collect()
    }

    /// List all open block instances.
    pub fn list(&self) -> Vec<Value> {
        let g = self.inner.lock().unwrap();
        g.instances
            .values()
            .map(|inst| {
                let online = g.types.contains_key(&inst.block_type);
                let mut v = serde_json::to_value(inst).unwrap_or_else(|_| json!({}));
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("status".into(), json!(if online { "online" } else { "offline" }));
                }
                v
            })
            .collect()
    }

    pub fn get(&self, id: &str) -> RpcResult {
        let g = self.inner.lock().unwrap();
        let inst = g
            .instances
            .get(id)
            .ok_or_else(|| RpcError::not_found(format!("no block {id:?}")))?;
        let online = g.types.contains_key(&inst.block_type);
        let mut v = serde_json::to_value(inst).unwrap_or_else(|_| json!({}));
        if let Some(obj) = v.as_object_mut() {
            obj.insert("status".into(), json!(if online { "online" } else { "offline" }));
        }
        Ok(v)
    }

    /// Create a new block instance.
    pub async fn create(
        &self,
        core: &Arc<Core>,
        block_type: &str,
        paradigm: Option<BlockParadigm>,
        title: Option<String>,
        params: Value,
    ) -> RpcResult {
        let (provider_url, manifest, id, bridge_url, bridge_token) = {
            let mut g = self.inner.lock().unwrap();
            let (url, tm) = g
                .types
                .get(block_type)
                .cloned()
                .ok_or_else(|| RpcError::not_found(format!("unknown block type {block_type:?}")).hint("run `rgn block types` to see available block types"))?;
            let id = format!("b{}", g.next_id);
            g.next_id += 1;
            (url, tm, id, g.bridge_url.clone(), g.bridge_token.clone())
        };

        let chosen_paradigm = match paradigm {
            Some(p) => {
                if !manifest.supports(p) {
                    return Err(RpcError::invalid(format!(
                        "block type {block_type:?} does not support paradigm {:?}",
                        p.as_str()
                    )));
                }
                p
            }
            None => manifest
                .resolved_default_paradigm()
                .ok_or_else(|| RpcError::invalid("block type has no paradigms"))?,
        };

        let req = json!({
            "id": id,
            "type": block_type,
            "paradigm": chosen_paradigm,
            "title": title,
            "params": params,
            "state": Value::Null,
            "server_url": bridge_url,
            "server_token": bridge_token,
        });
        let resp = http::post_json(&provider_url, "/instances/create", &req)
            .await
            .map_err(|e| RpcError::unavailable(format!("failed to create block {block_type:?}: {e}")))?;

        let now = crate::store::now_ms();
        let resolved_title = resp
            .get("title")
            .and_then(|v| v.as_str())
            .map(String::from)
            .or(title)
            .unwrap_or_else(|| manifest.title.clone());
        let state = resp.get("state").cloned().unwrap_or_else(|| json!({}));
        let record = BlockInstanceRecord {
            id: id.clone(),
            block_type: block_type.to_string(),
            title: resolved_title,
            paradigm: chosen_paradigm,
            paradigms: manifest.paradigms.clone(),
            state,
            provider_url,
            created_at: now,
            updated_at: now,
        };

        {
            let mut g = self.inner.lock().unwrap();
            g.instances.insert(id.clone(), record.clone());
            g.hydrated.insert(id.clone(), true);
        }
        self.persist(core);

        let val = serde_json::to_value(&record).unwrap_or_else(|_| json!({}));
        core.events
            .emit("block.created", None, Subject::Core, val.clone(), None);
        Ok(val)
    }

    async fn hydrate_instance(&self, core: &Core, inst: &BlockInstanceRecord) -> RpcResult<()> {
        let (bridge_url, bridge_token) = {
            let g = self.inner.lock().unwrap();
            (g.bridge_url.clone(), g.bridge_token.clone())
        };
        let req = json!({
            "id": inst.id,
            "type": inst.block_type,
            "paradigm": inst.paradigm,
            "title": inst.title,
            "params": {},
            "state": inst.state,
            "server_url": bridge_url,
            "server_token": bridge_token,
        });
        let resp = http::post_json(&inst.provider_url, "/instances/create", &req)
            .await
            .map_err(|e| RpcError::unavailable(format!("failed to hydrate block {}: {e}", inst.id)))?;
        {
            let mut g = self.inner.lock().unwrap();
            if let Some(existing) = g.instances.get_mut(&inst.id) {
                if let Some(st) = resp.get("state") {
                    existing.state = st.clone();
                }
                if let Some(t) = resp.get("title").and_then(|v| v.as_str()) {
                    existing.title = t.to_string();
                }
                existing.updated_at = crate::store::now_ms();
            }
            g.hydrated.insert(inst.id.clone(), true);
        }
        self.persist(core);
        Ok(())
    }

    async fn ensure_hydrated(&self, core: &Core, id: &str) -> RpcResult<BlockInstanceRecord> {
        let (inst, hydrated) = {
            let g = self.inner.lock().unwrap();
            let inst = g
                .instances
                .get(id)
                .cloned()
                .ok_or_else(|| RpcError::not_found(format!("no block {id:?}")))?;
            let hydrated = g.hydrated.get(id).copied().unwrap_or(false);
            (inst, hydrated)
        };
        if !hydrated {
            self.hydrate_instance(core, &inst).await?;
        }
        let g = self.inner.lock().unwrap();
        g.instances
            .get(id)
            .cloned()
            .ok_or_else(|| RpcError::not_found(format!("no block {id:?}")))
    }

    /// Request a TUI frame from a block instance.
    pub async fn draw(&self, core: &Core, id: &str, cols: u16, rows: u16, focused: bool) -> RpcResult {
        let inst = self.ensure_hydrated(core, id).await?;
        if !inst.paradigms.contains(&BlockParadigm::Tui) {
            return Err(RpcError::invalid(format!(
                "block {id:?} ({}) does not support TUI paradigm",
                inst.block_type
            )));
        }
        let req = json!({
            "id": inst.id,
            "cols": cols,
            "rows": rows,
            "focused": focused,
        });
        let frame = http::post_json(&inst.provider_url, "/instances/draw", &req)
            .await
            .map_err(|e| RpcError::unavailable(format!("draw failed for block {id}: {e}")))?;
        Ok(frame)
    }

    /// Request a structured GUI view tree from a block instance.
    pub async fn render(&self, core: &Core, id: &str, width: Option<u32>, height: Option<u32>) -> RpcResult {
        let inst = self.ensure_hydrated(core, id).await?;
        if !inst.paradigms.contains(&BlockParadigm::Gui) {
            return Err(RpcError::invalid(format!(
                "block {id:?} ({}) does not support GUI paradigm",
                inst.block_type
            )));
        }
        let req = json!({
            "id": inst.id,
            "width": width,
            "height": height,
        });
        let view = http::post_json(&inst.provider_url, "/instances/render", &req)
            .await
            .map_err(|e| RpcError::unavailable(format!("render failed for block {id}: {e}")))?;
        Ok(view)
    }

    /// Dispatch a keyboard event to a block instance.
    pub async fn key(
        &self,
        core: &Arc<Core>,
        id: &str,
        key: &str,
        modifiers: Vec<String>,
        text: Option<String>,
    ) -> RpcResult {
        let inst = self.ensure_hydrated(core, id).await?;
        let req = json!({
            "id": inst.id,
            "key": key,
            "modifiers": modifiers,
            "text": text,
        });
        let resp = http::post_json(&inst.provider_url, "/instances/key", &req)
            .await
            .map_err(|e| RpcError::unavailable(format!("key dispatch failed for block {id}: {e}")))?;
        self.apply_mutation_response(core, id, &resp, 0).await;
        Ok(resp)
    }

    /// Dispatch text input to a block instance.
    pub async fn input(&self, core: &Arc<Core>, id: &str, text: &str, depth: u8) -> RpcResult {
        let inst = self.ensure_hydrated(core, id).await?;
        let req = json!({
            "id": inst.id,
            "text": text,
        });
        let resp = http::post_json(&inst.provider_url, "/instances/input", &req)
            .await
            .map_err(|e| RpcError::unavailable(format!("input dispatch failed for block {id}: {e}")))?;
        self.apply_mutation_response(core, id, &resp, depth).await;
        Ok(resp)
    }

    /// Dispatch a GUI action to a block instance.
    pub async fn action(&self, core: &Arc<Core>, id: &str, action: &str, payload: Value) -> RpcResult {
        let inst = self.ensure_hydrated(core, id).await?;
        let req = json!({
            "id": inst.id,
            "action": action,
            "payload": payload,
        });
        let resp = http::post_json(&inst.provider_url, "/instances/action", &req)
            .await
            .map_err(|e| RpcError::unavailable(format!("action dispatch failed for block {id}: {e}")))?;
        self.apply_mutation_response(core, id, &resp, 0).await;
        Ok(resp)
    }

    /// Invoke a custom method on a block instance.
    pub async fn call(
        &self,
        core: &Arc<Core>,
        id: &str,
        method: &str,
        params: Value,
        depth: u8,
    ) -> RpcResult {
        let inst = self.ensure_hydrated(core, id).await?;
        let req = json!({
            "id": inst.id,
            "method": method,
            "params": params,
        });
        let resp = http::post_json(&inst.provider_url, "/instances/call", &req)
            .await
            .map_err(|e| RpcError::unavailable(format!("call {method:?} failed for block {id}: {e}")))?;
        self.apply_mutation_response(core, id, &resp, depth).await;
        Ok(resp)
    }

    /// Forward an event to a block instance.
    pub async fn dispatch_event(
        &self,
        core: &Arc<Core>,
        id: &str,
        event: Value,
        depth: u8,
    ) -> RpcResult {
        let inst = self.ensure_hydrated(core, id).await?;
        let req = json!({
            "id": inst.id,
            "event": event,
        });
        let resp = http::post_json(&inst.provider_url, "/instances/event", &req)
            .await
            .map_err(|e| RpcError::unavailable(format!("event dispatch failed for block {id}: {e}")))?;
        self.apply_mutation_response(core, id, &resp, depth).await;
        Ok(resp)
    }

    /// Switch an instance's active paradigm (`tui` <-> `gui`).
    pub fn set_paradigm(&self, core: &Core, id: &str, paradigm: BlockParadigm) -> RpcResult {
        let updated = {
            let mut g = self.inner.lock().unwrap();
            let inst = g
                .instances
                .get_mut(id)
                .ok_or_else(|| RpcError::not_found(format!("no block {id:?}")))?;
            if !inst.paradigms.contains(&paradigm) {
                return Err(RpcError::invalid(format!(
                    "block {id:?} ({}) does not support paradigm {:?}",
                    inst.block_type,
                    paradigm.as_str()
                )));
            }
            inst.paradigm = paradigm;
            inst.updated_at = crate::store::now_ms();
            inst.clone()
        };
        self.persist(core);
        let val = serde_json::to_value(&updated).unwrap_or_else(|_| json!({}));
        core.events
            .emit("block.updated", None, Subject::Core, val.clone(), None);
        Ok(val)
    }

    /// Hot-reload one provider (if `url` is given) or all registered providers,
    /// preserving every instance's persisted `state`.
    pub async fn reload(&self, core: &Arc<Core>, url: Option<&str>) -> RpcResult {
        let targets: Vec<String> = {
            let g = self.inner.lock().unwrap();
            match url {
                Some(u) => {
                    let norm = u.trim().trim_end_matches('/').to_string();
                    if !g.providers.contains_key(&norm) {
                        return Err(RpcError::not_found(format!("no registered block provider {norm:?}")));
                    }
                    vec![norm]
                }
                None => g.providers.keys().cloned().collect(),
            }
        };

        let mut results = Vec::new();
        for prov_url in targets {
            let instances: Vec<BlockInstanceRecord> = {
                let g = self.inner.lock().unwrap();
                g.instances
                    .values()
                    .filter(|i| i.provider_url == prov_url)
                    .cloned()
                    .collect()
            };
            let req = json!({ "instances": instances });
            match http::post_json(&prov_url, "/reload", &req).await {
                Ok(resp) => {
                    // Refresh manifest after reload.
                    let _ = self.register(core, &prov_url).await;
                    results.push(json!({
                        "url": prov_url,
                        "ok": true,
                        "response": resp,
                    }));
                }
                Err(e) => {
                    results.push(json!({
                        "url": prov_url,
                        "ok": false,
                        "error": e.to_string(),
                    }));
                }
            }
        }
        Ok(json!({ "reloaded": results }))
    }

    /// Destroy and remove a block instance.
    pub async fn close(&self, core: &Core, id: &str) -> RpcResult {
        let removed = {
            let mut g = self.inner.lock().unwrap();
            g.hydrated.remove(id);
            g.instances
                .remove(id)
                .ok_or_else(|| RpcError::not_found(format!("no block {id:?}")))?
        };
        self.persist(core);
        // Best-effort notify provider.
        let _ = http::post_json(&removed.provider_url, "/instances/destroy", &json!({"id": id})).await;
        core.events.emit(
            "block.closed",
            None,
            Subject::Core,
            json!({"id": id, "type": removed.block_type}),
            None,
        );
        Ok(json!({"closed": true, "id": id}))
    }

    async fn apply_mutation_response(&self, core: &Arc<Core>, id: &str, resp: &Value, depth: u8) {
        let mut changed = false;
        let updated_val = {
            let mut g = self.inner.lock().unwrap();
            if let Some(inst) = g.instances.get_mut(id) {
                if let Some(st) = resp.get("state")
                    && !st.is_null()
                {
                    inst.state = st.clone();
                    changed = true;
                }
                if let Some(title) = resp.get("title").and_then(|v| v.as_str())
                    && inst.title != title
                {
                    inst.title = title.to_string();
                    changed = true;
                }
                if changed || resp.get("dirty").and_then(|v| v.as_bool()).unwrap_or(false) {
                    inst.updated_at = crate::store::now_ms();
                    Some(serde_json::to_value(&*inst).unwrap_or_else(|_| json!({})))
                } else {
                    None
                }
            } else {
                None
            }
        };

        if changed {
            self.persist(core);
        }
        if let Some(v) = updated_val {
            core.events.emit("block.updated", None, Subject::Core, v, None);
        }

        // Execute any cross-block / terminal commands returned by the handler.
        if depth >= MAX_COMMAND_DEPTH {
            return;
        }
        if let Some(cmds) = resp.get("commands").and_then(|v| v.as_array()) {
            for raw in cmds {
                if let Ok(cmd) = serde_json::from_value::<BlockCommand>(raw.clone()) {
                    self.execute_command(core, id, cmd, depth + 1).await;
                }
            }
        }
    }

    async fn execute_command(&self, core: &Arc<Core>, source_id: &str, cmd: BlockCommand, depth: u8) {
        match cmd {
            BlockCommand::BlockInput { target, text } => {
                let _ = Box::pin(self.input(core, &target, &text, depth)).await;
            }
            BlockCommand::BlockCall {
                target,
                method,
                params,
            } => {
                let _ = Box::pin(self.call(core, &target, &method, params, depth)).await;
            }
            BlockCommand::TerminalSend {
                terminal,
                text,
                enter,
            } => {
                let _ = self.send_to_terminal(core, &terminal, &text, enter).await;
            }
            BlockCommand::BlockEmit { event, data } => {
                let targets = self.matching_instances(&event);
                let payload = json!({
                    "type": event,
                    "block": source_id,
                    "data": data,
                });
                for target_id in targets {
                    if target_id == source_id {
                        continue;
                    }
                    let _ = Box::pin(self.dispatch_event(core, &target_id, payload.clone(), depth)).await;
                }
            }
        }
    }

    pub async fn send_to_terminal(
        &self,
        core: &Core,
        terminal: &str,
        text: &str,
        enter: bool,
    ) -> RpcResult<()> {
        let term = core.find(terminal)?;
        let mut bytes = text.as_bytes().to_vec();
        if enter && !bytes.ends_with(b"\r") && !bytes.ends_with(b"\n") {
            bytes.push(b'\r');
        }
        let st = term.lock();
        if !st.rec.live() {
            return Err(RpcError::new("finished", format!("{} has finished", term.addr)));
        }
        if !Term::write_pty(&st, term.num, &bytes) {
            return Err(RpcError::unavailable(format!("failed to write to {}", term.addr)));
        }
        Ok(())
    }
}
