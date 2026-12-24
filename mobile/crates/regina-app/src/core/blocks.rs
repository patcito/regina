//! Custom Blocks state & RPC orchestration inside [`AppCore`].
//!
//! Bridges `crate::blocks::BlocksWorkspace` (TUI + GUI models & Demo Mode)
//! to `regina-core`'s `block.*` JSON-RPC methods over `Backend::rpc`.

use super::AppCore;
use crate::blocks::{
    BlockPane, BlockParadigm, BlockTypeItem, BlocksWorkspace,
    TuiFrameView, TuiLineView, TuiPromptView, TuiSpanView,
};
use crate::model::HostId;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// What an in-flight `block.*` RPC is waiting for.
#[derive(Clone, Debug)]
pub enum BlockCall {
    Types,
    List,
    Create,
    Draw { id: String },
    Render { id: String },
    Mutate { id: String },
    Paradigm { id: String },
    Close { id: String },
    Reload,
}

#[derive(Clone, Debug)]
pub struct HostBlocks {
    pub workspace: BlocksWorkspace,
    pub loading: bool,
    pub error: String,
    pub last_poll: f64,
}

impl Default for HostBlocks {
    fn default() -> Self {
        Self {
            workspace: BlocksWorkspace::default(),
            loading: false,
            error: String::new(),
            last_poll: 0.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BlocksBook {
    pub demo: BlocksWorkspace,
    pub hosts: BTreeMap<HostId, HostBlocks>,
    pub calls: BTreeMap<(HostId, u64), BlockCall>,
}

impl Default for BlocksBook {
    fn default() -> Self {
        Self {
            demo: BlocksWorkspace::demo(),
            hosts: BTreeMap::new(),
            calls: BTreeMap::new(),
        }
    }
}

/// Snapshot returned to UI layers (`mobile/regina/data/src/blocks.rs`).
#[derive(Clone, Debug)]
pub struct BlocksSnapshot {
    pub host_id: String,
    pub host_name: String,
    pub supported: bool,
    pub loading: bool,
    pub error: String,
    pub workspace: BlocksWorkspace,
}

impl AppCore {
    /// Whether `host`'s core is connected and advertises the `blocks` feature.
    pub fn blocks_offered(&self, host: &str) -> bool {
        self.backend().state(host).is_connected()
            && self
                .backend()
                .server_info(host)
                .is_some_and(|s| s.features.iter().any(|f| f == "blocks"))
    }

    /// Human-readable label for the computer `host_id` names.
    pub fn block_host_label(&self, host_id: &str) -> String {
        if let Some(h) = self.hosts.iter().find(|h| h.id == host_id) {
            if !h.name.trim().is_empty() {
                return h.name.clone();
            }
            if !h.local_socket.is_empty() {
                return "This computer".into();
            }
        }
        host_id.to_string()
    }

    /// Resolve the host id to use for blocks (explicit host, else first connected host, else first host).
    fn resolve_block_host(&self, host_id: &str) -> Option<HostId> {
        if !host_id.is_empty() {
            return Some(host_id.to_string());
        }
        self.hosts
            .iter()
            .find(|h| self.backend().state(&h.id).is_connected())
            .or_else(|| self.hosts.first())
            .map(|h| h.id.clone())
    }

    fn has_inflight_block_call(&self, host: &str, pred: impl Fn(&BlockCall) -> bool) -> bool {
        self.blocks
            .calls
            .iter()
            .any(|((h, _), c)| h == host && pred(c))
    }

    fn send_block_rpc(&mut self, host: &HostId, method: &str, params: Value, tag: BlockCall) -> Result<(), String> {
        let host_name = self.block_host_label(host);
        if !self.backend().state(host).is_connected() {
            return Err(format!("{host_name} is not connected."));
        }
        if !self.blocks_offered(host) {
            return Err(format!("{host_name} does not support custom blocks (update regina-core with `rgn update`)."));
        }
        let token = self
            .backend_mut()
            .rpc(host, method, params.to_string())
            .map_err(|e| format!("{host_name}: {e}"))?;
        self.blocks.calls.insert((host.clone(), token), tag);
        Ok(())
    }

    /// Return the current custom blocks workspace for `host_id` (or Demo Mode).
    /// On live hosts, triggers periodic `block.types` / `block.list` and active
    /// `block.draw` / `block.render` RPCs without blocking the UI thread or
    /// piling up duplicate in-flight requests.
    pub fn blocks_snapshot(&mut self, host_id: &str, active_id: &str) -> BlocksSnapshot {
        if self.demo {
            if !active_id.is_empty() && self.blocks.demo.panes.iter().any(|p| p.id == active_id) {
                self.blocks.demo.active_id = Some(active_id.to_string());
            }
            return BlocksSnapshot {
                host_id: "demo".into(),
                host_name: "Demo".into(),
                supported: true,
                loading: false,
                error: String::new(),
                workspace: self.blocks.demo.clone(),
            };
        }

        let Some(host) = self.resolve_block_host(host_id) else {
            return BlocksSnapshot {
                host_id: String::new(),
                host_name: String::new(),
                supported: false,
                loading: false,
                error: "No host connected.".into(),
                workspace: BlocksWorkspace::default(),
            };
        };

        let host_name = self.block_host_label(&host);

        // Never queue RPCs against an offline host or a core that lacks `blocks`.
        if !self.backend().state(&host).is_connected() {
            return BlocksSnapshot {
                host_id: host,
                host_name: host_name.clone(),
                supported: true,
                loading: false,
                error: format!("{host_name} is not connected."),
                workspace: BlocksWorkspace::default(),
            };
        }
        if !self.blocks_offered(&host) {
            return BlocksSnapshot {
                host_id: host,
                host_name,
                supported: false,
                loading: false,
                error: String::new(),
                workspace: BlocksWorkspace::default(),
            };
        }

        let now = self.now;
        let should_poll = {
            let entry = self.blocks.hosts.entry(host.clone()).or_default();
            if !active_id.is_empty() && entry.workspace.panes.iter().any(|p| p.id == active_id) {
                entry.workspace.active_id = Some(active_id.to_string());
            }
            now - entry.last_poll >= 2500.0
        };

        if should_poll {
            if let Some(entry) = self.blocks.hosts.get_mut(&host) {
                entry.last_poll = now;
                entry.loading = true;
            }
            if !self.has_inflight_block_call(&host, |c| matches!(c, BlockCall::Types)) {
                let _ = self.send_block_rpc(&host, "block.types", json!({}), BlockCall::Types);
            }
            if !self.has_inflight_block_call(&host, |c| matches!(c, BlockCall::List)) {
                let _ = self.send_block_rpc(&host, "block.list", json!({}), BlockCall::List);
            }
            self.refresh_active_block(&host);
        }

        let entry = self.blocks.hosts.entry(host.clone()).or_default();
        BlocksSnapshot {
            host_id: host,
            host_name,
            supported: true,
            loading: entry.loading,
            error: entry.error.clone(),
            workspace: entry.workspace.clone(),
        }
    }

    fn refresh_active_block(&mut self, host: &HostId) {
        let active = self
            .blocks
            .hosts
            .get(host)
            .and_then(|e| e.workspace.active())
            .map(|p| (p.id.clone(), p.paradigm));
        if let Some((id, paradigm)) = active {
            match paradigm {
                BlockParadigm::Tui => {
                    if !self.has_inflight_block_call(host, |c| matches!(c, BlockCall::Draw { id: cid } if cid == &id)) {
                        let _ = self.send_block_rpc(
                            host,
                            "block.draw",
                            json!({ "id": id, "cols": 88, "rows": 26, "focused": true }),
                            BlockCall::Draw { id },
                        );
                    }
                }
                BlockParadigm::Gui => {
                    if !self.has_inflight_block_call(host, |c| matches!(c, BlockCall::Render { id: cid } if cid == &id)) {
                        let _ = self.send_block_rpc(
                            host,
                            "block.render",
                            json!({ "id": id, "width": 1200, "height": 800 }),
                            BlockCall::Render { id },
                        );
                    }
                }
            }
        }
    }

    pub fn block_new(&mut self, host_id: &str, block_type: &str, paradigm: Option<BlockParadigm>) -> Result<String, String> {
        if self.demo {
            return self
                .blocks
                .demo
                .open_demo(block_type, paradigm)
                .ok_or_else(|| format!("unknown block type {block_type}"));
        }
        let host = self
            .resolve_block_host(host_id)
            .ok_or_else(|| "no host connected".to_string())?;
        let mut params = json!({ "type": block_type });
        if let Some(p) = paradigm {
            params["paradigm"] = json!(p.as_str());
        }
        self.send_block_rpc(&host, "block.new", params, BlockCall::Create)?;
        Ok(String::new())
    }

    pub fn block_select(&mut self, host_id: &str, id: &str) {
        if self.demo {
            if self.blocks.demo.panes.iter().any(|p| p.id == id) {
                self.blocks.demo.active_id = Some(id.to_string());
            }
            return;
        }
        if let Some(host) = self.resolve_block_host(host_id) {
            if let Some(entry) = self.blocks.hosts.get_mut(&host) {
                entry.workspace.active_id = Some(id.to_string());
            }
            self.refresh_active_block(&host);
        }
    }

    pub fn block_close(&mut self, host_id: &str, id: &str) -> Result<(), String> {
        if self.demo {
            self.blocks.demo.close_pane(id);
            return Ok(());
        }
        let host = self
            .resolve_block_host(host_id)
            .ok_or_else(|| "no host connected".to_string())?;
        self.send_block_rpc(&host, "block.close", json!({ "id": id }), BlockCall::Close { id: id.to_string() })
    }

    pub fn block_toggle_paradigm(&mut self, host_id: &str, id: &str) -> Result<(), String> {
        if self.demo {
            self.blocks.demo.toggle_paradigm(id)?;
            return Ok(());
        }
        let host = self
            .resolve_block_host(host_id)
            .ok_or_else(|| "no host connected".to_string())?;
        let next = self
            .blocks
            .hosts
            .get(&host)
            .and_then(|e| e.workspace.panes.iter().find(|p| p.id == id))
            .map(|p| p.paradigm.toggle())
            .ok_or_else(|| format!("block {id} not found"))?;
        self.send_block_rpc(
            &host,
            "block.paradigm",
            json!({ "id": id, "paradigm": next.as_str() }),
            BlockCall::Paradigm { id: id.to_string() },
        )
    }

    pub fn block_key(&mut self, host_id: &str, id: &str, key: &str, text: Option<&str>) -> Result<(), String> {
        if self.demo {
            demo_handle_key(&mut self.blocks.demo, id, key);
            return Ok(());
        }
        let host = self
            .resolve_block_host(host_id)
            .ok_or_else(|| "no host connected".to_string())?;
        self.send_block_rpc(
            &host,
            "block.key",
            json!({ "id": id, "key": key, "modifiers": [], "text": text }),
            BlockCall::Mutate { id: id.to_string() },
        )
    }

    pub fn block_input(&mut self, host_id: &str, id: &str, text: &str) -> Result<(), String> {
        if self.demo {
            demo_handle_key(&mut self.blocks.demo, id, text);
            return Ok(());
        }
        let host = self
            .resolve_block_host(host_id)
            .ok_or_else(|| "no host connected".to_string())?;
        self.send_block_rpc(
            &host,
            "block.input",
            json!({ "id": id, "text": text }),
            BlockCall::Mutate { id: id.to_string() },
        )
    }

    pub fn block_action(&mut self, host_id: &str, id: &str, action: &str, payload: Value) -> Result<(), String> {
        if self.demo {
            demo_handle_action(&mut self.blocks.demo, id, action, &payload);
            return Ok(());
        }
        let host = self
            .resolve_block_host(host_id)
            .ok_or_else(|| "no host connected".to_string())?;
        self.send_block_rpc(
            &host,
            "block.action",
            json!({ "id": id, "action": action, "payload": payload }),
            BlockCall::Mutate { id: id.to_string() },
        )
    }

    pub fn block_reload(&mut self, host_id: &str) -> Result<(), String> {
        if self.demo {
            return Ok(());
        }
        let host = self
            .resolve_block_host(host_id)
            .ok_or_else(|| "no host connected".to_string())?;
        self.send_block_rpc(&host, "block.reload", json!({}), BlockCall::Reload)
    }

    /// Handle `BackendEvent::Rpc` answers for in-flight `block.*` calls.
    pub(super) fn blocks_answer(&mut self, host: &HostId, token: u64, result: &Result<String, String>) -> bool {
        let Some(call) = self.blocks.calls.remove(&(host.clone(), token)) else {
            return false;
        };
        let body = match result {
            Ok(raw) => serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!({})),
            Err(err) => {
                let host_name = self.block_host_label(host);
                let entry = self.blocks.hosts.entry(host.clone()).or_default();
                entry.loading = false;
                entry.error = format!("{host_name}: {err}");
                return true;
            }
        };

        let mut need_refresh = false;
        let mut need_list = false;
        {
            let entry = self.blocks.hosts.entry(host.clone()).or_default();
            entry.loading = false;
            entry.error.clear();

            match call {
                BlockCall::Types => {
                    entry.workspace.types = parse_types(&body);
                }
                BlockCall::List => {
                    let prev_panes = std::mem::take(&mut entry.workspace.panes);
                    let mut next_panes = parse_instances(&body);
                    for p in &mut next_panes {
                        if let Some(old) = prev_panes.iter().find(|o| o.id == p.id) {
                            p.tui_frame = old.tui_frame.clone();
                            p.gui_view = old.gui_view.clone();
                        }
                    }
                    entry.workspace.panes = next_panes;
                    if entry.workspace.active_id.is_none()
                        || !entry
                            .workspace
                            .panes
                            .iter()
                            .any(|p| Some(&p.id) == entry.workspace.active_id.as_ref())
                    {
                        entry.workspace.active_id = entry.workspace.panes.first().map(|p| p.id.clone());
                    }
                    need_refresh = entry.workspace.active_id.is_some();
                }
                BlockCall::Create => {
                    if let Some(inst) = parse_instance(&body) {
                        let id = inst.id.clone();
                        entry.workspace.panes.retain(|p| p.id != id);
                        entry.workspace.panes.push(inst);
                        entry.workspace.active_id = Some(id);
                        need_refresh = true;
                    }
                }
                BlockCall::Draw { id } => {
                    if let Some(p) = entry.workspace.panes.iter_mut().find(|p| p.id == id) {
                        p.tui_frame = Some(parse_tui_frame(&body));
                    }
                }
                BlockCall::Render { id } => {
                    if let Some(p) = entry.workspace.panes.iter_mut().find(|p| p.id == id) {
                        p.gui_view = Some(BlocksWorkspace::parse_gui_view(&body));
                    }
                }
                BlockCall::Mutate { id } => {
                    if let Some(p) = entry.workspace.panes.iter_mut().find(|p| p.id == id) {
                        if let Some(t) = body.get("title").and_then(|v| v.as_str()) {
                            p.title = t.to_string();
                        }
                        if let Some(st) = body.get("state") {
                            if !st.is_null() {
                                p.state = st.clone();
                            }
                        }
                    }
                    need_refresh = true;
                }
                BlockCall::Paradigm { id } => {
                    if let Some(p) = entry.workspace.panes.iter_mut().find(|p| p.id == id) {
                        if let Some(raw_p) = body.get("paradigm").and_then(|v| v.as_str()) {
                            p.paradigm = if raw_p == "gui" { BlockParadigm::Gui } else { BlockParadigm::Tui };
                        }
                    }
                    need_refresh = true;
                }
                BlockCall::Close { id } => {
                    entry.workspace.close_pane(&id);
                    need_refresh = entry.workspace.active_id.is_some();
                }
                BlockCall::Reload => {
                    need_list = true;
                    need_refresh = true;
                }
            }
        }

        if need_list {
            let _ = self.send_block_rpc(host, "block.types", json!({}), BlockCall::Types);
            let _ = self.send_block_rpc(host, "block.list", json!({}), BlockCall::List);
        }
        if need_refresh {
            self.refresh_active_block(host);
        }
        true
    }
}

fn parse_paradigms(v: Option<&Value>) -> Vec<BlockParadigm> {
    v.and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| match s.as_str()? {
                    "tui" => Some(BlockParadigm::Tui),
                    "gui" => Some(BlockParadigm::Gui),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_types(body: &Value) -> Vec<BlockTypeItem> {
    body.get("types")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|t| BlockTypeItem {
                    block_type: t.get("type").and_then(|v| v.as_str()).unwrap_or("").into(),
                    title: t.get("title").and_then(|v| v.as_str()).unwrap_or("").into(),
                    description: t.get("description").and_then(|v| v.as_str()).unwrap_or("").into(),
                    icon: t.get("icon").and_then(|v| v.as_str()).unwrap_or("folder").into(),
                    runtime: t.get("runtime").and_then(|v| v.as_str()).unwrap_or("").into(),
                    paradigms: parse_paradigms(t.get("paradigms")),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_instance(v: &Value) -> Option<BlockPane> {
    let id = v.get("id")?.as_str()?.to_string();
    let block_type = v.get("type").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let title = v.get("title").and_then(|x| x.as_str()).unwrap_or(&block_type).to_string();
    let paradigm = match v.get("paradigm").and_then(|x| x.as_str()) {
        Some("gui") => BlockParadigm::Gui,
        _ => BlockParadigm::Tui,
    };
    let paradigms = parse_paradigms(v.get("paradigms"));
    let online = v.get("status").and_then(|x| x.as_str()).unwrap_or("online") == "online";
    Some(BlockPane {
        id,
        block_type,
        title,
        paradigm,
        paradigms,
        online,
        state: v.get("state").cloned().unwrap_or_else(|| json!({})),
        tui_frame: None,
        gui_view: None,
    })
}

fn parse_instances(body: &Value) -> Vec<BlockPane> {
    body.get("blocks")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(parse_instance).collect())
        .unwrap_or_default()
}

fn parse_tui_frame(v: &Value) -> TuiFrameView {
    let cols = v.get("cols").and_then(|x| x.as_u64()).unwrap_or(80) as u16;
    let rows = v.get("rows").and_then(|x| x.as_u64()).unwrap_or(24) as u16;
    let lines = v
        .get("lines")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .map(|l| {
                    let spans = l
                        .get("spans")
                        .and_then(|s| s.as_array())
                        .map(|sp| {
                            sp.iter()
                                .map(|item| TuiSpanView {
                                    text: item.get("text").and_then(|t| t.as_str()).unwrap_or("").into(),
                                    fg: item.get("fg").and_then(|t| t.as_str()).map(String::from),
                                    bg: item.get("bg").and_then(|t| t.as_str()).map(String::from),
                                    bold: item.get("bold").and_then(|b| b.as_bool()).unwrap_or(false),
                                    dim: item.get("dim").and_then(|b| b.as_bool()).unwrap_or(false),
                                    inverse: item.get("inverse").and_then(|b| b.as_bool()).unwrap_or(false),
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    if spans.is_empty() {
                        TuiLineView {
                            spans: vec![TuiSpanView {
                                text: l.get("text").and_then(|t| t.as_str()).unwrap_or("").into(),
                                fg: None,
                                bg: None,
                                bold: false,
                                dim: false,
                                inverse: false,
                            }],
                        }
                    } else {
                        TuiLineView { spans }
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let prompt = v.get("prompt").and_then(|p| {
        Some(TuiPromptView {
            label: p.get("label")?.as_str()?.to_string(),
            value: p.get("value").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            placeholder: p.get("placeholder").and_then(|x| x.as_str()).map(String::from),
        })
    });
    let status_bar = v.get("status_bar").and_then(|x| x.as_str()).map(String::from);
    TuiFrameView {
        cols,
        rows,
        lines,
        prompt,
        status_bar,
    }
}

fn demo_handle_key(ws: &mut BlocksWorkspace, id: &str, key: &str) {
    let Some(pane) = ws.panes.iter_mut().find(|p| p.id == id) else {
        return;
    };
    let mut sel = pane.state.get("selected").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    match key {
        "j" | "ArrowDown" => sel = (sel + 1).min(3),
        "k" | "ArrowUp" => sel = sel.saturating_sub(1),
        _ => {}
    }
    pane.state["selected"] = json!(sel);
    if let Some(frame) = pane.tui_frame.as_mut() {
        for (idx, line) in frame.lines.iter_mut().enumerate().skip(1) {
            let is_sel = idx - 1 == sel;
            if let Some(sp) = line.spans.first_mut() {
                sp.bold = is_sel;
                sp.inverse = is_sel;
            }
        }
    }
}

fn demo_handle_action(ws: &mut BlocksWorkspace, id: &str, action: &str, payload: &Value) {
    let Some(pane) = ws.panes.iter_mut().find(|p| p.id == id) else {
        return;
    };
    if let Some(gui) = pane.gui_view.as_mut() {
        match action {
            "select" => {
                if let Some(target) = payload.get("id").and_then(|v| v.as_str()) {
                    for r in &mut gui.rows {
                        r.selected = r.id == target;
                    }
                    if let Some(preview) = gui.preview.as_mut() {
                        preview.path = target.to_string();
                        preview.title = target.rsplit('/').next().unwrap_or(target).to_string();
                    }
                }
            }
            "search" => {
                gui.search_value = payload.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string();
            }
            "refresh" => {
                gui.status = format!("{} items · Refreshed", gui.rows.len());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockBackend;

    #[test]
    fn app_core_demo_blocks_lifecycle_and_paradigm_toggle() {
        let mut core = AppCore::new(Box::new(MockBackend::new()));
        core.set_demo(true);

        let snap = core.blocks_snapshot("", "");
        assert!(snap.supported);
        assert_eq!(snap.host_name, "Demo");
        assert_eq!(snap.workspace.types.len(), 4);
        let active_id = snap.workspace.active().unwrap().id.clone();
        assert_eq!(snap.workspace.active().unwrap().paradigm, BlockParadigm::Gui);

        // Toggle GUI -> TUI -> GUI
        core.block_toggle_paradigm("", &active_id).unwrap();
        let snap2 = core.blocks_snapshot("", &active_id);
        assert_eq!(snap2.workspace.active().unwrap().paradigm, BlockParadigm::Tui);

        // Dispatch key in TUI mode
        core.block_key("", &active_id, "j", None).unwrap();
        let snap3 = core.blocks_snapshot("", &active_id);
        assert_eq!(snap3.workspace.active().unwrap().state["selected"], json!(1));

        // Open a second block (Lua TUI) and close it
        let new_id = core.block_new("", "file-explorer-tui-lua", Some(BlockParadigm::Tui)).unwrap();
        assert!(!new_id.is_empty());
        core.block_close("", &new_id).unwrap();
    }

    #[test]
    fn blocks_snapshot_names_queried_host_and_skips_offline_or_unsupported_hosts() {
        use crate::backend::{Attached, Backend, BackendError, BackendEvent, Diagnostics, ServerInfo};
        use crate::model::{ConnectionState, HostConfig, Workspace};
        use crate::screen::Screen;
        use std::sync::{Arc, Mutex};

        struct StubBackend {
            states: BTreeMap<String, ConnectionState>,
            infos: BTreeMap<String, ServerInfo>,
            rpcs: Arc<Mutex<Vec<(String, String)>>>,
            next_tok: u64,
        }

        impl Backend for StubBackend {
            fn connect(&mut self, _: &HostConfig, _: f64) {}
            fn disconnect(&mut self, _: &str) {}
            fn forget(&mut self, _: &str) {}
            fn state(&self, host: &str) -> ConnectionState {
                self.states.get(host).cloned().unwrap_or(ConnectionState::Disconnected)
            }
            fn workspaces(&self, _: &str) -> Vec<Workspace> { vec![] }
            fn server_info(&self, host: &str) -> Option<ServerInfo> {
                self.infos.get(host).cloned()
            }
            fn diagnostics(&self, _: &str) -> Diagnostics { Diagnostics::default() }
            fn attach(&mut self, _: &crate::model::TerminalKey, _: u16, _: u16) -> Result<Attached, BackendError> {
                Err(BackendError::Unsupported("stub".into()))
            }
            fn detach(&mut self, _: &crate::model::TerminalKey) {}
            fn send_input(&mut self, _: &crate::model::TerminalKey, _: &[u8], _: f64) -> Result<u64, BackendError> {
                Ok(0)
            }
            fn resize(&mut self, _: &crate::model::TerminalKey, _: u16, _: u16) -> Result<(), BackendError> {
                Ok(())
            }
            fn create_terminal(&mut self, _: &str, _: &str, _: f64) -> Result<(), BackendError> {
                Err(BackendError::Unsupported("stub".into()))
            }
            fn close_terminal(&mut self, _: &crate::model::TerminalKey) -> Result<(), BackendError> {
                Err(BackendError::Unsupported("stub".into()))
            }
            fn rename_terminal(&mut self, _: &crate::model::TerminalKey, _: &str) -> Result<(), BackendError> {
                Err(BackendError::Unsupported("stub".into()))
            }
            fn screen(&self, _: &crate::model::TerminalKey) -> Option<Screen> { None }
            fn poll(&mut self, _: f64) -> Vec<BackendEvent> { vec![] }
            fn kind(&self) -> &'static str { "stub" }
            fn rpc(&mut self, host: &str, method: &str, _: String) -> Result<u64, BackendError> {
                self.next_tok += 1;
                self.rpcs.lock().unwrap().push((host.to_string(), method.to_string()));
                Ok(self.next_tok)
            }
        }

        let make_host = |id: &str, name: &str, local_socket: &str| HostConfig {
            id: id.into(),
            name: name.into(),
            address: String::new(),
            port: 0,
            cert_sha256: String::new(),
            token: String::new(),
            tcp_address: String::new(),
            quic_candidates: vec![],
            tcp_candidates: vec![],
            last_good: None,
            core_id: String::new(),
            local_socket: local_socket.into(),
            ssh_target: String::new(),
            ssh_via: false,
            ssh_session: String::new(),
        };

        let rpcs = Arc::new(Mutex::new(Vec::new()));
        let mut states = BTreeMap::new();
        states.insert("h-offline".into(), ConnectionState::Disconnected);
        states.insert("h-old".into(), ConnectionState::Connected { transport: crate::model::Transport::Quic });
        states.insert("h-local".into(), ConnectionState::Connected { transport: crate::model::Transport::Local });

        let mut infos = BTreeMap::new();
        infos.insert("h-old".into(), ServerInfo { features: vec!["framed".into()], ..Default::default() });
        infos.insert("h-local".into(), ServerInfo { features: vec!["framed".into(), "blocks".into()], ..Default::default() });

        let backend = StubBackend { states, infos, rpcs: rpcs.clone(), next_tok: 0 };
        let mut core = AppCore::new(Box::new(backend));
        core.hosts.push(make_host("h-offline", "Remote Box", ""));
        core.hosts.push(make_host("h-old", "Old Server", ""));
        core.hosts.push(make_host("h-local", "", "/tmp/regina.sock"));

        // 1. Offline host: no RPC sent, clear host-named error.
        let s_off = core.blocks_snapshot("h-offline", "");
        assert_eq!(s_off.host_name, "Remote Box");
        assert!(s_off.error.contains("Remote Box"));
        assert!(rpcs.lock().unwrap().is_empty());

        // 2. Connected host without `blocks` feature: no RPC sent, supported=false.
        let s_old = core.blocks_snapshot("h-old", "");
        assert_eq!(s_old.host_name, "Old Server");
        assert!(!s_old.supported);
        assert!(rpcs.lock().unwrap().is_empty());

        // 3. Connected local host with `blocks` feature: unnamed local host displays "This computer",
        //    polls once, and deduplicates in-flight calls across ticks.
        core.now = 5000.0;
        let s_loc = core.blocks_snapshot("h-local", "");
        assert_eq!(s_loc.host_name, "This computer");
        assert!(s_loc.supported);
        assert_eq!(rpcs.lock().unwrap().len(), 2); // block.types + block.list

        // Polling again 3s later while calls are still in flight does NOT queue duplicates.
        core.now = 8000.0;
        let _ = core.blocks_snapshot("h-local", "");
        assert_eq!(rpcs.lock().unwrap().len(), 2);

        // Error answers include the queried computer's name.
        assert!(core.blocks_answer(&"h-local".to_string(), 1, &Err("no reply from the core in time".into())));
        let s_err = core.blocks_snapshot("h-local", "");
        assert_eq!(s_err.error, "This computer: no reply from the core in time");
    }
}
