//! Panes of a tab on the desktop: the tree of the open terminal's tab laid out
//! as rectangles (what the view draws, one canvas per pane) and the commands
//! that edit it (`pane.split`, `pane.close`, `pane.go`, `pane.swap`,
//! `pane.zoom`, `pane.resize`, a divider drag). The tree lives in the host's
//! workspace document (`layout`), shared with the old desktop app; focus and
//! zoom are this screen's own and never written to it.

use super::*;
use crate::layout::Tab as DocTab;
use crate::panes::{self, Axis, Dir};

/// The share a pane keeps at least when a border is moved (of its container's weight).
const MIN_SHARE: f64 = 0.08;

/// One pane, placed in the unit square of the terminal area.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PanePlace {
    /// `host~terminal`.
    pub key: String,
    /// The pane's id in the tree.
    pub pane: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// The name the person gave the pane (`pane.rename`), or `""`.
    pub name: String,
    /// What the terminal is called when the pane has no name of its own.
    pub label: String,
    /// The program the terminal runs, for the title bar's icon.
    pub app: AppKind,
}

/// A border between two panes the person can drag: a thin line in the unit square.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PaneDivider {
    /// `container:index`, stable while the tree does not change.
    pub id: String,
    pub container: String,
    pub index: usize,
    /// A vertical line (between side by side panes) rather than a horizontal one.
    pub vertical: bool,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// The container's size along the drag, as a fraction of the area.
    pub extent: f64,
}

/// A floating window over the tab: where it sits (fractions of the tab's area) and its own panes, placed in its own unit square.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct FloatView {
    /// The window's id, the argument of the `float` commands.
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// In the strip along the bottom until restored.
    pub minimized: bool,
    pub hidden: bool,
    /// Its first pane's name or terminal title, for the title bar and the strip.
    pub title: String,
    pub panes: Vec<PanePlace>,
    pub dividers: Vec<PaneDivider>,
}

/// The open terminal's tab as panes.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PaneLayoutView {
    pub host: String,
    pub space: String,
    pub tab: String,
    /// Panes the tab has with a live terminal (also when zoomed, when one is drawn).
    pub count: usize,
    pub zoomed: bool,
    pub panes: Vec<PanePlace>,
    pub dividers: Vec<PaneDivider>,
    /// The tab's floating windows, bottom first (the last is on top).
    pub floats: Vec<FloatView>,
    /// Every pane with a live terminal, tiled ones first then each window's: `host~terminal`.
    pub keys: Vec<String>,
}

impl AppCore {
    /// The space id and tab holding the terminal `key`, from the host's loaded document.
    fn tab_of_terminal(&self, key: &TerminalKey) -> Option<(String, DocTab)> {
        let state = self.backend().layout(&key.host).filter(|l| l.loaded)?;
        state.doc.spaces.iter().find_map(|s| {
            s.tabs
                .iter()
                .find(|t| crate::floats::all_panes(t).iter().any(|(_, term)| term == &key.terminal))
                .map(|t| (s.id.clone(), t.clone()))
        })
    }

    /// The tab's tree without the panes whose terminal is gone, and each pane's terminal.
    fn live_root(&self, host: &str, tab: &DocTab) -> serde_json::Value {
        let live: BTreeSet<String> = self.backend().workspaces(host).iter().flat_map(|w| w.terminals.iter().map(|t| t.id.clone())).collect();
        let mut root = tab.root.clone();
        for (pane, terminal) in panes::panes(&tab.root) {
            if !live.contains(&terminal) {
                panes::remove(&mut root, &pane);
            }
        }
        root
    }

    /// The tab's windows without the panes whose terminal is gone; one left with no pane is dropped.
    fn live_floats(&self, host: &str, tab: &DocTab) -> Vec<crate::floats::Floating> {
        let live: BTreeSet<String> = self.backend().workspaces(host).iter().flat_map(|w| w.terminals.iter().map(|t| t.id.clone())).collect();
        let mut floats = crate::floats::list(tab);
        for f in &mut floats {
            for (pane, terminal) in f.panes() {
                if !live.contains(&terminal) {
                    panes::remove(&mut f.root, &pane);
                }
            }
        }
        floats.retain(|f| !f.panes().is_empty());
        floats
    }

    fn places(layout: &panes::Layout, root: &serde_json::Value, terminals: &[crate::model::Terminal], to_key: &dyn Fn(&str) -> String) -> (Vec<PanePlace>, Vec<PaneDivider>) {
        let places = layout
            .leaves
            .iter()
            .map(|l| {
                let terminal = terminals.iter().find(|t| t.id == l.terminal);
                PanePlace {
                    key: to_key(&l.terminal),
                    pane: l.pane.clone(),
                    x: l.rect.x,
                    y: l.rect.y,
                    w: l.rect.w,
                    h: l.rect.h,
                    name: panes::title_of(root, &l.pane),
                    label: terminal.map(|t| t.display_title()).unwrap_or_default(),
                    app: terminal.map(|t| t.app()).unwrap_or(AppKind::Generic),
                }
            })
            .collect();
        let dividers = layout
            .dividers
            .iter()
            .map(|d| PaneDivider {
                id: format!("{}:{}", d.container, d.index),
                container: d.container.clone(),
                index: d.index,
                vertical: d.axis == Axis::Row,
                x: d.rect.x,
                y: d.rect.y,
                w: d.rect.w,
                h: d.rect.h,
                extent: d.extent,
            })
            .collect();
        (places, dividers)
    }

    fn zoom_id(host: &str, tab: &str) -> String {
        format!("{host}/{tab}")
    }

    /// The panes of the tab holding the terminal `key_text`, laid out in the unit square. Empty when the host has no document, or no tab holds it (a phone's loose terminal).
    pub fn pane_layout(&self, key_text: &str) -> PaneLayoutView {
        let Some(key) = TerminalKey::decode(key_text) else { return PaneLayoutView::default() };
        let Some((space, tab)) = self.tab_of_terminal(&key) else { return PaneLayoutView::default() };
        let root = self.live_root(&key.host, &tab);
        let windows = self.live_floats(&key.host, &tab);
        let tiled = panes::panes(&root);
        let all: Vec<(String, String)> = tiled.iter().cloned().chain(windows.iter().flat_map(|f| f.panes())).collect();
        let zoomed = tiled.len() > 1 && self.zoomed.contains(&Self::zoom_id(&key.host, &tab.id));
        let layout = panes::layout(&root, None);
        let terminals: Vec<crate::model::Terminal> = self.backend().workspaces(&key.host).into_iter().flat_map(|w| w.terminals).collect();
        let to_key = |t: &str| TerminalKey::new(key.host.as_str(), t).encode();
        let (placed, dividers) = Self::places(&layout, &root, &terminals, &to_key);
        let floats = windows
            .iter()
            .map(|f| {
                let (panes_in, dividers) = Self::places(&panes::layout(&f.root, None), &f.root, &terminals, &to_key);
                let title = panes_in.first().map(|p| if p.name.is_empty() { p.label.clone() } else { p.name.clone() }).unwrap_or_default();
                FloatView { id: f.id.clone(), x: f.rect[0], y: f.rect[1], w: f.rect[2], h: f.rect[3], minimized: f.minimized, hidden: f.hidden, title, panes: panes_in, dividers }
            })
            .collect();
        PaneLayoutView {
            host: key.host.clone(),
            space,
            tab: tab.id.clone(),
            count: all.len(),
            zoomed,
            panes: placed,
            dividers,
            floats,
            keys: all.iter().map(|(_, t)| to_key(t)).collect(),
        }
    }

    /// One pane command on the pane holding `key_text` (the focused one). `op`: `split` (arg `right` or `down`),
    /// `close`, `go` (arg a direction, `next` or `prev`), `focus` (arg a terminal key), `swap` (arg a direction), `zoom`,
    /// `resize` (arg `direction:fraction` of the area), `drag` (arg `container:index:fraction`). Answers the key the
    /// focus moves to (`""`: it stays).
    pub fn pane_do(&mut self, op: &str, key_text: &str, arg: &str) -> Result<String, BackendError> {
        let key = TerminalKey::decode(key_text).ok_or_else(|| BackendError::NotFound(key_text.into()))?;
        let (space, tab) = self.tab_of_terminal(&key).ok_or_else(|| BackendError::Refused("This terminal is not in a tab.".into()))?;
        let root = self.live_root(&key.host, &tab);
        let windows = self.live_floats(&key.host, &tab);
        let tiled = panes::panes(&root);
        let all: Vec<(String, String)> = tiled.iter().cloned().chain(windows.iter().flat_map(|f| f.panes())).collect();
        let me = all.iter().find(|(_, t)| t == &key.terminal).map(|(p, _)| p.clone()).ok_or_else(|| BackendError::NotFound(key_text.into()))?;
        // The tree the pane is in: the tiled one, or its window's (focus, resize and swap by direction stay inside it).
        let my_window = windows.iter().find(|f| panes::has_pane(&f.root, &me));
        let my_tree = my_window.map(|f| f.root.clone()).unwrap_or_else(|| root.clone());
        let tree_of = |container: &str| -> Option<serde_json::Value> {
            std::iter::once(&root).chain(windows.iter().map(|f| &f.root)).find(|r| panes::has_container(r, container)).cloned()
        };
        let to_key = |t: &str| TerminalKey::new(key.host.as_str(), t).encode();
        let edit = |this: &mut Self, ops: Vec<LayoutOp>| this.backend_mut().layout_edit(&key.host, ops);
        let layout = panes::layout(&my_tree, None);
        // Where a window's argument points: its id, else the window the pane is in.
        let window_arg = |arg: &str| -> Option<String> { windows.iter().find(|f| f.id == arg || (arg.is_empty() && my_window.is_some_and(|m| m.id == f.id))).map(|f| f.id.clone()) };
        let key_of_pane = |pane: &str| all.iter().find(|(q, _)| q == pane).map(|(_, t)| to_key(t));
        let last_tiled = || tiled.last().map(|(_, t)| to_key(t));
        match op {
            "split" => {
                let axis = match arg {
                    "right" => Axis::Row,
                    "down" => Axis::Column,
                    other => return Err(BackendError::Refused(format!("Split right or down, not {other:?}."))),
                };
                let folder = self.backend().workspaces(&key.host).into_iter().find(|w| w.id == space).map(|w| w.cwd).unwrap_or_default();
                let plan = NewIn::Pane {
                    space,
                    tab: tab.id.clone(),
                    target: me,
                    axis,
                    pane: layout::fresh_id("p"),
                    container: layout::fresh_id("s"),
                    folder,
                };
                self.zoomed.remove(&Self::zoom_id(&key.host, &tab.id));
                self.create_plan(&key.host, plan, self.now)?;
                Ok(String::new())
            }
            "close" => {
                let next = panes::after_close(&all, &me).and_then(|p| all.iter().find(|(q, _)| *q == p).map(|(_, t)| to_key(t)));
                self.close_terminal(key_text)?;
                Ok(next.unwrap_or_default())
            }
            "go" => {
                let target = match arg {
                    // Around the tiled panes, then the windows' (a window is a place of its own).
                    "next" | "prev" => {
                        let at = all.iter().position(|(p, _)| *p == me).unwrap_or(0);
                        let n = all.len();
                        let to = if arg == "next" { (at + 1) % n } else { (at + n - 1) % n };
                        (n > 1).then(|| all[to].0.clone())
                    }
                    other => {
                        let dir = Dir::parse(other).ok_or_else(|| BackendError::Refused(format!("No direction {other:?}.")))?;
                        panes::neighbor(&layout.leaves, &me, dir)
                    }
                };
                Ok(target.and_then(|p| key_of_pane(&p)).unwrap_or_default())
            }
            "focus" => {
                let wanted = TerminalKey::decode(arg).map(|k| k.terminal).unwrap_or_else(|| arg.to_string());
                Ok(all.iter().find(|(p, t)| *t == wanted || *p == wanted).map(|(_, t)| to_key(t)).unwrap_or_default())
            }
            "swap" => {
                // `target:<pane or terminal key>` swaps with another pane of the tab, else a direction.
                let other = if let Some(t) = arg.strip_prefix("target:") {
                    let wanted = TerminalKey::decode(t).map(|k| k.terminal).unwrap_or_else(|| t.to_string());
                    let found = all.iter().find(|(p, term)| *p == wanted || *term == wanted).map(|(p, _)| p.clone()).ok_or_else(|| BackendError::NotFound(t.into()))?;
                    if found == me {
                        return Ok(String::new());
                    }
                    if !panes::has_pane(&my_tree, &found) {
                        return Err(BackendError::Refused("Those panes are in different windows: move one beside the other instead.".into()));
                    }
                    found
                } else {
                    let dir = Dir::parse(arg).ok_or_else(|| BackendError::Refused(format!("No direction {arg:?}.")))?;
                    let Some(other) = panes::neighbor(&layout.leaves, &me, dir) else { return Ok(String::new()) };
                    other
                };
                let a_first = all.iter().position(|(p, _)| *p == me) < all.iter().position(|(p, _)| *p == other);
                edit(self, vec![LayoutOp::SwapPanes { space, tab: tab.id.clone(), a: me, b: other, a_first }])?;
                Ok(String::new())
            }
            "rename" => {
                edit(self, vec![LayoutOp::TitlePane { space, tab: tab.id.clone(), pane: me, title: arg.to_string() }])?;
                Ok(String::new())
            }
            "zoom" => {
                let id = Self::zoom_id(&key.host, &tab.id);
                if !self.zoomed.remove(&id) && tiled.len() > 1 {
                    self.zoomed.insert(id);
                }
                Ok(String::new())
            }
            "resize" => {
                let (dir, fraction) = arg.split_once(':').ok_or_else(|| BackendError::Refused("resize needs direction:fraction".into()))?;
                let dir = Dir::parse(dir).ok_or_else(|| BackendError::Refused(format!("No direction {dir:?}.")))?;
                let delta = fraction.parse::<f64>().ok().filter(|d| d.is_finite() && *d > 0.0).ok_or_else(|| BackendError::Refused("resize needs a positive amount".into()))?;
                if let Some((container, weights)) = panes::resize_toward(&my_tree, &me, dir, delta.min(1.0), MIN_SHARE) {
                    edit(self, vec![LayoutOp::SetWeights { space, tab: tab.id.clone(), container, weights }])?;
                }
                Ok(String::new())
            }
            "drag" => {
                let mut parts = arg.rsplitn(3, ':');
                let fraction = parts.next().and_then(|p| p.parse::<f64>().ok()).filter(|d| d.is_finite());
                let index = parts.next().and_then(|p| p.parse::<usize>().ok());
                let container = parts.next();
                let (Some(delta), Some(index), Some(container)) = (fraction, index, container) else {
                    return Err(BackendError::Refused("drag needs container:index:fraction".into()));
                };
                let tree = tree_of(container);
                if let Some(weights) = tree.and_then(|t| panes::drag_divider(&t, container, index, delta, MIN_SHARE)) {
                    edit(self, vec![LayoutOp::SetWeights { space, tab: tab.id.clone(), container: container.to_string(), weights }])?;
                }
                Ok(String::new())
            }
            // ---- floating windows ----
            // `float` (arg `x:y:w:h` or empty): this pane out of the tiled layout into a window of its own, on top.
            "float" => {
                let rect = parse_rect(arg)?;
                edit(self, vec![LayoutOp::FloatPane { space, tab: tab.id.clone(), pane: me, rect }])?;
                Ok(String::new())
            }
            // `dock` (arg a window's id, or empty for this pane's): back into the tiled layout, after the last tiled pane.
            "dock" => {
                let float = window_arg(arg).ok_or_else(|| BackendError::Refused("This pane is not in a floating window.".into()))?;
                edit(self, vec![LayoutOp::DockFloat { space, tab: tab.id.clone(), float, beside: tiled.last().map(|(p, _)| p.clone()), container: layout::fresh_id("s") }])?;
                Ok(String::new())
            }
            // `move` (arg `target:edge`, the target a pane id or terminal key, the edge left, right, top or bottom).
            "move" => {
                let (target, edge) = arg.rsplit_once(':').ok_or_else(|| BackendError::Refused("move needs target:edge".into()))?;
                let edge = Dir::parse(edge).ok_or_else(|| BackendError::Refused(format!("No edge {edge:?}: left, right, top or bottom.")))?;
                let wanted = TerminalKey::decode(target).map(|k| k.terminal).unwrap_or_else(|| target.to_string());
                let target = all.iter().find(|(p, term)| *p == wanted || *term == wanted).map(|(p, _)| p.clone()).ok_or_else(|| BackendError::NotFound(target.into()))?;
                if target == me {
                    return Ok(String::new());
                }
                edit(self, vec![LayoutOp::MovePane { space, tab: tab.id.clone(), pane: me, target, edge, container: layout::fresh_id("s") }])?;
                self.zoomed.remove(&Self::zoom_id(&key.host, &tab.id));
                Ok(String::new())
            }
            // The window commands take a window's id (empty: this pane's window).
            "fraise" | "frestore" | "fshow" => {
                // Restore and show default to the last window put away in the tab.
                let away = || windows.iter().rev().find(|f| f.minimized || f.hidden).map(|f| f.id.clone());
                let float = window_arg(arg).or_else(|| if arg.is_empty() && op != "fraise" { away() } else { None }).ok_or_else(|| BackendError::Refused("No such floating window.".into()))?;
                let (minimized, hidden) = (Some(false), Some(false));
                edit(self, vec![LayoutOp::SetFloat { space, tab: tab.id.clone(), float: float.clone(), rect: None, minimized, hidden, raise: true }])?;
                let first = windows.iter().find(|f| f.id == float).and_then(|f| f.panes().first().map(|(p, _)| p.clone()));
                Ok(first.and_then(|p| key_of_pane(&p)).unwrap_or_default())
            }
            "fminimize" | "fhide" => {
                let float = window_arg(arg).ok_or_else(|| BackendError::Refused("No such floating window.".into()))?;
                let (minimized, hidden) = if op == "fminimize" { (Some(true), None) } else { (None, Some(true)) };
                edit(self, vec![LayoutOp::SetFloat { space, tab: tab.id.clone(), float: float.clone(), rect: None, minimized, hidden, raise: false }])?;
                // The keyboard leaves the window that went away.
                let inside = windows.iter().find(|f| f.id == float).is_some_and(|f| panes::has_pane(&f.root, &me));
                Ok(if inside { last_tiled().unwrap_or_default() } else { String::new() })
            }
            // `fmove` (arg `id:x:y:w:h`, or `x:y:w:h` for this pane's window): moved and resized, kept inside the tab.
            "fmove" => {
                let (float, rect) = match arg.split_once(':') {
                    Some((head, rest)) if windows.iter().any(|f| f.id == head) => (head.to_string(), rest),
                    _ => (window_arg("").ok_or_else(|| BackendError::Refused("This pane is not in a floating window.".into()))?, arg),
                };
                let rect = parse_rect(rect)?.ok_or_else(|| BackendError::Refused("fmove needs x:y:w:h".into()))?;
                edit(self, vec![LayoutOp::SetFloat { space, tab: tab.id.clone(), float, rect: Some(rect), minimized: None, hidden: None, raise: false }])?;
                Ok(String::new())
            }
            // Ends the window's terminals; the window goes with the last.
            "fclose" => {
                let float = window_arg(arg).ok_or_else(|| BackendError::Refused("No such floating window.".into()))?;
                let terminals: Vec<String> = windows.iter().find(|f| f.id == float).map(|f| f.panes().into_iter().map(|(_, t)| t).collect()).unwrap_or_default();
                let inside = terminals.contains(&key.terminal);
                let next = if inside { last_tiled().unwrap_or_default() } else { String::new() };
                for t in terminals {
                    self.close_terminal(&to_key(&t))?;
                }
                Ok(next)
            }
            other => Err(BackendError::Unsupported(format!("no pane command {other}"))),
        }
    }
}

/// `x:y:w:h` (fractions of the tab) or empty for none.
fn parse_rect(arg: &str) -> Result<Option<[f64; 4]>, BackendError> {
    if arg.trim().is_empty() {
        return Ok(None);
    }
    let parts: Vec<f64> = arg.split(':').filter_map(|p| p.trim().parse::<f64>().ok().filter(|v| v.is_finite())).collect();
    match parts.as_slice() {
        [x, y, w, h] => Ok(Some([*x, *y, *w, *h])),
        _ => Err(BackendError::Refused("A window is x:y:w:h, fractions of the tab.".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo_app() -> AppCore {
        let mut a = AppCore::default();
        a.load(None, None);
        a.set_demo(true);
        for ms in [1_000.0, 4_000.0, 8_000.0] {
            a.tick(ms);
        }
        a
    }

    /// A fresh tab with one terminal in the demo's first space, and its key.
    fn one_tab(a: &mut AppCore) -> String {
        let s = a.spaces("demostudio").remove(0);
        a.workspace_op("tab.new", "demostudio", &s.id, "", "").unwrap();
        a.tick(9_000.0);
        a.spaces("demostudio").remove(0).tabs.last().unwrap().key.clone()
    }

    fn settle(a: &mut AppCore, ms: f64) {
        a.tick(ms);
    }

    fn keys_in_order(a: &AppCore, key: &str) -> Vec<String> {
        a.pane_layout(key).keys
    }

    #[test]
    fn a_pane_is_renamed_and_its_title_bar_has_the_name_or_the_terminals_own() {
        let mut a = demo_app();
        let first = one_tab(&mut a);
        a.pane_do("split", &first, "right").unwrap();
        settle(&mut a, 10_000.0);
        let before = a.pane_layout(&first);
        assert!(before.panes.iter().all(|p| p.name.is_empty() && !p.label.is_empty()), "unnamed: the terminal's own label");
        let label = before.panes[0].label.clone();
        a.pane_do("rename", &first, "  build  ").unwrap();
        settle(&mut a, 11_000.0);
        let named = a.pane_layout(&first);
        assert_eq!(named.panes[0].name, "build", "trimmed, on the pane asked");
        assert_eq!(named.panes[0].label, label, "the terminal keeps its own name");
        assert_eq!(named.panes[1].name, "");
        // It is the document's: the tab seen again has it, and an empty name clears it.
        a.pane_do("rename", &first, "").unwrap();
        settle(&mut a, 12_000.0);
        assert_eq!(a.pane_layout(&first).panes[0].name, "");
    }

    #[test]
    fn splitting_right_then_down_lays_out_three_panes_with_two_borders() {
        let mut a = demo_app();
        let first = one_tab(&mut a);
        assert_eq!(a.pane_layout(&first).count, 1);
        assert!(a.pane_layout(&first).dividers.is_empty());

        a.pane_do("split", &first, "right").unwrap();
        settle(&mut a, 10_000.0);
        let two = a.pane_layout(&first);
        assert_eq!((two.count, two.panes.len(), two.dividers.len()), (2, 2, 1));
        assert_eq!((two.panes[0].x, two.panes[0].w, two.panes[1].x, two.panes[1].w), (0.0, 0.5, 0.5, 0.5));
        assert!(two.dividers[0].vertical && (two.dividers[0].x - 0.5).abs() < 1e-9);

        let second = two.panes[1].key.clone();
        assert_ne!(second, first, "a pane of its own: another terminal");
        a.pane_do("split", &second, "down").unwrap();
        settle(&mut a, 11_000.0);
        let three = a.pane_layout(&second);
        assert_eq!((three.count, three.panes.len(), three.dividers.len()), (3, 3, 2));
        let area: f64 = three.panes.iter().map(|p| p.w * p.h).sum();
        assert!((area - 1.0).abs() < 1e-9, "the panes tile the area: {area}");
        // The same tab seen from any of its panes.
        assert_eq!(keys_in_order(&a, &first), keys_in_order(&a, &second));
        // A tab is still one tab in the tab bar, whatever its panes.
        let s = a.spaces("demostudio").remove(0);
        assert!(s.tabs.iter().any(|t| t.terminals.len() == 3));
    }

    #[test]
    fn focus_moves_by_direction_and_around_and_swap_trades_places() {
        let mut a = demo_app();
        let first = one_tab(&mut a);
        a.pane_do("split", &first, "right").unwrap();
        settle(&mut a, 10_000.0);
        let second = a.pane_layout(&first).panes[1].key.clone();
        a.pane_do("split", &second, "down").unwrap();
        settle(&mut a, 11_000.0);
        let keys = keys_in_order(&a, &first);
        let (left, top_right, bottom_right) = (keys[0].clone(), keys[1].clone(), keys[2].clone());
        assert_eq!(left, first);

        assert_eq!(a.pane_do("go", &left, "right").unwrap(), top_right);
        assert_eq!(a.pane_do("go", &top_right, "down").unwrap(), bottom_right);
        assert_eq!(a.pane_do("go", &bottom_right, "left").unwrap(), left);
        assert_eq!(a.pane_do("go", &bottom_right, "down").unwrap(), "", "nothing below: stays");
        assert_eq!(a.pane_do("go", &left, "next").unwrap(), top_right);
        assert_eq!(a.pane_do("go", &left, "prev").unwrap(), bottom_right);
        assert_eq!(a.pane_do("focus", &left, &bottom_right).unwrap(), bottom_right);
        assert!(a.pane_do("go", &left, "sideways").is_err());

        // Swap with the pane on the right: the places trade, the terminals stay the same.
        a.pane_do("swap", &left, "right").unwrap();
        settle(&mut a, 12_000.0);
        let after = a.pane_layout(&left);
        let at = |k: &str| after.panes.iter().find(|p| p.key == k).unwrap().x;
        assert_eq!((at(&left), at(&top_right)), (0.5, 0.0));
        assert_eq!(after.count, 3);
    }

    #[test]
    fn zoom_toggles_and_a_lone_pane_does_not_zoom() {
        let mut a = demo_app();
        let first = one_tab(&mut a);
        a.pane_do("zoom", &first, "").unwrap();
        assert!(!a.pane_layout(&first).zoomed, "one pane has nothing to zoom");
        a.pane_do("split", &first, "right").unwrap();
        settle(&mut a, 10_000.0);
        a.pane_do("zoom", &first, "").unwrap();
        let z = a.pane_layout(&first);
        assert!(z.zoomed && z.panes.len() == 2, "the view hides the others, the layout is still whole");
        a.pane_do("zoom", &first, "").unwrap();
        assert!(!a.pane_layout(&first).zoomed);
        // A split while zoomed shows the whole tab again.
        a.pane_do("zoom", &first, "").unwrap();
        a.pane_do("split", &first, "down").unwrap();
        assert!(!a.pane_layout(&first).zoomed);
    }

    #[test]
    fn dragging_a_border_and_resizing_by_key_move_weights_inside_the_limits() {
        let mut a = demo_app();
        let first = one_tab(&mut a);
        a.pane_do("split", &first, "right").unwrap();
        settle(&mut a, 10_000.0);
        let id = {
            let d = &a.pane_layout(&first).dividers[0];
            format!("{}:{}", d.container, d.index)
        };
        a.pane_do("drag", &first, &format!("{id}:0.25")).unwrap();
        let l = a.pane_layout(&first);
        assert!((l.panes[0].w - 0.75).abs() < 1e-9 && (l.panes[1].w - 0.25).abs() < 1e-9, "{:?}", l.panes);
        // Far past the edge: the other pane keeps its minimum.
        a.pane_do("drag", &first, &format!("{id}:9")).unwrap();
        let l = a.pane_layout(&first);
        assert!((l.panes[1].w - MIN_SHARE).abs() < 1e-9, "{:?}", l.panes);
        a.pane_do("resize", &first, "left:0.2").unwrap();
        let l = a.pane_layout(&first);
        assert!(l.panes[0].w < 1.0 - MIN_SHARE - 0.1, "the first pane's right border moved left: {:?}", l.panes);
        assert!(a.pane_do("resize", &first, "left").is_err());
        assert!(a.pane_do("drag", &first, "nonsense").is_err());
        // A drag of nothing, or of a border the tab has not, changes nothing and says nothing.
        assert!(a.pane_do("drag", &first, "nope:0:0.1").is_ok());
    }

    #[test]
    fn closing_a_pane_ends_its_terminal_and_the_focus_goes_to_the_one_before() {
        let mut a = demo_app();
        let first = one_tab(&mut a);
        a.pane_do("split", &first, "right").unwrap();
        settle(&mut a, 10_000.0);
        let second = a.pane_layout(&first).panes[1].key.clone();
        let s = a.spaces("demostudio").remove(0);
        let tabs_before = s.tabs.len();
        let next = a.pane_do("close", &second, "").unwrap();
        assert_eq!(next, first, "the pane before it");
        settle(&mut a, 12_000.0);
        let l = a.pane_layout(&first);
        assert_eq!((l.count, l.panes.len(), l.dividers.len()), (1, 1, 0));
        assert_eq!((l.panes[0].w, l.panes[0].h), (1.0, 1.0), "the survivor fills the area again");
        assert_eq!(a.spaces("demostudio").remove(0).tabs.len(), tabs_before, "the tab stays");
        assert!(!a.terminal(&second).exists, "its terminal ended");
    }

    #[test]
    fn a_pane_whose_terminal_is_gone_takes_no_area_and_the_document_is_left_alone() {
        let mut a = demo_app();
        let first = one_tab(&mut a);
        a.pane_do("split", &first, "right").unwrap();
        settle(&mut a, 10_000.0);
        let second = a.pane_layout(&first).panes[1].key.clone();
        // The shell exits by itself: the host drops the terminal, nobody edits the document.
        let key = TerminalKey::decode(&second).unwrap();
        a.backend_mut().close_terminal(&key).unwrap();
        settle(&mut a, 12_000.0);
        let l = a.pane_layout(&first);
        assert_eq!((l.count, l.panes.len(), l.dividers.len()), (1, 1, 0));
        assert_eq!(l.panes[0].w, 1.0);
        let tab = a.tab_of_terminal(&TerminalKey::decode(&first).unwrap()).unwrap().1;
        assert_eq!(tab.terminals().len(), 2, "still in the document: a host that is only slow to list it keeps its panes");
    }

    #[test]
    fn a_pane_floats_moves_hides_docks_and_closes_with_its_terminal() {
        let mut a = demo_app();
        let first = one_tab(&mut a);
        a.pane_do("split", &first, "right").unwrap();
        settle(&mut a, 10_000.0);
        let second = a.pane_layout(&first).panes[1].key.clone();
        // Float the second pane: a window over the tab, the tiled layout is the first again.
        a.pane_do("float", &second, "").unwrap();
        settle(&mut a, 11_000.0);
        let l = a.pane_layout(&first);
        assert_eq!((l.panes.len(), l.floats.len(), l.count), (1, 1, 2), "{l:?}");
        assert_eq!(l.panes[0].w, 1.0, "the tiled pane fills the area");
        let f = l.floats[0].clone();
        assert_eq!(f.panes.len(), 1);
        assert_eq!(f.panes[0].key, second);
        assert!(!f.minimized && !f.hidden && f.w > 0.1 && f.h > 0.1, "{f:?}");
        assert_eq!(l.keys, [first.clone(), second.clone()], "the tiled panes first, then the windows'");
        // Seen from the window's pane it is the same tab.
        assert_eq!(a.pane_layout(&second).floats.len(), 1);
        // Move and resize it: kept inside the tab.
        a.pane_do("fmove", &second, &format!("{}:0.5:0.5:0.9:0.9", f.id)).unwrap();
        let moved = a.pane_layout(&first).floats[0].clone();
        assert!(moved.x + moved.w <= 1.0 + 1e-9 && moved.y + moved.h <= 1.0 + 1e-9 && moved.w == 0.9, "{moved:?}");
        // Focus moves between the tiled pane and the window by next/prev.
        assert_eq!(a.pane_do("go", &first, "next").unwrap(), second);
        assert_eq!(a.pane_do("go", &second, "next").unwrap(), first);
        // Minimize: the keyboard goes back to a tiled pane. Restore: it comes back on top.
        assert_eq!(a.pane_do("fminimize", &second, "").unwrap(), first);
        assert!(a.pane_layout(&first).floats[0].minimized);
        assert_eq!(a.pane_do("frestore", &first, &f.id).unwrap(), second);
        assert!(!a.pane_layout(&first).floats[0].minimized);
        assert_eq!(a.pane_do("fhide", &second, "").unwrap(), first);
        assert!(a.pane_layout(&first).floats[0].hidden);
        a.pane_do("fshow", &first, &f.id).unwrap();
        // Split inside the window: it keeps its own panes.
        a.pane_do("split", &second, "down").unwrap();
        settle(&mut a, 12_000.0);
        let l = a.pane_layout(&first);
        assert_eq!((l.panes.len(), l.floats[0].panes.len(), l.floats[0].dividers.len()), (1, 2, 1), "{l:?}");
        // Dock it back: both panes join the tiled layout.
        a.pane_do("dock", &second, "").unwrap();
        settle(&mut a, 13_000.0);
        let l = a.pane_layout(&first);
        assert_eq!((l.panes.len(), l.floats.len()), (3, 0));
        // pane.move: the third pane to the left edge of the first, then into a window by floating again.
        let third = l.panes[2].key.clone();
        a.pane_do("move", &third, &format!("{first}:left")).unwrap();
        settle(&mut a, 14_000.0);
        let l = a.pane_layout(&first);
        assert_eq!(l.panes[0].key, third, "{l:?}");
        assert!(a.pane_do("move", &third, "nowhere:left").is_err());
        assert!(a.pane_do("move", &third, &format!("{first}:middle")).is_err());
        // pane.swap by target.
        a.pane_do("swap", &third, &format!("target:{first}")).unwrap();
        settle(&mut a, 15_000.0);
        let l = a.pane_layout(&first);
        assert_eq!(l.panes[0].key, first, "{l:?}");
        // Closing a window ends its terminals.
        a.pane_do("float", &third, "0.1:0.1:0.4:0.4").unwrap();
        settle(&mut a, 16_000.0);
        let id = a.pane_layout(&first).floats[0].id.clone();
        a.pane_do("fclose", &first, &id).unwrap();
        settle(&mut a, 17_000.0);
        let l = a.pane_layout(&first);
        assert_eq!(l.floats.len(), 0);
        assert!(!a.terminal(&third).exists, "its terminal ended");
        assert!(a.pane_do("fmove", &first, "x").is_err());
        assert!(a.pane_do("dock", &first, "").is_err(), "a tiled pane has no window to dock");
    }

    #[test]
    fn a_terminal_no_tab_holds_has_no_panes_and_commands_say_so() {
        let a = demo_app();
        assert_eq!(a.pane_layout("demostudio~nope"), PaneLayoutView::default());
        assert_eq!(a.pane_layout("garbage"), PaneLayoutView::default());
        let mut a = a;
        assert!(a.pane_do("split", "demostudio~nope", "right").is_err());
        assert!(a.pane_do("fly", &a.terminal_keys("demostudio")[0].clone(), "").is_err());
    }
}
