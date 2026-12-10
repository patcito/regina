//! The pane tree against the old desktop app (0.1.27): `fixtures/panes-0.1.27.json` was made by
//! running that app's own `Node::split`, `Node::remove` and `Node::swap` (and its serializer) over
//! scenarios, step by step. The same steps through `regina_app::panes` must write the same tree,
//! key for key, so a document either app saved opens in the other.

use regina_app::panes::{self, Axis};
use serde_json::Value;

const FIXTURES: &str = include_str!("fixtures/panes-0.1.27.json");

fn step(tree: &mut Value, op: &Value) -> bool {
    let text = |k: &str| op[k].as_str().unwrap().to_string();
    match op["op"].as_str().unwrap() {
        "split" => {
            let axis = if op["axis"] == "row" { Axis::Row } else { Axis::Column };
            panes::split(tree, &text("target"), axis, &text("pane"), &text("terminal"), &text("container"))
        }
        "remove" => panes::remove(tree, &text("pane")).is_some(),
        "swap" => {
            let (a, b) = (text("a"), text("b"));
            let order: Vec<String> = panes::panes(tree).into_iter().map(|(p, _)| p).collect();
            let at = |id: &str| order.iter().position(|p| p == id);
            // The old swap has no order guard: ours is told the order the edit was made in.
            match (at(&a), at(&b)) {
                (Some(x), Some(y)) => panes::swap(tree, &a, &b, x < y),
                _ => false,
            }
        }
        other => panic!("unknown op {other}"),
    }
}

#[test]
fn every_step_writes_the_tree_the_old_app_wrote() {
    let scenarios: Vec<Value> = serde_json::from_str(FIXTURES).unwrap();
    assert!(scenarios.len() >= 6);
    let mut steps = 0;
    for scenario in &scenarios {
        let name = scenario["name"].as_str().unwrap();
        let mut tree = scenario["start"].clone();
        for (i, s) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            let done = step(&mut tree, &s["op"]);
            assert_eq!(done, s["ok"].as_bool().unwrap(), "{name} step {i}: {}", s["op"]);
            assert_eq!(tree, s["tree"], "{name} step {i}: {}\n ours: {tree:#}\n old:  {:#}", s["op"], s["tree"]);
            steps += 1;
        }
    }
    assert!(steps >= 30, "the fixture drove {steps} steps");
}

#[test]
fn a_saved_tree_survives_a_json_round_trip_byte_for_byte() {
    let scenarios: Vec<Value> = serde_json::from_str(FIXTURES).unwrap();
    for scenario in &scenarios {
        for s in scenario["steps"].as_array().unwrap() {
            let text = serde_json::to_string(&s["tree"]).unwrap();
            let back: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(back, s["tree"]);
            // Reading the layout of any tree the old app wrote never panics and tiles the area.
            let layout = panes::layout(&back, None);
            let area: f64 = layout.leaves.iter().map(|l| l.rect.w * l.rect.h).sum();
            assert!((area - 1.0).abs() < 1e-9 || layout.leaves.is_empty(), "{area}");
        }
    }
}
