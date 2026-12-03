#![cfg(unix)]
//! Raw PTY ring buffer end-to-end integration tests:
//! interactive attach + reconnect replays raw bytes cleanly, and `rgn read`
//! lazily materializes accurate screen text (plain & ANSI) from the ring.
mod common;

use common::framed::Viewer;
use common::*;
use serde_json::json;

#[test]
fn interactive_attach_reconnect_and_lazy_read_work_with_raw_ring() {
    let s = Session::new();
    let cfg = s.root.join("config/herdr-core/config.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, "raw_ring_mb = 4\nheadless = \"80x24\"\n").unwrap();

    let t = run(
        &s,
        &[
            "sh",
            "-c",
            "printf '\\033]2;raw-ring-title\\007\\033[32malpha\\033[0m\\r\\nbeta\\r\\nREADY'; sleep 60",
        ],
    );

    // Interactive attach receives raw bytes directly into client's libghostty-vt.
    let mut v1 = Viewer::attach(&s, &t, 80, 24, json!({}));
    v1.shows("READY");
    assert_eq!(v1.screen.title(), "raw-ring-title");
    assert!(v1.text().contains("alpha") && v1.text().contains("beta"));

    // Detach and reconnect: second viewer gets complete replay from the raw ring.
    drop(v1);
    let mut v2 = Viewer::attach(&s, &t, 80, 24, json!({}));
    v2.shows("READY");
    assert_eq!(v2.screen.title(), "raw-ring-title");
    assert!(v2.text().contains("alpha") && v2.text().contains("beta"));

    // Agent/CLI `rgn read` lazily materializes the screen from the raw ring.
    let plain = s.json(&["read", &t]);
    let plain_text = plain["text"].as_str().unwrap();
    assert!(plain_text.contains("alpha") && plain_text.contains("beta") && plain_text.contains("READY"), "{plain}");

    let ansi = s.json(&["read", &t, "--format", "ansi"]);
    let ansi_text = ansi["text"].as_str().unwrap();
    assert!(ansi_text.contains("alpha") && ansi_text.contains("\x1b["), "{ansi}");
}
