#![cfg(target_os = "linux")]
//! Parking numbers: memory per terminal before and after it parks, and how
//! long parking, probing, painting from and unparking take. Ignored: run with
//! `cargo test --release -p herdr-core --test park_bench -- --ignored --nocapture --test-threads=1`.
mod common;

use ghostty_vt::Terminal;
use herdr_core::runtime::Screens;
use std::time::{Duration, Instant};

/// This process's resident memory in bytes.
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

fn kib(bytes: f64) -> String {
    format!("{:.1} KiB", bytes / 1024.0)
}

fn ms(d: Duration) -> String {
    format!("{:.2} ms", d.as_secs_f64() * 1000.0)
}

/// Lines of shell-like output: words, numbers, a color now and then.
fn fill(t: &mut Terminal, lines: usize, seed: &mut u64) {
    let mut out = Vec::with_capacity(96 * 1024);
    for i in 0..lines {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        if i % 10 == 0 {
            out.extend(b"\x1b[32m");
        }
        out.extend(
            format!("{i:>6} {:016x} {:016x} src/module_{}.rs ok", *seed, seed.rotate_left(17), *seed % 97).bytes(),
        );
        out.extend(if i % 10 == 0 { &b"\x1b[0m\r\n"[..] } else { b"\r\n" });
        if out.len() > 64 * 1024 {
            t.write(&out);
            out.clear();
        }
    }
    t.write(&out);
}

fn dir(name: &str) -> std::path::PathBuf {
    common::test_tmp().join(format!("hc-park-bench-{name}-{}", std::process::id()))
}

#[test]
#[ignore]
fn memory_per_terminal_before_and_after_parking() {
    println!("\n| terminal (80x24) | n | RSS each, live | ghostty resident each | RSS each, parked | file each |");
    println!("|---|---:|---:|---:|---:|---:|");
    for (what, lines, n, history) in [
        ("empty", 0, 200, 5 << 20),
        ("one screenful", 24, 200, 5 << 20),
        ("1,000 lines", 1_000, 100, 5 << 20),
        ("10,000 lines", 10_000, 30, 5 << 20),
        ("full 5 MB history", 200_000, 10, 5 << 20),
    ] {
        let d = dir("mem");
        let mut screens = Screens::default();
        screens.set_dir(d.clone());
        let mut seed = 0x9e3779b97f4a7c15u64;
        let base = rss();
        let mut resident = 0;
        for id in 1..=n {
            let mut t = Terminal::new(80, 24, history);
            fill(&mut t, lines, &mut seed);
            resident += t.memory().0;
            screens.insert(id, t);
        }
        let live = rss().saturating_sub(base);
        let mut file = 0;
        for id in 1..=n {
            file += screens.park(id).unwrap();
        }
        let parked = rss().saturating_sub(base);
        let each = |b: u64| kib(b as f64 / n as f64);
        println!("| {what} | {n} | {} | {} | {} | {} |", each(live), each(resident), each(parked), each(file));
        drop(screens);
        let _ = std::fs::remove_dir_all(d);
    }
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let out = f();
    (out, start.elapsed())
}

#[test]
#[ignore]
fn park_probe_paint_and_unpark_latency_small_and_large() {
    println!(
        "\n| scrollback | parked file | park | probe (keys, modes) | attach paint, 1,000 lines | rgn read, all | unpark |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|");
    for (lines, history) in [(1_000, 5usize << 20), (100_000, 64 << 20), (1_600_000, 1usize << 30)] {
        let d = dir("lat");
        let mut screens = Screens::default();
        screens.set_dir(d.clone());
        let mut t = Terminal::new(80, 24, history);
        fill(&mut t, lines, &mut 0x2545f4914f6cdd1d);
        let text = t.plain_text();
        screens.insert(1, t);
        let (bytes, park) = timed(|| screens.park(1).unwrap());
        let (probe, probe_t) = timed(|| screens.get(&1).unwrap().dec_mode(2004));
        assert!(!probe);
        let (paint, paint_t) = timed(|| screens.view(1, Some(1_000)).unwrap().paint(1_000).len());
        assert!(paint > 0);
        let (read, read_t) = timed(|| screens.view(1, None).unwrap().plain_text());
        assert_eq!(read, text);
        let (_, unpark) = timed(|| assert_eq!(screens.unpark(1), Some(true)));
        println!(
            "| {lines} lines ({:.1} MB text) | {:.2} MB | {} | {} | {} | {} | {} |",
            text.len() as f64 / (1 << 20) as f64,
            bytes as f64 / (1 << 20) as f64,
            ms(park),
            ms(probe_t),
            ms(paint_t),
            ms(read_t),
            ms(unpark)
        );
        let _ = std::fs::remove_dir_all(d);
    }
}
