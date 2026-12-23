//! Regina Custom Blocks protocol types (`regina-block/1`).
//!
//! Pure, I/O-free definitions shared by `regina-core`, `regina-cli`, and
//! clients. External block plugins (TypeScript, Lua, or any other language)
//! speak this JSON-over-HTTP contract over loopback.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Protocol version advertised by block providers in `GET /manifest`.
pub const BLOCK_PROTOCOL_VERSION: &str = "regina-block/1";

/// UI rendering paradigm for a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "tui" => Some(BlockParadigm::Tui),
            "gui" => Some(BlockParadigm::Gui),
            _ => None,
        }
    }
}

/// Keybinding metadata advertised by a block type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockKeySpec {
    pub key: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// Custom RPC method metadata advertised by a block type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockMethodSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params_schema: Option<Value>,
}

/// One block type declared by a plugin provider's `GET /manifest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockTypeManifest {
    #[serde(rename = "type")]
    pub block_type: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Supported UI paradigms (must contain at least one of `"tui"` / `"gui"`).
    pub paradigms: Vec<BlockParadigm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_paradigm: Option<BlockParadigm>,
    #[serde(default)]
    pub methods: Vec<BlockMethodSpec>,
    /// Event names this block type subscribes to (e.g. `"terminal.status"`, `"*"`).
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub keys: Vec<BlockKeySpec>,
    #[serde(default)]
    pub supports_reload: bool,
}

impl BlockTypeManifest {
    pub fn resolved_default_paradigm(&self) -> Option<BlockParadigm> {
        if let Some(p) = self.default_paradigm
            && self.paradigms.contains(&p)
        {
            return Some(p);
        }
        self.paradigms.first().copied()
    }

    pub fn supports(&self, p: BlockParadigm) -> bool {
        self.paradigms.contains(&p)
    }

    pub fn subscribes_to(&self, event_type: &str) -> bool {
        self.events.iter().any(|e| {
            e == "*"
                || e == event_type
                || e.strip_suffix(".*")
                    .is_some_and(|prefix| event_type.starts_with(prefix))
        })
    }
}

/// Manifest returned by a block provider on `GET /manifest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderManifest {
    #[serde(default = "default_protocol")]
    pub protocol: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub runtime: String,
    pub types: Vec<BlockTypeManifest>,
}

fn default_protocol() -> String {
    BLOCK_PROTOCOL_VERSION.to_string()
}

/// Validate a block type name (e.g. `"file-explorer-tui"`, `"agents.board"`).
pub fn valid_block_type_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
        && name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
}

/// Validate a loopback HTTP provider URL (`http://127.0.0.1:<port>[/prefix]` or `http://localhost:<port>[/prefix]`).
pub fn parse_loopback_url(url: &str) -> Option<(String, u16, String)> {
    let rest = url.trim().strip_prefix("http://")?;
    let (hostport, prefix) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].trim_end_matches('/')),
        None => (rest, ""),
    };
    let (host, port_str) = if let Some(h) = hostport.strip_prefix('[') {
        let (h, p) = h.split_once("]:")?;
        (h.to_string(), p)
    } else {
        let (h, p) = hostport.rsplit_once(':')?;
        (h.to_string(), p)
    };
    let port: u16 = port_str.parse().ok()?;
    let loopback = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    let clean_prefix = !prefix.bytes().any(|b| b <= 0x20 || b == 0x7f);
    (loopback && port != 0 && clean_prefix).then(|| (host, port, prefix.to_string()))
}

// ------------------------------------------------------------------ TUI Frame

/// Styled text span inside a TUI line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiSpan {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dim: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub inverse: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One row of a TUI frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiLine {
    #[serde(default)]
    pub spans: Vec<TuiSpan>,
    /// Shorthand plain text when `spans` is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Cursor position in a TUI frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiCursor {
    pub row: u16,
    pub col: u16,
    #[serde(default = "default_true")]
    pub visible: bool,
}

fn default_true() -> bool {
    true
}

/// Inline input prompt rendered at the bottom of a TUI block (e.g. filter `/` or new file `n`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiPrompt {
    pub label: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
}

/// Complete TUI frame returned by `POST /instances/draw`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiFrame {
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub lines: Vec<TuiLine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<TuiCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<TuiPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_bar: Option<String>,
    /// Optional pre-rendered ANSI string for direct terminal output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ansi: Option<String>,
}

// ------------------------------------------------------------------ GUI View

/// Action button shown in a GUI toolbar or view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuiAction {
    pub id: String,
    pub label: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// Breadcrumb segment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuiBreadcrumb {
    pub label: String,
    pub path: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// Table column definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiColumn {
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sortable: bool,
}

/// Table row item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuiRow {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub cells: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// List item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuiListItem {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// Optional prompt modal inside a GUI block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuiModal {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub value: String,
    pub submit_action: String,
    pub cancel_action: String,
}

/// Structured GUI view tree node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuiNode {
    Split {
        #[serde(default = "default_horizontal")]
        direction: String,
        #[serde(default = "default_ratio")]
        ratio: f32,
        first: Box<GuiNode>,
        second: Box<GuiNode>,
    },
    Stack {
        #[serde(default = "default_column")]
        direction: String,
        #[serde(default)]
        gap: u16,
        #[serde(default)]
        children: Vec<GuiNode>,
    },
    Breadcrumbs {
        #[serde(default)]
        items: Vec<GuiBreadcrumb>,
    },
    SearchInput {
        id: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: String,
        action: String,
    },
    Table {
        #[serde(default)]
        columns: Vec<GuiColumn>,
        #[serde(default)]
        rows: Vec<GuiRow>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sort_by: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sort_dir: Option<String>,
        #[serde(default)]
        on_select: String,
        #[serde(default)]
        on_activate: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_sort: Option<String>,
    },
    List {
        #[serde(default)]
        items: Vec<GuiListItem>,
        #[serde(default)]
        on_select: String,
        #[serde(default)]
        on_activate: String,
    },
    CodePreview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        #[serde(default)]
        content: String,
        #[serde(default = "default_true")]
        line_numbers: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        empty_message: Option<String>,
    },
    Text {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        style: Option<String>,
    },
    Badge {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<String>,
    },
    Button {
        label: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        disabled: bool,
    },
    Empty {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
    },
}

fn default_horizontal() -> String {
    "horizontal".to_string()
}

fn default_column() -> String {
    "column".to_string()
}

fn default_ratio() -> f32 {
    0.55
}

/// Complete GUI view tree returned by `POST /instances/render`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuiView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub toolbar: Vec<GuiAction>,
    pub root: GuiNode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal: Option<GuiModal>,
}

// ------------------------------------------------------------------ Cross-block commands

/// Side-effect command returned by a block handler for `regina-core` to execute.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BlockCommand {
    /// Send input text to another block instance (`regina.block(id):input(...)`).
    #[serde(rename = "block.input")]
    BlockInput { target: String, text: String },
    /// Invoke a method on another block instance.
    #[serde(rename = "block.call")]
    BlockCall {
        target: String,
        method: String,
        #[serde(default)]
        params: Value,
    },
    /// Send text to a Regina terminal session.
    #[serde(rename = "terminal.send")]
    TerminalSend {
        terminal: String,
        text: String,
        #[serde(default)]
        enter: bool,
    },
    /// Emit a custom event to other subscribed blocks.
    #[serde(rename = "block.emit")]
    BlockEmit {
        event: String,
        #[serde(default)]
        data: Value,
    },
}

/// Persisted record of a live block instance stored in `blocks.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockInstanceRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub block_type: String,
    pub title: String,
    pub paradigm: BlockParadigm,
    #[serde(default)]
    pub paradigms: Vec<BlockParadigm>,
    #[serde(default)]
    pub state: Value,
    pub provider_url: String,
    pub created_at: u64,
    pub updated_at: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn block_type_validation_and_loopback_url() {
        assert!(valid_block_type_name("file-explorer-tui"));
        assert!(valid_block_type_name("file_explorer.gui"));
        assert!(valid_block_type_name("agents:board"));
        assert!(!valid_block_type_name(""));
        assert!(!valid_block_type_name("-leading-dash"));
        assert!(!valid_block_type_name("has space"));
        assert!(!valid_block_type_name("bad/slash"));

        assert_eq!(
            parse_loopback_url("http://127.0.0.1:4321"),
            Some(("127.0.0.1".into(), 4321, "".into()))
        );
        assert_eq!(
            parse_loopback_url("http://localhost:8080/blocks/"),
            Some(("localhost".into(), 8080, "/blocks".into()))
        );
        assert_eq!(
            parse_loopback_url("http://[::1]:9000"),
            Some(("::1".into(), 9000, "".into()))
        );
        assert_eq!(parse_loopback_url("http://192.168.1.5:8080"), None);
        assert_eq!(parse_loopback_url("https://127.0.0.1:8080"), None);
        assert_eq!(parse_loopback_url("http://127.0.0.1:0"), None);
        assert_eq!(parse_loopback_url("http://127.0.0.1:8080/ok\r\nX-Injected: 1"), None);
        assert_eq!(parse_loopback_url("http://127.0.0.1:8080/bad path"), None);
        assert_eq!(parse_loopback_url("http://127.0.0.1:8080/bad\x00path"), None);
    }

    #[test]
    fn manifest_event_matching_and_paradigms() {
        let m = BlockTypeManifest {
            block_type: "file-explorer-gui".into(),
            title: "File Explorer".into(),
            description: "GUI + TUI explorer".into(),
            icon: Some("folder".into()),
            paradigms: vec![BlockParadigm::Gui, BlockParadigm::Tui],
            default_paradigm: None,
            methods: vec![],
            events: vec!["terminal.*".into(), "block.updated".into()],
            keys: vec![],
            supports_reload: true,
        };
        assert_eq!(m.resolved_default_paradigm(), Some(BlockParadigm::Gui));
        assert!(m.supports(BlockParadigm::Gui));
        assert!(m.supports(BlockParadigm::Tui));
        assert!(m.subscribes_to("terminal.status"));
        assert!(m.subscribes_to("block.updated"));
        assert!(!m.subscribes_to("doc.updated"));
    }

    #[test]
    fn gui_view_and_tui_frame_round_trip() {
        let view = GuiView {
            title: Some("File Explorer".into()),
            subtitle: Some("/tmp".into()),
            toolbar: vec![GuiAction {
                id: "up".into(),
                label: "Up".into(),
                action: "cd_parent".into(),
                icon: Some("arrow-up".into()),
                variant: None,
                disabled: false,
                payload: None,
            }],
            root: GuiNode::Split {
                direction: "horizontal".into(),
                ratio: 0.55,
                first: Box::new(GuiNode::Table {
                    columns: vec![GuiColumn {
                        key: "name".into(),
                        label: "Name".into(),
                        align: Some("left".into()),
                        width: None,
                        sortable: true,
                    }],
                    rows: vec![GuiRow {
                        id: "/tmp/a.txt".into(),
                        icon: Some("file".into()),
                        cells: BTreeMap::from([("name".into(), "a.txt".into())]),
                        selected: true,
                        kind: Some("file".into()),
                        payload: Some(json!({"path": "/tmp/a.txt"})),
                    }],
                    selected_id: Some("/tmp/a.txt".into()),
                    sort_by: Some("name".into()),
                    sort_dir: Some("asc".into()),
                    on_select: "select".into(),
                    on_activate: "open".into(),
                    on_sort: Some("sort".into()),
                }),
                second: Box::new(GuiNode::CodePreview {
                    title: Some("a.txt".into()),
                    path: Some("/tmp/a.txt".into()),
                    language: Some("text".into()),
                    content: "hello world".into(),
                    line_numbers: true,
                    truncated: false,
                    empty_message: None,
                }),
            },
            status: Some("1 item".into()),
            modal: None,
        };
        let encoded = serde_json::to_string(&view).unwrap();
        let decoded: GuiView = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, view);

        let cmd: BlockCommand = serde_json::from_value(json!({
            "op": "block.input",
            "target": "b1",
            "text": "continue\n"
        }))
        .unwrap();
        assert_eq!(
            cmd,
            BlockCommand::BlockInput {
                target: "b1".into(),
                text: "continue\n".into()
            }
        );
    }
}
