//! A terminal: its record, its emulator, its viewers and its input. Each
//! terminal has its own lock; nothing here waits while holding it.

use crate::core::Core;
use crate::holder::HolderLink;
use crate::record::{self, Record};
use crate::store::now_ms;
use crate::viewer::Viewer;
use bytes::Bytes;
use regina_proto::frame;
use regina_proto::holder as hp;
use regina_vt::Screen;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Escape-stripped output kept for `terminal.wait --output`.
const RECENT: usize = 64 * 1024;

#[derive(Default)]
pub struct Human {
    /// The last key a person typed.
    pub last_key: Option<Instant>,
    /// Printable keys typed since the last line end (a draft).
    pub draft: i64,
}

pub struct TermState {
    pub rec: Record,
    pub screen: Option<Screen>,
    pub viewers: Vec<Arc<Viewer>>,
    pub holder: Option<Arc<HolderLink>>,
    pub killing: bool,
    /// Termios ECHO/ICANON, once the holder told it.
    pub flags: Option<u8>,
    pub last_output: Instant,
    pub born: Instant,
    pub human: Human,
    /// An agent call is typing: viewer input waits in `held`.
    pub typing: bool,
    pub held: Vec<Vec<u8>>,
    pub recent: String,
    pub recent_base: u64,
    strip: Strip,
    pub ever_viewed: bool,
    /// The size a terminal had before any viewer.
    pub base_size: (u16, u16),
    /// The OSC 7577 token programs were given.
    pub resume_token: Option<String>,
    /// A verified resume record (argv, cwd) from the program.
    pub resume_cmd: Option<(Vec<String>, String)>,
    /// Kept terminals: when the replacement started (resets the ladder).
    pub replaced_at: Option<Instant>,
    pub ladder: usize,
    /// Kept terminal lost its program: replacement pending.
    pub lost: bool,
}

pub struct Term {
    pub num: u32,
    pub addr: String,
    st: Mutex<TermState>,
    /// Bumped on every change waiters may care about.
    pub changed: watch::Sender<u64>,
    pub core: Weak<Core>,
}

impl Term {
    pub fn new(core: &Arc<Core>, num: u32, rec: Record, screen: Option<Screen>) -> Arc<Term> {
        let size = (rec.cols, rec.rows);
        Arc::new(Term {
            num,
            addr: rec.address.clone(),
            st: Mutex::new(TermState {
                rec,
                screen,
                viewers: Vec::new(),
                holder: None,
                killing: false,
                flags: None,
                last_output: Instant::now(),
                born: Instant::now(),
                human: Human::default(),
                typing: false,
                held: Vec::new(),
                recent: String::new(),
                recent_base: 0,
                strip: Strip::default(),
                ever_viewed: false,
                base_size: size,
                resume_token: None,
                resume_cmd: None,
                replaced_at: None,
                ladder: 0,
                lost: false,
            }),
            changed: watch::channel(0).0,
            core: Arc::downgrade(core),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, TermState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn bump(&self) {
        self.changed.send_modify(|v| *v += 1);
    }

    pub fn record(&self) -> Record {
        self.lock().rec.clone()
    }

    pub fn api(&self) -> Value {
        self.lock().rec.api()
    }

    pub fn live(&self) -> bool {
        self.lock().rec.live()
    }

    fn core(&self) -> Option<Arc<Core>> {
        self.core.upgrade()
    }

    /// Emits an event about this terminal (call without holding its lock).
    pub fn emit(&self, ty: &str, data: Value) {
        let Some(core) = self.core() else { return };
        let (parent, labels, record) = {
            let st = self.lock();
            (st.rec.parent.clone(), st.rec.labels.clone(), (ty == "labels").then(|| st.rec.api()))
        };
        core.events.emit(
            ty,
            Some(&self.addr),
            crate::events::Subject::Terminal { addr: &self.addr, parent: parent.as_deref(), labels: &labels },
            data,
            record.as_ref(),
        );
    }

    /// Writes to the program (through its holder).
    pub fn write_pty(st: &TermState, num: u32, bytes: &[u8]) -> bool {
        let ok = match &st.holder {
            Some(h) if st.rec.live() && st.rec.pid.is_some() => h.send(hp::INPUT, num, bytes),
            _ => false,
        };
        if crate::trace() {
            crate::log(&format!("trace: input t{num} {} bytes holder={} live={} pid={:?} ok={ok}", bytes.len(), st.holder.is_some(), st.rec.live(), st.rec.pid));
        }
        ok
    }

    // ------------------------------------------------------------ output

    /// Program output from the holder.
    pub fn on_output(self: &Arc<Self>, bytes: &[u8]) {
        let mut events: Vec<(&'static str, Value)> = Vec::new();
        {
            let mut st = self.lock();
            let st = &mut *st;
            let Some(screen) = st.screen.as_mut() else { return };
            let fed = screen.feed(bytes);
            if !fed.answers.is_empty() {
                Term::write_pty(st, self.num, &fed.answers);
            }
            st.last_output = Instant::now();
            let text = st.strip.feed(bytes);
            if !text.is_empty() {
                st.recent.push_str(&text);
                if st.recent.len() > RECENT {
                    let mut cut = st.recent.len() - RECENT;
                    while !st.recent.is_char_boundary(cut) {
                        cut += 1;
                    }
                    st.recent.drain(..cut);
                    st.recent_base += cut as u64;
                }
            }
            if !fed.view.is_empty() {
                let shared = Bytes::from(fed.view);
                let flags = st.flags.unwrap_or(0);
                for v in &st.viewers {
                    v.push_output(shared.clone(), flags, st.screen.as_ref(), &st.rec);
                }
            }
            let now = now_ms();
            for r in &fed.statuses {
                let c = record::apply_status(&mut st.rec, r, now);
                events.push(("status", json!({"status": st.rec.status, "records": st.rec.records, "reported": st.rec.reported})));
                if let Some(word) = c.turn_ended {
                    events.push(("turn", json!({"turn": st.rec.turn, "state": word})));
                }
            }
            if fed.title_changed {
                let title = st.screen.as_ref().map(|s| s.title()).unwrap_or_default();
                if title != st.rec.title {
                    st.rec.title = title.clone();
                    events.push(("title", json!({"title": title})));
                }
            }
            if let Some(s) = &st.screen {
                st.rec.win32_input = s.win32();
            }
            for body in fed.resume {
                if let Some(cmd) = crate::resume::verify(&body, st.resume_token.as_deref(), st.rec.pid) {
                    st.resume_cmd = Some(cmd);
                }
            }
        }
        let persist = !events.is_empty();
        for (ty, d) in events {
            self.emit(ty, d);
        }
        self.bump();
        if persist && let Some(c) = self.core() {
            c.dirty();
        }
    }

    /// The PTY's ECHO/ICANON changed: every viewer hears it.
    pub fn on_termios(&self, flags: u8) {
        let mut st = self.lock();
        st.flags = Some(flags);
        for v in &st.viewers {
            v.push_pty_state(flags, true);
        }
    }

    // ------------------------------------------------------------- input

    /// Human input from a viewer (DATA or a sequenced frame), or automatic input.
    pub fn viewer_input(&self, v: &Arc<Viewer>, bytes: &[u8], automatic: bool, seq: Option<u64>) {
        let mut st = self.lock();
        if !st.rec.live() {
            return;
        }
        if !automatic {
            st.human.last_key = Some(Instant::now());
            track_draft(&mut st.human, bytes);
            self.claim_size(&mut st, v);
        }
        if st.typing {
            st.held.push(bytes.to_vec());
            if let Some(s) = seq {
                v.accept_seq(s);
            }
            return;
        }
        Term::write_pty(&st, self.num, bytes);
        if let Some(s) = seq {
            v.accept_seq(s);
        }
        let flags = st.flags;
        drop(st);
        let _ = flags;
    }

    /// FOCUS from a viewer.
    pub fn focus(&self, v: &Arc<Viewer>, on: bool) {
        let mut st = self.lock();
        v.set_focused(on);
        if v.observe {
            return;
        }
        if on {
            self.claim_size(&mut st, v);
        }
        if st.rec.live() && st.screen.as_ref().is_some_and(|s| s.dec_mode(1004)) {
            let b: &[u8] = if on { b"\x1b[I" } else { b"\x1b[O" };
            if st.typing {
                st.held.push(b.to_vec());
            } else {
                Term::write_pty(&st, self.num, b);
            }
        }
    }

    /// RESIZE from a viewer: its size, and it is active.
    pub fn viewer_resize(&self, v: &Arc<Viewer>, cols: u16, rows: u16) {
        if v.observe || cols == 0 || rows == 0 {
            return;
        }
        let mut st = self.lock();
        v.set_size(cols, rows);
        self.claim_size(&mut st, v);
    }

    /// FACTS from a viewer: used only from the size owner.
    pub fn facts(&self, v: &Arc<Viewer>, d: &Value) {
        let mut st = self.lock();
        v.merge_display(d);
        if self.owner(&st).is_some_and(|o| Arc::ptr_eq(&o, v)) {
            self.apply_display(&mut st, v);
        }
    }

    fn apply_display(&self, st: &mut TermState, v: &Viewer) {
        let d = v.display();
        let rgb = |k: &str| d.get(k).and_then(Value::as_str).and_then(parse_rgb);
        let cell = d.get("cell").and_then(parse_cell);
        let Some(screen) = st.screen.as_mut() else { return };
        screen.set_display(rgb("fg"), rgb("bg"), rgb("cursor"), cell);
        let answers = screen.take_answers();
        if !answers.is_empty() {
            Term::write_pty(st, self.num, &answers);
        }
    }

    // -------------------------------------------------------------- size

    fn owner(&self, st: &TermState) -> Option<Arc<Viewer>> {
        st.viewers.iter().filter(|v| !v.observe && v.active() > 0).max_by_key(|v| v.active()).cloned()
    }

    /// Makes `v` the last active viewer and applies its size.
    pub fn claim_size(&self, st: &mut TermState, v: &Arc<Viewer>) {
        if v.observe {
            return;
        }
        let was_owner = self.owner(st).is_some_and(|o| Arc::ptr_eq(&o, v));
        let core = self.core();
        let next = core.as_ref().map(|c| c.next_activity()).unwrap_or(1);
        v.set_active(next);
        if !was_owner {
            self.apply_display(st, v);
        }
        let (cols, rows) = v.size();
        self.resize_to(st, cols, rows);
    }

    /// Picks the size after viewers changed (W7).
    pub fn settle_size(&self, st: &mut TermState) {
        if let Some(o) = self.owner(st) {
            let (c, r) = o.size();
            self.resize_to(st, c, r);
        } else if !st.viewers.iter().any(|v| !v.observe) && st.ever_viewed {
            // The headless size, after a moment: a viewer that comes straight
            // back (a reattach) spares the program two reflows.
            let Some(core) = self.core() else { return };
            let (c, r) = core.config.headless;
            if tokio::runtime::Handle::try_current().is_err() {
                self.resize_to(st, c, r);
                return;
            }
            let (weak, num) = (Arc::downgrade(&core), self.num);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let Some(core) = weak.upgrade() else { return };
                let Some(t) = core.term(num) else { return };
                let mut st = t.lock();
                if st.rec.live() && !st.viewers.iter().any(|v| !v.observe) {
                    t.resize_to(&mut st, c, r);
                }
            });
        }
    }

    pub fn resize_to(&self, st: &mut TermState, cols: u16, rows: u16) {
        let (cols, rows) = clamp_size(cols, rows);
        if cols == 0 || rows == 0 || (st.rec.cols, st.rec.rows) == (cols, rows) {
            return;
        }
        st.rec.cols = cols;
        st.rec.rows = rows;
        if let Some(s) = st.screen.as_mut() {
            s.resize(cols, rows);
        }
        if st.rec.live()
            && let Some(h) = &st.holder
        {
            h.send(hp::RESIZE, self.num, &serde_json::to_vec(&json!({"cols": cols, "rows": rows})).unwrap());
        }
        // Confirmed observers: RESIZE then an authoritative repaint.
        let extra = st.rec.status_oscs();
        for v in &st.viewers {
            if v.observe && v.resize_notifications {
                let paint = st.screen.as_ref().map(|s| s.paint(0, &extra)).unwrap_or_else(|| vec![0x18]);
                v.push_resize_repaint(cols, rows, paint);
            }
        }
        let core = self.core();
        let (addr, data) = (self.addr.clone(), json!({"cols": cols, "rows": rows}));
        if let Some(c) = core {
            let parent = st.rec.parent.clone();
            c.events.emit(
                "size",
                Some(&addr),
                crate::events::Subject::Terminal { addr: &addr, parent: parent.as_deref(), labels: &st.rec.labels },
                data,
                None,
            );
            c.dirty();
        }
    }

    // ------------------------------------------------------------ viewers

    pub fn add_viewer(&self, st: &mut TermState, v: Arc<Viewer>, resumed: bool) {
        st.ever_viewed |= !v.observe;
        st.viewers.push(v.clone());
        if !v.observe && !resumed {
            self.claim_size(st, &v);
        }
    }

    pub fn remove_viewer(&self, v: &Arc<Viewer>) {
        let detached = {
            let mut st = self.lock();
            let before = st.viewers.len();
            st.viewers.retain(|x| !Arc::ptr_eq(x, v));
            let removed = st.viewers.len() != before;
            if removed && st.rec.live() {
                self.settle_size(&mut st);
            }
            removed
        };
        if detached {
            self.emit("detached", json!({"viewer": v.view(&self.addr, None)}));
        }
    }

    /// Ends every stream with a CLOSE carrying `reason` (after queued output).
    pub fn close_viewers(&self, st: &mut TermState, reason: &Value) {
        let payload = serde_json::to_vec(reason).unwrap();
        for v in std::mem::take(&mut st.viewers) {
            v.close_with(payload.clone());
        }
    }

    // --------------------------------------------------------------- end

    /// The program ended (EXITED from the holder, or the holder was lost).
    pub fn on_exit(self: &Arc<Self>, code: Option<i32>, signal: Option<i32>, lost_reason: Option<&str>) {
        let Some(core) = self.core() else { return };
        let mut events: Vec<(&'static str, Value)> = Vec::new();
        let release;
        {
            let mut st = self.lock();
            if !st.rec.live() || st.rec.pid.is_none() && st.lost {
                return;
            }
            let stopping = core.stopping();
            let reason: String = if let Some(r) = lost_reason {
                r.into()
            } else if st.killing {
                "killed".into()
            } else if stopping {
                "server_stop".into()
            } else if code.is_none() && st.rec.keep {
                "signaled".into()
            } else {
                "exited".into()
            };
            // A kept terminal survives a loss (not an exit with a code, not a kill).
            let loss = st.rec.keep && !st.killing && (lost_reason.is_some() || stopping || code.is_none());
            if let Some(w) = record::end_turn_on_exit(&mut st.rec) {
                events.push(("turn", json!({"turn": st.rec.turn, "state": w})));
            }
            if st.rec.status.is_some() || !st.rec.records.is_empty() {
                st.rec.status = None;
                st.rec.records.clear();
                events.push(("status", json!({"status": null, "records": {}, "reported": st.rec.reported})));
            }
            st.rec.exit_code = code.map(i64::from);
            st.rec.signal = signal.map(i64::from);
            st.rec.reason = Some(reason.clone());
            st.rec.foreground = None;
            release = st.holder.take();
            if let Some(scr) = &st.screen
                && let Some(snap) = scr.snapshot()
            {
                let _ = std::fs::create_dir_all(core.paths.state.join("screens"));
                let _ = crate::store::write_atomic(&core.paths.state.join("screens").join(format!("{}.snap", self.addr)), &snap);
            }
            if loss {
                st.rec.pid = None;
                st.rec.finished_ms = None;
                st.lost = true;
                events.push(("lost", json!({"reason": reason, "exit_code": st.rec.exit_code, "signal": st.rec.signal, "finished_ms": null})));
                let r = json!({"reason": reason, "exit_code": st.rec.exit_code, "signal": st.rec.signal, "finished_ms": null});
                self.close_viewers(&mut st, &r);
            } else {
                st.rec.state = "finished".into();
                st.rec.finished_ms = Some(now_ms());
                events.push(("finished", st.rec.exit_info()));
                let info = st.rec.exit_info();
                self.close_viewers(&mut st, &info);
                // The emulator stays until the record goes (reads use it).
            }
            st.typing = false;
            st.held.clear();
        }
        if let Some(h) = release {
            h.send(hp::RELEASE, self.num, b"");
        }
        for (ty, d) in events {
            self.emit(ty, d);
        }
        self.bump();
        core.dirty();
        core.after_exit(self);
    }

    /// The first paint and stream state for a new viewer (W4, W5).
    pub fn paint(&self, st: &TermState, history: usize) -> Vec<u8> {
        let extra = st.rec.status_oscs();
        match &st.screen {
            Some(s) => s.paint(history, &extra),
            None => vec![0x18],
        }
    }

    /// Bytes for one HISTORY chunk for `v`, or None when its history is done.
    pub fn more_history(&self, v: &Arc<Viewer>) {
        let st = self.lock();
        let Some(screen) = st.screen.as_ref() else {
            v.finish_history();
            return;
        };
        v.next_history_chunk(screen);
    }
}

/// `#rrggbb` from a viewer's display facts. Hostile input: never slices a
/// string by byte index (a multibyte character would panic, and a panic
/// aborts the core).
pub fn parse_rgb(s: &str) -> Option<[u8; 3]> {
    let h = s.strip_prefix('#')?.as_bytes();
    if h.len() != 6 || !h.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let nib = |b: u8| (b as char).to_digit(16).unwrap_or(0) as u8;
    let p = |i: usize| nib(h[i]) << 4 | nib(h[i + 1]);
    Some([p(0), p(2), p(4)])
}

/// Largest grid a viewer or a caller may ask for. Sizes past it are clamped,
/// never refused (clients that ask for more keep working): a 65535x65535
/// grid costs seconds of emulator work under the terminal's lock.
pub const MAX_COLS: u16 = 1024;
pub const MAX_ROWS: u16 = 512;
/// Most scrollback lines one attach may ask to have painted or replayed.
pub const MAX_HISTORY: usize = 100_000;
/// Cell pixel sizes a viewer may report (FACTS / display `cell`).
pub const MAX_CELL_PX: u32 = 1024;

/// A requested grid size, clamped to what the core serves (0 stays 0: callers refuse it).
pub fn clamp_size(cols: u16, rows: u16) -> (u16, u16) {
    (cols.min(MAX_COLS), rows.min(MAX_ROWS))
}

/// The `cell` of a display facts object, `[w, h]` in pixels, when sane.
pub fn parse_cell(v: &Value) -> Option<(u32, u32)> {
    let a = v.as_array()?;
    let w = a.first()?.as_u64()?;
    let h = a.get(1)?.as_u64()?;
    let ok = |n: u64| (1..=u64::from(MAX_CELL_PX)).contains(&n);
    (ok(w) && ok(h)).then_some((w as u32, h as u32))
}

/// Draft tracking (T9): printable +1, BS/DEL -1; CR, ^C, ^U end it.
fn track_draft(h: &mut Human, bytes: &[u8]) {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\r' | 0x03 | 0x15 => h.draft = 0,
            0x08 | 0x7f => h.draft = (h.draft - 1).max(0),
            0x1b => {
                // Escape sequences: CSI-u enter/ctrl+c/ctrl+u end the draft; others don't count.
                let end = bytes[i + 1..].iter().position(|c| c.is_ascii_alphabetic() || *c == b'~').map(|p| i + 1 + p);
                if let Some(e) = end {
                    let seq = &bytes[i..=e];
                    if seq.ends_with(b"13u") || seq.ends_with(b"99;5u") || seq.ends_with(b"117;5u") {
                        h.draft = 0;
                    }
                    i = e;
                }
            }
            0x20..=0x7e => h.draft += 1,
            0x80.. if b & 0xc0 != 0x80 => h.draft += 1,
            _ => {}
        }
        i += 1;
    }
}

/// Strips escape sequences and control bytes from output, across chunks.
#[derive(Default)]
struct Strip {
    state: u8,
}

impl Strip {
    fn feed(&mut self, bytes: &[u8]) -> String {
        let mut out = Vec::with_capacity(bytes.len());
        for &b in bytes {
            match self.state {
                0 => match b {
                    0x1b => self.state = 1,
                    b'\n' | b'\t' => out.push(b),
                    0x20.. if b != 0x7f => out.push(b),
                    _ => {}
                },
                1 => {
                    self.state = match b {
                        b'[' => 2,
                        b']' | b'P' | b'_' | b'^' | b'X' => 3,
                        0x20..=0x2f => 1,
                        _ => 0,
                    }
                }
                2 => {
                    if (0x40..=0x7e).contains(&b) {
                        self.state = 0;
                    }
                }
                3 => {
                    if b == 0x07 {
                        self.state = 0;
                    } else if b == 0x1b {
                        self.state = 4;
                    }
                }
                _ => self.state = if b == b'\\' { 0 } else { 3 },
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

/// Waits for a terminal change, at most `d`.
pub async fn changed(t: &Term, rx: &mut watch::Receiver<u64>, d: Duration) {
    let _ = t;
    let _ = tokio::time::timeout(d, rx.changed()).await;
}

pub fn pty_state_payload(flags: u8, ack: u64) -> Vec<u8> {
    frame::pty_state(flags, ack).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hostile display facts never panic (a panic aborts the core).
    #[test]
    fn display_facts_parse_without_panics() {
        assert_eq!(parse_rgb("#0a0B0c"), Some([10, 11, 12]));
        for bad in ["#ééé", "#aéééb", "#€€", "#12345", "#1234567", "#gg0000", "#+1+1+1", "123456", "#", "", "#\u{1f600}ab"] {
            assert_eq!(parse_rgb(bad), None, "{bad:?}");
        }
        // Every string of up to 7 chars from a mixed alphabet: no panic.
        let alphabet = ['#', 'a', 'F', '0', 'é', '€', '\u{1f600}', '\0', ' '];
        let mut s = String::new();
        fn walk(s: &mut String, alphabet: &[char], depth: usize) {
            let _ = parse_rgb(s);
            if depth == 0 {
                return;
            }
            for c in alphabet {
                s.push(*c);
                walk(s, alphabet, depth - 1);
                s.pop();
            }
        }
        walk(&mut s, &alphabet, 5);
        assert_eq!(parse_cell(&json!([10, 20])), Some((10, 20)));
        for bad in [json!([0, 20]), json!([10, u64::MAX]), json!([4_294_967_297u64, 1]), json!([10]), json!("10x20"), json!(null), json!([-1, 5]), json!([1.5, 2])] {
            assert_eq!(parse_cell(&bad), None, "{bad}");
        }
        assert_eq!(clamp_size(65535, 65535), (MAX_COLS, MAX_ROWS));
        assert_eq!(clamp_size(80, 24), (80, 24));
        assert_eq!(clamp_size(0, 24), (0, 24), "0 stays 0 for callers to refuse");
    }

    #[test]
    fn drafts() {
        let mut h = Human::default();
        track_draft(&mut h, b"abc");
        assert_eq!(h.draft, 3);
        track_draft(&mut h, b"\x7f");
        assert_eq!(h.draft, 2);
        track_draft(&mut h, b"\r");
        assert_eq!(h.draft, 0);
        track_draft(&mut h, b"x\x1b[A");
        assert_eq!(h.draft, 1);
        track_draft(&mut h, b"\x15");
        assert_eq!(h.draft, 0);
    }

    #[test]
    fn strip() {
        let mut s = Strip::default();
        assert_eq!(s.feed(b"a\x1b[31mb\x1b]2;t\x07c\r\n"), "abc\n");
        assert_eq!(s.feed(b"\x1b["), "");
        assert_eq!(s.feed(b"0md"), "d");
    }
}
