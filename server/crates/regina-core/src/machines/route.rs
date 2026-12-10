//! Routing calls to machines and peers, and localizing what comes back (COMPAT M5).

use super::Machines;
use serde_json::Value;

/// Methods routed by their `on` param (removed before forwarding).
pub const ON_METHODS: &[&str] = &[
    "terminal.run", "machine.exec", "file.read", "file.write", "file.edit", "file.read_bytes", "file.write_bytes", "file.list",
    "doc.get", "doc.set", "server.whoami", "project.icon", "agent.theme",
    "telegram.status", "telegram.general.set",
];

/// Keys whose string values are terminal addresses (M5).
const ADDR_KEYS: &[&str] = &["address", "parent", "terminal", "from", "removed"];

/// How a far core's address reads here.
pub struct Localizer<'a> {
    /// The machine's local name (`box`).
    pub name: &'a str,
    /// The machine's core id.
    pub id: &'a str,
    /// This core's id and name.
    pub our_id: &'a str,
    pub our_name: &'a str,
}

impl Localizer<'_> {
    pub fn addr(&self, s: &str) -> String {
        match s.split_once('/') {
            None => format!("{}/{s}", self.name),
            Some((p, rest)) if p == self.our_id || p == self.our_name => rest.to_string(),
            Some((p, rest)) if p == self.id => format!("{}/{rest}", self.name),
            Some(_) => format!("{}/{s}", self.name),
        }
    }

    /// Rewrites every address field, recursively.
    pub fn value(&self, v: &mut Value) {
        match v {
            Value::Object(o) => {
                for (k, x) in o.iter_mut() {
                    if ADDR_KEYS.contains(&k.as_str())
                        && let Value::String(s) = x
                    {
                        *s = self.addr(s);
                        continue;
                    }
                    self.value(x);
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|x| self.value(x)),
            _ => {}
        }
    }
}

/// Where a call goes.
pub enum Dest {
    Local,
    Machine(std::sync::Arc<super::Machine>),
    Peer(std::sync::Arc<crate::conn::Conn>, String),
}

pub fn unknown(m: &Machines, x: &str) -> regina_proto::RpcError {
    let hint = if m.is_empty() { "no machines yet: rgn machine add <ssh-target>" } else { "see `rgn machine ls`" };
    regina_proto::RpcError::new("machine_unknown", format!("unknown machine {x:?}")).hint(hint)
}

/// The terminal methods a far core may call back on a terminal that
/// started work there (M6).
pub const CALLBACKS: &[&str] = &["terminal.send", "terminal.get", "terminal.read", "terminal.wait"];

/// A deadline for a forwarded call (M5), in ms; None: no deadline.
pub fn deadline_ms(method: &str, p: &Value, machine_timeout: u64) -> Option<u64> {
    let secs = |k: &str| p.get(k).and_then(Value::as_f64).map(|s| (s * 1000.0) as u64);
    match method {
        "terminal.send" | "terminal.command" => None,
        "machine.exec" => Some(secs("timeout").unwrap_or(60_000) + 5000 + machine_timeout),
        "terminal.wait" => Some(machine_timeout + secs("timeout").unwrap_or(180_000)),
        "terminal.run" if p["wait"] == true => Some(machine_timeout + secs("timeout").unwrap_or(180_000)),
        "terminal.kill" => Some(machine_timeout + 5000),
        _ => Some(machine_timeout),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn localizes_addresses() {
        let l = Localizer { name: "box", id: "ffff", our_id: "aaaa", our_name: "me" };
        assert_eq!(l.addr("t7"), "box/t7");
        assert_eq!(l.addr("aaaa/t3"), "t3");
        assert_eq!(l.addr("me/t3"), "t3");
        assert_eq!(l.addr("ffff/t2"), "box/t2");
        let mut v = json!({"address": "t1", "parent": null, "wait": {"terminal": "t1", "children": [{"terminal": "t4"}]}, "name": "t1"});
        l.value(&mut v);
        assert_eq!(v, json!({"address": "box/t1", "parent": null, "wait": {"terminal": "box/t1", "children": [{"terminal": "box/t4"}]}, "name": "t1"}));
    }

    #[test]
    fn deadlines() {
        assert_eq!(deadline_ms("terminal.send", &json!({}), 30_000), None);
        assert_eq!(deadline_ms("machine.exec", &json!({"timeout": 10}), 30_000), Some(45_000));
        assert_eq!(deadline_ms("terminal.get", &json!({}), 30_000), Some(30_000));
    }
}
