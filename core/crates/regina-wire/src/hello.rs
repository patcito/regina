//! The `hello` a direct client sends, and reading the features of a reply.

use serde_json::{Value, json};

/// Offered by a direct framed client that sends keys as QUIC datagrams.
pub const ORDERED_KEY_DATAGRAMS: &str = "ordered_key_datagrams";
/// Says explicitly that this client never sends key datagrams.
pub const STREAM_INPUT_ONLY: &str = "stream_input_only";

pub fn has_feature(hello: &Value, feature: &str) -> bool {
    hello["features"].as_array().is_some_and(|features| features.iter().any(|f| f == feature))
}

/// Only a direct framed client can offer the contiguous stream/datagram contract.
pub fn mixed_input_hello(params: &Value) -> bool {
    params["framed"] == true
        && params["core"].is_null()
        && has_feature(params, ORDERED_KEY_DATAGRAMS)
        && !has_feature(params, STREAM_INPUT_ONLY)
}

/// The params of a direct client's `hello` request, from the caller's own
/// (`{"framed": true, "client": "...", "features": [...]}`), and whether they
/// offer mixed input. A plain direct hello gets `stream_input_only` added:
/// receivers predating positive opt-in may assume mixed mode without it.
pub fn direct_params(extra: &Value) -> (Value, bool) {
    let mut params = json!({"generation": crate::GENERATION});
    params.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
    let offer = mixed_input_hello(&params);
    if !offer && params["framed"] == true && params["core"].is_null() && !has_feature(&params, STREAM_INPUT_ONLY) {
        if params["features"].is_null() {
            params["features"] = json!([]);
        }
        if let Some(features) = params["features"].as_array_mut() {
            features.push(STREAM_INPUT_ONLY.into());
        }
    }
    (params, offer)
}

/// Mixed input holds when we offered it and the reply confirmed it.
pub fn mixed_confirmed(offered: bool, reply: &Value) -> bool {
    offered && reply["framed"] == true && has_feature(reply, ORDERED_KEY_DATAGRAMS)
}

/// A version line as cores print it: `0.1.26`, `hc 0.1.26` or `rgn 0.1.27`
/// (any leading word), as (major, minor, patch). Unparsable parts are 0.
pub fn version(line: &str) -> (u64, u64, u64) {
    let v = line.trim();
    let v = v.rsplit_once(' ').map_or(v, |(_, v)| v).trim_start_matches('v');
    let mut p = v.split(['.', '-', '+']).map(|n| n.parse::<u64>().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_direct_hello_says_stream_input_only() {
        let (p, offer) = direct_params(&json!({"framed": true, "client": "phone"}));
        assert!(!offer);
        assert_eq!(p["generation"], crate::GENERATION);
        assert!(has_feature(&p, STREAM_INPUT_ONLY));
        assert_eq!(p["client"], "phone");
    }

    #[test]
    fn a_datagram_offer_stays_an_offer() {
        let (p, offer) = direct_params(&json!({"framed": true, "features": [ORDERED_KEY_DATAGRAMS]}));
        assert!(offer);
        assert!(!has_feature(&p, STREAM_INPUT_ONLY));
        assert!(mixed_confirmed(offer, &json!({"framed": true, "features": [ORDERED_KEY_DATAGRAMS]})));
        assert!(!mixed_confirmed(offer, &json!({"framed": true, "features": []})));
        assert!(!mixed_confirmed(false, &json!({"framed": true, "features": [ORDERED_KEY_DATAGRAMS]})));
        // A core dialing in never offers mixed input.
        let (p, offer) =
            direct_params(&json!({"framed": true, "core": {"id": "x"}, "features": [ORDERED_KEY_DATAGRAMS]}));
        assert!(!offer);
        assert!(!has_feature(&p, STREAM_INPUT_ONLY));
    }

    #[test]
    fn version_lines_of_every_cli_name_parse() {
        assert_eq!(version("0.1.26"), (0, 1, 26));
        assert_eq!(version("hc 0.1.26"), (0, 1, 26));
        assert_eq!(version("rgn 0.1.27"), (0, 1, 27));
        assert_eq!(version("rc v1.2.3-beta"), (1, 2, 3));
        assert_eq!(version("garbage"), (0, 0, 0));
    }
}
