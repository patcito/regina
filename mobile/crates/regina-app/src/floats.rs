//! Floating windows over a tab, as the old desktop app (0.1.27) kept them.
//!
//! A tab's `floating` list (an unknown key to the layout module, so it round
//! trips) holds one entry per window, bottom first: `{pane, rect}` where `pane`
//! is the window's one pane block or, once it is split, its row or column, and
//! `rect` is `[x, y, width, height]` as fractions of the tab's area. 0.1.27 adds
//! `id` (left out when it is the one a lone pane implies), `minimized` and
//! `hidden`, and any other field of an entry stays as it was.
//!
//! The functions here are pure edits of a [`Tab`]: a window's tree is a row
//! container (`root`), so the pane ops of [`crate::panes`] work in it as they do
//! in the tiled tree, and a lone pane is written back as itself.

use crate::layout::Tab;
use crate::panes::{self, Dir};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `[x, y, width, height]`, fractions of the tab's area.
pub type Rect = [f64; 4];

/// The smallest a window gets, as a fraction of the tab's area.
pub const MIN_SIZE: f64 = 0.1;

/// The key of a tab's list of windows.
pub const KEY: &str = "floating";

/// One floating window.
#[derive(Clone, Debug, PartialEq)]
pub struct Floating {
    /// Also the id of `root`.
    pub id: String,
    /// A row holding the window's panes and splits.
    pub root: Value,
    pub rect: Rect,
    /// In the strip along the bottom of the tab until restored.
    pub minimized: bool,
    /// Out of sight and off the strip until shown.
    pub hidden: bool,
    /// Fields of its entry this build does not read, written back as they were.
    pub rest: Map<String, Value>,
}

impl Floating {
    /// Drawn over the tab.
    pub fn shown(&self) -> bool {
        !self.minimized && !self.hidden
    }

    /// The window's panes: pane id and terminal, in tree order.
    pub fn panes(&self) -> Vec<(String, String)> {
        panes::panes(&self.root)
    }
}

#[derive(Serialize, Deserialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    id: String,
    pane: Value,
    #[serde(default = "default_rect")]
    rect: Rect,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    minimized: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hidden: bool,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// Where a new window opens: centred.
pub fn default_rect() -> Rect {
    [0.2, 0.15, 0.6, 0.6]
}

/// A rect that fits the tab: at least [`MIN_SIZE`] on each side, inside it.
pub fn clamp(r: Rect) -> Rect {
    if r.iter().any(|v| !v.is_finite()) {
        return default_rect();
    }
    let w = r[2].clamp(MIN_SIZE, 1.0);
    let h = r[3].clamp(MIN_SIZE, 1.0);
    [r[0].clamp(0.0, 1.0 - w), r[1].clamp(0.0, 1.0 - h), w, h]
}

/// The id a window holding only `pane` has when its entry names none.
fn implied_id(pane: &str) -> String {
    format!("{pane}.float")
}

/// The windows of a tab, bottom first. Empty when there are none or the list is not one this build reads.
pub fn list(tab: &Tab) -> Vec<Floating> {
    tab.rest.get(KEY).and_then(read).unwrap_or_default()
}

fn read(value: &Value) -> Option<Vec<Floating>> {
    let entries: Vec<Entry> = serde_json::from_value(value.clone()).ok()?;
    let mut out = Vec::new();
    for e in entries {
        let pane_id = panes::node_id(&e.pane).to_string();
        let id = if !e.id.is_empty() {
            e.id
        } else if panes::is_block(&e.pane) {
            implied_id(&pane_id)
        } else {
            pane_id
        };
        let root = if panes::is_block(&e.pane) {
            let mut block = e.pane;
            panes::clear_size(&mut block);
            serde_json::json!({"id": id, "type": "row", "children": [block]})
        } else {
            let mut root = e.pane;
            root["id"] = Value::String(id.clone());
            root
        };
        if id.is_empty() || panes::panes(&root).is_empty() {
            return None;
        }
        out.push(Floating { id, root, rect: clamp(e.rect), minimized: e.minimized, hidden: e.hidden, rest: e.rest });
    }
    Some(out)
}

/// Writes the windows back (a lone pane as itself); an empty list removes the key.
fn store(tab: &mut Tab, floats: &[Floating]) {
    if floats.is_empty() {
        tab.rest.remove(KEY);
        return;
    }
    let entries: Vec<Entry> = floats
        .iter()
        .map(|f| {
            let lone = match panes::node_children(&f.root) {
                [only] if panes::is_block(only) => Some(only),
                _ => None,
            };
            let (pane, id) = match lone {
                Some(p) => {
                    let mut p = p.clone();
                    panes::clear_size(&mut p);
                    let id = if f.id == implied_id(panes::node_id(&p)) { String::new() } else { f.id.clone() };
                    (p, id)
                }
                None => (f.root.clone(), String::new()),
            };
            Entry { id, pane, rect: f.rect, minimized: f.minimized, hidden: f.hidden, rest: f.rest.clone() }
        })
        .collect();
    tab.rest.insert(KEY.into(), serde_json::to_value(entries).unwrap_or(Value::Null));
}

/// Every pane of the tab, the tiled ones first, then each window bottom to top.
pub fn all_panes(tab: &Tab) -> Vec<(String, String)> {
    let mut out = panes::panes(&tab.root);
    for f in list(tab) {
        out.extend(f.panes());
    }
    out
}

/// The window holding a pane (or the window with this id).
pub fn window_of(tab: &Tab, pane_or_float: &str) -> Option<Floating> {
    list(tab).into_iter().find(|f| f.id == pane_or_float || panes::has_pane(&f.root, pane_or_float))
}

/// Runs `edit` on the tree holding `pane` (the tiled one, else a window's) and tidies the windows: one left
/// without a pane goes. Whether `edit` changed anything.
pub fn edit_tree(tab: &mut Tab, pane: &str, edit: impl FnOnce(&mut Value) -> bool) -> bool {
    if panes::has_pane(&tab.root, pane) {
        return edit(&mut tab.root);
    }
    let mut floats = list(tab);
    let Some(at) = floats.iter().position(|f| panes::has_pane(&f.root, pane)) else { return false };
    if !edit(&mut floats[at].root) {
        return false;
    }
    floats.retain(|f| !f.panes().is_empty());
    store(tab, &floats);
    true
}

/// Runs `edit` on the tree whose container has this id (a divider's), anywhere in the tab.
pub fn edit_container(tab: &mut Tab, container: &str, edit: impl FnOnce(&mut Value) -> bool) -> bool {
    if tab.root.get("id").and_then(Value::as_str) == Some(container) || contains_id(&tab.root, container) {
        return edit(&mut tab.root);
    }
    let mut floats = list(tab);
    let Some(at) = floats.iter().position(|f| contains_id(&f.root, container)) else { return false };
    if !edit(&mut floats[at].root) {
        return false;
    }
    store(tab, &floats);
    true
}

fn contains_id(node: &Value, id: &str) -> bool {
    panes::node_id(node) == id || panes::node_children(node).iter().any(|c| contains_id(c, id))
}

/// Takes a pane out of whichever tree holds it. The tiled tree is never replaced, only emptied; a window left empty goes.
pub fn remove_pane(tab: &mut Tab, pane: &str) -> Option<Value> {
    let mut removed = None;
    edit_tree(tab, pane, |root| {
        removed = panes::remove(root, pane);
        removed.is_some()
    });
    removed
}

/// Floats a pane: out of its tree into a window of its own, on top. False when it is not in the tab or
/// already is the only pane of its window.
pub fn float_pane(tab: &mut Tab, pane: &str, rect: Option<Rect>) -> bool {
    if window_of(tab, pane).is_some_and(|f| f.panes().len() == 1) {
        return false;
    }
    let before = tab.clone();
    let Some(mut block) = remove_pane(tab, pane) else { return false };
    panes::clear_size(&mut block);
    let mut floats = list(tab);
    let id = implied_id(pane);
    if floats.iter().any(|f| f.id == id) {
        *tab = before;
        return false;
    }
    // Cascade a window that opens at the default place so they do not sit exactly on one another.
    let rect = rect.map(clamp).unwrap_or_else(|| {
        let shift = 0.04 * (floats.len() % 6) as f64;
        clamp([default_rect()[0] + shift, default_rect()[1] + shift, default_rect()[2], default_rect()[3]])
    });
    let root = serde_json::json!({"id": id, "type": "row", "children": [block]});
    floats.push(Floating { id, root, rect, minimized: false, hidden: false, rest: Map::new() });
    store(tab, &floats);
    true
}

/// Docks a window back into the tiled layout beside `beside` (a tiled pane; else the last tiled pane), keeping
/// its splits; with nothing tiled it becomes the layout. `container` names the wrapper a split of another
/// direction needs. False when there is no such window.
pub fn dock(tab: &mut Tab, float: &str, beside: Option<&str>, container: &str) -> bool {
    let mut floats = list(tab);
    let Some(at) = floats.iter().position(|f| f.id == float || panes::has_pane(&f.root, float)) else { return false };
    let win = floats.remove(at);
    let tiled = panes::panes(&tab.root);
    if tiled.is_empty() {
        let kids = panes::node_children(&win.root).to_vec();
        tab.root["children"] = Value::Array(kids);
    } else {
        let target = beside.filter(|b| tiled.iter().any(|(p, _)| p == b)).map(str::to_string).unwrap_or_else(|| tiled.last().map(|(p, _)| p.clone()).unwrap_or_default());
        let node = match panes::node_children(&win.root) {
            [only] if panes::is_block(only) => {
                let mut b = only.clone();
                panes::clear_size(&mut b);
                b
            }
            _ => win.root.clone(),
        };
        if !panes::insert_beside(&mut tab.root, &target, Dir::Right, &node, container) {
            return false;
        }
    }
    store(tab, &floats);
    true
}

/// Moves a pane beside `target` (a pane of the tab) on the side `edge` names: out of a window into the tiled
/// layout or another window, within a tree, or from the tiled layout into a window. Nothing changes when
/// either pane is missing, they are one, or the edit cannot be made.
pub fn move_pane(tab: &mut Tab, pane: &str, target: &str, edge: Dir, container: &str) -> bool {
    if pane == target || container.is_empty() {
        return false;
    }
    let all = all_panes(tab);
    if !all.iter().any(|(p, _)| p == pane) || !all.iter().any(|(p, _)| p == target) {
        return false;
    }
    let before = tab.clone();
    let Some(mut block) = remove_pane(tab, pane) else { return false };
    panes::clear_size(&mut block);
    let mut done = false;
    edit_tree(tab, target, |root| {
        done = panes::insert_beside(root, target, edge, &block, container);
        done
    });
    if !done {
        *tab = before;
    }
    done
}

/// Changes a window: its rect (clamped), its minimized and hidden marks, and whether it goes on top.
/// Whether anything changed.
pub fn set(tab: &mut Tab, float: &str, rect: Option<Rect>, minimized: Option<bool>, hidden: Option<bool>, raise: bool) -> bool {
    let mut floats = list(tab);
    let Some(at) = floats.iter().position(|f| f.id == float || panes::has_pane(&f.root, float)) else { return false };
    let mut changed = false;
    if let Some(r) = rect.map(clamp) {
        changed |= floats[at].rect != r;
        floats[at].rect = r;
    }
    if let Some(m) = minimized {
        changed |= floats[at].minimized != m;
        floats[at].minimized = m;
    }
    if let Some(h) = hidden {
        changed |= floats[at].hidden != h;
        floats[at].hidden = h;
    }
    if raise && at + 1 != floats.len() {
        let w = floats.remove(at);
        floats.push(w);
        changed = true;
    }
    if changed {
        store(tab, &floats);
    }
    changed
}

/// Closes a window, handing back the terminals that were in it. None when there is no such window.
pub fn close(tab: &mut Tab, float: &str) -> Option<Vec<String>> {
    let mut floats = list(tab);
    let at = floats.iter().position(|f| f.id == float || panes::has_pane(&f.root, float))?;
    let win = floats.remove(at);
    store(tab, &floats);
    Some(win.panes().into_iter().map(|(_, t)| t).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tab() -> Tab {
        let mut t = Tab::new("tb", "p1", "t1");
        assert!(panes::split(&mut t.root, "p1", panes::Axis::Row, "p2", "t2", "s1"));
        assert!(panes::split(&mut t.root, "p2", panes::Axis::Column, "p3", "t3", "s2"));
        t
    }

    fn tiled(t: &Tab) -> Vec<String> {
        panes::panes(&t.root).into_iter().map(|(p, _)| p).collect()
    }

    fn floating(t: &Tab) -> Vec<String> {
        list(t).iter().flat_map(|f| f.panes().into_iter().map(|(p, _)| p)).collect()
    }

    #[test]
    fn a_pane_floats_into_a_window_and_docks_back_beside_the_last_pane() {
        let mut t = tab();
        assert!(float_pane(&mut t, "p2", None));
        assert_eq!(tiled(&t), ["p1", "p3"]);
        assert_eq!(floating(&t), ["p2"]);
        // A lone pane is written as itself, with no id (the id its pane implies), as 0.1.27 did.
        let entry = &t.rest[KEY][0];
        assert_eq!(entry["pane"]["id"], "p2");
        assert!(entry.get("id").is_none(), "{entry}");
        assert!(!float_pane(&mut t, "p2", None), "already a window of its own");
        assert!(dock(&mut t, "p2.float", None, "s9"));
        assert_eq!(tiled(&t), ["p1", "p3", "p2"]);
        assert!(!t.rest.contains_key(KEY), "no windows: no key");
        assert!(!dock(&mut t, "p2.float", None, "s9"));
    }

    #[test]
    fn every_pane_can_float_and_the_tab_keeps_its_terminals() {
        let mut t = tab();
        for p in ["p1", "p2", "p3"] {
            assert!(float_pane(&mut t, p, None), "{p}");
        }
        assert!(tiled(&t).is_empty());
        assert_eq!(t.terminals(), ["t1", "t2", "t3"]);
        assert!(t.has_blocks());
        // The windows cascade, none on top of another.
        let rects: Vec<Rect> = list(&t).iter().map(|f| f.rect).collect();
        assert!(rects[0] != rects[1] && rects[1] != rects[2], "{rects:?}");
        // Docking into an empty layout makes the window the layout.
        assert!(dock(&mut t, "p3", None, "s9"));
        assert_eq!(tiled(&t), ["p3"]);
        assert!(dock(&mut t, "p1", Some("p3"), "s8"));
        assert_eq!(tiled(&t), ["p3", "p1"]);
    }

    #[test]
    fn a_window_keeps_its_own_splits_and_docks_whole() {
        let mut t = tab();
        assert!(float_pane(&mut t, "p3", None));
        // A pane split inside the window, through the tree edit the pane ops use.
        assert!(edit_tree(&mut t, "p3", |root| panes::split(root, "p3", panes::Axis::Row, "p4", "t4", "s3")));
        assert_eq!(floating(&t), ["p3", "p4"]);
        assert!(t.rest[KEY][0]["pane"]["children"].is_array(), "a split window is written as its container");
        assert!(dock(&mut t, "p4", Some("p1"), "s4"));
        assert_eq!(tiled(&t), ["p1", "p3", "p4", "p2"], "the window's panes land together after p1");
        assert!(list(&t).is_empty());
    }

    #[test]
    fn move_pane_goes_beside_a_target_in_any_tree() {
        let mut t = tab();
        // Within the tiled tree: p3 to the left of p1.
        assert!(move_pane(&mut t, "p3", "p1", Dir::Left, "m1"));
        assert_eq!(tiled(&t), ["p3", "p1", "p2"]);
        // Into a window, below its pane.
        assert!(float_pane(&mut t, "p2", None));
        assert!(move_pane(&mut t, "p1", "p2", Dir::Down, "m2"));
        assert_eq!(tiled(&t), ["p3"]);
        assert_eq!(floating(&t), ["p2", "p1"]);
        // Out of a window onto the tiled tree: p2 above p3.
        assert!(move_pane(&mut t, "p2", "p3", Dir::Up, "m3"));
        assert_eq!(tiled(&t), ["p2", "p3"]);
        assert_eq!(floating(&t), ["p1"]);
        // Out of the last window: it goes with its last pane.
        assert!(move_pane(&mut t, "p1", "p3", Dir::Right, "m4"));
        assert!(list(&t).is_empty());
        assert_eq!(t.terminals().len(), 3);
        // Refusals change nothing.
        let same = t.clone();
        assert!(!move_pane(&mut t, "p1", "p1", Dir::Left, "m5"));
        assert!(!move_pane(&mut t, "nope", "p1", Dir::Left, "m5"));
        assert!(!move_pane(&mut t, "p1", "nope", Dir::Left, "m5"));
        assert!(!move_pane(&mut t, "p1", "p2", Dir::Left, "tb"), "a taken container id");
        assert_eq!(t, same);
    }

    #[test]
    fn set_moves_resizes_clamps_raises_and_puts_away() {
        let mut t = tab();
        assert!(float_pane(&mut t, "p1", Some([0.1, 0.1, 0.3, 0.3])));
        assert!(float_pane(&mut t, "p2", Some([0.5, 0.5, 0.3, 0.3])));
        assert_eq!(list(&t)[0].id, "p1.float");
        assert!(set(&mut t, "p1", None, None, None, true));
        assert_eq!(list(&t).last().unwrap().id, "p1.float", "raised: last is on top");
        assert!(!set(&mut t, "p1", None, None, None, true), "already on top");
        assert!(set(&mut t, "p1", Some([2.0, -1.0, 0.01, 5.0]), None, None, false));
        let r = list(&t).last().unwrap().rect;
        assert!(r[0] >= 0.0 && r[0] + r[2] <= 1.0 && r[1] >= 0.0 && r[1] + r[3] <= 1.0 && r[2] >= MIN_SIZE, "{r:?}");
        assert!(set(&mut t, "p2", None, Some(true), None, false));
        assert!(list(&t).iter().any(|f| f.id == "p2.float" && f.minimized && !f.shown()));
        assert!(!set(&mut t, "p2", None, Some(true), None, false), "no change");
        assert!(set(&mut t, "p2", None, Some(false), Some(true), true));
        assert!(!set(&mut t, "nope", None, Some(true), None, false));
        assert_eq!(close(&mut t, "p2").unwrap(), ["t2"]);
        assert_eq!(close(&mut t, "p2"), None);
    }

    #[test]
    fn fields_this_build_does_not_read_survive_and_an_unreadable_list_is_left_alone() {
        let mut t = tab();
        assert!(float_pane(&mut t, "p2", None));
        t.rest.get_mut(KEY).unwrap()[0]["opacity"] = json!(0.5);
        assert!(set(&mut t, "p2", Some([0.3, 0.3, 0.4, 0.4]), None, None, false));
        assert_eq!(t.rest[KEY][0]["opacity"], json!(0.5));
        let mut odd = tab();
        odd.rest.insert(KEY.into(), json!("not a list"));
        assert!(list(&odd).is_empty());
        assert!(!set(&mut odd, "p2", None, Some(true), None, false));
        assert_eq!(odd.rest[KEY], json!("not a list"));
    }

    #[test]
    fn a_window_written_by_the_old_app_is_read_with_its_implied_id() {
        let mut t = tab();
        t.rest.insert(KEY.into(), json!([{"pane": {"id": "pz", "type": "block", "content": {"terminal": "tz"}}, "rect": [0.2, 0.1, 0.5, 0.5]}]));
        let l = list(&t);
        assert_eq!((l[0].id.as_str(), l[0].rect), ("pz.float", [0.2, 0.1, 0.5, 0.5]));
        assert_eq!(t.terminals(), ["t1", "t2", "t3", "tz"]);
        assert!(edit_tree(&mut t, "pz", |root| panes::set_title(root, "pz", "logs")));
        assert_eq!(list(&t)[0].root["children"][0]["title"], "logs");
    }
}
