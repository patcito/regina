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
    Remote,
}

struct Entry {
    session: TerminalSession<BoxedLink>,
    conn: Conn,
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
    let mut r = registry();
    let settings = r.settings.clone();
    let session = TerminalSession::new(cols, rows, link, settings).map_err(|e| e.to_string())?;
    r.previews.remove(key);
    r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Remote });
    Ok(())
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
        r.sessions.insert(key.to_string(), Entry { session, conn: Conn::Preview });
    }
    let preview = r.previews.get(key).cloned();
    let entry = r.sessions.get_mut(key).unwrap();
    let now = Instant::now();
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
    };
    Ok((out, view))
}

/// The frame of `key`.
pub fn frame(key: &str) -> Result<View, String> {
    with(key, |_, _| ()).map(|(_, v)| v)
}

/// A canvas message for `key`; answers the frame after it, and a URI to open
/// when the message was a tap on a link.
pub fn message(key: &str, text: &str) -> Result<(View, Option<String>), String> {
    // Not the text itself: a key message carries what was typed.
    let msg = Msg::parse(text)
        .ok_or_else(|| format!("not a canvas message ({:?}...)", text.split(' ').next().unwrap_or_default()))?;
    let open = match &msg {
        Msg::Open(uri) => Some(uri.clone()),
        _ => None,
    };
    with(key, |s, now| {
        s.msg(&msg, now);
    })
    .map(|(_, v)| (v, open))
}

/// The soft keyboard's field for `key` changed.
pub fn field(key: &str, value: &str, composing: bool) -> Result<View, String> {
    with(key, |s, now| {
        s.field_input(value, composing, now);
    })
    .map(|(_, v)| v)
}

/// An accessory bar key for `key`.
pub fn accessory(key: &str, name: &str) -> Result<View, String> {
    if regina_terminal::keys::accessory(name).is_none() {
        return Err(format!("no accessory key {name:?}"));
    }
    with(key, |s, now| {
        s.accessory(name, now);
    })
    .map(|(_, v)| v)
}


/// A key the input field heard (a hardware keyboard, or a soft keyboard's
/// named key): by `KeyboardEvent.code` and `.key`, with its modifiers.
pub fn key(key: &str, code: &str, name: &str, mods: u16) -> Result<View, String> {
    with(key, |s, now| {
        s.key(code, name, mods, regina_terminal::regina_frame::msg::KeyAction::Down, now);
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

    #[test]
    fn the_preview_echoes_typing_through_the_whole_path() {
        let key = "test-preview";
        let v = frame(key).unwrap();
        assert!(v.preview);
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        assert!(f.row_text(0).starts_with("Regina local preview"));
        // The canvas sizes the grid; the field types; the bar sends Enter.
        message(key, "size 40 10 20 40").unwrap();
        let z = regina_terminal::field::SENTINEL;
        field(key, &format!("{z}ls"), false).unwrap();
        let v = accessory(key, "tab").unwrap();
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        assert_eq!((f.cols, f.rows), (40, 10));
        let rows: Vec<String> = (0..f.rows).map(|r| f.row_text(r)).collect();
        let at = rows.iter().position(|r| r.ends_with("$ ls")).unwrap_or_else(|| panic!("{rows:?}"));
        field(key, &format!("{z}\n"), false).unwrap();
        let v = frame(key).unwrap();
        let f = regina_terminal::regina_frame::Frame::decode(&v.frame).unwrap();
        assert_eq!(f.row_text(at as u16 + 1), "ls: not connected to a host");
        // Ctrl from the bar latches, then lets go.
        assert!(accessory(key, "ctrl").unwrap().ctrl);
        assert!(!field(key, &format!("{z}c"), false).unwrap().ctrl);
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
