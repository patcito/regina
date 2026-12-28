//! The server's output, applied off the thread that draws typing (docs/instant-typing.md, "Typing comes
//! first").
//!
//! The app's data source answers every source on one thread, the one that also draws typing: a key's
//! answer is the frame with the key in it. Up to 0.1.47 that thread also applied what the connections
//! gathered (parsing it into the terminal, taking the frames a synchronized redraw keeps, putting history
//! in above the scrollback, find's rescans) inside the same answers, all of it at once: a key's frame
//! waited for the output that came with it, and a tick with a lot waiting held every key typed meanwhile.
//! Typing froze, then caught up.
//!
//! Now the drawing thread only queues the stream ([`enqueue`], a move into a queue under a lock of its
//! own) and a thread of its own applies it, in bounded units:
//!
//! - **Units.** At most [`UNIT_BYTES`] of output (or [`UNIT_EVENTS`] events) of one terminal at a time,
//!   consecutive output chunks joined into one write, so a run of redraws costs what its last one does
//!   (the session keeps no frame for a redraw it finishes in the same write).
//! - **Typing first.** The sessions are under one lock. The drawing thread takes it ahead of this one
//!   ([`WAITING`]): a unit never starts while an answer waits, and the lock is let go after every unit.
//!   A key waits at most for the one unit being applied when it came.
//! - **The whole scrollback, only once typing paused.** History put in above the scrollback is rebuilt
//!   without the lock ([`regina_terminal::HistoryJob`]), the output that came meanwhile replayed onto it;
//!   reading the scrollback out for it, and find's rescans, hold the terminal, so they run here once
//!   typing paused for [`regina_terminal::TYPING_PAUSE`] ([`idle_step`]).
//! - **The view is told.** After each unit the screen topic is announced ([`set_announce`]): the view
//!   asks for the frame again, which draws what was applied, with whatever was typed over it.
//!
//! Output queued for a session another one replaced (a new attachment) is dropped: each session has
//! its own number ([`open`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use regina_terminal::StreamEvent;
use regina_terminal::regina_frame::perf;

use super::{Registry, registry_lock};

/// The most output one unit applies under the lock (it may take one chunk more when a single chunk is
/// larger). About 0.3 ms of parsing on a desktop; the redraws in it cost what their last one does.
pub const UNIT_BYTES: usize = 32 << 10;
/// The most stream events one unit applies.
pub const UNIT_EVENTS: usize = 64;

/// Answers of the drawing thread running ([`Answering`]) and callers waiting for the sessions' lock: the
/// sync work lets them go first.
pub(super) static WAITING: AtomicUsize = AtomicUsize::new(0);

/// The longest the sync work lets the drawing thread go first. Past it, the next unit takes its turn at
/// the lock (the drawing thread waits for that one unit): answers coming back to back (a held key's
/// repeat on a slow phone) can delay the server's output, never stop it, so the screen keeps showing what
/// the agent does at least this often.
pub const MAX_DEFER: Duration = Duration::from_millis(50);

/// The sync work was put off for [`MAX_DEFER`] and waits for the lock: the drawing thread lets it go first.
static SYNC_TURN: AtomicBool = AtomicBool::new(false);

/// An answer of the drawing thread is running: no unit of sync work starts until it ends (one that is
/// running when it starts finishes first), so an answer waits for one unit at most, however many times it
/// takes the sessions' lock.
pub struct Answering(());

impl Answering {
    pub fn new() -> Answering {
        WAITING.fetch_add(1, Ordering::SeqCst);
        Answering(())
    }
}

impl Default for Answering {
    fn default() -> Self {
        Answering::new()
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        WAITING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The drawing thread, before it takes the sessions' lock: when the sync work was put off for
/// [`MAX_DEFER`] it goes first (it takes the lock at once, so this is the wait for one unit; bounded in
/// case that thread is gone).
pub(super) fn after_sync_turn() {
    if !SYNC_TURN.load(Ordering::SeqCst) {
        return;
    }
    let since = Instant::now();
    while SYNC_TURN.load(Ordering::SeqCst) && since.elapsed() < MAX_DEFER {
        std::thread::yield_now();
    }
}

/// Whether queued output is applied on a thread of its own (the app); off, it waits for [`step`]
/// (a test that interleaves the two threads' work itself).
static THREAD: AtomicBool = AtomicBool::new(true);
static STARTED: AtomicBool = AtomicBool::new(false);
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

/// One terminal's stream, waiting to be applied.
struct Queue {
    /// The session it is for ([`open`]).
    epoch: u64,
    events: VecDeque<StreamEvent>,
}

#[derive(Default)]
struct Inbox {
    queues: HashMap<String, Queue>,
    /// The terminals in the order they are taken (one unit each, in turn).
    turn: VecDeque<String>,
    /// A unit is being applied.
    busy: bool,
}

fn inbox() -> MutexGuard<'static, Inbox> {
    static I: OnceLock<Mutex<Inbox>> = OnceLock::new();
    I.get_or_init(Mutex::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Rung when output is queued, and when the queue runs dry.
fn bell() -> &'static (Condvar, Condvar) {
    static B: OnceLock<(Condvar, Condvar)> = OnceLock::new();
    B.get_or_init(|| (Condvar::new(), Condvar::new()))
}

type Announce = Arc<dyn Fn() + Send + Sync>;

fn announcer() -> MutexGuard<'static, Option<Announce>> {
    static A: Mutex<Option<Announce>> = Mutex::new(None);
    A.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What tells the view a terminal's screen changed (the screen topic): called after each unit.
pub fn set_announce(f: impl Fn() + Send + Sync + 'static) {
    *announcer() = Some(Arc::new(f));
}

#[derive(Default)]
struct Visible {
    /// False before any screen registers visibility (so isolated unit tests still announce).
    active: bool,
    /// Primary terminal shown by `terminalFrame`.
    primary: Option<String>,
    /// Visible split / floating pane keys shown by `paneLayout` and `paneFrames`.
    panes: HashSet<String>,
}

fn visible_state() -> MutexGuard<'static, Visible> {
    static V: OnceLock<Mutex<Visible>> = OnceLock::new();
    V.get_or_init(Mutex::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Records the primary terminal key shown by `terminalFrame`. Kept separate from
/// [`set_visible_panes`] so typing in a focused split pane never silences sibling panes.
pub fn set_visible_primary(key: Option<String>) {
    let mut v = visible_state();
    v.active = true;
    v.primary = key;
}

/// Records the split / floating pane keys currently visible on screen (empty when unsplit).
pub fn set_visible_panes(keys: impl IntoIterator<Item = String>) {
    let mut v = visible_state();
    v.active = true;
    v.panes = keys.into_iter().collect();
}

#[cfg(test)]
pub fn clear_visible() {
    *visible_state() = Visible::default();
}

fn should_announce(visible: &Visible, key: &str) -> bool {
    if !visible.active {
        return true;
    }
    visible.primary.as_deref() == Some(key) || visible.panes.contains(key)
}

/// Whether `key` is currently visible on screen (primary terminal or an open
/// split/floating pane), or before any screen has registered visible keys.
pub fn is_visible(key: &str) -> bool {
    let v = visible_state();
    should_announce(&v, key)
}

fn announce() {
    let f = announcer().clone();
    if let Some(f) = f {
        f();
    }
}

/// A new session for `key`: what was queued for the one before is dropped. Its number.
pub(super) fn open(key: &str) -> u64 {
    let epoch = NEXT_EPOCH.fetch_add(1, Ordering::Relaxed);
    inbox().queues.insert(key.to_string(), Queue { epoch, events: VecDeque::new() });
    epoch
}

/// `key` has no session any more.
pub(super) fn close(key: &str) {
    inbox().queues.remove(key);
}

/// Queues one event of `key`'s attach stream: applied off the drawing thread, in order. An event for a
/// terminal without a session is dropped, as applying it found nothing to apply it to.
pub fn enqueue(key: &str, event: StreamEvent) {
    {
        let mut i = inbox();
        let Some(q) = i.queues.get_mut(key) else { return };
        q.events.push_back(event);
        if !i.turn.iter().any(|k| k == key) {
            i.turn.push_back(key.to_string());
        }
    }
    bell().0.notify_one();
    if THREAD.load(Ordering::SeqCst) && !STARTED.swap(true, Ordering::SeqCst) {
        let spawned = std::thread::Builder::new().name("regina-sync".into()).spawn(run);
        if spawned.is_err() {
            STARTED.store(false, Ordering::SeqCst);
        }
    }
}

/// Whether output is applied on a thread of its own (on by default). A test turns it off and applies
/// units itself with [`step`]; a thread already started keeps running but takes nothing more.
pub fn set_thread(on: bool) {
    THREAD.store(on, Ordering::SeqCst);
    bell().0.notify_all();
    // Off: the thread running finishes what it was doing and stops, so the test alone applies from here.
    let since = Instant::now();
    while !on && STARTED.load(Ordering::SeqCst) && since.elapsed() < Duration::from_secs(5) {
        bell().0.notify_all();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Stream events queued and not applied yet, every terminal's.
pub fn pending() -> usize {
    inbox().queues.values().map(|q| q.events.len()).sum()
}

/// Waits up to `timeout` for everything queued to be applied. Whether it was.
pub fn wait_idle(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut i = inbox();
    loop {
        if !i.busy && i.queues.values().all(|q| q.events.is_empty()) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        i = bell().1.wait_timeout(i, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The sessions, for the sync work: only once no answer of the drawing thread runs or waits for them, and
/// let go again at once when one came while this one was waiting for the lock; past [`MAX_DEFER`], at its
/// turn whatever the drawing thread does.
fn registry_low() -> MutexGuard<'static, Registry> {
    let since = Instant::now();
    loop {
        let mut spins = 0u32;
        while WAITING.load(Ordering::SeqCst) > 0 {
            if since.elapsed() >= MAX_DEFER {
                SYNC_TURN.store(true, Ordering::SeqCst);
                let r = registry_lock();
                SYNC_TURN.store(false, Ordering::SeqCst);
                return r;
            }
            spins += 1;
            if spins < 64 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_micros(100));
            }
        }
        let r = registry_lock();
        if WAITING.load(Ordering::SeqCst) == 0 {
            return r;
        }
        drop(r);
    }
}

/// What one [`step`] did: the terminal, what it held the sessions' lock for and how long, the bytes and
/// events applied.
#[derive(Clone, Debug, Default)]
pub struct Unit {
    pub key: String,
    /// `apply` (output), `history` (history put in above the scrollback), `find` (a rescan).
    pub span: &'static str,
    /// The longest the sessions' lock was held at once.
    pub held: Duration,
    pub bytes: usize,
    pub events: usize,
    /// The work done holding the lock (a key typed meanwhile waited for it).
    pub locked: regina_terminal::Work,
    /// Bytes of a history rebuild done without the lock.
    pub built: usize,
}

/// When typing will have paused for [`regina_terminal::TYPING_PAUSE`] in every terminal (`None`: nothing
/// was typed).
fn paused_until(r: &Registry) -> Option<std::time::Instant> {
    r.sessions.values().filter_map(|e| e.session.last_input()).max().map(|t| t + regina_terminal::TYPING_PAUSE)
}

fn add(a: &mut regina_terminal::Work, before: regina_terminal::Work, after: regina_terminal::Work) {
    a.frames += after.frames - before.frames;
    a.bytes += after.bytes - before.bytes;
    a.history_read += after.history_read - before.history_read;
    a.history_built += after.history_built - before.history_built;
    a.find_rows += after.find_rows - before.find_rows;
}

/// The next unit of `key`'s queue (the next terminal's in turn): its session's number and the events,
/// consecutive output joined.
fn take_unit(thread: bool) -> Option<(String, u64, Vec<StreamEvent>, usize)> {
    let mut i = inbox();
    // The sync thread takes nothing once it was turned off (a test applies the units itself).
    if thread && !THREAD.load(Ordering::SeqCst) {
        return None;
    }
    while let Some(key) = i.turn.pop_front() {
        let Some(q) = i.queues.get_mut(&key) else { continue };
        let epoch = q.epoch;
        let (mut events, mut bytes): (Vec<StreamEvent>, usize) = (Vec::new(), 0);
        while events.len() < UNIT_EVENTS {
            let size = match q.events.front() {
                None => break,
                Some(StreamEvent::Data(b)) => b.len(),
                Some(StreamEvent::History { vt, .. }) => vt.len(),
                Some(_) => 0,
            };
            if !events.is_empty() && bytes + size > UNIT_BYTES {
                break;
            }
            let ev = q.events.pop_front().expect("an event");
            bytes += size;
            match (events.last_mut(), ev) {
                // Output after output: one write (the terminal and the prediction see it as one chunk, as
                // when the network delivered it so).
                (Some(StreamEvent::Data(prev)), StreamEvent::Data(more)) => prev.extend_from_slice(&more),
                (_, ev) => events.push(ev),
            }
        }
        if !q.events.is_empty() {
            i.turn.push_back(key.clone());
        }
        if events.is_empty() {
            continue;
        }
        i.busy = true;
        return Some((key, epoch, events, bytes));
    }
    None
}

fn done() {
    let mut i = inbox();
    i.busy = false;
    if i.queues.values().all(|q| q.events.is_empty()) {
        bell().1.notify_all();
    }
}

/// Applies one unit of the queued output (the next terminal's in turn) on the calling thread, with
/// whatever history rebuild it makes possible, and announces it. `None` when nothing was queued.
pub fn step() -> Option<Unit> {
    step_from(false)
}

fn step_from(thread: bool) -> Option<Unit> {
    let (key, epoch, events, bytes) = take_unit(thread)?;
    let unit = apply(&key, epoch, events, bytes);
    done();
    if is_visible(&key) {
        announce();
    }
    Some(unit)
}

/// Applies `events` to `key`'s session if it is still the one they were queued for.
fn apply(key: &str, epoch: u64, events: Vec<StreamEvent>, bytes: usize) -> Unit {
    let n = events.len();
    let mut unit = Unit { key: key.to_string(), span: "apply", bytes, events: n, ..Unit::default() };
    let mut copies = Vec::new();
    let job = {
        let mut r = registry_low();
        let (t0, at) = (Instant::now(), super::clock());
        let allowed = r.behaviour.clipboard_write;
        let quiet = paused_until(&r).is_none_or(|p| at >= p);
        let Some(e) = r.sessions.get_mut(key).filter(|e| e.epoch == epoch) else { return unit };
        let before = e.session.work();
        for event in events {
            e.session.ingest(event, at);
        }
        if std::mem::take(&mut e.blur_pending) {
            e.session.focus(false);
            e.pending_copy = None;
            // Not on screen: it never sets the size (W7a) until a canvas shows it.
            e.session.view(regina_terminal::regina_frame::msg::view::HIDDEN);
        }
        // Always drain OSC 52 so writes from unfocused, warm, or hidden sessions never
        // accumulate and fire later. Only the focused visible session may write to the clipboard.
        if let Some(text) = e.session.take_clipboard_write() {
            if e.may_write_clipboard(key, allowed) {
                copies.push(text);
            }
        }
        // Reading the scrollback out holds every terminal: it waits for typing to pause in all of them.
        let job = if quiet { e.session.take_history_job(at) } else { None };
        add(&mut unit.locked, before, e.session.work());
        let now = Instant::now();
        unit.held = now - t0;
        e.session.trace_stall(now, "sync", if job.is_some() { "apply+history read" } else { "apply" }, unit.held);
        job
    };
    if perf::on() {
        perf::mark("data.sync", || format!("{key} {n} events {bytes} bytes {:.2}ms", unit.held.as_secs_f64() * 1000.0));
    }
    for text in copies {
        // A host without a clipboard of the data crate's own gets it with the next answer, for the view's `copyText`.
        if !crate::clipboard::copy(&text) {
            if let Some(e) = registry_low().sessions.get_mut(key).filter(|e| e.epoch == epoch) {
                e.pending_copy = Some(text);
            }
        }
    }
    if let Some(job) = job {
        rebuild(key, epoch, job, &mut unit);
    }
    unit
}

/// Puts history in above `key`'s scrollback: the rebuild without the lock (it reads nothing of the
/// session; what is written to the terminal meanwhile is replayed onto it), then the swap, under it.
fn rebuild(key: &str, epoch: u64, job: regina_terminal::HistoryJob, unit: &mut Unit) {
    unit.built += job.len();
    let built = job.build();
    let mut r = registry_low();
    let t0 = Instant::now();
    if let Some(e) = r.sessions.get_mut(key).filter(|e| e.epoch == epoch) {
        let before = e.session.work();
        e.session.apply_history(built);
        add(&mut unit.locked, before, e.session.work());
        let now = Instant::now();
        e.session.trace_stall(now, "sync", "history apply", now - t0);
        unit.span = "history";
        unit.held = unit.held.max(now - t0);
    }
}

/// The work that reads a terminal's whole scrollback, once it is due ([`TerminalSession::next_sync_deadline`]:
/// typing paused): history waiting to be put in above it, and find's rescans. Run here, never on the
/// drawing thread. What it did, and the next time something may be due.
///
/// [`TerminalSession::next_sync_deadline`]: regina_terminal::TerminalSession::next_sync_deadline
pub fn idle_step(now: Instant) -> (Vec<Unit>, Option<Instant>) {
    let mut units = Vec::new();
    let mut jobs = Vec::new();
    let mut next: Option<Instant> = None;
    {
        let mut r = registry_low();
        // The sessions share the lock this holds: a scan of one terminal waits for typing to pause in all.
        let paused = paused_until(&r);
        let due = |e: &super::Entry| e.session.next_sync_deadline().map(|d| paused.map_or(d, |p| d.max(p)));
        for (key, e) in r.sessions.iter_mut() {
            if e.session.hold_deadline().is_some_and(|d| d <= now) && e.session.tick(now).frame {
                units.push(Unit { key: key.clone(), span: "hold", ..Unit::default() });
            }
            if due(e).is_some_and(|d| d <= now) {
                let t0 = Instant::now();
                let before = e.session.work();
                let job = e.session.take_history_job(now);
                let found = e.session.sync_find(now).frame;
                if job.is_some() || found {
                    let held = t0.elapsed();
                    let span = if job.is_some() { "history read" } else { "find rescan" };
                    e.session.trace_stall(Instant::now(), "sync", span, held);
                    let mut unit = Unit { key: key.clone(), span: if found { "find" } else { "history" }, held, ..Unit::default() };
                    add(&mut unit.locked, before, e.session.work());
                    match job {
                        Some(job) => jobs.push((key.clone(), e.epoch, job, unit)),
                        None => units.push(unit),
                    }
                }
            }
            for d in [due(e), e.session.hold_deadline()].into_iter().flatten() {
                next = Some(next.map_or(d, |n| n.min(d)));
            }
        }
    }
    for (key, epoch, job, mut unit) in jobs {
        rebuild(&key, epoch, job, &mut unit);
        units.push(unit);
        // A rebuild that made more possible (the load's next chunk) is due again at once.
        next = Some(next.map_or(now, |n| n.min(now)));
    }
    if units.iter().any(|u| is_visible(&u.key)) {
        announce();
    }
    (units, next)
}

/// The sync thread: applies units as they are queued, and the work that waits for typing to pause when due.
fn run() {
    let mut due_at: Option<Instant> = Some(Instant::now());
    loop {
        if !THREAD.load(Ordering::SeqCst) {
            STARTED.store(false, Ordering::SeqCst);
            return;
        }
        let did = std::panic::catch_unwind(|| step_from(true)).unwrap_or_else(|_| {
            // A unit that panicked is dropped; the next ones go on.
            done();
            Some(Unit::default())
        });
        if did.is_some() {
            // New output may make something due sooner than planned.
            due_at = Some(due_at.map_or_else(Instant::now, |t| t.min(Instant::now() + Duration::from_millis(50))));
            continue;
        }
        let now = Instant::now();
        // Turned off (a test drives the work itself): the idle work too is the test's from now on.
        if due_at.is_some_and(|t| t <= now) && THREAD.load(Ordering::SeqCst) {
            due_at = std::panic::catch_unwind(|| idle_step(now).1).unwrap_or(None);
        }
        let i = inbox();
        if !i.turn.is_empty() {
            continue;
        }
        let wait = due_at.map_or(Duration::from_secs(1), |t| t.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        drop(bell().0.wait_timeout(i, wait).unwrap_or_else(|e| e.into_inner()));
    }
}

/// What the drawing thread spent on one answer, by task: the longest task is named in the typing trace.
pub struct Spans {
    start: Instant,
    last: Instant,
    worst: (Duration, &'static str),
}

impl Default for Spans {
    fn default() -> Self {
        Spans::new()
    }
}

impl Spans {
    pub fn new() -> Spans {
        let now = Instant::now();
        Spans { start: now, last: now, worst: (Duration::ZERO, "") }
    }

    /// The task `name` ended now (it ran since the previous mark).
    pub fn mark(&mut self, name: &'static str) {
        let now = Instant::now();
        let d = now - self.last;
        if d > self.worst.0 || self.worst.1.is_empty() {
            self.worst = (d, name);
        }
        self.last = now;
    }

    /// The whole answer so far.
    pub fn total(&self) -> Duration {
        self.last.max(Instant::now()) - self.start
    }

    /// The task that took the longest.
    pub fn worst(&self) -> &'static str {
        self.worst.1
    }
}

/// An answer of the drawing thread for `key` handed its frame to the view: the typing trace's `key to
/// presented`, and the answer's time with the task that took the longest in it.
pub fn presented(key: &str, source: &str, spans: &Spans) {
    let now = Instant::now();
    let total = now - spans.start;
    let mut r = super::registry();
    if let Some(e) = r.sessions.get_mut(key) {
        if e.session.tracing() {
            e.session.trace_presented(now);
            e.session.trace_stall(now, "main", &format!("{source}: {}", spans.worst()), total);
        }
    }
}

/// Times an answer of the drawing thread (any source but a terminal's, which [`presented`] times with its
/// tasks): when it is dropped after longer than a frame, every terminal being traced notes it.
pub struct MainStall {
    source: Option<String>,
    started: Instant,
}

impl MainStall {
    pub fn new(source: &str, timed: bool) -> MainStall {
        MainStall { source: timed.then(|| source.to_string()), started: Instant::now() }
    }
}

impl Drop for MainStall {
    fn drop(&mut self) {
        let took = self.started.elapsed();
        let Some(source) = self.source.as_deref() else { return };
        if took <= regina_terminal::trace::ONE_FRAME {
            return;
        }
        let now = Instant::now();
        let mut r = super::registry();
        for e in r.sessions.values_mut() {
            if e.session.tracing() {
                e.session.trace_stall(now, "main", source, took);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regina_terminal::RecordingLink;

    /// These tests switch the sync thread off and on: one at a time.
    static TURN: Mutex<()> = Mutex::new(());

    fn attach(key: &str) {
        super::super::attach(key, 40, 6, Box::new(RecordingLink::new(true))).unwrap();
    }

    fn shown(key: &str) -> String {
        super::super::screen_rows(key).unwrap_or_default().join("\n")
    }

    #[test]
    fn output_queued_for_a_session_that_was_replaced_is_never_applied() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set_thread(false);
        let key = "sync-epoch";
        attach(key);
        enqueue(key, StreamEvent::Data(b"stale output".to_vec()));
        // A new attachment (a reconnect): its own stream starts afresh.
        attach(key);
        enqueue(key, StreamEvent::Data(b"fresh output".to_vec()));
        while step().is_some() {}
        assert_eq!(shown(key), "fresh output");
        // Detached: nothing more is queued for it.
        super::super::detach(key);
        enqueue(key, StreamEvent::Data(b"late".to_vec()));
        assert_eq!(pending(), 0);
        set_thread(true);
    }

    #[test]
    fn background_terminals_do_not_announce_screen_topic() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let vis = "sync-vis";
        let sibling = "sync-sibling";
        let bg = "sync-bg";
        // Before any screen registers visible keys, all terminals announce.
        let mut state = Visible::default();
        assert!(should_announce(&state, bg));

        // Single-pane view: only the primary terminal announces.
        state.active = true;
        state.primary = Some(vis.to_string());
        assert!(!should_announce(&state, bg), "background terminal must not wake TOPIC_SCREEN");
        assert!(should_announce(&state, vis), "visible terminal must wake TOPIC_SCREEN");

        // Split view: updating primary to `vis` (e.g. on a keystroke) must NOT silence
        // unfocused visible sibling split pane `sibling`, while background `bg` stays silent.
        state.panes = [vis.to_string(), sibling.to_string()].into_iter().collect();
        state.primary = Some(vis.to_string());
        assert!(should_announce(&state, vis), "focused split pane must wake TOPIC_SCREEN");
        assert!(should_announce(&state, sibling), "unfocused visible split pane must still wake TOPIC_SCREEN");
        assert!(!should_announce(&state, bg), "hidden background terminal must stay silent in split view");

        // Leaving split view clears split panes and restores single-pane filtering.
        state.panes.clear();
        assert!(should_announce(&state, vis));
        assert!(!should_announce(&state, sibling), "former split sibling must be silent once unsplit");

        // Background terminals still have their queued output applied cleanly by step().
        set_thread(false);
        attach(vis);
        attach(bg);
        set_visible_primary(Some(vis.to_string()));
        set_visible_panes(std::iter::empty());
        enqueue(bg, StreamEvent::Data(b"bg-output".to_vec()));
        enqueue(vis, StreamEvent::Data(b"vis-output".to_vec()));
        while step().is_some() {}
        assert_eq!(shown(bg), "bg-output");
        assert_eq!(shown(vis), "vis-output");

        clear_visible();
        set_thread(true);
        super::super::detach(vis);
        super::super::detach(bg);
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    fn sync_apply_drops_osc52_from_background_and_unfocused_sessions() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clip = super::super::tests::CLIPBOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set_thread(false);
        let vis = "sync-osc52-vis";
        let bg = "sync-osc52-bg";
        attach(vis);
        attach(bg);
        set_visible_primary(Some(vis.to_string()));
        set_visible_panes(std::iter::empty());

        assert!(crate::clipboard::copy("initial"));
        // Background session emits OSC 52 ("from-bg"): must be drained and dropped.
        enqueue(bg, StreamEvent::Data(b"\x1b]52;c;ZnJvbS1iZw==\x07".to_vec()));
        while step().is_some() {}
        assert_eq!(crate::clipboard::paste().as_deref(), Some("initial"));
        assert!(registry_lock().sessions.get(bg).unwrap().pending_copy.is_none());

        // Focused visible session emits OSC 52 ("from-vis"): allowed.
        enqueue(vis, StreamEvent::Data(b"\x1b]52;c;ZnJvbS12aXM=\x07".to_vec()));
        while step().is_some() {}
        assert_eq!(crate::clipboard::paste().as_deref(), Some("from-vis"));

        // Unfocused visible session emits OSC 52 ("from-blurred"): must be drained and dropped.
        assert!(crate::clipboard::copy("keep-blurred"));
        registry_lock().sessions.get_mut(vis).unwrap().session.focus(false);
        enqueue(vis, StreamEvent::Data(b"\x1b]52;c;ZnJvbS1ibHVycmVk\x07".to_vec()));
        while step().is_some() {}
        assert_eq!(crate::clipboard::paste().as_deref(), Some("keep-blurred"));
        assert!(registry_lock().sessions.get(vis).unwrap().pending_copy.is_none());

        clear_visible();
        set_thread(true);
        super::super::detach(vis);
        super::super::detach(bg);
    }

    #[test]
    fn the_sync_work_waits_while_an_answer_of_the_drawing_thread_waits_for_the_sessions() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set_thread(false);
        let key = "sync-priority";
        attach(key);
        enqueue(key, StreamEvent::Data(b"applied after the answer".to_vec()));
        let before = super::super::work(key).unwrap();
        // An answer waits for the lock: a unit does not start meanwhile.
        WAITING.fetch_add(1, Ordering::SeqCst);
        let worker = std::thread::spawn(step);
        std::thread::sleep(MAX_DEFER / 3);
        assert_eq!(super::super::work(key).unwrap(), before, "nothing applied while an answer waits");
        WAITING.fetch_sub(1, Ordering::SeqCst);
        let unit = worker.join().unwrap().expect("a unit");
        assert_eq!((unit.events, unit.span), (1, "apply"));
        assert_eq!(shown(key), "applied after the answer");
        super::super::detach(key);
        set_thread(true);
    }

    #[test]
    fn answers_back_to_back_delay_the_sync_work_and_never_stop_it() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set_thread(false);
        let key = "sync-fair";
        attach(key);
        enqueue(key, StreamEvent::Data(b"applied all the same".to_vec()));
        // The drawing thread never stops answering (a held key's repeat on a slow phone).
        let answering = Answering::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let started = Instant::now();
        std::thread::spawn(move || {
            let unit = step();
            let _ = tx.send((unit, started.elapsed()));
        });
        let (unit, took) = rx.recv_timeout(Duration::from_secs(5)).expect("the unit is applied while answers keep coming");
        assert_eq!(unit.expect("a unit").events, 1);
        assert!(took >= MAX_DEFER, "the answers went first for {took:?}");
        drop(answering);
        assert_eq!(shown(key), "applied all the same");
        super::super::detach(key);
        set_thread(true);
    }

    #[test]
    fn history_of_one_terminal_waits_for_typing_to_pause_in_another() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set_thread(false);
        let (typed, loading) = ("sync-typed", "sync-loading");
        attach(typed);
        attach(loading);
        // A key in one terminal; the other one's history arrives meanwhile.
        let at = Instant::now();
        super::super::key(typed, "KeyA", "a", 0).unwrap();
        enqueue(loading, StreamEvent::Data((0..20).map(|i| format!("own {i}\r\n")).collect::<String>().into_bytes()));
        enqueue(loading, StreamEvent::Ready { lines: 50 });
        let vt = (0..50).map(|i| format!("older {i}")).collect::<Vec<_>>().join("\r\n");
        enqueue(loading, StreamEvent::History { lines: 50, cols: 40, vt: vt.into_bytes() });
        while step().is_some() {}
        let (_, next) = idle_step(Instant::now());
        if at.elapsed() < regina_terminal::TYPING_PAUSE {
            // Reading its scrollback out would hold the lock the typed terminal's keys take.
            assert_eq!(super::super::work(loading).unwrap().history_read, 0, "not read while a key was typed elsewhere");
            assert!(next.is_some_and(|n| n >= at + regina_terminal::TYPING_PAUSE), "due once typing paused: {next:?}");
        }
        // Long past any key (the other tests' terminals are in the same registry, typing too).
        let (units, _) = idle_step(Instant::now() + Duration::from_secs(60));
        assert!(units.iter().any(|u| u.key == loading && u.span == "history"), "read once typing paused: {units:?}");
        assert!(super::super::work(loading).unwrap().history_read > 0);
        super::super::detach(typed);
        super::super::detach(loading);
        set_thread(true);
    }

    #[test]
    fn the_sync_thread_applies_what_is_queued_in_order_joining_output() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set_thread(true);
        let key = "sync-thread";
        attach(key);
        for i in 0..200 {
            enqueue(key, StreamEvent::Data(format!("\r\x1b[2Kline {i}").into_bytes()));
        }
        assert!(wait_idle(Duration::from_secs(10)), "applied");
        assert_eq!(shown(key), "line 199");
        super::super::detach(key);
    }

    #[test]
    fn a_unit_joins_consecutive_output_up_to_its_bound_and_keeps_other_events_in_place() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set_thread(false);
        let key = "sync-unit";
        attach(key);
        let chunk = vec![b'x'; UNIT_BYTES / 4];
        for _ in 0..6 {
            enqueue(key, StreamEvent::Data(chunk.clone()));
        }
        enqueue(key, StreamEvent::pty_state(false, false, 1));
        enqueue(key, StreamEvent::Data(b"after".to_vec()));
        let first = step().expect("a unit");
        assert_eq!((first.events, first.bytes), (1, UNIT_BYTES), "four chunks joined, up to the bound");
        let second = step().expect("a unit");
        assert_eq!((second.events, second.bytes), (3, UNIT_BYTES / 2 + 5), "two chunks joined, the state, then output again");
        assert!(step().is_none());
        super::super::detach(key);
        set_thread(true);
    }
}
