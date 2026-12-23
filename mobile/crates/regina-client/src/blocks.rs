//! Custom Blocks client API (`block.*`) for `regina-client`.

use crate::client::Client;
use crate::types::{Error, ErrorKind, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

const BLOCK_CALL_TIMEOUT: Duration = Duration::from_secs(10);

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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockKeySpec {
    pub key: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockMethodSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockTypeInfo {
    #[serde(rename = "type")]
    pub block_type: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub paradigms: Vec<BlockParadigm>,
    #[serde(default)]
    pub default_paradigm: Option<BlockParadigm>,
    #[serde(default)]
    pub methods: Vec<BlockMethodSpec>,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub keys: Vec<BlockKeySpec>,
    #[serde(default)]
    pub provider_url: String,
    #[serde(default)]
    pub provider_name: String,
    #[serde(default)]
    pub runtime: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockInstance {
    pub id: String,
    #[serde(rename = "type")]
    pub block_type: String,
    pub title: String,
    pub paradigm: BlockParadigm,
    #[serde(default)]
    pub paradigms: Vec<BlockParadigm>,
    #[serde(default)]
    pub state: Value,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiSpan {
    pub text: String,
    #[serde(default)]
    pub fg: Option<String>,
    #[serde(default)]
    pub bg: Option<String>,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub dim: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default)]
    pub inverse: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiLine {
    #[serde(default)]
    pub spans: Vec<TuiSpan>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiCursor {
    pub row: u16,
    pub col: u16,
    #[serde(default = "default_true")]
    pub visible: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiPrompt {
    pub label: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub placeholder: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TuiFrame {
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub lines: Vec<TuiLine>,
    #[serde(default)]
    pub cursor: Option<TuiCursor>,
    #[serde(default)]
    pub prompt: Option<TuiPrompt>,
    #[serde(default)]
    pub status_bar: Option<String>,
    #[serde(default)]
    pub ansi: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiAction {
    pub id: String,
    pub label: String,
    pub action: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub payload: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiBreadcrumb {
    pub label: String,
    pub path: String,
    pub action: String,
    #[serde(default)]
    pub payload: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiColumn {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub align: Option<String>,
    #[serde(default)]
    pub width: Option<String>,
    #[serde(default)]
    pub sortable: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiRow {
    pub id: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub cells: BTreeMap<String, String>,
    #[serde(default)]
    pub selected: bool,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiListItem {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub selected: bool,
    #[serde(default)]
    pub payload: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiModal {
    pub title: String,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub value: String,
    pub submit_action: String,
    pub cancel_action: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuiNode {
    Split {
        #[serde(default)]
        direction: String,
        #[serde(default)]
        ratio: f32,
        first: Box<GuiNode>,
        second: Box<GuiNode>,
    },
    Stack {
        #[serde(default)]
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
        #[serde(default)]
        selected_id: Option<String>,
        #[serde(default)]
        sort_by: Option<String>,
        #[serde(default)]
        sort_dir: Option<String>,
        #[serde(default)]
        on_select: String,
        #[serde(default)]
        on_activate: String,
        #[serde(default)]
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
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        language: Option<String>,
        #[serde(default)]
        content: String,
        #[serde(default = "default_true")]
        line_numbers: bool,
        #[serde(default)]
        truncated: bool,
        #[serde(default)]
        empty_message: Option<String>,
    },
    Text {
        content: String,
        #[serde(default)]
        style: Option<String>,
    },
    Badge {
        label: String,
        #[serde(default)]
        tone: Option<String>,
    },
    Button {
        label: String,
        action: String,
        #[serde(default)]
        payload: Option<Value>,
        #[serde(default)]
        variant: Option<String>,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        disabled: bool,
    },
    Empty {
        title: String,
        #[serde(default)]
        subtitle: Option<String>,
        #[serde(default)]
        icon: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuiView {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub toolbar: Vec<GuiAction>,
    pub root: GuiNode,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub modal: Option<GuiModal>,
}

fn decode<T: for<'de> Deserialize<'de>>(v: Value) -> Result<T> {
    serde_json::from_value(v)
        .map_err(|e| Error::new(ErrorKind::Rpc("invalid_payload".into()), format!("invalid block payload: {e}")))
}

impl Client {
    /// True if the connected core advertises the `blocks` feature.
    pub fn supports_blocks(&self) -> bool {
        self.features()
            .is_some_and(|f| f.all.iter().any(|x| x == "blocks"))
    }

    pub fn block_register(&self, url: &str) -> Result<Value> {
        self.call_timeout("block.register", json!({ "url": url }), BLOCK_CALL_TIMEOUT)
    }

    pub fn block_unregister(&self, url: &str) -> Result<Value> {
        self.call_timeout("block.unregister", json!({ "url": url }), BLOCK_CALL_TIMEOUT)
    }

    pub fn block_types(&self) -> Result<Vec<BlockTypeInfo>> {
        let v = self.call_timeout("block.types", json!({}), BLOCK_CALL_TIMEOUT)?;
        decode(v.get("types").cloned().unwrap_or_else(|| json!([])))
    }

    pub fn block_list(&self) -> Result<Vec<BlockInstance>> {
        let v = self.call_timeout("block.list", json!({}), BLOCK_CALL_TIMEOUT)?;
        decode(v.get("blocks").cloned().unwrap_or_else(|| json!([])))
    }

    pub fn block_new(
        &self,
        block_type: &str,
        paradigm: Option<BlockParadigm>,
        title: Option<&str>,
        params: Value,
    ) -> Result<BlockInstance> {
        let mut req = json!({ "type": block_type, "params": params });
        if let Some(p) = paradigm {
            req["paradigm"] = json!(p.as_str());
        }
        if let Some(t) = title {
            req["title"] = json!(t);
        }
        let v = self.call_timeout("block.new", req, BLOCK_CALL_TIMEOUT)?;
        decode(v)
    }

    pub fn block_draw(&self, id: &str, cols: u16, rows: u16, focused: bool) -> Result<TuiFrame> {
        let v = self.call_timeout(
            "block.draw",
            json!({ "id": id, "cols": cols, "rows": rows, "focused": focused }),
            BLOCK_CALL_TIMEOUT,
        )?;
        decode(v)
    }

    pub fn block_render(&self, id: &str, width: Option<u32>, height: Option<u32>) -> Result<GuiView> {
        let v = self.call_timeout(
            "block.render",
            json!({ "id": id, "width": width, "height": height }),
            BLOCK_CALL_TIMEOUT,
        )?;
        decode(v)
    }

    pub fn block_key(
        &self,
        id: &str,
        key: &str,
        modifiers: &[&str],
        text: Option<&str>,
    ) -> Result<Value> {
        self.call_timeout(
            "block.key",
            json!({ "id": id, "key": key, "modifiers": modifiers, "text": text }),
            BLOCK_CALL_TIMEOUT,
        )
    }

    pub fn block_input(&self, id: &str, text: &str) -> Result<Value> {
        self.call_timeout(
            "block.input",
            json!({ "id": id, "text": text }),
            BLOCK_CALL_TIMEOUT,
        )
    }

    pub fn block_action(&self, id: &str, action: &str, payload: Value) -> Result<Value> {
        self.call_timeout(
            "block.action",
            json!({ "id": id, "action": action, "payload": payload }),
            BLOCK_CALL_TIMEOUT,
        )
    }

    pub fn block_call(&self, id: &str, method: &str, params: Value) -> Result<Value> {
        self.call_timeout(
            "block.call",
            json!({ "id": id, "method": method, "params": params }),
            BLOCK_CALL_TIMEOUT,
        )
    }

    pub fn block_paradigm(&self, id: &str, paradigm: BlockParadigm) -> Result<BlockInstance> {
        let v = self.call_timeout(
            "block.paradigm",
            json!({ "id": id, "paradigm": paradigm.as_str() }),
            BLOCK_CALL_TIMEOUT,
        )?;
        decode(v)
    }

    pub fn block_reload(&self, url: Option<&str>) -> Result<Value> {
        let req = match url {
            Some(u) => json!({ "url": u }),
            None => json!({}),
        };
        self.call_timeout("block.reload", req, BLOCK_CALL_TIMEOUT)
    }

    pub fn block_close(&self, id: &str) -> Result<Value> {
        self.call_timeout("block.close", json!({ "id": id }), BLOCK_CALL_TIMEOUT)
    }
}
