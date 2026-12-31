//! One attached terminal: the VT model fed by the attach stream, the input
//! sent back, echo prediction between the two, scrollback, selection, and
//! the [`Frame`] the canvas draws.
//!
//! It follows the desktop's `Grid`/`TerminalView`
//! wherever the two do the same thing, so a terminal behaves the same on the
//! phone and on the desk: what is sequenced and predicted, when prediction
//! is invalidated, how deferred history is put in, what a viewer answers.

use std::time::{Duration, Instant};

use regina_echo::input::{Overflowed, TerminalInput};
use regina_echo::{Overlay, PredictContext, PredictionMode, Predictor};
use regina_frame::frame::modes;
use regina_frame::msg::{self, Button, KeyAction, MouseAction, Msg, SelectUnit};
use regina_frame::{Attrs, CursorShape, Frame, FrameCell, FrameCursor, Link as FrameLink, Rgb, ScrollInfo, SelectionMarks, Theme};
use regina_vt::ghostty_vt::{self, KeyAction as VtKeyAction, Mouse, MouseAction as VtMouseAction};
use regina_vt::{Cell, CursorShape as VtShape, ScrollTo, Underline, Width};

use crate::field::{Edit, Field};
use crate::history::{self, HistoryLoad};
use crate::keys::{self, Accessory, Sticky};
use crate::link::{Link, LinkDown, StreamEvent};
use crate::search::{self, Match, Query};
use crate::selection::{Point, Selection};
use crate::trace::{Marker, MarkerAction, Trace, TraceOptions};
use crate::urls;

/// The most selected text a frame carries for the Copy button.
pub const MAX_SELECTION_TEXT: usize = 64 << 10;

/// Synchronized output (DEC mode 2026): a program brackets a redraw with it so
/// the half-drawn screen is never shown.
const SYNC_OUTPUT: u16 = 2026;
/// How long an unsynchronized full-screen clear (e.g. Codex CLI sending
/// `ESC [ 1 ; 1 H ESC [ J` or `ESC [ 2 J ESC [ 3 J` right before opening
/// `ESC [ ? 2026 h`) holds the last non-blank frame while waiting for the
/// redraw to begin or draw text, before showing the blank screen anyway.
pub const CLEAR_HOLD: Duration = Duration::from_millis(50);
/// The frame's [`modes`] bits [`TerminalSession::chrome_modes`] answers.
const CHROME_MODES: u32 = modes::CTRL
    | modes::CTRL_LOCKED
    | modes::ALT
    | modes::ALT_LOCKED
    | modes::SHIFT
    | modes::SHIFT_LOCKED
    | modes::ENDED
    | modes::HISTORY_LOADING
    | modes::FITTED;

/// Each session's [`Frame::session`] (0 is none).
static NEXT_SESSION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
/// The longest a program holds the screen before it is drawn anyway (the
/// former desktop app's `MAX_HOLD`).
pub const MAX_HOLD: Duration = Duration::from_millis(1000);
/// The most a soft keyboard's paste may carry, in bytes: what the desktop
/// reads off its clipboard (the data crate's `clipboard.rs`, 1 MiB).
pub const MAX_KEYBOARD_PASTE: usize = 1 << 20;

/// What a session is told by the app's settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Draw keys before their echo arrives (the desktop's `echo_prediction`, on by default).
    pub echo_prediction: bool,
    /// Underline predicted keys until the echo confirms them (`echo_prediction_underline`, off).
    pub echo_prediction_underline: bool,
    /// How aggressively to predict when `echo_prediction` is on (Settings: "Instant typing
    /// prediction", `prediction_mode`): agents' input at once by default.
    pub prediction_mode: PredictionMode,
    /// How long an agent's input line executed in the client that the program does not show
    /// stays drawn before it is corrected to the program's (`prediction_settle_ms`, 2 s; docs/instant-typing.md).
    pub prediction_settle: Duration,
    /// The terminal's colours.
    pub theme: Theme,
    /// Scrollback kept, in bytes of libghostty pages.
    pub scrollback_bytes: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            echo_prediction: true,
            echo_prediction_underline: false,
            prediction_mode: PredictionMode::Agents,
            prediction_settle: regina_echo::AGENT_SETTLE,
            theme: regina_frame::theme::GRAPHITE.clone(),
            scrollback_bytes: regina_vt::DEFAULT_SCROLLBACK_BYTES,
        }
    }
}

/// What changed in a session after an event, for the app to react to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    /// Something drawn changed: answer a new frame.
    pub frame: bool,
    /// The title changed.
    pub title: bool,
    /// The terminal ended or the line was lost (see [`TerminalSession::ended`]).
    pub ended: bool,
}

impl Changed {
    fn drawn() -> Changed {
        Changed { frame: true, ..Default::default() }
    }

    fn or(mut self, other: Changed) -> Changed {
        self.frame |= other.frame;
        self.title |= other.title;
        self.ended |= other.ended;
        self
    }
}

/// How long new output waits before the matches are searched again: a scan
/// reads the whole scrollback, so a busy program is not scanned per chunk.
const FIND_REFRESH: Duration = Duration::from_millis(400);

/// How long typing must have paused before work that reads the whole scrollback runs off the drawing
/// thread ([`TerminalSession::set_background`]): it holds the terminal while it reads, so it never runs
/// between two keys of a burst.
pub const TYPING_PAUSE: Duration = Duration::from_millis(400);

/// Background of a match, and of the one the bar is on.
const FIND_MATCH_BG: Rgb = Rgb::new(0xf2, 0xcc, 0x60);
const FIND_CURRENT_BG: Rgb = Rgb::new(0xff, 0x96, 0x32);
const FIND_FG: Rgb = Rgb::new(0x14, 0x14, 0x14);

/// A terminal's find state: the query stays with the terminal when the bar closes.
struct Find {
    open: bool,
    query: Query,
    matches: Vec<Match>,
    current: Option<usize>,
    error: String,
    /// Output arrived since the last scan.
    dirty: bool,
    scanned: Option<Instant>,
}

impl Default for Find {
    fn default() -> Self {
        Find {
            open: false,
            query: Query { text: String::new(), case_sensitive: false, regex: false },
            matches: Vec::new(),
            current: None,
            error: String::new(),
            dirty: false,
            scanned: None,
        }
    }
}

/// What the find bar shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindState {
    /// The bar is open (its matches are drawn).
    pub open: bool,
    /// The query text.
    pub text: String,
    /// Case sensitive.
    pub case_sensitive: bool,
    /// The query is a regular expression.
    pub regex: bool,
    /// Matches found.
    pub total: usize,
    /// The one the bar is on, from 1; 0 when none.
    pub index: usize,
    /// Why the query cannot be searched ("" when it can).
    pub error: String,
}

/// One attached terminal.
pub struct TerminalSession<L: Link> {
    term: regina_vt::Terminal,
    link: L,
    settings: Settings,
    predictor: Predictor,
    input: TerminalInput,
    /// The attach channel is open (false after a loss, until resumed).
    attached: bool,
    /// Why the terminal ended (its program exited, it was closed).
    ended: Option<String>,
    /// A notice for the view (input dropped while offline).
    notice: Option<String>,
    history: Option<HistoryLoad>,
    selection: Option<Selection>,
    sticky: Sticky,
    field: Field,
    /// Hardware modifier keys held now.
    held: u16,
    focused: bool,
    cell_px: (u32, u32),
    generation: u64,
    title: String,
    /// Since when the program holds the screen (synchronized output), as the
    /// desktop's render hold: nothing is predicted and the frame stays the
    /// one from before the hold until it ends or [`MAX_HOLD`] passes.
    held_since: Option<Instant>,
    /// Since when an unsynchronized full-screen clear left the viewport blank:
    /// holds the last non-blank frame for up to [`CLEAR_HOLD`] so a TUI that
    /// clears just before opening mode 2026 or redrawing never flashes blank.
    clear_hold_since: Option<Instant>,
    /// The frame from just before the hold began.
    held_frame: Option<Frame>,
    /// Find in the terminal (the screen and the scrollback).
    find: Find,
    /// The link under the last secondary click (`""` when it was not on one).
    context_link: String,
    /// File paths on the screen the core was asked about, and the ones it confirmed (links).
    paths: crate::paths::PathLinks,
    /// What a program last asked to put on the clipboard (OSC 52), until the app takes it.
    clipboard_write: Option<String>,
    /// The typing trace being written (docs/typing-trace.md).
    trace: Option<Trace>,
    /// Armed: the marker phrase starts a trace in this folder, keeping text or not.
    trace_armed: Option<(std::path::PathBuf, bool, Marker)>,
    /// The last trace's report, once it stopped.
    trace_report: Option<std::path::PathBuf>,
    /// The last trace stopped at its size or time limit: `"typing_trace": "on"` does not start
    /// another one until it is turned off and on again.
    trace_spent: bool,
    /// The core sizes the grid (COMPAT W7a: it said so with a RESIZE): the
    /// screen follows the core's RESIZE only, and the canvas's size is only
    /// told to the core, which applies it when this is the viewer in use.
    managed: bool,
    /// The size in cells the canvas last reported (what this viewer would show).
    own: Option<(u16, u16)>,
    /// How the canvas shows the terminal (`msg::view`), as last said.
    view: Option<u8>,
    /// The view state the core last heard (VIEW, or the attach that carried it), and whether the
    /// canvas was focused (a tap, the app to the front) while no attachment could tell it.
    view_told: Option<u8>,
    focus_unsaid: bool,
    /// This session's [`Frame::session`].
    id: u32,
    /// [`Frame::row_base`]: moved when rows are dropped off the top of a full
    /// scrollback or history is put in above, so a row id names the same text.
    row_base: i64,
    /// The row id of the first row the canvas showed when it made the
    /// selection message being applied ([`regina_frame::msg::with_origin`]).
    origin_top: Option<i64>,
    /// [`Frame::sel_ack`]: the number of the last canvas message applied.
    sel_ack: u32,
    /// The app applies the server's output off the thread that draws typing
    /// ([`Self::set_background`]): the work that reads the whole scrollback (history put in above
    /// it, find's rescans) is handed out as jobs instead of done inside `ingest` and `tick`.
    background: bool,
    /// A history rebuild handed out ([`Self::take_history_job`]) and not applied yet.
    history_job: Option<HistoryInFlight>,
    /// Bumped whenever the terminal is replaced or resized: a rebuild made from an older one is not applied.
    term_epoch: u64,
    /// When input was last sent: find's background rescans wait for a pause in typing.
    last_input: Option<Instant>,
    /// What this session has done so far, counted ([`Self::work`]).
    work: Work,
}

/// The work a session did, counted: what applying the server's output and drawing costs, in units a
/// test can weigh without a clock (docs/instant-typing.md, "Typing comes first").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// Frames made from the whole grid: drawn, or kept for a synchronized redraw.
    pub frames: u64,
    /// Output bytes written to the terminal.
    pub bytes: u64,
    /// Bytes of scrollback and screen read out to put history in above them.
    pub history_read: u64,
    /// Bytes written into a terminal rebuilt with history in place (here, not as a job handed out).
    pub history_built: u64,
    /// Rows a find rescan read.
    pub find_rows: u64,
}

/// A history rebuild that runs while the session goes on taking output ([`TerminalSession::take_history_job`]).
struct HistoryInFlight {
    /// What was taken from the load, given back if the rebuild cannot be applied.
    older: Vec<u8>,
    /// The output written to the terminal since: replayed onto the rebuilt one.
    replay: Vec<u8>,
    term_epoch: u64,
}

/// The heavy half of putting history in above the scrollback (a new terminal written with all of it), handed
/// out by [`TerminalSession::take_history_job`] so it runs without the session: on another thread, without
/// the lock the app keeps its sessions under. [`HistoryJob::build`] then [`TerminalSession::apply_history`].
pub struct HistoryJob {
    out: Vec<u8>,
    cols: u16,
    rows: u16,
    scrollback_bytes: usize,
}

impl HistoryJob {
    /// The rebuilt terminal: the older rows, the scrollback and the screen as they were when the job was taken.
    pub fn build(self) -> BuiltHistory {
        BuiltHistory(history::history_build(&self.out, self.cols, self.rows, self.scrollback_bytes))
    }

    /// How many bytes the rebuild writes (its cost).
    pub fn len(&self) -> usize {
        self.out.len()
    }

    pub fn is_empty(&self) -> bool {
        self.out.is_empty()
    }
}

/// A [`HistoryJob`]'s result.
pub struct BuiltHistory(regina_vt::ghostty_vt::Terminal);

impl<L: Link> TerminalSession<L> {
    /// A terminal of `cols` x `rows` on `link`, before anything arrived.
    pub fn new(cols: u16, rows: u16, link: L, settings: Settings) -> Result<Self, regina_vt::Error> {
        let term = Self::fresh_term(cols, rows, &settings)?;
        let mut s = TerminalSession {
            term,
            link,
            settings,
            predictor: Predictor::new(),
            input: TerminalInput::default(),
            attached: true,
            ended: None,
            notice: None,
            history: None,
            selection: None,
            sticky: Sticky::default(),
            field: Field::new(),
            held: 0,
            focused: true,
            cell_px: (10, 20),
            generation: 1,
            title: String::new(),
            held_since: None,
            clear_hold_since: None,
            held_frame: None,
            find: Find::default(),
            context_link: String::new(),
            paths: Default::default(),
            clipboard_write: None,
            trace: None,
            trace_armed: None,
            trace_report: None,
            trace_spent: false,
            managed: false,
            own: Some((cols, rows)),
            view: None,
            view_told: None,
            focus_unsaid: false,
            id: NEXT_SESSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed).max(1),
            row_base: 0,
            origin_top: None,
            sel_ack: 0,
            background: false,
            history_job: None,
            term_epoch: 0,
            last_input: None,
            work: Work::default(),
        };
        s.start_attachment();
        Ok(s)
    }

    fn fresh_term(cols: u16, rows: u16, settings: &Settings) -> Result<regina_vt::Terminal, regina_vt::Error> {
        let mut term = regina_vt::Terminal::with_scrollback(cols, rows, settings.scrollback_bytes)?;
        term.vt_mut().viewer_mode();
        apply_theme(term.vt_mut(), &settings.theme, None);
        Ok(term)
    }

    /// A new attachment (the first, or after a loss): numbering restarts and
    /// prediction is enabled when the core supports it (desktop: `attach`).
    fn start_attachment(&mut self) {
        self.input.new_attachment();
        self.link.new_attachment();
        let predict = self.settings.echo_prediction && self.link.supports_echo();
        self.predictor.set_mode(self.mode());
        self.predictor.set_settle(self.settings.prediction_settle);
        self.predictor.attach(predict);
        if !self.link.supports_complete() {
            // Older cores (regina 0.1.19, Regina before terminal.complete) are never asked.
            self.predictor.listing_unsupported();
        }
        // The size this viewer would show (the core's grid may be another
        // viewer's, W7a), and how it shows the terminal.
        let (cols, rows) = self.own.unwrap_or_else(|| self.term.size());
        self.link.resize(cols, rows);
        self.link.facts(&self.facts());
        // A reattach after a loss carries the view state the link kept (`view` in the attach,
        // `resumed`), which is not a focus (COMPAT W7a): VIEW again only for what the core has
        // not heard, a state that changed meanwhile or a focus while the line was down (a tap, the
        // app back in front). Said again unchanged, `focused` would be a focus, and a reconnect
        // would take the size from the screen focused last.
        if let Some(v) = self.view
            && (self.view_told != Some(v) || self.focus_unsaid)
        {
            self.link.view(v);
            self.view_told = Some(v);
        }
        self.focus_unsaid = false;
    }

    fn facts(&self) -> serde_json::Value {
        let t = &self.settings.theme;
        serde_json::json!({"fg": t.fg.hex(), "bg": t.bg.hex(), "cursor": t.cursor.hex(), "cell": [self.cell_px.0, self.cell_px.1]})
    }

    fn bump(&mut self) -> Changed {
        self.generation += 1;
        Changed::drawn()
    }

    /// The connection, for the app's own calls on it.
    pub fn link(&self) -> &L {
        &self.link
    }

    /// The same, mutably.
    pub fn link_mut(&mut self) -> &mut L {
        &mut self.link
    }

    /// The terminal model.
    pub fn terminal(&self) -> &regina_vt::Terminal {
        &self.term
    }

    /// The echo predictor.
    pub fn predictor(&self) -> &Predictor {
        &self.predictor
    }

    /// Bumps whenever the frame would differ.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The title the program set.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Why the terminal ended, when it did.
    pub fn ended(&self) -> Option<&str> {
        self.ended.as_deref()
    }

    /// The connection is lost and not yet resumed.
    pub fn offline(&self) -> bool {
        !self.attached && self.ended.is_none()
    }

    /// A notice for the view, taken once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// The settings now.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// New settings: theme and prediction apply at once.
    pub fn set_settings(&mut self, settings: Settings) -> Changed {
        let theme_changed = settings.theme != self.settings.theme;
        let predict_changed =
            settings.echo_prediction != self.settings.echo_prediction || settings.prediction_mode != self.settings.prediction_mode;
        self.settings = settings;
        self.predictor.set_settle(self.settings.prediction_settle);
        if theme_changed {
            apply_theme(self.term.vt_mut(), &self.settings.theme, Some(self.cell_px));
            let _ = self.term.vt_mut().take_responses();
            self.link.facts(&self.facts());
        }
        if predict_changed {
            self.predictor.set_mode(self.mode());
            self.predictor.attach(self.settings.echo_prediction && self.link.supports_echo());
        }
        self.bump()
    }

    /// The frames drawn since the last call reached the view (the answer that carried them ended): the
    /// typing trace's `key to presented` ([`Trace::presented`]).
    pub fn trace_presented(&mut self, now: Instant) {
        if let Some(t) = self.trace.as_mut() {
            t.presented(now);
        }
    }

    /// A stretch of work on the thread that draws typing (`"main"`) or the server's sync work holding this
    /// terminal (`"sync"`), for the typing trace ([`Trace::stall`]).
    pub fn trace_stall(&mut self, now: Instant, thread: &str, span: &str, took: Duration) {
        if let Some(t) = self.trace.as_mut() {
            t.stall(now, thread, span, took);
        }
    }

    /// What this session has done so far (frames made, output written, history and find work), counted.
    pub fn work(&self) -> Work {
        self.work
    }

    /// The prediction mode in effect (`Off` when `echo_prediction` is off).
    fn mode(&self) -> PredictionMode {
        if self.settings.echo_prediction { self.settings.prediction_mode } else { PredictionMode::Off }
    }

    /// The app knows this terminal runs an agent (the core's report of its program, or the person's
    /// per-terminal choice): its input is drawn at once in the `agents` mode. Programs that report
    /// an agent status (OSC 7501) or name an agent in their title are found without it.
    pub fn set_agent(&mut self, agent: bool) {
        self.predictor.set_agent(agent);
    }

    /// Starts a typing trace of this terminal in `dir` (the app's data folder's `traces`). Replaces
    /// one running. Returns the log's path.
    pub fn start_trace(&mut self, dir: &std::path::Path, opts: TraceOptions, now: Instant) -> std::io::Result<std::path::PathBuf> {
        self.stop_trace(now, "replaced");
        let (cols, rows) = self.term.size();
        let mut t = Trace::start(dir, opts, cols, rows, now)?;
        t.note(now, "mode", serde_json::json!({"prediction": self.predictor.mode().as_str(), "agent": self.predictor.is_agent(), "title": self.title.clone()}));
        let path = t.path().to_path_buf();
        self.trace = Some(t);
        Ok(path)
    }

    /// Stops the typing trace; returns its report's path.
    pub fn stop_trace(&mut self, now: Instant, why: &str) -> Option<std::path::PathBuf> {
        let trace = self.trace.take()?;
        self.trace_spent = why == "limit";
        let report = trace.stop(now, why).ok()?;
        self.trace_report = Some(report.clone());
        Some(report)
    }

    /// Arms the marker phrase: `typing from agent <name>` then Enter starts a trace labelled
    /// `<name>` in `dir`, `typing from agent stop` then Enter stops it. `None` disarms.
    pub fn arm_trace(&mut self, dir: Option<(std::path::PathBuf, bool)>) {
        self.trace_armed = dir.map(|(d, text)| (d, text, Marker::default()));
    }

    /// The last trace stopped at its limit (a setting that keeps a trace on does not restart it).
    pub fn trace_spent(&self) -> bool {
        self.trace_spent
    }

    /// Tracing turned off: stops a trace, and a later "on" starts a new one.
    pub fn trace_off(&mut self, now: Instant) {
        self.arm_trace(None);
        self.stop_trace(now, "turned off");
        self.trace_spent = false;
    }

    /// A trace is being written (for a view to mark the tab; none does yet).
    pub fn tracing(&self) -> bool {
        self.trace.is_some()
    }

    /// The running trace's log, else the last report.
    pub fn trace_path(&self) -> Option<std::path::PathBuf> {
        self.trace.as_ref().map(|t| t.path().to_path_buf()).or_else(|| self.trace_report.clone())
    }

    /// What is typed now may be a secret: the predictor says so (no echo, a secret prompt, a
    /// mask, the program's opt-out), or the cursor's row or the two above read like a secret prompt.
    fn secret_here(&self) -> bool {
        if self.predictor.secret_here() {
            return true;
        }
        let vt = self.term.vt();
        let (col, row) = vt.cursor_xy();
        let (cols, _) = vt.size();
        let text = |r: u16, to: u16| (0..to).map(|c| self.term.prediction_char(c, r).unwrap_or(' ')).collect::<String>();
        regina_echo::looks_secret(&text(row, col))
            || (1..=2).filter_map(|d| row.checked_sub(d)).any(|r| regina_echo::looks_secret(&text(r, cols)))
            || row.checked_sub(1).is_some_and(|r| regina_echo::names_secret(&text(r, cols)))
    }

    /// The marker phrase, while armed (never read at a secret).
    fn watch_marker(&mut self, bytes: &[u8], secret: bool, now: Instant) {
        let Some((dir, text, marker)) = self.trace_armed.as_mut() else { return };
        if secret {
            *marker = Marker::default();
            return;
        }
        match marker.key(bytes) {
            Some(MarkerAction::Start(label)) => {
                let (dir, text) = (dir.clone(), *text);
                if let Ok(path) = self.start_trace(&dir, TraceOptions { label, text }, now)
                    && let Some(t) = self.trace.as_mut()
                {
                    t.note(now, "marker", serde_json::json!({"note": "started by the marker phrase, which the program also received"}));
                    let _ = path;
                }
            }
            Some(MarkerAction::Stop) => {
                self.stop_trace(now, "marker");
            }
            None => {}
        }
    }

    /// Records predicted keys taken off the screen since `drops` (the predictor's count before).
    fn trace_drops(&mut self, drops: u64, now: Instant) {
        if self.predictor.drop_count() != drops
            && let Some(t) = self.trace.as_mut()
        {
            t.dropped(now, self.predictor.last_drop());
        }
    }

    /// The caret a program draws while it hides the cursor: the inverse cell under the cursor, or
    /// the only inverse cell on the screen (an Ink program parks its hidden cursor below its
    /// output). Only looked for where instant typing may use it.
    fn drawn_caret(&self) -> Option<(u16, u16)> {
        let vt = self.term.vt();
        if vt.cursor_visible() || !(self.predictor.is_agent() || self.settings.prediction_mode == PredictionMode::Everywhere) {
            return None;
        }
        let (cx, cy) = vt.cursor_xy();
        let inverse = |c: u16, r: u16| self.term.prediction_style(c, r).is_some_and(|(_, inv)| inv);
        if inverse(cx, cy) {
            return Some((cx, cy));
        }
        let (cols, rows) = vt.size();
        let mut found = None;
        for r in 0..rows {
            for c in 0..cols {
                if inverse(c, r) {
                    if found.is_some() {
                        return None;
                    }
                    found = Some((c, r));
                }
            }
        }
        found
    }

    /// The text right of the caret is all faint (a placeholder).
    fn tail_faint(&self, (col, row): (u16, u16)) -> bool {
        let (cols, _) = self.term.vt().size();
        let mut any = false;
        for c in col..cols {
            if self.term.prediction_char(c, row) == Some(' ') {
                continue;
            }
            any = true;
            if !self.term.prediction_style(c, row).is_some_and(|(faint, _)| faint) {
                return false;
            }
        }
        any
    }

    fn predict_context(&self) -> PredictContext {
        let vt = self.term.vt();
        let sb = vt.scrollbar();
        let (cols, rows) = vt.size();
        let caret = self.drawn_caret();
        PredictContext {
            alt_screen: vt.alt_screen(),
            mouse_tracking: vt.mouse_tracking(),
            kitty_keyboard_flags: vt.kitty_flags(),
            scrolled: sb.from_bottom() > 0,
            marked: self.field.composing(),
            // As the desktop: a program in the middle of a synchronized redraw has
            // its cursor anywhere, so nothing is predicted until it is done.
            cursor_visible: vt.cursor_visible() && !self.is_held(),
            at_ground: vt.at_ground(),
            held: self.is_held(),
            cursor: vt.cursor_xy(),
            cols,
            rows,
            caret,
            tail_faint: self.predictor.mode() != PredictionMode::Conservative && self.tail_faint(caret.unwrap_or(vt.cursor_xy())),
        }
    }

    /// One frame of the attach stream.
    pub fn ingest(&mut self, event: StreamEvent, now: Instant) -> Changed {
        let mut changed = Changed::default();
        match event {
            StreamEvent::PtyState { flags, ack_seq } => {
                let showing = self.predictor.is_showing();
                self.predictor.on_pty_state(flags, ack_seq, now);
                if let Some(t) = self.trace.as_mut() {
                    t.ack(now, ack_seq, flags & regina_echo::FLAG_ECHO != 0, flags & regina_echo::FLAG_ICANON != 0);
                }
                if showing != self.predictor.is_showing() {
                    changed = self.bump();
                }
            }
            StreamEvent::Data(bytes) => {
                let (drops, agent) = (self.predictor.drop_count(), self.predictor.is_agent());
                self.write_output(&bytes, now);
                self.find.dirty = true;
                if self.predictor.is_enabled() {
                    let ctx = self.predict_context();
                    let TerminalSession { predictor, term, .. } = self;
                    predictor.on_output(&bytes, &ctx, now, |col, row| term.prediction_char(col, row));
                }
                if self.trace.is_some() {
                    let (showing, secret) = (self.predictor.is_showing(), self.secret_here());
                    let became_agent = !agent && self.predictor.is_agent();
                    let title = self.title.clone();
                    if let Some(t) = self.trace.as_mut() {
                        t.output(now, &bytes, showing, secret);
                        if became_agent {
                            t.note(now, "agent", serde_json::json!({"title": title}));
                        }
                    }
                    self.trace_drops(drops, now);
                }
                self.link.credit(bytes.len());
                // What the core leaves to viewers to answer.
                let replies = self.term.vt_mut().take_responses();
                if !replies.is_empty() {
                    // A reply types nothing: an agent's line drawn at once stays (agents query the
                    // terminal while they redraw, and the drawn keys must never wait for that).
                    self.predictor.on_automatic_reply();
                    self.link.send_automatic(&replies);
                }
                // A program's clipboard write (OSC 52): kept for the app, which decides whether it may.
                let [standard, primary] = self.term.vt_mut().take_clipboard();
                if let Some(text) = standard.or(primary) {
                    self.clipboard_write = Some(text);
                }
                if self.term.vt_mut().take_title_changed() {
                    self.title = self.term.vt().title();
                    self.predictor.set_title(&self.title);
                    changed.title = true;
                }
                changed = changed.or(self.bump());
            }
            StreamEvent::Ready { lines } => self.history = Some(HistoryLoad::new(lines)),
            StreamEvent::History { lines, cols, vt } => {
                self.link.credit(vt.len());
                self.history.get_or_insert_with(HistoryLoad::default).add(lines, cols, vt);
            }
            StreamEvent::HistoryEnd { .. } => self.history.get_or_insert_with(HistoryLoad::default).done = true,
            StreamEvent::Resized { cols, rows } => {
                // The core's grid (another viewer sized it, or the core applied
                // this one's size): follow, without telling the core. From now
                // on the core sizes this screen (W7a).
                if !std::mem::replace(&mut self.managed, true)
                    && self.attached
                    && let Some(own) = self.own.filter(|&o| o != (cols, rows))
                {
                    // The first grid of this attachment: a canvas size said while the attach was on
                    // its way never reached the core (the attach carried an older one). Said again
                    // now, once, so the core has this viewer's size for when it is the one in use.
                    self.link.resize(own.0, own.1);
                }
                let cell = self.cell_px;
                if (cols.max(1), rows.max(1)) != self.term.size() {
                    self.retire_row_ids();
                    self.term.vt_mut().resize_cells(cols.max(1), rows.max(1), cell);
                    self.term_epoch += 1;
                    self.predictor.invalidate();
                    self.selection = None;
                    self.end_hold();
                    changed = self.bump();
                }
                // The same grid again (the core applying this viewer's size, or saying it once
                // more): nothing moved, and what is typed stays drawn.
            }
            StreamEvent::Closed(reason) => {
                self.attached = false;
                self.end_hold();
                self.predictor.line_lost();
                self.ended = Some(if reason.is_empty() { "ended".into() } else { reason });
                changed = self.bump();
                changed.ended = true;
            }
            StreamEvent::Lost => {
                self.attached = false;
                self.end_hold();
                self.predictor.line_lost();
                changed = self.bump();
                changed.ended = true;
            }
            StreamEvent::Resumed => {
                // The core repaints the whole screen (and history) on attach.
                let (cols, rows) = self.term.size();
                self.retire_row_ids();
                if let Ok(mut term) = Self::fresh_term(cols, rows, &self.settings) {
                    apply_theme(term.vt_mut(), &self.settings.theme, Some(self.cell_px));
                    let _ = term.vt_mut().take_responses();
                    self.term = term;
                }
                self.term_epoch += 1;
                self.history_job = None;
                self.end_hold();
                self.attached = true;
                self.ended = None;
                self.history = None;
                self.selection = None;
                // A new attachment: the core says again (RESIZE first) if it sizes the screen.
                self.managed = false;
                self.start_attachment();
                match self.input.take_buffer() {
                    Ok(buffered) if !buffered.is_empty() => {
                        self.send(&buffered, false, now);
                    }
                    Ok(_) => {}
                    Err(Overflowed) => self.notice = Some("Input typed while offline was too long and was not sent.".into()),
                }
                changed = self.bump();
            }
        }
        changed.or(self.put_in_history())
    }

    /// Writes output to the terminal, counting the rows it drops off the top
    /// of a full scrollback: every row moves up by that many, so the selection
    /// and [`Self::row_base`] move with them, and a selection whose own rows
    /// were dropped ends (it never moves onto other text). libghostty counts
    /// them: a tracked row at the newest scrollback row, which it moves along
    /// and forgets once dropped. Every write goes through here, so a frame
    /// kept for a synchronized redraw part way through a chunk has the row
    /// base of the rows it shows.
    fn write_counted(&mut self, bytes: &[u8]) {
        let sb = self.term.scrollbar();
        let rows = self.term.size().1 as u64;
        let history = if self.term.vt().alt_screen() { 0 } else { sb.total.saturating_sub(rows) };
        let newest = history.checked_sub(1).and_then(|y| u32::try_from(y).ok());
        let anchor = newest.and_then(|y| self.term.vt().anchor(y));
        let has = |seq: &[u8]| bytes.windows(seq.len()).any(|w| w == seq);
        // A reset or an erased scrollback (`clear`) takes the text away, as an erased screen takes the
        // screen's: the selection ends there, as a desktop terminal's does, and with the scrollback gone
        // every row id named so far is retired (libghostty may keep a tracked row on what is left).
        let wiped = has(b"\x1bc") || has(b"\x1b[3J");
        let erased = has(b"\x1b[2J");
        self.term_write(bytes);
        if wiped {
            self.row_base += sb.total as i64;
            self.selection = None;
            return;
        }
        if erased && self.selection.as_ref().is_some_and(|s| s.bottom() >= history) {
            self.selection = None;
        }
        let (Some(y), Some(anchor)) = (newest, anchor) else { return };
        match anchor.history_row() {
            Some(now) => {
                let dropped = (y as u64).saturating_sub(now as u64);
                if dropped == 0 {
                    return;
                }
                self.row_base += dropped as i64;
                match self.selection.as_mut() {
                    Some(sel) if sel.top() >= dropped => sel.unshift(dropped),
                    Some(_) => self.selection = None,
                    None => {}
                }
            }
            None => {
                // Gone: the whole scrollback was dropped or erased (a reset, a clear, a flood larger
                // than it), or the screen it was on is hidden. How many rows went is not known, so
                // every row id named so far is retired and the selection ends: it never moves onto
                // other text.
                self.row_base += sb.total as i64;
                self.selection = None;
            }
        }
    }

    /// Every row id named so far is retired: the rows were laid out again (a
    /// reflow) or replaced (a new attachment's repaint). A canvas message made
    /// over them is not put on whatever text now has those numbers.
    fn retire_row_ids(&mut self) {
        self.row_base += self.term.scrollbar().total as i64;
    }

    /// Writes the core's output to the terminal, keeping the frame from before a
    /// synchronized redraw until the redraw is done (the desktop captures its
    /// render state when the hold begins, `on_render_hold`).
    ///
    /// A chunk may end one redraw and begin the next (an animating program):
    /// the frame kept is the newest finished one. It is taken where a hold
    /// begins, at the chunk's first and at its last DECSET 2026 (at most
    /// two frames a chunk, however many redraws it holds). None when the chunk ends every redraw it
    /// begins (its last DECRST 2026 comes after its last DECSET 2026): the screen it leaves is a finished one
    /// and a frame kept on the way would be dropped unseen. An agent animating sends dozens of such
    /// redraws a second, and taking that frame (the whole grid read, about as long as drawing it) was
    /// most of the time spent applying them.
    ///
    /// Also handles two real-world TUI patterns that otherwise flash a blank frame:
    /// 1. Unsynchronized full-screen clear right before redraw (e.g. Codex CLI sending
    ///    `ESC [ 1 ; 1 H ESC [ J` or `ESC [ 2 J ESC [ 3 J` outside `ESC [ ? 2026 h`,
    ///    either in the same chunk or in an earlier packet): keeps the last non-blank
    ///    frame for up to [`CLEAR_HOLD`] and upgrades it into the mode 2026 hold if
    ///    synchronized output begins before content returns.
    /// 2. Split or combined DECSET 2026 sequences (`ESC [ ? 202` + `6h`, or
    ///    `ESC [ ? 25 ; 2026 h`) that a naive literal substring search misses.
    fn write_output(&mut self, bytes: &[u8], now: Instant) {
        let (first, last, last_off) = find_sync_markers(bytes);
        let closed = last.is_some_and(|l| last_off.is_some_and(|off| off > l));
        let split_esc = !self.term.vt().at_ground();
        let erase_before_sync = match first {
            Some(f) => contains_erase_display(&bytes[..f]),
            None => contains_erase_display(bytes),
        };
        let erase_after_sync = match last_off {
            Some(off) => contains_erase_display(&bytes[off..]),
            None => false,
        };
        let need_pre = self.held_frame.is_none()
            && !self.term.vt().dec_mode(SYNC_OUTPUT)
            && (split_esc || erase_before_sync || erase_after_sync);
        let pre_frame = if need_pre {
            let f = self.live_frame(false);
            (!frame_is_blank(&f)).then_some(f)
        } else {
            None
        };

        let points = match (first, last) {
            _ if closed => Vec::new(),
            (Some(f), Some(l)) if l > f => vec![f, l],
            (Some(f), _) => vec![f],
            _ => Vec::new(),
        };
        let mut written = 0;
        let mut began = false;
        for at in points {
            self.write_counted(&bytes[written..at]);
            written = at;
            if !self.term.vt().dec_mode(SYNC_OUTPUT) {
                // Nothing held here: the screen is a finished one, unless an unsynchronized
                // clear right before `ESC [ ? 2026 h` just wiped it blank. Preserve any
                // non-blank held frame rather than replacing it with a blank screen.
                let snap = self.live_frame(false);
                if !frame_is_blank(&snap) {
                    self.held_frame = Some(snap);
                    began = true;
                } else if self.held_frame.is_some() {
                    began = true;
                } else if let Some(pre) = pre_frame.clone() {
                    self.held_frame = Some(pre);
                    began = true;
                } else {
                    self.held_frame = Some(snap);
                    began = true;
                }
            }
        }
        self.write_counted(&bytes[written..]);

        if self.term.vt().dec_mode(SYNC_OUTPUT) {
            self.clear_hold_since = None;
            if self.held_frame.is_none()
                && let Some(pre) = pre_frame
            {
                self.held_frame = Some(pre);
                began = true;
            }
            if began {
                self.held_since = Some(now);
            } else {
                self.held_since.get_or_insert(now);
            }
        } else if self.clear_hold_since.is_some() || pre_frame.is_some() {
            if self.viewport_is_blank() {
                self.held_since = None;
                if self.held_frame.is_none() {
                    self.held_frame = pre_frame;
                }
                if self.held_frame.is_some() {
                    self.clear_hold_since.get_or_insert(now);
                } else {
                    self.end_hold();
                }
            } else {
                self.end_hold();
            }
        } else {
            self.end_hold();
        }
    }

    fn is_held(&self) -> bool {
        self.held_since.is_some() || self.clear_hold_since.is_some()
    }

    /// When an active screen hold (mode 2026 or post-clear grace period) expires.
    pub fn hold_deadline(&self) -> Option<Instant> {
        self.held_since
            .map(|since| since + MAX_HOLD)
            .or_else(|| self.clear_hold_since.map(|since| since + CLEAR_HOLD))
    }

    fn viewport_is_blank(&mut self) -> bool {
        let Ok(grid) = self.term.snapshot() else { return false };
        grid.cells.iter().all(|c| c.text.trim().is_empty() && c.bg.is_none() && !c.inverse)
    }

    fn end_hold(&mut self) {
        self.held_since = None;
        self.clear_hold_since = None;
        self.held_frame = None;
    }

    /// Writes to the terminal (every write goes through here): kept for a history rebuild running meanwhile.
    fn term_write(&mut self, bytes: &[u8]) {
        self.work.bytes += bytes.len() as u64;
        self.term.write(bytes);
        if let Some(job) = self.history_job.as_mut() {
            job.replay.extend_from_slice(bytes);
        }
    }

    /// Whether the terminal can take history above its scrollback now.
    fn history_ready(&self) -> bool {
        let vt = self.term.vt();
        self.history.as_ref().is_some_and(HistoryLoad::has_pending)
            && !self.selection.as_ref().is_some_and(|s| s.placing)
            && !self.is_held()
            && !vt.alt_screen()
            && vt.at_ground()
    }

    /// Puts waiting history chunks above the scrollback when the terminal can take them.
    fn put_in_history(&mut self) -> Changed {
        if self.background {
            // Handed out as a job ([`Self::take_history_job`]); only the end of the load is said here.
            if self.history_job.is_none() && load_finished(&self.history) {
                self.history = None;
                return self.bump();
            }
            return Changed::default();
        }
        let mut changed = Changed::default();
        let older = if self.history_ready() { self.history.as_mut().and_then(HistoryLoad::take_older) } else { None };
        if let Some(older) = older
            && let Some((out, cols, rows)) = history::history_source(self.term.vt(), &older)
        {
            let fresh = history::history_build(&out, cols, rows, self.settings.scrollback_bytes);
            self.work.history_read += out.len() as u64;
            self.work.history_built += out.len() as u64;
            let vt = self.term.vt();
            let from_bottom = vt.scrollbar().from_bottom();
            let before = vt.scrollbar().total;
            if let Ok(mut term) = regina_vt::Terminal::wrap(fresh) {
                term.vt_mut().viewer_mode();
                apply_theme(term.vt_mut(), &self.settings.theme, Some(self.cell_px));
                let _ = term.vt_mut().take_responses();
                let added = term.scrollbar().total.saturating_sub(before);
                // The reader stays where they were, counted from the bottom; a
                // selection stays on its cells, which moved down by what was added.
                if from_bottom > 0 {
                    let sb = term.scrollbar();
                    term.scroll(ScrollTo::Row(sb.total.saturating_sub(from_bottom + sb.len) as usize));
                }
                if let Some(sel) = self.selection.as_mut() {
                    sel.shift(added);
                }
                self.row_base -= added as i64;
                self.term = term;
                changed = self.bump();
            }
        }
        if load_finished(&self.history) {
            self.history = None;
            changed = changed.or(self.bump());
        }
        changed
    }

    /// Applies the server's output off the thread that draws typing: history is put in above the scrollback
    /// through [`Self::take_history_job`] and [`Self::apply_history`], and find's rescans through
    /// [`Self::sync_find`], instead of inside [`Self::ingest`] and [`Self::tick`] (both read the whole
    /// scrollback). Off by default: a session used on its own does it all in place, as before.
    pub fn set_background(&mut self, on: bool) {
        self.background = on;
    }

    /// The history rebuild waiting to run, when the terminal can take history now, none is running and
    /// typing paused for [`TYPING_PAUSE`] (what it is built from, the whole scrollback, is read here, with
    /// the terminal held): the rebuild itself ([`HistoryJob::build`]) needs nothing of the session. Output
    /// written meanwhile is replayed onto the result by [`Self::apply_history`].
    pub fn take_history_job(&mut self, now: Instant) -> Option<HistoryJob> {
        if self.typing(now) {
            return None;
        }
        self.take_history_job_now()
    }

    /// [`Self::take_history_job`] whether or not typing paused.
    pub fn take_history_job_now(&mut self) -> Option<HistoryJob> {
        if !self.background || self.history_job.is_some() || !self.history_ready() {
            return None;
        }
        let older = self.history.as_mut()?.take_older()?;
        let Some((out, cols, rows)) = history::history_source(self.term.vt(), &older) else {
            if let Some(load) = self.history.as_mut() {
                load.restore(older);
            }
            return None;
        };
        self.work.history_read += out.len() as u64;
        self.history_job = Some(HistoryInFlight { older, replay: Vec::new(), term_epoch: self.term_epoch });
        Some(HistoryJob { out, cols, rows, scrollback_bytes: self.settings.scrollback_bytes })
    }

    /// Puts a rebuilt terminal in, with what was written since it was taken replayed onto it. A terminal
    /// that changed meanwhile (resized, replaced, in a synchronized redraw, on the alternate screen, a
    /// selection being placed) keeps its own: the rows go back to the load and are taken again later.
    pub fn apply_history(&mut self, built: BuiltHistory) -> Changed {
        let Some(job) = self.history_job.take() else { return Changed::default() };
        let vt = self.term.vt();
        let ok = job.term_epoch == self.term_epoch
            && !self.selection.as_ref().is_some_and(|s| s.placing)
            && !self.is_held()
            && !vt.alt_screen()
            && vt.at_ground();
        if !ok {
            self.history.get_or_insert_with(|| {
                let mut load = HistoryLoad::default();
                load.done = true;
                load
            }).restore(job.older);
            return Changed::default();
        }
        let mut fresh = built.0;
        if !job.replay.is_empty() {
            self.work.bytes += job.replay.len() as u64;
            fresh.write(&job.replay);
            let _ = fresh.take_responses();
            let _ = fresh.take_title_changed();
            let _ = fresh.take_clipboard();
        }
        let from_bottom = vt.scrollbar().from_bottom();
        let before = vt.scrollbar().total;
        let mut changed = Changed::default();
        if let Ok(mut term) = regina_vt::Terminal::wrap(fresh) {
            term.vt_mut().viewer_mode();
            apply_theme(term.vt_mut(), &self.settings.theme, Some(self.cell_px));
            let _ = term.vt_mut().take_responses();
            let added = term.scrollbar().total.saturating_sub(before);
            if from_bottom > 0 {
                let sb = term.scrollbar();
                term.scroll(ScrollTo::Row(sb.total.saturating_sub(from_bottom + sb.len) as usize));
            }
            if let Some(sel) = self.selection.as_mut() {
                sel.shift(added);
            }
            self.row_base -= added as i64;
            self.term = term;
            self.term_epoch += 1;
            changed = self.bump();
        }
        changed.or(self.put_in_history())
    }

    /// Find's rescan after new output, off the thread that draws typing ([`Self::set_background`]): due
    /// once [`FIND_REFRESH`] passed since the last one and typing paused for as long (a scan reads the
    /// whole scrollback, so it never runs between two keys of a burst).
    pub fn sync_find(&mut self, now: Instant) -> Changed {
        if self.background && !self.typing(now) && self.find_due(now) {
            self.find_rescan(now);
            return self.bump();
        }
        Changed::default()
    }

    /// Input was sent less than [`TYPING_PAUSE`] ago.
    fn typing(&self, now: Instant) -> bool {
        self.last_input.is_some_and(|t| now.saturating_duration_since(t) < TYPING_PAUSE)
    }

    /// When input was last sent to this terminal: the app's sessions share one lock, so the work that reads
    /// a whole scrollback waits for typing to pause in every terminal, not only its own.
    pub fn last_input(&self) -> Option<Instant> {
        self.last_input
    }

    /// When [`Self::sync_find`] or [`Self::take_history_job`] may have something to do: the background
    /// work's own clock (`None`: nothing waits for it).
    pub fn next_sync_deadline(&self) -> Option<Instant> {
        if !self.background {
            return None;
        }
        let paused = self.last_input.map(|t| t + TYPING_PAUSE);
        let find = (self.find.open && self.find.dirty).then(|| {
            let scan = self.find.scanned.map_or_else(Instant::now, |t| t + FIND_REFRESH);
            paused.map_or(scan, |p| scan.max(p))
        });
        let history = (self.history_job.is_none() && self.history_ready()).then(|| paused.unwrap_or_else(Instant::now));
        find.into_iter().chain(history).min()
    }

    fn find_due(&self, now: Instant) -> bool {
        self.find.open && self.find.dirty && self.find.scanned.is_none_or(|t| now.saturating_duration_since(t) >= FIND_REFRESH)
    }

    /// Bytes a key binding sends as they are (`keys.json`'s `send:`): not
    /// predicted, since they are a command to the program, not typed text.
    pub fn send_bytes(&mut self, bytes: &[u8], now: Instant) -> Changed {
        self.send(bytes, false, now)
    }

    /// Human input: sequenced and predicted as the desktop's `send`.
    fn send(&mut self, bytes: &[u8], predict: bool, now: Instant) -> Changed {
        if bytes.is_empty() {
            return Changed::default();
        }
        if !self.attached {
            if self.ended.is_none() {
                self.input.buffer(bytes);
            }
            return Changed::default();
        }
        self.last_input = Some(now);
        let showing = self.predictor.is_showing();
        let mut changed = Changed::default();
        if self.term.scrollbar().from_bottom() > 0 {
            self.term.scroll(ScrollTo::Bottom);
            changed = self.bump();
        }
        // What the link refused earlier goes first, in the order it was typed.
        if self.send_backlog().is_err() {
            self.input.buffer(bytes);
            return changed;
        }
        let seq = match self.link.send_input(bytes) {
            Ok(seq) => seq,
            Err(LinkDown) => {
                // The line went down before the stream said so: keep it for the resume.
                self.input.buffer(bytes);
                return changed;
            }
        };
        // A sequenced key (a core with regina_echo) is what prediction reconciles.
        let drops = self.predictor.drop_count();
        let secret = (self.trace.is_some() || self.trace_armed.is_some()) && self.secret_here();
        if seq > 0 {
            if predict && self.predictor.is_enabled() {
                let ctx = self.predict_context();
                let TerminalSession { predictor, term, .. } = self;
                predictor.on_input(seq, bytes, &ctx, now, |col, row| term.prediction_char(col, row));
            } else {
                self.predictor.on_unpredicted_input(seq, bytes);
            }
        }
        if self.trace.is_some() {
            let why = if !predict { "not predicted: a binding, a paste or input sent as it is" } else { self.predictor.decision() };
            let drawn = predict
                && ((self.predictor.is_showing() && matches!(why, "drawn at once" | "conservative rules")) || why == "drawn at once: the key changes nothing here");
            if let Some(t) = self.trace.as_mut() {
                t.key(now, bytes, seq, drawn, why, secret, if predict { self.predictor.last_edit() } else { None });
            }
            self.trace_drops(drops, now);
        }
        self.watch_marker(bytes, secret, now);
        if let Some((dir, generation)) = self.predictor.listing_wanted() {
            self.link.request_listing(&dir, generation);
        }
        if showing || self.predictor.is_showing() {
            changed = changed.or(self.bump());
        }
        changed
    }

    /// Keys the link refused while it was attached (an attach whose answer
    /// had not come yet: the stream is not there to take them), sent now,
    /// unpredicted. `Err` when the link still refuses them (they are kept).
    fn send_backlog(&mut self) -> Result<(), LinkDown> {
        let backlog = match self.input.take_buffer() {
            Ok(b) => b,
            Err(Overflowed) => {
                self.notice = Some("Input typed while offline was too long and was not sent.".into());
                return Ok(());
            }
        };
        if backlog.is_empty() {
            return Ok(());
        }
        match self.link.send_input(&backlog) {
            Ok(seq) => {
                if seq > 0 {
                    self.predictor.on_unpredicted_input(seq, &backlog);
                }
                Ok(())
            }
            Err(LinkDown) => {
                self.input.buffer(&backlog);
                Err(LinkDown)
            }
        }
    }

    /// Sends what the link refused before it was up, once it takes input: the
    /// view calls it on every frame, so keys typed while "Attaching…" arrive
    /// as soon as the attachment does, not at the next reconnect.
    pub fn flush_input(&mut self) {
        if self.attached && self.ended.is_none() {
            _ = self.send_backlog();
        }
    }

    /// Input that is not a person typing at the line (mouse reports, wheel):
    /// not predicted, and it ends the prediction (the desktop's `core.input`
    /// after `invalidate`).
    fn send_unpredicted(&mut self, bytes: &[u8]) -> Changed {
        if bytes.is_empty() || !self.attached {
            return Changed::default();
        }
        let showing = self.predictor.is_showing();
        self.predictor.invalidate();
        if let Ok(seq) = self.link.send_input(bytes)
            && seq > 0
        {
            self.predictor.on_unpredicted_input(seq, bytes);
        }
        if showing { self.bump() } else { Changed::default() }
    }

    /// Input that types nothing (a mouse move, a wheel notch to a program that asked for the
    /// mouse): an agent's predicted keys stay drawn, elsewhere it ends the prediction as
    /// [`TerminalSession::send_unpredicted`] does.
    fn send_passive(&mut self, bytes: &[u8]) -> Changed {
        if bytes.is_empty() || !self.attached {
            return Changed::default();
        }
        let showing = self.predictor.is_showing();
        if let Ok(seq) = self.link.send_input(bytes) {
            if seq > 0 {
                self.predictor.on_passive_input(seq, bytes);
            } else {
                self.predictor.invalidate();
            }
        }
        if showing != self.predictor.is_showing() { self.bump() } else { Changed::default() }
    }

    /// A key the page's `keydown` handlers heard (the input field, the app's key
    /// capture): each carries the modifiers held with it, and no release ever
    /// follows. A modifier's own press is therefore not a key here: taken by
    /// [`Self::key`] it would latch that modifier in the session for good, and
    /// every key after it would be a chord. That happened on Linux, where winit
    /// names the Super key `Super` (and a Compose key on Right Alt or Right Ctrl
    /// `Compose`), names the page let through: one tap of Super and Backspace
    /// went out as Super+Backspace (`CSI 127;9u`, delete-to-line-start in a
    /// program using the Kitty protocol) and letters as `CSI 107;9u` or nothing.
    pub fn page_key(&mut self, code: &str, key: &str, mods: u16, now: Instant) -> Changed {
        if keys::modifier_bit(code).is_some() {
            return Changed::default();
        }
        self.key(code, key, mods, KeyAction::Down, now)
    }

    /// A key by `KeyboardEvent.code` (hardware keyboard, accessory bar) or,
    /// without a code, by `KeyboardEvent.key` (a soft keyboard's named keys).
    /// `mods` are the [`msg::mods`] bits held; the accessory bar's sticky
    /// Ctrl and Alt are added and let go.
    pub fn key(&mut self, code: &str, key: &str, mods: u16, action: KeyAction, now: Instant) -> Changed {
        self.key_from(code, key, mods, action, false, now)
    }

    /// [`Self::key`]; `soft`: a character the soft keyboard typed (its Shift is
    /// the keyboard's own, never a hardware chord the app may also bind).
    fn key_from(&mut self, code: &str, key: &str, mods: u16, action: KeyAction, soft: bool, now: Instant) -> Changed {
        // The bar's Shift, before this key lets a latched one go.
        let bar_shift = action != KeyAction::Up && self.sticky.shift.held();
        // The Linux host names the space bar `Space` (winit's named key) where the DOM says " ":
        // the encoder types nothing for a key with no text, so the space bar was dead.
        let key = if key == "Space" || key == "Spacebar" { " " } else { key };
        // The bar's latched Shift on a character typed without Shift: the
        // character Shift types (`a` → `A`, `/` → `?`), so the text the
        // encoder gets agrees with the Shift it is told is held.
        let shifted = (action != KeyAction::Up && self.sticky.shift.held() && mods & msg::mods::SHIFT == 0)
            .then(|| {
                let mut chars = key.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Some(keys::shifted(c).to_string()),
                    _ => None,
                }
            })
            .flatten();
        let key = shifted.as_deref().unwrap_or(key);
        // A modifier's own press only tracks what is held.
        if let Some(bit) = keys::modifier_bit(code) {
            if action == KeyAction::Up { self.held &= !bit } else { self.held |= bit }
        }
        let held = if action != KeyAction::Up && keys::modifier_bit(code).is_none() {
            self.commit_held_composition(now)
        } else {
            Changed::default()
        };
        // The character a key typed comes before its physical position: on
        // another layout (AZERTY, Dvorak, Colemak) Ctrl+W is the key that types
        // `w`, whatever its scancode, and a host with no scancode for a
        // synthetic key (wtype, a remote desktop) reports a wrong one. The
        // keypad keeps its own keys (the Kitty protocol tells them apart).
        let typed = Some(key)
            .filter(|k| k.chars().count() == 1 && !code.starts_with("Numpad"))
            .and_then(|k| k.chars().next())
            .and_then(keys::key_for_char)
            .map(|(k, _)| k);
        // A named key (Enter, Tab, the arrows, F-keys) by its name too, for the
        // same reason; a modifier's own side is its scancode's.
        let named = Some(key)
            .filter(|k| k.chars().count() > 1 && !code.starts_with("Numpad") && !matches!(*k, "Shift" | "Control" | "Alt" | "Meta" | "OS"))
            .and_then(keys::key_for_name);
        let ghostty = typed
            .or(named)
            .or_else(|| keys::key_for_code(code))
            .or_else(|| keys::key_for_name(key))
            .or_else(|| key.chars().next().filter(|_| key.chars().count() == 1).and_then(keys::key_for_char).map(|(k, _)| k));
        let Some(ghostty) = ghostty else {
            // No key behind it (an emoji from a hardware keyboard's IME): its text.
            if action != KeyAction::Up && !key.is_empty() && key.chars().count() == 1 {
                return held.or(self.text(key, now));
            }
            return held;
        };
        let mut mods = mods | self.held;
        if action != KeyAction::Up {
            mods |= self.sticky.mods();
        }
        let printable = key.chars().count() == 1 && !key.chars().next().is_some_and(char::is_control);
        // With Ctrl or Super a key types nothing of its own: the encoder makes
        // the sequence. With Alt, keep ASCII printable text so shifted keys
        // (e.g. Alt+:) preserve the shifted character in legacy ESC-prefix mode
        // and report the shifted alternate in Kitty mode, while non-ASCII Option
        // compositions fall back to the unshifted key.
        let text = if printable
            && mods & (msg::mods::CTRL | msg::mods::SUPER) == 0
            && (mods & msg::mods::ALT == 0 || key.is_ascii())
        {
            key
        } else {
            ""
        };
        let vt_action = match action {
            KeyAction::Down => VtKeyAction::Press,
            KeyAction::Repeat => VtKeyAction::Repeat,
            KeyAction::Up => VtKeyAction::Release,
        };
        let mut bytes = self.term.vt().encode_key_action(ghostty, mods, text, keys::unshifted(ghostty), vt_action);
        // The legacy encoder sends nothing for Ctrl+I and Ctrl+M (they are Tab
        // and Return in the Kitty protocol); a terminal sends their own bytes.
        // Nor for Ctrl+Shift+letter when the Shift is the bar's or the soft
        // keyboard's (a capital letter): xterm sends the letter's control byte,
        // Shift or not. A hardware Ctrl+Shift+letter keeps sending nothing: on
        // the desktop those chords are the app's (keys.json), and one it does
        // not bind, or a held one's repeats, must not reach the program as ^T.
        if bytes.is_empty() && action != KeyAction::Up && mods & msg::mods::CTRL != 0 && mods & msg::mods::SUPER == 0 {
            let control = match key {
                "i" | "I" => Some(b'\t'),
                "m" | "M" => Some(b'\r'),
                k if (bar_shift || soft) && mods & msg::mods::SHIFT != 0 && k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => {
                    Some(k.as_bytes()[0].to_ascii_uppercase() & 0x1f)
                }
                _ => None,
            };
            if let Some(c) = control {
                bytes = if mods & msg::mods::ALT != 0 { vec![0x1b, c] } else { vec![c] };
            }
        }
        let had_sticky = action != KeyAction::Up && self.sticky.mods() != 0;
        if had_sticky {
            self.sticky.used();
        }
        let changed = held.or(self.send(&bytes, action != KeyAction::Up, now));
        if had_sticky { changed.or(self.bump()) } else { changed }
    }

    /// Text from the soft keyboard (each character as its key, so sticky
    /// Ctrl/Alt and the Kitty protocol see keys), or committed by an input
    /// method (`composed`: sent whole, not predicted).
    pub fn text(&mut self, text: &str, now: Instant) -> Changed {
        let mut changed = Changed::default();
        for ch in text.chars() {
            let s = ch.to_string();
            changed = changed.or(match keys::key_for_char(ch) {
                Some((k, _)) => {
                    let code = keys::code_for_key(k).unwrap_or("");
                    let shift = if keys::key_for_char(ch).is_some_and(|(_, s)| s) { msg::mods::SHIFT } else { 0 };
                    self.key_from(code, &s, shift, KeyAction::Down, true, now)
                }
                None => {
                    let mods = self.sticky.mods();
                    let s = if mods & msg::mods::SHIFT != 0 { keys::shifted(ch).to_string() } else { s };
                    let bytes = if mods & msg::mods::ALT != 0 { [b"\x1b".as_slice(), s.as_bytes()].concat() } else { s.into_bytes() };
                    if mods != 0 {
                        self.sticky.used();
                    }
                    self.send(&bytes, true, now)
                }
            });
        }
        changed
    }

    /// An input method's commit, sent whole as text, not predicted.
    pub fn commit(&mut self, text: &str, now: Instant) -> Changed {
        self.send(text.as_bytes(), false, now)
    }

    /// The input field's value changed (see [`crate::field`]).
    pub fn field_input(&mut self, value: &str, composing: bool, now: Instant) -> Changed {
        // With the bar's Ctrl or Alt latched the next key is a chord, not text
        // to compose: Gboard composes even a single letter (the field cannot
        // ask Android for a field that never composes), which held Ctrl+C
        // back until a space and put the Ctrl on whatever key came then.
        let composing = composing && self.sticky.mods() == 0;
        let was = self.field.preedit().to_string();
        let edits = self.field.input(value, composing);
        let mut changed = if was != self.field.preedit() { self.bump() } else { Changed::default() };
        if self.field.composing() && self.predictor.is_showing() {
            // A HELD composition ends prediction, as on the desktop. A live one
            // went through `text` as typed keys, and predicts as they do.
            self.predictor.invalidate();
            changed = changed.or(self.bump());
        }
        let committed = !was.is_empty();
        changed.or(self.apply_edits(edits, committed, now))
    }

    /// A key arrived while this side still holds a composition the field no
    /// longer composes: an input method's commit Exact reports with no edit
    /// of its own (the action key commits what is composing, then submits;
    /// a keyboard keeps a word marked after its space). The held text goes
    /// first, as typed, then the key: it was dropped before.
    fn commit_held_composition(&mut self, now: Instant) -> Changed {
        if !self.field.composing() {
            // A live composition went as it was typed: only its end is told.
            self.field.commit_held();
            return Changed::default();
        }
        let edits = self.field.commit_held();
        self.apply_edits(edits, true, now).or(self.bump())
    }

    fn apply_edits(&mut self, edits: Vec<Edit>, committed: bool, now: Instant) -> Changed {
        let mut changed = Changed::default();
        for e in edits {
            changed = changed.or(match e {
                Edit::Backspace(n) => {
                    let mut c = Changed::default();
                    for _ in 0..n {
                        c = c.or(self.key("Backspace", "Backspace", 0, KeyAction::Down, now));
                    }
                    c
                }
                Edit::Enter => self.key("Enter", "Enter", 0, KeyAction::Down, now),
                Edit::Paste(t) => self.paste_from_keyboard(&t, now),
                Edit::Text(t) if committed => self.commit(&t, now),
                Edit::Text(t) => self.text(&t, now),
            });
        }
        changed
    }

    /// What the view writes back into the input field after an answer (the
    /// sentinel [`crate::field`] asks for), or `None` while it composes.
    pub fn field_reset(&self) -> Option<String> {
        self.field.reset()
    }

    /// What the view must put back into the input field with a command
    /// (`setRangeText`) because it holds no sentinel at all: a phone whose
    /// value write-back never lands leaves it empty after the last Backspace,
    /// and an empty field gives the keyboard nothing to delete. `None` when
    /// the field holds something, or while it composes.
    pub fn field_restock(&self) -> Option<String> {
        self.field.restock()
    }

    /// An accessory bar key by name (`esc`, `ctrl`, `up`, `|`...; [`keys::BAR`]).
    /// `Paste` asks the view for the clipboard; it answers with [`TerminalSession::paste`].
    pub fn accessory(&mut self, name: &str, now: Instant) -> Changed {
        match keys::accessory(name) {
            Some(Accessory::Key(code)) => self.key(code, code, 0, KeyAction::Down, now),
            Some(Accessory::Text(t)) => self.text(t, now),
            Some(Accessory::Ctrl) => {
                self.sticky.ctrl = self.sticky.ctrl.tap();
                self.bump()
            }
            Some(Accessory::Alt) => {
                self.sticky.alt = self.sticky.alt.tap();
                self.bump()
            }
            Some(Accessory::Shift) => {
                self.sticky.shift = self.sticky.shift.tap();
                self.bump()
            }
            Some(Accessory::Paste) | None => Changed::default(),
        }
    }

    /// The accessory bar's sticky modifiers.
    pub fn sticky(&self) -> Sticky {
        self.sticky
    }

    /// Pastes `text`: control bytes made safe and bracketed when the program
    /// asked for it (libghostty's paste encoder). Not predicted.
    pub fn paste(&mut self, text: &str, now: Instant) -> Changed {
        let held = self.commit_held_composition(now);
        let bracketed = self.term.vt().dec_mode(2004);
        let bytes = regina_vt::encode_paste(text, bracketed);
        self.selection = None;
        held.or(self.send(&bytes, false, now)).or(self.bump())
    }

    /// Text the soft keyboard put into the field in one piece that is a
    /// paste ([`crate::field`]: its clipboard panel, its suggestion strip's
    /// clip, the field's own Paste): pasted as [`Self::paste`] does, so the
    /// program's bracketed paste holds it and a line break never presses
    /// Enter on its own. Larger than the desktop's clipboard read takes
    /// ([`MAX_KEYBOARD_PASTE`]) it is refused with a notice, not cut short.
    fn paste_from_keyboard(&mut self, text: &str, now: Instant) -> Changed {
        if text.len() > MAX_KEYBOARD_PASTE {
            self.notice = Some("The pasted text was too long and was not sent.".into());
            return self.bump();
        }
        self.paste(text, now)
    }

    /// The canvas's size in cells changed (layout, rotation, pinch); the core
    /// hears it, and prediction starts over, as after a desktop resize.
    pub fn resize(&mut self, cols: u16, rows: u16, cell_px: (u32, u32)) -> Changed {
        let (cols, rows) = (cols.max(2), rows.max(1));
        if self.managed {
            // W7a: the core decides the grid. This viewer's size is told, and
            // the screen changes only when the core's RESIZE says so (the
            // canvas draws the grid it has, fitted, meanwhile).
            if self.own == Some((cols, rows)) && cell_px == self.cell_px {
                return Changed::default();
            }
            self.own = Some((cols, rows));
            if cell_px != self.cell_px {
                self.cell_px = cell_px;
                let (c, r) = self.term.size();
                self.term.vt_mut().resize_cells(c, r, cell_px);
                self.term_epoch += 1;
            }
            if self.attached {
                self.link.resize(cols, rows);
                self.link.facts(&self.facts());
            }
            return Changed::default();
        }
        self.own = Some((cols, rows));
        if (cols, rows) == self.term.size() && cell_px == self.cell_px {
            return Changed::default();
        }
        self.cell_px = cell_px;
        self.retire_row_ids();
        self.term.vt_mut().resize_cells(cols, rows, cell_px);
        self.term_epoch += 1;
        if let Some(t) = self.trace.as_mut() {
            t.note(Instant::now(), "resize", serde_json::json!({"cols": cols, "rows": rows}));
        }
        self.find.dirty = true;
        self.predictor.invalidate();
        self.selection = None;
        // A frame of the old size is no use to the canvas: draw what there is.
        self.end_hold();
        if self.attached {
            self.link.resize(cols, rows);
            self.link.facts(&self.facts());
        }
        self.bump()
    }

    /// The display clock: prediction past its deadline is dropped, and a
    /// synchronized redraw that never ended is drawn anyway.
    pub fn tick(&mut self, now: Instant) -> Changed {
        let mut changed = Changed::default();
        if self.trace.as_ref().is_some_and(|t| t.spent(now)) {
            self.stop_trace(now, "limit");
        }
        let drops = self.predictor.drop_count();
        if self.held_since.is_some_and(|since| now.saturating_duration_since(since) >= MAX_HOLD) {
            // The desktop turns the mode off in its own terminal.
            self.term_write(b"\x1b[?2026l");
            self.end_hold();
            changed = self.bump().or(self.put_in_history());
        } else if self.clear_hold_since.is_some_and(|since| now.saturating_duration_since(since) >= CLEAR_HOLD) {
            self.end_hold();
            changed = self.bump().or(self.put_in_history());
        }
        if self.predictor.expire(now) {
            changed = changed.or(self.bump());
            self.trace_drops(drops, now);
        }
        if !self.background && self.find_due(now) {
            self.find_rescan(now);
            changed = changed.or(self.bump());
        }
        changed
    }

    /// When [`TerminalSession::tick`] next has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let hold = self.hold_deadline();
        let find = (!self.background && self.find.open && self.find.dirty).then(|| self.find.scanned.map_or_else(Instant::now, |t| t + FIND_REFRESH));
        [self.predictor.next_deadline(), hold, find].into_iter().flatten().min()
    }

    /// A Tab listing came back (`terminal.complete`); `None` when it failed.
    pub fn listing(&mut self, dir: String, generation: u64, answer: Option<&serde_json::Value>) {
        self.predictor.listing(dir, generation, answer.and_then(regina_echo::parse_listing));
    }

    /// The core cannot list (an `unknown_method` answer): never asked again on this attachment.
    pub fn listing_unsupported(&mut self) {
        self.predictor.listing_unsupported();
    }

    /// How the canvas shows the terminal now (`msg::view`), for the core's
    /// size policy (COMPAT W7a). Focused is said again on every press (use);
    /// the other states only when they change.
    pub fn view(&mut self, state: u8) -> Changed {
        if self.view == Some(state) && state != msg::view::FOCUSED {
            return Changed::default();
        }
        self.view = Some(state);
        if self.attached {
            self.link.view(state);
            self.view_told = Some(state);
        } else {
            self.focus_unsaid = state == msg::view::FOCUSED;
        }
        Changed::default()
    }

    /// How the canvas last said it shows the terminal.
    pub fn view_state(&self) -> Option<u8> {
        self.view
    }

    /// Whether the core sizes this screen (COMPAT W7a).
    pub fn managed(&self) -> bool {
        self.managed
    }

    /// Whether the canvas currently has focus.
    pub fn is_focused(&self) -> bool {
        self.focused
    }

    /// The canvas's focus.
    pub fn focus(&mut self, on: bool) -> Changed {
        if self.focused == on {
            return Changed::default();
        }
        self.focused = on;
        if let Some(t) = self.trace.as_mut() {
            t.note(Instant::now(), "focus", serde_json::json!({"focused": on}));
        }
        if !on {
            self.held = 0;
            self.field.cancel();
            self.clipboard_write = None;
        }
        if self.attached {
            self.link.focus(on);
        }
        self.bump()
    }

    /// A cell of the viewport the canvas showed: under the row id it says
    /// its first row was ([`Self::msg_from`]), else the viewport now.
    /// `None` when the canvas showed a row that has been dropped (or laid out
    /// again) since: no cell holds that text any more, and none other is taken.
    fn screen_point(&self, col: u16, row: u16) -> Option<Point> {
        let sb = self.term.scrollbar();
        let top = match self.origin_top {
            Some(id) => {
                let abs = id + row as i64 - self.row_base;
                return (abs >= 0).then(|| Point::new((abs as u64).min(sb.total.saturating_sub(1)), col));
            }
            None => sb.offset,
        };
        Some(Point::new((top + row as u64).min(sb.total.saturating_sub(1)), col))
    }

    /// [`Self::msg`] for a canvas message that says where it was made
    /// ([`regina_frame::msg::split_origin`]): its cells are the ones the canvas
    /// showed, and its number is reported back in [`Frame::sel_ack`].
    pub fn msg_from(&mut self, m: &Msg, origin: Option<(i64, u32)>, now: Instant) -> Changed {
        self.origin_top = origin.map(|(top, _)| top);
        let mut changed = self.msg(m, now);
        self.origin_top = None;
        if let Some((_, seq)) = origin
            && seq != self.sel_ack
        {
            self.sel_ack = seq;
            changed = changed.or(self.bump());
        }
        changed
    }

    /// Scrolls the scrollback by `rows` (negative toward older output). A
    /// full-screen program has none: one that asked for the mouse gets wheel
    /// notches, any other arrow keys, as the desktop's wheel does.
    pub fn scroll(&mut self, rows: i32) -> Changed {
        if rows == 0 {
            return Changed::default();
        }
        let vt = self.term.vt();
        if vt.alt_screen() {
            let up = rows < 0;
            let mut out = Vec::new();
            for _ in 0..rows.unsigned_abs() {
                if vt.mouse_tracking() {
                    out.extend(vt.wheel(up));
                } else {
                    let key = keys::key_for_code(if up { "ArrowUp" } else { "ArrowDown" }).unwrap();
                    out.extend(vt.encode_key(key, 0, "", 0));
                }
            }
            // Wheel reports scroll the program's transcript; arrow keys may recall its history.
            return if vt.mouse_tracking() { self.send_passive(&out) } else { self.send_unpredicted(&out) };
        }
        let before = self.term.scrollbar().offset;
        self.term.scroll(ScrollTo::Delta(rows as isize));
        self.predictor.invalidate();
        if self.term.scrollbar().offset != before { self.bump() } else { Changed::default() }
    }

    /// Whether the scrollback can move `rows` further (the canvas stops its
    /// smooth scroll at the ends).
    pub fn can_scroll(&self, rows: i32) -> bool {
        let sb = self.term.scrollbar();
        if self.term.vt().alt_screen() {
            return self.term.vt().mouse_tracking();
        }
        if rows < 0 { sb.offset > 0 } else { sb.from_bottom() > 0 }
    }

    /// One message from the canvas.
    pub fn msg(&mut self, m: &Msg, now: Instant) -> Changed {
        match m {
            Msg::Size { cols, rows, cell_w, cell_h } => self.resize(*cols, *rows, (*cell_w, *cell_h)),
            Msg::Font(_) | Msg::ViewFont(_) | Msg::Open(_) | Msg::OpenAt { .. } | Msg::SelectMenu => Changed::default(),
            Msg::Scroll(n) => self.scroll(*n),
            Msg::ScrollBottom => {
                if self.term.scrollbar().from_bottom() > 0 {
                    self.term.scroll(ScrollTo::Bottom);
                    self.bump()
                } else {
                    Changed::default()
                }
            }
            Msg::Wheel { col, row, up, count } => {
                // On the main screen with scrollback, scroll locally instead of sending wheel
                // reports to the remote PTY (which would scroll the program for every device).
                if !self.term.vt().alt_screen() && self.term.scrollbar().total > self.term.scrollbar().len {
                    let rows = if *up { -(*count as i32) } else { *count as i32 };
                    return self.scroll(rows);
                }
                let mut out = Vec::new();
                for _ in 0..*count {
                    let at = Mouse { action: VtMouseAction::Press, button: Some(if *up { 4 } else { 5 }), mods: 0, pressed: false };
                    out.extend(self.term.vt().encode_mouse(at, *col, *row));
                }
                self.send_passive(&out)
            }
            Msg::Mouse { action, button, col, row, mods } => {
                let button_code = match button {
                    Button::None => None,
                    Button::Left => Some(1),
                    Button::Right => Some(2),
                    Button::Middle => Some(3),
                };
                let (action, pressed) = match action {
                    MouseAction::Press => (VtMouseAction::Press, false),
                    MouseAction::Release => (VtMouseAction::Release, false),
                    MouseAction::Motion => (VtMouseAction::Motion, button_code.is_some()),
                };
                let at = Mouse { action, button: button_code, mods: *mods, pressed };
                let bytes = self.term.vt().encode_mouse(at, *col, *row);
                if action == VtMouseAction::Motion && button_code.is_none() {
                    // A hover: nothing typed, nothing clicked.
                    return self.send_passive(&bytes);
                }
                self.send_unpredicted(&bytes)
            }
            Msg::Tap { .. } | Msg::SelectClear => {
                if self.selection.take().is_some() { self.bump() } else { Changed::default() }
            }
            Msg::SelectStart { col, row, unit } => {
                // A press on text that is gone selects nothing (the selection before it ends, as any press's).
                let had = self.selection.is_some();
                self.selection = self.screen_point(*col, *row).map(|p| Selection::start(&self.term, p, *unit));
                if had || self.selection.is_some() { self.bump() } else { Changed::default() }
            }
            Msg::SelectTo { col, row } => {
                let p = self.screen_point(*col, *row);
                match (self.selection.as_mut(), p) {
                    (Some(s), Some(p)) => {
                        s.extend(p);
                        self.bump()
                    }
                    _ => Changed::default(),
                }
            }
            Msg::SelectHandle { end, col, row } => {
                let p = self.screen_point(*col, *row);
                let TerminalSession { selection, term, .. } = self;
                match (selection.as_mut(), p) {
                    (Some(s), Some(p)) => {
                        s.drag_handle(term, *end, p);
                        s.placing = true;
                        self.bump()
                    }
                    _ => Changed::default(),
                }
            }
            Msg::SelectDone => {
                if let Some(s) = self.selection.as_mut() {
                    s.placing = false;
                }
                self.bump().or(self.put_in_history())
            }
            Msg::Key { code, key, mods, action } => self.key(code, key, *mods, *action, now),
            Msg::Focus(on) => self.focus(*on),
            Msg::View(state) => self.view(*state),
            Msg::Context { col, row } => {
                self.context_link = self.link_at(*col, *row).unwrap_or_default();
                Changed::default()
            }
        }
    }

    /// The link under a cell of the viewport: one the program marked (OSC 8), else one in the text.
    pub fn link_at(&self, col: u16, row: u16) -> Option<String> {
        if let Some(uri) = self.term.hyperlink_at(col, row) {
            return Some(uri);
        }
        let (cells, _) = self.term.screen_row(self.term.scrollbar().offset + row as u64)?;
        let texts: Vec<&str> = cells.iter().map(String::as_str).collect();
        if let Some(uri) = urls::find(&texts).into_iter().find(|(a, b, _)| *a <= col && col <= *b).map(|(_, _, uri)| uri) {
            return Some(uri);
        }
        self.path_at(col, row)
    }

    /// A confirmed file path under a viewport cell (its absolute path on the terminal's machine), over
    /// the rows its line wraps across (docs/file-links.md).
    fn path_at(&self, col: u16, row: u16) -> Option<String> {
        if !self.paths.any_confirmed() {
            return None;
        }
        let abs = self.term.scrollbar().offset + row as u64;
        let at = Point::new(abs, col);
        let now = Instant::now();
        crate::paths::spans(&self.term, abs, abs)
            .into_iter()
            .find(|(a, b, _, _)| *a <= at && at <= *b)
            .and_then(|(_, _, p, line)| self.paths.confirmed(&p, now).map(|i| format!("{}{line}", i.abs)))
    }

    /// The file path read under a viewport cell, whether or not it is a link (docs/file-links.md): the
    /// path as printed (to check), its line suffix, and what the core said of it. A Ctrl+click on a
    /// cell with no link says why from this rather than doing nothing.
    pub fn path_candidate_at(&self, col: u16, row: u16) -> Option<(String, String, crate::paths::PathState)> {
        let abs = self.term.scrollbar().offset + row as u64;
        let at = Point::new(abs, col);
        crate::paths::spans(&self.term, abs, abs)
            .into_iter()
            .find(|(a, b, _, _)| *a <= at && at <= *b)
            .map(|(_, _, p, line)| {
                let state = self.paths.state(&p, Instant::now());
                (p, line, state)
            })
    }

    /// What the core said of a candidate path (as printed).
    pub fn path_state(&self, candidate: &str) -> crate::paths::PathState {
        self.paths.state(candidate, Instant::now())
    }

    /// The file paths on the screen to ask the terminal's core about now (`terminal.paths`), when
    /// the screen has been still a moment and they are not known yet; empty otherwise, and always
    /// while typing (docs/file-links.md). Off the typing path: the app calls it on its own tick.
    pub fn path_queries(&mut self, now: Instant) -> Vec<String> {
        let generation = self.generation;
        let term = &self.term;
        self.paths.to_ask(generation, now, || {
            let (_, rows) = term.size();
            let offset = term.scrollbar().offset;
            crate::paths::spans(term, offset, offset + rows.saturating_sub(1) as u64).into_iter().map(|(_, _, p, _)| p).collect()
        })
    }

    /// The core's answer to [`path_queries`](Self::path_queries): each path asked and where it is
    /// (`None`: not there). Links that appeared or went are drawn.
    pub fn paths_answer(&mut self, answers: Vec<(String, Option<crate::paths::PathInfo>)>, now: Instant) -> Changed {
        if self.paths.answer(answers, now) { self.bump() } else { Changed::default() }
    }

    /// The question failed (a core without `terminal.paths`, a lost line): asked again later.
    pub fn paths_failed(&mut self, asked: &[String], now: Instant) {
        self.paths.failed(asked, now);
    }

    /// What a confirmed path link (its absolute path and any `:line:col`, as the frame's link has it) is: `None` for
    /// anything else (a URL, a path no longer confirmed).
    pub fn path_info(&self, abs: &str) -> Option<crate::paths::PathInfo> {
        self.paths.by_abs(abs).cloned()
    }

    /// Marks the confirmed file paths of the viewport's `cells` as links (after the URLs, never over
    /// one), a wrapped line followed over its rows as the frame shows them.
    fn mark_paths(&self, cells: &mut [FrameCell], cols: u16, rows: u16, links: &mut Vec<FrameLink>) {
        struct Shown<'a>(&'a [FrameCell], u16);
        impl crate::selection::Rows for Shown<'_> {
            fn cols(&self) -> u16 {
                self.1
            }
            fn row(&self, row: u64) -> Option<(Vec<String>, bool)> {
                let w = self.1 as usize;
                let at = |r: u64| self.0.get(r as usize * w..(r as usize + 1) * w);
                let r = at(row)?;
                // Most rows hold no path and run into no other row: they are read as blank, without copying
                // their text (this runs for every frame while a path link is on the screen, typing included).
                let full = |cells: &[FrameCell]| cells.last().is_some_and(|c| !c.text.is_empty());
                let joined = full(r) || row.checked_sub(1).and_then(at).is_some_and(full);
                if !joined && !r.iter().any(|c| c.text.contains('/')) {
                    return Some((vec![String::new(); w], false));
                }
                Some((r.iter().map(|c| c.text.clone()).collect(), false))
            }
        }
        if cols == 0 || rows == 0 || !cells.iter().any(|c| c.text.contains('/')) {
            return;
        }
        let now = Instant::now();
        let found = crate::paths::spans(&Shown(cells, cols), 0, rows as u64 - 1);
        let w = cols as usize;
        for (a, b, path, line) in found {
            let Some(info) = self.paths.confirmed(&path, now) else { continue };
            let range = a.row as usize * w + a.col as usize..=b.row as usize * w + b.col as usize;
            if range.end() >= &cells.len() || cells[range.clone()].iter().any(|c| c.link != 0) {
                continue;
            }
            let id = intern(links, format!("{}{line}", info.abs), false);
            for cell in &mut cells[range] {
                cell.link = id;
                cell.attrs.set(Attrs::LINK, true);
            }
        }
    }

    /// The text a program asked to put on the clipboard (OSC 52) since the last call.
    pub fn take_clipboard_write(&mut self) -> Option<String> {
        self.clipboard_write.take()
    }

    /// The link under the last secondary click, `""` when none.
    pub fn context_link(&self) -> &str {
        &self.context_link
    }

    /// Selects everything (scrollback and screen).
    pub fn select_all(&mut self) -> Changed {
        let sb = self.term.scrollbar();
        let cols = self.term.size().0;
        let mut s = Selection::start(&self.term, Point::new(0, 0), SelectUnit::Cell);
        s.extend(Point::new(sb.total.saturating_sub(1), cols.saturating_sub(1)));
        s.placing = false;
        self.selection = Some(s);
        self.bump()
    }

    /// Moves the selection's moving end by `direction` (left, right, up, down,
    /// page_up, page_down, home, end, line_start or line_end) and scrolls to
    /// keep it in view. Does nothing without a selection or for another word.
    pub fn adjust_selection(&mut self, direction: &str) -> Changed {
        let Some(head) = self.selection.as_ref().map(|s| s.head()) else { return Changed::default() };
        let sb = self.term.scrollbar();
        let (cols, rows) = self.term.size();
        let last = sb.total.saturating_sub(1);
        let right = cols.saturating_sub(1);
        let to = match direction {
            "left" if head.col > 0 => Point::new(head.row, head.col - 1),
            "left" => Point::new(head.row.saturating_sub(1), right),
            "right" if head.col < right => Point::new(head.row, head.col + 1),
            "right" => Point::new((head.row + 1).min(last), 0),
            "up" => Point::new(head.row.saturating_sub(1), head.col),
            "down" => Point::new((head.row + 1).min(last), head.col),
            "page_up" => Point::new(head.row.saturating_sub(rows as u64), head.col),
            "page_down" => Point::new((head.row + rows as u64).min(last), head.col),
            "home" => Point::new(0, 0),
            "end" => Point::new(last, right),
            "line_start" => Point::new(head.row, 0),
            "line_end" => Point::new(head.row, right),
            _ => return Changed::default(),
        };
        if let Some(s) = self.selection.as_mut() {
            s.extend(to);
        }
        if to.row < sb.offset {
            self.term.scroll(ScrollTo::Row(to.row as usize));
        } else if to.row >= sb.offset + rows as u64 {
            self.term.scroll(ScrollTo::Row((to.row + 1 - rows as u64) as usize));
        }
        self.bump()
    }

    /// The selected text, when there is a selection.
    pub fn selection_text(&self) -> Option<String> {
        self.selection.as_ref().map(|s| s.text(&self.term))
    }

    /// Everything on the screen and in the scrollback, as text (the header's
    /// "Copy all").
    pub fn all_text(&self) -> String {
        self.term.vt().plain_text()
    }

    /// What the find bar shows.
    pub fn find_state(&self) -> FindState {
        let f = &self.find;
        FindState {
            open: f.open,
            text: f.query.text.clone(),
            case_sensitive: f.query.case_sensitive,
            regex: f.query.regex,
            total: f.matches.len(),
            index: f.current.map_or(0, |i| i + 1),
            error: f.error.clone(),
        }
    }

    /// Opens the find bar: the query this terminal had is searched again.
    pub fn find_open(&mut self, now: Instant) -> Changed {
        self.find.open = true;
        self.find_rescan(now);
        self.bump()
    }

    /// Closes the find bar and its highlights; the query stays with the terminal.
    pub fn find_close(&mut self) -> Changed {
        if !self.find.open {
            return Changed::default();
        }
        self.find.open = false;
        self.find.matches.clear();
        self.find.current = None;
        self.bump()
    }

    /// A new query: searched at once, and the view goes to the first match at
    /// or after the top of what is shown.
    pub fn find_set(&mut self, text: &str, case_sensitive: bool, regex: bool, now: Instant) -> Changed {
        self.find.query = Query { text: text.to_string(), case_sensitive, regex };
        self.find.open = true;
        self.find.current = None;
        self.find_rescan(now);
        let from = Point::new(self.term.scrollbar().offset, 0);
        self.find.current = search::nearest(&self.find.matches, from, false);
        self.find_reveal();
        self.bump()
    }

    /// The next (or previous) match, wrapping around the ends; the view goes to it.
    pub fn find_step(&mut self, backwards: bool, now: Instant) -> Changed {
        if self.find.dirty {
            self.find_rescan(now);
        }
        if self.find.matches.is_empty() {
            return Changed::default();
        }
        let n = self.find.matches.len();
        self.find.current = Some(match (self.find.current, backwards) {
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
            (None, false) => search::nearest(&self.find.matches, Point::new(self.term.scrollbar().offset, 0), false).unwrap_or(0),
            (None, true) => search::nearest(&self.find.matches, Point::new(self.term.scrollbar().offset, 0), true).unwrap_or(n - 1),
        });
        self.find_reveal();
        self.bump()
    }

    /// Searches the whole screen and scrollback again, keeping the match the bar is on.
    fn find_rescan(&mut self, now: Instant) {
        self.find.dirty = false;
        self.find.scanned = Some(now);
        if self.find.query.text.is_empty() {
            self.find.matches.clear();
            self.find.current = None;
            self.find.error.clear();
            return;
        }
        let kept = self.find.current.and_then(|i| self.find.matches.get(i)).map(|m| m.start);
        let total = self.term.scrollbar().total;
        self.work.find_rows += total;
        match search::find_all(&self.term, total, &self.find.query) {
            Ok(matches) => {
                self.find.matches = matches;
                self.find.error.clear();
            }
            Err(e) => {
                self.find.matches.clear();
                self.find.error = e;
            }
        }
        self.find.current = match kept {
            Some(p) => search::nearest(&self.find.matches, p, false),
            None => None,
        };
    }

    /// Scrolls so the current match is on screen (centred when it was not).
    fn find_reveal(&mut self) {
        let Some(m) = self.find.current.and_then(|i| self.find.matches.get(i)).copied() else { return };
        let sb = self.term.scrollbar();
        let rows = self.term.size().1 as u64;
        if self.term.vt().alt_screen() || (m.start.row >= sb.offset && m.end.row < sb.offset + rows) {
            return;
        }
        let top = m.start.row.saturating_sub(rows / 2);
        self.term.scroll(ScrollTo::Row(top as usize));
        self.predictor.invalidate();
    }

    /// The viewport, ready to draw. While the program holds the screen
    /// (synchronized output) it is the one from before the hold, with the
    /// accessory bar's latches, the composition and the line's state as they
    /// are now.
    pub fn frame(&mut self) -> Frame {
        if let Some(t) = self.trace.as_mut() {
            // The key-to-local-paint time of the keys typed since the last frame.
            t.painted(Instant::now());
        }
        if self.is_held()
            && let Some(held) = self.held_frame.as_ref()
        {
            let mut f = held.clone();
            f.generation = self.generation;
            // The selection moves over a held frame as over a live one: a finger never waits for the
            // program to finish a redraw (an agent animating leaves one open at nearly every chunk).
            self.put_selection(&mut f);
            f.preedit = self.field.preedit().to_string();
            f.modes = (f.modes & !CHROME_MODES) | self.chrome_modes();
            // An agent's keys show in the frame they are typed in, whatever the program is
            // redrawing: drawn over the frame kept for the hold (the program's caret is a cell
            // painted in the theme's foreground).
            if let Some(overlay) = self.prediction(true, true).filter(|o| o.instant) {
                let theme = self.settings.theme.clone();
                let fg = theme.fg;
                let cells = f.cells.clone();
                let cols = f.cols as usize;
                paint_overlay(&mut f, &overlay, &theme, self.settings.echo_prediction_underline, |c, r| {
                    cells.get(r as usize * cols + c as usize).is_some_and(|cell| cell.bg == fg)
                });
            }
            return f;
        }
        self.live_frame(true)
    }

    /// The [`modes`] bits that are this view's own, not the terminal's.
    fn chrome_modes(&self) -> u32 {
        let bit = |on: bool, b: u32| if on { b } else { 0 };
        bit(self.sticky.ctrl.held(), modes::CTRL)
            | bit(self.sticky.ctrl == keys::Latch::Locked, modes::CTRL_LOCKED)
            | bit(self.sticky.alt.held(), modes::ALT)
            | bit(self.sticky.alt == keys::Latch::Locked, modes::ALT_LOCKED)
            | bit(self.sticky.shift.held(), modes::SHIFT)
            | bit(self.sticky.shift == keys::Latch::Locked, modes::SHIFT_LOCKED)
            | bit(!self.attached, modes::ENDED)
            | bit(self.history.is_some(), modes::HISTORY_LOADING)
            | bit(self.managed, modes::FITTED)
    }

    /// The viewport as the terminal has it now, with the predicted keys over
    /// it when `predictions` (not in the frame kept for a hold: the desktop
    /// draws its overlay live, and nothing is predicted during one).
    fn live_frame(&mut self, predictions: bool) -> Frame {
        self.work.frames += 1;
        let theme = self.settings.theme.clone();
        let grid = match self.term.snapshot() {
            Ok(g) => g,
            Err(_) => {
                let (c, r) = self.term.size();
                return Frame::blank(c, r, theme.fg, theme.bg);
            }
        };
        let sb = self.term.scrollbar();
        let (cols, rows) = (grid.cols, grid.rows);
        let selection = self.selection.as_ref().map(|s| s.range(&self.term));
        let mut links: Vec<FrameLink> = Vec::new();
        let mut cells = Vec::with_capacity(cols as usize * rows as usize);
        for r in 0..rows {
            let abs = sb.offset + r as u64;
            let row = self.frame_row(grid.row(r), r, abs, &grid, &theme, selection, &mut links, true);
            cells.extend(row);
        }
        if self.paths.any_confirmed() {
            self.mark_paths(&mut cells, cols, rows, &mut links);
        }
        let above = grid.above.as_ref().map(|row| {
            self.frame_row(row, u16::MAX, sb.offset.wrapping_sub(1), &grid, &theme, selection, &mut links, false)
        });
        let below = grid.below.as_ref().map(|row| {
            self.frame_row(row, u16::MAX, sb.offset + rows as u64, &grid, &theme, selection, &mut links, false)
        });
        let mut frame = Frame {
            generation: self.generation,
            cols,
            rows,
            bg: theme.bg,
            fg: theme.fg,
            selection: theme.selection,
            cells,
            above,
            below,
            cursor: None,
            scroll: ScrollInfo { total: sb.total, offset: sb.offset, len: sb.len },
            marks: SelectionMarks::default(),
            sel: None,
            row_base: self.row_base,
            sel_ack: self.sel_ack,
            selection_text: String::new(),
            links,
            preedit: self.field.preedit().to_string(),
            modes: 0,
            session: self.id,
        };
        // The cursor, where the program puts it.
        let c = grid.cursor_info;
        if let (Some((col, row)), true) = (c.at, c.visible) {
            let shape = match (c.shape, self.focused) {
                (_, false) | (VtShape::BlockHollow, _) => CursorShape::Hollow,
                (VtShape::Bar, _) => CursorShape::Bar,
                (VtShape::Underline, _) => CursorShape::Underline,
                (VtShape::Block, _) => CursorShape::Block,
            };
            let under = frame.cell(col, row).cloned().unwrap_or_default();
            frame.cursor = Some(FrameCursor {
                col,
                row,
                shape,
                color: c.color.map(to_frame).unwrap_or(theme.cursor),
                text_color: under.bg,
                blinking: c.blinking,
                wide: under.attrs.has(Attrs::WIDE),
            });
        }
        // Predicted keys, drawn over the remote's cells until its echo replaces them.
        // A program that hides the cursor gets the predicted caret only when its own caret
        // (an inverse cell, Claude Code's) is under the overlay: one with no caret, or a caret
        // drawn otherwise, would show one the program never draws. An agent's instant overlay
        // always draws its caret.
        let own_caret = |o: &Overlay| o.cells.iter().any(|p| grid.cell(p.col, p.row).is_some_and(|c| c.inverse));
        if let Some(overlay) = self
            .prediction(predictions, frame.cursor.is_some())
            .filter(|o| o.instant || !o.caret || frame.cursor.is_some() || own_caret(o))
        {
            let underline = self.settings.echo_prediction_underline;
            paint_overlay(&mut frame, &overlay, &theme, underline, |c, r| grid.cell(c, r).is_some_and(|c| c.inverse));
        }
        self.put_selection(&mut frame);
        let vt = self.term.vt();
        let bit = |on: bool, b: u32| if on { b } else { 0 };
        frame.modes |= bit(vt.mouse_tracking(), modes::MOUSE)
            | bit(vt.alt_screen(), modes::ALT_SCREEN)
            | bit(vt.dec_mode(2004), modes::BRACKETED_PASTE)
            | bit(sb.from_bottom() > 0, modes::SCROLLED)
            | bit(vt.kitty_flags() != 0, modes::KITTY_KEYBOARD)
            | self.chrome_modes();
        frame
    }

    /// The selection into `frame`: its range on the whole screen
    /// ([`Frame::sel`], which the canvas paints over the cells), the handles'
    /// marks on the frame's viewport, a bounded preview of its text, the row
    /// ids' base and the last canvas message applied.
    ///
    /// A frame kept for a synchronized redraw keeps the row base of the rows it
    /// shows: rows dropped off the top since it was taken are counted back in
    /// here, so its range names the same text as the terminal's selection.
    fn put_selection(&self, frame: &mut Frame) {
        frame.sel_ack = self.sel_ack;
        frame.marks = SelectionMarks::default();
        frame.sel = None;
        frame.selection_text = String::new();
        let Some(sel) = self.selection.as_ref() else { return };
        let mut text = sel.text_up_to(&self.term, MAX_SELECTION_TEXT + 1);
        if text.len() > MAX_SELECTION_TEXT {
            let mut end = MAX_SELECTION_TEXT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        frame.selection_text = text;
        let (a, b) = sel.range(&self.term);
        let shift = self.row_base - frame.row_base;
        let (a, b) = match (a.row as i64 + shift, b.row as i64 + shift) {
            (_, b_row) if b_row < 0 => return,
            (a_row, b_row) => (if a_row < 0 { Point::new(0, 0) } else { Point::new(a_row as u64, a.col) }, Point::new(b_row as u64, b.col)),
        };
        let (offset, rows) = (frame.scroll.offset, frame.rows as u64);
        let view = |p: Point| -> Option<(u16, u16)> { (p.row >= offset && p.row < offset + rows).then(|| (p.col, (p.row - offset) as u16)) };
        frame.marks = SelectionMarks { start: view(a), end: view(b) };
        frame.sel = Some(((a.row, a.col), (b.row, b.col)));
    }

    /// The matches on one row of the whole screen, as (first column, last
    /// column, is the one the bar is on). Matches are sorted and never overlap.
    fn find_cols(&self, abs: u64, cols: u16) -> Vec<(u16, u16, bool)> {
        let f = &self.find;
        if !f.open || f.matches.is_empty() {
            return Vec::new();
        }
        let first = f.matches.partition_point(|m| m.end.row < abs);
        let mut out = Vec::new();
        for (i, m) in f.matches.iter().enumerate().skip(first) {
            if m.start.row > abs {
                break;
            }
            let a = if m.start.row == abs { m.start.col } else { 0 };
            let b = if m.end.row == abs { m.end.col } else { cols.saturating_sub(1) };
            out.push((a, b, f.current == Some(i)));
        }
        out
    }

    /// The prediction to draw, as the desktop's `predict_over`: none unless
    /// the cursor shows (or the program draws its own caret, which the
    /// overlay then draws too), and none (the prediction dropped) when a cell
    /// it would cover cannot be compared (wide, combining, concealed).
    fn prediction(&mut self, predictions: bool, cursor_shown: bool) -> Option<Overlay> {
        if !predictions || !self.predictor.is_showing() {
            return None;
        }
        let overlay = self.predictor.overlay(&self.predict_context())?;
        if overlay.instant {
            // Checked against the program's frames by the predictor itself, over any cells.
            return Some(overlay);
        }
        if !cursor_shown && !overlay.caret {
            return None;
        }
        if overlay.cells.iter().any(|cell| self.term.prediction_char(cell.col, cell.row).is_none()) {
            self.predictor.invalidate();
            return None;
        }
        Some(overlay)
    }

    #[allow(clippy::too_many_arguments)]
    fn frame_row(
        &self,
        row: &[Cell],
        view_row: u16,
        abs: u64,
        grid: &regina_vt::Grid,
        theme: &Theme,
        selection: Option<(Point, Point)>,
        links: &mut Vec<FrameLink>,
        find_links: bool,
    ) -> Vec<FrameCell> {
        let selected = |col: u16| selection.is_some_and(|(a, b)| a <= Point::new(abs, col) && Point::new(abs, col) <= b);
        let finds = self.find_cols(abs, grid.cols);
        let found = |col: u16| finds.iter().find(|(a, b, _)| *a <= col && col <= *b).map(|(_, _, current)| *current);
        let mut out: Vec<FrameCell> = row
            .iter()
            .enumerate()
            .map(|(col, c)| {
                let col = col as u16;
                let mut fg = to_frame(c.fg.unwrap_or(grid.fg));
                let mut bg = to_frame(c.bg.unwrap_or(grid.bg));
                if c.inverse {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if c.faint {
                    fg = fg.mix(bg, 0.5);
                }
                // The selection is painted over the cells by the canvas (Frame::sel); a find match under it is
                // not coloured, so the selection reads as one.
                if !selected(col)
                    && let Some(current) = found(col)
                {
                    bg = if current { FIND_CURRENT_BG } else { FIND_MATCH_BG };
                    fg = FIND_FG;
                }
                fg = theme.contrasted(fg, bg);
                let mut attrs = Attrs::default();
                attrs.set(Attrs::BOLD, c.bold);
                attrs.set(Attrs::ITALIC, c.italic);
                attrs.set(Attrs::STRIKE, c.strikethrough);
                attrs.set(Attrs::OVERLINE, c.overline);
                attrs.set(Attrs::BLINK, c.blink);
                attrs.set(Attrs::FAINT, c.faint);
                attrs.set(Attrs::WIDE, c.width == Width::Wide);
                attrs.set(Attrs::WIDE_TAIL, c.width == Width::SpacerTail);
                attrs.set_underline(match c.underline_style {
                    Underline::None => 0,
                    Underline::Single => 1,
                    Underline::Double => 2,
                    Underline::Curly => 3,
                    Underline::Dotted => 4,
                    Underline::Dashed => 5,
                });
                let text = if c.invisible || c.width == Width::SpacerTail || c.width == Width::SpacerHead {
                    String::new()
                } else {
                    c.text.clone()
                };
                let mut link = 0;
                if c.hyperlink && find_links
                    && let Some(uri) = self.term.hyperlink_at(col, view_row)
                {
                    link = intern(links, uri, true);
                    attrs.set(Attrs::LINK, true);
                }
                FrameCell { text, fg, bg, underline_color: c.underline_color.map(to_frame).unwrap_or(fg), attrs, link }
            })
            .collect();
        if find_links {
            let texts: Vec<&str> = out.iter().map(|c| c.text.as_str()).collect();
            for (a, b, uri) in urls::find(&texts) {
                if (a..=b).any(|col| out[col as usize].link != 0) {
                    continue;
                }
                let id = intern(links, uri, false);
                for cell in &mut out[a as usize..=b as usize] {
                    cell.link = id;
                    cell.attrs.set(Attrs::LINK, true);
                }
            }
        }
        out
    }
}

fn intern(links: &mut Vec<FrameLink>, uri: String, explicit: bool) -> u16 {
    if let Some(i) = links.iter().position(|l| l.uri == uri && l.explicit == explicit) {
        return i as u16 + 1;
    }
    if links.len() >= u16::MAX as usize - 1 {
        return 0;
    }
    links.push(FrameLink { uri, explicit });
    links.len() as u16
}

fn load_finished(h: &Option<HistoryLoad>) -> bool {
    h.as_ref().is_some_and(HistoryLoad::finished)
}

fn to_frame(c: regina_vt::Rgb) -> Rgb {
    Rgb::new(c.r, c.g, c.b)
}

/// A theme on a terminal: default colours, cursor, the palette, and the cell size.
fn apply_theme(vt: &mut ghostty_vt::Terminal, theme: &Theme, cell: Option<(u32, u32)>) {
    let c = |c: Rgb| [c.r, c.g, c.b];
    vt.set_display(Some(c(theme.fg)), Some(c(theme.bg)), Some(c(theme.cursor)), cell);
    let palette: Vec<[u8; 3]> = theme.palette().iter().map(|p| c(*p)).collect();
    let palette: [[u8; 3]; 256] = palette.try_into().expect("256 colours");
    vt.set_palette(Some(&palette));
}

/// Draws predicted keys over a frame: the live one, or the one kept while a program holds the
/// screen (an agent's instant overlay is drawn over that too, so a key shows in the frame it is
/// typed in whatever the program is redrawing). `inverse(col, row)`: the program's own caret.
fn paint_overlay(frame: &mut Frame, overlay: &Overlay, theme: &Theme, underline: bool, inverse: impl Fn(u16, u16) -> bool) {
    let (cols, rows) = (frame.cols, frame.rows);
    if overlay.scroll && rows > 0 {
        let w = cols as usize;
        frame.cells.drain(..w);
        let blank = FrameCell { fg: theme.fg, bg: theme.bg, underline_color: theme.fg, ..Default::default() };
        frame.cells.extend(std::iter::repeat_n(blank, w));
    }
    for p in &overlay.cells {
        let row = if overlay.scroll { p.row.saturating_sub(1) } else { p.row };
        if p.col >= cols || row >= rows {
            continue;
        }
        let i = row as usize * cols as usize + p.col as usize;
        // A program's own caret (an inverse cell) under a predicted key: the key is
        // drawn plain, the caret moves with the overlay's.
        let inverse = !overlay.scroll && inverse(p.col, row);
        let cell = &mut frame.cells[i];
        let same_cell = !overlay.scroll && !inverse && !cell.attrs.has(Attrs::FAINT) && cell.text.len() == p.ch.len_utf8() && cell.text.starts_with(p.ch);
        if same_cell {
            // Confirmed prefix cell already displays the exact character: preserve its remote
            // styling so reconciliation never flashes colors/attributes when the overlay clears.
            cell.attrs.set(Attrs::PREDICTED, true);
            if underline && p.ch != ' ' {
                cell.attrs.set_underline(1);
            }
        } else {
            if inverse {
                cell.bg = theme.bg;
            }
            cell.text = p.ch.to_string();
            cell.fg = theme.fg;
            cell.underline_color = theme.fg;
            cell.link = 0;
            let mut attrs = Attrs::default();
            attrs.set(Attrs::PREDICTED, true);
            if underline && p.ch != ' ' {
                attrs.set_underline(1);
            }
            cell.attrs = attrs;
        }
    }
    if overlay.caret && frame.cursor.is_none() {
        // The program draws its own caret (Claude Code's inverse cell), or hides its cursor
        // while it redraws: the overlay draws one.
        let (col, row) = overlay.cursor;
        if col < cols && row < rows {
            let cell = &mut frame.cells[row as usize * cols as usize + col as usize];
            cell.fg = theme.bg;
            cell.bg = theme.fg;
            // As the program's inverse cell has it (its underline colour follows the swapped
            // foreground): the program's caret, when its echo comes, is the same cell.
            cell.underline_color = theme.bg;
        }
    }
    if let Some(cur) = frame.cursor.as_mut() {
        cur.col = overlay.cursor.0.min(cols.saturating_sub(1));
        cur.row = overlay.cursor.1.min(rows.saturating_sub(1));
        let under = frame.cells[cur.row as usize * cols as usize + cur.col as usize].clone();
        cur.text_color = under.bg;
        cur.wide = under.attrs.has(Attrs::WIDE);
    }
    frame.modes |= modes::PREDICTING;
}

/// Scans `bytes` for DECSET/DECRST sequences that include mode 2026 (both standalone
/// `ESC [ ? 2026 h` / `l` and combined parameter lists like `ESC [ ? 25 ; 2026 h`).
/// Returns `(first_on, last_on, last_off)` byte offsets of the leading `ESC`.
fn find_sync_markers(bytes: &[u8]) -> (Option<usize>, Option<usize>, Option<usize>) {
    let (mut first_on, mut last_on, mut last_off) = (None, None, None);
    let len = bytes.len();
    let mut i = 0;
    while i + 3 < len {
        let Some(rel) = bytes[i..].iter().position(|&b| b == 0x1b) else { break };
        let esc = i + rel;
        if esc + 3 >= len {
            break;
        }
        if bytes[esc + 1] != b'[' || bytes[esc + 2] != b'?' {
            i = esc + 1;
            continue;
        }
        let mut j = esc + 3;
        let mut cur: u32 = 0;
        let mut has_digit = false;
        let mut has_2026 = false;
        while j < len {
            let b = bytes[j];
            if b.is_ascii_digit() {
                cur = cur.saturating_mul(10).saturating_add((b - b'0') as u32);
                has_digit = true;
                j += 1;
            } else if b == b';' {
                if has_digit && cur == u32::from(SYNC_OUTPUT) {
                    has_2026 = true;
                }
                cur = 0;
                has_digit = false;
                j += 1;
            } else {
                break;
            }
        }
        if j < len {
            if has_digit && cur == u32::from(SYNC_OUTPUT) {
                has_2026 = true;
            }
            if has_2026 {
                match bytes[j] {
                    b'h' => {
                        first_on.get_or_insert(esc);
                        last_on = Some(esc);
                    }
                    b'l' => {
                        last_off = Some(esc);
                    }
                    _ => {}
                }
            }
            i = j + 1;
        } else {
            break;
        }
    }
    (first_on, last_on, last_off)
}

/// Whether `bytes` contains an Erase in Display sequence (`CSI J`, `CSI 0 J`, or `CSI 2 J`)
/// that can clear the visible viewport.
fn contains_erase_display(bytes: &[u8]) -> bool {
    bytes.windows(3).any(|w| w == b"\x1b[J")
        || bytes.windows(4).any(|w| w == b"\x1b[0J" || w == b"\x1b[2J")
}

/// Whether `frame` has no visible text or styled cell backgrounds (a blank screen).
fn frame_is_blank(frame: &Frame) -> bool {
    frame.cells.iter().all(|c| c.text.trim().is_empty() && c.bg == frame.bg)
}
