//! Persistence for custom block providers and instances (`<state>/blocks.json`).

use regina_proto::blocks::BlockInstanceRecord;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedBlocks {
    #[serde(default = "default_next_id")]
    pub next_id: u64,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub instances: BTreeMap<String, BlockInstanceRecord>,
}

fn default_next_id() -> u64 {
    1
}

pub fn load(state_dir: &Path) -> SavedBlocks {
    let path = state_dir.join("blocks.json");
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            crate::log(&format!("blocks.json corrupt, starting clean: {e}"));
            SavedBlocks {
                next_id: 1,
                ..Default::default()
            }
        }),
        Err(_) => SavedBlocks {
            next_id: 1,
            ..Default::default()
        },
    }
}

pub fn save(state_dir: &Path, saved: &SavedBlocks) {
    let path = state_dir.join("blocks.json");
    if let Ok(bytes) = serde_json::to_vec_pretty(saved) {
        let _ = crate::store::write_atomic(&path, &bytes);
    }
}
