//! The typing trace: a timestamped log of what happens to every key typed into one
//! terminal, to see where typing latency comes from in a real session (docs/typing-trace.md).
//!
//! One JSON object per line, each with `id` (counting from 1), `t_ms` (milliseconds since
//! the trace began, monotonic), `wall_ms` (Unix time) and `ev`:
//!
//! - `start`: `label`, `keeps_text` (whether typed text is kept), the terminal size.
//! - `key`: `class` (`printable`, `backspace`, `delete`, `arrow`, `home_end`, `enter`,
//!   `escape`, `tab`, `control`, `alt`, `kitty`, `paste`, `other`), `len` (bytes), `seq` (the
//!   input sequence, 0 when not sequenced), `predicted` (drawn at once), `why` (the
//!   predictor's reason), `secret` (the key was typed where a secret may be typed), `edit`
//!   (an editing key's name, `backspace`, `word_rubout`, `home`, ..., whether or not it was
//!   executed in the client), and `text` only when the trace keeps text and the key was not
//!   typed at a secret.
//! - `ack`: `seq`, the core's input watermark, and the PTY's `echo` / `icanon`.
//! - `output`: `len`, `hash` (FNV-1a of the bytes), `sync` (synchronized output began or
//!   ended in it), `cursor_hide` / `cursor_show`, `clear` (an erase of a line or the screen),
//!   `showing` (keys are drawn early after it), and `text` only as for keys.
//! - `drop`: predicted keys taken off the screen, and `why` (`corrected after the settle window: ...`
//!   when the client's line was replaced by the program's after the settle window).
//! - `frame`: a frame drawn with `predicting`.
//! - `paint`: a frame given to the app after keys drawn at once: `keys` and `ms`, the slowest
//!   key to local paint (the report's `key to local paint`).
//! - `present`: the answer carrying that frame left the app's data source for the view: `keys` and
//!   `ms`, the slowest key to presented (the report's `key to presented`): what the frame waited for
//!   after it was drawn (work done in the same answer, on the same thread) is in it.
//! - `freeze`: typing froze on the screen: `why` `"late paint"` (keys drawn at once reached a
//!   frame more than one frame, [`ONE_FRAME`], after they were typed: `keys`, `ms`), `"late
//!   present"` (their frame was drawn in time but handed to the view more than one frame after
//!   they were typed: `keys`, `ms`) or `"not drawn"` (a character or an editing key typed right
//!   after one that was drawn at once was not drawn itself: `seq`, `reason`, the predictor's).
//!   Never at a secret.
//! - `stall`: a stretch of work longer than one frame on the thread that draws typing
//!   (`thread` `"main"`: an answer of the app's data source, `span` the task that took the time,
//!   `ms`), or the server's sync work holding the terminal (`thread` `"sync"`, `span`, `ms`: a
//!   key typed meanwhile waits for it).
//! - `focus`, `resize`, `agent` (an agent was recognised), `stop` (`why`).
//!
//! Typed and printed text is left out unless the trace was started with text, and even then
//! never while the predictor says a secret may be typed (no echo, a secret prompt, a mask,
//! the program's opt-out). The file is created `0600`, stops at [`MAX_BYTES`] or after
//! [`MAX_DURATION`], and is never sent anywhere. Stopping writes a report next to it.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// The most a trace writes before it stops itself.
pub const MAX_BYTES: u64 = 8 << 20;
/// The longest a trace runs before it stops itself.
pub const MAX_DURATION: Duration = Duration::from_secs(600);
/// The most trace files (logs and reports) kept in the folder: older ones are deleted when a
/// trace starts.
pub const MAX_FILES: usize = 40;

/// One frame at 60 Hz: a key drawn at once must reach the screen within it.
pub const ONE_FRAME: Duration = Duration::from_micros(16_667);

/// The marker phrase that starts a trace when one is armed: `typing from agent <name>` then
/// Enter; `typing from agent stop` stops it.
pub const MARKER: &str = "typing from agent ";

/// How a trace is started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TraceOptions {
    /// What the person says is running (`claude`, `agy`, ...).
    pub label: String,
    /// Keep typed and printed text (never at a secret). Off by default.
    pub text: bool,
}

/// The kind of a key, without what it typed.
pub fn key_class(bytes: &[u8]) -> &'static str {
    match bytes {
        [b' '..=b'~'] => "printable",
        [0x7f] | [0x08] => "backspace",
        [b'\r'] | [b'\n'] => "enter",
        [b'\t'] => "tab",
        [0x1b] => "escape",
        [c] if *c < 0x20 => "control",
        b"\x1b[3~" => "delete",
        b"\x1b[A" | b"\x1b[B" | b"\x1b[C" | b"\x1b[D" | b"\x1bOA" | b"\x1bOB" | b"\x1bOC" | b"\x1bOD" => "arrow",
        b"\x1b[H" | b"\x1b[F" | b"\x1bOH" | b"\x1bOF" | b"\x1b[1~" | b"\x1b[4~" => "home_end",
        [0x1b, b'[', .., b'u'] => "kitty",
        [0x1b, b'[', b'2', b'0', b'0', b'~', ..] => "paste",
        [0x1b, c] if c.is_ascii_graphic() => "alt",
        _ if std::str::from_utf8(bytes).is_ok_and(|s| s.chars().count() == 1) => "printable",
        _ if bytes.len() > 8 => "paste",
        _ => "other",
    }
}

fn fnv(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn has(bytes: &[u8], pat: &[u8]) -> bool {
    bytes.windows(pat.len()).any(|w| w == pat)
}

/// One key, for the report.
#[derive(Clone, Debug)]
struct KeyStat {
    seq: u64,
    at: Instant,
    predicted: bool,
    acked: Option<Instant>,
    /// The first output after its ACK (its echo, or the program's answer).
    answered: Option<Instant>,
    /// The editing key it was (`backspace`, `home`, ...).
    edit: Option<String>,
    /// The first frame the app was given after the key (a key drawn at once is in it).
    painted: Option<Instant>,
    /// When that frame was handed to the view (the end of the answer that drew it).
    presented: Option<Instant>,
    /// Typing froze at this key (see the `freeze` event).
    froze: bool,
}

/// A running trace.
pub struct Trace {
    file: File,
    path: PathBuf,
    opts: TraceOptions,
    start: Instant,
    written: u64,
    next_id: u64,
    keys: Vec<KeyStat>,
    drops: u32,
    dropped_after_contradiction: u32,
    /// Drops that corrected the client's line after the settle window.
    corrected: u32,
    /// The longest a key drawn at once waited for its frame past [`ONE_FRAME`].
    worst_freeze: Duration,
    /// Keys drawn in time whose frame was handed to the view later than [`ONE_FRAME`].
    late_present: u32,
    /// The longest stretch of work on the main thread, and the task it was; how many passed one frame.
    main_stall: (Duration, String, u32),
    /// The longest the server's sync work held the terminal, and the task; how many passed one frame.
    sync_stall: (Duration, String, u32),
}

impl Trace {
    /// Starts a trace in `dir` (created `0700` if needed), as `typing-<unix ms>-<label>.jsonl`.
    /// The label keeps only `A-Z a-z 0-9 - _` (at most 32): it can never name another folder.
    /// A `dir` that is a symbolic link, or that is not ours to make private, is refused; files
    /// are only ever created new (never through a link left in the folder), and only the newest
    /// [`MAX_FILES`] trace files are kept.
    pub fn start(dir: &Path, mut opts: TraceOptions, cols: u16, rows: u16, now: Instant) -> io::Result<Trace> {
        std::fs::create_dir_all(dir)?;
        let meta = std::fs::symlink_metadata(dir)?;
        if !meta.file_type().is_dir() {
            return Err(io::Error::other("the traces folder is not a plain folder"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Fails unless the folder is ours.
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        opts.label = sanitize_label(&opts.label);
        prune(dir, MAX_FILES.saturating_sub(2));
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let name = if opts.label.is_empty() { "trace" } else { &opts.label };
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        // Two terminals starting in the same millisecond each get their own file.
        let (file, path) = (1..=64)
            .find_map(|n| {
                let file = if n == 1 { format!("typing-{wall}-{name}.jsonl") } else { format!("typing-{wall}-{name}-{n}.jsonl") };
                let path = dir.join(file);
                match o.open(&path) {
                    Ok(f) => Some(Ok((f, path))),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => None,
                    Err(e) => Some(Err(e)),
                }
            })
            .unwrap_or_else(|| Err(io::Error::other("no free trace file name")))?;
        let mut t = Trace { file, path, opts, start: now, written: 0, next_id: 1, keys: Vec::new(), drops: 0, dropped_after_contradiction: 0, corrected: 0, worst_freeze: Duration::ZERO, late_present: 0, main_stall: (Duration::ZERO, String::new(), 0), sync_stall: (Duration::ZERO, String::new(), 0) };
        let (label, text) = (t.opts.label.clone(), t.opts.text);
        t.write(now, "start", json!({"label": label, "keeps_text": text, "cols": cols, "rows": rows}));
        Ok(t)
    }

    /// The log's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The label it was started with.
    pub fn label(&self) -> &str {
        &self.opts.label
    }

    /// Whether the trace has run out of room or time (the session then stops it).
    pub fn spent(&self, now: Instant) -> bool {
        self.written >= MAX_BYTES || now.saturating_duration_since(self.start) >= MAX_DURATION
    }

    fn write(&mut self, at: Instant, ev: &str, mut fields: Value) {
        if self.written >= MAX_BYTES {
            return;
        }
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        let t = at.saturating_duration_since(self.start).as_secs_f64() * 1000.0;
        if let Some(o) = fields.as_object_mut() {
            o.insert("id".into(), json!(self.next_id));
            o.insert("t_ms".into(), json!((t * 1000.0).round() / 1000.0));
            o.insert("wall_ms".into(), json!(wall));
            o.insert("ev".into(), json!(ev));
        }
        self.next_id += 1;
        let mut line = fields.to_string();
        line.push('\n');
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.written += line.len() as u64;
        }
    }

    /// A key sent. `secret`: typed where a secret may be typed (its text is never kept).
    /// `edit`: the editing key it is (the predictor's `last_edit`), executed in the client when
    /// `predicted`.
    #[allow(clippy::too_many_arguments)]
    pub fn key(&mut self, at: Instant, bytes: &[u8], seq: u64, predicted: bool, why: &str, secret: bool, edit: Option<&str>) {
        let mut f = json!({"class": key_class(bytes), "len": bytes.len(), "seq": seq, "predicted": predicted, "why": why, "secret": secret});
        if let Some(e) = edit {
            f["edit"] = json!(e);
        }
        if self.opts.text && !secret {
            f["text"] = json!(String::from_utf8_lossy(bytes));
        }
        self.write(at, "key", f);
        // Typing that was drawn at once and stops being drawn mid-line is a freeze on the screen.
        let typing = key_class(bytes) == "printable" || edit.is_some();
        // Only the instant model's misses (`not drawn: ...`): the conservative rules never drew the line at once.
        let froze = typing && !predicted && !secret && why.starts_with("not drawn") && self.keys.last().is_some_and(|k| k.predicted);
        if froze {
            self.write(at, "freeze", json!({"why": "not drawn", "seq": seq, "reason": why}));
        }
        self.keys.push(KeyStat { seq, at, predicted, acked: None, answered: None, edit: edit.map(str::to_string), painted: None, presented: None, froze });
    }

    /// A frame was given to the app to draw: the keys typed since are on the screen if they were
    /// drawn at once (`key to local paint` in the report; a `paint` event names the slowest).
    pub fn painted(&mut self, at: Instant) {
        let mut slowest: Option<Duration> = None;
        let (mut n, mut late) = (0, 0);
        for k in self.keys.iter_mut().rev() {
            if k.painted.is_some() {
                break;
            }
            k.painted = Some(at);
            if k.predicted {
                n += 1;
                let d = at.saturating_duration_since(k.at);
                slowest = slowest.max(Some(d));
                if d > ONE_FRAME {
                    k.froze = true;
                    late += 1;
                }
            }
        }
        if let Some(d) = slowest {
            let ms = (d.as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
            self.write(at, "paint", json!({"keys": n, "ms": ms}));
            if late > 0 {
                self.worst_freeze = self.worst_freeze.max(d);
                self.write(at, "freeze", json!({"why": "late paint", "keys": late, "ms": ms}));
            }
        }
    }

    /// The answer carrying the frames drawn since the last call was handed to the view: the keys painted in
    /// them are on their way to the screen (`key to presented` in the report). A frame drawn in time but
    /// handed over later than one frame after a key drawn at once is a freeze (`late present`).
    pub fn presented(&mut self, at: Instant) {
        let mut slowest: Option<Duration> = None;
        let (mut n, mut late) = (0, 0);
        for k in self.keys.iter_mut().rev() {
            if k.presented.is_some() {
                break;
            }
            if k.painted.is_none() {
                continue;
            }
            k.presented = Some(at);
            if k.predicted {
                n += 1;
                let d = at.saturating_duration_since(k.at);
                slowest = slowest.max(Some(d));
                if d > ONE_FRAME && !k.froze {
                    k.froze = true;
                    late += 1;
                }
            }
        }
        if let Some(d) = slowest {
            let ms = (d.as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
            self.write(at, "present", json!({"keys": n, "ms": ms}));
            if late > 0 {
                self.late_present += late;
                self.worst_freeze = self.worst_freeze.max(d);
                self.write(at, "freeze", json!({"why": "late present", "keys": late, "ms": ms}));
            }
        }
    }

    /// A stretch of work that ended at `at` and took `took`: on the `"main"` thread (the app's data
    /// source, which also draws typing) or the server's `"sync"` work holding the terminal. `span` names
    /// the task. The longest of each is in the report; one longer than [`ONE_FRAME`] is logged.
    pub fn stall(&mut self, at: Instant, thread: &str, span: &str, took: Duration) {
        let worst = if thread == "main" { &mut self.main_stall } else { &mut self.sync_stall };
        if took > worst.0 {
            worst.0 = took;
            worst.1 = span.to_string();
        }
        if took > ONE_FRAME {
            worst.2 += 1;
            let ms = (took.as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
            self.write(at, "stall", json!({"thread": thread, "span": span, "ms": ms}));
        }
    }

    /// The core's input watermark.
    pub fn ack(&mut self, at: Instant, seq: u64, echo: bool, icanon: bool) {
        self.write(at, "ack", json!({"seq": seq, "echo": echo, "icanon": icanon}));
        // From the newest key back to the newest one already acknowledged: O(keys since) per ACK.
        for k in self.keys.iter_mut().rev() {
            if k.acked.is_some() {
                break;
            }
            if k.seq > 0 && k.seq <= seq {
                k.acked = Some(at);
            }
        }
    }

    /// Output from the core. `showing`: keys are drawn early after it.
    pub fn output(&mut self, at: Instant, bytes: &[u8], showing: bool, secret: bool) {
        let mut f = json!({
            "len": bytes.len(),
            "hash": fnv(bytes),
            "sync": has(bytes, b"\x1b[?2026h") || has(bytes, b"\x1b[?2026l"),
            "cursor_hide": has(bytes, b"\x1b[?25l"),
            "cursor_show": has(bytes, b"\x1b[?25h"),
            "clear": has(bytes, b"\x1b[2K") || has(bytes, b"\x1b[K") || has(bytes, b"\x1b[J") || has(bytes, b"\x1b[2J"),
            "showing": showing,
        });
        if self.opts.text && !secret {
            f["text"] = json!(String::from_utf8_lossy(bytes));
        }
        self.write(at, "output", f);
        for k in self.keys.iter_mut().rev() {
            if k.answered.is_some() {
                break;
            }
            if k.acked.is_some() {
                k.answered = Some(at);
            }
        }
    }

    /// Keys drawn early were taken off the screen.
    pub fn dropped(&mut self, at: Instant, why: &str) {
        self.drops += 1;
        if why.contains("something else") || why.contains("masked") {
            self.dropped_after_contradiction += 1;
        }
        if why.starts_with("corrected") {
            self.corrected += 1;
        }
        self.write(at, "drop", json!({"why": why}));
    }

    /// Anything else worth a line (`focus`, `resize`, `agent`, `frame`).
    pub fn note(&mut self, at: Instant, ev: &str, fields: Value) {
        self.write(at, ev, fields);
    }

    /// Stops the trace: writes the `stop` line and the report next to the log. Returns the report's path.
    pub fn stop(mut self, at: Instant, why: &str) -> io::Result<PathBuf> {
        self.write(at, "stop", json!({"why": why}));
        self.file.flush()?;
        let report = self.report();
        let path = self.path.with_extension("report.txt");
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        o.open(&path)?.write_all(report.as_bytes())?;
        Ok(path)
    }

    /// Editing keys: how many were typed and how many were executed in the client (drawn at
    /// once), in all and per key. Empty when none was typed.
    fn edit_report(&self) -> String {
        let mut per: Vec<(&str, usize, usize)> = Vec::new();
        for k in &self.keys {
            let Some(e) = k.edit.as_deref() else { continue };
            match per.iter_mut().find(|p| p.0 == e) {
                Some(p) => {
                    p.1 += 1;
                    p.2 += usize::from(k.predicted);
                }
                None => per.push((e, 1, usize::from(k.predicted))),
            }
        }
        if per.is_empty() {
            return String::new();
        }
        per.sort();
        let (typed, local): (usize, usize) = per.iter().fold((0, 0), |a, p| (a.0 + p.1, a.1 + p.2));
        let each: Vec<String> = per.iter().map(|(e, n, l)| format!("{e} {l}/{n}")).collect();
        format!("\nediting keys: {typed} ({local} executed in the client at once)\n  {}\n", each.join(", "))
    }

    /// The summary: keystroke to visible (0 for a key drawn at once, else the program's first
    /// output after its ACK), keystroke to ACK, the program's lag after the ACK, the drops.
    pub fn report(&self) -> String {
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let pct = |mut v: Vec<f64>, p: usize| -> String {
            if v.is_empty() {
                return "-".into();
            }
            v.sort_by(|a, b| a.total_cmp(b));
            format!("{:.0}", v[((v.len() - 1) * p) / 100])
        };
        let visible: Vec<f64> =
            self.keys.iter().filter_map(|k| if k.predicted { Some(0.0) } else { k.answered.map(|a| ms(a - k.at)) }).collect();
        let ack: Vec<f64> = self.keys.iter().filter_map(|k| k.acked.map(|a| ms(a - k.at))).collect();
        let lag: Vec<f64> = self.keys.iter().filter_map(|k| Some(ms(k.answered? - k.acked?))).collect();
        let paint: Vec<f64> = self.keys.iter().filter(|k| k.predicted).filter_map(|k| k.painted.map(|p| ms(p.saturating_duration_since(k.at)))).collect();
        let present: Vec<f64> = self.keys.iter().filter(|k| k.predicted).filter_map(|k| k.presented.map(|p| ms(p.saturating_duration_since(k.at)))).collect();
        let predicted = self.keys.iter().filter(|k| k.predicted).count();
        let stall = visible.iter().copied().fold(0.0, f64::max);
        let line = |name: &str, v: &[f64]| format!("{name:<28} p50 {:>6} ms   p95 {:>6} ms   max {:>6} ms\n", pct(v.to_vec(), 50), pct(v.to_vec(), 95), pct(v.to_vec(), 100));
        let mut r = format!(
            "Regina typing trace: {}\nlabel: {}\nkeys: {} ({} drawn at once)\n\n",
            self.path.display(),
            if self.opts.label.is_empty() { "-" } else { &self.opts.label },
            self.keys.len(),
            predicted
        );
        r += &line("keystroke to visible", &visible);
        r += &line("keystroke to ACK", &ack);
        r += &line("program answer after ACK", &lag);
        r += &line("key to local paint", &paint);
        if !present.is_empty() {
            r += &line("key to presented", &present);
        }
        let not_drawn = self.keys.iter().filter(|k| k.froze && !k.predicted).count();
        let late_present = self.late_present as usize;
        let late = self.keys.iter().filter(|k| k.froze && k.predicted).count().saturating_sub(late_present);
        r += &format!(
            "freezes: {} ({not_drawn} keys not drawn mid-line, {late} painted later than one frame, {late_present} presented later than one frame, longest {:.0} ms)\n",
            not_drawn + late + late_present,
            ms(self.worst_freeze)
        );
        for (name, (d, span, over)) in [("main thread", &self.main_stall), ("server sync holding the terminal", &self.sync_stall)] {
            if !span.is_empty() {
                r += &format!("{name}: longest {:.1} ms ({span}), {over} longer than one frame\n", ms(*d));
            }
        }
        r += &self.edit_report();
        r += &format!(
            "\npredictions dropped: {} ({} because the program drew something else)\ncorrected after the settle window: {}\nlongest wait for a key: {:.0} ms\n",
            self.drops, self.dropped_after_contradiction, self.corrected, stall
        );
        r += "\nkeystroke to visible: 0 for a key drawn at once, else the first output after the key's ACK.\nkey to local paint: from a key drawn at once to the first frame the app was given after it (the client's own time).\nkey to presented: from a key drawn at once to the end of the answer that handed its frame to the view.\nfreezes: keys typed into a line drawn at once that the next frame did not show (not drawn, or painted or presented later than one frame, 16.7 ms).\nmain thread: the longest answer of the app's data source (it also draws typing) and the task in it that took the time; server sync: the longest the server's output, applied off the main thread, held the terminal (a key waits for it).\n";
        r
    }
}

/// A label as it may appear in a file name: `A-Z a-z 0-9 - _`, at most 32.
pub fn sanitize_label(label: &str) -> String {
    label.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(32).collect()
}

/// Deletes the oldest trace files in `dir` beyond the newest `keep` (plain files named
/// `typing-...` only; links and anything else are left alone).
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(u128, String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let ms: u128 = name.strip_prefix("typing-")?.split('-').next()?.parse().ok()?;
            Some((ms, name, e.path()))
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort();
    let extra = files.len() - keep;
    for (_, _, path) in files.into_iter().take(extra) {
        let _ = std::fs::remove_file(path);
    }
}

/// Watches typed keys for the marker phrase while a trace is armed: `typing from agent <name>`
/// then Enter starts one labelled `<name>`, `typing from agent stop` then Enter stops it. The
/// phrase itself reaches the program (it is typed text); the trace's first line says so.
#[derive(Default)]
pub struct Marker {
    line: String,
}

/// What the marker phrase asked for.
#[derive(Debug, PartialEq, Eq)]
pub enum MarkerAction {
    Start(String),
    Stop,
}

impl Marker {
    /// A key typed. Returns an action when Enter ends a marker phrase.
    pub fn key(&mut self, bytes: &[u8]) -> Option<MarkerAction> {
        match key_class(bytes) {
            "printable" => {
                self.line.push_str(&String::from_utf8_lossy(bytes));
                if self.line.len() > 64 {
                    self.line.drain(..self.line.len() - 64);
                }
                None
            }
            "backspace" => {
                self.line.pop();
                None
            }
            "enter" => {
                let line = std::mem::take(&mut self.line);
                let rest = line.trim().strip_prefix(MARKER.trim_end())?.trim();
                match rest {
                    "" => None,
                    "stop" => Some(MarkerAction::Stop),
                    // Only a name a file may carry: `typing from agent ../x` is not the phrase.
                    name if !name.is_empty() && sanitize_label(name) == name => Some(MarkerAction::Start(name.to_string())),
                    _ => None,
                }
            }
            _ => {
                self.line.clear();
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("regina-trace-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn lines(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn a_trace_is_json_lines_with_ids_times_and_no_typed_text_by_default() {
        let d = dir("plain");
        let t0 = Instant::now();
        let mut t = Trace::start(&d, TraceOptions { label: "agy".into(), text: false }, 80, 24, t0).unwrap();
        t.key(t0 + Duration::from_millis(1), b"s", 1, true, "drawn at once", false, None);
        t.key(t0 + Duration::from_millis(2), b"\x7f", 2, false, "conservative rules", false, Some("backspace"));
        t.ack(t0 + Duration::from_millis(40), 2, false, false);
        t.output(t0 + Duration::from_millis(60), b"\x1b[?2026h\x1b[?25lsecret-ish output\x1b[2K\x1b[?2026l", false, false);
        t.dropped(t0 + Duration::from_millis(61), "the program drew something else");
        let log = t.path().to_path_buf();
        let report = t.stop(t0 + Duration::from_millis(70), "button").unwrap();
        let l = lines(&log);
        assert_eq!(l.iter().map(|e| e["id"].as_u64().unwrap()).collect::<Vec<_>>(), (1..=7).collect::<Vec<_>>());
        assert_eq!(l.iter().map(|e| e["ev"].as_str().unwrap()).collect::<Vec<_>>(), ["start", "key", "key", "ack", "output", "drop", "stop"]);
        assert_eq!(l[1]["class"], "printable");
        assert_eq!(l[2]["class"], "backspace");
        assert_eq!(l[4]["sync"], true);
        assert_eq!(l[4]["cursor_hide"], true);
        assert_eq!(l[4]["clear"], true);
        assert!(l.iter().all(|e| e["wall_ms"].as_u64().is_some() && e["t_ms"].as_f64().is_some()));
        let raw = std::fs::read_to_string(&log).unwrap();
        assert!(!raw.contains("\"text\""), "no typed or printed text by default: {raw}");
        assert!(!raw.contains("secret-ish"), "output only as a hash");
        let r = std::fs::read_to_string(&report).unwrap();
        assert!(r.contains("keys: 2 (1 drawn at once)") && r.contains("predictions dropped: 1 (1 because"), "{r}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&log).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&report).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn typed_text_is_kept_only_when_asked_and_never_at_a_secret() {
        let d = dir("text");
        let t0 = Instant::now();
        let mut t = Trace::start(&d, TraceOptions { label: "claude".into(), text: true }, 80, 24, t0).unwrap();
        t.key(t0, b"h", 1, true, "drawn at once", false, None);
        t.key(t0, b"p", 2, false, "not drawn: a secret prompt", true, None);
        t.output(t0, b"Password: ", false, false);
        t.output(t0, b"*", false, true);
        let log = t.path().to_path_buf();
        t.stop(t0, "test").unwrap();
        let l = lines(&log);
        assert_eq!(l[1]["text"], "h");
        assert!(l[2].get("text").is_none(), "a key at a secret keeps no text");
        assert_eq!(l[3]["text"], "Password: ");
        assert!(l[4].get("text").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_marker_phrase_starts_and_stops() {
        let mut m = Marker::default();
        let mut typed = |s: &str| s.bytes().map(|b| m.key(&[b])).last().flatten();
        assert_eq!(typed("typing from agent agy\r"), Some(MarkerAction::Start("agy".into())));
        assert_eq!(typed("typing from agent stop\r"), Some(MarkerAction::Stop));
        assert_eq!(typed("hello\r"), None);
        assert_eq!(typed("typing from agent two words\r"), None);
        let mut m = Marker::default();
        for b in b"typing from agent cla" {
            m.key(&[*b]);
        }
        m.key(b"\x1b[D");
        assert_eq!(m.key(b"\r"), None, "an arrow in the middle is not the phrase");
    }

    #[test]
    fn pasted_text_and_odd_names_are_not_the_marker_phrase() {
        let mut m = Marker::default();
        assert_eq!(m.key(b"\x1b[200~typing from agent claude\x1b[201~"), None);
        assert_eq!(m.key(b"\r"), None, "a bracketed paste of the phrase");
        assert_eq!(m.key(b"typing from agent claude"), None);
        assert_eq!(m.key(b"\r"), None, "a paste without brackets (one chunk)");
        let mut typed = |s: &str| s.bytes().map(|b| m.key(&[b])).last().flatten();
        assert_eq!(typed("typing from agent ../../x\r"), None, "not a name a file may carry");
        assert_eq!(typed("typing from agent a/b\r"), None);
        assert_eq!(typed("typing from agent claude-2\r"), Some(MarkerAction::Start("claude-2".into())));
    }

    #[test]
    fn the_label_never_leaves_the_folder_and_links_are_refused() {
        let d = dir("paths");
        let t0 = Instant::now();
        let t = Trace::start(&d, TraceOptions { label: "../../x/..".into(), text: false }, 80, 24, t0).unwrap();
        assert_eq!(t.path().parent(), Some(d.as_path()));
        assert!(t.path().file_name().unwrap().to_str().unwrap().ends_with("-x.jsonl"), "{:?}", t.path());
        assert_eq!(t.label(), "x");
        // Two traces in the same millisecond each get a file.
        let u = Trace::start(&d, TraceOptions { label: "x".into(), text: false }, 80, 24, t0).unwrap();
        assert_ne!(t.path(), u.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
            // A link planted where the report goes is never written through.
            let target = d.with_extension("target");
            std::fs::write(&target, "untouched").unwrap();
            std::os::unix::fs::symlink(&target, t.path().with_extension("report.txt")).unwrap();
            assert!(t.stop(t0, "test").is_err());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
            let _ = std::fs::remove_file(&target);
            // A traces folder that is a link is refused.
            let real = dir("paths-real");
            std::fs::create_dir_all(&real).unwrap();
            let link = dir("paths-link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(Trace::start(&link, TraceOptions::default(), 80, 24, t0).is_err());
            assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
            let _ = std::fs::remove_file(&link);
            let _ = std::fs::remove_dir_all(&real);
        }
        drop(u);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_the_newest_trace_files_are_kept() {
        let d = dir("prune");
        std::fs::create_dir_all(&d).unwrap();
        for ms in 0..(MAX_FILES as u64 + 10) {
            std::fs::write(d.join(format!("typing-{}-old.jsonl", 1_000_000_000_000 + ms)), "").unwrap();
        }
        std::fs::write(d.join("notes.txt"), "kept").unwrap();
        let t = Trace::start(&d, TraceOptions::default(), 80, 24, Instant::now()).unwrap();
        let names: Vec<String> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(names.iter().filter(|n| n.starts_with("typing-")).count(), MAX_FILES - 1, "the newest, and the new log");
        assert!(names.contains(&"notes.txt".to_string()), "other files are left alone");
        assert!(!names.contains(&"typing-1000000000000-old.jsonl".to_string()), "the oldest went");
        drop(t);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_report_times_a_key_drawn_at_once_to_its_local_paint() {
        let d = dir("paint");
        let t0 = Instant::now();
        let mut t = Trace::start(&d, TraceOptions::default(), 80, 24, t0).unwrap();
        t.key(t0, b"a", 1, true, "drawn at once", false, None);
        t.key(t0 + Duration::from_millis(1), b"b", 2, true, "drawn at once", false, None);
        t.painted(t0 + Duration::from_millis(4));
        t.key(t0 + Duration::from_millis(10), b"\r", 3, false, "not drawn", false, None);
        t.painted(t0 + Duration::from_millis(11));
        t.painted(t0 + Duration::from_millis(50));
        let log = t.path().to_path_buf();
        let r = std::fs::read_to_string(t.stop(t0, "test").unwrap()).unwrap();
        assert!(r.contains("key to local paint           p50      3 ms   p95      3 ms   max      4 ms"), "{r}");
        assert!(r.contains("freezes: 0 (0 keys not drawn mid-line, 0 painted later than one frame"), "{r}");
        let paints: Vec<_> = lines(&log).into_iter().filter(|l| l["ev"] == "paint").collect();
        assert_eq!(paints.len(), 1, "only frames that showed a key drawn at once: {paints:?}");
        assert_eq!((paints[0]["keys"].as_u64(), paints[0]["ms"].as_f64()), (Some(2), Some(4.0)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A frame drawn at once but handed to the view late (the answer that drew it went on with other
    /// work on the same thread, as 0.1.47's applied the server's output after drawing the key) is a
    /// freeze, and the stall that made it late is named.
    #[test]
    fn a_frame_presented_late_is_a_freeze_and_the_longest_stall_is_named() {
        let d = dir("present");
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut t = Trace::start(&d, TraceOptions::default(), 80, 24, t0).unwrap();
        t.key(t0, b"a", 1, true, "drawn at once", false, None);
        t.painted(ms(2));
        t.stall(ms(3), "main", "terminalKey: input and frame", Duration::from_millis(3));
        t.presented(ms(3));
        // Drawn 2 ms after it was typed, handed over 90 ms later: the answer applied output after drawing it.
        t.key(ms(100), b"b", 2, true, "drawn at once", false, None);
        t.painted(ms(102));
        t.stall(ms(190), "main", "terminalKey: apply output", Duration::from_millis(90));
        t.presented(ms(190));
        t.stall(ms(200), "sync", "apply", Duration::from_millis(2));
        t.stall(ms(300), "sync", "history apply", Duration::from_millis(20));
        let log = t.path().to_path_buf();
        let r = std::fs::read_to_string(t.stop(ms(400), "test").unwrap()).unwrap();
        assert!(r.contains("key to local paint           p50      2 ms   p95      2 ms   max      2 ms"), "{r}");
        assert!(r.contains("key to presented             p50      3 ms   p95      3 ms   max     90 ms"), "{r}");
        assert!(r.contains("freezes: 1 (0 keys not drawn mid-line, 0 painted later than one frame, 1 presented later than one frame, longest 90 ms)"), "{r}");
        assert!(r.contains("main thread: longest 90.0 ms (terminalKey: apply output), 1 longer than one frame"), "{r}");
        assert!(r.contains("server sync holding the terminal: longest 20.0 ms (history apply), 1 longer than one frame"), "{r}");
        let events = lines(&log);
        let stalls: Vec<&Value> = events.iter().filter(|l| l["ev"] == "stall").collect();
        assert_eq!(stalls.len(), 2, "only stretches over one frame are logged: {stalls:?}");
        assert_eq!((stalls[0]["thread"].as_str(), stalls[0]["span"].as_str(), stalls[0]["ms"].as_f64()), (Some("main"), Some("terminalKey: apply output"), Some(90.0)));
        let late: Vec<&Value> = events.iter().filter(|l| l["ev"] == "freeze").collect();
        assert_eq!((late.len(), late[0]["why"].as_str()), (1, Some("late present")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_freeze_is_recorded_when_a_key_misses_its_frame_or_is_not_drawn_mid_line() {
        let d = dir("freeze");
        let t0 = Instant::now();
        let mut t = Trace::start(&d, TraceOptions::default(), 80, 24, t0).unwrap();
        t.key(t0, b"a", 1, true, "drawn at once", false, None);
        t.painted(t0 + Duration::from_millis(5));
        // Drawn at once but its frame came 120 ms later (the client's own path stalled).
        t.key(t0 + Duration::from_millis(10), b"b", 2, true, "drawn at once", false, None);
        t.painted(t0 + Duration::from_millis(130));
        // Not drawn right after a key that was: typing froze on the screen.
        t.key(t0 + Duration::from_millis(140), b"c", 3, false, "not drawn: waiting for the program to answer an earlier key", false, None);
        t.painted(t0 + Duration::from_millis(141));
        // Not drawn, but at a secret or after Enter: no freeze.
        t.key(t0 + Duration::from_millis(150), b"\r", 4, false, "not drawn: Enter", false, None);
        t.key(t0 + Duration::from_millis(160), b"d", 5, false, "not drawn: waiting for the program", false, None);
        t.key(t0 + Duration::from_millis(170), b"e", 6, true, "drawn at once", false, None);
        t.key(t0 + Duration::from_millis(180), b"p", 7, false, "not drawn: a secret prompt", true, None);
        let log = t.path().to_path_buf();
        let r = std::fs::read_to_string(t.stop(t0, "test").unwrap()).unwrap();
        assert!(r.contains("freezes: 2 (1 keys not drawn mid-line, 1 painted later than one frame, 0 presented later than one frame, longest 120 ms)"), "{r}");
        let freezes: Vec<Value> = lines(&log).into_iter().filter(|l| l["ev"] == "freeze").collect();
        assert_eq!(freezes.len(), 2, "{freezes:?}");
        assert_eq!((freezes[0]["why"].as_str(), freezes[0]["ms"].as_f64()), (Some("late paint"), Some(120.0)));
        assert_eq!((freezes[1]["why"].as_str(), freezes[1]["seq"].as_u64()), (Some("not drawn"), Some(3)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_report_counts_editing_keys_executed_in_the_client_and_corrections() {
        let d = dir("edits");
        let t0 = Instant::now();
        let mut t = Trace::start(&d, TraceOptions::default(), 80, 24, t0).unwrap();
        t.key(t0, b"\x17", 1, true, "drawn at once", false, Some("word_rubout"));
        t.key(t0, b"\x7f", 2, true, "drawn at once", false, Some("backspace"));
        t.key(t0, b"\x7f", 3, false, "not drawn: the input line could not be read for sure", false, Some("backspace"));
        t.key(t0, b"a", 4, true, "drawn at once", false, None);
        t.dropped(t0, "corrected after the settle window: the program drew something else");
        let log = t.path().to_path_buf();
        let r = std::fs::read_to_string(t.stop(t0, "test").unwrap()).unwrap();
        assert!(r.contains("editing keys: 3 (2 executed in the client at once)\n  backspace 1/2, word_rubout 1/1"), "{r}");
        assert!(r.contains("corrected after the settle window: 1") && r.contains("predictions dropped: 1 (1 because"), "{r}");
        let l = lines(&log);
        assert_eq!(l[1]["edit"], "word_rubout");
        assert!(l[4].get("edit").is_none(), "a character is no editing key");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn key_classes() {
        for (b, c) in [
            (&b"a"[..], "printable"),
            ("é".as_bytes(), "printable"),
            (b"\x7f", "backspace"),
            (b"\r", "enter"),
            (b"\x1b", "escape"),
            (b"\x1b[A", "arrow"),
            (b"\x1b[97u", "kitty"),
            (b"\x1bb", "alt"),
            (b"\x03", "control"),
            (b"\x1b[200~hi\x1b[201~", "paste"),
        ] {
            assert_eq!(key_class(b), c, "{b:?}");
        }
    }
}
