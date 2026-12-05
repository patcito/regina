//! JSON-RPC 2.0 envelopes and the stable error kinds (COMPAT A2).

use serde_json::{Value, json};

/// An API error: a stable kind, a message for people and a hint (maybe empty).
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub kind: String,
    pub message: String,
    pub hint: String,
}

pub type RpcResult<T = Value> = Result<T, RpcError>;

impl RpcError {
    pub fn new(kind: &str, message: impl Into<String>) -> RpcError {
        RpcError { kind: kind.into(), message: message.into(), hint: String::new() }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> RpcError {
        self.hint = hint.into();
        self
    }

    /// The JSON-RPC code of a kind.
    pub fn code(&self) -> i64 {
        code_of(&self.kind)
    }

    pub fn to_json(&self) -> Value {
        json!({"code": self.code(), "message": self.message, "data": {"kind": self.kind, "hint": self.hint}})
    }

    /// Reads the `error` object of a reply (from another core).
    pub fn from_json(e: &Value) -> RpcError {
        RpcError {
            kind: e["data"]["kind"].as_str().unwrap_or("internal").to_string(),
            message: e["message"].as_str().unwrap_or("error").to_string(),
            hint: e["data"]["hint"].as_str().unwrap_or("").to_string(),
        }
    }

    // The common ones.
    pub fn usage(m: impl Into<String>) -> RpcError {
        RpcError::new("usage", m)
    }
    pub fn invalid(m: impl Into<String>) -> RpcError {
        RpcError::new("invalid_params", m)
    }
    pub fn not_found(m: impl Into<String>) -> RpcError {
        RpcError::new("not_found", m)
    }
    pub fn unavailable(m: impl Into<String>) -> RpcError {
        RpcError::new("unavailable", m)
    }
    pub fn internal(m: impl Into<String>) -> RpcError {
        RpcError::new("internal", m)
    }
    pub fn refused(m: impl Into<String>) -> RpcError {
        RpcError::new("refused", m)
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RpcError {}

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const UNKNOWN_METHOD: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL: i64 = -32603;
pub const OTHER: i64 = -32000;

/// Every stable kind (A2).
pub const KINDS: &[&str] = &[
    "parse_error", "invalid_request", "unknown_method", "usage", "not_found", "machine_unknown", "unavailable",
    "invalid_params", "needs_target", "config", "blocked", "status_mismatch", "finished", "cancelled", "internal",
    "refused", "needs_framed", "needs_login", "needs_update", "core_missing", "incompatible", "unsupported_generation",
    "unreachable", "forbidden", "denied", "conflict", "name_taken", "already_added", "taken", "live", "too_big",
    "changed", "edit_failed", "io", "spawn_failed", "install_failed", "invalid_template", "unsupported", "script",
];

pub fn code_of(kind: &str) -> i64 {
    match kind {
        "parse_error" => PARSE_ERROR,
        "invalid_request" => INVALID_REQUEST,
        "unknown_method" => UNKNOWN_METHOD,
        "invalid_params" => INVALID_PARAMS,
        "internal" => INTERNAL,
        _ => OTHER,
    }
}

/// The CLI's exit code for an error kind (COMPAT C2).
pub fn exit_code_of(kind: &str) -> i32 {
    match kind {
        "usage" => 2,
        "not_found" => 3,
        "machine_unknown" => 4,
        "unavailable" => 5,
        "invalid_params" => 6,
        "needs_target" => 7,
        "config" => 8,
        "blocked" => 9,
        "status_mismatch" => 10,
        "finished" => 11,
        "cancelled" => 130,
        _ => 1,
    }
}

pub fn unknown_method(m: &str) -> RpcError {
    RpcError::new("unknown_method", format!("unknown method {m:?}")).hint("see `rgn schema`")
}

pub fn parse_error() -> RpcError {
    RpcError::new("parse_error", "parse error: not JSON").hint("see `rgn schema`")
}

pub fn reply_ok(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub fn reply_err(id: &Value, e: &RpcError) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": e.to_json()})
}

pub fn request(id: &Value, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

/// What an incoming JSON-RPC message is.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    /// A call (id present) or a notification (id absent).
    Call { id: Option<Value>, method: String, params: Value },
    /// A reply to a call this side made (no method, an id).
    Reply { id: Value, result: Result<Value, RpcError> },
    /// Not JSON at all: answer `parse_error` with a null id.
    NotJson,
    /// JSON without a method: `invalid_request` with its id.
    Invalid { id: Value },
}

pub fn classify(bytes: &[u8]) -> Incoming {
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
        return Incoming::NotJson;
    };
    let Value::Object(mut o) = v else {
        return Incoming::Invalid { id: Value::Null };
    };
    let id = o.remove("id");
    match o.remove("method") {
        Some(Value::String(method)) => {
            let params = match o.remove("params") {
                None | Some(Value::Null) => Value::Object(Default::default()),
                Some(p) => p,
            };
            Incoming::Call { id, method, params }
        }
        Some(_) => Incoming::Invalid { id: id.unwrap_or(Value::Null) },
        None => match id {
            Some(id) if o.contains_key("result") || o.contains_key("error") => {
                let result = match o.remove("error") {
                    Some(e) if !e.is_null() => Err(RpcError::from_json(&e)),
                    _ => Ok(o.remove("result").unwrap_or(Value::Null)),
                };
                Incoming::Reply { id, result }
            }
            id => Incoming::Invalid { id: id.unwrap_or(Value::Null) },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        assert_eq!(code_of("parse_error"), -32700);
        assert_eq!(code_of("not_found"), -32000);
        assert_eq!(code_of("invalid_params"), -32602);
        for k in KINDS {
            assert!(code_of(k) <= -32000);
        }
        assert_eq!(exit_code_of("needs_target"), 7);
        assert_eq!(exit_code_of("forbidden"), 1);
    }

    #[test]
    fn error_shape_matches_golden() {
        let v = reply_err(&json!(1), &unknown_method("no.such"));
        assert_eq!(
            v,
            json!({"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"unknown method \"no.such\"","data":{"kind":"unknown_method","hint":"see `rgn schema`"}}})
        );
    }

    #[test]
    fn classifies() {
        assert_eq!(classify(b"nope"), Incoming::NotJson);
        assert_eq!(classify(br#"{"id":77,"params":{}}"#), Incoming::Invalid { id: json!(77) });
        match classify(br#"{"jsonrpc":"2.0","id":{"x":[1]},"method":"m"}"#) {
            Incoming::Call { id, method, params } => {
                assert_eq!(id, Some(json!({"x":[1]})));
                assert_eq!(method, "m");
                assert_eq!(params, json!({}));
            }
            other => panic!("{other:?}"),
        }
        match classify(br#"{"jsonrpc":"2.0","method":"n"}"#) {
            Incoming::Call { id: None, .. } => {}
            other => panic!("{other:?}"),
        }
        match classify(br#"{"jsonrpc":"2.0","id":4,"error":{"code":-32000,"message":"m","data":{"kind":"not_found","hint":"h"}}}"#) {
            Incoming::Reply { id, result: Err(e) } => {
                assert_eq!(id, json!(4));
                assert_eq!(e.kind, "not_found");
                assert_eq!(e.hint, "h");
            }
            other => panic!("{other:?}"),
        }
        match classify(br#"{"jsonrpc":"2.0","id":4,"result":{"a":1}}"#) {
            Incoming::Reply { result: Ok(v), .. } => assert_eq!(v, json!({"a":1})),
            other => panic!("{other:?}"),
        }
    }
}
