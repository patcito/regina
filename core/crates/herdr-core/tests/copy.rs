#![cfg(unix)] // Windows: tests/windows.rs

mod common;

use common::*;

/// Bytes no text reader would pass: every value, over several 1 MB pieces.
fn binary() -> Vec<u8> {
    (0..2_600_000u32).map(|i| (i.wrapping_mul(7919) % 256) as u8).collect()
}

fn with_rohan() -> (Session, Session) {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    (rohan, s)
}

fn leftovers(dir: &std::path::Path) -> Vec<String> {
    let names = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    names.filter(|n| n.ends_with(".hc")).collect()
}

#[test]
fn file_read_bytes_downloads_any_file_here_or_on_a_machine() {
    let (rohan, s) = with_rohan();
    let data = binary();
    let there = rohan.root.join("blob.bin");
    std::fs::write(&there, &data).unwrap();
    for on in [None, Some("rohan")] {
        let path = there.display().to_string();
        let mut args = vec!["file", "read", "--bytes", path.as_str()];
        args.extend(on.map(|m| ["--on", m]).into_iter().flatten());
        let out = s.hc(&args);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stdout == data, "{on:?}: {} of {} bytes", out.stdout.len(), data.len());
    }
    let (_, err) = s.err(&["--json", "file", "read", "--bytes", "--on", "rohan", "/no/such/file"]);
    assert_eq!(err["error"]["kind"], "not_found", "{err}");
    let (_, err) = s.err(&["--json", "file", "read", "--bytes", &rohan.root.display().to_string()]);
    assert_eq!(err["error"]["kind"], "invalid_params", "a folder: {err}");
}

#[test]
fn cp_copies_between_here_and_a_machine_whole_and_into_folders() {
    let (rohan, s) = with_rohan();
    let data = binary();
    let src = rohan.root.join("app.log");
    std::fs::write(&src, &data).unwrap();
    let down = s.root.join("down");
    std::fs::create_dir(&down).unwrap();

    // Down, into a folder: it keeps its name.
    let r = s.json(&["cp", &format!("rohan:{}", src.display()), &format!("{}/", down.display())]);
    assert_eq!(r["bytes"], data.len() as u64);
    assert!(std::fs::read(down.join("app.log")).unwrap() == data);

    // Up, from a path relative to where hc runs, over an existing file.
    let up = rohan.root.join("up.bin");
    std::fs::write(&up, b"old").unwrap();
    let mut cmd = s.cmd();
    cmd.current_dir(&down).args(["--json", "cp", "app.log", &format!("rohan:{}", up.display())]);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(std::fs::read(&up).unwrap() == data);

    // Between two places on the machine, and an empty file.
    std::fs::write(rohan.root.join("empty"), b"").unwrap();
    let empty = format!("rohan:{}", rohan.root.join("empty").display());
    s.json(&["cp", &empty, &format!("rohan:{}", rohan.root.join("empty2").display())]);
    assert_eq!(std::fs::read(rohan.root.join("empty2")).unwrap(), b"");
    assert!(leftovers(&rohan.root).is_empty() && leftovers(&down).is_empty(), "no pieces left behind");

    let (_, err) = s.err(&["--json", "cp", "rohan:/no/such/file", &format!("{}/", down.display())]);
    assert_eq!(err["error"]["kind"], "not_found", "{err}");
    let (_, err) = s.err(&["--json", "cp", &format!("gondor:{}", src.display()), "x"]);
    assert_eq!(err["error"]["kind"], "machine_unknown", "{err}");
}

#[test]
fn cp_reaches_a_machine_with_a_one_letter_name() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan", "--name", "r"]);
    std::fs::write(rohan.root.join("report.bin"), binary()).unwrap();
    let down = s.root.join("down");
    std::fs::create_dir(&down).unwrap();
    s.json(&["cp", &format!("r:{}", rohan.root.join("report.bin").display()), &format!("{}/", down.display())]);
    assert!(std::fs::read(down.join("report.bin")).unwrap() == binary(), "copied from r, not a local r: path");
    assert!(!s.root.join("r:").exists() && !down.join("r:").exists());
}
