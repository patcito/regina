//! Files to and from a terminal's machine, through a real scratch core: a file
//! dropped on a terminal that runs on another machine is copied there first
//! (`terminal.put`) and its path typed in; a file of that machine is saved
//! into this computer's Downloads folder (`file.read_bytes`, in pieces). A
//! terminal on this computer gets the dropped path as it is.
//!
//! The scratch "other machine" is the same scratch core reached through a `via`
//! command that stands in for ssh (as in local.rs).

//! (the real ssh and a real sshd are covered in regina-client's tests).

use exact_data_seam::{Answer, DataSource, Outcome, Store, Value};
use regina_data::Regina;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const SESSION: &str = "xfer";

fn core_bin() -> PathBuf {
    std::env::var_os("REGINA_CORE_BIN").map(PathBuf::from).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../server/target/debug/regina-core")
    })
}

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new() -> Scratch {
        let root = std::env::temp_dir().join(format!("rgd-xfer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        use std::os::unix::fs::PermissionsExt;
        for d in ["home", "state", "config/regina-core", "run", "bin"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in ["", "home", "state", "config", "config/regina-core", "run"] {
            std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Scratch { root }
    }

    fn command(&self, bin: &Path) -> Command {
        let mut cmd = Command::new(bin);
        cmd.env("HOME", self.root.join("home"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("REGINA_SESSION", SESSION)
            .env_remove("REGINA_SOCKET");
        cmd
    }

    fn run(&self, args: &[&str]) -> serde_json::Value {
        let out = self.command(&core_bin()).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = self.command(&core_bin()).args(["server", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn s(v: &str) -> Value {
    Value::str(v)
}

fn field(v: &Value, i: usize) -> &Value {
    match v {
        Value::Record(items) => &items[i],
        other => panic!("not a record: {other:?}"),
    }
}

fn list(v: &Value) -> Vec<Value> {
    match v {
        Value::List(items) => items.iter().cloned().collect(),
        other => panic!("not a list: {other:?}"),
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as f64
}

fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct App {
    r: Regina,
    store: Store,
}

impl App {
    fn ask(&mut self, source: &str, args: &[Value]) -> Value {
        let mut answer = self.r.answer(&mut self.store, source, args).unwrap();
        for _ in 0..8 {
            match answer {
                Answer::Now(v) => return v,
                Answer::Later(_) => {
                    // No hosts file on a first launch; every write lands.
                    let outcome = if source == "home" || source == "hosts" || source == "diagnostics" {
                        Outcome::Storage(br#"{"error":"no such file"}"#.to_vec())
                    } else {
                        Outcome::Storage(b"{}".to_vec())
                    };
                    answer = self.r.parse(&mut self.store, source, args, outcome).unwrap();
                }
            }
        }
        panic!("{source} kept answering later");
    }

    fn home(&mut self) -> Value {
        self.ask("home", &[Value::Number(now()), Value::Bool(false), s(""), Value::list(vec![]), s(""), Value::list(vec![]), s("")])
    }

    /// (id, name, state) of every host the home screen lists.
    fn hosts(&mut self) -> Vec<(String, String, String)> {
        let home = self.home();
        list(field(&home, 1)).iter().map(|h| (text(field(h, 0)), text(field(h, 1)), text(field(h, 3)))).collect()
    }
}
#[test]
fn a_file_dropped_on_a_machines_terminal_is_copied_there_and_a_file_there_is_downloaded() {
    let scratch = Scratch::new();
    std::fs::write(scratch.root.join("config/regina-core/config.toml"), "").unwrap();
    scratch.run(&["server", "start"]);
    let state = scratch.root.join("state/regina-core").join(SESSION);
    std::os::unix::fs::symlink(core_bin(), scratch.root.join("bin/regina-core")).unwrap();
    let script = scratch.root.join("bin/fake-ssh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nexport XDG_STATE_HOME='{}' XDG_CONFIG_HOME='{}' XDG_RUNTIME_DIR='{}' PATH='{}':\"$PATH\"\nunset REGINA_SESSION REGINA_SOCKET\nexec sh -c \"$1\"\n",
            scratch.root.join("state").display(),
            scratch.root.join("config").display(),
            scratch.root.join("run").display(),
            scratch.root.join("bin").display(),
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let machines = serde_json::json!([{
        "name": "rohan", "target": script.display().to_string(), "via": true, "temporary": false,
        "session": SESSION, "id": "aaaabbbbccccdddd", "host": "rohan", "version": "rgn 0.1.27",
        "keeps_running_after_logout": null, "logout_linger_user": null
    }]);
    std::fs::write(state.join("machines.json"), serde_json::to_vec_pretty(&machines).unwrap()).unwrap();
    let downloads = scratch.root.join("home/Downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    // SAFETY: this file's only test; nothing else reads the environment now.
    unsafe {
        for (k, v) in [
            ("HOME", scratch.root.join("home")),
            ("XDG_STATE_HOME", scratch.root.join("state")),
            ("XDG_CONFIG_HOME", scratch.root.join("config")),
            ("XDG_RUNTIME_DIR", scratch.root.join("run")),
            ("XDG_DOWNLOAD_DIR", downloads.clone()),
        ] {
            std::env::set_var(k, v);
        }
        std::env::set_var("REGINA_SESSION", SESSION);
        std::env::remove_var("REGINA_SOCKET");
        std::env::remove_var("REGINA_NO_OLD_IMPORT");
        std::env::set_var("REGINA_NET_ON_HOST", "1");
    }
    let grants = Regina::default().grants().to_string();
    let mut app = App { r: Regina::default(), store: Store::new(&grants, Vec::new()) };
    let hosts = until("two online hosts", || {
        let hosts = app.hosts();
        (hosts.len() == 2 && hosts.iter().all(|(_, _, state)| state == "online")).then_some(hosts)
    });
    let mut keys = Vec::new();
    for (id, name, _) in &hosts {
        until("a new shell", || {
            let v = app.ask("newSession", &[s(id), s(""), Value::Bool(false)]);
            (field(&v, 0) == &Value::Bool(true)).then_some(())
        });
        let key = until("the host's session", || {
            let home = app.home();
            list(field(&home, 1))
                .iter()
                .filter(|h| text(field(h, 0)) == *id)
                .flat_map(|h| list(field(h, 7)))
                .flat_map(|sec| list(field(&sec, 6)))
                .map(|row| text(field(&row, 0)))
                .next()
        });
        app.ask("terminalMessage", &[s(&key), s("size 100 30 8 16")]);
        app.ask("terminal", &[s(&key), Value::Number(now()), Value::Bool(false), s("graphite")]);
        until("attached", || {
            app.ask("terminalFrame", &[s(&key), Value::Number(now())]);
            app.r.core().terminal(&key).echo_channel.then_some(())
        });
        keys.push((name.clone(), key));
    }
    let screen = |app: &mut App, key: &str| -> Vec<String> {
        let frame = app.ask("terminalFrame", &[s(key), Value::Number(now())]);
        let f = regina_terminal::regina_frame::Frame::decode(&text(field(&frame, 0))).expect("a frame");
        (0..f.rows).map(|r| f.row_text(r).trim_end().to_string()).collect()
    };
    let here = keys.iter().find(|(n, _)| n == "This computer").unwrap().1.clone();
    let there = keys.iter().find(|(n, _)| n == "rohan").unwrap().1.clone();

    // A local file dropped on this computer's terminal: its own path, quoted, typed in.
    let local = scratch.root.join("home/my shot.png");
    std::fs::write(&local, b"\x89PNG\r\n\x1a\nlocal").unwrap();
    app.ask("terminalMessage", &[s(&here), s(&format!("drop {}", local.display()))]);
    until("the local path typed in", || {
        screen(&mut app, &here).iter().any(|r| r.contains("'") && r.contains("my shot.png")).then_some(())
    });

    // The same file dropped on rohan's terminal: copied beside it first, that path typed in.
    app.ask("terminalMessage", &[s(&there), s(&format!("drop {}", local.display()))]);
    let _landed = until("the file's path on rohan typed in", || {
        Some(screen(&mut app, &there).join("")).filter(|r| r.contains("/files/t1/my_shot.png"))
    });
    let copy = std::fs::read_dir(state.join("files")).unwrap().flatten().flat_map(|d| std::fs::read_dir(d.path()).unwrap().flatten()).find(|e| e.file_name().to_string_lossy().contains("my_shot"));
    assert_eq!(std::fs::read(copy.expect("the core kept the file").path()).unwrap(), b"\x89PNG\r\n\x1a\nlocal");

    // A phone's picker: two files chosen, copied under app:/tmp/picked by the host. The data crate reads each
    // (fs.readFile, answered here with the bytes as the host does), sends it beside rohan's terminal and types
    // the path in; the person's name for it, not the picker's counter, is the file's name.
    let photo: Vec<u8> = b"\xff\xd8\xff\xe0 a photo from the phone's library".to_vec();
    let notes = b"plain notes\n".to_vec();
    let replies = [photo.clone(), notes.clone()];
    let args = [s(&there), s("IMG 0042.jpg\tapp:/tmp/picked/7-1.jpg\nnotes.txt\tapp:/tmp/picked/7-2.txt\n")];
    let mut answer = app.r.answer(&mut app.store, "terminalUpload", &args).unwrap();
    let mut reads = 0;
    while let Answer::Later(_) = answer {
        let reply = format!(r#"{{"base64":"{}"}}"#, regina_app::transfer::b64_encode(&replies[reads]));
        reads += 1;
        answer = app.r.parse(&mut app.store, "terminalUpload", &args, Outcome::Storage(reply.into_bytes())).unwrap();
    }
    assert_eq!(reads, 2, "each picked file is read once");
    let typed = until("both picked files' paths on rohan typed in", || {
        Some(screen(&mut app, &there).join("")).filter(|r| r.contains("IMG_0042.jpg") && r.contains("notes.txt"))
    });
    assert!(typed.contains("/files/t1/"), "{typed}");
    let kept = |needle: &str| {
        std::fs::read_dir(state.join("files")).unwrap().flatten().flat_map(|d| std::fs::read_dir(d.path()).unwrap().flatten()).find(|e| e.file_name().to_string_lossy().contains(needle))
    };
    assert_eq!(std::fs::read(kept("IMG_0042").expect("the photo").path()).unwrap(), photo);
    assert_eq!(std::fs::read(kept("notes.txt").expect("the notes").path()).unwrap(), notes);
    // A copy that cannot be read says so and sends nothing.
    let args = [s(&there), s("gone.png\tapp:/tmp/picked/7-3.png")];
    let answer = app.r.answer(&mut app.store, "terminalUpload", &args).unwrap();
    assert!(matches!(answer, Answer::Later(_)));
    app.r.parse(&mut app.store, "terminalUpload", &args, Outcome::Storage(br#"{"error":"ENOENT"}"#.to_vec())).unwrap();
    assert!(kept("gone").is_none());

    // A big file takes several pieces: 2.5 MB of bytes that are not all alike.
    let big = scratch.root.join("home/big.bin");
    let body: Vec<u8> = (0..2_500_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(&big, &body).unwrap();
    // Download it: it sits on this computer's disk, so ask for it as a machine's file (rohan is the same disk).
    app.ask("terminalMessage", &[s(&there), s(&format!("download {}", big.display()))]);
    let got = until("the download", || {
        let _ = screen(&mut app, &there);
        let p = downloads.join("big.bin");
        (p.exists() && std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0) == body.len() as u64).then_some(p)
    });
    assert_eq!(std::fs::read(got).unwrap(), body);
    // A second download never replaces the first.
    app.ask("terminalMessage", &[s(&there), s(&format!("download {}", big.display()))]);
    until("the second copy", || {
        let _ = screen(&mut app, &there);
        downloads.join("big-2.bin").exists().then_some(())
    });
    // A file that is not there says so, and leaves nothing behind.
    app.ask("terminalMessage", &[s(&there), s("download /no/such/file")]);
    until("a part file cleaned up", || {
        let _ = screen(&mut app, &there);
        let parts = std::fs::read_dir(&downloads).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".regina-download")).count();
        (parts == 0).then_some(())
    });
    for (_, key) in &keys {
        regina_data::detach_terminal(key);
    }
}
