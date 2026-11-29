#![cfg(target_os = "linux")]
//! Memory per attached viewer once it has its first paint. Ignored: run with
//! `cargo test -p herdr-core --test viewer_bench -- --ignored --nocapture`.
mod common;

use herdr_core::runtime::Core;
use herdr_core::viewers::{AttachRequest, Display};
use herdr_core::wire::Conn;
use std::sync::Arc;

fn rss() -> u64 {
    // Freed memory glibc could give back counts as freed.
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
    let pages: u64 = statm.split_whitespace().nth(1).unwrap().parse().unwrap();
    pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64
}

fn kib(bytes: u64, n: u64) -> String {
    format!("{:.1} KiB", bytes as f64 / n as f64 / 1024.0)
}

#[test]
#[ignore]
fn memory_per_attached_viewer_after_its_first_paint() {
    let root = common::test_tmp().join(format!("hc-viewer-bench-{}", std::process::id()));
    let paths = herdr_core::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, herdr_core::api::CoreInfo { id: "bench".into(), name: "bench".into() }).unwrap();
    let id = {
        let mut st = core.lock();
        let new =
            herdr_core::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() };
        let id = st.reg.create(new, 0).unwrap();
        let mut screen = ghostty_vt::Terminal::new(80, 24, 5 << 20);
        for i in 0..2_000 {
            screen.write(
                format!("\x1b[32m{i:>6}\x1b[0m some output of a build step, src/module_{}.rs ok\r\n", i % 97)
                    .as_bytes(),
            );
        }
        st.screens.insert(id, screen);
        id
    };
    let n = 200u64;
    println!("\n| first paint | n | queued paint, each | held after delivery, each | RSS after delivery, each |");
    println!("|---|---:|---:|---:|---:|");
    for history in [0usize, 1_000] {
        let base = rss();
        let viewers: Vec<(Arc<Conn>, u32)> = (0..n)
            .map(|_| {
                let conn = Arc::new(Conn::default());
                let req = AttachRequest {
                    observe: true,
                    resize_notifications: false,
                    history,
                    size: (80, 24),
                    display: Display::default(),
                    resumed: false,
                    focused: false,
                    deferred_history: false,
                };
                let channel = core.attach(&conn, id, req).unwrap();
                (conn, channel)
            })
            .collect();
        let queued: u64 = viewers.iter().map(|(c, _)| c.outbox().held() as u64).sum();
        for (conn, channel) in &viewers {
            let mut out = conn.outbox();
            out.resume(*channel);
            loop {
                out.credit(*channel, herdr_core::wire::WINDOW);
                if out.next_frame().is_none() {
                    break;
                }
            }
        }
        let held: u64 = viewers.iter().map(|(c, _)| c.outbox().held() as u64).sum();
        let after = rss().saturating_sub(base);
        println!("| {history} lines of history | {n} | {} | {} | {} |", kib(queued, n), kib(held, n), kib(after, n));
        for (conn, _) in &viewers {
            core.detach(conn, None);
        }
    }
    let _ = std::fs::remove_dir_all(root);
}
