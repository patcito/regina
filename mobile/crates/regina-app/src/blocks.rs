//! Custom Blocks UI state & dual-paradigm (TUI + GUI) controller for `regina-app`.
//!
//! Renders custom blocks alongside terminal panes in Regina:
//! - **TUI paradigm**: renders `TuiFrame` (styled spans, cursor, inline prompt, status bar)
//!   with zero PTY/shell overhead.
//! - **GUI paradigm**: renders `GuiView` (toolbar, breadcrumbs, search input, split pane,
//!   sortable file table, live code preview, badges, buttons, modal).
//! - **Paradigm toggle**: switches any dual-paradigm block between `"tui"` and `"gui"` in place.
//! - **Block Picker**: lets users open new blocks from the UI alongside terminals.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlockParadigm {
    Tui,
    Gui,
}

impl BlockParadigm {
    pub fn as_str(self) -> &'static str {
        match self {
            BlockParadigm::Tui => "tui",
            BlockParadigm::Gui => "gui",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            BlockParadigm::Tui => BlockParadigm::Gui,
            BlockParadigm::Gui => BlockParadigm::Tui,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockTypeItem {
    pub block_type: String,
    pub title: String,
    pub description: String,
    pub icon: String,
    pub runtime: String,
    pub paradigms: Vec<BlockParadigm>,
}

impl BlockTypeItem {
    pub fn supports(&self, p: BlockParadigm) -> bool {
        self.paradigms.contains(&p)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockPane {
    pub id: String,
    pub block_type: String,
    pub title: String,
    pub paradigm: BlockParadigm,
    pub paradigms: Vec<BlockParadigm>,
    pub online: bool,
    pub state: Value,
    pub tui_frame: Option<TuiFrameView>,
    pub gui_view: Option<GuiViewModel>,
}

impl BlockPane {
    pub fn can_toggle_paradigm(&self) -> bool {
        self.paradigms.contains(&BlockParadigm::Tui)
            && self.paradigms.contains(&BlockParadigm::Gui)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiSpanView {
    pub text: String,
    pub fg: Option<String>,
    pub bg: Option<String>,
    pub bold: bool,
    pub dim: bool,
    pub inverse: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiLineView {
    pub spans: Vec<TuiSpanView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiPromptView {
    pub label: String,
    pub value: String,
    pub placeholder: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TuiFrameView {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<TuiLineView>,
    pub prompt: Option<TuiPromptView>,
    pub status_bar: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiActionItem {
    pub id: String,
    pub label: String,
    pub action: String,
    pub variant: String,
    pub disabled: bool,
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiBreadcrumbItem {
    pub label: String,
    pub path: String,
    pub action: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiColumnItem {
    pub key: String,
    pub label: String,
    pub sortable: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiRowItem {
    pub id: String,
    pub icon: String,
    pub cells: BTreeMap<String, String>,
    pub selected: bool,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiPreviewModel {
    pub title: String,
    pub path: String,
    pub language: String,
    pub content: String,
    pub truncated: bool,
    pub empty_message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiViewModel {
    pub title: String,
    pub subtitle: String,
    pub toolbar: Vec<GuiActionItem>,
    pub breadcrumbs: Vec<GuiBreadcrumbItem>,
    pub search_value: String,
    pub search_placeholder: String,
    pub columns: Vec<GuiColumnItem>,
    pub rows: Vec<GuiRowItem>,
    pub sort_by: Option<String>,
    pub sort_dir: Option<String>,
    pub preview: Option<GuiPreviewModel>,
    pub status: String,
    /// Original raw GUI tree JSON for renderers that walk arbitrary `GuiNode` trees.
    pub raw_tree: Value,
}

/// Manages custom blocks in `regina-app` (both live cores and Demo Mode).
#[derive(Clone, Debug, Default)]
pub struct BlocksWorkspace {
    pub types: Vec<BlockTypeItem>,
    pub panes: Vec<BlockPane>,
    pub active_id: Option<String>,
    pub picker_open: bool,
    next_demo_id: u64,
}

impl BlocksWorkspace {
    /// Pre-populated Demo Mode workspace featuring both the TUI File Explorer
    /// and the dual-paradigm GUI File Explorer (plus Agents Board in Lua).
    pub fn demo() -> Self {
        let mut ws = Self {
            types: vec![
                BlockTypeItem {
                    block_type: "file-explorer-gui".into(),
                    title: "File Explorer (GUI)".into(),
                    description: "Interactive graphical file explorer with breadcrumbs, sortable table, live preview, and TUI toggle".into(),
                    icon: "folder".into(),
                    runtime: "bun-ts".into(),
                    paradigms: vec![BlockParadigm::Gui, BlockParadigm::Tui],
                },
                BlockTypeItem {
                    block_type: "file-explorer-tui".into(),
                    title: "File Explorer (TUI)".into(),
                    description: "Terminal file explorer with keyboard navigation, filter, and preview".into(),
                    icon: "folder".into(),
                    runtime: "bun-ts".into(),
                    paradigms: vec![BlockParadigm::Tui],
                },
                BlockTypeItem {
                    block_type: "file-explorer-tui-lua".into(),
                    title: "File Explorer (Lua TUI)".into(),
                    description: "Terminal file explorer implemented in Lua".into(),
                    icon: "folder".into(),
                    runtime: "luajit".into(),
                    paradigms: vec![BlockParadigm::Tui],
                },
                BlockTypeItem {
                    block_type: "agents-board".into(),
                    title: "Agents Board (Lua)".into(),
                    description: "Live coding agents status board in Lua".into(),
                    icon: "status-running".into(),
                    runtime: "luajit".into(),
                    paradigms: vec![BlockParadigm::Tui, BlockParadigm::Gui],
                },
            ],
            panes: Vec::new(),
            active_id: None,
            picker_open: false,
            next_demo_id: 1,
        };
        let id = ws.open_demo("file-explorer-gui", Some(BlockParadigm::Gui));
        ws.active_id = id;
        ws
    }

    /// Open a new Demo Mode block pane from the block picker.
    pub fn open_demo(&mut self, block_type: &str, paradigm: Option<BlockParadigm>) -> Option<String> {
        let ty = self.types.iter().find(|t| t.block_type == block_type)?.clone();
        let chosen = paradigm
            .filter(|p| ty.supports(*p))
            .or_else(|| ty.paradigms.first().copied())?;
        let id = format!("b{}", self.next_demo_id);
        self.next_demo_id += 1;
        let pane = BlockPane {
            id: id.clone(),
            block_type: ty.block_type.clone(),
            title: ty.title.clone(),
            paradigm: chosen,
            paradigms: ty.paradigms.clone(),
            online: true,
            state: json!({ "cwd": "/workspace/regina", "selected": 0 }),
            tui_frame: ty.supports(BlockParadigm::Tui).then(|| demo_tui_frame("/workspace/regina", 0)),
            gui_view: ty.supports(BlockParadigm::Gui).then(|| demo_gui_view("/workspace/regina", Some("README.md"))),
        };
        self.panes.push(pane);
        self.active_id = Some(id.clone());
        self.picker_open = false;
        Some(id)
    }

    /// Toggle an open block pane between TUI and GUI if it advertises both paradigms.
    pub fn toggle_paradigm(&mut self, id: &str) -> Result<BlockParadigm, String> {
        let pane = self
            .panes
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("block {id} not found"))?;
        if !pane.can_toggle_paradigm() {
            return Err(format!("block {} only supports {:?}", pane.block_type, pane.paradigms));
        }
        pane.paradigm = pane.paradigm.toggle();
        Ok(pane.paradigm)
    }

    pub fn close_pane(&mut self, id: &str) -> bool {
        let before = self.panes.len();
        self.panes.retain(|p| p.id != id);
        if self.active_id.as_deref() == Some(id) {
            self.active_id = self.panes.first().map(|p| p.id.clone());
        }
        self.panes.len() != before
    }

    pub fn active(&self) -> Option<&BlockPane> {
        let id = self.active_id.as_deref()?;
        self.panes.iter().find(|p| p.id == id)
    }

    /// Convert a raw `GuiView` JSON response from `block.render` into a flat
    /// `GuiViewModel` ready for declarative UI rendering.
    pub fn parse_gui_view(raw: &Value) -> GuiViewModel {
        let title = raw.get("title").and_then(|v| v.as_str()).unwrap_or("Block").to_string();
        let subtitle = raw.get("subtitle").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let status = raw.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string();

        let toolbar = raw
            .get("toolbar")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|a| GuiActionItem {
                        id: a.get("id").and_then(|x| x.as_str()).unwrap_or("").into(),
                        label: a.get("label").and_then(|x| x.as_str()).unwrap_or("").into(),
                        action: a.get("action").and_then(|x| x.as_str()).unwrap_or("").into(),
                        variant: a.get("variant").and_then(|x| x.as_str()).unwrap_or("default").into(),
                        disabled: a.get("disabled").and_then(|x| x.as_bool()).unwrap_or(false),
                        payload: a.get("payload").cloned().unwrap_or_else(|| json!({})),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut model = GuiViewModel {
            title,
            subtitle,
            toolbar,
            breadcrumbs: Vec::new(),
            search_value: String::new(),
            search_placeholder: String::new(),
            columns: Vec::new(),
            rows: Vec::new(),
            sort_by: None,
            sort_dir: None,
            preview: None,
            status,
            raw_tree: raw.clone(),
        };

        if let Some(root) = raw.get("root") {
            extract_gui_nodes(root, &mut model);
        }
        model
    }
}

fn extract_gui_nodes(node: &Value, out: &mut GuiViewModel) {
    let Some(kind) = node.get("kind").and_then(|v| v.as_str()) else {
        return;
    };
    match kind {
        "split" => {
            if let Some(first) = node.get("first") {
                extract_gui_nodes(first, out);
            }
            if let Some(second) = node.get("second") {
                extract_gui_nodes(second, out);
            }
        }
        "stack" => {
            if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
                for child in children {
                    extract_gui_nodes(child, out);
                }
            }
        }
        "breadcrumbs" => {
            if let Some(items) = node.get("items").and_then(|v| v.as_array()) {
                for item in items {
                    out.breadcrumbs.push(GuiBreadcrumbItem {
                        label: item.get("label").and_then(|v| v.as_str()).unwrap_or("").into(),
                        path: item.get("path").and_then(|v| v.as_str()).unwrap_or("").into(),
                        action: item.get("action").and_then(|v| v.as_str()).unwrap_or("navigate").into(),
                    });
                }
            }
        }
        "search_input" => {
            out.search_value = node.get("value").and_then(|v| v.as_str()).unwrap_or("").into();
            out.search_placeholder = node.get("placeholder").and_then(|v| v.as_str()).unwrap_or("").into();
        }
        "table" => {
            out.sort_by = node.get("sort_by").and_then(|v| v.as_str()).map(String::from);
            out.sort_dir = node.get("sort_dir").and_then(|v| v.as_str()).map(String::from);
            if let Some(cols) = node.get("columns").and_then(|v| v.as_array()) {
                for c in cols {
                    out.columns.push(GuiColumnItem {
                        key: c.get("key").and_then(|v| v.as_str()).unwrap_or("").into(),
                        label: c.get("label").and_then(|v| v.as_str()).unwrap_or("").into(),
                        sortable: c.get("sortable").and_then(|v| v.as_bool()).unwrap_or(false),
                    });
                }
            }
            if let Some(rows) = node.get("rows").and_then(|v| v.as_array()) {
                for r in rows {
                    let mut cells = BTreeMap::new();
                    if let Some(map) = r.get("cells").and_then(|v| v.as_object()) {
                        for (k, v) in map {
                            cells.insert(k.clone(), v.as_str().unwrap_or("").to_string());
                        }
                    }
                    out.rows.push(GuiRowItem {
                        id: r.get("id").and_then(|v| v.as_str()).unwrap_or("").into(),
                        icon: r.get("icon").and_then(|v| v.as_str()).unwrap_or("file").into(),
                        cells,
                        selected: r.get("selected").and_then(|v| v.as_bool()).unwrap_or(false),
                        kind: r.get("kind").and_then(|v| v.as_str()).unwrap_or("file").into(),
                    });
                }
            }
        }
        "code_preview" => {
            out.preview = Some(GuiPreviewModel {
                title: node.get("title").and_then(|v| v.as_str()).unwrap_or("").into(),
                path: node.get("path").and_then(|v| v.as_str()).unwrap_or("").into(),
                language: node.get("language").and_then(|v| v.as_str()).unwrap_or("text").into(),
                content: node.get("content").and_then(|v| v.as_str()).unwrap_or("").into(),
                truncated: node.get("truncated").and_then(|v| v.as_bool()).unwrap_or(false),
                empty_message: node.get("empty_message").and_then(|v| v.as_str()).map(String::from),
            });
        }
        _ => {}
    }
}

fn demo_tui_frame(cwd: &str, selected: usize) -> TuiFrameView {
    let entries = ["[DIR] server/", "[DIR] mobile/", "[DIR] blocks/", "      README.md (7.8 KB)"];
    let mut lines = vec![TuiLineView {
        spans: vec![
            TuiSpanView {
                text: " FILE EXPLORER ".into(),
                fg: None,
                bg: None,
                bold: true,
                dim: false,
                inverse: true,
            },
            TuiSpanView {
                text: format!("  {cwd}"),
                fg: None,
                bg: None,
                bold: true,
                dim: false,
                inverse: false,
            },
        ],
    }];
    for (idx, e) in entries.iter().enumerate() {
        let sel = idx == selected;
        lines.push(TuiLineView {
            spans: vec![TuiSpanView {
                text: format!("{}{e}", if sel { "> " } else { "  " }),
                fg: None,
                bg: None,
                bold: sel,
                dim: false,
                inverse: sel,
            }],
        });
    }
    TuiFrameView {
        cols: 80,
        rows: 24,
        lines,
        prompt: None,
        status_bar: Some(" 4 items | j/k:move  Enter:open  Bksp:up  /:filter ".into()),
    }
}

fn demo_gui_view(cwd: &str, selected_file: Option<&str>) -> GuiViewModel {
    let mut r1 = BTreeMap::new();
    r1.insert("name".into(), "server/".into());
    r1.insert("size".into(), "-".into());
    r1.insert("type".into(), "Folder".into());
    let mut r2 = BTreeMap::new();
    r2.insert("name".into(), "README.md".into());
    r2.insert("size".into(), "7.8 KB".into());
    r2.insert("type".into(), "MD".into());

    GuiViewModel {
        title: "File Explorer".into(),
        subtitle: cwd.into(),
        toolbar: vec![
            GuiActionItem {
                id: "up".into(),
                label: "Up".into(),
                action: "cd_parent".into(),
                variant: "default".into(),
                disabled: false,
                payload: json!({}),
            },
            GuiActionItem {
                id: "refresh".into(),
                label: "Refresh".into(),
                action: "refresh".into(),
                variant: "default".into(),
                disabled: false,
                payload: json!({}),
            },
        ],
        breadcrumbs: vec![
            GuiBreadcrumbItem { label: "/".into(), path: "/".into(), action: "navigate".into() },
            GuiBreadcrumbItem { label: "workspace".into(), path: "/workspace".into(), action: "navigate".into() },
            GuiBreadcrumbItem { label: "regina".into(), path: cwd.into(), action: "navigate".into() },
        ],
        search_value: String::new(),
        search_placeholder: "Filter files...".into(),
        columns: vec![
            GuiColumnItem { key: "name".into(), label: "Name".into(), sortable: true },
            GuiColumnItem { key: "size".into(), label: "Size".into(), sortable: true },
            GuiColumnItem { key: "type".into(), label: "Type".into(), sortable: true },
        ],
        rows: vec![
            GuiRowItem {
                id: format!("{cwd}/server"),
                icon: "folder".into(),
                cells: r1,
                selected: false,
                kind: "dir".into(),
            },
            GuiRowItem {
                id: format!("{cwd}/README.md"),
                icon: "file".into(),
                cells: r2,
                selected: selected_file == Some("README.md"),
                kind: "file".into(),
            },
        ],
        sort_by: Some("name".into()),
        sort_dir: Some("asc".into()),
        preview: Some(GuiPreviewModel {
            title: "README.md".into(),
            path: format!("{cwd}/README.md"),
            language: "markdown".into(),
            content: "# Regina\nZero-latency terminal workspace with Custom Blocks.".into(),
            truncated: false,
            empty_message: None,
        }),
        status: "2 items".into(),
        raw_tree: json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_workspace_opens_and_toggles_paradigms() {
        let mut ws = BlocksWorkspace::demo();
        assert_eq!(ws.types.len(), 4);
        let active = ws.active().expect("initial GUI explorer pane");
        assert_eq!(active.block_type, "file-explorer-gui");
        assert_eq!(active.paradigm, BlockParadigm::Gui);
        assert!(active.can_toggle_paradigm());
        assert!(active.gui_view.is_some());
        assert!(active.tui_frame.is_some());

        let id = active.id.clone();
        assert_eq!(ws.toggle_paradigm(&id).unwrap(), BlockParadigm::Tui);
        assert_eq!(ws.active().unwrap().paradigm, BlockParadigm::Tui);
        assert_eq!(ws.toggle_paradigm(&id).unwrap(), BlockParadigm::Gui);

        // TUI-only block rejects paradigm toggle.
        let tui_id = ws.open_demo("file-explorer-tui", Some(BlockParadigm::Tui)).unwrap();
        assert!(ws.toggle_paradigm(&tui_id).is_err());
        assert!(ws.close_pane(&tui_id));
    }

    #[test]
    fn parses_structured_gui_view_tree() {
        let raw = json!({
            "title": "File Explorer",
            "subtitle": "/tmp/demo",
            "toolbar": [{ "id": "up", "label": "Up", "action": "cd_parent" }],
            "root": {
                "kind": "stack",
                "children": [
                    {
                        "kind": "stack",
                        "direction": "row",
                        "children": [
                            { "kind": "breadcrumbs", "items": [{ "label": "tmp", "path": "/tmp", "action": "navigate" }] },
                            { "kind": "search_input", "id": "q", "value": "rs", "placeholder": "Filter...", "action": "search" }
                        ]
                    },
                    {
                        "kind": "split",
                        "first": {
                            "kind": "table",
                            "columns": [{ "key": "name", "label": "Name", "sortable": true }],
                            "rows": [{ "id": "/tmp/demo/main.rs", "icon": "file", "selected": true, "kind": "file", "cells": { "name": "main.rs" } }],
                            "sort_by": "name",
                            "sort_dir": "asc",
                            "on_select": "select",
                            "on_activate": "activate"
                        },
                        "second": {
                            "kind": "code_preview",
                            "title": "main.rs",
                            "path": "/tmp/demo/main.rs",
                            "language": "rust",
                            "content": "fn main() {}"
                        }
                    }
                ]
            },
            "status": "1 item"
        });

        let model = BlocksWorkspace::parse_gui_view(&raw);
        assert_eq!(model.title, "File Explorer");
        assert_eq!(model.toolbar.len(), 1);
        assert_eq!(model.breadcrumbs.len(), 1);
        assert_eq!(model.search_value, "rs");
        assert_eq!(model.columns.len(), 1);
        assert_eq!(model.rows.len(), 1);
        assert_eq!(model.rows[0].cells.get("name").map(String::as_str), Some("main.rs"));
        assert_eq!(model.preview.as_ref().unwrap().language, "rust");
        assert_eq!(model.preview.as_ref().unwrap().content, "fn main() {}");
    }
}
