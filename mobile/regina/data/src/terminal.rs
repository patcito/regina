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
use regina_terminal::{Link, LinkDown, Settings, StreamEvent, TerminalSession};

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

struct Entry {
    session: TerminalSession<BoxedLink>,
    conn: Conn,
    /// The grid size the session last had (what the canvas reported).
    size: (u16, u16),
    /// The canvas reported its size (so an attach can use it).
    reported: bool,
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
    settings: Settings,
}

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    static R: std::sync::OnceLock<Mutex<Registry>> = std::sync::OnceLock::new();
    let r = R.get_or_init(|| Mutex::new(Registry { sessions: HashMap::new(), previews: HashMap::new(), settings: Settings::default() }));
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
    let mut r = registry();
    let settings = r.settings.clone();
    let session = TerminalSession::new(cols, rows, link, settings).map_err(|e| e.to_string())?;
    r.previews.remove(key);
    r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Remote(tag), size: (cols, rows), reported: true });
    Ok(())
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
    let settings = r.settings.clone();
    let sent = std::sync::Arc::new(Mutex::new(Vec::new()));
    let link: BoxedLink = Box::new(CoreLink(sent.clone()));
    let session = TerminalSession::new(cols, rows, link, settings).map_err(|e| e.to_string())?;
    r.previews.remove(key);
    r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Core { sent, painted: Vec::new() }, size: (cols, rows), reported: true });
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

/// One frame of `key`'s attach stream.
pub fn ingest(key: &str, event: StreamEvent) {
    if let Some(e) = registry().sessions.get_mut(key) {
        e.session.ingest(event, Instant::now());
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
}

/// New settings for every session (theme, prediction).
#[allow(dead_code)] // for the settings screen
pub fn set_settings(settings: Settings) {
    let mut r = registry();
    for e in r.sessions.values_mut() {
        e.session.set_settings(settings.clone());
    }
    r.settings = settings;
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
}

fn with<T>(key: &str, f: impl FnOnce(&mut TerminalSession<BoxedLink>, Instant) -> T) -> Result<(T, View), String> {
    let mut r = registry();
    if !r.sessions.contains_key(key) {
        // Nothing attached this key: the local preview.
        let lb = std::sync::Arc::new(Mutex::new(Loopback::default()));
        let settings = r.settings.clone();
        let link: BoxedLink = Box::new(Shared(lb.clone()));
        let mut session = TerminalSession::new(80, 24, link, settings).map_err(|e| e.to_string())?;
        session.ingest(StreamEvent::Data(Loopback::greeting()), Instant::now());
        r.previews.insert(key.to_string(), lb);
        r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Preview, size: (80, 24), reported: false });
    }
    let preview = r.previews.get(key).cloned();
    let entry = r.sessions.get_mut(key).unwrap();
    let now = Instant::now();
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
    let frame = s.frame();
    entry.size = (frame.cols, frame.rows);
    let view = View {
        frame: frame.encode(),
        title: s.title().to_string(),
        selection: frame.selection_text.clone(),
        ended: match (s.ended(), s.offline()) {
            (Some(why), _) => why.to_string(),
            (None, true) => "offline".into(),
            _ => String::new(),
        },
        ctrl: frame.mode(modes::CTRL),
        alt: frame.mode(modes::ALT),
        predicting: frame.mode(modes::PREDICTING),
        preview: matches!(entry.conn, Conn::Preview),
        generation: s.generation() as f64,
        reset: s.field_reset().unwrap_or_default(),
        restock: s.field_restock().unwrap_or_default(),
        copy: String::new(),
    };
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
    let settings = r.settings.clone();
    let session = TerminalSession::new(80, 24, Box::new(NullLink) as BoxedLink, settings).map_err(|e| e.to_string())?;
    r.previews.remove(key);
    r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Waiting, size: (80, 24), reported: false });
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
        _ => {}
    }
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
    let open = match &msg {
        Msg::Open(uri) => Some(uri.clone()),
        _ => None,
    };
    let sized = matches!(msg, Msg::Size { .. });
    let out = with(key, |s, now| {
        s.msg(&msg, now);
    });
    if sized {
        // The canvas knows its grid: a paired host's terminal attaches at it.
        if let Some(e) = registry().sessions.get_mut(key) {
            e.reported = true;
        }
    }
    out.map(|(_, v)| (v, open))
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
/// named key): by `KeyboardEvent.code` and `.key`, with its modifiers.
pub fn key(key: &str, code: &str, name: &str, mods: u16) -> Result<View, String> {
    if let Some(a) = chord(code, mods, &|| selecting(key)) {
        return act(key, a);
    }
    with(key, |s, now| {
        s.key(code, name, mods, regina_terminal::regina_frame::msg::KeyAction::Down, now);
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
/// The clipboard's text pasted into `key`.
pub fn paste(key: &str, text: &str) -> Result<View, String> {
    with(key, |s, now| {
        s.paste(text, now);
    })
    .map(|(_, v)| v)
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

    #[test]
    fn copy_with_nothing_selected_copies_nothing() {
        let v = message("test-copy-none", "copy").unwrap().0;
        assert_eq!(v.copy, "");
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    fn the_paste_shortcut_types_the_clipboard_into_the_terminal() {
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
        detach(key);
    }
}
