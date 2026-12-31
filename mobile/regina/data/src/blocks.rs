//! Custom Blocks data source & mutation bridge (`docs/blocks.md`) for Exact UI.
//!
//! Turns [`AppCore::blocks_snapshot`] into `BlocksView` shapes (supporting both
//! TUI frames and structured GUI trees) and dispatches `blocksDo` actions back
//! into `AppCore` (`block.new`, `block.close`, `block.paradigm`, `block.key`,
//! `block.input`, `block.action`, `block.reload`).

use crate::shapes::{
    BlockGuiAction, BlockGuiCrumb, BlockGuiRow, BlockPaneRow, BlockTuiLine, BlockTypeRow,
    BlocksView, ContractValue,
};
use exact_data_seam::Value;
use regina_app::blocks::BlockParadigm;
use regina_app::core::AppCore;
use serde_json::json;

pub fn empty_view() -> Value {
    BlocksView {
        ready: false,
        supported: true,
        loading: false,
        error: String::new(),
        host_id: String::new(),
        host_name: String::new(),
        active_id: String::new(),
        active_title: String::new(),
        active_type: String::new(),
        paradigm: String::new(),
        can_toggle: false,
        types: vec![],
        panes: vec![],
        tui_lines: vec![],
        tui_prompt_label: String::new(),
        tui_prompt_value: String::new(),
        tui_status: String::new(),
        gui_title: String::new(),
        gui_subtitle: String::new(),
        gui_toolbar: vec![],
        gui_crumbs: vec![],
        gui_search: String::new(),
        gui_search_placeholder: String::new(),
        gui_rows: vec![],
        gui_preview_title: String::new(),
        gui_preview_lang: String::new(),
        gui_preview_content: String::new(),
        gui_preview_empty: String::new(),
        gui_status: String::new(),
    }
    .to_value()
}

pub fn state(core: &mut AppCore, host_id: &str, active_id: &str) -> Value {
    let snap = core.blocks_snapshot(host_id, active_id);
    let ws = snap.workspace;

    let types = ws
        .types
        .iter()
        .map(|t| BlockTypeRow {
            block_type: t.block_type.clone(),
            title: t.title.clone(),
            description: t.description.clone(),
            runtime: t.runtime.clone(),
            paradigms: t
                .paradigms
                .iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            default_paradigm: t
                .paradigms
                .first()
                .map(|p| p.as_str())
                .unwrap_or("tui")
                .to_string(),
        })
        .collect();

    let panes = ws
        .panes
        .iter()
        .map(|p| BlockPaneRow {
            id: p.id.clone(),
            block_type: p.block_type.clone(),
            title: p.title.clone(),
            paradigm: p.paradigm.as_str().to_string(),
            can_toggle: p.can_toggle_paradigm(),
            online: p.online,
        })
        .collect();

    let active = ws.active();
    let (active_id_out, active_title, active_type, paradigm, can_toggle) = match active {
        Some(p) => (
            p.id.clone(),
            p.title.clone(),
            p.block_type.clone(),
            p.paradigm.as_str().to_string(),
            p.can_toggle_paradigm(),
        ),
        None => (String::new(), String::new(), String::new(), String::new(), false),
    };

    let (tui_lines, tui_prompt_label, tui_prompt_value, tui_status) = match active.and_then(|p| p.tui_frame.as_ref()) {
        Some(f) => {
            let lines = f
                .lines
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let text: String = l.spans.iter().map(|s| s.text.as_str()).collect();
                    let bold = l.spans.iter().any(|s| s.bold);
                    let inverse = l.spans.iter().any(|s| s.inverse);
                    let dim = !bold && !inverse && l.spans.iter().all(|s| s.dim);
                    BlockTuiLine {
                        n: i as f64,
                        text,
                        bold,
                        dim,
                        inverse,
                    }
                })
                .collect();
            let (pl, pv) = match &f.prompt {
                Some(pr) => (pr.label.clone(), pr.value.clone()),
                None => (String::new(), String::new()),
            };
            (lines, pl, pv, f.status_bar.clone().unwrap_or_default())
        }
        None => (vec![], String::new(), String::new(), String::new()),
    };

    let (
        gui_title,
        gui_subtitle,
        gui_toolbar,
        gui_crumbs,
        gui_search,
        gui_search_placeholder,
        gui_rows,
        gui_preview_title,
        gui_preview_lang,
        gui_preview_content,
        gui_preview_empty,
        gui_status,
    ) = match active.and_then(|p| p.gui_view.as_ref()) {
        Some(g) => {
            let toolbar = g
                .toolbar
                .iter()
                .map(|a| BlockGuiAction {
                    id: a.id.clone(),
                    label: a.label.clone(),
                    action: a.action.clone(),
                    variant: a.variant.clone(),
                    disabled: a.disabled,
                })
                .collect();
            let crumbs = g
                .breadcrumbs
                .iter()
                .map(|c| BlockGuiCrumb {
                    label: c.label.clone(),
                    path: c.path.clone(),
                    action: c.action.clone(),
                })
                .collect();
            let rows = g
                .rows
                .iter()
                .map(|r| BlockGuiRow {
                    id: r.id.clone(),
                    name: r.cells.get("name").cloned().unwrap_or_else(|| r.id.clone()),
                    size: r.cells.get("size").cloned().unwrap_or_default(),
                    modified: r.cells.get("modified").cloned().unwrap_or_default(),
                    kind: r.kind.clone(),
                    selected: r.selected,
                })
                .collect();
            let (pt, pl, pc, pe) = match &g.preview {
                Some(pr) => (
                    pr.title.clone(),
                    pr.language.clone(),
                    pr.content.clone(),
                    pr.empty_message.clone().unwrap_or_default(),
                ),
                None => (String::new(), String::new(), String::new(), String::new()),
            };
            (
                g.title.clone(),
                g.subtitle.clone(),
                toolbar,
                crumbs,
                g.search_value.clone(),
                g.search_placeholder.clone(),
                rows,
                pt,
                pl,
                pc,
                pe,
                g.status.clone(),
            )
        }
        None => (
            String::new(),
            String::new(),
            vec![],
            vec![],
            String::new(),
            String::new(),
            vec![],
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ),
    };

    BlocksView {
        ready: true,
        supported: snap.supported,
        loading: snap.loading,
        error: snap.error,
        host_id: snap.host_id,
        host_name: snap.host_name,
        active_id: active_id_out,
        active_title,
        active_type,
        paradigm,
        can_toggle,
        types,
        panes,
        tui_lines,
        tui_prompt_label,
        tui_prompt_value,
        tui_status,
        gui_title,
        gui_subtitle,
        gui_toolbar,
        gui_crumbs,
        gui_search,
        gui_search_placeholder,
        gui_rows,
        gui_preview_title,
        gui_preview_lang,
        gui_preview_content,
        gui_preview_empty,
        gui_status,
    }
    .to_value()
}

pub fn dispatch(
    core: &mut AppCore,
    op: &str,
    host_id: &str,
    block_id: &str,
    arg1: &str,
    arg2: &str,
) -> Result<String, String> {
    match op {
        "new" => {
            let p = match arg2 {
                "gui" => Some(BlockParadigm::Gui),
                "tui" => Some(BlockParadigm::Tui),
                _ => None,
            };
            core.block_new(host_id, arg1, p)
        }
        "select" => {
            core.block_select(host_id, block_id);
            Ok(block_id.to_string())
        }
        "close" => {
            core.block_close(host_id, block_id)?;
            Ok(String::new())
        }
        "toggle" => {
            core.block_toggle_paradigm(host_id, block_id)?;
            Ok(String::new())
        }
        "key" => {
            let text = (!arg2.is_empty()).then_some(arg2);
            core.block_key(host_id, block_id, arg1, text)?;
            Ok(String::new())
        }
        "input" => {
            core.block_input(host_id, block_id, arg1)?;
            Ok(String::new())
        }
        "action" => {
            let payload = if arg2.is_empty() {
                json!({})
            } else {
                serde_json::from_str(arg2).unwrap_or_else(|_| json!({ "id": arg2, "path": arg2, "value": arg2 }))
            };
            core.block_action(host_id, block_id, arg1, payload)?;
            Ok(String::new())
        }
        "reload" => {
            core.block_reload(host_id)?;
            Ok(String::new())
        }
        other => Err(format!("unknown blocks op {other}")),
    }
}
