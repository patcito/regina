//! Layout files, 0.1.27's: `layouts/<name>.json` in the app's folder, a tree of
//! rows, columns, stacks and blocks that says where the sidebar, the tab bar and
//! the panes go and how big they are, and the `layout.*` commands that show,
//! clone, edit and reset them. The files are the old app's byte for byte (the
//! four it shipped are written on first use, never over a file that is there),
//! and so are the person's clicks on a layout, kept apart in
//! `layouts/.state/<name>.json` (hidden, size, a stack's shown child) and the
//! name of the shown layout in `shared.json` (`"layout"`).
//!
//! The Exact app draws its own window, not the tree: what it takes from a layout
//! is [`LayoutView`], the sidebar and the tab bar (shown or not, how wide, whether
//! the tabs stand in a column) and the look (`theme`, fonts, padding). A node it
//! cannot draw (a JavaScript mod, a floating block, the status bar) stays in the
//! file untouched and is named in [`LayoutView::unsupported`].

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What 0.1.27 shipped, by name.
pub const SHIPPED: &[(&str, &str)] = &[
    ("main", include_str!("../defaults/layouts/main.json")),
    ("vertical", include_str!("../defaults/layouts/vertical.json")),
    ("terminals", include_str!("../defaults/layouts/terminals.json")),
    ("win98", include_str!("../defaults/layouts/win98.json")),
];

/// The mods whose job the Exact app does itself: the sessions and agents lists, the
/// brand and footer of the sidebar, the tab bar, a pane's header.
pub const BUILT_IN: &[&str] = &["spaces", "agents", "workspace-chrome", "tabs", "pane", "terminals-bar", "terminals-pane"];

/// The mods the shipped layouts use for a side panel (hidden until asked for) and a status bar: the Exact app has
/// no such panels, so they are named as not drawn, but they do not make a layout one it cannot show.
pub const NOT_DRAWN: &[&str] = &["files", "changes", "workspace-status"];

/// The sidebar's width when the layout gives none.
pub const SIDEBAR_PX: f64 = 268.0;

pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn dir(home: &Path) -> PathBuf {
    home.join("layouts")
}

pub fn path(home: &Path, name: &str) -> PathBuf {
    dir(home).join(format!("{name}.json"))
}

fn state_path(home: &Path, name: &str) -> PathBuf {
    dir(home).join(".state").join(format!("{name}.json"))
}

pub fn is_shipped(name: &str) -> bool {
    SHIPPED.iter().any(|(n, _)| *n == name)
}

fn shipped_text(name: &str) -> &'static str {
    SHIPPED.iter().find(|(n, _)| *n == name).unwrap_or(&SHIPPED[0]).1
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Writes the shipped layouts that are not there yet (a file that is there is the person's).
pub fn install(home: &Path) -> Result<(), String> {
    for (name, text) in SHIPPED {
        let p = path(home, name);
        if !p.exists() {
            write_atomic(&p, text)?;
        }
    }
    Ok(())
}

/// The mods a layout names, sorted.
pub fn mods_of(tree: &Value) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(o) => o.iter().for_each(|(k, v)| match v {
                Value::String(s) if k == "mod" => out.push(s.clone()),
                _ => walk(v, out),
            }),
            Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut used = Vec::new();
    walk(tree, &mut used);
    used.sort();
    used.dedup();
    used
}

fn read_tree(home: &Path, name: &str) -> Result<Value, String> {
    let p = path(home, name);
    let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let tree: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    check_tree(&tree).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(tree)
}

/// A layout's root is a node with a type; every child is one too.
pub fn check_tree(tree: &Value) -> Result<(), String> {
    fn node(v: &Value, at: &str) -> Result<(), String> {
        let o = v.as_object().ok_or_else(|| format!("{at}: a node is a JSON object"))?;
        let kind = o.get("type").and_then(Value::as_str).ok_or_else(|| format!("{at}: a node has a type (row, column, stack or block)"))?;
        if !matches!(kind, "row" | "column" | "stack" | "block") {
            return Err(format!("{at}: type {kind:?} is not row, column, stack or block"));
        }
        if let Some(children) = o.get("children") {
            for (i, c) in children.as_array().ok_or_else(|| format!("{at}: children is a list"))?.iter().enumerate() {
                node(c, &format!("{at}/{}", c.get("id").and_then(Value::as_str).map_or_else(|| i.to_string(), str::to_string)))?;
            }
        }
        Ok(())
    }
    node(tree, "root")
}

/// Layout names on disk: main first, then the rest by name. A layout that needs mods the app cannot run
/// is not offered by `layout.switch` without a name (it is still reachable by name, as in 0.1.27).
pub fn names(home: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".json").map(str::to_owned))
        .filter(|n| valid_name(n))
        .collect();
    names.sort_by_key(|n| (n != "main", n.clone()));
    names
}

/// Whether the Exact app can show a layout: it names no mod of someone's own (a layout that does is left out of a bare
/// `layout.switch`, as 0.1.27 left out one whose mods were gone).
pub fn fully_supported(home: &Path, name: &str) -> bool {
    read_tree(home, name).map(|t| unsupported(&t).iter().all(|m| NOT_DRAWN.contains(&m.as_str()))).unwrap_or(false)
}

/// The mods of a tree the Exact app cannot run.
pub fn unsupported(tree: &Value) -> Vec<String> {
    mods_of(tree).into_iter().filter(|m| !m.starts_with("frame-") && !BUILT_IN.contains(&m.as_str())).collect()
}

// ---- the shown layout -------------------------------------------------------

/// The shown layout's name: `shared.json`'s `layout` when that file exists, else `main`.
pub fn active(home: &Path) -> String {
    let named = std::fs::read_to_string(home.join("shared.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("layout").and_then(Value::as_str).map(str::to_string))
        .filter(|n| valid_name(n) && path(home, n).exists());
    named.unwrap_or_else(|| "main".to_string())
}

/// Makes `name` the shown layout in `shared.json`, whose other keys stay.
pub fn set_active(home: &Path, name: &str) -> Result<(), String> {
    let p = home.join("shared.json");
    let mut obj: Map<String, Value> = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    obj.insert("layout".into(), json!(name));
    write_atomic(&p, &(serde_json::to_string_pretty(&Value::Object(obj)).unwrap_or_default() + "\n"))
}

// ---- the person's clicks ------------------------------------------------------

/// The clicks on one node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeClick {
    pub size: Option<Value>,
    pub hidden: Option<bool>,
    pub active: Option<String>,
}

impl NodeClick {
    fn is_empty(&self) -> bool {
        self.size.is_none() && self.hidden.is_none() && self.active.is_none()
    }
}

/// `layouts/.state/<name>.json`: the nodes' clicks, and whatever else is in it (floats, theme, the file
/// as it was) kept as it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub nodes: BTreeMap<String, NodeClick>,
    other: Map<String, Value>,
}

impl State {
    pub fn read(home: &Path, name: &str) -> State {
        let Some(Value::Object(mut o)) = std::fs::read_to_string(state_path(home, name)).ok().and_then(|t| serde_json::from_str(&t).ok()) else { return State::default() };
        let mut nodes = BTreeMap::new();
        if let Some(Value::Object(n)) = o.remove("nodes") {
            for (id, v) in n {
                nodes.insert(
                    id,
                    NodeClick {
                        size: v.get("size").filter(|s| s.is_object()).cloned(),
                        hidden: v.get("hidden").and_then(Value::as_bool),
                        active: v.get("active").and_then(Value::as_str).map(str::to_string),
                    },
                );
            }
        }
        State { nodes, other: o }
    }

    fn text(&self) -> String {
        let mut o = self.other.clone();
        let mut nodes = Map::new();
        for (id, c) in self.nodes.iter().filter(|(_, c)| !c.is_empty()) {
            let mut n = Map::new();
            if let Some(s) = &c.size {
                n.insert("size".into(), s.clone());
            }
            if let Some(h) = c.hidden {
                n.insert("hidden".into(), json!(h));
            }
            if let Some(a) = &c.active {
                n.insert("active".into(), json!(a));
            }
            nodes.insert(id.clone(), Value::Object(n));
        }
        if !nodes.is_empty() {
            o.insert("nodes".into(), Value::Object(nodes));
        }
        serde_json::to_string_pretty(&Value::Object(o)).unwrap_or_default() + "\n"
    }

    fn is_empty(&self) -> bool {
        self.nodes.values().all(NodeClick::is_empty) && self.other.is_empty()
    }

    fn write(&self, home: &Path, name: &str) -> Result<(), String> {
        let p = state_path(home, name);
        if self.is_empty() {
            let _ = std::fs::remove_file(&p);
            return Ok(());
        }
        write_atomic(&p, &self.text())
    }

    /// The clicks put on `tree`.
    pub fn apply(&self, tree: &mut Value) {
        for (id, c) in &self.nodes {
            let Some(Value::Object(n)) = find_mut(tree, id) else { continue };
            if let Some(s) = &c.size {
                n.insert("size".into(), s.clone());
            }
            if let Some(h) = c.hidden {
                if h {
                    n.insert("hidden".into(), json!(true));
                } else {
                    n.remove("hidden");
                }
            }
            if let Some(a) = &c.active {
                if n.get("type").and_then(Value::as_str) == Some("stack") {
                    n.insert("active".into(), json!(a));
                }
            }
        }
    }
}

// ---- the tree --------------------------------------------------------------------

fn children(v: &Value) -> &[Value] {
    v.get("children").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

pub fn find<'a>(tree: &'a Value, id: &str) -> Option<&'a Value> {
    if tree.get("id").and_then(Value::as_str) == Some(id) {
        return Some(tree);
    }
    children(tree).iter().find_map(|c| find(c, id))
}

pub fn find_mut<'a>(tree: &'a mut Value, id: &str) -> Option<&'a mut Value> {
    if tree.get("id").and_then(Value::as_str) == Some(id) {
        return Some(tree);
    }
    tree.get_mut("children")?.as_array_mut()?.iter_mut().find_map(|c| find_mut(c, id))
}

/// Every node's id, in order.
pub fn ids(tree: &Value) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(v: &Value, out: &mut Vec<String>) {
        if let Some(id) = v.get("id").and_then(Value::as_str) {
            out.push(id.to_string());
        }
        children(v).iter().for_each(|c| walk(c, out));
    }
    walk(tree, &mut out);
    out
}

/// The layout as it is shown: its file, with the person's clicks on it.
#[derive(Clone, Debug)]
pub struct Effective {
    pub name: String,
    pub tree: Value,
    /// Why the file could not be used (the shipped layout of that name, or `main`, stands in), or "".
    pub problem: String,
}

pub fn load(home: &Path, name: &str) -> Effective {
    let (mut tree, problem) = match read_tree(home, name) {
        Ok(t) => (t, String::new()),
        Err(e) => (serde_json::from_str(shipped_text(name)).expect("the shipped layouts are valid"), e),
    };
    State::read(home, name).apply(&mut tree);
    Effective { name: name.to_string(), tree, problem }
}

// ---- what the Exact app takes from a layout ------------------------------------------

/// The parts of the window a layout decides, as the app draws them.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutView {
    pub name: String,
    pub sidebar_shown: bool,
    pub sidebar_px: f64,
    pub tabs_shown: bool,
    /// The tabs stand in a column (`tabs` with `vertical: true`) instead of a bar.
    pub tabs_vertical: bool,
    pub tabs_px: f64,
    /// The Agents panel's share of the sidebar's lists: the `agents` node's weight over its and the
    /// `spaces` node's (a weight a node does not give is 1; 0.5 in 0.1.27's main), kept within 0.15..0.85.
    pub agents_share: f64,
    /// `light` and `dark` theme ids the layout names ("": the person's own).
    pub theme_light: String,
    pub theme_dark: String,
    /// 0: the person's own.
    pub font_size: f64,
    pub unsupported: Vec<String>,
    pub problem: String,
}

fn hidden_path(tree: &Value, id: &str) -> Option<bool> {
    // Hidden itself or through a parent.
    fn go(v: &Value, id: &str, above: bool) -> Option<bool> {
        let me = above || v.get("hidden").and_then(Value::as_bool).unwrap_or(false);
        if v.get("id").and_then(Value::as_str) == Some(id) {
            return Some(me);
        }
        children(v).iter().find_map(|c| go(c, id, me))
    }
    go(tree, id, false)
}

fn px_of(n: &Value) -> Option<f64> {
    let px = n.get("size")?.get("px")?.as_f64()?;
    let (min, max) = (n.get("min").and_then(Value::as_f64).unwrap_or(0.0), n.get("max").and_then(Value::as_f64).unwrap_or(f64::MAX));
    Some(px.clamp(min, max.max(min)))
}

fn node_with_mod<'a>(v: &'a Value, wanted: &[&str]) -> Option<&'a Value> {
    let m = v.get("content").and_then(|c| c.get("mod")).and_then(Value::as_str);
    if m.is_some_and(|m| wanted.contains(&m)) {
        return Some(v);
    }
    children(v).iter().find_map(|c| node_with_mod(c, wanted))
}

/// The theme a layout names for an appearance (one name, or a `{light, dark}` pair).
fn theme_pair(tree: &Value) -> (String, String) {
    match tree.get("theme") {
        Some(Value::String(s)) => (s.clone(), s.clone()),
        Some(Value::Object(o)) => (
            o.get("light").and_then(Value::as_str).unwrap_or_default().to_string(),
            o.get("dark").and_then(Value::as_str).unwrap_or_default().to_string(),
        ),
        _ => (String::new(), String::new()),
    }
}

/// A node's weight in its column (1 when it gives a px or nothing).
fn weight_of(n: Option<&Value>) -> f64 {
    n.and_then(|n| n.get("size")?.get("weight")?.as_f64()).filter(|w| w.is_finite() && *w > 0.0).unwrap_or(1.0)
}

/// See [`LayoutView::agents_share`].
fn agents_share(t: &Value) -> f64 {
    let (s, a) = (weight_of(find(t, "spaces")), weight_of(find(t, "agents")));
    (a / (s + a)).clamp(0.15, 0.85)
}

/// The `agents` weight that gives the panel `share` of the lists beside the `spaces` node's own weight.
pub fn agents_weight_for(tree: &Value, share: f64) -> f64 {
    let share = share.clamp(0.15, 0.85);
    weight_of(find(tree, "spaces")) * share / (1.0 - share)
}

pub fn view(e: &Effective) -> LayoutView {
    let t = &e.tree;
    let sidebar = find(t, "sidebar").or_else(|| node_with_mod(t, &["spaces", "agents"]));
    let tabs = find(t, "tabs").or_else(|| node_with_mod(t, &["tabs", "terminals-bar"]));
    let id = |n: Option<&Value>| n.and_then(|n| n.get("id")).and_then(Value::as_str).map(str::to_string);
    let shown = |n: Option<&Value>| match id(n) {
        Some(i) => !hidden_path(t, &i).unwrap_or(false),
        None => false,
    };
    let vertical = tabs.and_then(|n| n.get("content")).and_then(|c| c.get("props")).and_then(|p| p.get("vertical")).and_then(Value::as_bool).unwrap_or(false);
    let (theme_light, theme_dark) = theme_pair(t);
    LayoutView {
        name: e.name.clone(),
        sidebar_shown: shown(sidebar),
        sidebar_px: sidebar.and_then(px_of).unwrap_or(SIDEBAR_PX),
        tabs_shown: shown(tabs),
        tabs_vertical: vertical,
        tabs_px: tabs.and_then(px_of).unwrap_or(0.0),
        agents_share: agents_share(t),
        theme_light,
        theme_dark,
        font_size: t.get("font_size").and_then(Value::as_f64).unwrap_or(0.0),
        unsupported: unsupported(t),
        problem: e.problem.clone(),
    }
}

// ---- the commands ------------------------------------------------------------------------

/// What a layout command did, for its reply.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// The shown layout after it.
    pub shown: String,
    pub note: String,
}

fn ok(shown: &str, note: impl Into<String>) -> Result<Outcome, String> {
    Ok(Outcome { shown: shown.to_string(), note: note.into() })
}

/// `layout.switch`: the layout `name`, or the next one (in [`names`]'s order, those the app can show fully first
/// is not a rule: every layout takes its turn, as in 0.1.27 minus the ones whose mods are gone).
pub fn switch(home: &Path, shown: &str, name: Option<&str>) -> Result<Outcome, String> {
    install(home)?;
    let next = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) if valid_name(n) && path(home, n).exists() => n.to_string(),
        Some(n) => return Err(format!("no layout {n:?} in layouts/")),
        None => {
            let all: Vec<String> = names(home).into_iter().filter(|n| fully_supported(home, n) || n == shown).collect();
            let at = all.iter().position(|n| n == shown).map_or(0, |i| i + 1);
            all.get(at % all.len().max(1)).cloned().ok_or("no layouts")?
        }
    };
    set_active(home, &next)?;
    ok(&next, "")
}

/// `layout.clone`: a copy of `name` (default: the shown one) as `to` (default `<name>-copy`), with its clicks, shown at once.
pub fn clone(home: &Path, shown: &str, name: Option<&str>, to: Option<&str>) -> Result<Outcome, String> {
    install(home)?;
    let name = name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(shown);
    let to = to.map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| format!("{name}-copy"));
    if !valid_name(name) || !valid_name(&to) {
        return Err("cannot clone layout: names use letters, digits, - or _".into());
    }
    let mut tree = read_tree(home, name)?;
    if let Value::Object(o) = &mut tree {
        o.insert("cloned_from".into(), json!({ "name": name, "version": env!("CARGO_PKG_VERSION") }));
    }
    let dest = path(home, &to);
    if dest.exists() {
        return Err(format!("cannot clone layout: layouts/{to}.json is there already"));
    }
    write_atomic(&dest, &(serde_json::to_string_pretty(&tree).unwrap_or_default() + "\n"))?;
    let state = State::read(home, name);
    state.write(home, &to)?;
    set_active(home, &to)?;
    ok(&to, format!("copied {name} as {to}"))
}

/// A tree with the clicks' fields (hidden, size, a stack's shown child) taken off, to tell a click from a structure change.
fn without_clicks(tree: &Value) -> Value {
    let mut t = tree.clone();
    fn strip(v: &mut Value) {
        if let Value::Object(o) = v {
            o.remove("hidden");
            o.remove("size");
            o.remove("active");
            if let Some(Value::Array(c)) = o.get_mut("children") {
                c.iter_mut().for_each(strip);
            }
        }
    }
    strip(&mut t);
    t
}

/// `layout.set`: a personal layout's tree is replaced (its clicks start over); a shipped layout takes only clicks.
pub fn set(home: &Path, shown: &str, layout: &Value) -> Result<Outcome, String> {
    check_tree(layout).map_err(|e| format!("layout: {e}"))?;
    install(home)?;
    if is_shipped(shown) {
        let current = load(home, shown).tree;
        if without_clicks(&current) != without_clicks(layout) {
            return Err("Only supported click/look fields can change on Regina's own layouts: clone one for other changes".into());
        }
        // The clicks are what differs from the file.
        let file = read_tree(home, shown).unwrap_or_else(|_| serde_json::from_str(shipped_text(shown)).expect("valid"));
        let mut state = State::read(home, shown);
        state.nodes.clear();
        for id in ids(layout) {
            let (a, b) = (find(&file, &id), find(layout, &id));
            let (Some(a), Some(b)) = (a, b) else { continue };
            let click = NodeClick {
                size: (a.get("size") != b.get("size")).then(|| b.get("size").cloned()).flatten(),
                hidden: (a.get("hidden").and_then(Value::as_bool).unwrap_or(false) != b.get("hidden").and_then(Value::as_bool).unwrap_or(false)).then(|| b.get("hidden").and_then(Value::as_bool).unwrap_or(false)),
                active: (a.get("active") != b.get("active")).then(|| b.get("active").and_then(Value::as_str).map(str::to_string)).flatten(),
            };
            if !click.is_empty() {
                state.nodes.insert(id, click);
            }
        }
        state.write(home, shown)?;
        return ok(shown, "");
    }
    write_atomic(&path(home, shown), &(serde_json::to_string_pretty(layout).unwrap_or_default() + "\n"))?;
    let _ = std::fs::remove_file(state_path(home, shown));
    ok(shown, "")
}

fn click(home: &Path, shown: &str, id: &str, f: impl FnOnce(&Value, &Value, &mut NodeClick)) -> Result<Outcome, String> {
    install(home)?;
    let tree = load(home, shown).tree;
    let node = find(&tree, id).ok_or_else(|| format!("no node {id:?} in the shown layout"))?;
    let file = read_tree(home, shown).unwrap_or_else(|_| serde_json::from_str(shipped_text(shown)).expect("valid"));
    let empty = Value::Null;
    let mut state = State::read(home, shown);
    f(node, find(&file, id).unwrap_or(&empty), state.nodes.entry(id.to_string()).or_default());
    state.write(home, shown)?;
    ok(shown, "")
}

/// `layout.toggle` / `layout.show` / `layout.hide`.
pub fn visibility(home: &Path, shown: &str, id: &str, to: Option<bool>) -> Result<Outcome, String> {
    click(home, shown, id, |n, file, c| {
        let hidden = n.get("hidden").and_then(Value::as_bool).unwrap_or(false);
        let want = match to {
            Some(show) => !show,
            None => !hidden,
        };
        // What the file says is no click.
        c.hidden = (want != file.get("hidden").and_then(Value::as_bool).unwrap_or(false)).then_some(want);
    })
}

/// `layout.resize`: a node's `px`, or its `weight`.
pub fn resize(home: &Path, shown: &str, id: &str, px: Option<f64>, weight: Option<f64>) -> Result<Outcome, String> {
    let size = match (px, weight) {
        (Some(p), _) if p.is_finite() && p >= 0.0 => json!({ "px": p }),
        (None, Some(w)) if w.is_finite() && w > 0.0 => json!({ "weight": w }),
        _ => return Err("layout.resize: give px (0 or more) or weight (more than 0)".into()),
    };
    click(home, shown, id, |_, file, c| c.size = (file.get("size") != Some(&size)).then_some(size))
}

/// `layout.select`: a stack shows one child.
pub fn select(home: &Path, shown: &str, stack: &str, child: &str) -> Result<Outcome, String> {
    install(home)?;
    let tree = load(home, shown).tree;
    let ok_stack = find(&tree, stack).is_some_and(|s| s.get("type").and_then(Value::as_str) == Some("stack") && children(s).iter().any(|c| c.get("id").and_then(Value::as_str) == Some(child)));
    if !ok_stack {
        return Err(format!("no stack {stack:?} with a child {child:?}"));
    }
    click(home, shown, stack, |_, file, c| c.active = (file.get("active").and_then(Value::as_str) != Some(child)).then(|| child.to_string()))
}

/// `layout.reset`: a shipped layout as shipped (the file there is kept aside as `<name>.json.old`, or `.old-2`...), its clicks gone.
pub fn reset(home: &Path, name: &str) -> Result<Outcome, String> {
    let Some((_, text)) = SHIPPED.iter().find(|(n, _)| *n == name) else { return Err(format!("{name:?} isn't a layout Regina ships")) };
    let p = path(home, name);
    if p.exists() {
        let mut aside = p.with_extension("json.old");
        let mut n = 1;
        while aside.exists() {
            n += 1;
            aside = p.with_extension(format!("json.old-{n}"));
        }
        std::fs::rename(&p, &aside).map_err(|e| format!("cannot set layouts/{name}.json aside: {e}"))?;
    }
    write_atomic(&p, text)?;
    let _ = std::fs::remove_file(state_path(home, name));
    ok(name, "")
}

/// A `layout.*` command by name, with the arguments a key, the palette or the control socket gave.
pub fn run(home: &Path, command: &str, args: &Value) -> Result<Outcome, String> {
    let text = |k: &str| args.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let number = |k: &str| args.get(k).and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())));
    let need = |k: &str| text(k).ok_or_else(|| format!("{command}: missing required argument {k}"));
    install(home)?;
    let shown = active(home);
    match command {
        "layout.switch" => switch(home, &shown, text("name")),
        "layout.clone" => clone(home, &shown, Some(need("name")?), text("as")),
        "layout.set" => {
            let tree = match args.get("layout") {
                Some(Value::String(s)) => serde_json::from_str(s).map_err(|e| format!("layout: {e}"))?,
                Some(v) if !v.is_null() => v.clone(),
                _ => return Err("layout.set: missing required argument layout".into()),
            };
            set(home, &shown, &tree)
        }
        "layout.toggle" => visibility(home, &shown, need("id")?, None),
        "layout.show" => visibility(home, &shown, need("id")?, Some(true)),
        "layout.hide" => visibility(home, &shown, need("id")?, Some(false)),
        "layout.resize" => resize(home, &shown, need("id")?, number("px"), number("weight")),
        "layout.select" => select(home, &shown, need("stack")?, need("child")?),
        "layout.reset" => reset(home, text("name").unwrap_or(&shown)),
        other => Err(format!("no layout command {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("regina-layouts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_shipped_layouts_are_valid_and_written_once_never_over_a_file() {
        let home = scratch("install");
        install(&home).unwrap();
        for (name, text) in SHIPPED {
            assert_eq!(std::fs::read_to_string(path(&home, name)).unwrap(), *text, "{name} is the shipped file, byte for byte");
            assert!(check_tree(&serde_json::from_str(text).unwrap()).is_ok(), "{name}");
        }
        std::fs::write(path(&home, "main"), r#"{"id":"root","type":"row","children":[]}"#).unwrap();
        install(&home).unwrap();
        assert!(std::fs::read_to_string(path(&home, "main")).unwrap().contains(r#""children":[]"#), "the person's file stays");
        assert_eq!(names(&home), vec!["main", "terminals", "vertical", "win98"]);
    }

    #[test]
    fn what_a_layout_decides_is_read_from_its_tree() {
        let home = scratch("view");
        install(&home).unwrap();
        let main = view(&load(&home, "main"));
        assert!(main.sidebar_shown && main.tabs_shown && !main.tabs_vertical);
        assert_eq!(main.sidebar_px, 268.0);
        assert_eq!(main.unsupported, vec!["changes", "files", "workspace-status"], "a panel and a status bar the app does not draw");
        let vertical = view(&load(&home, "vertical"));
        assert!(vertical.tabs_vertical && vertical.tabs_px == 236.0 && vertical.sidebar_shown);
        let terminals = view(&load(&home, "terminals"));
        assert!(!terminals.sidebar_shown, "no sidebar in this layout");
        assert!(terminals.tabs_shown);
        assert_eq!(terminals.theme_light, "graphite");
        assert_eq!(terminals.font_size, 15.0);
        let win98 = view(&load(&home, "win98"));
        assert_eq!(win98.unsupported, vec!["win98"], "its mod is not one the app can run");
    }

    #[test]
    fn a_light_and_dark_pair_is_read() {
        let tree = json!({"id": "root", "type": "row", "theme": {"light": "paper", "dark": "graphite"}, "children": []});
        let v = view(&Effective { name: "x".into(), tree, problem: String::new() });
        assert_eq!((v.theme_light.as_str(), v.theme_dark.as_str()), ("paper", "graphite"));
    }

    #[test]
    fn hide_show_toggle_and_resize_are_clicks_kept_apart_from_the_file() {
        let home = scratch("clicks");
        install(&home).unwrap();
        let file_before = std::fs::read_to_string(path(&home, "main")).unwrap();
        visibility(&home, "main", "sidebar", Some(false)).unwrap();
        assert!(!view(&load(&home, "main")).sidebar_shown);
        assert_eq!(std::fs::read_to_string(path(&home, "main")).unwrap(), file_before, "the layout file is not touched");
        let state = std::fs::read_to_string(state_path(&home, "main")).unwrap();
        assert!(state.contains("\"sidebar\"") && state.contains("\"hidden\": true"), "{state}");
        visibility(&home, "main", "sidebar", None).unwrap();
        assert!(view(&load(&home, "main")).sidebar_shown);
        assert!(!state_path(&home, "main").exists(), "no clicks left, no state file");
        resize(&home, "main", "sidebar", Some(320.0), None).unwrap();
        assert_eq!(view(&load(&home, "main")).sidebar_px, 320.0);
        resize(&home, "main", "sidebar", Some(9000.0), None).unwrap();
        assert_eq!(view(&load(&home, "main")).sidebar_px, 480.0, "kept in the node's own max");
        // The Agents panel's share: half in 0.1.27's main, what a drag wrote after, within its bounds.
        assert_eq!(view(&load(&home, "main")).agents_share, 0.5);
        let w = agents_weight_for(&load(&home, "main").tree, 0.3);
        resize(&home, "main", "agents", None, Some(w)).unwrap();
        assert!((view(&load(&home, "main")).agents_share - 0.3).abs() < 1e-9);
        resize(&home, "main", "agents", None, Some(1000.0)).unwrap();
        assert_eq!(view(&load(&home, "main")).agents_share, 0.85);
        assert!(resize(&home, "main", "sidebar", None, None).is_err());
        assert!(visibility(&home, "main", "nope", None).unwrap_err().contains("no node"));
        // A parent hides what is under it.
        visibility(&home, "main", "work", Some(false)).unwrap();
        assert!(!view(&load(&home, "main")).tabs_shown);
    }

    #[test]
    fn a_stack_shows_one_child_and_refuses_what_is_not_one() {
        let home = scratch("stack");
        install(&home).unwrap();
        select(&home, "main", "panel-body", "changes").unwrap();
        assert_eq!(find(&load(&home, "main").tree, "panel-body").unwrap()["active"], "changes");
        assert!(select(&home, "main", "panel-body", "nope").is_err());
        assert!(select(&home, "main", "sidebar", "brand").is_err(), "a column is not a stack");
    }

    #[test]
    fn switch_walks_the_layouts_and_goes_by_name() {
        let home = scratch("switch");
        assert_eq!(active(&home), "main");
        assert_eq!(switch(&home, "main", Some("vertical")).unwrap().shown, "vertical");
        assert_eq!(active(&home), "vertical");
        // The next one, wrapping, skipping a layout whose mods the app cannot run.
        assert_eq!(switch(&home, "vertical", None).unwrap().shown, "main", "terminals comes first alphabetically: main, terminals, vertical");
        assert_eq!(switch(&home, "main", None).unwrap().shown, "terminals");
        assert_eq!(switch(&home, "terminals", None).unwrap().shown, "vertical");
        assert!(switch(&home, "main", Some("nope")).unwrap_err().contains("no layout"));
        // It is reachable by name even though a bare switch skips it.
        assert_eq!(switch(&home, "main", Some("win98")).unwrap().shown, "win98");
        // shared.json's other keys stay.
        std::fs::write(home.join("shared.json"), r#"{"keep": 1, "layout": "main"}"#).unwrap();
        switch(&home, "main", Some("terminals")).unwrap();
        let shared: Value = serde_json::from_str(&std::fs::read_to_string(home.join("shared.json")).unwrap()).unwrap();
        assert_eq!((shared["keep"].as_i64(), shared["layout"].as_str()), (Some(1), Some("terminals")));
    }

    #[test]
    fn clone_copies_the_file_and_its_clicks_and_never_over_another() {
        let home = scratch("clone");
        install(&home).unwrap();
        visibility(&home, "main", "sidebar", Some(false)).unwrap();
        let r = clone(&home, "main", None, None).unwrap();
        assert_eq!(r.shown, "main-copy");
        assert_eq!(active(&home), "main-copy");
        let copy: Value = serde_json::from_str(&std::fs::read_to_string(path(&home, "main-copy")).unwrap()).unwrap();
        assert_eq!(copy["cloned_from"]["name"], "main");
        assert!(!view(&load(&home, "main-copy")).sidebar_shown, "its clicks came with it");
        assert!(clone(&home, "main", None, None).unwrap_err().contains("there already"));
        assert!(clone(&home, "main", Some("../x"), None).is_err());
        assert_eq!(clone(&home, "main", Some("vertical"), Some("mine")).unwrap().shown, "mine");
    }

    #[test]
    fn set_replaces_a_personal_layout_and_a_shipped_one_takes_only_clicks() {
        let home = scratch("set");
        install(&home).unwrap();
        clone(&home, "main", None, Some("mine")).unwrap();
        let bare = json!({"id": "root", "type": "column", "children": [{"id": "sidebar", "type": "block", "size": {"px": 100}}]});
        set(&home, "mine", &bare).unwrap();
        let v = view(&load(&home, "mine"));
        assert!(v.sidebar_shown && v.sidebar_px == 100.0 && !v.tabs_shown);
        // A shipped layout: structure is refused, a click is taken.
        assert!(set(&home, "main", &bare).unwrap_err().contains("clone one"));
        let mut clicked = load(&home, "main").tree;
        find_mut(&mut clicked, "sidebar").unwrap()["hidden"] = json!(true);
        set(&home, "main", &clicked).unwrap();
        assert!(!view(&load(&home, "main")).sidebar_shown);
        assert!(set(&home, "mine", &json!({"id": "x"})).unwrap_err().contains("type"));
    }

    #[test]
    fn reset_restores_a_shipped_layout_and_keeps_the_old_file_aside() {
        let home = scratch("reset");
        install(&home).unwrap();
        std::fs::write(path(&home, "main"), r#"{"id":"root","type":"row","children":[]}"#).unwrap();
        visibility(&home, "main", "root", Some(false)).unwrap();
        reset(&home, "main").unwrap();
        assert_eq!(std::fs::read_to_string(path(&home, "main")).unwrap(), SHIPPED[0].1);
        assert!(dir(&home).join("main.json.old").exists());
        assert!(!state_path(&home, "main").exists());
        reset(&home, "main").unwrap();
        assert!(dir(&home).join("main.json.old-2").exists(), "never over an older one");
        assert!(reset(&home, "mine").unwrap_err().contains("isn't a layout"));
    }

    #[test]
    fn run_takes_the_commands_arguments_as_a_key_the_palette_or_a_script_gives_them() {
        let home = scratch("run");
        assert_eq!(run(&home, "layout.hide", &json!({"id": "sidebar"})).unwrap().shown, "main");
        assert!(!view(&load(&home, "main")).sidebar_shown);
        run(&home, "layout.toggle", &json!({"id": "sidebar"})).unwrap();
        assert!(view(&load(&home, "main")).sidebar_shown);
        run(&home, "layout.resize", &json!({"id": "sidebar", "px": "300"})).unwrap();
        assert_eq!(view(&load(&home, "main")).sidebar_px, 300.0);
        assert!(run(&home, "layout.resize", &json!({"id": "sidebar"})).is_err());
        assert!(run(&home, "layout.show", &json!({})).unwrap_err().contains("missing required argument id"));
        assert_eq!(run(&home, "layout.switch", &json!({"name": "vertical"})).unwrap().shown, "vertical");
        assert_eq!(run(&home, "layout.clone", &json!({"name": "vertical", "as": "mine"})).unwrap().shown, "mine");
        let tree = serde_json::to_string(&load(&home, "mine").tree).unwrap();
        assert!(run(&home, "layout.set", &json!({"layout": tree})).is_ok(), "a layout as JSON text");
        assert_eq!(run(&home, "layout.reset", &json!({"name": "vertical"})).unwrap().shown, "vertical");
        assert!(run(&home, "layout.nope", &json!({})).is_err());
    }

    #[test]
    fn a_broken_file_shows_the_shipped_layout_and_says_why() {
        let home = scratch("broken");
        install(&home).unwrap();
        std::fs::write(path(&home, "main"), "{ nope").unwrap();
        let e = load(&home, "main");
        assert!(e.problem.contains("main.json"), "{}", e.problem);
        assert!(view(&e).sidebar_shown, "the shipped one stands in");
        std::fs::write(path(&home, "main"), r#"{"id":"root","type":"nonsense"}"#).unwrap();
        assert!(load(&home, "main").problem.contains("nonsense"));
    }

    #[test]
    fn the_clicks_file_is_0_1_27s_and_keeps_what_it_does_not_know() {
        let home = scratch("compat");
        install(&home).unwrap();
        std::fs::create_dir_all(dir(&home).join(".state")).unwrap();
        // The shape 0.1.27 wrote: nodes with size and hidden, a theme and floats of its own.
        std::fs::write(state_path(&home, "main"), r#"{"nodes":{"sidebar":{"size":{"px":300.0},"hidden":true}},"floats":{"x":{"hidden":true}},"theme":"graphite"}"#).unwrap();
        let v = view(&load(&home, "main"));
        assert!(!v.sidebar_shown && v.sidebar_px == 300.0);
        visibility(&home, "main", "sidebar", Some(true)).unwrap();
        let text = std::fs::read_to_string(state_path(&home, "main")).unwrap();
        assert!(text.contains("\"floats\"") && text.contains("\"theme\""), "what the app has no use for stays: {text}");
    }
}
