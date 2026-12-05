//! Versioned documents (COMPAT E3, S4), persisted in `docs.json`.

use regina_proto::{RpcError, ids};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const MAX_VALUE: usize = 1 << 20;

pub struct Docs {
    path: PathBuf,
    map: Map<String, Value>,
}

impl Docs {
    pub fn load(state: &Path) -> Docs {
        let path = state.join("docs.json");
        let map = match std::fs::read(&path) {
            Ok(b) => match serde_json::from_slice::<Map<String, Value>>(&b) {
                Ok(m) => m,
                Err(e) => {
                    let _ = std::fs::rename(&path, state.join("docs.json.bad"));
                    crate::log(&format!("cannot load documents, starting empty: {e}"));
                    Map::new()
                }
            },
            Err(_) => Map::new(),
        };
        Docs { path, map }
    }

    pub fn get(&self, name: &str) -> Result<Value, RpcError> {
        check_name(name)?;
        Ok(match self.map.get(name) {
            Some(d) => json!({"value": d["value"], "version": d["version"].as_u64().unwrap_or(0)}),
            None => json!({"value": null, "version": 0}),
        })
    }

    /// Writes only when `version` matches; returns the new version.
    pub fn set(&mut self, name: &str, value: Value, version: u64) -> Result<u64, RpcError> {
        check_name(name)?;
        let size = serde_json::to_vec(&value).map(|v| v.len()).unwrap_or(usize::MAX);
        if size > MAX_VALUE {
            return Err(RpcError::new("too_big", format!("document {name:?} is {size} bytes; at most {MAX_VALUE}")));
        }
        let current = self.map.get(name).and_then(|d| d["version"].as_u64()).unwrap_or(0);
        if version != current {
            return Err(RpcError::new("conflict", format!("document {name:?} is at version {current}, not {version}"))
                .hint("read it again with doc.get and retry"));
        }
        let next = current + 1;
        self.map.insert(name.to_string(), json!({"value": value, "version": next}));
        let bytes = serde_json::to_vec(&self.map).unwrap();
        crate::store::write_atomic(&self.path, &bytes).map_err(|e| RpcError::new("io", format!("cannot save documents: {e}")))?;
        Ok(next)
    }
}

fn check_name(name: &str) -> Result<(), RpcError> {
    if ids::name_ok(name) { Ok(()) } else { Err(ids::bad_name(name)) }
}
