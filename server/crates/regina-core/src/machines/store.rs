//! machines.json and peers.json (COMPAT M1, M6, S6).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// One added machine, as machines.json keeps it.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct MachineRec {
    pub name: String,
    /// The ssh target, or the `via` command.
    pub target: String,
    #[serde(default)]
    pub via: bool,
    #[serde(default)]
    pub temporary: bool,
    #[serde(default)]
    pub session: Option<String>,
    /// The remote core's id: the routing key.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub keeps_running_after_logout: Option<bool>,
    #[serde(default)]
    pub logout_linger_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_cert_sha256: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl MachineRec {
    pub fn api(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            for k in ["session", "host", "version", "keeps_running_after_logout", "logout_linger_user"] {
                o.entry(k).or_insert(Value::Null);
            }
        }
        v
    }
}

pub fn load(state: &Path) -> Vec<MachineRec> {
    crate::store::read_json_or_quarantine::<Vec<MachineRec>>(&state.join("machines.json")).unwrap_or_default()
}

pub fn save(state: &Path, list: &[MachineRec]) {
    let keep: Vec<&MachineRec> = list.iter().filter(|m| !m.temporary).collect();
    let bytes = serde_json::to_vec_pretty(&keep).unwrap();
    let _ = crate::store::write_atomic(&state.join("machines.json"), &bytes);
}

/// A core that dialed in (peers.json).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PeerRec {
    pub name: String,
    #[serde(default)]
    pub calls_me: Option<String>,
    #[serde(default)]
    pub outbox: Vec<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub fn load_peers(state: &Path) -> BTreeMap<String, PeerRec> {
    crate::store::read_json_or_quarantine(&state.join("peers.json")).unwrap_or_default()
}

pub fn save_peers(state: &Path, peers: &BTreeMap<String, PeerRec>) {
    let _ = crate::store::write_atomic(&state.join("peers.json"), &serde_json::to_vec(peers).unwrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_fixture() {
        let text = include_str!("../../../../../docs/rewrite/fixtures/state/machines.json");
        let list: Vec<MachineRec> = serde_json::from_str(text).unwrap();
        assert_eq!(list[0].name, "box");
        assert!(!list[0].via);
        let back: Vec<MachineRec> = serde_json::from_str(&serde_json::to_string(&list).unwrap()).unwrap();
        assert_eq!(back, list);
        assert_eq!(list[0].api()["session"], Value::Null);
    }
}
