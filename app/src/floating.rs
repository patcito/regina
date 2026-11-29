//! Floating windows over a tab: panes taken out of the tiled layout into a
//! window of their own that sits over the tab, can hold its own splits, be
//! moved, resized, raised, minimized to the strip along the bottom, hidden,
//! closed, or docked back into the tiled layout.
//!
//! A tab keeps them in `Tab::floats`, bottom first (the last is on top). The
//! machine's layout document carries them in the tab's `floating` list, the
//! shape #718 wrote: `{pane, rect}` per window, where `pane` is the window's
//! one pane block or, once it is split, its row/column, and `rect` is
//! `[x, y, width, height]` as fractions of the tab's area. This build adds
//! `id` (left out when it is the one a lone pane implies), `minimized` and
//! `hidden`, and keeps any other field of an entry as it was. Builds that
//! don't read `floating` keep the whole list as an unknown tab field.

use crate::layout::{Axis, Node, Size};
use crate::model::{Model, Tab};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `[x, y, width, height]`, fractions of the tab's area.
pub type Rect = [f64; 4];

/// The smallest a floating window gets, as a fraction of the tab's area.
pub const MIN_SIZE: f64 = 0.1;

/// One floating window.
#[derive(Clone, Debug, PartialEq)]
pub struct Floating {
    /// Also the id of `root`.
    pub id: String,
    /// A row holding its panes and splits; never collapsed into a block.
    pub root: Node,
    pub rect: Rect,
    /// In the strip along the bottom of the tab until restored.
    pub minimized: bool,
    /// Not shown at all until shown (`float.show`, focusing one of its panes).
    pub hidden: bool,
    /// Fields of its entry this build doesn't read, written back as they were.
    pub rest: Map<String, Value>,
}

impl Floating {
    pub fn shown(&self) -> bool {
        !self.minimized && !self.hidden
    }
}

#[derive(Serialize, Deserialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    id: String,
    pane: Node,
    #[serde(default = "default_rect")]
    rect: Rect,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    minimized: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hidden: bool,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

pub fn default_rect() -> Rect {
    [0.2, 0.15, 0.6, 0.6]
}

/// The id a window holding only `pane` has when its entry names none.
fn implied_id(pane: &str) -> String {
    format!("{pane}.float")
}

/// A rect that fits the tab: at least `MIN_SIZE` on each side, inside it.
pub fn clamp(r: Rect) -> Rect {
    if r.iter().any(|v| !v.is_finite()) {
        return default_rect();
    }
    let w = r[2].clamp(MIN_SIZE, 1.0);
    let h = r[3].clamp(MIN_SIZE, 1.0);
    [r[0].clamp(0.0, 1.0 - w), r[1].clamp(0.0, 1.0 - h), w, h]
}

/// Reads a tab's `floating` list. None when it isn't one this build
/// understands: the caller then keeps it unread, as an older build would.
pub fn read(value: &Value) -> Option<Vec<Floating>> {
    let entries: Vec<Entry> = serde_json::from_value(value.clone()).ok()?;
    let mut out = Vec::new();
    for e in entries {
        let id = if !e.id.is_empty() {
            e.id
        } else if e.pane.is_pane() {
            implied_id(&e.pane.id)
        } else {
            e.pane.id.clone()
        };
        let mut root = if e.pane.is_pane() { Node::container(id.clone(), Axis::Row, vec![e.pane]) } else { e.pane };
        root.id = id.clone();
        if root.panes().is_empty() || id.is_empty() {
            return None;
        }
        out.push(Floating { id, root, rect: clamp(e.rect), minimized: e.minimized, hidden: e.hidden, rest: e.rest });
    }
    Some(out)
}

/// Writes a tab's `floating` list: a lone pane as itself, #718's shape.
pub fn write(floats: &[Floating]) -> Value {
    let entries: Vec<Entry> = floats
        .iter()
        .map(|f| {
            let lone = match f.root.children() {
                [only] if only.is_pane() => Some(only),
                _ => None,
            };
            let (pane, id) = match lone {
                Some(p) => {
                    let mut p = p.clone();
                    p.size = None;
                    let id = if f.id == implied_id(&p.id) { String::new() } else { f.id.clone() };
                    (p, id)
                }
                None => (f.root.clone(), String::new()),
            };
            Entry { id, pane, rect: f.rect, minimized: f.minimized, hidden: f.hidden, rest: f.rest.clone() }
        })
        .collect();
    serde_json::to_value(entries).unwrap_or(Value::Null)
}

/// A float as `status`, `ls` and mods see it (listed bottom first).
pub fn json(f: &Floating) -> Value {
    serde_json::json!({
        "id": f.id,
        "rect": f.rect,
        "minimized": f.minimized,
        "hidden": f.hidden,
        "panes": f.root.panes().iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
    })
}

/// Every tree of a tab: the tiled one, then each float bottom to top.
impl Tab {
    pub fn trees(&self) -> impl Iterator<Item = &Node> {
        std::iter::once(&self.root).chain(self.floats.iter().map(|f| &f.root))
    }

    /// A node anywhere in the tab, tiled or floating.
    pub fn find(&self, id: &str) -> Option<&Node> {
        self.trees().find_map(|t| t.find(id))
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut Node> {
        let i = self.tree_index(id)?;
        self.tree_mut(i).find_mut(id)
    }

    /// Every node, the tiled tree first.
    pub fn walk(&self) -> Vec<&Node> {
        self.trees().flat_map(|t| t.walk()).collect()
    }

    /// Every pane, the tiled ones first.
    pub fn panes(&self) -> Vec<&Node> {
        self.trees().flat_map(|t| t.panes()).collect()
    }

    pub fn terminals(&self) -> Vec<&Node> {
        self.trees().flat_map(|t| t.terminals()).collect()
    }

    pub fn addresses(&self) -> Vec<String> {
        self.terminals().iter().filter_map(|n| n.terminal().map(str::to_owned)).collect()
    }

    pub fn path_to(&self, id: &str) -> Option<Vec<String>> {
        self.trees().find_map(|t| t.path_to(id))
    }

    /// 0: the tiled tree; i + 1: `floats[i]`.
    pub fn tree_index(&self, id: &str) -> Option<usize> {
        self.trees().position(|t| t.find(id).is_some())
    }

    fn tree_mut(&mut self, i: usize) -> &mut Node {
        if i == 0 { &mut self.root } else { &mut self.floats[i - 1].root }
    }

    /// The tree holding a node: the tiled one or a float's.
    pub fn tree_of(&self, id: &str) -> Option<&Node> {
        self.trees().find(|t| t.find(id).is_some())
    }

    pub fn tree_of_mut(&mut self, id: &str) -> Option<&mut Node> {
        let i = self.tree_index(id)?;
        Some(self.tree_mut(i))
    }

    /// The float holding a node (or the float itself, by its id).
    pub fn float_of(&self, id: &str) -> Option<&Floating> {
        self.floats.iter().find(|f| f.root.find(id).is_some())
    }

    pub fn float_mut(&mut self, id: &str) -> Option<&mut Floating> {
        self.floats.iter_mut().find(|f| f.root.find(id).is_some())
    }

    /// What a float draws: its zoomed pane when the tab's zoom is in it.
    pub fn float_shown<'a>(&'a self, f: &'a Floating) -> &'a Node {
        self.zoomed.as_deref().and_then(|z| f.root.find(z)).unwrap_or(&f.root)
    }

    /// Whether a pane is where the person can see it: tiled, or in a float that's shown.
    pub fn visible(&self, id: &str) -> bool {
        self.root.find(id).is_some() || self.float_of(id).is_some_and(Floating::shown)
    }

    /// Whether a node is drawn now: in the tiled layout as shown (zoom), or in a
    /// shown window as it shows (its zoom).
    pub fn drawn(&self, id: &str) -> bool {
        let has = |tree: &Node| tree.visible_blocks().iter().any(|n| n.id == id);
        has(self.shown()) || self.float_of(id).is_some_and(|f| f.shown() && has(self.float_shown(f)))
    }

    /// Brings the float holding `id` to the top, shown. False: not in a float.
    pub fn raise(&mut self, id: &str) -> bool {
        let Some(i) = self.floats.iter().position(|f| f.root.find(id).is_some()) else { return false };
        let mut f = self.floats.remove(i);
        f.minimized = false;
        f.hidden = false;
        self.floats.push(f);
        true
    }

    /// Takes a node out of whichever tree holds it. A float left without
    /// panes goes; the tiled tree keeps its root even empty.
    pub fn take(&mut self, id: &str) -> Option<Node> {
        let i = self.tree_index(id)?;
        if i > 0 && self.floats[i - 1].id == id {
            return Some(self.floats.remove(i - 1).root);
        }
        let node = self.tree_mut(i).remove(id)?;
        self.floats.retain(|f| !f.root.panes().is_empty());
        Some(node)
    }

    /// Swaps two panes' places, in one tree or across two (sizes stay with the places).
    pub fn swap_nodes(&mut self, a: &str, b: &str) -> bool {
        let (Some(ia), Some(ib)) = (self.tree_index(a), self.tree_index(b)) else { return false };
        if ia == ib {
            return self.tree_mut(ia).swap(a, b);
        }
        let (Some(na), Some(nb)) = (self.find(a).cloned(), self.find(b).cloned()) else { return false };
        let (sa, sb) = (na.size, nb.size);
        *self.tree_mut(ia).find_mut(a).unwrap() = Node { size: sa, ..nb };
        *self.tree_mut(ib).find_mut(b).unwrap() = Node { size: sb, ..na };
        true
    }

    /// After a float went away, out of sight or lost panes: the focus goes back
    /// to the last pane focused before that the person can still see.
    pub fn refocus(&mut self) {
        if self.focused.as_deref().is_some_and(|f| self.visible(f)) {
            return;
        }
        let back = self.before.iter().rev().find(|p| self.visible(p)).cloned();
        let next = back.or_else(|| self.root.panes().first().map(|n| n.id.clone()))
            .or_else(|| self.floats.iter().rev().find(|f| f.shown()).and_then(|f| f.root.panes().first().map(|n| n.id.clone())));
        if let Some(old) = self.focused.take() {
            self.before.retain(|p| *p != old);
            if self.find(&old).is_some() {
                self.before.push(old);
            }
        }
        if let Some(n) = &next {
            self.before.retain(|p| p != n);
        }
        self.focused = next;
        if self.zoomed.as_deref().is_some_and(|z| !self.visible(z)) {
            self.zoomed = None;
        }
    }

    /// Clears zoom when the zoomed pane is gone or alone in its tree.
    pub(crate) fn settle_zoom(&mut self) {
        let zoom_tree = self.zoomed.as_deref().and_then(|z| self.tree_of(z)).map_or(0, |t| t.panes().len());
        if zoom_tree < 2 {
            self.zoomed = None;
        }
    }
}

impl Model {
    /// The float `id` names: a float's id or one of its nodes'. None: the
    /// focused pane's float, or for `restore` the last one put away in the shown tab.
    pub fn float_target(&self, id: Option<&str>, put_away: bool) -> Result<String, String> {
        if let Some(id) = id {
            return self.tab_of(id).and_then(|t| t.float_of(id)).map(|f| f.id.clone()).ok_or_else(|| format!("no floating window {id:?}"));
        }
        let tab = self.active_tab().ok_or("no tab")?;
        if put_away {
            return tab.floats.iter().rev().find(|f| !f.shown()).map(|f| f.id.clone()).ok_or_else(|| "no minimized or hidden floating window".into());
        }
        let pane = tab.focused_pane().ok_or("no pane")?;
        tab.float_of(&pane).map(|f| f.id.clone()).ok_or_else(|| "the focused pane isn't floating".into())
    }

    /// Takes a pane out of the tiled layout (or out of a float it shares) into a
    /// floating window of its own, on top and focused. Returns the window's id.
    pub fn float_pane(&mut self, pane: &str, rect: Option<Rect>) -> Result<String, String> {
        let tab = self.tab_of(pane).ok_or_else(|| format!("no pane {pane:?}"))?;
        if !tab.find(pane).is_some_and(Node::is_pane) {
            return Err(format!("no pane {pane:?}"));
        }
        if let Some(f) = tab.float_of(pane)
            && f.root.panes().len() == 1
        {
            return Err(format!("pane {pane:?} is already floating in {:?}", f.id));
        }
        let machine = self.space_of(pane).and_then(|s| s.machine.clone());
        let id = self.fresh_id_on("f", machine.as_deref());
        let tab = self.tab_of_mut(pane).unwrap();
        let mut node = tab.take(pane).unwrap();
        node.size = None;
        let n = tab.floats.len() as f64;
        let rect = clamp(rect.unwrap_or_else(|| {
            let [x, y, w, h] = default_rect();
            let step = 0.04 * (n % 5.0);
            [x + step, y + step, w, h]
        }));
        if tab.zoomed.as_deref() == Some(pane) {
            tab.zoomed = None;
        }
        tab.settle_zoom();
        tab.floats.push(Floating { id: id.clone(), root: Node::container(id.clone(), Axis::Row, vec![node]), rect, minimized: false, hidden: false, rest: Map::new() });
        tab.focus(pane);
        Ok(id)
    }

    /// Puts a float's panes (or one pane of a float) back into the tiled
    /// layout, beside the last tiled pane focused, keeping their splits.
    pub fn dock(&mut self, id: &str) -> Result<(), String> {
        let tab = self.tab_of(id).ok_or_else(|| format!("no pane or floating window {id:?}"))?;
        let f = tab.float_of(id).ok_or_else(|| format!("{id:?} isn't floating"))?;
        let whole = f.id == id || f.root.panes().len() == 1;
        let (fid, focus) = (f.id.clone(), tab.focused_pane().filter(|p| f.root.find(p).is_some()));
        let target = tab.focused.iter().chain(tab.before.iter().rev()).find(|p| tab.root.find(p).is_some_and(Node::is_pane)).cloned()
            .or_else(|| tab.root.panes().last().map(|n| n.id.clone()));
        let machine = self.space_of(id).and_then(|s| s.machine.clone());
        let container = self.fresh_id_on("s", machine.as_deref());
        let docked_root = self.fresh_id_on("s", machine.as_deref());
        let tab = self.tab_of_mut(id).unwrap();
        let mut node = if whole {
            let root = tab.take(&fid).unwrap();
            match <[Node; 1]>::try_from(root.children().to_vec()) {
                Ok([only]) => only,
                Err(_) => {
                    let mut root = root;
                    root.id = docked_root;
                    root
                }
            }
        } else {
            tab.take(id).unwrap()
        };
        node.size = None;
        let docked = node.panes().first().map(|n| n.id.clone());
        let node_id = node.id.clone();
        let placed = match target {
            Some(t) => tab.root.split(&t, Axis::Row, node, container),
            None => tab.root.children_mut().map(|c| c.push(node)).is_some(),
        };
        if !placed {
            return Err("couldn't dock".into());
        }
        // Equal shares beside the target, not the window's old size.
        if let Some(p) = tab.root.parent_of(&node_id).map(|p| p.id.clone())
            && let Some(n) = tab.root.find_mut(&p)
            && let Some(c) = n.children_mut()
            && c.iter().all(|c| !matches!(c.size, Some(Size::Px { .. })))
        {
            let share = 1.0 / c.len() as f32;
            c.iter_mut().for_each(|c| c.size = Some(Size::Weight { weight: share }));
        }
        if let Some(p) = focus.or(docked) {
            tab.focus(&p);
        }
        tab.settle_zoom();
        tab.refocus();
        Ok(())
    }

    /// Closes a floating window. Returns the terminals that were in it.
    pub fn close_float(&mut self, id: &str) -> Result<Vec<String>, String> {
        let fid = self.float_target(Some(id), false)?;
        let tab = self.tab_of_mut(&fid).unwrap();
        let root = tab.take(&fid).unwrap();
        tab.zoomed = tab.zoomed.take().filter(|z| tab.find(z).is_some());
        tab.before.retain(|p| root.find(p).is_none());
        tab.refocus();
        if tab.panes().is_empty() {
            let id = tab.id.clone();
            self.remove_tab(&id);
        }
        Ok(crate::model::addresses(&root))
    }

    /// Changes one float: `minimized`, `hidden`, `rect`, raised. The focus
    /// leaves a float put out of sight.
    pub fn update_float(&mut self, id: &str, change: impl FnOnce(&mut Floating)) -> Result<(), String> {
        let fid = self.float_target(Some(id), false)?;
        let tab = self.tab_of_mut(&fid).unwrap();
        let f = tab.float_mut(&fid).unwrap();
        change(f);
        f.rect = clamp(f.rect);
        // On top: shown again it is the front window; put away, the next to come back.
        let i = tab.floats.iter().position(|f| f.id == fid).unwrap();
        let f = tab.floats.remove(i);
        tab.floats.push(f);
        tab.refocus();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Content;
    use crate::mirror::Document;
    use serde_json::json;

    fn tab_of_three() -> Model {
        let mut m = Model::default();
        m.add_space("s", "work", "/w", Tab::new("t", "", "p1", "a1"));
        m.split("p1", Axis::Row, "p2", "a2");
        m.split("p2", Axis::Row, "p3", "a3");
        m
    }

    fn tab(m: &Model) -> &Tab {
        m.tab("t").unwrap()
    }

    fn tiled(m: &Model) -> Vec<String> {
        tab(m).root.panes().iter().map(|n| n.id.clone()).collect()
    }

    #[test]
    fn floating_a_pane_takes_it_out_of_the_tiles_and_keeps_its_terminal() {
        let mut m = tab_of_three();
        let f = m.float_pane("p2", None).unwrap();
        assert_eq!(tiled(&m), ["p1", "p3"]);
        let t = tab(&m);
        assert_eq!(t.floats.len(), 1);
        assert_eq!(t.floats[0].id, f);
        assert_eq!(t.floats[0].rect, default_rect());
        assert_eq!(m.address_of("p2").as_deref(), Some("a2"));
        assert_eq!(m.pane_of("a2").as_deref(), Some("p2"));
        assert_eq!(m.tab_of("p2").map(|t| t.id.as_str()), Some("t"));
        assert_eq!(m.focused_pane().as_deref(), Some("p2"));
        assert_eq!(m.all_addresses(), ["a1", "a3", "a2"]);
        // A second one cascades and goes on top.
        let g = m.float_pane("p3", Some([0.9, 0.9, 0.5, 0.05])).unwrap();
        let t = tab(&m);
        assert_eq!(t.floats.iter().map(|f| f.id.clone()).collect::<Vec<_>>(), [f.clone(), g]);
        assert_eq!(t.floats[1].rect, [0.5, 0.9, 0.5, MIN_SIZE], "clamped into the tab");
        assert!(m.float_pane("p2", None).unwrap_err().contains("already floating"));
        assert!(m.float_pane("nope", None).is_err());
        assert!(m.float_pane("t", None).is_err(), "a tab isn't a pane");
    }

    #[test]
    fn floats_hold_splits_and_panes_move_between_them_and_the_tiles() {
        let mut m = tab_of_three();
        let f = m.float_pane("p3", None).unwrap();
        // Split inside the float: the new pane lives there.
        assert!(m.split("p3", Axis::Column, "p4", "a4"));
        assert_eq!(tab(&m).float_of("p4").map(|x| x.id.clone()), Some(f.clone()));
        assert_eq!(tab(&m).floats[0].root.panes().len(), 2);
        assert_eq!(m.focused_pane().as_deref(), Some("p4"));
        // Zoom works per tree: in the float, two panes.
        assert!(m.toggle_zoom("p4"));
        assert_eq!(tab(&m).float_shown(&tab(&m).floats[0]).id, "p4");
        assert!(!m.toggle_zoom("p4"));
        // A tiled pane moves into the float, beside p4.
        assert!(m.move_pane("p2", "p4", Some(crate::layout::Edge::Right)));
        assert_eq!(tiled(&m), ["p1"]);
        assert_eq!(tab(&m).floats[0].root.panes().len(), 3);
        // Swap across: p1 into the float, p4 tiled.
        assert!(m.swap_panes("p1", "p4").is_ok());
        assert_eq!(tiled(&m), ["p4"]);
        assert!(tab(&m).float_of("p1").is_some());
        // A float pane moves back to the tiles.
        assert!(m.move_pane("p1", "p4", Some(crate::layout::Edge::Bottom)));
        assert_eq!(tiled(&m), ["p4", "p1"]);
        for (p, a) in [("p1", "a1"), ("p2", "a2"), ("p3", "a3"), ("p4", "a4")] {
            assert_eq!(m.address_of(p).as_deref(), Some(a));
        }
    }

    #[test]
    fn docking_puts_the_window_back_beside_the_last_tiled_pane_with_its_splits() {
        let mut m = tab_of_three();
        let f = m.float_pane("p3", None).unwrap();
        m.split("p3", Axis::Column, "p4", "a4");
        m.focus_pane("p1");
        m.focus_pane("p4");
        m.dock(&f).unwrap();
        assert!(tab(&m).floats.is_empty());
        assert_eq!(tiled(&m), ["p1", "p3", "p4", "p2"]);
        let parent = tab(&m).root.parent_of("p3").unwrap();
        assert_eq!(parent.axis(), Some(Axis::Column), "its split came with it");
        assert_eq!(m.focused_pane().as_deref(), Some("p4"));
        // One pane of a split float docks alone; the window keeps the other.
        let g = m.float_pane("p2", None).unwrap();
        m.split("p2", Axis::Row, "p5", "a5");
        m.dock("p5").unwrap();
        assert_eq!(tab(&m).float_of("p2").map(|x| x.id.clone()), Some(g.clone()));
        assert!(tab(&m).root.find("p5").is_some());
        // The lone pane of a window docks the window.
        m.dock("p2").unwrap();
        assert!(tab(&m).floats.is_empty());
        assert!(m.dock("p1").unwrap_err().contains("isn't floating"));
    }

    #[test]
    fn minimize_hide_restore_raise_and_focus() {
        let mut m = tab_of_three();
        let f = m.float_pane("p2", None).unwrap();
        let g = m.float_pane("p3", None).unwrap();
        m.focus_pane("p1");
        m.focus_pane("p2");
        assert_eq!(tab(&m).floats.last().unwrap().id, f, "focusing a float's pane raises it");
        m.update_float(&f, |x| x.minimized = true).unwrap();
        assert_eq!(m.focused_pane().as_deref(), Some("p1"), "focus leaves what's out of sight");
        assert_eq!(m.float_target(None, true).unwrap(), f);
        m.update_float(&g, |x| x.hidden = true).unwrap();
        assert_eq!(m.float_target(None, true).unwrap(), g, "the last put away comes back first");
        m.update_float(&g, |x| x.hidden = false).unwrap();
        assert_eq!(tab(&m).floats.last().unwrap().id, g, "shown again: on top");
        // Focusing a pane of a minimized window brings it back.
        m.focus_pane("p2");
        assert!(tab(&m).float_of("p2").unwrap().shown());
        assert_eq!(tab(&m).floats.last().unwrap().id, f);
        m.update_float(&f, |x| x.rect = [-1.0, 0.5, 2.0, f64::NAN]).unwrap();
        assert_eq!(tab(&m).float_of("p2").unwrap().rect, default_rect(), "not a number: the default");
        m.update_float(&f, |x| x.rect = [-1.0, 0.5, 2.0, 0.6]).unwrap();
        assert_eq!(tab(&m).float_of("p2").unwrap().rect, [0.0, 0.4, 1.0, 0.6]);
        assert!(m.float_target(Some("p1"), false).is_err());
        assert_eq!(m.float_target(Some("p2"), false).unwrap(), f);
    }

    #[test]
    fn closing_a_float_or_its_panes() {
        let mut m = tab_of_three();
        let f = m.float_pane("p2", None).unwrap();
        m.split("p2", Axis::Row, "p4", "a4");
        m.focus_pane("p1");
        m.focus_pane("p4");
        assert_eq!(m.close_float(&f).unwrap(), ["a2", "a4"]);
        assert!(tab(&m).floats.is_empty());
        assert_eq!(m.focused_pane().as_deref(), Some("p1"));
        // A float's last pane closing takes the window with it.
        m.float_pane("p3", None).unwrap();
        assert_eq!(m.remove_pane("p3"), (false, false));
        assert!(tab(&m).floats.is_empty());
        // The tiles emptying with windows left: the tab stays, its windows over an empty tiled area.
        let mut m = tab_of_three();
        m.float_pane("p2", None).unwrap();
        m.float_pane("p3", None).unwrap();
        m.focus_pane("p1");
        assert_eq!(m.remove_pane("p1"), (false, false));
        assert!(tiled(&m).is_empty());
        assert_eq!(tab(&m).root.id, "t");
        assert_eq!(tab(&m).floats.len(), 2);
        assert!(m.focused_pane().is_some_and(|p| p == "p2" || p == "p3"), "focus goes to a window");
        assert_eq!(m.remove_pane("p3"), (false, false));
        assert_eq!(m.remove_pane("p2"), (true, true), "the last pane closes the tab");
    }

    /// Review #8 P2: a fresh single-pane tab floats its only pane (no split needed),
    /// and docking it brings it back as the tiled layout.
    #[test]
    fn a_lone_pane_floats_and_docks_back() {
        let mut m = Model::default();
        m.add_space("s", "work", "/w", Tab::new("t", "", "p1", "a1"));
        let f = m.float_pane("p1", None).unwrap();
        assert!(tiled(&m).is_empty());
        assert_eq!(tab(&m).float_of("p1").map(|x| x.id.clone()), Some(f.clone()));
        assert_eq!(m.focused_pane().as_deref(), Some("p1"));
        assert_eq!(m.address_of("p1").as_deref(), Some("a1"));
        // Saved and read back with an empty tiled layout.
        let doc = Document::capture(&m, None);
        let mut other = Model::default();
        doc.replace(&mut other, None);
        crate::mirror::View::capture(&m).apply(&mut other);
        assert_eq!(other.focused_pane().as_deref(), Some("p1"));
        // A split in the window, then one pane moves into the empty tiles' place by docking.
        m.split("p1", Axis::Row, "p2", "a2");
        m.dock("p2").unwrap();
        assert_eq!(tiled(&m), ["p2"]);
        m.dock(&f).unwrap();
        assert_eq!(tiled(&m), ["p2", "p1"]);
        assert!(tab(&m).floats.is_empty());
        // And the last tiled pane may move into a window too.
        let g = m.float_pane("p2", None).unwrap();
        assert!(m.move_pane("p1", "p2", Some(crate::layout::Edge::Bottom)));
        assert!(tiled(&m).is_empty());
        assert_eq!(tab(&m).float_of("p1").map(|x| x.id.clone()), Some(g));
    }

    #[test]
    fn closing_the_only_float_closes_its_tab() {
        let mut m = Model::default();
        m.add_space("s", "work", "/w", Tab::new("t", "", "p1", "a1"));
        m.add_tab("s", Tab::new("other", "", "p2", "a2"));
        m.select_tab("t");
        let f = m.float_pane("p1", None).unwrap();
        assert_eq!(m.close_float(&f).unwrap(), ["a1"]);
        assert!(m.tab("t").is_none());
        assert_eq!(m.focused_pane().as_deref(), Some("p2"));
    }

    /// Review #8 P2: a split inside a shown window is drawn, so directional
    /// commands may act on it; one in a minimized window or zoomed away isn't.
    #[test]
    fn panes_in_shown_windows_count_as_drawn() {
        let mut m = tab_of_three();
        let f = m.float_pane("p3", None).unwrap();
        m.split("p3", Axis::Column, "p4", "a4");
        let t = tab(&m);
        assert!(t.drawn("p1") && t.drawn("p3") && t.drawn("p4"));
        m.update_float(&f, |x| x.minimized = true).unwrap();
        assert!(!tab(&m).drawn("p3"));
        m.update_float(&f, |x| x.minimized = false).unwrap();
        assert!(m.toggle_zoom("p4"));
        assert!(tab(&m).drawn("p4") && !tab(&m).drawn("p3"), "zoomed inside its window");
        assert!(tab(&m).drawn("p1"), "the tiles are not zoomed");
    }

    fn doc_with(floating: Value) -> Value {
        json!({"spaces":[{"id":"s","name":"work","folder":"/w","tabs":[{"id":"t","name":"","root":
            {"id":"t","type":"row","children":[{"id":"p","type":"block","content":{"terminal":"t1"}}]},
            "floating": floating}]}]})
    }

    /// #718's shape: `{pane, rect}`, no id. Read, shown as a window, written back the same.
    #[test]
    fn the_718_shape_reads_and_writes_back_unchanged() {
        let floating = json!([{"pane":{"id":"q","type":"block","content":{"terminal":"t2"}},"rect":[0.2,0.2,0.6,0.6]}]);
        let text = doc_with(floating.clone());
        let read: Document = serde_json::from_value(text.clone()).unwrap();
        for machine in [None, Some("mac")] {
            let mut m = Model::default();
            read.replace(&mut m, machine);
            let q = crate::mirror::qualify("q", machine);
            let t = m.tab(&crate::mirror::qualify("t", machine)).unwrap();
            assert_eq!(t.floats.len(), 1, "{machine:?}");
            assert_eq!(t.floats[0].rect, [0.2, 0.2, 0.6, 0.6]);
            assert_eq!(t.floats[0].id, format!("{q}.float"));
            assert_eq!(m.address_of(&q).as_deref(), Some(crate::mirror::qualify("t2", machine).as_str()));
            assert!(!t.rest.contains_key("floating"), "read, not kept unknown");
            assert_eq!(serde_json::to_value(Document::capture(&m, machine)).unwrap(), text, "{machine:?}");
        }
    }

    #[test]
    fn floats_round_trip_with_splits_order_and_state() {
        let mut m = tab_of_three();
        let f = m.float_pane("p2", Some([0.1, 0.1, 0.3, 0.3])).unwrap();
        m.split("p2", Axis::Column, "p4", "a4");
        let g = m.float_pane("p3", None).unwrap();
        m.update_float(&g, |x| x.minimized = true).unwrap();
        m.update_float(&f, |x| x.hidden = true).unwrap();
        m.tab_mut("t").unwrap().float_mut(&f).unwrap().rest.insert("future".into(), json!(1));
        let doc = Document::capture(&m, None);
        let text = serde_json::to_value(&doc).unwrap();
        let entries = text["spaces"][0]["tabs"][0]["floating"].as_array().unwrap().clone();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["id"], json!(g), "z-order: bottom first");
        assert_eq!(entries[0]["minimized"], true);
        assert_eq!(entries[0]["pane"]["id"], "p3", "a lone pane as itself");
        assert_eq!(entries[1]["hidden"], true);
        assert_eq!(entries[1]["pane"]["type"], "row", "split: the window's own row");
        assert_eq!(entries[1]["pane"]["id"], json!(f));
        assert_eq!(entries[1]["pane"]["children"][0]["type"], "column");
        for machine in [None, Some("mac")] {
            let mut other = Model::default();
            let parsed: Document = serde_json::from_value(text.clone()).unwrap();
            parsed.replace(&mut other, machine);
            assert_eq!(Document::capture(&other, machine), doc, "{machine:?}");
            let t = other.tab(&crate::mirror::qualify("t", machine)).unwrap();
            assert_eq!(t.floats.len(), 2);
            assert_eq!(t.floats[1].root.panes().len(), 2);
            assert_eq!(t.floats[1].rect, [0.1, 0.1, 0.3, 0.3]);
            assert_eq!(t.floats[1].rest["future"], 1);
        }
    }

    /// An older build keeps `floating` as an unknown field; a list this build
    /// can't read stays the same way, untouched.
    #[test]
    fn unreadable_floating_lists_are_kept_as_they_were() {
        for floating in [json!("not a list"), json!([{"rect":[0,0,1,1]}]), json!([{"pane":{"id":"r","type":"row","children":[]}}])] {
            let text = doc_with(floating.clone());
            let read: Document = serde_json::from_value(text.clone()).unwrap();
            let mut m = Model::default();
            read.replace(&mut m, None);
            assert!(m.tab("t").unwrap().floats.is_empty(), "{floating}");
            assert_eq!(serde_json::to_value(Document::capture(&m, None)).unwrap(), text);
        }
        // An older build's document (no floating at all) gets none.
        let mut m = tab_of_three();
        let before = serde_json::to_string(&Document::capture(&m, None)).unwrap();
        assert!(!before.contains("floating"));
        let f = m.float_pane("p2", None).unwrap();
        m.dock(&f).unwrap();
        assert!(!serde_json::to_string(&Document::capture(&m, None)).unwrap().contains("floating"), "docked: nothing left");
    }

    #[test]
    fn focus_and_zoom_in_floats_survive_a_screen_restart() {
        let mut m = tab_of_three();
        m.float_pane("p3", None).unwrap();
        m.split("p3", Axis::Row, "p4", "a4");
        assert!(m.toggle_zoom("p4"));
        let view = crate::mirror::View::capture(&m);
        let doc = Document::capture(&m, None);
        let mut other = Model::default();
        doc.replace(&mut other, None);
        view.apply(&mut other);
        assert_eq!(other.focused_pane().as_deref(), Some("p4"));
        assert_eq!(other.tab("t").unwrap().zoomed.as_deref(), Some("p4"));
    }

    #[test]
    fn mod_panes_float_too() {
        let mut m = tab_of_three();
        m.split_with("p1", Axis::Row, Node::block("v", Content::Mod { name: "markdown".into(), props: json!({}) }));
        m.float_pane("v", None).unwrap();
        assert!(tab(&m).float_of("v").is_some());
        assert_eq!(m.address_of("v"), None);
    }

    #[test]
    fn docking_a_split_float_into_a_column_keeps_all_node_ids_unique() {
        fn collect_ids(node: &Node, out: &mut Vec<String>) {
            out.push(node.id.clone());
            for child in node.children() {
                collect_ids(child, out);
            }
        }
        let mut m = Model::default();
        m.add_space("s", "work", "/w", Tab::new("t", "", "p1", "a1"));
        m.split("p1", Axis::Column, "p2", "a2");
        m.split("p2", Axis::Column, "p3", "a3");
        let f = m.float_pane("p3", None).unwrap();
        m.split("p3", Axis::Row, "p4", "a4");
        m.dock(&f).unwrap();
        let mut ids = Vec::new();
        collect_ids(&tab(&m).root, &mut ids);
        let unique: std::collections::HashSet<&String> = ids.iter().collect();
        assert_eq!(ids.len(), unique.len(), "duplicate node ids after docking split float: {ids:?}");
    }

    #[test]
    fn zoom_clears_when_floating_docking_or_moving_leaves_a_single_pane_tree() {
        // Floating a sibling out of a 2-pane zoomed float clears zoom.
        let mut m = tab_of_three();
        m.float_pane("p3", None).unwrap();
        m.split("p3", Axis::Row, "p4", "a4");
        assert!(m.toggle_zoom("p3"));
        m.float_pane("p4", None).unwrap();
        assert_eq!(tab(&m).zoomed, None, "zoomed float now has 1 pane");

        // Docking a sibling out of a 2-pane zoomed float clears zoom.
        let mut m = tab_of_three();
        m.float_pane("p3", None).unwrap();
        m.split("p3", Axis::Row, "p4", "a4");
        assert!(m.toggle_zoom("p3"));
        m.dock("p4").unwrap();
        assert_eq!(tab(&m).zoomed, None, "docking sibling left 1-pane zoomed float");

        // Moving a sibling out of a 2-pane zoomed tree clears zoom.
        let mut m = tab_of_three();
        m.float_pane("p3", None).unwrap();
        assert!(m.toggle_zoom("p1"));
        assert!(m.move_pane("p2", "p3", Some(crate::layout::Edge::Right)));
        assert_eq!(tab(&m).zoomed, None, "moving sibling left 1-pane zoomed tiled tree");
    }
}
