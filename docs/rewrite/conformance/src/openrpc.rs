//! The API only grows: what a client of the golden OpenRPC document relies on
//! must still hold in the server's `rpc.discover`.

use serde_json::Value;
use std::collections::BTreeSet;

fn method<'a>(doc: &'a Value, name: &str) -> Option<&'a Value> {
    doc["methods"].as_array()?.iter().find(|m| m["name"] == name)
}

fn refs(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(r)) = o.get("$ref")
                && let Some(n) = r.strip_prefix("#/components/schemas/")
            {
                out.insert(n.to_string());
            }
            o.values().for_each(|x| refs(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| refs(x, out)),
        _ => {}
    }
}

fn set(v: &Value) -> BTreeSet<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

fn props(v: &Value) -> BTreeSet<String> {
    v["properties"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default()
}

/// Every way `got` would break a client of `golden`.
pub fn breaks(golden: &Value, got: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut inputs = BTreeSet::new();
    for gm in golden["methods"].as_array().into_iter().flatten() {
        let name = gm["name"].as_str().unwrap_or_default();
        let Some(m) = method(got, name) else {
            out.push(format!("method {name}: missing"));
            continue;
        };
        refs(&gm["params"], &mut inputs);
        let params = |doc: &Value| -> Vec<(String, bool)> {
            doc["params"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| (p["name"].as_str().unwrap_or_default().to_string(), p["required"] == true))
                .collect()
        };
        let (gp, ap) = (params(gm), params(m));
        for (p, req) in &gp {
            match ap.iter().find(|(n, _)| n == p) {
                None => out.push(format!("{name}: param {p} removed")),
                Some((_, true)) if !req => out.push(format!("{name}: param {p} became required")),
                _ => {}
            }
        }
        for (p, req) in &ap {
            if *req && !gp.iter().any(|(n, _)| n == p) {
                out.push(format!("{name}: new required param {p}"));
            }
        }
        if gm["result"]["schema"] != Value::Null && m["result"]["schema"] == Value::Null {
            out.push(format!("{name}: result schema gone"));
        }
    }
    let gs = &golden["components"]["schemas"];
    let as_ = &got["components"]["schemas"];
    for (cname, gc) in gs.as_object().into_iter().flatten() {
        let Some(ac) = as_.get(cname) else {
            out.push(format!("schema {cname}: missing"));
            continue;
        };
        for p in props(gc).difference(&props(ac)) {
            out.push(format!("schema {cname}: property {p} removed"));
        }
        let (greq, areq) = (set(&gc["required"]), set(&ac["required"]));
        if inputs.contains(cname) {
            for p in areq.difference(&greq) {
                out.push(format!("schema {cname}: input property {p} became required"));
            }
        } else {
            for p in greq.difference(&areq) {
                out.push(format!("schema {cname}: property {p} no longer always present"));
            }
        }
        if let (Some(ge), Some(ae)) = (gc.get("enum"), ac.get("enum")) {
            if !inputs.contains(cname) {
                for v in set(ae).difference(&set(ge)) {
                    out.push(format!("schema {cname}: answer can carry a new value {v}"));
                }
            } else {
                for v in set(ge).difference(&set(ae)) {
                    out.push(format!("schema {cname}: input no longer accepts {v}"));
                }
            }
        }
    }
    out
}
