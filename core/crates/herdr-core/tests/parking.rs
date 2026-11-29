#![cfg(unix)]
//! Quiet terminals park on disk, sealed, and only their program's output brings them back.
mod common;

use common::framed::Viewer;
use common::*;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

fn config(s: &Session, toml: &str) {
    let path = s.root.join("config/herdr-core/config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, toml).unwrap();
}

fn parked_file(s: &Session, t: &str) -> PathBuf {
    s.root.join(format!("state/herdr-core/test/parked/{t}.park"))
}

/// Prints colored history with a secret in it, sets a title and a mode, then
/// waits for `go` (prints `after-park`) and `go2` (prints `again`). Keys go to `input`.
fn program(s: &Session) -> String {
    script(
        s,
        &format!(
            "stty raw -echo; dd bs=1 of={} </dev/tty 2>/dev/null & i=0; while [ $i -lt 300 ]; do \
             printf '\\033[3%dmline %d hunter2-secret\\033[0m\\r\\n' $((i%7)) $i; i=$((i+1)); done; \
             printf '\\033]2;parked-title\\007\\033[?2004hready'; w go; printf after-park; w go2; printf again; wait",
            s.root.join("input").display()
        ),
    )
}

fn input(s: &Session) -> String {
    String::from_utf8_lossy(&std::fs::read(s.root.join("input")).unwrap_or_default()).into_owned()
}

#[test]
fn a_quiet_terminal_parks_with_viewers_attached_and_only_its_output_unparks_it() {
    let s = Session::new();
    config(&s, "park_after = 0.3\nheadless = \"80x24\"\n");
    let t = run(&s, &["sh", "-c", &program(&s)]);
    let mut v = Viewer::attach(&s, &t, 80, 24, json!({}));
    v.shows("ready");
    let (rows, title) = (v.screen.screen_rows(), v.screen.title());
    assert_eq!(title, "parked-title");
    let file = parked_file(&s, &t);
    wait_until("parked while a viewer is attached", || file.exists());

    // Sealed on disk: neither the secret nor the text is in it, and only we can read it.
    let sealed = std::fs::read(&file).unwrap();
    assert!(!sealed.windows(7).any(|w| w == b"hunter2") && !sealed.windows(4).any(|w| w == b"line"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

    // Read and attach from the file; neither brings it back.
    let all = s.json(&["read", &t, "--lines", "1000"])["text"].as_str().unwrap().to_string();
    assert!(all.contains("line 0 hunter2-secret") && all.contains("line 299 hunter2-secret"), "{all}");
    let mut fresh = Viewer::attach(&s, &t, 80, 24, json!({}));
    fresh.drain(Duration::from_millis(300));
    assert_eq!(fresh.screen.screen_rows(), rows, "the same screen from the parked file");
    assert_eq!(fresh.screen.title(), title);
    assert!(fresh.screen.dec_mode(2004), "with the program's modes");
    let mut watcher = Viewer::attach(&s, &t, 80, 24, json!({"observe": true, "history": 50}));
    watcher.drain(Duration::from_millis(300));
    assert!(watcher.text().contains("line 260 hunter2-secret"), "history from the file: {}", watcher.text());
    drop(watcher);
    assert!(file.exists(), "reading and attaching left it parked");

    // Typing reaches the program and leaves it parked.
    v.typed(b"typed-while-parked");
    wait_until("the program got the keys", || input(&s).ends_with("typed-while-parked"));
    std::thread::sleep(Duration::from_millis(200));
    assert!(file.exists(), "typing does not unpark");

    // Output does, and every viewer sees it on the same screen.
    touch(&s, "go");
    v.shows("after-park");
    fresh.shows("after-park");
    assert!(!file.exists(), "output unparked it");
    assert_eq!(fresh.screen.screen_rows(), v.screen.screen_rows());
    assert_eq!(get(&s, &t)["screen"], "exact");

    // It parks again once quiet, and comes back again.
    wait_until("parked again", || file.exists());
    touch(&s, "go2");
    v.shows("again");
    assert!(text(&s, &t).contains("after-parkagain"));
}

#[test]
fn a_resize_unparks_and_a_lost_file_leaves_a_working_terminal_marked_inexact() {
    let s = Session::new();
    config(&s, "park_after = 0.3\nheadless = \"80x24\"\n");
    let t = run(&s, &["sh", "-c", &program(&s)]);
    wait_until("ready", || text(&s, &t).contains("ready"));
    let file = parked_file(&s, &t);
    wait_until("parked", || file.exists());

    // A viewer of another size resizes the program: the screen must come back for that.
    let mut v = Viewer::attach(&s, &t, 100, 30, json!({}));
    wait_until("unparked by the resize", || !file.exists());
    v.shows("ready");
    drop(v);

    // Cut short, as if the core died writing it: the terminal goes on, blank and inexact.
    wait_until("parked again", || file.exists());
    let sealed = std::fs::read(&file).unwrap();
    std::fs::write(&file, &sealed[..sealed.len() / 2]).unwrap();
    touch(&s, "go");
    wait_until("output after the lost screen", || text(&s, &t).contains("after-park"));
    assert!(!text(&s, &t).contains("hunter2"), "nothing of the lost screen comes back");
    assert_eq!(get(&s, &t)["screen"], "inexact");
    touch(&s, "go2");
    wait_until("it keeps running", || text(&s, &t).contains("again"));
}

#[test]
fn a_parked_terminal_survives_a_restart_exactly_and_a_core_crash_from_the_holders_tail() {
    let s = Session::new();
    config(&s, "park_after = 0.3\nheadless = \"80x24\"\n");
    let t = run(&s, &["sh", "-c", &program(&s)]);
    wait_until("ready", || text(&s, &t).contains("ready"));
    let file = parked_file(&s, &t);
    wait_until("parked", || file.exists());
    let before = s.json(&["read", &t, "--lines", "1000"])["text"].as_str().unwrap().to_string();

    // A restart hands the screen over in the clear, as live screens are; the new core has its own key.
    s.json(&["server", "restart"]);
    assert_eq!(s.json(&["read", &t, "--lines", "1000"])["text"].as_str().unwrap(), before);
    assert_eq!(get(&s, &t)["screen"], "exact");
    wait_until("parked under the new core", || file.exists());

    // A crash loses the key with the core: the next one rebuilds from the holder and drops the file.
    let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    unsafe { libc::kill(core as i32, libc::SIGKILL) };
    wait_until("core gone", || !s.connect_ok());
    touch(&s, "go");
    wait_until("output after the crash", || text(&s, &t).contains("after-park"));
    assert!(text(&s, &t).contains("line 299 hunter2-secret"), "rebuilt from the holder's tail");
}

#[test]
fn a_viewer_with_new_colors_tells_a_parked_program_without_unparking_it() {
    let s = Session::new();
    config(&s, "park_after = 0.3\nheadless = \"80x24\"\n");
    let program = script(
        &s,
        &format!(
            "stty raw -echo; dd bs=1 of={} </dev/tty 2>/dev/null & printf '\\033[?2031hready'; w go; \
             printf '\\033]11;?\\033\\\\done'; wait",
            s.root.join("input").display()
        ),
    );
    let t = run(&s, &["sh", "-c", &program]);
    wait_until("ready", || text(&s, &t).contains("ready"));
    let file = parked_file(&s, &t);
    wait_until("parked", || file.exists());
    let _v = Viewer::attach(&s, &t, 80, 24, json!({"display": {"bg": "#ffffff"}}));
    wait_until("the program hears it is light now", || input(&s).contains("\x1b[?997;2n"));
    assert!(file.exists(), "still parked");
    touch(&s, "go");
    wait_until("its query answered with the new color", || input(&s).contains("rgb:ffff/ffff/ffff"));
}

#[test]
fn keys_and_attach_on_a_parked_terminal_whose_file_is_gone_do_not_take_the_core_down() {
    let s = Session::new();
    config(&s, "park_after = 0.3\nheadless = \"80x24\"\n");
    let t = run(&s, &["sh", "-c", &program(&s)]);
    wait_until("ready", || text(&s, &t).contains("ready"));
    let file = parked_file(&s, &t);
    wait_until("parked", || file.exists());
    std::fs::remove_file(&file).unwrap();
    let core = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    // Both used to find no screen and panic the core.
    s.json(&["keys", &t, "x"]);
    wait_until("the key arrived", || input(&s).ends_with('x'));
    let mut watcher = Viewer::attach(&s, &t, 80, 24, json!({"observe": true, "history": 100}));
    watcher.drain(Duration::from_millis(200));
    assert_eq!(s.json(&["server", "status"])["pid"].as_i64(), Some(core), "the same core");
    touch(&s, "go");
    watcher.shows("after-park");
    assert_eq!(get(&s, &t)["screen"], "inexact");
}

#[test]
fn parking_a_batch_of_full_terminals_does_not_hold_up_another_terminals_output() {
    let s = Session::new();
    config(&s, "park_after = 0\nheadless = \"80x24\"\nhistory_mb = 20\n");
    // Build the full scrollbacks before enabling parking so they are all
    // eligible together, even if generating the fixtures takes a while.
    let fill = script(
        &s,
        "i=0; while [ $i -lt 160000 ]; do echo \"line $i of a long build log with some text\"; i=$((i+1)); done; \
         echo filled; w quiet; echo quiet; sleep 100",
    );
    let full: Vec<String> = (0..4).map(|_| run(&s, &["sh", "-c", &fill])).collect();
    let ticker = run(&s, &["sh", "-c", "while :; do printf 'tick\\n'; sleep 0.02; done"]);
    for t in &full {
        wait_until_for("filled", Duration::from_secs(60), || text(&s, t).contains("filled"));
    }
    let mut v = Viewer::attach(&s, &ticker, 80, 24, json!({"observe": true}));
    v.shows("tick");
    touch(&s, "quiet");
    for t in &full {
        wait_until("quiet", || text(&s, t).contains("quiet"));
    }
    config(&s, "park_after = 0.5\nheadless = \"80x24\"\nhistory_mb = 20\n");
    let (mut last, mut worst) = (std::time::Instant::now(), Duration::ZERO);
    let start = std::time::Instant::now();
    while !full.iter().all(|t| parked_file(&s, t).exists()) {
        assert!(start.elapsed() < Duration::from_secs(30), "the full terminals never parked");
        if v.conn.read(Duration::from_millis(20)).is_some() {
            worst = worst.max(last.elapsed());
            last = std::time::Instant::now();
        }
    }
    // Include the gap that straddles the final file appearing.
    v.shows("tick");
    worst = worst.max(last.elapsed());
    assert!(worst < Duration::from_millis(100), "the ticker's output waited {worst:?} while others parked");
}
