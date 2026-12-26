//! The terminal screen's sources: one `TerminalSession` (regina-terminal)
//! per open terminal, the frame its canvas draws, and the mutations the
//! canvas, the input field and the accessory bar send.
//!
//! - `terminalFrame(key)`: a `TermFrame` record, the encoded frame the
//!   canvas binds (`canvas surface=terminal(frame=...)`) with the title,
//!   the selected text, the accessory bar's latches and the session's state.
//! - `terminalMessage(key, text)`: a canvas message (`message=`), regina-frame's `Msg`.
//! - `terminalField(key, value, composing)`: the soft keyboard's field changed.
//! - `terminalAccessory(key, name)`: an accessory bar key (`esc`, `ctrl`, `up`, `|`...).
//! - `terminalPaste(key, text)`: the clipboard's text, pasted.
//!
//! Each mutation answers the new `TermFrame`, so the view needs no second
//! round trip. Sessions are kept in a process-wide registry: the connection
//! (regina-client, through `TerminalSession`'s `Link`) attaches one with
//! [`attach`] and feeds it with [`ingest`]. A key nothing attached opens a
//! local preview terminal ([`Loopback`]) that answers what is typed as a
//! line-editing shell would echo it, so the screen works before a host is
//! paired and in the build machine's tests.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use regina_terminal::regina_frame::Msg;
use regina_terminal::regina_frame::frame::modes;
use regina_terminal::regina_frame::perf;
use regina_terminal::{Link, LinkDown, Settings, StreamEvent, TerminalSession};

pub mod sync;
pub use sync::enqueue;

/// A connection a session can run on: any `Link`, sendable to the client's thread.
pub type BoxedLink = Box<dyn Link + Send>;

/// The local preview: typed bytes come back as a terminal would draw them
/// (printable characters echoed, Backspace erasing, Enter a new prompt),
/// queued as output for the next frame.
#[derive(Default)]
pub struct Loopback {
    out: Vec<u8>,
    line: Vec<char>,
}

/// The preview's prompt.
pub const PREVIEW_PROMPT: &str = "\x1b[32mregina\x1b[0m:\x1b[34m~\x1b[0m$ ";

impl Loopback {
    fn greeting() -> Vec<u8> {
        let mut v = b"\x1b[1mRegina\x1b[0m local preview: pair a host to open its terminals.\r\n".to_vec();
        v.extend(PREVIEW_PROMPT.as_bytes());
        v
    }

    fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }
}

impl Link for Loopback {
    fn supports_echo(&self) -> bool {
        false
    }
    fn send_input(&mut self, bytes: &[u8]) -> Result<u64, LinkDown> {
        for ch in String::from_utf8_lossy(bytes).chars() {
            match ch {
                '\r' | '\n' => {
                    let line: String = self.line.drain(..).collect();
                    self.out.extend(b"\r\n");
                    if !line.trim().is_empty() {
                        self.out.extend(format!("{}: not connected to a host\r\n", line.trim()).as_bytes());
                    }
                    self.out.extend(PREVIEW_PROMPT.as_bytes());
                }
                '\x7f' | '\x08' => {
                    if self.line.pop().is_some() {
                        self.out.extend(b"\x08 \x08");
                    }
                }
                '\x03' => {
                    self.line.clear();
                    self.out.extend(b"^C\r\n");
                    self.out.extend(PREVIEW_PROMPT.as_bytes());
                }
                c if !c.is_control() => {
                    self.line.push(c);
                    self.out.extend(c.to_string().as_bytes());
                }
                _ => {}
            }
        }
        Ok(0)
    }
    fn send_automatic(&mut self, _bytes: &[u8]) {}
    fn resize(&mut self, _cols: u16, _rows: u16) {}
    fn focus(&mut self, _focused: bool) {}
}

enum Conn {
    Preview,
    /// A connection's attachment; the tag names the connection (0: any).
    Remote(u64),
    /// The screens' backend (regina-app's AppCore): see [`mirror`].
    Core { sent: std::sync::Arc<Mutex<Vec<ToCore>>>, painted: Vec<u8> },
    /// A paired host's terminal, before the canvas reported its size (the
    /// attach goes to the real link as soon as it does).
    Waiting,
}

/// What a mirrored session sends the screens' backend, taken with [`take`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToCore {
    /// Typed input, keys and pastes, encoded by libghostty for the terminal's modes.
    Input(Vec<u8>),
    /// The canvas's grid changed size.
    Resize(u16, u16),
}

/// The link of a mirrored session: everything it sends is queued for the
/// backend. No `PTY_STATE` comes through AppCore yet, so echo prediction
/// does not run on it (`supports_echo` is false), and the viewer's automatic
/// replies (cursor reports, device attributes) are not passed on: a backend
/// that draws its own screen runs no program that asked for them.
struct CoreLink(std::sync::Arc<Mutex<Vec<ToCore>>>);

impl CoreLink {
    fn push(&self, op: ToCore) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(op);
    }
}

impl Link for CoreLink {
    fn supports_echo(&self) -> bool {
        false
    }
    fn send_input(&mut self, bytes: &[u8]) -> Result<u64, LinkDown> {
        self.push(ToCore::Input(bytes.to_vec()));
        Ok(0)
    }
    fn send_automatic(&mut self, _bytes: &[u8]) {}
    fn resize(&mut self, cols: u16, rows: u16) {
        self.push(ToCore::Resize(cols, rows));
    }
    fn focus(&mut self, _focused: bool) {}
}

/// Encoded frame cached on [`Entry`] for a given [`TerminalSession::generation`], so
/// repeated `terminalFrame` / `paneFrames` queries while the terminal is unchanged do not
/// re-walk libghostty's cell grid or re-encode the frame on the UI thread.
struct CachedFrame {
    generation: u64,
    cols: u16,
    rows: u16,
    encoded: String,
    selection: String,
    modes: u32,
    shown: usize,
}

struct Entry {
    session: TerminalSession<BoxedLink>,
    conn: Conn,
    /// The grid size the session last had (what the canvas reported).
    size: (u16, u16),
    /// The canvas reported its size (so an attach can use it).
    reported: bool,
    /// Text a program put on the clipboard (OSC 52) that the data crate could not copy itself: the next view carries it.
    pending_copy: Option<String>,
    /// A confirmed file path waiting to open in the app's file browser after an asynchronous core answer:
    /// kept briefly (like `NOTICE`) until the browser opens and clears it (`clear_pending_browse`), so a
    /// concurrent `terminalFrame` refresh (keyboard resize, streaming output) never drops it before the
    /// view's `browseShow` task fires.
    pending_browse: Option<(Instant, String)>,
    /// Attached before it was opened ([`attach_warm`]), and not opened since.
    warm: bool,
    /// A warm session tells the core it is not focused once its attachment is up (its first stream
    /// event): the core drains focused streams first, so terminals nobody looks at never compete
    /// with the one on screen, and a program that asked for focus events hears the truth.
    blur_pending: bool,
    /// This session's number in the stream's queue ([`sync::open`]): output queued for a session this
    /// one replaced is never applied to it.
    epoch: u64,
    /// The last input [`path_queries`] saw, and the view's time at the first tick that saw it.
    typed: Option<(Instant, f64)>,
    /// Last encoded frame for `session.generation()`.
    cached: Option<CachedFrame>,
}

impl Entry {
    /// Whether a program's OSC 52 clipboard write on `key` may touch the OS clipboard.
    /// Only the currently focused, visible, non-warm session may write to the clipboard;
    /// background, unfocused, warm, or hidden sessions must never overwrite it.
    pub(super) fn may_write_clipboard(&self, key: &str, allowed: bool) -> bool {
        allowed && !self.warm && !self.blur_pending && self.session.is_focused() && sync::is_visible(key)
    }
}

/// A `Loopback` behind the session's boxed link, its output read back after each call.
struct Shared(std::sync::Arc<Mutex<Loopback>>);

impl Link for Shared {
    fn supports_echo(&self) -> bool {
        false
    }
    fn send_input(&mut self, bytes: &[u8]) -> Result<u64, LinkDown> {
        loopback(&self.0).send_input(bytes)
    }
    fn send_automatic(&mut self, _bytes: &[u8]) {}
    fn resize(&mut self, _cols: u16, _rows: u16) {}
    fn focus(&mut self, _focused: bool) {}
}

struct Registry {
    sessions: HashMap<String, Entry>,
    previews: HashMap<String, std::sync::Arc<Mutex<Loopback>>>,
    /// What the sessions run with: `plain` and settings.json's colours and contrast over it.
    settings: Settings,
    /// What [`set_settings`] last gave, before settings.json.
    plain: Settings,
    behaviour: Behaviour,
    /// When settings.json was last read (at most once a second).
    behaviour_read: Option<Instant>,
    /// The id of the app theme the canvases were last given ([`set_theme`]).
    theme_id: String,
    /// The terminals drawn in a theme of their own (a tab's, its space's or its host's, [`set_key_theme`]):
    /// the theme's id and its colours, over the app's theme.
    key_themes: HashMap<String, (String, regina_terminal::regina_frame::Theme)>,
}

/// What settings.json says about terminals: the settings behind the selection and clipboard.
#[derive(Clone, Debug, PartialEq)]
struct Behaviour {
    /// A mouse selection goes to the clipboard when the button is released.
    copy_on_select: bool,
    /// A program (OSC 52) may put text on the clipboard.
    clipboard_write: bool,
    /// The minimum contrast ratio of text (1: off).
    contrast: f32,
    /// The selection's colour (`colors.selection`), else the theme's.
    selection: Option<regina_terminal::regina_frame::Rgb>,
    /// `echo_prediction` and `prediction_mode` (docs/instant-typing.md).
    echo_prediction: bool,
    prediction_mode: regina_terminal::PredictionMode,
    /// `prediction_settle_ms`: the settle window of an agent's input executed in the client.
    prediction_settle: std::time::Duration,
    /// `typing_trace` (`off`, `on`, `marker`), its label and whether it keeps text (docs/typing-trace.md).
    trace: (String, String, bool),
}

impl Default for Behaviour {
    fn default() -> Self {
        Behaviour {
            copy_on_select: true,
            clipboard_write: true,
            contrast: 1.0,
            selection: None,
            echo_prediction: true,
            prediction_mode: regina_terminal::PredictionMode::default(),
            prediction_settle: regina_terminal::Settings::default().prediction_settle,
            trace: ("off".into(), String::new(), false),
        }
    }
}

/// Whether settings.json is read at all (`REGINA_SETTINGS_FILE=off`: the screens' own test run leaves it alone).
fn file_on() -> bool {
    std::env::var("REGINA_SETTINGS_FILE").map_or(true, |v| v != "off")
}

/// Reads settings.json when it was last read over a second ago, and gives every session its colours and
/// contrast. Cheap enough for every call: one stat-sized read a second.
fn refresh_behaviour(r: &mut Registry) {
    let now = Instant::now();
    if r.behaviour_read.is_some_and(|t| now.saturating_duration_since(t) < std::time::Duration::from_secs(1)) {
        return;
    }
    r.behaviour_read = Some(now);
    let next = if file_on() {
        let dir = regina_app::settings_file::app_dir();
        let loaded = regina_app::settings_file::load(&dir);
        Behaviour {
            copy_on_select: loaded.prefs.copy_on_select,
            clipboard_write: loaded.prefs.clipboard_write,
            contrast: loaded.prefs.minimum_contrast as f32,
            selection: regina_app::settings_file::color_override(&dir, "selection")
                .map(|(r, g, b)| regina_terminal::regina_frame::Rgb::new(r, g, b)),
            echo_prediction: loaded.prefs.echo_prediction,
            prediction_mode: regina_app::settings_file::prediction_mode(&dir)
                .and_then(|m| regina_terminal::PredictionMode::parse(&m))
                .unwrap_or_default(),
            prediction_settle: regina_app::settings_file::prediction_settle_ms(&dir)
                .map_or(regina_terminal::Settings::default().prediction_settle, std::time::Duration::from_millis),
            trace: regina_app::settings_file::typing_trace(&dir),
        }
    } else {
        Behaviour::default()
    };
    if next == r.behaviour {
        return;
    }
    r.behaviour = next;
    apply_behaviour(r);
}

/// Starts, stops or arms a session's typing trace as settings.json says, into the app folder's `traces`.
fn apply_trace(session: &mut TerminalSession<BoxedLink>, (mode, label, text): &(String, String, bool)) {
    let dir = regina_app::settings_file::app_dir().join("traces");
    let now = Instant::now();
    match mode.as_str() {
        "on" if !session.tracing() && !session.trace_spent() => {
            session.arm_trace(None);
            let _ = session.start_trace(&dir, regina_terminal::trace::TraceOptions { label: label.clone(), text: *text }, now);
        }
        "marker" => session.arm_trace(Some((dir, *text))),
        "on" => {}
        _ => session.trace_off(now),
    }
}

fn apply_behaviour(r: &mut Registry) {
    let mut settings = r.plain.clone();
    settings.theme.minimum_contrast = r.behaviour.contrast;
    settings.echo_prediction = r.behaviour.echo_prediction;
    settings.prediction_mode = r.behaviour.prediction_mode;
    settings.prediction_settle = r.behaviour.prediction_settle;
    if let Some(selection) = r.behaviour.selection {
        settings.theme.selection = selection;
    }
    r.settings = settings;
    let keys: Vec<String> = r.sessions.keys().cloned().collect();
    for key in keys {
        let s = settings_for(r, &key);
        if let Some(e) = r.sessions.get_mut(&key) {
            e.session.set_settings(s);
            apply_trace(&mut e.session, &r.behaviour.trace);
        }
    }
}

/// What `key`'s session runs with: the app's settings, in the key's own theme when it has one.
fn settings_for(r: &Registry, key: &str) -> Settings {
    let mut s = r.settings.clone();
    if let Some((_, theme)) = r.key_themes.get(key) {
        let mut t = theme.clone();
        t.minimum_contrast = r.behaviour.contrast;
        if let Some(selection) = r.behaviour.selection {
            t.selection = selection;
        }
        s.theme = t;
    }
    s
}

/// The time the sessions are given (key times, output times, settle windows, the pause typing must
/// make): now, or the time a test set ([`set_clock`]).
fn clock() -> Instant {
    CLOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).unwrap_or_else(Instant::now)
}

static CLOCK: Mutex<Option<Instant>> = Mutex::new(None);

/// Gives the sessions this time instead of the real one (`None`: the real one again): a test that
/// simulates when things happen (`tests/typing_priority.rs`).
#[doc(hidden)]
pub fn set_clock(at: Option<Instant>) {
    *CLOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = at;
}

/// The sessions, for the thread that draws typing (the app's data source, every answer): ahead of the
/// server's sync work, which lets go of them whenever this is waiting ([`sync`]).
fn registry() -> std::sync::MutexGuard<'static, Registry> {
    sync::after_sync_turn();
    sync::WAITING.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let r = registry_lock();
    sync::WAITING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    r
}

fn registry_lock() -> std::sync::MutexGuard<'static, Registry> {
    static R: std::sync::OnceLock<Mutex<Registry>> = std::sync::OnceLock::new();
    let r = R.get_or_init(|| Mutex::new(Registry {
        sessions: HashMap::new(),
        previews: HashMap::new(),
        settings: Settings::default(),
        plain: Settings::default(),
        behaviour: Behaviour::default(),
        behaviour_read: None,
        theme_id: String::new(),
        key_themes: HashMap::new(),
    }));
    // A panic in one call must not take every terminal down with it.
    r.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A preview's loopback, locked (it holds only typed text and its echo).
fn loopback(lb: &Mutex<Loopback>) -> std::sync::MutexGuard<'_, Loopback> {
    lb.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Attaches `key` to a connection: the session the canvas draws from now on.
pub fn attach(key: &str, cols: u16, rows: u16, link: BoxedLink) -> Result<(), String> {
    attach_on(key, cols, rows, link, 0)
}

/// [`attach`], on the connection `tag` names ([`connection`] answers it later).
pub fn attach_on(key: &str, cols: u16, rows: u16, link: BoxedLink, tag: u64) -> Result<(), String> {
    perf::mark("data.attach", || format!("{key} {cols}x{rows}"));
    let mut r = registry();
    let settings = settings_for(&r, key);
    let mut session = TerminalSession::new(cols, rows, link, settings).map_err(|e| e.to_string())?;
    // Its stream is applied off the thread that draws typing ([`sync`]): the work that reads the
    // whole scrollback (history put in above it, find's rescans) runs there too.
    session.set_background(true);
    apply_trace(&mut session, &r.behaviour.trace);
    r.previews.remove(key);
    r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Remote(tag), size: (cols, rows), reported: true, pending_copy: None, pending_browse: None, warm: false, blur_pending: false, epoch: sync::open(key), typed: None, cached: None });
    Ok(())
}

/// [`attach_on`] for a terminal nobody opened yet: [`take_warm`] says, once, that it was.
pub fn attach_warm(key: &str, cols: u16, rows: u16, link: BoxedLink, tag: u64) -> Result<(), String> {
    attach_on(key, cols, rows, link, tag)?;
    if let Some(e) = registry().sessions.get_mut(key) {
        e.warm = true;
        e.blur_pending = true;
    }
    Ok(())
}

/// The sessions attached before they were opened and not opened since.
pub fn warm_keys() -> Vec<String> {
    registry().sessions.iter().filter(|(_, e)| e.warm).map(|(k, _)| k.clone()).collect()
}

/// Whether `key` was attached before it was opened, and is being opened now: its size, once.
pub fn take_warm(key: &str) -> Option<(u16, u16)> {
    let mut r = registry();
    let e = r.sessions.get_mut(key)?;
    if !std::mem::take(&mut e.warm) {
        return None;
    }
    // Shown now: focused again (a no-op when the blur was not sent yet).
    e.blur_pending = false;
    e.session.focus(true);
    // On screen again (W7a): a hidden viewer never takes the size, even when typed in, and the canvas
    // that opened it may say nothing until its first frame. Its own VIEW follows and wins.
    if e.session.view_state() == Some(regina_terminal::regina_frame::msg::view::HIDDEN) {
        e.session.view(regina_terminal::regina_frame::msg::view::VISIBLE);
    }
    Some(e.size)
}

/// Puts `key` on the screens' backend (AppCore, Demo Mode's mock or a paired
/// host): its session draws what [`paint`] gives it, and what it sends waits
/// in [`take`]. A key already mirrored, or attached to a connection, is left
/// as it is; a preview is replaced.
pub fn mirror(key: &str, cols: u16, rows: u16) -> Result<(), String> {
    let mut r = registry();
    if r.sessions.get(key).is_some_and(|e| !matches!(e.conn, Conn::Preview)) {
        return Ok(());
    }
    let settings = settings_for(&r, key);
    let sent = std::sync::Arc::new(Mutex::new(Vec::new()));
    let link: BoxedLink = Box::new(CoreLink(sent.clone()));
    let session = TerminalSession::new(cols, rows, link, settings).map_err(|e| e.to_string())?;
    r.previews.remove(key);
    r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Core { sent, painted: Vec::new() }, size: (cols, rows), reported: true, pending_copy: None, pending_browse: None, warm: false, blur_pending: false, epoch: sync::open(key), typed: None, cached: None });
    Ok(())
}

/// Repaints a mirrored `key` with `vt` (the backend's screen as VT, from
/// scratch) when it differs from the last paint. Answers whether it did.
pub fn paint(key: &str, vt: &[u8]) -> bool {
    let mut r = registry();
    let Some(e) = r.sessions.get_mut(key) else { return false };
    let Conn::Core { painted, .. } = &mut e.conn else { return false };
    if painted.as_slice() == vt {
        return false;
    }
    *painted = vt.to_vec();
    e.session.ingest(StreamEvent::Data(vt.to_vec()), Instant::now());
    true
}

/// What a mirrored `key`'s session sent since the last call, in order.
pub fn take(key: &str) -> Vec<ToCore> {
    let r = registry();
    match r.sessions.get(key).map(|e| &e.conn) {
        Some(Conn::Core { sent, .. }) => std::mem::take(&mut *sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner)),
        _ => Vec::new(),
    }
}

/// One frame of `key`'s attach stream, applied now, on the calling thread. The app queues its streams
/// instead ([`enqueue`]): they are applied off the thread that draws typing.
pub fn ingest(key: &str, event: StreamEvent) {
    let mut r = registry();
    refresh_behaviour(&mut r);
    let allowed = r.behaviour.clipboard_write;
    if let Some(e) = r.sessions.get_mut(key) {
        if perf::on() {
            let what = match &event {
                StreamEvent::Data(b) => format!("data {}", b.len()),
                StreamEvent::History { lines, vt, .. } => format!("history {lines} lines {} bytes", vt.len()),
                StreamEvent::HistoryEnd { lines } => format!("history-end {lines}"),
                StreamEvent::Ready { lines } => format!("ready {lines:?}"),
                other => format!("{:?}", std::mem::discriminant(other)),
            };
            perf::mark("data.ingest", || format!("{key} {what}"));
        }
        e.session.ingest(event, clock());
        // A session whose history is put in off the drawing thread: here, at once.
        if let Some(job) = e.session.take_history_job_now() {
            e.session.apply_history(job.build());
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
            if e.may_write_clipboard(key, allowed) && !crate::clipboard::copy(&text) {
                e.pending_copy = Some(text);
            }
        }
    }
}

/// A `terminal.complete` answer for `key`'s Tab prediction.
#[allow(dead_code)] // for the connection (regina-client), not the view
pub fn listing(key: &str, dir: String, generation: u64, answer: Option<&regina_terminal::serde_json::Value>) {
    if let Some(e) = registry().sessions.get_mut(key) {
        e.session.listing(dir, generation, answer);
    }
}

/// Closes `key`'s session.
pub fn detach(key: &str) {
    let mut r = registry();
    r.sessions.remove(key);
    r.previews.remove(key);
    sync::close(key);
}

/// The app's theme as the canvas's: the colours of a theme picked in Themes, a file of themes/ or the light/dark pair, hex
/// strings turned into the frame's own. The default theme keeps the canvas's graphite, as before.
fn frame_theme(t: &regina_app::themes::TerminalTheme) -> regina_terminal::regina_frame::Theme {
    use regina_terminal::regina_frame::Rgb;
    let rgb = |s: &str| {
        let h = s.trim_start_matches('#');
        let n = u32::from_str_radix(h, 16).unwrap_or(0);
        Rgb::new((n >> 16) as u8, (n >> 8) as u8, n as u8)
    };
    let mut ansi = [Rgb::new(0, 0, 0); 16];
    for (i, c) in t.palette.iter().enumerate() {
        ansi[i] = rgb(c);
    }
    regina_terminal::regina_frame::Theme { name: t.id, bg: rgb(&t.bg), fg: rgb(&t.fg), selection: rgb(&t.selection), cursor: rgb(&t.cursor), ansi, minimum_contrast: 1.0 }
}

/// The theme every canvas draws with (the app's theme now; a change reaches the sessions at once).
pub fn set_theme(theme: &regina_app::themes::TerminalTheme) {
    let mut r = registry();
    if r.theme_id == theme.id {
        return;
    }
    r.theme_id = theme.id.to_string();
    r.plain.theme = if theme.id == regina_app::themes::DEFAULT { regina_terminal::regina_frame::theme::GRAPHITE.clone() } else { frame_theme(theme) };
    apply_behaviour(&mut r);
}

/// The theme `key` is drawn in when it is not the app's (a tab's, its space's or its host's): `None` puts it
/// back on the app's theme. A change reaches its session at once; the same theme again does nothing.
pub fn set_key_theme(key: &str, theme: Option<&regina_app::themes::TerminalTheme>) {
    let mut r = registry();
    let now = r.key_themes.get(key).map(|(id, _)| id.clone());
    let want = theme.map(|t| t.id.to_string());
    if now == want {
        return;
    }
    match theme {
        Some(t) => {
            let frame = if t.id == regina_app::themes::DEFAULT { regina_terminal::regina_frame::theme::GRAPHITE.clone() } else { frame_theme(t) };
            r.key_themes.insert(key.to_string(), (t.id.to_string(), frame));
        }
        None => {
            r.key_themes.remove(key);
        }
    }
    let s = settings_for(&r, key);
    if let Some(e) = r.sessions.get_mut(key) {
        e.session.set_settings(s);
    }
}

/// New settings for every session (theme, prediction).
#[allow(dead_code)] // for the settings screen
pub fn set_settings(settings: Settings) {
    let mut r = registry();
    r.plain = settings;
    apply_behaviour(&mut r);
}

/// Whether a mouse selection is copied when the button is released, and whether a program may write the clipboard.
fn behaviour() -> Behaviour {
    let mut r = registry();
    refresh_behaviour(&mut r);
    r.behaviour.clone()
}

/// What the terminal screen shows of a session.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    /// The encoded frame.
    pub frame: String,
    /// The program's title.
    pub title: String,
    /// The selected text (the Copy button).
    pub selection: String,
    /// The terminal ended (why), or the line is lost ("offline").
    pub ended: String,
    /// The accessory bar's Ctrl and Alt latches.
    pub ctrl: bool,
    /// Alt.
    pub alt: bool,
    /// The bar's Shift is latched, and whether it is locked (a second tap).
    pub shift: bool,
    /// Shift is locked until tapped again.
    pub shift_lock: bool,
    /// Echo prediction is drawing keys ahead.
    pub predicting: bool,
    /// The local preview, not a host's terminal.
    pub preview: bool,
    /// Bumps with every change.
    pub generation: f64,
    /// What the view writes back into the input field (regina-terminal's
    /// `field`): a stock of sentinels, or "" while an input method composes.
    pub reset: String,
    /// What the view must put back into the input field with a command
    /// (`setRangeText`) because it holds no sentinel at all: a phone whose
    /// value write-back never lands leaves it empty after the last Backspace,
    /// and an empty field gives the keyboard nothing to delete. "" when the
    /// field holds something.
    pub restock: String,
    /// Text the view must put on the clipboard itself (`copyText`): a copy
    /// chord or the Copy menu on a host whose clipboard is Exact's own. ""
    /// when nothing is to be copied, or the data crate already did it
    /// (`clipboard.rs`, the Linux desktop).
    pub copy: String,
    /// The find bar (regina-terminal's `FindState`): open, its query and flags, the matches and the one the bar is on, or why the query cannot be searched.
    pub find_open: bool,
    /// The query.
    pub find_text: String,
    /// Case sensitive.
    pub find_case: bool,
    /// A regular expression.
    pub find_regex: bool,
    /// Matches found.
    pub find_total: f64,
    /// The current match, from 1 (0: none).
    pub find_index: f64,
    /// Why the query cannot be searched.
    pub find_error: String,
    /// The link under the last secondary click ("" when none): the context menu's Open Link.
    pub ctx_link: String,
    /// What a paste, drop or download wants said, for a few seconds after (a toast).
    pub notice: String,
    /// The program asked for the mouse (a secondary click is its own, unless Shift is held).
    pub mouse: bool,
    /// A confirmed file path to open in the app's own file browser (docs/file-manager.md): its absolute path,
    /// with a `/` at the end for a folder; "" when none.
    pub browse: String,
}

fn with<T>(key: &str, f: impl FnOnce(&mut TerminalSession<BoxedLink>, Instant) -> T) -> Result<(T, View), String> {
    let started = perf::on().then(Instant::now);
    let mut r = registry();
    refresh_behaviour(&mut r);
    if !r.sessions.contains_key(key) {
        // Nothing attached this key: the local preview.
        let lb = std::sync::Arc::new(Mutex::new(Loopback::default()));
        let settings = settings_for(&r, key);
        let link: BoxedLink = Box::new(Shared(lb.clone()));
        let mut session = TerminalSession::new(80, 24, link, settings).map_err(|e| e.to_string())?;
        session.ingest(StreamEvent::Data(Loopback::greeting()), Instant::now());
        r.previews.insert(key.to_string(), lb);
        r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Preview, size: (80, 24), reported: false, pending_copy: None, pending_browse: None, warm: false, blur_pending: false, epoch: sync::open(key), typed: None, cached: None });
    }
    let preview = r.previews.get(key).cloned();
    let entry = r.sessions.get_mut(key).unwrap();
    let now = clock();
    // Keys typed before the attachment was up (its answer was on its way) go
    // out as soon as it takes them, ahead of anything typed now.
    entry.session.flush_input();
    let out = f(&mut entry.session, now);
    // The preview's echo, drawn at once.
    if let Some(lb) = preview {
        let bytes = loopback(&lb).take();
        if !bytes.is_empty() {
            entry.session.ingest(StreamEvent::Data(bytes), now);
        }
    }
    entry.session.tick(now);
    let s = &mut entry.session;
    // What the session wants said (a paste refused as too long, input lost offline): the view's toast.
    if let Some(n) = s.take_notice() {
        set_notice(&n);
    }
    let fs = s.find_state();
    let copy_pending = std::mem::take(&mut entry.pending_copy).unwrap_or_default();
    let browse_pending = match entry.pending_browse.as_ref() {
        Some((at, target)) if at.elapsed() < std::time::Duration::from_secs(2) => target.clone(),
        _ => {
            entry.pending_browse = None;
            String::new()
        }
    };
    let generation = s.generation();
    let cached = match entry.cached.as_ref() {
        Some(c) if c.generation == generation => c,
        _ => {
            let frame = s.frame();
            let shown = if started.is_some() {
                frame.cells.iter().filter(|c| !c.text.trim().is_empty()).count()
            } else {
                0
            };
            entry.cached = Some(CachedFrame {
                generation,
                cols: frame.cols,
                rows: frame.rows,
                encoded: frame.encode(),
                selection: frame.selection_text,
                modes: frame.modes,
                shown,
            });
            entry.cached.as_ref().expect("just inserted")
        }
    };
    entry.size = (cached.cols, cached.rows);
    let mode = |bit: u32| cached.modes & bit != 0;
    let view = View {
        frame: cached.encoded.clone(),
        title: s.title().to_string(),
        selection: cached.selection.clone(),
        ended: match (s.ended(), s.offline()) {
            (Some(why), _) => why.to_string(),
            (None, true) => "offline".into(),
            _ => String::new(),
        },
        ctrl: mode(modes::CTRL),
        alt: mode(modes::ALT),
        shift: mode(modes::SHIFT),
        shift_lock: mode(modes::SHIFT_LOCKED),
        predicting: mode(modes::PREDICTING),
        preview: matches!(entry.conn, Conn::Preview),
        generation: generation as f64,
        reset: s.field_reset().unwrap_or_default(),
        restock: s.field_restock().unwrap_or_default(),
        copy: copy_pending,
        find_open: fs.open,
        find_text: fs.text,
        find_case: fs.case_sensitive,
        find_regex: fs.regex,
        find_total: fs.total as f64,
        find_index: fs.index as f64,
        find_error: fs.error,
        ctx_link: s.context_link().to_string(),
        notice: notice(),
        mouse: mode(modes::MOUSE),
        browse: browse_pending,
    };
    if let Some(t0) = started {
        let (cols, rows, shown) = (cached.cols, cached.rows, cached.shown);
        perf::mark("data.frame", || {
            format!("{key} {cols}x{rows} gen={} bytes={} shown={shown} {:.2}ms", view.generation, view.frame.len(), t0.elapsed().as_secs_f64() * 1000.0)
        });
    }
    Ok((out, view))
}

/// Puts `key` on a paired host's terminal before the canvas reported its
/// size: an empty session whose typing goes nowhere until [`attach`] gives it
/// the connection. A key already attached or mirrored is left as it is.
pub fn waiting(key: &str) -> Result<(), String> {
    let mut r = registry();
    if r.sessions.get(key).is_some_and(|e| !matches!(e.conn, Conn::Preview)) {
        return Ok(());
    }
    let settings = settings_for(&r, key);
    perf::mark("data.waiting", || key.to_string());
    let session = TerminalSession::new(80, 24, Box::new(NullLink) as BoxedLink, settings).map_err(|e| e.to_string())?;
    r.previews.remove(key);
    r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Waiting, size: (80, 24), reported: false, pending_copy: None, pending_browse: None, warm: false, blur_pending: false, epoch: sync::open(key), typed: None, cached: None });
    Ok(())
}

/// The link of a session that is waiting for its connection: nothing is sent
/// and nothing arrives.
struct NullLink;

impl Link for NullLink {
    fn supports_echo(&self) -> bool {
        false
    }
    fn send_input(&mut self, _bytes: &[u8]) -> Result<u64, LinkDown> {
        Ok(0)
    }
    fn send_automatic(&mut self, _bytes: &[u8]) {}
    fn resize(&mut self, _cols: u16, _rows: u16) {}
    fn focus(&mut self, _focused: bool) {}
}

/// The grid size `key`'s canvas reported. `None` until it does (no session,
/// or none that the canvas has sized yet).
pub fn size(key: &str) -> Option<(u16, u16)> {
    registry().sessions.get(key).filter(|e| e.reported).map(|e| e.size)
}

/// The grid size a canvas last reported, whichever terminal it showed: what a terminal opened
/// next attaches at straight away. One window shows its terminals at one size, so waiting for
/// the new canvas's own report cost a round trip through the view (about 120 ms) on every first
/// open, and a canvas that is kept while its terminal changes tells none at all. A canvas of
/// another size says so (its size, or the frame it is given not fitting it) and the session
/// follows.
static LAST_SIZE: Mutex<Option<(u16, u16)>> = Mutex::new(None);

pub fn last_size() -> Option<(u16, u16)> {
    *LAST_SIZE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How many sessions are attached to a connection (opened or warm).
pub fn attached_count() -> usize {
    registry().sessions.values().filter(|e| matches!(e.conn, Conn::Remote(_))).count()
}

/// Whether `key` has no connection yet: no session, the local preview, or a
/// session waiting for its attach.
pub fn is_local(key: &str) -> bool {
    match registry().sessions.get(key) {
        None => true,
        Some(e) => matches!(e.conn, Conn::Preview | Conn::Waiting),
    }
}

/// The connection `key`'s session is attached on ([`attach_on`]'s tag), or
/// `None` when it is not attached to one.
pub fn connection(key: &str) -> Option<u64> {
    match registry().sessions.get(key)?.conn {
        Conn::Remote(tag) => Some(tag),
        _ => None,
    }
}

/// Whether `key`'s session received `StreamEvent::Closed` and is no longer
/// accepting input (e.g. a daemon/session restart where the resumed attach
/// failed while the session was coming back up).
pub fn is_ended(key: &str) -> bool {
    registry().sessions.get(key).is_some_and(|e| e.session.ended().is_some())
}

/// The text rows of `key`'s screen down to its last written one, for the
/// switcher's thumbnail: only a session attached to a connection, never a
/// preview made up for a key nothing attached. A paired host's screen is the
/// VT engine's, here, and nowhere in the screens' backend.
pub fn screen_rows(key: &str) -> Option<Vec<String>> {
    let mut r = registry();
    let e = r.sessions.get_mut(key)?;
    if !matches!(e.conn, Conn::Remote(_)) {
        return None;
    }
    let f = e.session.frame();
    let mut rows: Vec<String> = (0..f.rows).map(|row| f.row_text(row).trim_end().to_string()).collect();
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    Some(rows)
}

/// What `key`'s session has done so far, counted (frames made, output written, history and find work).
pub fn work(key: &str) -> Option<regina_terminal::Work> {
    registry().sessions.get(key).map(|e| e.session.work())
}

/// The frame of `key`.
pub fn frame(key: &str) -> Result<View, String> {
    with(key, |_, _| ()).map(|(_, v)| v)
}

/// A canvas message for `key`; answers the frame after it, and a URI to open
/// when the message was a tap on a link.
pub fn message(key: &str, text: &str) -> Result<(View, Option<String>), String> {
    // The Copy and Paste menu entries.
    match text {
        "copy" => return act(key, Act::Copy).map(|v| (v, None)),
        "copy-all" => return act(key, Act::CopyAll).map(|v| (v, None)),
        "paste" => return act(key, Act::Paste).map(|v| (v, None)),
        "open-context" => {
            // Open Link of the context menu: the link under the last secondary click.
            return with(key, |s, _| s.context_link().to_string()).map(|(link, v)| (v, Some(link).filter(|l| !l.is_empty())));
        }
        "copy-link" => {
            // Copy Link, and Copy Path for a file path (its absolute path, without a `:line:col`).
            return with(key, |s, _| s.path_info(s.context_link()).map_or_else(|| s.context_link().to_string(), |i| i.abs)).map(|(link, mut v)| {
                if !link.is_empty() && !crate::clipboard::copy(&link) {
                    v.copy = link;
                }
                (v, None)
            });
        }
        // Browse Files of the context menu: the confirmed path under the last secondary click, in the app's file browser.
        "browse-context" => {
            return with(key, |s, _| s.context_link().to_string()).map(|(link, mut v)| {
                v.browse = browse_target(key, &link).unwrap_or_default();
                (v, None)
            });
        }
        "find-open" => return with(key, |s, now| s.find_open(now)).map(|(_, v)| (v, None)),
        "find-close" => return with(key, |s, _| s.find_close()).map(|(_, v)| (v, None)),
        "find-next" => return with(key, |s, now| s.find_step(false, now)).map(|(_, v)| (v, None)),
        "find-prev" => return with(key, |s, now| s.find_step(true, now)).map(|(_, v)| (v, None)),
        "select-all" => return with(key, |s, _| s.select_all()).map(|(_, v)| (v, None)),
        "clear-selection" => return with(key, |s, now| s.msg(&Msg::SelectClear, now)).map(|(_, v)| (v, None)),
        _ => {}
    }
    // The find bar's query: `find <case><regex> <text>` (each flag 0 or 1; the text is the rest, spaces and all).
    if let Some(rest) = text.strip_prefix("find ") {
        let flags = rest.as_bytes();
        let (case, regex) = (flags.first() == Some(&b'1'), flags.get(1) == Some(&b'1'));
        let query = rest.get(3..).unwrap_or("");
        return with(key, |s, now| s.find_set(query, case, regex, now)).map(|(_, v)| (v, None));
    }
    // A tap on the text-only grid (a phone's layout on a host that draws no canvas), once no second tap followed:
    // `tap-link <col> <row>` opens a confirmed path under it in the file browser, as a tap on the canvas does. Anything
    // else under it (a URL, plain text) is left alone.
    if let Some(rest) = text.strip_prefix("tap-link ") {
        let mut at = rest.split(' ').map(|n| n.parse::<u16>().ok());
        let (Some(Some(col)), Some(Some(row))) = (at.next(), at.next()) else { return Err("tap-link needs a column and a row".into()) };
        return with(key, |s, _| s.link_at(col, row)).map(|(link, mut v)| {
            v.browse = link.and_then(|l| browse_target(key, &l)).unwrap_or_default();
            (v, None)
        });
    }
    // Selection by keyboard: `adjust <direction>` moves the selection's moving end.
    if let Some(direction) = text.strip_prefix("adjust ") {
        let direction = direction.to_string();
        return with(key, |s, _| s.adjust_selection(&direction)).map(|(_, v)| (v, None));
    }
    // A canvas's selection message says where it was made: the view it showed, and its number,
    // reported back so the canvas stops drawing its own copy once the session caught up.
    let (text, origin) = regina_terminal::regina_frame::msg::split_origin(text);
    // Not the text itself: a key message carries what was typed.
    let msg = Msg::parse(text)
        .ok_or_else(|| format!("not a canvas message ({:?}...)", text.split(' ').next().unwrap_or_default()))?;
    // A hardware key that is a Copy or Paste shortcut is the app's, not the program's.
    if let Msg::Key { code, mods, action, .. } = &msg {
        if let Some(act_for) = chord(code, *mods, &|| selecting(key)) {
            if *action == regina_terminal::regina_frame::msg::KeyAction::Up {
                return frame(key).map(|v| (v, None));
            }
            return act(key, act_for).map(|v| (v, None));
        }
    }
    // A Ctrl+click where the canvas drew no link: what is under it opens, or the notice says why not
    // (a path still being checked, one not found there). Plain text says nothing, as in any terminal.
    if let Msg::OpenAt { col, row } = msg {
        return with(key, |s, _| open_at(s, col, row)).map(|(r, mut v)| match r {
            Ok(uri) => (v, Some(uri)),
            Err(why) => {
                if !why.is_empty() {
                    set_notice(&why);
                    v.notice = why;
                }
                (v, None)
            }
        });
    }
    let open = match &msg {
        Msg::Open(uri) => Some(uri.clone()),
        _ => None,
    };
    let sized = matches!(msg, Msg::Size { .. });
    let selected = matches!(msg, Msg::SelectDone);
    let lost_focus = matches!(msg, Msg::Focus(false))
        || matches!(msg, Msg::View(state) if state != regina_terminal::regina_frame::msg::view::FOCUSED);
    if lost_focus {
        if let Some(e) = registry().sessions.get_mut(key) {
            e.pending_copy = None;
        }
    }
    let out = with(key, |s, now| {
        s.msg_from(&msg, origin, now);
    });
    if let Msg::View(state) = msg {
        others_view(key, state);
    }
    // Copy on select: a mouse selection (a desktop's) is on the clipboard once the button is up.
    if selected && !cfg!(any(target_os = "android", target_os = "ios")) && behaviour().copy_on_select {
        return act(key, Act::Copy).map(|v| (v, open));
    }
    if sized {
        perf::mark("data.size", || format!("{key} {text}"));
        if let Msg::Size { cols, rows, .. } = &msg {
            *LAST_SIZE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((*cols, *rows));
        }
        // The canvas knows its grid: a paired host's terminal attaches at it.
        if let Some(e) = registry().sessions.get_mut(key) {
            e.reported = true;
        }
    }
    out.map(|(_, v)| (v, open))
}

/// COMPAT W7a: how the app shows its other terminals once one canvas said how
/// it shows `key`. The app has one window: one hidden (the app in the
/// background, the window minimised) hides them all, and only one terminal is
/// the one in use at a time: another that was in use is only on screen now on
/// the desktop (an unfocused pane) and off screen on a phone (one terminal at
/// a time). A terminal whose canvas went away (another tab, the phone's list)
/// says nothing itself; this keeps it from holding the size it once had.
fn others_view(key: &str, state: u8) {
    use regina_terminal::regina_frame::msg::view;
    let demoted = if cfg!(any(target_os = "android", target_os = "ios")) { view::HIDDEN } else { view::VISIBLE };
    let mut r = registry();
    for (k, e) in r.sessions.iter_mut() {
        if k == key {
            continue;
        }
        match state {
            view::HIDDEN if e.session.view_state() != Some(view::HIDDEN) => {
                e.pending_copy = None;
                _ = e.session.view(view::HIDDEN);
            }
            view::FOCUSED if e.session.view_state() == Some(view::FOCUSED) => {
                e.pending_copy = None;
                _ = e.session.view(demoted);
            }
            _ => {}
        }
    }
}

/// What a clipboard shortcut or menu entry does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    /// The selection to the clipboard.
    Copy,
    /// The whole screen and its history to the clipboard.
    CopyAll,
    /// The clipboard into the terminal.
    Paste,
}

/// The desktop's clipboard shortcuts: Ctrl+Shift+C and Ctrl+Insert copy,
/// Ctrl+Shift+V and Shift+Insert paste (what every desktop terminal does, so
/// plain Ctrl+C and Ctrl+V still reach the program). Windows Terminal's habit
/// on top: Ctrl+C with a selection copies it, with none interrupts.
fn chord(code: &str, mods: u16, selecting: &dyn Fn() -> bool) -> Option<Act> {
    use regina_terminal::regina_frame::msg::mods::{ALT, CTRL, SHIFT, SUPER};
    if mods & ALT != 0 {
        return None;
    }
    let (ctrl, shift, sup) = (mods & CTRL != 0, mods & SHIFT != 0, mods & SUPER != 0);
    match code {
        "KeyC" if (ctrl && shift) || (sup && !ctrl) => Some(Act::Copy),
        "KeyC" if cfg!(windows) && ctrl && !shift && selecting() => Some(Act::Copy),
        "Insert" if ctrl && !shift => Some(Act::Copy),
        "KeyV" if (ctrl && shift) || (sup && !ctrl) => Some(Act::Paste),
        "Insert" if shift && !ctrl => Some(Act::Paste),
        _ => None,
    }
}

/// The terminal has a selection (Ctrl+C then copies it, on Windows).
fn selecting(key: &str) -> bool {
    with(key, |s, _| s.selection_text().is_some_and(|t| !t.is_empty())).map(|(b, _)| b).unwrap_or(false)
}

/// Does what a clipboard shortcut or menu entry asks, and answers the frame.
fn act(key: &str, what: Act) -> Result<View, String> {
    match what {
        Act::Copy | Act::CopyAll => {
            let (text, mut view) = with(key, |s, _| match what {
                Act::Copy => s.selection_text().unwrap_or_default(),
                _ => s.all_text(),
            })?;
            if !text.is_empty() && !crate::clipboard::copy(&text) {
                view.copy = text;
            }
            Ok(view)
        }
        Act::Paste => {
            let text = crate::clipboard::paste();
            with(key, |s, now| {
                if let Some(t) = text.as_deref().filter(|t| !t.is_empty()) {
                    s.paste(t, now);
                }
            })
            .map(|(_, v)| v)
        }
    }
}

/// The soft keyboard's field for `key` changed.
pub fn field(key: &str, value: &str, composing: bool) -> Result<View, String> {
    with(key, |s, now| {
        s.field_input(value, composing, now);
    })
    .map(|(_, v)| v)
}

/// An accessory bar key for `key`.
#[allow(dead_code)] // the preview's tests; the view sends [`modifier`]
pub fn accessory(key: &str, name: &str) -> Result<View, String> {
    if regina_terminal::keys::accessory(name).is_none() {
        return Err(format!("no accessory key {name:?}"));
    }
    with(key, |s, now| {
        s.accessory(name, now);
    })
    .map(|(_, v)| v)
}


/// The bar's Ctrl or Alt as the screens' setting has it: a tap latches it for
/// the next key, or until it is tapped again when `lock` (Settings › Keyboard,
/// "Ctrl Releases After One Key" off); a tap on a latched one lets it go.
/// Any other name is an ordinary accessory key.
pub fn modifier(key: &str, name: &str, lock: bool) -> Result<View, String> {
    use regina_terminal::keys::Latch;
    let latch = |s: &TerminalSession<BoxedLink>| match name {
        "ctrl" => Some(s.sticky().ctrl),
        "alt" => Some(s.sticky().alt),
        _ => None,
    };
    if regina_terminal::keys::accessory(name).is_none() {
        return Err(format!("no accessory key {name:?}"));
    }
    with(key, |s, now| match latch(s) {
        None => {
            s.accessory(name, now);
        }
        Some(Latch::Off) => {
            s.accessory(name, now);
            if lock {
                s.accessory(name, now);
            }
        }
        Some(_) => {
            // Once, then locked, then off: at most two taps.
            for _ in 0..2 {
                if latch(s) == Some(Latch::Off) {
                    break;
                }
                s.accessory(name, now);
            }
        }
    })
    .map(|(_, v)| v)
}

/// A key the input field heard (a hardware keyboard, or a soft keyboard's
/// named key): by `KeyboardEvent.code` and `.key`, with its modifiers. Only
/// keydowns come here, so a modifier's own press latches nothing
/// (`TerminalSession::page_key`).
pub fn key(key: &str, code: &str, name: &str, mods: u16) -> Result<View, String> {
    if let Some(a) = chord(code, mods, &|| selecting(key)) {
        return act(key, a);
    }
    with(key, |s, now| {
        s.page_key(code, name, mods, now);
    })
    .map(|(_, v)| v)
}
/// Ctrl+V as the program asked for keys (the key encoder, so a program in the kitty keyboard mode hears it as it expects).
pub fn ctrl_v(key: &str) -> Result<View, String> {
    with(key, |s, now| {
        s.key("KeyV", "v", regina_terminal::regina_frame::msg::mods::CTRL, regina_terminal::regina_frame::msg::KeyAction::Down, now);
    })
    .map(|(_, v)| v)
}
/// Text a key binding sends to `key`'s program as it is (`keys.json`'s `send:`).
pub fn send(key: &str, text: &str) -> Result<View, String> {
    with(key, |s, now| {
        s.send_bytes(text.as_bytes(), now);
    })
    .map(|(_, v)| v)
}
/// Says `text` to the person (a toast) for a few seconds.
pub fn set_notice(text: &str) {
    *NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), text.to_string()));
}

static NOTICE: Mutex<Option<(Instant, String)>> = Mutex::new(None);

fn notice() -> String {
    match NOTICE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some((at, text)) if at.elapsed() < std::time::Duration::from_secs(4) => text.clone(),
        _ => String::new(),
    }
}

/// Whether a canvas message is the paste chord (Ctrl+Shift+V, Shift+Insert) going down.
pub fn is_paste_chord(text: &str) -> bool {
    use regina_terminal::regina_frame::msg::KeyAction;
    match Msg::parse(text) {
        Some(Msg::Key { code, mods, action, .. }) => action != KeyAction::Up && chord(&code, mods, &|| false) == Some(Act::Paste),
        _ => false,
    }
}

/// The clipboard's text pasted into `key`.
pub fn paste(key: &str, text: &str) -> Result<View, String> {
    with(key, |s, now| {
        s.paste(text, now);
    })
    .map(|(_, v)| v)
}

// ---- file paths as links (docs/file-links.md) ----

/// Settings > Terminal > File Manager Link, as the view last said.
static FILE_LINK: Mutex<Option<regina_app::file_links::LinkSettings>> = Mutex::new(None);

/// The "File Manager Link" setting the view keeps (its template and the user, host and port it fills).
pub fn set_file_link(settings: regina_app::file_links::LinkSettings) {
    *FILE_LINK.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(settings);
}

/// The "File Manager Link" setting (the default template until the view says).
pub fn file_link() -> regina_app::file_links::LinkSettings {
    FILE_LINK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone().unwrap_or_default()
}

/// The view's clock (`now`, ms) as an instant, so the paths' settle check follows the clock the view
/// runs on (a test's own clock too). Re-anchors when the view clock resets (a new test) or falls
/// behind monotonic time (e.g. Android deep sleep pausing `performanceNow()`), so it never drifts
/// into the past relative to `Instant::now()`.
fn view_instant(now_ms: f64) -> Instant {
    let real = Instant::now();
    if now_ms <= 0.0 {
        return real;
    }
    static BASE: Mutex<Option<(Instant, f64)>> = Mutex::new(None);
    let mut base = BASE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match *base {
        Some((at, ms)) if now_ms >= ms => {
            let projected = at + std::time::Duration::from_millis((now_ms - ms) as u64);
            if projected < real {
                *base = Some((real, now_ms));
                real
            } else {
                projected
            }
        }
        _ => {
            *base = Some((real, now_ms));
            real
        }
    }
}

/// The file paths on `key`'s screen to ask its core about now ([`TerminalSession::path_queries`]):
/// empty while the screen changes, and for paths already known. Typing comes first: nothing is scanned
/// until typing in this terminal paused for [`regina_terminal::TYPING_PAUSE`] (the scan runs on the
/// thread that draws typing, so a key waiting would wait for it). A second tick of the view after the
/// one that first saw the key is a pause too: on a device the view's clock is the real one, so that
/// is more than a second after the key, and a headless run (a test's clock, which jumps a second a
/// tick) gets there without waiting in real time.
pub fn path_queries(key: &str, now_ms: f64) -> Vec<String> {
    let now = clock();
    let mut r = registry();
    let Some(e) = r.sessions.get_mut(key) else { return Vec::new() };
    if matches!(e.conn, Conn::Preview) {
        return Vec::new();
    }
    if let Some(t) = e.session.last_input() {
        let seen = match e.typed {
            Some((at, ms)) if at == t => ms,
            _ => {
                e.typed = Some((t, now_ms));
                now_ms
            }
        };
        if now.saturating_duration_since(t) < regina_terminal::TYPING_PAUSE && now_ms - seen < 1000.0 {
            return Vec::new();
        }
    }
    e.session.path_queries(view_instant(now_ms))
}

/// The core's answer for `key`'s paths (`asked`, in order).
pub fn paths_answer(key: &str, asked: &[String], result: Result<regina_app::file_links::Answer, String>, _now_ms: f64) {
    // Stamp with `Instant::now()` — the exact clock `TerminalSession::mark_paths`, `path_at`,
    // `path_candidate_at`, and `path_state` check TTLs against — so answers never expire on arrival
    // when the view's clock (`performanceNow()`) lags monotonic time (e.g. after Android sleep).
    let now = Instant::now();
    let mut r = registry();
    let Some(e) = r.sessions.get_mut(key) else { return };
    crate::links_log::line(|| match &result {
        Ok(a) => format!(
            "{key}: paths {}: {} of {} placed",
            if a.checked { "checked by the core (terminal.paths)" } else { "NOT checked (the core has no terminal.paths): links without the check" },
            a.entries.iter().filter(|(_, f)| f.is_some()).count(),
            a.entries.len()
        ),
        Err(e) => format!("{key}: paths {asked:?} not answered: {e}"),
    });
    match result {
        Ok(a) => {
            let found = a
                .entries
                .into_iter()
                .map(|(p, f)| (p, f.map(|(abs, dir)| regina_terminal::paths::PathInfo { abs, dir })))
                .collect();
            e.session.paths_answer(found, now);
        }
        Err(_) => e.session.paths_failed(asked, now),
    }
}

/// Formats a confirmed [`PathInfo`] for the app's file browser: its absolute path, with a `/` at the
/// end for a folder; `None` if it is not sendable.
pub fn browse_target_info(info: &regina_terminal::paths::PathInfo) -> Option<String> {
    if !regina_app::file_browser::sendable(&info.abs) {
        return None;
    }
    Some(if info.dir { format!("{}/", info.abs.trim_end_matches('/')) } else { info.abs.clone() })
}

/// Queues a confirmed file path to open in the app's file browser on `key`'s frames until the browser
/// opens (`clear_pending_browse`) or the short window expires.
pub fn set_pending_browse(key: &str, target: String) {
    if let Some(e) = registry().sessions.get_mut(key) {
        e.pending_browse = Some((Instant::now(), target));
    }
}

/// Clears any pending file-browser target for `key` once the browser has opened.
pub fn clear_pending_browse(key: &str) {
    if let Some(e) = registry().sessions.get_mut(key) {
        e.pending_browse = None;
    }
}

/// The session's currently selected text (`""` when nothing is selected).
pub fn selection_text(key: &str) -> String {
    registry().sessions.get(key).and_then(|e| e.session.selection_text()).unwrap_or_default()
}

/// Where the file browser opens for a link of `key` (docs/file-manager.md): a confirmed path's absolute path, with a
/// `/` at the end for a folder. `None` for anything else (a URL, a path not confirmed, one too long to send): text a
/// program printed reaches the browser only once the terminal's core said it exists.
pub fn browse_target(key: &str, uri: &str) -> Option<String> {
    let info = path_info(key, uri)?;
    browse_target_info(&info)
}

/// The file path read under a viewport cell of `key` and what its core said of it.
pub fn path_at(key: &str, col: u16, row: u16) -> Option<(String, regina_terminal::paths::PathState)> {
    registry().sessions.get(key)?.session.path_candidate_at(col, row).map(|(p, _, st)| (p, st))
}

/// What `key`'s core said of the path `candidate` (as printed).
pub fn path_state(key: &str, candidate: &str) -> Option<regina_terminal::paths::PathState> {
    Some(registry().sessions.get(key)?.session.path_state(candidate))
}

/// What a Ctrl+click on a viewport cell with no link drawn opens (the link under it now, a URL or a file
/// path the core has confirmed since the frame was drawn), or why nothing opens: a file path still being
/// checked or not found where the terminal runs; `""` for text that is no link at all.
fn open_at(s: &TerminalSession<BoxedLink>, col: u16, row: u16) -> Result<String, String> {
    use regina_terminal::paths::PathState;
    if let Some(uri) = s.link_at(col, row) {
        return Ok(uri);
    }
    let Some((path, line, state)) = s.path_candidate_at(col, row) else { return Err(String::new()) };
    crate::links_log::line(|| format!("ctrl+click at {col},{row}: path {path:?} {state:?}"));
    match state {
        PathState::Confirmed(info) => Ok(format!("{}{line}", info.abs)),
        PathState::Missing => Err(format!("{path} is not there on the terminal's machine")),
        PathState::Asked | PathState::Unknown => Err(format!("Checking {path} on the terminal's machine: it opens once it answers")),
    }
}

/// What a link of `key` is when it is a confirmed file path (its absolute path, a `:line:col` kept).
pub fn path_info(key: &str, uri: &str) -> Option<regina_terminal::paths::PathInfo> {
    if !uri.starts_with('/') {
        return None;
    }
    registry().sessions.get(key).and_then(|e| e.session.path_info(uri))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text typed into the field as the view has it: on top of the sentinel
    /// the last answer asked the view to write back.
    fn typed(key: &str, text: &str) -> Result<View, String> {
        let z = frame(key)?.reset;
        field(key, &format!("{z}{text}"), false)
    }

    #[test]
    fn clipboard_shortcuts_are_the_desktops_and_plain_ctrl_c_is_the_programs() {
        use regina_terminal::regina_frame::msg::mods::{ALT, CTRL, SHIFT};
        let none = || false;
        assert_eq!(chord("KeyC", CTRL | SHIFT, &none), Some(Act::Copy));
        assert_eq!(chord("Insert", CTRL, &none), Some(Act::Copy));
        assert_eq!(chord("KeyV", CTRL | SHIFT, &none), Some(Act::Paste));
        assert_eq!(chord("Insert", SHIFT, &none), Some(Act::Paste));
        // Ctrl+C and Ctrl+V are the program's (an interrupt, a quoted insert).
        assert_eq!(chord("KeyC", CTRL, &none), None);
        assert_eq!(chord("KeyV", CTRL, &none), None);
        assert_eq!(chord("KeyC", CTRL | SHIFT | ALT, &none), None);
        // Windows Terminal's habit: Ctrl+C with a selection copies it.
        assert_eq!(chord("KeyC", CTRL, &|| true), if cfg!(windows) { Some(Act::Copy) } else { None });
        assert_eq!(chord("KeyA", CTRL | SHIFT, &none), None);
    }

    /// A session fed `text` as a program's output, sized 60 x 10.
    fn session_with(key: &str, text: &str) {
        mirror(key, 60, 10).unwrap();
        ingest(key, StreamEvent::Data(text.as_bytes().to_vec()));
    }

    #[test]
    fn the_find_messages_search_step_and_close() {
        let key = "test-find";
        session_with(key, "one needle\r\ntwo\r\nneedle three\r\n");
        let v = message(key, "find-open").unwrap().0;
        assert!(v.find_open && v.find_total == 0.0);
        // `find <case><regex> <text>`: the text is the rest of the message, spaces and all.
        let v = message(key, "find 00 needle").unwrap().0;
        assert_eq!((v.find_total, v.find_index, v.find_text.as_str()), (2.0, 1.0, "needle"));
        assert_eq!(message(key, "find-next").unwrap().0.find_index, 2.0);
        assert_eq!(message(key, "find-next").unwrap().0.find_index, 1.0, "wraps");
        assert_eq!(message(key, "find-prev").unwrap().0.find_index, 2.0);
        let v = message(key, "find 10 NEEDLE").unwrap().0;
        assert_eq!((v.find_total, v.find_case), (0.0, true));
        let v = message(key, "find 01 ne{2}dle").unwrap().0;
        assert_eq!((v.find_total, v.find_regex), (2.0, true));
        let v = message(key, "find 01 (").unwrap().0;
        assert!(!v.find_error.is_empty() && v.find_total == 0.0);
        let v = message(key, "find-close").unwrap().0;
        assert!(!v.find_open);
        assert_eq!(v.find_text, "(", "the query stays");
        detach(key);
    }

    /// The tests that read the clipboard take turns: it is one per process.
    pub(super) static CLIPBOARD: Mutex<()> = Mutex::new(());

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    fn a_mouse_selection_is_copied_when_it_is_done_and_a_program_may_write_the_clipboard() {
        let _turn = CLIPBOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = "test-copy-on-select";
        session_with(key, "alpha beta-9 gamma\r\n");
        message(key, "select 7 0 word").unwrap();
        // Nothing is copied while the button is down.
        assert!(crate::clipboard::copy("before"));
        let v = message(key, "select-done").unwrap().0;
        assert_eq!(v.selection, "beta-9");
        assert_eq!(crate::clipboard::paste().as_deref(), Some("beta-9"), "copy on select is on by default");
        // OSC 52 from the program: the clipboard has it (base64 of "from the program").
        ingest(key, StreamEvent::Data(b"\x1b]52;c;ZnJvbSB0aGUgcHJvZ3JhbQ==\x07".to_vec()));
        assert_eq!(crate::clipboard::paste().as_deref(), Some("from the program"));
        detach(key);
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    fn osc52_clipboard_writes_require_focused_visible_non_warm_session() {
        let _turn = CLIPBOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = "test-osc52-focus-gate";
        session_with(key, "");
        sync::set_visible_primary(Some(key.to_string()));
        sync::set_visible_panes(std::iter::empty());

        // 1. Focused + visible session with clipboardWrite=true writes cleanly.
        assert!(crate::clipboard::copy("sentinel"));
        ingest(key, StreamEvent::Data(b"\x1b]52;c;Zm9jdXNlZA==\x07".to_vec())); // "focused"
        assert_eq!(crate::clipboard::paste().as_deref(), Some("focused"));

        // 2. Unfocused session (!is_focused()): OSC 52 is drained and dropped.
        assert!(crate::clipboard::copy("keep-me"));
        message(key, "focus 0").unwrap();
        ingest(key, StreamEvent::Data(b"\x1b]52;c;dW5mb2N1c2Vk\x07".to_vec())); // "unfocused"
        assert_eq!(crate::clipboard::paste().as_deref(), Some("keep-me"));
        assert!(registry().sessions.get(key).unwrap().pending_copy.is_none());
        // Regaining focus does not replay the dropped write.
        message(key, "focus 1").unwrap();
        assert_eq!(crate::clipboard::paste().as_deref(), Some("keep-me"));

        // 3. Warm session (e.warm == true) or blur_pending == true: OSC 52 is drained and dropped.
        assert!(crate::clipboard::copy("keep-warm"));
        registry().sessions.get_mut(key).unwrap().warm = true;
        ingest(key, StreamEvent::Data(b"\x1b]52;c;d2FybQ==\x07".to_vec())); // "warm"
        assert_eq!(crate::clipboard::paste().as_deref(), Some("keep-warm"));
        assert!(registry().sessions.get(key).unwrap().pending_copy.is_none());
        registry().sessions.get_mut(key).unwrap().warm = false;

        registry().sessions.get_mut(key).unwrap().blur_pending = true;
        ingest(key, StreamEvent::Data(b"\x1b]52;c;Ymx1cg==\x07".to_vec())); // "blur"
        assert_eq!(crate::clipboard::paste().as_deref(), Some("keep-warm"));
        assert!(registry().sessions.get(key).unwrap().pending_copy.is_none());
        message(key, "focus 1").unwrap();

        // 4. Hidden/background session (!sync::is_visible(key)): OSC 52 is drained and dropped.
        assert!(crate::clipboard::copy("keep-bg"));
        sync::set_visible_primary(Some("other-active-tab".to_string()));
        ingest(key, StreamEvent::Data(b"\x1b]52;c;aGlkZGVu\x07".to_vec())); // "hidden"
        assert_eq!(crate::clipboard::paste().as_deref(), Some("keep-bg"));
        assert!(registry().sessions.get(key).unwrap().pending_copy.is_none());

        // 5. Focus loss clears any deferred pending_copy so it cannot fire later.
        sync::set_visible_primary(Some(key.to_string()));
        registry().sessions.get_mut(key).unwrap().pending_copy = Some("stale-deferred".into());
        let v = message(key, "focus 0").unwrap().0;
        assert!(v.copy.is_empty(), "blur must clear pending_copy before returning View");
        assert!(registry().sessions.get(key).unwrap().pending_copy.is_none());

        sync::clear_visible();
        detach(key);
    }

    #[test]
    fn a_canvas_selection_message_carries_its_view_and_is_acknowledged() {
        // The GPU canvas draws its own copy of a selection it is placing and marks each message with the
        // view it showed and a number; the frame says which number the session applied last.
        let key = "test-select-origin";
        session_with(key, "alpha beta-9 gamma\r\n");
        let v = message(key, "select 7 0 word @0:5").unwrap().0;
        assert_eq!(v.selection, "beta-9");
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        assert_eq!((f.sel, f.sel_ack), (Some(((0, 6), (0, 11))), 5));
        let v = message(key, "select-to 15 0 @0:6").unwrap().0;
        assert_eq!(v.selection, "beta-9 gamma");
        let f = regina_terminal::regina_frame::Frame::decode(&message(key, "tap 0 0 @0:7").unwrap().0.frame).unwrap();
        assert_eq!((f.sel, f.sel_ack), (None, 7));
        // An origin on a message that never carries one is not taken off it.
        assert!(message(key, "scroll -1 @0:8").is_err());
        detach(key);
    }

    #[test]
    fn no_file_path_is_looked_for_while_typing() {
        // Typing comes first (docs/instant-typing.md): the viewport is not scanned for paths on the thread that
        // draws typing until typing paused, however still the screen is.
        let key = "test-path-typing";
        session_with(key, "ls ./src/main.rs\r\n");
        send(key, "x").unwrap();
        assert!(registry().sessions.get(key).unwrap().session.last_input().is_some(), "the key was sent");
        let t = 5_000.0;
        assert!(path_queries(key, t).is_empty());
        assert!(path_queries(key, t + 300.0).is_empty(), "a still screen, but a key was just typed");
        detach(key);
    }

    #[test]
    fn a_file_path_is_a_link_once_its_core_confirms_it() {
        // docs/file-links.md: asked once the screen is still, answered by the core, then a link whose menu
        // opens the path (its `:line` kept for an editor) and copies it without the line.
        let key = "test-path-link";
        session_with(key, "ls ./src/main.rs:12 and/or 1/2 /nope/x\r\n");
        message(key, "context 4 0").unwrap();
        assert_eq!(message(key, "open-context").unwrap().1, None, "not confirmed yet: no link");
        let t = 5_000.0;
        assert!(path_queries(key, t).is_empty(), "the screen was just seen");
        let asked = path_queries(key, t + 300.0);
        assert_eq!(asked, vec!["./src/main.rs".to_string(), "/nope/x".to_string()], "and/or and 1/2 are never asked about");
        assert!(path_queries(key, t + 600.0).is_empty(), "asked once");
        let answer = regina_app::file_links::Answer {
            user: "dev".into(),
            host: "box".into(),
            entries: vec![("./src/main.rs".into(), Some(("/w/src/main.rs".into(), false))), ("/nope/x".into(), None)],
            checked: true,
        };
        paths_answer(key, &asked, Ok(answer), t + 600.0);
        message(key, "context 4 0").unwrap();
        let (v, open) = message(key, "open-context").unwrap();
        assert_eq!(open.as_deref(), Some("/w/src/main.rs:12"));
        assert_eq!(v.ctx_link, "/w/src/main.rs:12");
        assert_eq!(path_info(key, "/w/src/main.rs:12"), Some(regina_terminal::paths::PathInfo { abs: "/w/src/main.rs".into(), dir: false }));
        assert_eq!(path_info(key, "https://example.com/"), None);
        let v = message(key, "copy-link").unwrap().0;
        assert!(v.copy.is_empty() || v.copy == "/w/src/main.rs", "Copy Path copies the path alone: {:?}", v.copy);
        // The missing one is no link.
        message(key, "context 33 0").unwrap();
        assert_eq!(message(key, "open-context").unwrap().1, None);
        detach(key);
    }

    /// docs/file-manager.md: a tap on a confirmed path (or Browse Files of its menu) names it for the file browser, a
    /// folder with a `/` at the end; a URL, plain text and a path the core said is missing name nothing.
    #[test]
    fn a_tap_on_a_confirmed_path_opens_the_file_browser_and_nothing_else_does() {
        let key = "test-path-browse";
        session_with(key, "ls ./src/main.rs:12 ./src https://ex.com/x and/or /nope/x\r\n");
        let t = 5_000.0;
        let _ = path_queries(key, t);
        let asked = path_queries(key, t + 300.0);
        assert_eq!(asked, vec!["./src/main.rs".to_string(), "./src".to_string(), "/nope/x".to_string()]);
        let answer = regina_app::file_links::Answer {
            user: "dev".into(),
            host: "box".into(),
            entries: vec![("./src/main.rs".into(), Some(("/w/src/main.rs".into(), false))), ("./src".into(), Some(("/w/src".into(), true))), ("/nope/x".into(), None)],
            checked: true,
        };
        paths_answer(key, &asked, Ok(answer), t + 600.0);
        let browse = |m: &str| message(key, m).unwrap().0.browse;
        assert_eq!(browse("tap-link 5 0"), "/w/src/main.rs", "a file: the browser opens its folder with it");
        assert_eq!(browse("tap-link 22 0"), "/w/src/", "a folder");
        assert_eq!(browse("tap-link 30 0"), "", "a URL is not the browser's");
        assert_eq!(browse("tap-link 45 0"), "", "plain text");
        assert_eq!(browse("tap-link 52 0"), "", "a path the core said is not there");
        assert_eq!(browse("tap-link 0 0"), "", "the command");
        assert!(message(key, "tap-link x 0").is_err());
        // The canvas's own tap on a link (its `open`, once no second tap followed) names the link; a phone hands a
        // confirmed path to the browser (data crate, `browse_in_app`), and a URL to the system as before.
        let open = |uri: &str| message(key, &Msg::Open(uri.into()).to_text()).unwrap().1.unwrap_or_default();
        assert_eq!(browse_target(key, &open("/w/src/main.rs:12")).as_deref(), Some("/w/src/main.rs"));
        assert_eq!(browse_target(key, &open("/w/src")).as_deref(), Some("/w/src/"));
        assert_eq!(browse_target(key, &open("https://ex.com/x")), None);
        assert_eq!(browse_target(key, &open("/nope/x")), None, "never confirmed: not the browser's");
        message(key, "context 22 0").unwrap();
        assert_eq!(browse("browse-context"), "/w/src/");
        assert_eq!(browse("find-close"), "", "only the answer to the tap carries it");
        detach(key);
    }

    /// Typing comes first: paths are not scanned right after a key. The pause is the real one (400 ms), or two of the
    /// view's ticks (more than a second on a device, whose view clock is the real one; a test's clock gets there
    /// without waiting in real time, as the headless screens' tests do).
    #[test]
    fn paths_wait_for_typing_to_pause_on_the_real_clock_or_the_views() {
        let key = "test-path-pause";
        session_with(key, "ls ./a.txt\r\n");
        paste(key, "x").unwrap();
        let t = 9_000.0;
        assert!(path_queries(key, t).is_empty(), "just typed");
        assert!(path_queries(key, t + 500.0).is_empty(), "the tick that saw the key is not a pause yet");
        let mut asked = Vec::new();
        let mut at = t + 1000.0;
        while asked.is_empty() && at < t + 5000.0 {
            asked = path_queries(key, at);
            at += 300.0;
        }
        assert!(asked.contains(&"./a.txt".to_string()), "{asked:?}");
        detach(key);
    }

    /// Pat's report: Ctrl+click on a URL, and on a path an agent printed, did nothing on the Linux desktop.
    /// A Ctrl+click the canvas drew a link under sends `open <uri>`; one it drew none under sends
    /// `open-at <col> <row>`, which opens what is there now or says why not, never nothing at all.
    #[test]
    fn a_ctrl_click_opens_a_url_or_a_path_or_says_why_not() {
        let key = "test-ctrl-click";
        session_with(key, "see https://example.com/a?b=1 and\r\n- /home/pat/regina-viewport-shots/\r\nplain text\r\n");
        // The canvas's link: handed on as it is.
        assert_eq!(message(key, "open https%3A%2F%2Fexample.com%2Fa%3Fb%3D1").unwrap().1.as_deref(), Some("https://example.com/a?b=1"));
        // No link drawn there (yet): the URL under the cell is found again.
        assert_eq!(message(key, "open-at 10 0").unwrap().1.as_deref(), Some("https://example.com/a?b=1"));
        // A path not asked about yet: said, not silently dropped.
        let (v, open) = message(key, "open-at 5 1").unwrap();
        assert_eq!(open, None);
        assert_eq!(v.notice, "Checking /home/pat/regina-viewport-shots/ on the terminal's machine: it opens once it answers");
        // Plain text: nothing to say, as in any terminal.
        let (v, open) = message(key, "open-at 2 2").unwrap();
        assert_eq!((open, v.notice.is_empty() || v.notice.starts_with("Checking")), (None, true));
        // An older core's answer (no terminal.paths): the path is a link unchecked, and opens.
        // The view's clock starts where the other path test's does (`view_instant` keeps the first one seen).
        let t = 5_000.0;
        let _ = path_queries(key, t);
        let asked = path_queries(key, t + 300.0);
        assert!(asked.contains(&"/home/pat/regina-viewport-shots/".to_string()), "{asked:?}");
        let a = regina_app::file_links::unverified_answer(&asked, "", "/home/pat");
        paths_answer(key, &asked, Ok(a), t + 400.0);
        assert_eq!(message(key, "open-at 5 1").unwrap().1.as_deref(), Some("/home/pat/regina-viewport-shots/"));
        assert_eq!(path_info(key, "/home/pat/regina-viewport-shots/").map(|i| i.dir), Some(true));
        // A core that checked and did not find it: said so.
        paths_answer(key, &asked, Ok(regina_app::file_links::Answer { entries: asked.iter().map(|p| (p.clone(), None)).collect(), checked: true, ..Default::default() }), t + 500.0);
        let (v, open) = message(key, "open-at 5 1").unwrap();
        assert_eq!(open, None);
        assert_eq!(v.notice, "/home/pat/regina-viewport-shots/ is not there on the terminal's machine");
        detach(key);
    }

    #[test]
    fn a_secondary_click_links_open_and_copy_through_the_context_messages() {
        let key = "test-context-link";
        session_with(key, "see https://example.com/a here\r\n");
        assert_eq!(message(key, "open-context").unwrap().1, None, "no click yet: no link");
        message(key, "context 8 0").unwrap();
        let (v, open) = message(key, "open-context").unwrap();
        assert_eq!(open.as_deref(), Some("https://example.com/a"));
        assert_eq!(v.ctx_link, "https://example.com/a");
        message(key, "context 0 0").unwrap();
        assert_eq!(message(key, "open-context").unwrap().1, None, "plain text is no link");
        detach(key);
    }

    #[test]
    fn copy_with_nothing_selected_copies_nothing() {
        let v = message("test-copy-none", "copy").unwrap().0;
        assert_eq!(v.copy, "");
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    fn the_paste_shortcut_types_the_clipboard_into_the_terminal() {
        let _turn = CLIPBOARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = "test-paste-chord";
        assert!(crate::clipboard::copy("pasted-from-clipboard"));
        // Ctrl+Shift+V reaches the terminal as a hardware key message.
        message(key, "size 60 10 20 40").unwrap();
        let (v, _) = message(key, "key KeyV v 3 down").unwrap();
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        let rows: Vec<String> = (0..f.rows).map(|r| f.row_text(r)).collect();
        // The preview shows the paste at its prompt, and not the key as a letter.
        assert!(rows.iter().any(|r| r.contains("pasted-from-clipboard")), "{rows:?}");
        assert!(!rows.iter().any(|r| r.contains("pasted-from-clipboardv")), "{rows:?}");
        // Copy with a selection: the menu entry answers with nothing to copy itself on Linux.
        assert_eq!(message(key, "copy").unwrap().0.copy, "");
        detach(key);
    }

    /// The theme is one per process: tests that change it take turns.
    static THEME_TURN: Mutex<()> = Mutex::new(());

    #[test]
    fn the_apps_theme_is_the_canvases_colours_and_the_default_keeps_graphite() {
        let _turn = THEME_TURN.lock().unwrap_or_else(|e| e.into_inner());
        let key = "test-theme";
        let bg = |key: &str| regina_terminal::regina_frame::Frame::decode(&frame(key).unwrap().frame).unwrap().bg;
        set_theme(&regina_app::themes::by_id(regina_app::themes::DEFAULT));
        let graphite = bg(key);
        assert_eq!(graphite, regina_terminal::regina_frame::theme::GRAPHITE.bg, "the default theme keeps the canvas's own colours");
        set_theme(&regina_app::themes::by_id("nord"));
        let nord = bg(key);
        assert_eq!((nord.r, nord.g, nord.b), (0x2e, 0x34, 0x40), "a theme picked reaches a session already running");
        set_theme(&regina_app::themes::by_id("paper"));
        assert_eq!(bg(key).r, 0xff);
        set_theme(&regina_app::themes::by_id(regina_app::themes::DEFAULT));
        assert_eq!(bg(key), graphite);
    }

    #[test]
    fn the_preview_echoes_typing_through_the_whole_path() {
        let key = "test-preview";
        let v = frame(key).unwrap();
        assert!(v.preview);
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        assert!(f.row_text(0).starts_with("Regina local preview"));
        // The canvas sizes the grid; the field types; the bar sends Enter.
        message(key, "size 40 10 20 40").unwrap();
        typed(key, "ls").unwrap();
        let v = accessory(key, "tab").unwrap();
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        assert_eq!((f.cols, f.rows), (40, 10));
        let rows: Vec<String> = (0..f.rows).map(|r| f.row_text(r)).collect();
        let at = rows.iter().position(|r| r.ends_with("$ ls")).unwrap_or_else(|| panic!("{rows:?}"));
        typed(key, "\n").unwrap();
        let v = frame(key).unwrap();
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        assert_eq!(f.row_text(at as u16 + 1), "ls: not connected to a host");
        // Ctrl from the bar latches, then lets go.
        assert!(accessory(key, "ctrl").unwrap().ctrl);
        assert!(!typed(key, "c").unwrap().ctrl);
        assert!(accessory(key, "nope").is_err());
        // A chord from the field: Ctrl+C reaches the preview as ^C.
        let v = self::key(key, "KeyC", "c", 2).unwrap();
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        // (the latched Ctrl + c above was one too)
        assert_eq!((0..f.rows).filter(|r| f.row_text(*r).ends_with("$ ^C")).count(), 2, "{:?}", (0..f.rows).map(|r| f.row_text(r)).collect::<Vec<_>>());
        assert!(message(key, "garbage").is_err());
        let (_, open) = message(key, "open https%3A%2F%2Fexample.com").unwrap();
        assert_eq!(open.as_deref(), Some("https://example.com"));
        detach(key);
    }

    /// The Linux host names the Super key `Super` on `MetaLeft` (winit), and the page sends that
    /// keydown on; no keyup ever follows. It must not hold Super for every later key: Pat's
    /// Backspace went out as Super+Backspace, Enter as Super+Enter and his letters as nothing.
    #[test]
    fn a_super_press_from_the_field_does_not_hold_super_for_later_keys() {
        use regina_terminal::regina_frame::msg::mods::SUPER;
        /// A modern core's link that keeps what the program was sent.
        struct Wire(std::sync::Arc<Mutex<Vec<u8>>>);
        impl Link for Wire {
            fn supports_echo(&self) -> bool {
                true
            }
            fn send_input(&mut self, bytes: &[u8]) -> Result<u64, LinkDown> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(1)
            }
            fn send_automatic(&mut self, _bytes: &[u8]) {}
            fn resize(&mut self, _cols: u16, _rows: u16) {}
            fn focus(&mut self, _focused: bool) {}
        }
        let sent = std::sync::Arc::new(Mutex::new(Vec::new()));
        let key = "test-super-latch";
        frame(key).unwrap();
        attach(key, 20, 5, Box::new(Wire(sent.clone()))).unwrap();
        // A program in the Kitty keyboard protocol (Claude Code), and one in the legacy one.
        for (push, want) in [(&b"\x1b[>1u"[..], &b"kc\x7f\r"[..]), (b"\x1b[<u", b"kc\x7f\r")] {
            ingest(key, StreamEvent::Data(push.to_vec()));
            sent.lock().unwrap().clear();
            self::key(key, "MetaLeft", "Super", SUPER).unwrap();
            self::key(key, "AltRight", "Compose", 0).unwrap();
            self::key(key, "KeyK", "k", 0).unwrap();
            self::key(key, "KeyC", "c", 0).unwrap();
            self::key(key, "Backspace", "Backspace", 0).unwrap();
            self::key(key, "Enter", "Enter", 0).unwrap();
            assert_eq!(String::from_utf8_lossy(&sent.lock().unwrap()), String::from_utf8_lossy(want), "after {push:?}");
        }
        detach(key);
    }

    #[test]
    fn ctrl_follows_the_screens_release_setting() {
        let key = "test-modifier";
        // Releases after one key.
        assert!(modifier(key, "ctrl", false).unwrap().ctrl);
        assert!(!typed(key, "c").unwrap().ctrl);
        // A tap on a latched Ctrl lets it go.
        assert!(modifier(key, "ctrl", false).unwrap().ctrl);
        assert!(!modifier(key, "ctrl", false).unwrap().ctrl);
        // Kept until tapped again.
        assert!(modifier(key, "ctrl", true).unwrap().ctrl);
        assert!(typed(key, "c").unwrap().ctrl);
        assert!(!modifier(key, "ctrl", true).unwrap().ctrl);
        // Alt, and an ordinary key.
        assert!(modifier(key, "alt", false).unwrap().alt);
        assert!(!modifier(key, "alt", false).unwrap().alt);
        assert!(modifier(key, "tab", false).is_ok() && modifier(key, "nope", false).is_err());
        detach(key);
    }

    /// A `send:` binding of keys.json goes through the same session as typing (the bytes
    /// themselves are checked at regina-terminal's input tests).
    #[test]
    fn a_send_binding_is_accepted_for_an_open_terminal() {
        let key = "test-send";
        frame(key).unwrap();
        attach(key, 20, 5, Box::new(regina_terminal::RecordingLink::new(true))).unwrap();
        assert!(send(key, "\u{1b}b").is_ok());
        detach(key);
    }

    #[test]
    fn an_attached_link_replaces_the_preview() {
        let key = "test-remote";
        frame(key).unwrap();
        attach(key, 20, 5, Box::new(regina_terminal::RecordingLink::new(true))).unwrap();
        ingest(key, StreamEvent::Data(b"remote$ ".to_vec()));
        let v = frame(key).unwrap();
        assert!(!v.preview);
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        assert_eq!(f.row_text(0), "remote$");
        ingest(key, StreamEvent::Closed("exited".into()));
        assert_eq!(frame(key).unwrap().ended, "exited");
        assert!(is_ended(key), "Closed session reports is_ended");
        // Re-attaching on the same connection ID (e.g. after a session/daemon restart) clears ended
        // and restores typing immediately.
        attach_on(key, 20, 5, Box::new(regina_terminal::RecordingLink::new(true)), 1).unwrap();
        assert!(!is_ended(key), "re-attached session is live again");
        assert_eq!(frame(key).unwrap().ended, "");
        assert!(send(key, "a").is_ok());
        detach(key);
    }

    #[test]
    fn frame_reuses_cached_encoding_when_generation_is_unchanged() {
        let key = "test-frame-cache";
        attach(key, 20, 5, Box::new(regina_terminal::RecordingLink::new(true))).unwrap();
        ingest(key, StreamEvent::Data(b"hello".to_vec()));
        let v1 = frame(key).unwrap();
        let builds_after_first = work(key).unwrap().frames;
        assert!(builds_after_first >= 1);

        // Repeated idle frame() calls with no state change must reuse the cached encoding
        // without re-snapshotting libghostty or re-encoding the frame.
        let v2 = frame(key).unwrap();
        let v3 = frame(key).unwrap();
        assert_eq!(v1.frame, v2.frame);
        assert_eq!(v1.frame, v3.frame);
        assert_eq!(work(key).unwrap().frames, builds_after_first, "unchanged generation must not rebuild frame");

        // New output bumps generation and rebuilds once.
        ingest(key, StreamEvent::Data(b" world".to_vec()));
        let v4 = frame(key).unwrap();
        assert_ne!(v1.frame, v4.frame);
        assert_eq!(work(key).unwrap().frames, builds_after_first + 1);
        detach(key);
    }
}
