//! The pane tree of a tab, exactly as the old desktop app (0.1.27) wrote it, kept
//! as a raw `serde_json::Value` so every key this module does not know survives
//! every operation untouched.
//!
//! A node is a `block` (a pane when `content.terminal` is a non-empty string), a
//! `row` (children left to right), a `column` (children top to bottom) or a
//! `stack` (only one child shown). The ops here are pure tree edits plus the
//! layout maths the view needs: where each pane sits in the unit square, where
//! the draggable borders are, and which weights a drag or a keyboard resize
//! turns into.

use serde_json::Value;

/// Tolerance for the geometry comparisons (`neighbor`, tiling checks).
const EPS: f64 = 1e-9;

/// The axis of a row or a column container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Row,
    Column,
}

impl Axis {
    /// The tree's `type` name for this axis.
    fn kind(self) -> &'static str {
        match self {
            Axis::Row => "row",
            Axis::Column => "column",
        }
    }

    /// How the axis takes its extent out of a rect.
    fn span(self, rect: Rect) -> f64 {
        match self {
            Axis::Row => rect.w,
            Axis::Column => rect.h,
        }
    }
}

/// A direction, for focus moves, swaps and resizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    /// Reads a direction: `left` `right` `up` `down`, also `top` for up and
    /// `bottom` for down, in any case.
    pub fn parse(s: &str) -> Option<Dir> {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Dir::Left),
            "right" => Some(Dir::Right),
            "up" | "top" => Some(Dir::Up),
            "down" | "bottom" => Some(Dir::Down),
            _ => None,
        }
    }

    /// Whether the direction runs along a row (left or right).
    fn horizontal(self) -> bool {
        matches!(self, Dir::Left | Dir::Right)
    }

    /// Whether the direction is right or down (the positive way of its axis).
    fn forward(self) -> bool {
        matches!(self, Dir::Right | Dir::Down)
    }
}

/// A rectangle in the unit square: fractions of the whole area, 0..1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// The whole area.
    fn unit() -> Rect {
        Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }
    }
}

/// One pane of the layout: its tree id, its terminal, and where it sits.
#[derive(Clone, Debug, PartialEq)]
pub struct Leaf {
    pub pane: String,
    pub terminal: String,
    pub rect: Rect,
}

/// A draggable border between two siblings of one container.
#[derive(Clone, Debug, PartialEq)]
pub struct Divider {
    /// Id of the row or column holding the border.
    pub container: String,
    /// Between the laid-out child `index` and `index + 1`.
    pub index: usize,
    /// The container's axis: a row gives a vertical line.
    pub axis: Axis,
    /// The line itself: zero width for a row, zero height for a column.
    pub rect: Rect,
    /// The container's size along `axis`, to turn a pixel drag into a weight move.
    pub extent: f64,
}

/// Everything the view draws for one tab.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Layout {
    pub leaves: Vec<Leaf>,
    pub dividers: Vec<Divider>,
}

// ---------------------------------------------------------------- node access

/// The node's `id`, when it has one.
fn id_of(node: &Value) -> Option<&str> {
    node.get("id").and_then(Value::as_str)
}

/// The node's `type`.
fn kind_of(node: &Value) -> Option<&str> {
    node.get("type").and_then(Value::as_str)
}

/// The node's children, empty when it has none.
fn children_of(node: &Value) -> &[Value] {
    node.get("children").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// The node's children for mutation, when it has an array.
fn children_mut(node: &mut Value) -> Option<&mut Vec<Value>> {
    node.get_mut("children").and_then(Value::as_array_mut)
}

/// The pane's terminal: `content.terminal`, non-empty.
fn terminal_of(node: &Value) -> Option<&str> {
    let terminal = node.get("content")?.get("terminal")?.as_str()?;
    if terminal.is_empty() {
        None
    } else {
        Some(terminal)
    }
}

/// Whether the node is a pane: a block with a terminal.
fn is_pane(node: &Value) -> bool {
    kind_of(node) == Some("block") && terminal_of(node).is_some()
}

/// Whether the node takes no area.
fn is_hidden(node: &Value) -> bool {
    node.get("hidden").and_then(Value::as_bool).unwrap_or(false)
}

/// Whether the kind is a container of panes.
fn is_container(node: &Value) -> bool {
    matches!(kind_of(node), Some("row") | Some("column") | Some("stack"))
}

/// Whether the kind lays its children out along an axis.
fn is_split(node: &Value) -> bool {
    matches!(kind_of(node), Some("row") | Some("column"))
}

/// The weight a child takes: `size.weight`, else 1.0 for a missing or `px` size.
fn weight_of(node: &Value) -> f64 {
    let Some(weight) = node.get("size").and_then(|s| s.get("weight")).and_then(Value::as_f64) else {
        return 1.0;
    };
    if weight.is_finite() && weight >= 0.0 {
        weight
    } else {
        1.0
    }
}

/// A node's size is fixed in px (the old app keeps those out of every share-out).
fn is_px(node: &Value) -> bool {
    node.get("size").and_then(|s| s.get("px")).is_some()
}

/// Writes `{"weight": w}` on a node, replacing any `px` size.
fn set_weight(node: &mut Value, weight: f64) {
    if let Some(object) = node.as_object_mut() {
        object.insert("size".to_string(), serde_json::json!({ "weight": weight }));
    }
}

/// Writes or clears a node's `size`.
fn set_size(node: &mut Value, size: Option<Value>) {
    let Some(object) = node.as_object_mut() else { return };
    match size {
        Some(size) => object.insert("size".to_string(), size),
        None => object.remove("size"),
    };
}

/// The child a stack shows: its `active` id when that one can be seen, else the
/// first non-hidden child.
fn stack_shown(node: &Value) -> Option<&Value> {
    let kids = children_of(node);
    if let Some(active) = node.get("active").and_then(Value::as_str) {
        if let Some(child) = kids.iter().find(|c| id_of(c) == Some(active) && !is_hidden(c)) {
            return Some(child);
        }
    }
    kids.iter().find(|c| !is_hidden(c))
}

/// How many panes a node shows: 0 for a mod block, a hidden node or an empty container.
fn shown_panes(node: &Value) -> usize {
    if is_hidden(node) {
        return 0;
    }
    if is_pane(node) {
        return 1;
    }
    match kind_of(node) {
        Some("row") | Some("column") => children_of(node).iter().map(shown_panes).sum(),
        Some("stack") => stack_shown(node).map(shown_panes).unwrap_or(0),
        _ => 0,
    }
}

/// Finds a node by id anywhere in the tree, hidden ones included.
fn find_by_id<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
    if id_of(node) == Some(id) {
        return Some(node);
    }
    children_of(node).iter().find_map(|child| find_by_id(child, id))
}

/// The child indices leading from a node to the node with `id`, the root itself
/// giving an empty path.
fn find_path(node: &Value, id: &str) -> Option<Vec<usize>> {
    if id_of(node) == Some(id) {
        return Some(Vec::new());
    }
    find_child_path(node, id)
}

/// The child indices leading from the root's children down to `id`.
fn find_child_path(node: &Value, id: &str) -> Option<Vec<usize>> {
    for (index, child) in children_of(node).iter().enumerate() {
        if id_of(child) == Some(id) {
            return Some(vec![index]);
        }
        if let Some(mut path) = find_child_path(child, id) {
            path.insert(0, index);
            return Some(path);
        }
    }
    None
}

/// The path to the pane `id`, when that node is a pane.
fn pane_path(root: &Value, id: &str) -> Option<Vec<usize>> {
    let path = find_path(root, id)?;
    if !is_pane(node_at(root, &path)?) {
        return None;
    }
    Some(path)
}

/// The node at a path of child indices.
fn node_at<'a>(node: &'a Value, path: &[usize]) -> Option<&'a Value> {
    let mut current = node;
    for &index in path {
        current = children_of(current).get(index)?;
    }
    Some(current)
}

/// The node at a path of child indices, for mutation.
fn node_at_mut<'a>(node: &'a mut Value, path: &[usize]) -> Option<&'a mut Value> {
    let Some((&first, rest)) = path.split_first() else { return Some(node) };
    let child = children_mut(node)?.get_mut(first)?;
    node_at_mut(child, rest)
}

/// The pane's terminal, wherever it sits.
fn pane_terminal(root: &Value, id: &str) -> Option<String> {
    let path = pane_path(root, id)?;
    Some(terminal_of(node_at(root, &path)?)?.to_string())
}

// --------------------------------------------------------------------- layout

/// What one walk of the tree collects.
struct Walk {
    leaves: Vec<Leaf>,
    dividers: Vec<Divider>,
    rects: Vec<(String, Rect)>,
}

/// Places a node in `rect`, its children after it.
fn walk_node(node: &Value, rect: Rect, out: &mut Walk) {
    if is_hidden(node) {
        return;
    }
    if let Some(id) = id_of(node) {
        out.rects.push((id.to_string(), rect));
    }
    if is_pane(node) {
        out.leaves.push(Leaf {
            pane: id_of(node).unwrap_or("").to_string(),
            terminal: terminal_of(node).unwrap_or("").to_string(),
            rect,
        });
        return;
    }
    match kind_of(node) {
        Some("row") | Some("column") => {
            let axis = if kind_of(node) == Some("row") { Axis::Row } else { Axis::Column };
            let kids: Vec<&Value> = children_of(node).iter().filter(|c| shown_panes(c) > 0).collect();
            if kids.is_empty() {
                return;
            }
            let mut weights: Vec<f64> = kids.iter().map(|c| weight_of(c)).collect();
            if !(weights.iter().sum::<f64>() > 0.0) {
                for weight in weights.iter_mut() {
                    *weight = 1.0;
                }
            }
            let total: f64 = weights.iter().sum();
            let extent = axis.span(rect);
            let start = match axis {
                Axis::Row => rect.x,
                Axis::Column => rect.y,
            };
            let mut bounds = Vec::with_capacity(kids.len() + 1);
            let mut sum = 0.0;
            bounds.push(0.0);
            for weight in &weights {
                sum += *weight;
                bounds.push(sum / total);
            }
            if let Some(last) = bounds.last_mut() {
                *last = 1.0;
            }
            let container = id_of(node).unwrap_or("").to_string();
            for index in 0..kids.len() {
                let from = start + extent * bounds[index];
                let to = start + extent * bounds[index + 1];
                let child = match axis {
                    Axis::Row => Rect { x: from, y: rect.y, w: to - from, h: rect.h },
                    Axis::Column => Rect { x: rect.x, y: from, w: rect.w, h: to - from },
                };
                walk_node(kids[index], child, out);
                if index + 1 < kids.len() {
                    let line = match axis {
                        Axis::Row => Rect { x: to, y: rect.y, w: 0.0, h: rect.h },
                        Axis::Column => Rect { x: rect.x, y: to, w: rect.w, h: 0.0 },
                    };
                    out.dividers.push(Divider { container: container.clone(), index, axis, rect: line, extent });
                }
            }
        }
        Some("stack") => {
            if let Some(shown) = stack_shown(node) {
                walk_node(shown, rect, out);
            }
        }
        _ => {}
    }
}

/// Lays the tree out in the unit square, one leaf per visible pane.
pub fn layout(root: &Value, zoomed: Option<&str>) -> Layout {
    if let Some(pane) = zoomed {
        if let Some(terminal) = pane_terminal(root, pane) {
            let rect = Rect::unit();
            return Layout { leaves: vec![Leaf { pane: pane.to_string(), terminal, rect }], dividers: Vec::new() };
        }
    }
    let mut walk = Walk { leaves: Vec::new(), dividers: Vec::new(), rects: Vec::new() };
    walk_node(root, Rect::unit(), &mut walk);
    Layout { leaves: walk.leaves, dividers: walk.dividers }
}

/// Every node's rect by id, for lookups outside the returned layout.
fn rects_of(root: &Value) -> Vec<(String, Rect)> {
    let mut walk = Walk { leaves: Vec::new(), dividers: Vec::new(), rects: Vec::new() };
    walk_node(root, Rect::unit(), &mut walk);
    walk.rects
}

// ---------------------------------------------------------------------- panes

/// Appends the panes a node shows, in tree order.
fn collect_panes(node: &Value, out: &mut Vec<(String, String)>) {
    if is_hidden(node) {
        return;
    }
    if is_pane(node) {
        out.push((id_of(node).unwrap_or("").to_string(), terminal_of(node).unwrap_or("").to_string()));
        return;
    }
    match kind_of(node) {
        Some("row") | Some("column") => {
            for child in children_of(node) {
                collect_panes(child, out);
            }
        }
        Some("stack") => {
            if let Some(shown) = stack_shown(node) {
                collect_panes(shown, out);
            }
        }
        _ => {}
    }
}

/// Panes (pane id, terminal) in tree order, hidden nodes skipped, a stack
/// showing only its shown child.
pub fn panes(root: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    collect_panes(root, &mut out);
    out
}

/// Appends every terminal of the tree, hidden and unshown ones included.
fn collect_terminals(node: &Value, out: &mut Vec<String>) {
    if is_pane(node) {
        if let Some(terminal) = terminal_of(node) {
            out.push(terminal.to_string());
        }
    }
    for child in children_of(node) {
        collect_terminals(child, out);
    }
}

/// Every terminal in the tree, in tree order, including hidden panes and the
/// unshown children of a stack (for closing a tab).
pub fn all_terminals(root: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect_terminals(root, &mut out);
    out
}

/// Every pane id in tree order, hidden ones and unshown stack children included.
fn all_pane_ids(node: &Value, out: &mut Vec<String>) {
    if is_pane(node) {
        out.push(id_of(node).unwrap_or("").to_string());
        return;
    }
    for child in children_of(node) {
        all_pane_ids(child, out);
    }
}

// ---------------------------------------------------------------------- split

/// Inserts `new_block` after `target` under whatever container holds it.
fn split_in(node: &mut Value, target: &str, axis: Axis, new_block: &Value, container: &str, before: bool) -> bool {
    let kind = match kind_of(node) {
        Some(kind) => kind.to_string(),
        None => return false,
    };
    if !is_container(node) {
        return false;
    }
    let Some(children) = children_mut(node) else { return false };
    if let Some(index) = children.iter().position(|c| id_of(c) == Some(target) && is_pane(c)) {
        if kind == axis.kind() {
            // As the old app did: a pane fixed in px keeps its px and the new one takes half of 1.
            let half = weight_of(&children[index]) / 2.0;
            if !is_px(&children[index]) {
                set_weight(&mut children[index], half);
            }
            let mut block = new_block.clone();
            set_weight(&mut block, half);
            children.insert(if before { index } else { index + 1 }, block);
        } else {
            let mut old = std::mem::replace(&mut children[index], Value::Null);
            let size = old.as_object_mut().and_then(|object| object.remove("size"));
            let mut wrapper = serde_json::json!({
                "id": container,
                "type": axis.kind(),
                "children": if before { vec![new_block.clone(), old] } else { vec![old, new_block.clone()] },
            });
            if let Some(size) = size {
                wrapper["size"] = size;
            }
            children[index] = wrapper;
        }
        return true;
    }
    // The target is deeper: the first child that holds it does the edit.
    for child in children.iter_mut() {
        if split_in(child, target, axis, new_block, container, before) {
            return true;
        }
    }
    false
}

/// Puts a new pane after `target` along `axis`, splitting the target's share in
/// halves, or wrapping the target when the container runs the other way.
pub fn split(root: &mut Value, target: &str, axis: Axis, new_pane: &str, terminal: &str, container: &str) -> bool {
    if new_pane.is_empty() || terminal.is_empty() || container.is_empty() {
        return false;
    }
    if pane_terminal(root, target).is_none() {
        return false;
    }
    if find_by_id(root, new_pane).is_some() || find_by_id(root, container).is_some() {
        return false;
    }
    let block = serde_json::json!({
        "id": new_pane,
        "type": "block",
        "content": { "terminal": terminal },
    });
    split_in(root, target, axis, &block, container, false)
}

/// Puts `node` (a block, or a whole row or column that keeps its splits) beside `target` on the side `edge`
/// names (`Left` and `Up` before it, `Right` and `Down` after), splitting the target's share in halves, or
/// wrapping the target in `container` when its container runs the other way. False when the target is not
/// a pane of the tree or an id the node brings is already in it.
pub fn insert_beside(root: &mut Value, target: &str, edge: Dir, node: &Value, container: &str) -> bool {
    if container.is_empty() || pane_terminal(root, target).is_none() || find_by_id(root, container).is_some() {
        return false;
    }
    let mut ids = Vec::new();
    all_ids(node, &mut ids);
    if ids.iter().any(|id| find_by_id(root, id).is_some()) {
        return false;
    }
    let axis = if edge.horizontal() { Axis::Row } else { Axis::Column };
    split_in(root, target, axis, node, container, !edge.forward())
}

/// Whether `root` has a pane (a block with a terminal) of this id.
pub fn has_pane(root: &Value, id: &str) -> bool {
    pane_path(root, id).is_some()
}

/// Whether the tree has a node (a container or a pane) with this id.
pub fn has_container(root: &Value, id: &str) -> bool {
    find_by_id(root, id).is_some()
}

/// Whether the node is a pane block.
pub fn is_block(node: &Value) -> bool {
    is_pane(node)
}

/// The node's id, or `""`.
pub fn node_id(node: &Value) -> &str {
    id_of(node).unwrap_or("")
}

/// The node's children (none for a block).
pub fn node_children(node: &Value) -> &[Value] {
    children_of(node)
}

/// A node's `size` taken away (a pane moved out of its place keeps no px share of the old one).
pub fn clear_size(node: &mut Value) {
    set_size(node, None);
}

/// Every id of a subtree, containers and panes.
fn all_ids(node: &Value, out: &mut Vec<String>) {
    if let Some(id) = id_of(node) {
        out.push(id.to_string());
    }
    for child in children_of(node) {
        all_ids(child, out);
    }
}

// --------------------------------------------------------------------- remove

/// Takes the pane out of whatever container holds it, handing its weight to the
/// sibling before it (else the one after).
fn remove_in(node: &mut Value, pane: &str) -> Option<Value> {
    let children = children_mut(node)?;
    if let Some(index) = children.iter().position(|c| id_of(c) == Some(pane) && is_pane(c)) {
        let removed = children.remove(index);
        // A share fixed in px (either side) is not handed on.
        if !children.is_empty() && !is_px(&removed) {
            let heir = if index > 0 { index - 1 } else { 0 };
            if !is_px(&children[heir]) {
                let weight = weight_of(&children[heir]) + weight_of(&removed);
                set_weight(&mut children[heir], weight);
            }
        }
        return Some(removed);
    }
    children.iter_mut().find_map(|child| remove_in(child, pane))
}

/// Drops empty containers and replaces a row or column left with one child by
/// that child, which takes the container's `size`. `None` keeps the node.
fn normalize(node: &mut Value, is_root: bool) -> Option<Value> {
    let kind = match kind_of(node) {
        Some(kind) => kind.to_string(),
        None => return None,
    };
    if !is_container(node) {
        return None;
    }
    let mut only: Option<Value> = None;
    {
        let Some(children) = children_mut(node) else { return None };
        let mut index = 0;
        while index < children.len() {
            match normalize(&mut children[index], false) {
                Some(replacement) if replacement.is_null() => {
                    children.remove(index);
                }
                Some(replacement) => {
                    children[index] = replacement;
                    index += 1;
                }
                None => index += 1,
            }
        }
        if !is_root {
            if children.is_empty() {
                return Some(Value::Null);
            }
            if kind != "stack" && children.len() == 1 {
                only = Some(children.remove(0));
            }
        }
    }
    let mut survivor = only?;
    if let Some(size) = node.as_object_mut().and_then(|object| object.remove("size")) {
        set_size(&mut survivor, Some(size));
    }
    Some(survivor)
}

/// Removes a pane, giving its weight to the neighbour before it (else after) and
/// tidying the containers left behind. The root is never replaced, only emptied.
pub fn remove(root: &mut Value, pane: &str) -> Option<Value> {
    let removed = remove_in(root, pane)?;
    normalize(root, true);
    Some(removed)
}

// ----------------------------------------------------------------------- swap

/// Swaps two panes' places, each place keeping its own `size`, guarded by the
/// order the panes had when the edit was made.
pub fn swap(root: &mut Value, a: &str, b: &str, a_first: bool) -> bool {
    if a == b {
        return false;
    }
    let (Some(path_a), Some(path_b)) = (pane_path(root, a), pane_path(root, b)) else { return false };
    let mut order = Vec::new();
    all_pane_ids(root, &mut order);
    let (Some(pos_a), Some(pos_b)) = (order.iter().position(|id| id == a), order.iter().position(|id| id == b)) else {
        return false;
    };
    if a_first != (pos_a < pos_b) {
        return false;
    }
    let (Some(node_a), Some(node_b)) = (node_at(root, &path_a).cloned(), node_at(root, &path_b).cloned()) else {
        return false;
    };
    let size_a = node_a.get("size").cloned();
    let size_b = node_b.get("size").cloned();
    // Each place keeps the size it had, everything else of the block moves.
    let mut placed_b = node_b;
    let mut placed_a = node_a;
    set_size(&mut placed_b, size_a);
    set_size(&mut placed_a, size_b);
    if let Some(slot) = node_at_mut(root, &path_a) {
        *slot = placed_b;
    }
    if let Some(slot) = node_at_mut(root, &path_b) {
        *slot = placed_a;
    }
    true
}

// ---------------------------------------------------------------------- title

/// The name the person gave a pane (its `title` key), or `""`.
pub fn title_of(root: &Value, pane: &str) -> String {
    pane_path(root, pane)
        .and_then(|path| node_at(root, &path))
        .and_then(|node| node.get("title"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Names a pane (trimmed; an empty name removes it again, as 0.1.27's `pane.rename`).
/// Whether the tree changed: naming it what it already is does not.
pub fn set_title(root: &mut Value, pane: &str, title: &str) -> bool {
    let Some(path) = pane_path(root, pane) else { return false };
    let title = title.trim();
    if title_of(root, pane) == title {
        return false;
    }
    let Some(object) = node_at_mut(root, &path).and_then(Value::as_object_mut) else { return false };
    if title.is_empty() {
        object.remove("title");
    } else {
        object.insert("title".into(), Value::String(title.to_string()));
    }
    true
}

// ----------------------------------------------------------------- set_weights

/// Sets the weights of a container's children by child id: unknown ids are
/// ignored, a negative or non-finite weight refuses the whole call.
pub fn set_weights(root: &mut Value, container: &str, weights: &[(String, f64)]) -> bool {
    if weights.iter().any(|(_, weight)| !weight.is_finite() || *weight < 0.0) {
        return false;
    }
    let Some(path) = find_path(root, container) else { return false };
    let Some(node) = node_at_mut(root, &path) else { return false };
    if !is_container(node) {
        return false;
    }
    let Some(children) = children_mut(node) else { return false };
    let mut changed = false;
    for (id, weight) in weights {
        let Some(child) = children.iter_mut().find(|c| id_of(c) == Some(id.as_str())) else { continue };
        let wanted = serde_json::json!({ "weight": weight });
        if child.get("size") != Some(&wanted) {
            set_size(child, Some(wanted));
            changed = true;
        }
    }
    changed
}

// --------------------------------------------------------------- drag_divider

/// The indices of the children that take area, which is what a divider counts.
fn laid_out(node: &Value) -> Vec<usize> {
    children_of(node)
        .iter()
        .enumerate()
        .filter(|(_, child)| shown_panes(child) > 0)
        .map(|(index, _)| index)
        .collect()
}

/// The new weights of the two children either side of a dragged border: the pair
/// keeps its sum and neither goes below `min_share` of the container's weight.
pub fn drag_divider(root: &Value, container: &str, index: usize, delta: f64, min_share: f64) -> Option<Vec<(String, f64)>> {
    if !delta.is_finite() {
        return None;
    }
    let node = find_by_id(root, container)?;
    if !is_split(node) {
        return None;
    }
    let kids: Vec<&Value> = children_of(node).iter().filter(|c| shown_panes(c) > 0).collect();
    if index + 1 >= kids.len() {
        return None;
    }
    let total: f64 = kids.iter().map(|c| weight_of(c)).sum();
    if !(total > 0.0) {
        return None;
    }
    let before = weight_of(kids[index]);
    let after = weight_of(kids[index + 1]);
    let pair = before + after;
    let floor = min_share.max(0.0) * total;
    if floor > pair - floor {
        return None;
    }
    let wanted = (before + delta * total).clamp(floor, pair - floor);
    if (wanted - before).abs() <= 1e-12 {
        return None;
    }
    Some(vec![
        (id_of(kids[index]).unwrap_or("").to_string(), wanted),
        (id_of(kids[index + 1]).unwrap_or("").to_string(), pair - wanted),
    ])
}

// ------------------------------------------------------------------- neighbor

/// How much two rects share on the axis: their vertical span, or their horizontal one.
fn overlap(a: Rect, b: Rect, vertical: bool) -> f64 {
    if vertical {
        (a.y + a.h).min(b.y + b.h) - a.y.max(b.y)
    } else {
        (a.x + a.w).min(b.x + b.w) - a.x.max(b.x)
    }
}

/// The pane in direction `dir` of `from`: the nearest edge beyond it among the
/// leaves overlapping it on the other axis, ties by larger overlap then tree order.
pub fn neighbor(leaves: &[Leaf], from: &str, dir: Dir) -> Option<String> {
    let start = leaves.iter().find(|leaf| leaf.pane == from)?.rect;
    // Left and right look for a vertical overlap, up and down for a horizontal one.
    let vertical = dir.horizontal();
    let mut best: Option<(f64, f64, usize)> = None;
    for (index, leaf) in leaves.iter().enumerate() {
        if leaf.pane == from {
            continue;
        }
        let rect = leaf.rect;
        let gap = match dir {
            Dir::Right => rect.x - (start.x + start.w),
            Dir::Left => start.x - (rect.x + rect.w),
            Dir::Down => rect.y - (start.y + start.h),
            Dir::Up => start.y - (rect.y + rect.h),
        };
        if gap < -EPS {
            continue;
        }
        let shared = overlap(start, rect, vertical);
        if shared <= EPS {
            continue;
        }
        let candidate = (gap.max(0.0), -shared, index);
        let better = match best {
            None => true,
            Some((gap_best, shared_best, index_best)) => {
                candidate.0 < gap_best - EPS
                    || ((candidate.0 - gap_best).abs() <= EPS && (candidate.1 < shared_best || (candidate.1 == shared_best && index < index_best)))
            }
        };
        if better {
            best = Some(candidate);
        }
    }
    best.map(|(_, _, index)| leaves[index].pane.clone())
}

// --------------------------------------------------------------- resize_toward

/// The ancestor divider a keyboard resize moves: (container id, divider index,
/// sign, the container's extent along the direction).
fn side_candidate(root: &Value, path: &[usize], dir: Dir, on_dir_side: bool, rects: &[(String, Rect)]) -> Option<(String, usize, f64, f64)> {
    for depth in (0..path.len()).rev() {
        let Some(node) = node_at(root, &path[..depth]) else { continue };
        if (dir.horizontal() && kind_of(node) != Some("row")) || (!dir.horizontal() && kind_of(node) != Some("column")) {
            continue;
        }
        let laid = laid_out(node);
        let Some(position) = laid.iter().position(|&index| index == path[depth]) else { continue };
        // The sibling the resize leans on is on the direction's side when there
        // is one there, else on the other side (like tmux).
        let sibling_after = if on_dir_side { dir.forward() } else { !dir.forward() };
        if sibling_after && position + 1 >= laid.len() {
            continue;
        }
        if !sibling_after && position == 0 {
            continue;
        }
        let divider = if sibling_after { position } else { position - 1 };
        // The border always moves the same absolute way: right or down, else left or up.
        let sign = if dir.forward() { 1.0 } else { -1.0 };
        let Some(id) = id_of(node) else { continue };
        let Some((_, rect)) = rects.iter().find(|(found, _)| found == id) else { continue };
        let extent = if dir.horizontal() { rect.w } else { rect.h };
        if !(extent > 0.0) {
            continue;
        }
        return Some((id.to_string(), divider, sign, extent));
    }
    None
}

/// Keyboard resize: the weights that move the border of `pane` toward `dir` by
/// `delta` of the whole area, falling back to the other border for a last child.
pub fn resize_toward(root: &Value, pane: &str, dir: Dir, delta: f64, min_share: f64) -> Option<(String, Vec<(String, f64)>)> {
    if !delta.is_finite() || delta == 0.0 {
        return None;
    }
    let path = pane_path(root, pane)?;
    let rects = rects_of(root);
    for on_dir_side in [true, false] {
        let Some((container, index, sign, extent)) = side_candidate(root, &path, dir, on_dir_side, &rects) else { continue };
        let dragged = sign * delta / extent;
        if let Some(weights) = drag_divider(root, &container, index, dragged, min_share) {
            return Some((container, weights));
        }
    }
    None
}

// ------------------------------------------------------------ cycle and close

/// The pane after (`forward`) or before `from` in tree order, wrapping around.
pub fn cycle(root: &Value, from: &str, forward: bool) -> Option<String> {
    let ids: Vec<String> = panes(root).into_iter().map(|(pane, _)| pane).collect();
    if ids.len() < 2 {
        return None;
    }
    let position = ids.iter().position(|id| id == from)?;
    let next = if forward { (position + 1) % ids.len() } else { (position + ids.len() - 1) % ids.len() };
    Some(ids[next].clone())
}

/// Which pane to focus after `closed` goes, from the pane list before the
/// removal: the one before it, else the one after it.
pub fn after_close(before: &[(String, String)], closed: &str) -> Option<String> {
    let position = before.iter().position(|(pane, _)| pane == closed)?;
    if before.len() < 2 {
        return None;
    }
    if position > 0 {
        Some(before[position - 1].0.clone())
    } else {
        Some(before[1].0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashSet;

    /// A block holding a terminal.
    fn pane(id: &str, terminal: &str) -> Value {
        json!({ "id": id, "type": "block", "content": { "terminal": terminal } })
    }

    /// A block holding a terminal with a weight.
    fn weighted(id: &str, terminal: &str, weight: f64) -> Value {
        json!({ "id": id, "type": "block", "content": { "terminal": terminal }, "size": { "weight": weight } })
    }

    /// A pane that takes no area.
    fn hidden(id: &str, terminal: &str) -> Value {
        let mut node = pane(id, terminal);
        node["hidden"] = json!(true);
        node
    }

    /// A pane with a raw `size` object, `px` included.
    fn sized(id: &str, terminal: &str, size: Value) -> Value {
        let mut node = pane(id, terminal);
        node["size"] = size;
        node
    }

    /// A row over the given children.
    fn row(children: Vec<Value>) -> Value {
        json!({ "id": "t", "type": "row", "children": children })
    }

    /// A column with the given id over the given children.
    fn column(id: &str, children: Vec<Value>) -> Value {
        json!({ "id": id, "type": "column", "children": children })
    }

    fn ids(root: &Value) -> Vec<String> {
        panes(root).into_iter().map(|(pane, _)| pane).collect()
    }

    fn rect_of(l: &Layout, pane: &str) -> Rect {
        l.leaves.iter().find(|leaf| leaf.pane == pane).unwrap_or_else(|| panic!("no leaf {pane}")).rect
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// The overlapping area of two rects, zero when they do not touch.
    fn overlap_area(a: Rect, b: Rect) -> f64 {
        let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
        let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
        if w > 0.0 && h > 0.0 {
            w * h
        } else {
            0.0
        }
    }

    /// Leaves cover the unit square exactly and every divider is inside it.
    fn assert_tiles(l: &Layout) {
        let total: f64 = l.leaves.iter().map(|leaf| leaf.rect.w * leaf.rect.h).sum();
        assert!(close(total, 1.0), "leaves cover {total}");
        for (i, a) in l.leaves.iter().enumerate() {
            for b in l.leaves.iter().skip(i + 1) {
                assert!(overlap_area(a.rect, b.rect) < 1e-12, "{} and {} overlap", a.pane, b.pane);
            }
        }
        for d in &l.dividers {
            assert!(d.rect.x >= -EPS && d.rect.y >= -EPS, "divider {:?} starts outside", d);
            assert!(d.rect.x + d.rect.w <= 1.0 + EPS && d.rect.y + d.rect.h <= 1.0 + EPS, "divider {:?} ends outside", d);
        }
    }

    /// The fixture from the spec: unknown keys everywhere, one `px` size.
    fn rich() -> Value {
        json!({
            "id": "tb1",
            "type": "row",
            "floating": [{ "id": "f1", "kind": "notes" }],
            "border": { "width": 1, "color": "grey" },
            "gap": 2,
            "children": [
                { "id": "p1", "type": "block", "content": { "terminal": "t1" }, "title": "one", "radius": 4 },
                { "id": "s9", "type": "column", "size": { "weight": 2.0 }, "children": [
                    { "id": "p2", "type": "block", "content": { "terminal": "t2" }, "size": { "px": 120.0 }, "title": "two" },
                    { "id": "p3", "type": "block", "content": { "terminal": "t3" }, "size": { "weight": 3.0 }, "look": { "fg": "red" } }
                ] }
            ]
        })
    }

    // 1. round trip.

    #[test]
    fn round_trip_keeps_unknown_keys() {
        let mut root = rich();
        let original = rich();
        assert!(split(&mut root, "p3", Axis::Column, "p4", "t4", "c1"));
        assert_eq!(root["floating"], original["floating"]);
        assert_eq!(root["border"], original["border"]);
        assert_eq!(root["gap"], original["gap"]);
        assert_eq!(root["children"][0], original["children"][0]);
        assert_eq!(root["children"][1]["children"][0], original["children"][1]["children"][0]);
        // p3 kept its own unknown key through the split, p4 sits right after it.
        assert_eq!(root["children"][1]["children"][2]["id"], json!("p4"));
        assert_eq!(root["children"][1]["children"][1]["look"], json!({ "fg": "red" }));
        assert_eq!(root["children"][1]["children"][1]["size"], json!({ "weight": 1.5 }));
        assert_eq!(root["children"][1]["children"][2]["size"], json!({ "weight": 1.5 }));

        assert!(remove(&mut root, "p4").is_some());
        // Back to the wording it came from: same tree, unknown keys and all.
        assert_eq!(root, original);
        assert_eq!(ids(&root), vec!["p1", "p2", "p3"]);
    }

    #[test]
    fn unknown_keys_survive_remove_and_swap() {
        let mut root = rich();
        assert!(swap(&mut root, "p1", "p2", true));
        assert_eq!(root["floating"][0]["kind"], json!("notes"));
        // p2 moved to the first place, p1 down into the column.
        assert_eq!(root["children"][0]["id"], json!("p2"));
        assert_eq!(root["children"][0]["title"], json!("two"));
        assert_eq!(root["children"][1]["children"][0]["title"], json!("one"));
        assert_eq!(root["children"][1]["children"][1]["look"], json!({ "fg": "red" }));
        assert!(remove(&mut root, "p2").is_some());
        assert_eq!(root["border"]["color"], json!("grey"));
        assert_eq!(root["children"][0]["children"][1]["look"], json!({ "fg": "red" }));
        assert_eq!(root["children"][0]["children"][0]["radius"], json!(4));
    }

    #[test]
    fn px_size_is_kept_as_the_old_app_kept_it() {
        let mut root = row(vec![pane("p1", "t1"), pane("p2", "t2")]);
        root["children"][1]["size"] = json!({ "px": 300.0 });
        assert!(split(&mut root, "p2", Axis::Row, "p3", "t3", "c1"));
        assert_eq!(root["children"][1]["size"], json!({ "px": 300.0 }));
        assert_eq!(root["children"][2]["size"], json!({ "weight": 0.5 }));
    }

    // 2. layout.

    #[test]
    fn layout_of_one_pane_fills_the_area() {
        let root = row(vec![pane("p1", "t1")]);
        let l = layout(&root, None);
        assert_eq!(l.leaves.len(), 1);
        assert_eq!(l.leaves[0].terminal, "t1");
        assert_eq!(rect_of(&l, "p1"), Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
        assert!(l.dividers.is_empty());
        assert_tiles(&l);
    }

    #[test]
    fn layout_of_two_side_by_side() {
        let even = row(vec![pane("p1", "t1"), pane("p2", "t2")]);
        let l = layout(&even, None);
        assert_eq!(rect_of(&l, "p1"), Rect { x: 0.0, y: 0.0, w: 0.5, h: 1.0 });
        assert_eq!(rect_of(&l, "p2"), Rect { x: 0.5, y: 0.0, w: 0.5, h: 1.0 });
        assert_eq!(l.dividers.len(), 1);
        let d = &l.dividers[0];
        assert_eq!(d.container, "t");
        assert_eq!(d.index, 0);
        assert_eq!(d.axis, Axis::Row);
        assert_eq!(d.rect, Rect { x: 0.5, y: 0.0, w: 0.0, h: 1.0 });
        assert_eq!(d.extent, 1.0);
        assert_tiles(&l);

        let uneven = row(vec![weighted("p1", "t1", 3.0), weighted("p2", "t2", 1.0)]);
        let l = layout(&uneven, None);
        assert!(close(rect_of(&l, "p1").w, 0.75));
        assert!(close(rect_of(&l, "p2").x, 0.75));
        assert!(close(rect_of(&l, "p2").w, 0.25));
        assert_tiles(&l);
    }

    #[test]
    fn layout_of_nested_row_and_column() {
        let root = row(vec![
            pane("p1", "t1"),
            column("s1", vec![pane("p2", "t2"), pane("p3", "t3")]),
        ]);
        let l = layout(&root, None);
        assert_eq!(rect_of(&l, "p1"), Rect { x: 0.0, y: 0.0, w: 0.5, h: 1.0 });
        assert_eq!(rect_of(&l, "p2"), Rect { x: 0.5, y: 0.0, w: 0.5, h: 0.5 });
        assert_eq!(rect_of(&l, "p3"), Rect { x: 0.5, y: 0.5, w: 0.5, h: 0.5 });
        let dividers: Vec<(String, usize)> = l.dividers.iter().map(|d| (d.container.clone(), d.index)).collect();
        assert_eq!(dividers, vec![("t".to_string(), 0), ("s1".to_string(), 0)]);
        assert!(l.dividers.iter().all(|d| close(d.extent, 1.0) || close(d.extent, 0.5)));
        assert_tiles(&l);
    }

    #[test]
    fn layout_skips_hidden_mods_and_empty_containers() {
        let hidden = row(vec![
            { let mut p = pane("p1", "t1"); p["hidden"] = json!(true); p },
            pane("p2", "t2"),
        ]);
        let l = layout(&hidden, None);
        assert_eq!(ids(&hidden), vec!["p2"]);
        assert_eq!(l.leaves.len(), 1);
        assert_eq!(rect_of(&l, "p2"), Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
        assert_tiles(&l);

        let with_mod = row(vec![
            json!({ "id": "m1", "type": "block", "content": { "mod": "clock" } }),
            pane("p1", "t1"),
        ]);
        let l = layout(&with_mod, None);
        assert_eq!(l.leaves.len(), 1);
        assert_eq!(rect_of(&l, "p1"), Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
        assert!(l.dividers.is_empty());
        assert_tiles(&l);

        let empty = row(vec![pane("p1", "t1"), column("s1", vec![])]);
        let l = layout(&empty, None);
        assert_eq!(l.leaves.len(), 1);
        assert_eq!(rect_of(&l, "p1"), Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
        assert_tiles(&l);
    }

    #[test]
    fn layout_of_a_stack_shows_one_child() {
        let stack = json!({ "id": "s1", "type": "stack", "children": [pane("p1", "t1"), pane("p2", "t2")] });
        let root = row(vec![stack, pane("p3", "t3")]);
        let l = layout(&root, None);
        assert_eq!(ids(&root), vec!["p1", "p3"]);
        assert_eq!(rect_of(&l, "p1"), Rect { x: 0.0, y: 0.0, w: 0.5, h: 1.0 });
        assert_tiles(&l);

        let active = json!({ "id": "s1", "type": "stack", "active": "p2", "children": [pane("p1", "t1"), pane("p2", "t2")] });
        let root = row(vec![active, pane("p3", "t3")]);
        let l = layout(&root, None);
        assert_eq!(ids(&root), vec!["p2", "p3"]);
        assert_eq!(rect_of(&l, "p2"), Rect { x: 0.0, y: 0.0, w: 0.5, h: 1.0 });
        assert_tiles(&l);

        // A stack child that is a container takes the stack's whole rect.
        let nested = json!({ "id": "s1", "type": "stack", "children": [column("c1", vec![pane("p1", "t1"), pane("p2", "t2")])] });
        let l = layout(&row(vec![nested, pane("p3", "t3")]), None);
        assert_eq!(rect_of(&l, "p1"), Rect { x: 0.0, y: 0.0, w: 0.5, h: 0.5 });
        assert_eq!(rect_of(&l, "p2"), Rect { x: 0.0, y: 0.5, w: 0.5, h: 0.5 });
        assert_tiles(&l);
    }

    #[test]
    fn layout_zoom_fills_the_area() {
        let root = row(vec![pane("p1", "t1"), pane("p2", "t2")]);
        let l = layout(&root, Some("p2"));
        assert_eq!(l.leaves.len(), 1);
        assert_eq!(l.leaves[0].pane, "p2");
        assert_eq!(l.leaves[0].terminal, "t2");
        assert_eq!(l.leaves[0].rect, Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
        assert!(l.dividers.is_empty());
        // An unknown pane is not a zoom, so the tree lays out as usual.
        assert_eq!(layout(&root, Some("nope")).leaves.len(), 2);
    }

    #[test]
    fn layout_tiles_for_several_trees() {
        let mut shapes = Vec::new();
        shapes.push(row(vec![pane("p1", "t1"), pane("p2", "t2"), weighted("p3", "t3", 4.0)]));
        shapes.push(row(vec![
            column("c1", vec![pane("p1", "t1"), pane("p2", "t2")]),
            column("c2", vec![pane("p3", "t3"), column("c3", vec![pane("p4", "t4"), pane("p5", "t5")])]),
        ]));
        shapes.push(column(
            "t",
            vec![
                { let mut p = pane("p1", "t1"); p["size"] = json!({ "px": 40.0 }); p },
                row(vec![pane("p2", "t2"), pane("p3", "t3")]),
                { let mut p = pane("p4", "t4"); p["hidden"] = json!(true); p },
                json!({ "id": "s1", "type": "stack", "active": "p6", "children": [pane("p5", "t5"), pane("p6", "t6")] }),
            ],
        ));
        shapes.push(json!({
            "id": "t", "type": "row", "children": [
                { "id": "c1", "type": "column", "size": { "weight": 0.0 }, "children": [pane("p1", "t1")] },
                { "id": "c2", "type": "column", "size": { "weight": 2.0 }, "children": [
                    pane("p2", "t2"),
                    { "id": "c3", "type": "column", "size": { "weight": 0.0 }, "children": [pane("p3", "t3")] }
                ] }
            ]
        }));
        for shape in &shapes {
            let l = layout(shape, None);
            assert_eq!(l.leaves.len(), panes(shape).len());
            assert_tiles(&l);
        }
    }

    // 3. split.

    #[test]
    fn split_same_axis_halves_the_share() {
        let mut root = row(vec![weighted("p1", "t1", 1.0), weighted("p2", "t2", 2.0)]);
        assert!(split(&mut root, "p2", Axis::Row, "p3", "t3", "c1"));
        assert_eq!(ids(&root), vec!["p1", "p2", "p3"]);
        assert_eq!(root["children"][1]["size"], json!({ "weight": 1.0 }));
        assert_eq!(root["children"][2]["size"], json!({ "weight": 1.0 }));
        assert_eq!(root["children"][2]["content"]["terminal"], json!("t3"));
        assert_eq!(root["children"].as_array().unwrap().len(), 3);
        // Three equal shares now, the split pair holding the old 2 of 3.
        let l = layout(&root, None);
        assert!(close(rect_of(&l, "p1").w, 1.0 / 3.0));
        assert!(close(rect_of(&l, "p2").w, 1.0 / 3.0));
        assert!(close(rect_of(&l, "p3").w, 1.0 / 3.0));
        assert_tiles(&l);
    }

    #[test]
    fn split_other_axis_wraps_and_takes_the_size() {
        let mut root = row(vec![
            { let mut p = pane("p1", "t1"); p["size"] = json!({ "weight": 2.0 }); p },
        ]);
        root["children"][0]["title"] = json!("kept");
        assert!(split(&mut root, "p1", Axis::Column, "p2", "t2", "c1"));
        let wrapper = &root["children"][0];
        assert_eq!(root["children"].as_array().unwrap().len(), 1);
        assert_eq!(wrapper["id"], json!("c1"));
        assert_eq!(wrapper["type"], json!("column"));
        assert_eq!(wrapper["size"], json!({ "weight": 2.0 }));
        assert_eq!(wrapper["children"][0]["id"], json!("p1"));
        assert_eq!(wrapper["children"][0].get("size"), None);
        assert_eq!(wrapper["children"][0]["title"], json!("kept"));
        assert_eq!(wrapper["children"][1]["id"], json!("p2"));
        assert_eq!(wrapper["children"][1].get("size"), None);
        let l = layout(&root, None);
        assert!(close(rect_of(&l, "p1").h, 0.5));
        assert!(close(rect_of(&l, "p2").h, 0.5));
        assert_tiles(&l);
    }

    #[test]
    fn split_refuses_bad_requests() {
        let mut root = row(vec![pane("p1", "t1")]);
        let original = root.clone();
        assert!(!split(&mut root, "nope", Axis::Row, "p2", "t2", "c1"));
        assert!(!split(&mut root, "p1", Axis::Row, "p1", "t2", "c1"));
        assert!(!split(&mut root, "p1", Axis::Row, "p2", "t2", "p1"));
        assert!(!split(&mut root, "p1", Axis::Row, "", "t2", "c1"));
        assert!(!split(&mut root, "p1", Axis::Row, "p2", "t2", ""));
        assert!(!split(&mut root, "p1", Axis::Row, "p2", "", "c1"));
        // A mod block is not a pane, so it is not a split target.
        let mut with_mod = row(vec![json!({ "id": "m1", "type": "block", "content": { "mod": "clock" } })]);
        assert!(!split(&mut with_mod, "m1", Axis::Row, "p2", "t2", "c1"));
        assert_eq!(root, original);
    }

    #[test]
    fn split_inside_a_nested_container() {
        let mut root = row(vec![pane("p1", "t1"), column("s1", vec![pane("p2", "t2")])]);
        assert!(split(&mut root, "p2", Axis::Column, "p3", "t3", "c9"));
        assert_eq!(root["children"][1]["children"].as_array().unwrap().len(), 2);
        assert_eq!(root["children"][1]["children"][1]["id"], json!("p3"));
        // The wrapper was not needed, so the container id is unused.
        assert!(find_by_id(&root, "c9").is_none());
    }

    // 4. remove.

    #[test]
    fn remove_gives_the_weight_to_the_previous_neighbour() {
        let mut root = row(vec![weighted("p1", "t1", 1.0), weighted("p2", "t2", 2.0), weighted("p3", "t3", 3.0)]);
        let removed = remove(&mut root, "p2").expect("p2 removed");
        assert_eq!(removed["content"]["terminal"], json!("t2"));
        assert_eq!(ids(&root), vec!["p1", "p3"]);
        assert_eq!(root["children"][0]["size"], json!({ "weight": 3.0 }));
        assert_eq!(root["children"][1]["size"], json!({ "weight": 3.0 }));

        // The first child hands its weight to the one after it.
        let mut root = row(vec![weighted("p1", "t1", 2.0), weighted("p2", "t2", 1.0)]);
        assert!(remove(&mut root, "p1").is_some());
        assert_eq!(root["children"][0]["size"], json!({ "weight": 3.0 }));
    }

    #[test]
    fn remove_collapses_a_single_child_container() {
        let mut root = row(vec![
            pane("p1", "t1"),
            { let mut c = column("s1", vec![pane("p2", "t2"), pane("p3", "t3")]); c["size"] = json!({ "weight": 2.0 }); c },
        ]);
        assert!(remove(&mut root, "p3").is_some());
        assert_eq!(ids(&root), vec!["p1", "p2"]);
        assert_eq!(root["children"][1]["id"], json!("p2"));
        assert_eq!(root["children"][1]["size"], json!({ "weight": 2.0 }));
        assert!(find_by_id(&root, "s1").is_none());
        assert_eq!(root["children"][1]["content"]["terminal"], json!("t2"));
    }

    #[test]
    fn remove_last_pane_empties_the_root() {
        let mut root = row(vec![pane("p1", "t1")]);
        let removed = remove(&mut root, "p1").expect("p1 removed");
        assert_eq!(removed["id"], json!("p1"));
        assert_eq!(root["type"], json!("row"));
        assert_eq!(root["id"], json!("t"));
        assert_eq!(root["children"], json!([]));
        assert!(panes(&root).is_empty());
        assert!(layout(&root, None).leaves.is_empty());
    }

    #[test]
    fn remove_unknown_pane_changes_nothing() {
        let mut root = row(vec![pane("p1", "t1"), pane("p2", "t2")]);
        let original = root.clone();
        assert!(remove(&mut root, "nope").is_none());
        // A mod block is not a pane either.
        let mut with_mod = row(vec![json!({ "id": "m1", "type": "block", "content": { "mod": "clock" } }), pane("p1", "t1")]);
        let mods = with_mod.clone();
        assert!(remove(&mut with_mod, "m1").is_none());
        assert_eq!(root, original);
        assert_eq!(with_mod, mods);
    }

    #[test]
    fn remove_inside_a_stack_drops_the_empty_stack() {
        let mut root = row(vec![
            json!({ "id": "s1", "type": "stack", "children": [pane("p1", "t1")] }),
            pane("p2", "t2"),
        ]);
        assert!(remove(&mut root, "p1").is_some());
        assert_eq!(ids(&root), vec!["p2"]);
        assert!(find_by_id(&root, "s1").is_none());
        assert_eq!(rect_of(&layout(&root, None), "p2"), Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
    }

    // 5b. title.

    #[test]
    fn a_pane_is_named_trimmed_and_unnamed_by_an_empty_name() {
        let mut root = row(vec![weighted("p1", "t1", 1.0), weighted("p2", "t2", 1.0)]);
        root["children"][0]["radius"] = json!(4);
        assert_eq!(title_of(&root, "p1"), "");
        assert!(set_title(&mut root, "p1", "  server  "));
        assert_eq!(title_of(&root, "p1"), "server");
        assert_eq!(root["children"][0]["title"], json!("server"));
        assert_eq!(root["children"][0]["radius"], json!(4), "its other keys stay");
        assert_eq!(title_of(&root, "p2"), "", "the other pane is not named");
        assert!(!set_title(&mut root, "p1", "server"), "the same name is no change");
        assert!(set_title(&mut root, "p1", " "));
        assert!(root["children"][0].get("title").is_none(), "an empty name is unnamed again");
        assert!(!set_title(&mut root, "p1", ""), "and again is no change");
        assert!(!set_title(&mut root, "nope", "x"), "no such pane");
        assert!(!set_title(&mut root, "root", "x"), "a container is not a pane");
    }

    // 5. swap.

    #[test]
    fn swap_keeps_sizes_with_their_places() {
        let mut root = row(vec![
            { let mut p = weighted("p1", "t1", 2.0); p["title"] = json!("a"); p },
            { let mut p = weighted("p2", "t2", 1.0); p["title"] = json!("b"); p },
        ]);
        assert!(swap(&mut root, "p1", "p2", true));
        assert_eq!(root["children"][0]["id"], json!("p2"));
        assert_eq!(root["children"][0]["size"], json!({ "weight": 2.0 }));
        assert_eq!(root["children"][0]["title"], json!("b"));
        assert_eq!(root["children"][1]["id"], json!("p1"));
        assert_eq!(root["children"][1]["size"], json!({ "weight": 1.0 }));
        assert_eq!(root["children"][1]["title"], json!("a"));
        assert_eq!(ids(&root), vec!["p2", "p1"]);
    }

    #[test]
    fn swap_guard_refuses_the_wrong_order() {
        let mut root = row(vec![pane("p1", "t1"), pane("p2", "t2")]);
        let original = root.clone();
        assert!(!swap(&mut root, "p1", "p2", false));
        assert_eq!(root, original);
        assert!(!swap(&mut root, "p1", "p1", true));
        assert!(!swap(&mut root, "p1", "nope", true));
        assert_eq!(root, original);
        // Swapping across containers works, each place keeping its size.
        let mut nested = row(vec![
            { let mut p = weighted("p1", "t1", 3.0); p["hidden"] = json!(false); p },
            column("s1", vec![pane("p2", "t2")]),
        ]);
        assert!(swap(&mut nested, "p1", "p2", true));
        assert_eq!(nested["children"][0]["id"], json!("p2"));
        assert_eq!(nested["children"][0]["size"], json!({ "weight": 3.0 }));
        assert_eq!(nested["children"][1]["children"][0]["id"], json!("p1"));
    }

    #[test]
    fn swap_replay_is_a_no_op() {
        let mut root = row(vec![pane("p1", "t1"), pane("p2", "t2"), pane("p3", "t3")]);
        assert!(swap(&mut root, "p1", "p2", true));
        let after = root.clone();
        assert!(!swap(&mut root, "p1", "p2", true));
        assert_eq!(root, after);
        // The other way round still works, which is what a fresh edit records.
        assert!(swap(&mut root, "p1", "p2", false));
        assert_eq!(ids(&root), vec!["p1", "p2", "p3"]);
    }

    // 6. drag_divider and set_weights.

    #[test]
    fn drag_divider_moves_the_border_and_keeps_the_pair_sum() {
        let root = row(vec![weighted("p1", "t1", 1.0), weighted("p2", "t2", 1.0)]);
        let weights = drag_divider(&root, "t", 0, 0.1, 0.08).expect("a drag");
        assert_eq!(weights[0].0, "p1");
        assert_eq!(weights[1].0, "p2");
        assert!(close(weights[0].1, 1.2));
        assert!(close(weights[1].1, 0.8));
        assert!(close(weights[0].1 + weights[1].1, 2.0));
        // A drag the other way takes more away from the first child.
        let weights = drag_divider(&root, "t", 0, -0.25, 0.08).expect("a drag");
        assert!(close(weights[0].1, 0.5));
        assert!(close(weights[1].1, 1.5));
    }

    #[test]
    fn drag_divider_clamps_to_the_min_share() {
        let root = row(vec![weighted("p1", "t1", 1.0), weighted("p2", "t2", 1.0)]);
        let weights = drag_divider(&root, "t", 0, 0.9, 0.08).expect("a clamped drag");
        assert!(close(weights[0].1, 1.84));
        assert!(close(weights[1].1, 0.16));
        assert!(close(weights[1].1, 0.08 * 2.0));
        assert!(close(weights[0].1 + weights[1].1, 2.0));

        let weights = drag_divider(&root, "t", 0, -5.0, 0.25).expect("a clamped drag");
        assert!(close(weights[0].1, 0.5));
        assert!(close(weights[1].1, 1.5));
    }

    #[test]
    fn drag_divider_refuses_bad_borders() {
        let root = row(vec![pane("p1", "t1"), pane("p2", "t2")]);
        assert!(drag_divider(&root, "t", 1, 0.1, 0.08).is_none());
        assert!(drag_divider(&root, "t", 0, f64::NAN, 0.08).is_none());
        assert!(drag_divider(&root, "nope", 0, 0.1, 0.08).is_none());
        assert!(drag_divider(&root, "p1", 0, 0.1, 0.08).is_none());
        assert!(drag_divider(&root, "t", 0, 0.0, 0.08).is_none());
        // Two children too light to both keep the minimum weight move nothing.
        let tight = row(vec![weighted("p1", "t1", 1.0), weighted("p2", "t2", 0.1), weighted("p3", "t3", 0.1)]);
        assert!(drag_divider(&tight, "t", 1, 0.1, 0.25).is_none());
    }

    #[test]
    fn set_weights_sets_by_id_and_refuses_negatives() {
        let mut root = row(vec![pane("p1", "t1"), pane("p2", "t2"), pane("p3", "t3")]);
        assert!(set_weights(&mut root, "t", &[("p1".to_string(), 3.0), ("missing".to_string(), 5.0)]));
        assert_eq!(root["children"][0]["size"], json!({ "weight": 3.0 }));
        assert_eq!(root["children"][1].get("size"), None);
        // Setting the same value again changes nothing.
        assert!(!set_weights(&mut root, "t", &[("p1".to_string(), 3.0)]));

        let before = root.clone();
        assert!(!set_weights(&mut root, "t", &[("p1".to_string(), 1.0), ("p2".to_string(), -1.0)]));
        assert!(!set_weights(&mut root, "t", &[("p2".to_string(), f64::INFINITY)]));
        assert_eq!(root, before);
        assert!(set_weights(&mut root, "nope", &[("p1".to_string(), 1.0)]) == false);

        // px sizes are rewritten as weights.
        let mut px = row(vec![{ let mut p = pane("p1", "t1"); p["size"] = json!({ "px": 90.0 }); p }]);
        assert!(set_weights(&mut px, "t", &[("p1".to_string(), 2.5)]));
        assert_eq!(px["children"][0]["size"], json!({ "weight": 2.5 }));
    }

    // 7. neighbor.

    #[test]
    fn neighbor_in_a_two_by_two_grid() {
        let root = column("t", vec![
            row(vec![pane("p1", "t1"), pane("p2", "t2")]),
            row(vec![pane("p3", "t3"), pane("p4", "t4")]),
        ]);
        let l = layout(&root, None);
        assert_tiles(&l);
        assert_eq!(neighbor(&l.leaves, "p1", Dir::Right), Some("p2".to_string()));
        assert_eq!(neighbor(&l.leaves, "p1", Dir::Down), Some("p3".to_string()));
        assert_eq!(neighbor(&l.leaves, "p2", Dir::Down), Some("p4".to_string()));
        assert_eq!(neighbor(&l.leaves, "p4", Dir::Left), Some("p3".to_string()));
        assert_eq!(neighbor(&l.leaves, "p4", Dir::Up), Some("p2".to_string()));
        assert_eq!(neighbor(&l.leaves, "p3", Dir::Up), Some("p1".to_string()));
        assert_eq!(neighbor(&l.leaves, "p2", Dir::Right), None);
        assert_eq!(neighbor(&l.leaves, "p1", Dir::Left), None);
        assert_eq!(neighbor(&l.leaves, "p1", Dir::Up), None);
        assert_eq!(neighbor(&l.leaves, "p3", Dir::Down), None);
        assert_eq!(neighbor(&l.leaves, "nope", Dir::Right), None);
    }

    #[test]
    fn neighbor_in_an_l_shape() {
        let root = row(vec![
            pane("p1", "t1"),
            column("s1", vec![pane("p2", "t2"), pane("p3", "t3")]),
        ]);
        let l = layout(&root, None);
        assert_tiles(&l);
        // Both right-hand panes touch p1's edge, so the tie goes to tree order.
        assert_eq!(neighbor(&l.leaves, "p1", Dir::Right), Some("p2".to_string()));
        assert_eq!(neighbor(&l.leaves, "p2", Dir::Left), Some("p1".to_string()));
        assert_eq!(neighbor(&l.leaves, "p2", Dir::Down), Some("p3".to_string()));
        assert_eq!(neighbor(&l.leaves, "p3", Dir::Up), Some("p2".to_string()));
        // Nothing shares a column with the pane above, so neither direction finds one.
        assert_eq!(neighbor(&l.leaves, "p2", Dir::Up), None);
        assert_eq!(neighbor(&l.leaves, "p2", Dir::Right), None);
        assert_eq!(neighbor(&l.leaves, "p1", Dir::Up), None);
        assert_eq!(neighbor(&l.leaves, "p3", Dir::Down), None);
        assert_eq!(neighbor(&l.leaves, "p1", Dir::Left), None);
    }

    #[test]
    fn neighbor_prefers_the_nearest_edge_then_the_bigger_overlap() {
        // p1 is tall on the left, p2 and p3 sit right, p4 only reaches part of p1.
        let root = row(vec![
            pane("p1", "t1"),
            column("s1", vec![
                { let mut p = pane("p2", "t2"); p["size"] = json!({ "weight": 1.0 }); p },
                pane("p3", "t3"),
            ]),
        ]);
        let l = layout(&root, None);
        let mut leaves = l.leaves.clone();
        // A pane that starts further right but overlaps more of p1's height.
        leaves.push(Leaf { pane: "p9".to_string(), terminal: "t9".to_string(), rect: Rect { x: 0.6, y: 0.1, w: 0.4, h: 0.8 } });
        assert_eq!(neighbor(&leaves, "p1", Dir::Right), Some("p2".to_string()));
        assert_eq!(neighbor(&leaves, "p9", Dir::Left), Some("p1".to_string()));
    }

    // 8. resize_toward.

    #[test]
    fn resize_toward_a_sibling_grows_the_pane() {
        let root = row(vec![weighted("p1", "t1", 1.0), weighted("p2", "t2", 1.0)]);
        let (container, weights) = resize_toward(&root, "p1", Dir::Right, 0.1, 0.08).expect("a resize");
        assert_eq!(container, "t");
        assert_eq!(weights[0].0, "p1");
        assert_eq!(weights[1].0, "p2");
        assert!(close(weights[0].1, 1.2));
        assert!(close(weights[1].1, 0.8));

        // Leftwards, the border before the pane moves and the pane still grows.
        let (container, weights) = resize_toward(&root, "p2", Dir::Left, 0.1, 0.08).expect("a resize");
        assert_eq!(container, "t");
        assert!(close(weights[0].1, 0.8));
        assert!(close(weights[1].1, 1.2));
    }

    #[test]
    fn resize_toward_falls_back_to_the_other_border() {
        let root = row(vec![weighted("p1", "t1", 1.0), weighted("p2", "t2", 1.0)]);
        // p2 is last on the row, so the same absolute direction moves the border
        // on its other side and the pane shrinks.
        let (container, weights) = resize_toward(&root, "p2", Dir::Right, 0.1, 0.08).expect("a resize");
        assert_eq!(container, "t");
        assert_eq!(weights[0].0, "p1");
        assert!(close(weights[0].1, 1.2));
        assert!(close(weights[1].1, 0.8));
        // p1 is first on the row, so Left shrinks it the same way.
        let (_, weights) = resize_toward(&root, "p1", Dir::Left, 0.1, 0.08).expect("a resize");
        assert!(close(weights[0].1, 0.8));
        assert!(close(weights[1].1, 1.2));
    }

    #[test]
    fn resize_toward_moves_the_nearest_ancestor_of_the_axis() {
        // A column of a row (p1, p2) over p3: Down on p1 moves the column border.
        let root = column("t", vec![
            { let mut r = row(vec![pane("p1", "t1"), pane("p2", "t2")]); r["id"] = json!("r1"); r },
            weighted("p3", "t3", 1.0),
        ]);
        let (container, weights) = resize_toward(&root, "p1", Dir::Down, 0.1, 0.08).expect("a resize");
        assert_eq!(container, "t");
        assert_eq!(weights.len(), 2);
        assert_eq!(weights[0].0, "r1");
        assert_eq!(weights[1].0, "p3");
        assert!(close(weights[0].1, 1.2));
        assert!(close(weights[1].1, 0.8));

        // Right on p1 stays in the row that holds it.
        let (container, weights) = resize_toward(&root, "p1", Dir::Right, 0.1, 0.08).expect("a resize");
        assert_eq!(container, "r1");
        assert_eq!(weights[0].0, "p1");
        assert!(close(weights[0].1, 1.2));
        assert!(close(weights[1].1, 0.8));
    }

    #[test]
    fn resize_toward_clamps_and_refuses_a_single_pane() {
        let root = row(vec![weighted("p1", "t1", 1.0), weighted("p2", "t2", 1.0)]);
        let (_, weights) = resize_toward(&root, "p1", Dir::Right, 0.9, 0.08).expect("a clamped resize");
        assert!(close(weights[0].1, 1.84));
        assert!(close(weights[1].1, 0.16));

        let single = row(vec![pane("p1", "t1")]);
        assert!(resize_toward(&single, "p1", Dir::Right, 0.1, 0.08).is_none());
        assert!(resize_toward(&single, "p1", Dir::Down, 0.1, 0.08).is_none());
        assert!(resize_toward(&root, "nope", Dir::Right, 0.1, 0.08).is_none());
        assert!(resize_toward(&root, "p1", Dir::Right, 0.0, 0.08).is_none());
    }

    // 9. cycle and after_close.

    #[test]
    fn cycle_wraps_both_ways() {
        let root = row(vec![pane("p1", "t1"), pane("p2", "t2"), pane("p3", "t3")]);
        assert_eq!(cycle(&root, "p1", true), Some("p2".to_string()));
        assert_eq!(cycle(&root, "p3", true), Some("p1".to_string()));
        assert_eq!(cycle(&root, "p1", false), Some("p3".to_string()));
        assert_eq!(cycle(&root, "p2", false), Some("p1".to_string()));
        assert_eq!(cycle(&root, "nope", true), None);
        let single = row(vec![pane("p1", "t1")]);
        assert_eq!(cycle(&single, "p1", true), None);
    }

    #[test]
    fn after_close_prefers_the_previous_pane() {
        let before = vec![
            ("p1".to_string(), "t1".to_string()),
            ("p2".to_string(), "t2".to_string()),
            ("p3".to_string(), "t3".to_string()),
        ];
        assert_eq!(after_close(&before, "p2"), Some("p1".to_string()));
        assert_eq!(after_close(&before, "p3"), Some("p2".to_string()));
        // The first one has nothing before it, so the next one takes focus.
        assert_eq!(after_close(&before, "p1"), Some("p2".to_string()));
        assert_eq!(after_close(&before, "nope"), None);
        let alone = vec![("p1".to_string(), "t1".to_string())];
        assert_eq!(after_close(&alone, "p1"), None);
    }

    // 10. invariants under a long random sequence.

    /// A tiny linear congruential generator, so the test needs no crate.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }

        fn below(&mut self, bound: usize) -> usize {
            if bound == 0 {
                0
            } else {
                (self.next() % bound as u64) as usize
            }
        }
    }

    #[test]
    fn invariants_hold_through_three_hundred_edits() {
        let mut rng = Lcg(0x5eed_1234);
        let mut root = row(vec![pane("p0", "t0")]);
        let mut fresh = 0usize;
        for step in 0..300 {
            let list = panes(&root);
            let live: Vec<String> = list.iter().map(|(pane, _)| pane.clone()).collect();
            let roll = rng.below(10);
            if roll < 6 || live.len() < 2 {
                fresh += 1;
                let target = live[rng.below(live.len())].clone();
                let axis = if rng.below(2) == 0 { Axis::Row } else { Axis::Column };
                let ok = split(&mut root, &target, axis, &format!("p{fresh}"), &format!("t{fresh}"), &format!("c{fresh}"));
                assert!(ok, "split of {target} failed at step {step}");
            } else if roll < 9 {
                let victim = live[rng.below(live.len())].clone();
                assert!(remove(&mut root, &victim).is_some(), "remove of {victim} failed at step {step}");
            } else {
                let a = live[rng.below(live.len())].clone();
                let b = live[rng.below(live.len())].clone();
                if a != b {
                    let order = panes(&root);
                    let ia = order.iter().position(|(pane, _)| *pane == a);
                    let ib = order.iter().position(|(pane, _)| *pane == b);
                    let a_first = ia < ib;
                    assert!(swap(&mut root, &a, &b, a_first), "swap of {a} and {b} failed at step {step}");
                }
            }

            let list = panes(&root);
            let mut seen = HashSet::new();
            for (pane, terminal) in &list {
                assert!(seen.insert(pane.clone()), "duplicate pane {pane} at step {step}");
                assert!(seen.insert(terminal.clone()), "duplicate terminal {terminal} at step {step}");
            }
            assert!(!list.is_empty() || root["children"].as_array().is_some_and(|c| c.is_empty()));
            let l = layout(&root, None);
            assert_eq!(l.leaves.len(), list.len(), "leaves do not match panes at step {step}");
            assert_tiles(&l);
            let live_terminals: HashSet<String> = list.iter().map(|(_, terminal)| terminal.clone()).collect();
            let all: HashSet<String> = all_terminals(&root).into_iter().collect();
            assert_eq!(live_terminals, all, "hidden terminals leaked at step {step}");
        }
        assert!(panes(&root).len() > 1, "the tree kept some panes");
    }

    // Extra coverage of the small helpers.

    #[test]
    fn dir_parse_reads_the_names() {
        assert_eq!(Dir::parse("left"), Some(Dir::Left));
        assert_eq!(Dir::parse("right"), Some(Dir::Right));
        assert_eq!(Dir::parse("up"), Some(Dir::Up));
        assert_eq!(Dir::parse("top"), Some(Dir::Up));
        assert_eq!(Dir::parse("bottom"), Some(Dir::Down));
        assert_eq!(Dir::parse("DOWN"), Some(Dir::Down));
        assert_eq!(Dir::parse(" sideways "), None);
        assert_eq!(Dir::parse(""), None);
    }

    #[test]
    fn all_terminals_sees_hidden_and_unshown_panes() {
        let root = row(vec![
            hidden("p1", "t1"),
            json!({
                "id": "s1", "type": "stack", "children": [
                    pane("p2", "t2"),
                    sized("p3", "t3", json!({ "px": 10.0 }))
                ]
            }),
            json!({ "id": "m1", "type": "block", "content": { "mod": "clock" } }),
        ]);
        assert_eq!(ids(&root), vec!["p2"]);
        assert_eq!(all_terminals(&root), vec!["t1", "t2", "t3"]);
    }

    #[test]
    fn a_missing_size_is_weight_one() {
        let root = row(vec![pane("p1", "t1"), weighted("p2", "t2", 3.0)]);
        let l = layout(&root, None);
        assert!(close(rect_of(&l, "p1").w, 0.25));
        assert!(close(rect_of(&l, "p2").w, 0.75));
        assert_tiles(&l);
    }
}
