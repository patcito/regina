//! Attention sounds and desktop notifications: one sound when an agent needs
//! a person, one when it finished while nobody was looking.
//!
//! This is the desktop app's `sound.rs` without GPUI, plus a Linux
//! notification. Playback is bundled MP3s decoded by whichever player exists
//! on the machine, or a file named in settings.json. Every call returns at
//! once and the work happens on a spawned thread, so a slow or missing player
//! never holds up a screen.
//!
//! Silence is a setting as well as an environment: `REGINA_NO_SOUND` (or the
//! desktop app's `REGINA_APP_NO_SOUND`) turns sounds off, `REGINA_NO_NOTIFY`
//! turns notifications off.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// The sound to play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The agent finished its work.
    Done,
    /// The agent is waiting on a person.
    Blocked,
}

impl Kind {
    /// The bundled file's name, without the extension.
    fn name(self) -> &'static str {
        match self {
            Kind::Done => "done",
            Kind::Blocked => "blocked",
        }
    }

    /// The bundled MP3, as shipped next to the crate.
    fn bytes(self) -> &'static [u8] {
        match self {
            Kind::Done => DONE,
            Kind::Blocked => BLOCKED,
        }
    }
}

/// The bundled sounds, so an install needs no asset directory beside it.
const DONE: &[u8] = include_bytes!("../assets/sounds/done.mp3");
const BLOCKED: &[u8] = include_bytes!("../assets/sounds/blocked.mp3");

/// Players that decode MP3, tried in order. Never a bare `aplay`, which plays
/// MP3 bytes as noise.
const PLAYERS: &[(&str, &[&str])] = &[
    // Windows: the .NET MediaPlayer of PowerShell (WPF's presentationCore), which decodes MP3 and
    // ships with Windows. It reads the file from the environment, so a path with spaces needs no quoting.
    #[cfg(windows)]
    ("powershell", &["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", WINDOWS_SCRIPT]),
    #[cfg(target_os = "macos")]
    ("afplay", &[]),
    ("paplay", &[]),
    ("pw-play", &[]),
    ("ffplay", &["-nodisp", "-autoexit", "-loglevel", "quiet"]),
    ("mpg123", &["-q"]),
    ("mpv", &["--no-video", "--really-quiet"]),
];

/// The PowerShell that plays `$env:REGINA_SOUND_FILE` to its end (at most five seconds of waiting for it to load).
#[cfg(windows)]
const WINDOWS_SCRIPT: &str = "Add-Type -AssemblyName presentationCore; $p = New-Object System.Windows.Media.MediaPlayer; \
$p.Open([Uri]$env:REGINA_SOUND_FILE); $p.Play(); $t = 0; \
while (-not $p.NaturalDuration.HasTimeSpan -and $t -lt 50) { Start-Sleep -Milliseconds 100; $t++ }; \
if ($p.NaturalDuration.HasTimeSpan) { Start-Sleep -Milliseconds ([int]$p.NaturalDuration.TimeSpan.TotalMilliseconds + 200) }; \
$p.Close()";

/// How long one player gets before it counts as hung.
const PLAYER_LIMIT: Duration = Duration::from_secs(15);

/// How often a running player is checked for having finished.
const POLL: Duration = Duration::from_millis(10);

/// Play an attention sound off the caller's thread.
///
/// `custom` is the settings.json path for this kind, absolute or relative to
/// `app_dir`, and an empty string counts as none. A custom file that cannot be
/// played (missing, no player works) falls back to the bundled sound.
pub fn play(kind: Kind, custom: Option<&str>, app_dir: &Path) {
    if muted() {
        return;
    }
    let custom = custom
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(|path| resolve(path, app_dir));
    std::thread::spawn(move || {
        if let Some(path) = custom {
            if play_file_with(PLAYERS, &path).is_ok() {
                return;
            }
        }
        // Nothing to report to: a sound that cannot play is not worth a log
        // line on every blocked agent.
        let _ = bundled(kind).and_then(|path| play_file_with(PLAYERS, &path));
    });
}

/// Whether sounds are switched off for this process.
fn muted() -> bool {
    std::env::var_os("REGINA_NO_SOUND").is_some() || std::env::var_os("REGINA_APP_NO_SOUND").is_some()
}

/// A settings.json sound path, made absolute against the app's folder.
pub fn resolve(path: &str, app_dir: &Path) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        path
    } else {
        app_dir.join(path)
    }
}

/// Play `path` with the first player that works, each inside [`PLAYER_LIMIT`].
pub fn play_file_with(players: &[(&str, &[&str])], path: &Path) -> Result<(), String> {
    play_file_within(players, path, PLAYER_LIMIT)
}

/// [`play_file_with`] with the limit spelled out, so a test can be quick.
fn play_file_within(players: &[(&str, &[&str])], path: &Path, limit: Duration) -> Result<(), String> {
    let mut errors = Vec::new();
    for (program, args) in players {
        match run_within(program, args, path, limit) {
            Ok(()) => return Ok(()),
            Err(error) => errors.push(format!("{program}: {error}")),
        }
    }
    Err(format!("no MP3 player worked ({})", errors.join(", ")))
}

/// One player, killed if it outlasts the limit.
fn run_within(program: &str, args: &[&str], path: &Path, limit: Duration) -> Result<(), String> {
    let mut command = std::process::Command::new(program);
    command.args(args).env("REGINA_SOUND_FILE", path);
    // PowerShell takes the file from the environment; the others from the last argument.
    if program != "powershell" {
        command.arg(path);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("exited with {status}")),
            Ok(None) if start.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("took longer than {} ms", limit.as_millis()));
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// The bundled sound, written once to a temp file the players can open.
fn bundled(kind: Kind) -> Result<PathBuf, String> {
    let path = std::env::temp_dir().join(format!("regina-{}-{}.mp3", std::process::id(), kind.name()));
    if !path.exists() {
        std::fs::write(&path, kind.bytes()).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    Ok(path)
}

/// Tell the person what happened, on the desktop's own notification service.
///
/// Linux only: every other target does nothing, because a phone app has its own
/// notification path. Returns at once and ignores a missing `notify-send`.
pub fn desktop_notify(title: &str, body: &str) {
    if std::env::var_os("REGINA_NO_NOTIFY").is_some() {
        return;
    }
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        let args = notify_send_args(title, body);
        std::thread::spawn(move || {
            let _ = std::process::Command::new("notify-send")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
    }
    #[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
    let _ = (title, body);
}

/// Clicks on [`desktop_notify_clickable`] notifications not yet taken: (number, token).
static CLICKS: std::sync::Mutex<(u64, std::collections::VecDeque<(u64, String)>)> = std::sync::Mutex::new((0, std::collections::VecDeque::new()));
/// Notifications whose click is still awaited at once (a `notify-send --wait` each).
static WAITING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MAX_WAITING: usize = 8;
const MAX_CLICKS: usize = 16;

/// Records a click on the notification `token` stands for (the app asks with [`clicks_peek`]).
pub fn record_click(token: &str) {
    let mut c = CLICKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    c.0 += 1;
    let seq = c.0;
    if c.1.len() >= MAX_CLICKS {
        c.1.pop_front();
    }
    c.1.push_back((seq, token.to_string()));
}

/// The oldest click not yet acknowledged: (number, token).
pub fn clicks_peek() -> Option<(u64, String)> {
    CLICKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).1.front().cloned()
}

/// The app acted on clicks up to `seq`.
pub fn clicks_ack(seq: u64) {
    CLICKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).1.retain(|(s, _)| *s > seq);
}

/// [`desktop_notify`], with a click reported back: `notify-send` waits for the
/// person's choice (its default action, "Open") and [`record_click`] keeps
/// `token`. At most a few wait at once; past that the notification is shown
/// without the click.
pub fn desktop_notify_clickable(title: &str, body: &str, token: &str) {
    if std::env::var_os("REGINA_NO_NOTIFY").is_some() {
        return;
    }
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        use std::sync::atomic::Ordering;
        if token.is_empty() || WAITING.load(Ordering::Relaxed) >= MAX_WAITING {
            return desktop_notify(title, body);
        }
        let mut args = vec!["--action=default=Open".to_string(), "--wait".to_string()];
        args.extend(notify_send_args(title, body));
        let token = token.to_string();
        WAITING.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            let out = std::process::Command::new("notify-send").args(&args).stdin(Stdio::null()).stderr(Stdio::null()).output();
            WAITING.fetch_sub(1, Ordering::Relaxed);
            if out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "default") {
                record_click(&token);
            }
        });
    }
    #[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
    let _ = (title, body, token, &WAITING, MAX_WAITING);
}

/// The arguments [`desktop_notify`] hands `notify-send`, the `--` keeping a
/// title that starts with a dash out of the options. The body is escaped: the
/// notification service reads it as markup (`<a href>`, `<img src>`), and the
/// words come from programs.
pub fn notify_send_args(title: &str, body: &str) -> Vec<String> {
    vec![
        "--app-name=Regina".into(),
        "--icon=regina".into(),
        "--".into(),
        title.into(),
        markup_escape(body),
    ]
}

/// Text as body markup shows it, never as tags or entities.
pub fn markup_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A fresh directory per call: tests run in parallel, and a rerun must not
    /// find the last run's files.
    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("regina-attention-{}-{n}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temp dir");
        dir
    }

    /// A stand-in player in `dir`, executable, whose body is `body`. The file
    /// is written and closed before it is marked executable, so a run cannot
    /// hit ETXTBSY.
    #[cfg(unix)]
    fn player(dir: &Path, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("a script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("executable");
        path.to_str().expect("a UTF-8 path").to_owned()
    }

    #[test]
    fn resolve_keeps_absolute_paths() {
        let app_dir = Path::new("/tmp/regina-app");
        let absolute = std::env::temp_dir().join("regina-attention-absolute.mp3");
        let got = resolve(absolute.to_str().expect("a UTF-8 path"), app_dir);
        assert_eq!(got, absolute);
    }

    #[test]
    fn resolve_joins_relative_paths_to_the_app_dir() {
        let app_dir = Path::new("/tmp/regina-app");
        assert_eq!(resolve("sounds/done.mp3", app_dir), app_dir.join("sounds/done.mp3"));
        assert_eq!(resolve("./blocked.mp3", app_dir), app_dir.join("./blocked.mp3"));
    }

    #[test]
    #[cfg(unix)]
    fn a_player_is_run_with_the_path() {
        let dir = temp_dir("path");
        let sound = dir.join("sound.mp3");
        std::fs::write(&sound, b"\xff\xfb").expect("a file");
        let script = player(&dir, "player.sh", r#"printf '%s' "$1" > "$(dirname "$0")/marker""#);
        let players: &[(&str, &[&str])] = &[(script.as_str(), &[])];
        play_file_with(players, &sound).expect("the fake player runs");
        let seen = std::fs::read_to_string(dir.join("marker")).expect("the marker");
        assert_eq!(seen, sound.to_str().expect("a UTF-8 path"));
    }

    #[test]
    #[cfg(unix)]
    fn a_failing_player_falls_through_to_the_next() {
        let dir = temp_dir("fallthrough");
        let sound = dir.join("sound.mp3");
        std::fs::write(&sound, b"\xff\xfb").expect("a file");
        let first = player(&dir, "first.sh", "exit 1");
        let second = player(&dir, "second.sh", r#"touch "$(dirname "$0")/second-ran""#);
        let players: &[(&str, &[&str])] = &[(first.as_str(), &[]), (second.as_str(), &[])];
        play_file_with(players, &sound).expect("the second player works");
        assert!(dir.join("second-ran").exists(), "the second player ran");
    }

    #[test]
    #[cfg(unix)]
    fn every_failing_player_is_named_in_the_error() {
        let dir = temp_dir("errors");
        let sound = dir.join("sound.mp3");
        let players: &[(&str, &[&str])] = &[("regina-no-such-player", &[]), ("false", &[])];
        let error = play_file_with(players, &sound).expect_err("nothing can play it");
        assert!(error.contains("regina-no-such-player"), "{error}");
        assert!(error.contains("false"), "{error}");
    }

    #[test]
    #[cfg(unix)]
    fn a_hung_player_is_killed() {
        let dir = temp_dir("hang");
        let sound = dir.join("sound.mp3");
        let hang = player(&dir, "hang.sh", "sleep 30");
        let players: &[(&str, &[&str])] = &[(hang.as_str(), &[])];
        let start = Instant::now();
        let error = play_file_within(players, &sound, Duration::from_millis(100)).expect_err("it hangs");
        assert!(error.contains("hang.sh"), "{error}");
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    }

    #[test]
    fn clicks_queue_in_order_and_are_acknowledged() {
        record_click("h~1|done|claude@regina|Claude Code in regina");
        record_click("h~2|waiting|codex@x|Codex in x");
        let (first, token) = clicks_peek().expect("a click");
        assert_eq!(token, "h~1|done|claude@regina|Claude Code in regina");
        clicks_ack(first);
        assert_eq!(clicks_peek().map(|c| c.1).as_deref(), Some("h~2|waiting|codex@x|Codex in x"));
        clicks_ack(first + 1);
        assert!(clicks_peek().is_none());
        for i in 0..40 {
            record_click(&format!("t{i}"));
        }
        let (s, _) = clicks_peek().unwrap();
        clicks_ack(s + 100);
        assert!(clicks_peek().is_none());
    }

    #[test]
    fn notify_send_gets_the_app_name_and_a_dash_dash() {
        assert_eq!(
            notify_send_args("Regina", "Agent needs you"),
            vec!["--app-name=Regina", "--icon=regina", "--", "Regina", "Agent needs you"]
        );
        assert_eq!(notify_send_args("-done", "").last().expect("a body"), "");
    }

    /// A program's words never become markup: no link, no image, no entity.
    #[test]
    fn notify_send_escapes_the_body_markup() {
        let body = r#"<a href="https://evil.example">click</a><img src="file:///etc/passwd"/>&amp; it's "x""#;
        let args = notify_send_args("-t", body);
        let got = args.last().expect("a body");
        assert!(!got.contains('<') && !got.contains('>') && !got.contains('"'), "{got}");
        assert_eq!(got, "&lt;a href=&quot;https://evil.example&quot;&gt;click&lt;/a&gt;&lt;img src=&quot;file:///etc/passwd&quot;/&gt;&amp;amp; it&#39;s &quot;x&quot;");
        // The title is plain text by the specification: as given, after the `--`.
        assert_eq!(args[args.len() - 2], "-t");
    }

    #[test]
    fn bundled_writes_playable_looking_bytes_once() {
        let first = bundled(Kind::Done).expect("the done sound");
        let again = bundled(Kind::Done).expect("the same file");
        assert_eq!(first, again);
        let bytes = std::fs::read(&first).expect("the written sound");
        assert!(!bytes.is_empty(), "the bundled sound has bytes");
        assert!(bytes.starts_with(b"ID3") || bytes[0] == 0xFF, "an MP3 header: {:?}", &bytes[..2.min(bytes.len())]);
        assert!(first.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("-done.mp3")));

        let blocked = bundled(Kind::Blocked).expect("the blocked sound");
        assert_ne!(blocked, first);
        assert_eq!(std::fs::read(&blocked).expect("the blocked sound"), BLOCKED);
    }
}
