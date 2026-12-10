//! The workspace layout document (`regina-app`) kept in the regina core
//! (`doc.get`/`doc.set`) and shared with the desktop app, which must be able to
//! read it back unchanged. Spaces hold tabs, and a tab holds a pane tree this
//! module treats as opaque (`root`): every key it does not know about is kept
//! in the `rest` maps and written back as it came.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

use serde::{Deserialize, Serialize};

use crate::panes::{self, Axis};
use serde_json::{Map, Value};

/// The pane tree of a tab that has none yet: one empty row.
fn default_root() -> Value {
    serde_json::json!({"id": "", "type": "row", "children": []})
}

/// One `RandomState` hash of a fixed input: 64 bits that differ between calls.
fn random_bits() -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(0x9e37_79b9_7f4a_7c15);
    hasher.finish()
}

/// A new id: `prefix` and 32 lowercase hex digits, e.g. `sp1a2b…` for "sp".
pub fn fresh_id(prefix: &str) -> String {
    format!("{prefix}{:016x}{:016x}", random_bits(), random_bits())
}

/// The whole document: every space, plus whatever else the desktop app keeps.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Document {
    pub spaces: Vec<Space>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// A workspace: a named folder holding tabs (and its own unknown keys).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Space {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub tabs: Vec<Tab>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// One tab: a name, the pane tree, and the floats and flags next to them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tab {
    pub id: String,
    pub name: String,
    pub root: Value,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl Default for Tab {
    fn default() -> Self {
        Self { id: String::new(), name: String::new(), root: default_root(), rest: Map::new() }
    }
}

impl Tab {
    /// A tab holding one block: the container is the tab id, a row with a single
    /// pane, as the desktop app's tabs start out.
    pub fn new(id: &str, pane_id: &str, terminal: &str) -> Tab {
        let root = serde_json::json!({
            "id": id,
            "type": "row",
            "children": [
                {"id": pane_id, "type": "block", "content": {"terminal": terminal}},
            ],
        });
        Tab { id: id.to_string(), name: String::new(), root, rest: Map::new() }
    }

    /// Every terminal in the tab, in tree order, floats included, deduplicated.
    pub fn terminals(&self) -> Vec<String> {
        let mut found = Vec::new();
        collect_terminals(&self.root, &mut found);
        if let Some(floating) = self.rest.get("floating") {
            collect_terminals(floating, &mut found);
        }
        found
    }

    /// Whether anything is left in the tab: a block in the tree, or a floating window.
    pub fn has_blocks(&self) -> bool {
        fn blocks(value: &Value) -> bool {
            let Value::Object(map) = value else { return false };
            if map.get("type").and_then(Value::as_str) == Some("block") {
                return true;
            }
            map.get("children").and_then(Value::as_array).is_some_and(|c| c.iter().any(blocks))
        }
        let floating = self.rest.get("floating").and_then(Value::as_array).is_some_and(|f| !f.is_empty());
        blocks(&self.root) || floating
    }

    /// Whether the user named this tab by hand (so the desktop app keeps it).
    pub fn manual_name(&self) -> bool {
        matches!(self.rest.get("manual_name"), Some(Value::Bool(true)))
    }

    /// Names the tab: trimmed, and empty clears the manual-name flag.
    pub fn set_name(&mut self, name: &str) {
        let name = name.trim();
        self.name = name.to_string();
        if name.is_empty() {
            self.rest.remove("manual_name");
        } else {
            self.rest.insert("manual_name".to_string(), Value::Bool(true));
        }
    }

    /// What to show for the tab: its name, else its place in the space.
    pub fn label(&self, index: usize) -> String {
        let name = self.name.trim();
        if name.is_empty() {
            (index + 1).to_string()
        } else {
            name.to_string()
        }
    }
}

/// Walks `value` for `content.terminal` strings, keeping the first of each.
fn collect_terminals(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(content)) = map.get("content") {
                if let Some(Value::String(terminal)) = content.get("terminal") {
                    if !terminal.is_empty() && !found.iter().any(|seen| seen == terminal) {
                        found.push(terminal.clone());
                    }
                }
            }
            for child in map.values() {
                collect_terminals(child, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_terminals(item, found);
            }
        }
        _ => {}
    }
}

/// Rewrites every terminal id in `value`, wherever it sits.
///
/// A machine's document holds its terminals under their local ids (`t7`); the
/// host's list has them as `M/t7`, so the same tree is read and written with a
/// prefix on the way through (`map_terminals` with `|t| format!("{m}/{t}")`) and
/// without it on the way back.
pub fn map_terminals(v: &mut Value, f: &dyn Fn(&str) -> String) {
    match v {
        Value::Object(map) => {
            if let Some(Value::Object(content)) = map.get_mut("content") {
                if let Some(Value::String(terminal)) = content.get_mut("terminal") {
                    if !terminal.is_empty() {
                        let changed = f(terminal.as_str());
                        *terminal = changed;
                    }
                }
            }
            for child in map.values_mut() {
                map_terminals(child, f);
            }
        }
        Value::Array(items) => {
            for item in items {
                map_terminals(item, f);
            }
        }
        _ => {}
    }
}

impl Space {
    /// The machine whose document this space lives in (`rest["machine"]`), if
    /// it is not the host core's own.
    pub fn machine(&self) -> Option<&str> {
        self.rest.get("machine").and_then(Value::as_str).filter(|m| !m.is_empty())
    }

    /// This space as the host's list shows it: marked with its machine and with
    /// every terminal under the machine's name (`t7` becomes `M/t7`).
    pub fn qualified(&self, machine: &str) -> Space {
        let prefix = format!("{machine}/");
        let qualify = |t: &str| if t.starts_with(&prefix) { t.to_string() } else { format!("{machine}/{t}") };
        let mut space = self.clone();
        space.rest.insert("machine".to_string(), Value::String(machine.to_string()));
        for tab in &mut space.tabs {
            map_terminals(&mut tab.root, &qualify);
            if let Some(floating) = tab.rest.get_mut("floating") {
                map_terminals(floating, &qualify);
            }
        }
        space
    }

    /// What to show for the space: its name, else the folder's last part.
    pub fn label(&self) -> String {
        let name = self.name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
        let folder = self.folder.trim().trim_end_matches(['/', '\\']);
        let base = folder.rsplit(['/', '\\']).next().unwrap_or("").trim();
        if base.is_empty() {
            "Space".to_string()
        } else {
            base.to_string()
        }
    }

    /// Every terminal in the space's tabs, in tab and tree order.
    pub fn terminals(&self) -> Vec<String> {
        self.tabs.iter().flat_map(|tab| tab.terminals()).collect()
    }
}

/// A change to the document; [`Document::apply`] says whether it did anything.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    AddSpace { space: Space },
    AddTab { space: String, tab: Tab, at: Option<usize> },
    RenameSpace { id: String, name: String },
    RenameTab { space: String, tab: String, name: String },
    CloseSpace { id: String },
    CloseTab { space: String, tab: String },
    MoveSpace { id: String, to: usize },
    MoveTab { space: String, tab: String, to: usize },
    /// Splits a pane of a tab's tree: `new_pane` holding `terminal` goes after `target` along `axis`.
    SplitPane { space: String, tab: String, target: String, axis: Axis, new_pane: String, terminal: String, container: String },
    /// Takes a pane out of the tree (the tab closes with its last pane, the space with its last tab).
    RemovePane { space: String, tab: String, pane: String },
    /// Swaps two panes' places. `a_first`: `a` came before `b` when the edit was made (a replay on a tree that already has it is a no-op).
    SwapPanes { space: String, tab: String, a: String, b: String, a_first: bool },
    /// Sets children's weights (absolute, so a replay lands the same).
    SetWeights { space: String, tab: String, container: String, weights: Vec<(String, f64)> },
    /// Names a pane (an empty name: unnamed again).
    TitlePane { space: String, tab: String, pane: String, title: String },
    /// Floats a pane: out of its tree into a window of its own over the tab, on top (`rect`: fractions of the tab).
    FloatPane { space: String, tab: String, pane: String, rect: Option<[f64; 4]> },
    /// Docks a window (its id, or one of its panes) back beside a tiled pane, keeping its splits.
    DockFloat { space: String, tab: String, float: String, beside: Option<String>, container: String },
    /// Changes a window: move/resize, minimize, hide, raise. Absent fields stay as they are.
    SetFloat { space: String, tab: String, float: String, rect: Option<[f64; 4]>, minimized: Option<bool>, hidden: Option<bool>, raise: bool },
    /// Moves a pane beside another pane of the tab, on one of its sides, into whichever tree holds the target.
    MovePane { space: String, tab: String, pane: String, target: String, edge: crate::panes::Dir, container: String },
}

impl Op {
    /// The space the op is about (for a new space, the space it adds).
    pub fn space_id(&self) -> &str {
        match self {
            Op::AddSpace { space } => &space.id,
            Op::MoveSpace { id, .. } | Op::CloseSpace { id } | Op::RenameSpace { id, .. } => id,
            Op::AddTab { space, .. }
            | Op::RenameTab { space, .. }
            | Op::CloseTab { space, .. }
            | Op::MoveTab { space, .. }
            | Op::SplitPane { space, .. }
            | Op::RemovePane { space, .. }
            | Op::SwapPanes { space, .. }
            | Op::SetWeights { space, .. }
            | Op::TitlePane { space, .. }
            | Op::FloatPane { space, .. }
            | Op::DockFloat { space, .. }
            | Op::SetFloat { space, .. }
            | Op::MovePane { space, .. } => space,
        }
    }

    /// The op as the machine's own document wants it: terminal ids without the
    /// `machine/` prefix, and no machine marker on a new space.
    pub fn unqualified(&self, machine: &str) -> Op {
        let prefix = format!("{machine}/");
        let strip = |t: &str| t.strip_prefix(&prefix).map(str::to_string).unwrap_or_else(|| t.to_string());
        let mut op = self.clone();
        match &mut op {
            Op::AddSpace { space } => {
                space.rest.remove("machine");
                for tab in &mut space.tabs {
                    map_terminals(&mut tab.root, &strip);
                    if let Some(floating) = tab.rest.get_mut("floating") {
                        map_terminals(floating, &strip);
                    }
                }
            }
            Op::AddTab { tab, .. } => {
                map_terminals(&mut tab.root, &strip);
                if let Some(floating) = tab.rest.get_mut("floating") {
                    map_terminals(floating, &strip);
                }
            }
            Op::SplitPane { terminal, .. } => {
                let local = strip(terminal);
                *terminal = local;
            }
            _ => {}
        }
        op
    }
}

impl Document {
    /// The space with this id, if it is there.
    pub fn space(&self, id: &str) -> Option<&Space> {
        self.spaces.iter().find(|space| space.id == id)
    }

    /// The tab with this id, if both it and its space are there.
    pub fn tab(&self, space: &str, tab: &str) -> Option<&Tab> {
        self.space(space)?.tabs.iter().find(|found| found.id == tab)
    }

    /// Runs `edit` on a tab; whether it changed anything.
    fn tab_edit(&mut self, space: &str, tab: &str, edit: impl FnOnce(&mut Tab) -> bool) -> bool {
        let Some(space) = self.spaces.iter_mut().find(|found| found.id == space) else { return false };
        let Some(tab) = space.tabs.iter_mut().find(|found| found.id == tab) else { return false };
        edit(tab)
    }

    /// Runs `edit` on the tree holding `pane`: the tab's tiled one, or a floating window's.
    fn pane_edit(&mut self, space: &str, tab: &str, pane: &str, edit: impl FnOnce(&mut Value) -> bool) -> bool {
        self.tab_edit(space, tab, |t| crate::floats::edit_tree(t, pane, edit))
    }

    /// Applies one change, answering whether the document changed.
    pub fn apply(&mut self, op: &Op) -> bool {
        match op {
            Op::AddSpace { space } => {
                if self.space(&space.id).is_some() {
                    return false;
                }
                self.spaces.push(space.clone());
                true
            }
            Op::AddTab { space, tab, at } => {
                let Some(target) = self.spaces.iter_mut().find(|found| &found.id == space) else {
                    return false;
                };
                if target.tabs.iter().any(|found| found.id == tab.id) {
                    return false;
                }
                let index = match at {
                    Some(at) => (*at).min(target.tabs.len()),
                    None => target.tabs.len(),
                };
                target.tabs.insert(index, tab.clone());
                true
            }
            Op::RenameSpace { id, name } => {
                let Some(target) = self.spaces.iter_mut().find(|found| &found.id == id) else {
                    return false;
                };
                let name = name.trim();
                if target.name == name {
                    return false;
                }
                target.name = name.to_string();
                true
            }
            Op::RenameTab { space, tab, name } => {
                let Some(target_space) = self.spaces.iter_mut().find(|found| &found.id == space)
                else {
                    return false;
                };
                let Some(target_tab) = target_space.tabs.iter_mut().find(|found| &found.id == tab)
                else {
                    return false;
                };
                if target_tab.name == name.trim() && !target_tab.manual_name() && name.trim().is_empty() {
                    return false;
                }
                let before = target_tab.clone();
                target_tab.set_name(name);
                *target_tab != before
            }
            Op::CloseSpace { id } => {
                let Some(index) = self.spaces.iter().position(|found| &found.id == id) else {
                    return false;
                };
                self.spaces.remove(index);
                true
            }
            Op::CloseTab { space, tab } => {
                let Some(index) = self.spaces.iter().position(|found| &found.id == space) else {
                    return false;
                };
                let Some(tab_index) =
                    self.spaces[index].tabs.iter().position(|found| &found.id == tab)
                else {
                    return false;
                };
                self.spaces[index].tabs.remove(tab_index);
                if self.spaces[index].tabs.is_empty() {
                    self.spaces.remove(index);
                }
                true
            }
            Op::MoveSpace { id, to } => {
                let Some(from) = self.spaces.iter().position(|found| &found.id == id) else {
                    return false;
                };
                let to = (*to).min(self.spaces.len() - 1);
                if to == from {
                    return false;
                }
                let space = self.spaces.remove(from);
                self.spaces.insert(to, space);
                true
            }
            Op::SplitPane { space, tab, target, axis, new_pane, terminal, container } => {
                self.pane_edit(space, tab, target, |root| panes::split(root, target, *axis, new_pane, terminal, container))
            }
            Op::SwapPanes { space, tab, a, b, a_first } => self.pane_edit(space, tab, a, |root| panes::swap(root, a, b, *a_first)),
            Op::TitlePane { space, tab, pane, title } => self.pane_edit(space, tab, pane, |root| panes::set_title(root, pane, title)),
            Op::SetWeights { space, tab, container, weights } => {
                self.tab_edit(space, tab, |t| crate::floats::edit_container(t, container, |root| panes::set_weights(root, container, weights)))
            }
            Op::RemovePane { space, tab, pane } => {
                if !self.tab_edit(space, tab, |t| crate::floats::remove_pane(t, pane).is_some()) {
                    return false;
                }
                let empty = self.tab(space, tab).is_some_and(|t| !t.has_blocks());
                if empty {
                    self.apply(&Op::CloseTab { space: space.clone(), tab: tab.clone() });
                }
                true
            }
            Op::FloatPane { space, tab, pane, rect } => self.tab_edit(space, tab, |t| crate::floats::float_pane(t, pane, *rect)),
            Op::DockFloat { space, tab, float, beside, container } => {
                self.tab_edit(space, tab, |t| crate::floats::dock(t, float, beside.as_deref(), container))
            }
            Op::SetFloat { space, tab, float, rect, minimized, hidden, raise } => {
                self.tab_edit(space, tab, |t| crate::floats::set(t, float, *rect, *minimized, *hidden, *raise))
            }
            Op::MovePane { space, tab, pane, target, edge, container } => {
                self.tab_edit(space, tab, |t| crate::floats::move_pane(t, pane, target, *edge, container))
            }
            Op::MoveTab { space, tab, to } => {
                let Some(target) = self.spaces.iter_mut().find(|found| &found.id == space) else {
                    return false;
                };
                let Some(from) = target.tabs.iter().position(|found| &found.id == tab) else {
                    return false;
                };
                let to = (*to).min(target.tabs.len() - 1);
                if to == from {
                    return false;
                }
                let moved = target.tabs.remove(from);
                target.tabs.insert(to, moved);
                true
            }
        }
    }

    /// Reads a document from the core; `null` (no document yet) is empty.
    pub fn from_value(value: &Value) -> Result<Document, String> {
        if value.is_null() {
            return Ok(Document::default());
        }
        serde_json::from_value(value.clone())
            .map_err(|err| format!("Cannot read this machine's layout: {err}"))
    }

    /// The document as the core stores it, unknown keys included.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
    {
      "version_note": 3,
      "spaces": [
        {
          "id": "sp1",
          "name": "",
          "folder": "/w/projects",
          "color": "teal",
          "sidebar_width": 240,
          "tabs": [
            {
              "id": "tb1",
              "name": "",
              "manual_name": true,
              "scrollback_cache": 64,
              "root": {
                "id": "tb1",
                "type": "row",
                "children": [
                  { "id": "p1", "type": "block", "content": { "terminal": "t1" } },
                  {
                    "id": "col1",
                    "type": "column",
                    "children": [
                      { "id": "p2", "type": "block", "content": { "terminal": "t2" } },
                      { "id": "p3", "type": "block", "content": { "terminal": "t3" } }
                    ]
                  }
                ]
              },
              "floating": [
                {
                  "pane": { "id": "q", "type": "block", "content": { "terminal": "t2" } },
                  "rect": [0.2, 0.2, 0.6, 0.6]
                }
              ]
            },
            {
              "id": "tb2",
              "name": "",
              "root": { "id": "tb2", "type": "row", "children": [] }
            }
          ]
        },
        { "id": "sp2", "name": "Docs", "folder": "", "tabs": [] }
      ]
    }
    "#;

    fn fixture_value() -> Value {
        serde_json::from_str(FIXTURE).expect("fixture is json")
    }

    fn fixture_document() -> Document {
        Document::from_value(&fixture_value()).expect("fixture parses")
    }

    #[test]
    fn round_trip_keeps_every_unknown_key() {
        let value = fixture_value();
        let doc = Document::from_value(&value).expect("fixture parses");
        assert_eq!(doc.to_value(), value, "written back exactly as read");

        let mut renamed = doc.clone();
        assert!(renamed.apply(&Op::RenameSpace { id: "sp1".into(), name: "Work".into() }));
        assert!(renamed.apply(&Op::RenameTab {
            space: "sp1".into(),
            tab: "tb2".into(),
            name: "Deploy".into(),
        }));
        let after = renamed.to_value();
        assert_eq!(after["version_note"], serde_json::json!(3));
        let space = &after["spaces"][0];
        assert_eq!(space["color"], serde_json::json!("teal"));
        assert_eq!(space["sidebar_width"], serde_json::json!(240));
        assert_eq!(space["name"], serde_json::json!("Work"));
        let first_tab = &space["tabs"][0];
        assert_eq!(first_tab["scrollback_cache"], serde_json::json!(64));
        assert_eq!(first_tab["manual_name"], serde_json::json!(true));
        assert_eq!(first_tab["floating"][0]["rect"], serde_json::json!([0.2, 0.2, 0.6, 0.6]));
        assert_eq!(first_tab["root"], fixture_value()["spaces"][0]["tabs"][0]["root"]);
        assert_eq!(space["tabs"][1]["name"], serde_json::json!("Deploy"));
    }

    #[test]
    fn omitted_fields_get_their_defaults() {
        let value = serde_json::json!({"spaces":[{"id":"s","tabs":[{"id":"t"}]}]});
        let doc = Document::from_value(&value).expect("minimal document parses");
        let space = doc.space("s").expect("the space is there");
        assert_eq!(space.name, "");
        assert_eq!(space.folder, "");
        let tab = doc.tab("s", "t").expect("the tab is there");
        assert_eq!(tab.name, "");
        assert_eq!(tab.root, serde_json::json!({"id": "", "type": "row", "children": []}));
        assert!(!tab.manual_name());

        let empty = serde_json::json!({});
        assert_eq!(Document::from_value(&empty).unwrap(), Document::default());
        assert_eq!(Document::from_value(&Value::Null).unwrap(), Document::default());
        assert!(Document::from_value(&serde_json::json!({"spaces": 4})).is_err());
    }

    #[test]
    fn terminals_in_tree_order_with_floats_and_no_repeats() {
        let value = serde_json::json!({
            "spaces": [{
                "id": "s",
                "tabs": [{
                    "id": "t",
                    "root": {"id": "t", "type": "row", "children": [
                        {"id": "a", "type": "block", "content": {"terminal": "t1"}},
                        {"id": "b", "type": "row", "children": [
                            {"id": "c", "type": "block", "content": {"terminal": "t2"}},
                            {"id": "d", "type": "block", "content": {"terminal": ""}}
                        ]}
                    ]},
                    "floating": [
                        {
                            "pane": {"id": "f1", "type": "block", "content": {"terminal": "t3"}},
                            "rect": [0.1, 0.1, 0.2, 0.2]
                        },
                        {"content": {"terminal": "t4"}},
                        {"pane": {"id": "f2", "type": "block", "content": {"terminal": "t1"}}}
                    ]
                }]
            }]
        });
        let doc = Document::from_value(&value).expect("document parses");
        let tab = doc.tab("s", "t").expect("the tab is there");
        assert_eq!(tab.terminals(), vec!["t1", "t2", "t3", "t4"]);
        assert_eq!(doc.space("s").unwrap().terminals(), vec!["t1", "t2", "t3", "t4"]);

        let fixture = fixture_document();
        let tab = fixture.tab("sp1", "tb1").unwrap();
        assert_eq!(tab.terminals(), vec!["t1", "t2", "t3"]);
        assert_eq!(fixture.space("sp1").unwrap().terminals(), vec!["t1", "t2", "t3"]);
        assert!(fixture.tab("sp1", "tb2").unwrap().terminals().is_empty());
        assert_eq!(Tab::new("tb9", "p9", "t9").terminals(), vec!["t9"]);
    }

    #[test]
    fn each_op_changes_what_it_says() {
        let mut doc = fixture_document();

        let new_space = Space { id: "sp3".into(), name: "Fresh".into(), ..Default::default() };
        assert!(doc.apply(&Op::AddSpace { space: new_space.clone() }));
        assert_eq!(doc.spaces.last().unwrap().id, "sp3");
        assert!(!doc.apply(&Op::AddSpace { space: new_space }), "same id twice");

        assert!(doc.apply(&Op::AddTab {
            space: "sp1".into(),
            tab: Tab::new("tb0", "p0", "t0"),
            at: Some(0),
        }));
        assert_eq!(doc.space("sp1").unwrap().tabs[0].id, "tb0");
        assert!(doc.apply(&Op::AddTab {
            space: "sp1".into(),
            tab: Tab::new("tb9", "p9", "t9"),
            at: Some(99),
        }));
        assert_eq!(doc.space("sp1").unwrap().tabs.last().unwrap().id, "tb9");
        assert!(doc.apply(&Op::AddTab {
            space: "sp1".into(),
            tab: Tab::new("tb8", "p8", "t8"),
            at: None,
        }));
        assert_eq!(doc.space("sp1").unwrap().tabs.last().unwrap().id, "tb8");
        assert!(!doc.apply(&Op::AddTab {
            space: "sp1".into(),
            tab: Tab::new("tb1", "p7", "t7"),
            at: None,
        }));
        assert!(!doc.apply(&Op::AddTab {
            space: "nope".into(),
            tab: Tab::new("tb7", "p7", "t7"),
            at: None,
        }));

        assert!(doc.apply(&Op::RenameSpace { id: "sp1".into(), name: "  Work  ".into() }));
        assert_eq!(doc.space("sp1").unwrap().name, "Work");
        assert!(!doc.apply(&Op::RenameSpace { id: "sp1".into(), name: " Work ".into() }));

        assert!(doc.apply(&Op::RenameTab {
            space: "sp1".into(),
            tab: "tb2".into(),
            name: "  Deploy ".into(),
        }));
        let tab = doc.tab("sp1", "tb2").unwrap();
        assert_eq!(tab.name, "Deploy");
        assert!(tab.manual_name());
        assert!(!doc.apply(&Op::RenameTab {
            space: "sp1".into(),
            tab: "tb2".into(),
            name: "Deploy".into(),
        }));

        assert!(doc.apply(&Op::MoveSpace { id: "sp1".into(), to: 99 }));
        assert_eq!(doc.spaces.last().unwrap().id, "sp1");
        assert!(doc.apply(&Op::MoveSpace { id: "sp1".into(), to: 0 }));
        assert_eq!(doc.spaces.first().unwrap().id, "sp1");
        assert!(!doc.apply(&Op::MoveSpace { id: "sp1".into(), to: 0 }));

        assert!(doc.apply(&Op::MoveTab { space: "sp1".into(), tab: "tb9".into(), to: 0 }));
        assert_eq!(doc.space("sp1").unwrap().tabs[0].id, "tb9");
        assert!(doc.apply(&Op::MoveTab { space: "sp1".into(), tab: "tb9".into(), to: 99 }));
        assert_eq!(doc.space("sp1").unwrap().tabs.last().unwrap().id, "tb9");
        assert!(!doc.apply(&Op::MoveTab { space: "sp1".into(), tab: "tb9".into(), to: 99 }));
        assert!(!doc.apply(&Op::MoveTab { space: "nope".into(), tab: "tb9".into(), to: 0 }));
        assert!(!doc.apply(&Op::MoveTab { space: "sp1".into(), tab: "nope".into(), to: 0 }));

        let before = doc.clone();
        assert!(!doc.apply(&Op::CloseSpace { id: "nope".into() }));
        assert!(!doc.apply(&Op::CloseTab { space: "sp1".into(), tab: "nope".into() }));
        assert!(!doc.apply(&Op::CloseTab { space: "nope".into(), tab: "tb1".into() }));
        assert!(!doc.apply(&Op::RenameSpace { id: "nope".into(), name: "x".into() }));
        assert!(!doc.apply(&Op::RenameTab {
            space: "sp1".into(),
            tab: "nope".into(),
            name: "x".into(),
        }));
        assert!(!doc.apply(&Op::MoveSpace { id: "nope".into(), to: 0 }));
        assert_eq!(doc, before, "unknown ids change nothing");

        assert!(doc.apply(&Op::CloseTab { space: "sp1".into(), tab: "tb1".into() }));
        assert!(doc.tab("sp1", "tb1").is_none());
        assert!(doc.apply(&Op::CloseSpace { id: "sp2".into() }));
        assert!(doc.space("sp2").is_none());
        assert!(!doc.apply(&Op::CloseSpace { id: "sp2".into() }));
    }

    #[test]
    fn closing_a_spaces_last_tab_closes_the_space() {
        let value = serde_json::json!({
            "spaces": [
                {"id": "solo", "tabs": [{"id": "only"}]},
                {"id": "other", "tabs": [{"id": "a"}, {"id": "b"}]}
            ]
        });
        let mut doc = Document::from_value(&value).unwrap();
        assert!(doc.apply(&Op::CloseTab { space: "other".into(), tab: "a".into() }));
        assert!(doc.space("other").is_some());
        assert!(doc.apply(&Op::CloseTab { space: "solo".into(), tab: "only".into() }));
        assert!(doc.space("solo").is_none());
        assert!(doc.apply(&Op::CloseTab { space: "other".into(), tab: "b".into() }));
        assert!(doc.space("other").is_none());
        assert!(doc.spaces.is_empty());
    }

    #[test]
    fn replaying_ops_on_a_reread_document_lands_the_same() {
        let ops = vec![
            Op::AddSpace {
                space: Space { id: "sp3".into(), name: "Fresh".into(), ..Default::default() },
            },
            Op::AddTab { space: "sp3".into(), tab: Tab::new("tb9", "p9", "t9"), at: Some(0) },
            Op::RenameSpace { id: "sp1".into(), name: "Work".into() },
            Op::RenameTab { space: "sp1".into(), tab: "tb1".into(), name: "Shell".into() },
            Op::MoveTab { space: "sp1".into(), tab: "tb2".into(), to: 0 },
            Op::MoveSpace { id: "sp2".into(), to: 0 },
            Op::AddTab { space: "sp1".into(), tab: Tab::new("tb1", "p10", "t10"), at: None },
        ];

        let mut original = fixture_document();
        for op in &ops {
            original.apply(op);
        }

        let mut retried = Document::from_value(&original.to_value()).unwrap();
        assert_eq!(retried, original, "a read of the written document is the same");
        for op in &ops {
            assert!(!retried.apply(op), "a replay is a no-op: {op:?}");
        }
        assert_eq!(retried.to_value(), original.to_value());
    }

    #[test]
    fn a_qualified_space_comes_back_unqualified() {
        let value = serde_json::json!({
            "id": "s1", "name": "box work", "folder": "/w/proj", "color": "teal",
            "tabs": [{
                "id": "tb", "manual_name": true,
                "root": {"id": "tb", "type": "row", "children": [
                    {"id": "p1", "type": "block", "content": {"terminal": "t1"}},
                    {"id": "col", "type": "column", "children": [
                        {"id": "p2", "type": "block", "content": {"terminal": "t2"}},
                        {"id": "p3", "type": "block", "content": {"terminal": ""}}
                    ]}
                ]},
                "floating": [{"pane": {"id": "f", "type": "block", "content": {"terminal": "t2"}}, "rect": [0.1, 0.1, 0.5, 0.5]}]
            }]
        });
        let space: Space = serde_json::from_value(value).expect("the space parses");
        assert_eq!(space.machine(), None);
        let op = Op::AddSpace { space };

        let Op::AddSpace { space } = op.clone() else { panic!("a space") };
        let qualified = space.qualified("box");
        assert_eq!(qualified.machine(), Some("box"));
        assert_eq!(qualified.terminals(), vec!["box/t1", "box/t2"], "every terminal, floats included");
        assert_eq!(qualified.rest["color"], serde_json::json!("teal"));
        // Qualifying twice is the same as once; an already qualified id is not doubled.
        assert_eq!(qualified.qualified("box").terminals(), vec!["box/t1", "box/t2"]);

        let back = Op::AddSpace { space: qualified }.unqualified("box");
        assert_eq!(back, op, "qualified then unqualified is the same space again");
        assert_eq!(back.space_id(), "s1");

        let split = Op::SplitPane {
            space: "s1".into(),
            tab: "tb".into(),
            target: "p1".into(),
            axis: Axis::Row,
            new_pane: "p4".into(),
            terminal: "box/t4".into(),
            container: "c".into(),
        };
        assert_eq!(split.space_id(), "s1");
        let Op::SplitPane { terminal, .. } = split.unqualified("box") else { panic!("a split") };
        assert_eq!(terminal, "t4");

        // An edit of a space that is not the machine's is left alone.
        let rename = Op::RenameSpace { id: "other".into(), name: "x".into() };
        assert_eq!(rename.clone().unqualified("box"), rename);
    }

    #[test]
    fn labels_come_from_names_folders_and_numbers() {
        let named = Space { id: "a".into(), name: "  Work  ".into(), ..Default::default() };
        assert_eq!(named.label(), "Work");

        let from_folder = Space {
            id: "b".into(),
            folder: "/w/projects/regina/".into(),
            ..Default::default()
        };
        assert_eq!(from_folder.label(), "regina");

        let windows = Space {
            id: "c".into(),
            folder: "C:\\w\\legacy\\".into(),
            ..Default::default()
        };
        assert_eq!(windows.label(), "legacy");

        let bare = Space { id: "d".into(), ..Default::default() };
        assert_eq!(bare.label(), "Space");
        let slashes = Space { id: "e".into(), folder: "///".into(), ..Default::default() };
        assert_eq!(slashes.label(), "Space");

        let mut tab = Tab::new("tb1", "p1", "t1");
        assert_eq!(tab.label(0), "1");
        assert_eq!(tab.label(4), "5");
        tab.set_name("  Deploy  ");
        assert_eq!(tab.name, "Deploy");
        assert_eq!(tab.label(4), "Deploy");
        assert!(tab.manual_name());
        tab.set_name("   ");
        assert_eq!(tab.name, "");
        assert!(!tab.manual_name());
        assert_eq!(tab.label(1), "2");

        let mut doc = fixture_document();
        assert!(doc.apply(&Op::RenameTab {
            space: "sp1".into(),
            tab: "tb1".into(),
            name: String::new(),
        }));
        assert!(!doc.tab("sp1", "tb1").unwrap().manual_name(), "an empty rename clears the flag");
    }

    #[test]
    fn fresh_ids_differ_and_have_the_prefix_and_32_hex_digits() {
        for prefix in ["sp", "tb", "p"] {
            let first = fresh_id(prefix);
            let second = fresh_id(prefix);
            assert_ne!(first, second);
            assert_eq!(first.len(), prefix.len() + 32);
            let tail = &first[prefix.len()..];
            assert!(tail.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert!(first.starts_with(prefix));
        }
    }

    fn split_op(target: &str, axis: Axis, pane: &str, terminal: &str, container: &str) -> Op {
        Op::SplitPane {
            space: "sp1".into(),
            tab: "tb1".into(),
            target: target.into(),
            axis,
            new_pane: pane.into(),
            terminal: terminal.into(),
            container: container.into(),
        }
    }

    #[test]
    fn pane_ops_edit_the_tree_and_keep_every_other_key() {
        let mut doc = fixture_document();
        assert!(doc.apply(&split_op("p1", Axis::Column, "p9", "t9", "s9")));
        let tab = doc.tab("sp1", "tb1").unwrap();
        let mut found = tab.terminals();
        found.sort();
        assert_eq!(found, vec!["t1", "t2", "t3", "t9"]);
        assert_eq!(tab.rest["floating"], fixture_value()["spaces"][0]["tabs"][0]["floating"]);
        assert_eq!(tab.rest["scrollback_cache"], serde_json::json!(64));
        assert_eq!(doc.to_value()["spaces"][0]["color"], serde_json::json!("teal"));

        assert!(doc.apply(&Op::SwapPanes { space: "sp1".into(), tab: "tb1".into(), a: "p1".into(), b: "p3".into(), a_first: true }));
        assert_eq!(panes::panes(&doc.tab("sp1", "tb1").unwrap().root).iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), vec!["p3", "p9", "p2", "p1"]);

        assert!(doc.apply(&Op::SetWeights {
            space: "sp1".into(),
            tab: "tb1".into(),
            container: "s9".into(),
            weights: vec![("p3".into(), 3.0)],
        }));
        assert_eq!(doc.tab("sp1", "tb1").unwrap().root["children"][0]["children"][0]["size"], serde_json::json!({"weight": 3.0}));

        assert!(doc.apply(&Op::RemovePane { space: "sp1".into(), tab: "tb1".into(), pane: "p9".into() }));
        assert!(!doc.tab("sp1", "tb1").unwrap().terminals().contains(&"t9".to_string()));
    }

    #[test]
    fn replaying_pane_ops_on_a_reread_document_is_a_no_op() {
        let ops = vec![
            split_op("p1", Axis::Row, "p9", "t9", "s9"),
            split_op("p9", Axis::Column, "p8", "t8", "s8"),
            Op::SwapPanes { space: "sp1".into(), tab: "tb1".into(), a: "p1".into(), b: "p2".into(), a_first: true },
            Op::SetWeights { space: "sp1".into(), tab: "tb1".into(), container: "tb1".into(), weights: vec![("p2".into(), 2.5)] },
            Op::RemovePane { space: "sp1".into(), tab: "tb1".into(), pane: "p3".into() },
        ];
        let mut doc = fixture_document();
        for op in &ops {
            assert!(doc.apply(op), "{op:?}");
        }
        let mut again = Document::from_value(&doc.to_value()).unwrap();
        for op in &ops {
            assert!(!again.apply(op), "a replay changes nothing: {op:?}");
        }
        assert_eq!(again, doc);
    }

    #[test]
    fn removing_the_last_pane_closes_the_tab_and_then_the_space() {
        let mut doc = Document::from_value(&serde_json::json!({"spaces": [
            {"id": "a", "tabs": [{"id": "x", "root": {"id": "x", "type": "row", "children": [
                {"id": "p", "type": "block", "content": {"terminal": "t"}}]}}]},
            {"id": "b", "tabs": [
                {"id": "y", "root": {"id": "y", "type": "row", "children": [
                    {"id": "q", "type": "block", "content": {"terminal": "u"}}]}},
                {"id": "z", "root": {"id": "z", "type": "row", "children": [
                    {"id": "r", "type": "block", "content": {"terminal": "v"}}], },
                 "floating": [{"pane": {"id": "f", "type": "block", "content": {"terminal": "w"}}}]}]}]}))
        .unwrap();
        assert!(doc.apply(&Op::RemovePane { space: "b".into(), tab: "y".into(), pane: "q".into() }));
        assert!(doc.tab("b", "y").is_none() && doc.space("b").is_some(), "the tab goes, its sibling stays");
        // A tab whose floating window still holds a terminal is not empty.
        assert!(doc.apply(&Op::RemovePane { space: "b".into(), tab: "z".into(), pane: "r".into() }));
        assert!(doc.tab("b", "z").is_some());
        assert!(doc.apply(&Op::RemovePane { space: "a".into(), tab: "x".into(), pane: "p".into() }));
        assert!(doc.space("a").is_none(), "the space went with its last tab");
        assert!(!doc.apply(&Op::RemovePane { space: "a".into(), tab: "x".into(), pane: "p".into() }));
    }
}
