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
/// W7a: how long a VIEW change waits before the size follows it, so focus
/// bouncing between windows (or a phone briefly woken) never reflows the program
/// back and forth. Typing and detaching act at once.
pub const VIEW_SETTLE: Duration = Duration::from_millis(200);

/// `title` and `activity` events of one terminal are at most this often (a
/// spinner in a title changes it ten times a second); the last value always
/// follows once the window is over.
pub const EVENT_GAP: Duration = Duration::from_millis(250);

/// Spaces one kind of event: the first goes at once, the next waits out the gap.
#[derive(Default)]
pub struct Gate {
    last: Option<Instant>,
    /// A trailing send is scheduled.
    armed: bool,
}

pub enum Pass {
    Now,
    /// Schedule one send after this long.
    Later(Duration),
    /// One is scheduled already: it sends the newest value.
    Waiting,
}

impl Gate {
    pub fn pass(&mut self, now: Instant) -> Pass {
        if self.armed {
            return Pass::Waiting;
        }
        match self.last {
            Some(l) if now.duration_since(l) < EVENT_GAP => {
                self.armed = true;
                Pass::Later(EVENT_GAP - now.duration_since(l))
            }
            _ => {
                self.last = Some(now);
                Pass::Now
            }
        }
    }

    /// The scheduled send happens now.
    pub fn fire(&mut self, now: Instant) -> bool {
        let was = self.armed;
        self.armed = false;
        if was {
            self.last = Some(now);
        }
        was
    }
}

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
    /// W7a: when the size follows the last VIEW change ([`VIEW_SETTLE`] after
    /// it); Some while a settle is pending. One task per terminal waits for it,
    /// however many VIEW frames arrive.
    pub settle_due: Option<Instant>,
    /// W7a: the size-policy viewer whose display facts answer queries now
    /// (connection, channel), so they are applied once per owner change.
    pub display_owner: Option<(u64, u32)>,
    /// W7a: the viewer the size was given to. While it is on screen (focused
    /// or visible) it keeps the size, whatever the other viewers do: another
    /// screen opening, focusing, resizing or typing into the terminal never
    /// changes the grid the first one lays out ([`Term::owner`]).
    pub size_holder: Option<Weak<Viewer>>,
    /// W7a: since when the holder is hidden (its window covered or minimised,
    /// its app in the background). It keeps the size for the core's
    /// `size_away` after that; past it, another viewer in use takes it.
    pub holder_hidden: Option<Instant>,
    /// The size a terminal had before any viewer.
    pub base_size: (u16, u16),
    /// When the process behind the saved resume record was first seen gone,
    /// and when it was last looked for (`resume::owner_gone`).
    pub resume_gone: Option<Instant>,
    pub resume_looked: Option<Instant>,
    /// Kept terminals: when the replacement started (resets the ladder).
    pub replaced_at: Option<Instant>,
    pub ladder: usize,
    /// Kept terminal lost its program: replacement pending.
    pub lost: bool,
    /// What feeds the record's `activity` and is not kept on disk.
    pub tracker: crate::activity::Tracker,
    pub title_gate: Gate,
    pub activity_gate: Gate,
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
        let tracker = crate::activity::Tracker::resume(&rec.activity);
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
                settle_due: None,
                display_owner: None,
                size_holder: None,
                holder_hidden: None,
                base_size: size,
                resume_gone: None,
                resume_looked: None,
                replaced_at: None,
                ladder: 0,
                lost: false,
                tracker,
                title_gate: Gate::default(),
                activity_gate: Gate::default(),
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
        let signals = self.core().is_none_or(|c| c.config.agent_signals);
        // When a gate held an event back: send the newest after this long.
        let mut later: Option<Duration> = None;
        let mut resumed = false;
        // Shell command marks changed the record (saved, waiters woken by the bump).
        let mut commands = false;
        {
            let mut st = self.lock();
            let st = &mut *st;
            let Some(screen) = st.screen.as_mut() else { return };
            if screen.agent_signals() != signals {
                screen.set_agent_signals(signals);
            }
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
            let mut activity = false;
            for r in &fed.statuses {
                let c = record::apply_status(&mut st.rec, r, now);
                events.push(("status", json!({"status": st.rec.status, "records": st.rec.records, "reported": st.rec.reported})));
                if let Some(word) = c.turn_ended {
                    if signals {
                        // Nobody typed since the last finish: the program started this turn on its own.
                        let rec = &mut st.rec;
                        activity |= crate::activity::on_turn_end(&mut rec.activity, &mut rec.untouched, &mut rec.typed_busy, rec.turn, &word);
                    }
                    events.push(("turn", json!({"turn": st.rec.turn, "state": word})));
                }
                if signals && r.id.is_empty() {
                    let (state, msg) = st.rec.status.as_ref().map(|s| (Some(s.state.as_str()), s.msg.as_str())).unwrap_or((None, ""));
                    activity |= crate::activity::on_status(&mut st.rec.activity, &mut st.tracker, state, msg);
                }
            }
            if fed.title_changed {
                let title = st.screen.as_ref().map(|s| s.title()).unwrap_or_default();
                if title != st.rec.title {
                    st.rec.title = title.clone();
                    match st.title_gate.pass(Instant::now()) {
                        Pass::Now => events.push(("title", json!({"title": title}))),
                        Pass::Later(d) => later = Some(d),
                        Pass::Waiting => {}
                    }
                    if signals {
                        let names = names(&st.rec);
                        let names: Vec<&str> = names.iter().map(String::as_str).collect();
                        activity |= crate::activity::on_title(&mut st.rec.activity, &mut st.tracker, &title, &names);
                    }
                }
            }
            for body in &fed.agent {
                if let Some(rest) = body.strip_prefix(regina_vt::scan::SHELL_MARKS) {
                    match st.rec.commands.on_mark(rest, now) {
                        crate::commands::Change::None => {}
                        crate::commands::Change::Marks => commands = true,
                        crate::commands::Change::Started(c) => {
                            commands = true;
                            events.push(("command", json!({"state": "started", "command": c.api()})));
                        }
                        crate::commands::Change::Finished(c) => {
                            commands = true;
                            events.push(("command", json!({"state": "finished", "command": c.api()})));
                        }
                    }
                }
                if signals {
                    let state = st.rec.status.as_ref().map(|s| s.state.as_str());
                    activity |= crate::activity::on_osc(&mut st.rec.activity, &mut st.tracker, body, state, now);
                }
            }
            if activity {
                match st.activity_gate.pass(Instant::now()) {
                    Pass::Now => events.push(("activity", json!({"activity": st.rec.activity.api()}))),
                    Pass::Later(d) => later = Some(later.map_or(d, |d0| d0.max(d))),
                    Pass::Waiting => {}
                }
            }
            if let Some(s) = &st.screen {
                st.rec.win32_input = s.win32();
            }
            for body in fed.resume {
                let token = st.rec.resume.as_ref().and_then(|r| r.token.as_deref());
                if let Some((argv, cwd, pid)) = crate::resume::verify(&body, token, st.rec.pid) {
                    let saved = st.rec.resume.get_or_insert_default();
                    let before = saved.clone();
                    saved.set_command(argv, cwd, pid);
                    st.resume_gone = None;
                    // Saved with the registry: a reboot must still find it.
                    resumed |= *saved != before;
                }
            }
            // The agent that reported it exited and the terminal goes on (its
            // shell printed a prompt): nothing to resume any more. Looked at
            // on output, at most once a second.
            if let (Some(owner), Some(root)) = (st.rec.resume.as_ref().filter(|r| r.argv.is_some()).and_then(|r| r.pid), st.rec.pid)
                && st.resume_looked.is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
            {
                let now = Instant::now();
                st.resume_looked = Some(now);
                let alive = i32::try_from(owner).is_ok_and(|o| crate::resume::owned_descendant(o, root));
                if crate::resume::owner_gone(&mut st.resume_gone, alive, now) {
                    if let Some(r) = st.rec.resume.as_mut() {
                        r.clear_command();
                    }
                    st.resume_gone = None;
                    resumed = true;
                }
            }
        }
        let persist = !events.is_empty() || later.is_some() || resumed || commands;
        for (ty, d) in events {
            self.emit(ty, d);
        }
        if let Some(d) = later {
            self.flush_later(d);
        }
        self.bump();
        if persist && let Some(c) = self.core() {
            c.dirty();
        }
    }

    /// Sends the newest `title` and `activity` once `d` is over, for gates
    /// that held them back.
    fn flush_later(self: &Arc<Self>, d: Duration) {
        if tokio::runtime::Handle::try_current().is_err() {
            self.flush_gates();
            return;
        }
        let t = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(d).await;
            if let Some(t) = t.upgrade() {
                t.flush_gates();
            }
        });
    }

    fn flush_gates(&self) {
        let mut out = Vec::new();
        {
            let mut st = self.lock();
            let now = Instant::now();
            if st.title_gate.fire(now) {
                out.push(("title", json!({"title": st.rec.title})));
            }
            if st.activity_gate.fire(now) {
                out.push(("activity", json!({"activity": st.rec.activity.api()})));
            }
        }
        for (ty, d) in out {
            self.emit(ty, d);
        }
    }

    /// Emits the activity now, or after the gate's gap (hooks, exits).
    pub fn activity_changed(self: &Arc<Self>) {
        let pass = self.lock().activity_gate.pass(Instant::now());
        match pass {
            Pass::Now => {
                let a = self.lock().rec.activity.api();
                self.emit("activity", json!({"activity": a}));
            }
            Pass::Later(d) => self.flush_later(d),
            Pass::Waiting => {}
        }
        if let Some(c) = self.core() {
            c.dirty();
        }
        self.bump();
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
            if v.size_policy {
                // W7a: typing is use: one on screen is in front now, and the
                // newest, at once (no debounce: a key is never a flap). A
                // hidden viewer (a headless bridge) stays hidden.
                if v.view_state() == frame::VIEW_VISIBLE {
                    v.set_view_state(frame::VIEW_FOCUSED);
                }
                self.engage(&mut st, v);
            } else {
                self.claim_size(&mut st, v);
            }
            // A person typed: the turn this starts (or the one running) is theirs, its finish is told.
            if crate::activity::typed(bytes) {
                st.rec.touch();
            }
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
        // W7a: a size-policy viewer's FOCUS is the program's focus event and
        // scheduling only; where it is used is said by VIEW.
        if on && !v.size_policy {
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
        if !v.size_policy {
            self.claim_size(&mut st, v);
            return;
        }
        // W7a: a viewer's size is only remembered, unless it is the one in
        // use: then the PTY follows it at once (a window drag, the phone's
        // keyboard), as a local terminal would. While a VIEW change settles
        // it waits for the settle, which takes the owner's latest size: a
        // phone woken for a moment that reports its canvas never reflows.
        // The PTY follows only its holder: the owner resizing (a screen used
        // while the holder is hidden past `size_away`) becomes the holder, so
        // the old one coming back on screen does not take its grid away.
        if st.settle_due.is_none() && self.owner(&st).is_some_and(|o| Arc::ptr_eq(&o, v)) {
            self.set_holder(&mut st, v);
            self.resize_to(&mut st, cols, rows);
        }
    }

    /// VIEW from a size-policy viewer (W7a): how it shows the terminal now.
    /// Focused is use (it becomes the newest); the size follows after
    /// [`VIEW_SETTLE`] without a newer VIEW, so focus bouncing between
    /// windows never resizes the program back and forth.
    pub fn view(self: &Arc<Self>, v: &Arc<Viewer>, state: u8) {
        if !v.size_policy {
            return;
        }
        let mut st = self.lock();
        let was = v.view_state();
        v.set_view_state(state);
        if self.is_holder(&st, v) {
            // The screen that has the size went away (hidden): it keeps the
            // size for `size_away`, then another one in use may take it
            // ([`Term::owner`]). Back on screen, it simply keeps it.
            if state == frame::VIEW_HIDDEN {
                if was != frame::VIEW_HIDDEN {
                    st.holder_hidden = Some(Instant::now());
                }
            } else {
                st.holder_hidden = None;
            }
        }
        if state == frame::VIEW_FOCUSED {
            let next = self.core().map(|c| c.next_activity()).unwrap_or(1);
            v.set_active(next);
        }
        if tokio::runtime::Handle::try_current().is_err() {
            st.settle_due = None;
            self.settle_size(&mut st);
            return;
        }
        // A newer VIEW moves the settle later; a task already waiting picks
        // that up, so a viewer flooding VIEW never spawns more than one.
        if st.settle_due.replace(Instant::now() + VIEW_SETTLE).is_some() {
            return;
        }
        drop(st);
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let due = {
                    let Some(t) = weak.upgrade() else { return };
                    let mut st = t.lock();
                    match st.settle_due {
                        None => return,
                        Some(due) if due <= Instant::now() => {
                            st.settle_due = None;
                            if st.rec.live() {
                                t.settle_size(&mut st);
                            }
                            return;
                        }
                        Some(due) => due,
                    }
                };
                tokio::time::sleep(due.saturating_duration_since(Instant::now())).await;
            }
        });
    }

    /// W7a: a size-policy viewer was used (typed, or attached focused): it is
    /// the newest, and the size follows whoever owns it now. While a VIEW
    /// change settles, the settle decides instead: a key on the phone while
    /// the desktop's window blurs and refocuses for a moment (a notification
    /// taking the focus) must not hand the phone a size the desktop, back in
    /// front within the settle, would then never get back.
    fn engage(&self, st: &mut TermState, v: &Arc<Viewer>) {
        let next = self.core().map(|c| c.next_activity()).unwrap_or(1);
        v.set_active(next);
        if st.settle_due.is_none() {
            self.settle_size(st);
        }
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

    /// The viewer the size follows (W7, W7a).
    ///
    /// A size-policy viewer that has the size (the holder) keeps it while it
    /// is attached and on screen (focused or visible), whatever the other
    /// viewers do: another screen attaching, coming to the front, resizing or
    /// typing reaches the program and changes nothing else, so the grid the
    /// first screen lays out never moves under it. Every other viewer draws
    /// that grid fitted to its own canvas. A hidden holder keeps it for the
    /// core's `size_away` (a window covered for a moment, a desktop on
    /// another workspace while the phone is in use); past it, or once the
    /// holder detached, the size goes to the next owner below.
    ///
    /// Without a holder that keeps it: the most recently used viewer in the
    /// highest tier ([`Viewer::size_tier`]): one in use now (a focused
    /// size-policy viewer, or a legacy viewer once active) before one that is
    /// only on screen. Hidden viewers, observers and viewers never used own
    /// nothing. With only legacy viewers this is the last-active rule of W7.
    pub fn owner(&self, st: &TermState) -> Option<Arc<Viewer>> {
        if let Some(h) = self.keeping_holder(st) {
            return Some(h);
        }
        st.viewers
            .iter()
            .map(|v| (v.size_tier(), v))
            .filter(|(tier, _)| *tier > 0)
            .max_by_key(|(tier, v)| (*tier, v.active()))
            .map(|(_, v)| v.clone())
    }

    /// The size-policy holder while it keeps the size: attached, on screen,
    /// or hidden for less than `size_away`.
    fn keeping_holder(&self, st: &TermState) -> Option<Arc<Viewer>> {
        let h = self.holder(st).filter(|h| h.size_policy && !h.observe)?;
        if h.view_state() != frame::VIEW_HIDDEN {
            return Some(h);
        }
        let away = Duration::from_millis(self.core().map(|c| c.config.size_away_ms).unwrap_or(300_000));
        st.holder_hidden.is_some_and(|t| t.elapsed() < away).then_some(h)
    }

    /// The viewer the size was last given to, while it is still attached.
    fn holder(&self, st: &TermState) -> Option<Arc<Viewer>> {
        let h = st.size_holder.as_ref()?.upgrade()?;
        st.viewers.iter().any(|v| Arc::ptr_eq(v, &h)).then_some(h)
    }

    fn is_holder(&self, st: &TermState, v: &Arc<Viewer>) -> bool {
        self.holder(st).is_some_and(|h| Arc::ptr_eq(&h, v))
    }

    /// Records who has the size now.
    fn set_holder(&self, st: &mut TermState, v: &Arc<Viewer>) {
        if self.is_holder(st, v) {
            return;
        }
        st.size_holder = Some(Arc::downgrade(v));
        st.holder_hidden = (v.view_state() == frame::VIEW_HIDDEN).then(Instant::now);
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
            st.display_owner = Some((v.conn_id, v.channel));
            self.apply_display(st, v);
        }
        self.set_holder(st, v);
        let (cols, rows) = v.size();
        self.resize_to(st, cols, rows);
    }

    /// Picks the size after viewers changed (W7).
    pub fn settle_size(&self, st: &mut TermState) {
        if let Some(o) = self.owner(st) {
            let key = Some((o.conn_id, o.channel));
            if o.size_policy && st.display_owner != key {
                // Its colours answer the display queries from now on (T7).
                st.display_owner = key;
                self.apply_display(st, &o);
            }
            self.set_holder(st, &o);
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
            // W7a: every size-policy viewer draws the PTY's grid, the one in
            // use too (it never resizes its own screen ahead of the core).
            v.tell_grid(cols, rows, || st.screen.as_ref().map(|s| s.paint(0, &extra)).unwrap_or_else(|| vec![0x18]));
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
        if v.size_policy {
            // W7a: a screen that has the size keeps it: one more viewer
            // attaching (a phone opening the space) changes nothing for it,
            // and draws the grid as it is. With nobody keeping the size, the
            // first screen that shows the terminal (focused, or visible: a
            // pane next to the focused one) lays it out, at once.
            let free = self.keeping_holder(st).is_none();
            let lays_out = match v.view_state() {
                frame::VIEW_FOCUSED => free || !resumed,
                frame::VIEW_VISIBLE => free,
                _ => false,
            };
            if lays_out {
                self.engage(st, &v);
            }
        } else if !v.observe && !resumed {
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
            let act = {
                let st = &mut *st;
                crate::activity::on_exit(&mut st.rec.activity, &mut st.tracker)
            };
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
            if act {
                // After `finished`, which a status clear comes just before (E2).
                events.push(("activity", json!({"activity": st.rec.activity.api()})));
            }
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

/// Words that only name this terminal (its programs, its folders): a title
/// saying just that tells nothing about what it does.
fn names(rec: &Record) -> Vec<String> {
    let base = |p: &str| p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string();
    let mut v = Vec::new();
    if let Some(a) = rec.argv.first() {
        v.push(base(a));
    }
    if let Some(n) = rec.foreground.as_ref().and_then(|f| f["name"].as_str()) {
        v.push(n.to_string());
    }
    v.push(base(&rec.cwd));
    if let Some(c) = &rec.last_cwd {
        v.push(base(c));
    }
    if let Some(n) = &rec.name {
        v.push(n.clone());
    }
    v.retain(|n| !n.is_empty());
    v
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
