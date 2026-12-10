//! What the canvas tells the terminal, one message at a time.
//!
//! The GPU module turns touches and hardware keys into these and posts each
//! as a string (`Surface::messages`); the view's `message=` action sends it
//! to the data crate, which parses it with [`Msg::parse`] and acts. The text
//! form is a verb and space-separated fields; free text (a URI, a key name)
//! is percent-encoded so it never contains a space.

/// Which mouse button a report names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    /// No button (plain motion).
    None,
    /// The primary button (a tap).
    Left,
    /// The middle button.
    Middle,
    /// The secondary button.
    Right,
}

/// A mouse report's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    /// A button went down.
    Press,
    /// It came up.
    Release,
    /// The pointer moved (with the button held: a drag).
    Motion,
}

/// A key's transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    /// Pressed.
    Down,
    /// Held and repeating.
    Repeat,
    /// Released.
    Up,
}

/// Modifier bits, as libghostty's `GHOSTTY_MODS` (shift 1, ctrl 2, alt 4, super 8).
pub mod mods {
    /// Shift.
    pub const SHIFT: u16 = 1;
    /// Control.
    pub const CTRL: u16 = 2;
    /// Alt / Option.
    pub const ALT: u16 = 4;
    /// Super / Command / Windows.
    pub const SUPER: u16 = 8;
}

/// One message from the canvas.
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// The grid that fits the canvas now (after a layout, a rotation, a pinch),
    /// with the cell's size in device pixels (for size reports and pixel mouse).
    Size {
        /// Columns.
        cols: u16,
        /// Rows.
        rows: u16,
        /// Cell width in pixels.
        cell_w: u32,
        /// Cell height in pixels.
        cell_h: u32,
    },
    /// A pinch settled on this font size (points), to remember.
    Font(f32),
    /// A pinch over a grid the canvas shows through its viewport (another screen's, larger than this
    /// one: docs/viewer-size.md) settled on this font size for that view, to remember on this device.
    /// The terminal has nothing to do with it.
    ViewFont(f32),
    /// Scroll the scrollback by whole rows: negative toward older output.
    Scroll(i32),
    /// Scroll to the newest output.
    ScrollBottom,
    /// Mouse wheel notches at a cell, reported to a program that asked.
    Wheel {
        /// Column.
        col: u16,
        /// Row.
        row: u16,
        /// Toward older content (the wheel turned up).
        up: bool,
        /// Notches.
        count: u16,
    },
    /// A mouse report at a cell, to a program that asked.
    Mouse {
        /// Press, release or motion.
        action: MouseAction,
        /// Which button.
        button: Button,
        /// Column.
        col: u16,
        /// Row.
        row: u16,
        /// [`mods`] bits.
        mods: u16,
    },
    /// A tap that is not a mouse report and not on a link.
    Tap {
        /// Column.
        col: u16,
        /// Row.
        row: u16,
    },
    /// Start a selection at a cell: a word (long press, double tap) or a
    /// whole line (triple tap), or a single cell.
    SelectStart {
        /// Column.
        col: u16,
        /// Row.
        row: u16,
        /// What unit it grows by.
        unit: SelectUnit,
    },
    /// Move the selection's moving end (a drag after a long press).
    SelectTo {
        /// Column.
        col: u16,
        /// Row.
        row: u16,
    },
    /// Drag one of the handles.
    SelectHandle {
        /// The end handle (else the start one).
        end: bool,
        /// Column.
        col: u16,
        /// Row.
        row: u16,
    },
    /// The finger lifted: the selection is set.
    SelectDone,
    /// Drop the selection.
    SelectClear,
    /// A double or triple tap set a selection: the view opens its menu over it
    /// (Copy), as a long press has the system do. The terminal ignores it.
    SelectMenu,
    /// A secondary click on a cell that is not a mouse report (no program asked
    /// for the mouse, or Shift was held): the view opens its context menu, and
    /// the session notes the link under the pointer.
    Context {
        /// Column.
        col: u16,
        /// Row.
        row: u16,
    },
    /// Open a link.
    Open(String),
    /// A Ctrl+click (Cmd+click on a Mac) on a cell the canvas drew no link on: the session looks at
    /// what is there (a file path not confirmed yet, or one the core did not find) and the app opens
    /// it or says why it does not (docs/file-links.md): a click never does nothing silently.
    OpenAt {
        /// Column.
        col: u16,
        /// Row.
        row: u16,
    },
    /// A hardware key while the canvas has focus (`KeyboardEvent.code` and `.key`).
    Key {
        /// The physical key (`KeyA`, `Enter`, `ArrowUp`).
        code: String,
        /// What it types (`a`, `A`, `Enter`).
        key: String,
        /// [`mods`] bits held.
        mods: u16,
        /// Its transition.
        action: KeyAction,
    },
    /// The canvas gained or lost focus.
    Focus(bool),
    /// How the canvas shows its terminal now ([`view`]): hidden (the app in
    /// the background, the window minimised), visible (on screen, not where
    /// the person works) or focused (in the focused window; posted again on a
    /// press in it: the person is using this terminal here). The core sizes
    /// the PTY for the viewer in use (COMPAT W7a).
    View(u8),
}

/// [`Msg::View`] states, the wire's `VIEW_*`.
pub mod view {
    /// Not on any screen.
    pub const HIDDEN: u8 = 0;
    /// On screen, not where the person works.
    pub const VISIBLE: u8 = 1;
    /// On screen in the focused window or app.
    pub const FOCUSED: u8 = 2;
}

/// A canvas's selection message with where it was made: `top`, the row id
/// ([`crate::Frame::row_base`] plus the scrollback row) of the first row the
/// canvas showed, so the terminal puts the cell on the text that was under
/// the finger even when output moved the view since; and `seq`, the number the
/// terminal reports back in [`crate::Frame::sel_ack`] once it applied it.
/// Only [`Msg::SelectStart`], [`Msg::SelectTo`], [`Msg::SelectHandle`],
/// [`Msg::SelectDone`], [`Msg::SelectClear`] and [`Msg::Tap`] carry one.
pub fn with_origin(m: &Msg, top: i64, seq: u32) -> String {
    let text = m.to_text();
    if carries_origin(m) { format!("{text} @{top}:{seq}") } else { text }
}

/// Whether a message is one [`with_origin`] marks.
pub fn carries_origin(m: &Msg) -> bool {
    matches!(m, Msg::SelectStart { .. } | Msg::SelectTo { .. } | Msg::SelectHandle { .. } | Msg::SelectDone | Msg::SelectClear | Msg::Tap { .. })
}

/// [`with_origin`]'s text back to the message's own text and its (top, seq).
/// Text without one, or whose message carries none, is returned as it is.
pub fn split_origin(text: &str) -> (&str, Option<(i64, u32)>) {
    let Some((head, tail)) = text.rsplit_once(" @") else { return (text, None) };
    let verb = head.split(' ').next().unwrap_or("");
    if !matches!(verb, "select" | "select-to" | "handle" | "select-done" | "select-clear" | "tap") {
        return (text, None);
    }
    match tail.split_once(':').and_then(|(t, s)| Some((t.parse::<i64>().ok()?, s.parse::<u32>().ok()?))) {
        Some(origin) => (head, Some(origin)),
        None => (text, None),
    }
}

/// What a selection grows by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectUnit {
    /// Cell by cell.
    Cell,
    /// Word by word.
    Word,
    /// Line by line.
    Line,
}

fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    if out.is_empty() { "%".into() } else { out }
}

fn dec(s: &str) -> Option<String> {
    if s == "%" {
        return Some(String::new());
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

impl Msg {
    /// The message's text form.
    pub fn to_text(&self) -> String {
        match self {
            Msg::Size { cols, rows, cell_w, cell_h } => format!("size {cols} {rows} {cell_w} {cell_h}"),
            Msg::Font(size) => format!("font {size}"),
            Msg::ViewFont(size) => format!("view-font {size}"),
            Msg::Scroll(n) => format!("scroll {n}"),
            Msg::ScrollBottom => "bottom".into(),
            Msg::Wheel { col, row, up, count } => format!("wheel {col} {row} {} {count}", if *up { "up" } else { "down" }),
            Msg::Mouse { action, button, col, row, mods } => {
                let a = match action {
                    MouseAction::Press => "press",
                    MouseAction::Release => "release",
                    MouseAction::Motion => "motion",
                };
                let b = match button {
                    Button::None => "none",
                    Button::Left => "left",
                    Button::Middle => "middle",
                    Button::Right => "right",
                };
                format!("mouse {a} {b} {col} {row} {mods}")
            }
            Msg::Tap { col, row } => format!("tap {col} {row}"),
            Msg::SelectStart { col, row, unit } => {
                let u = match unit {
                    SelectUnit::Cell => "cell",
                    SelectUnit::Word => "word",
                    SelectUnit::Line => "line",
                };
                format!("select {col} {row} {u}")
            }
            Msg::SelectTo { col, row } => format!("select-to {col} {row}"),
            Msg::SelectHandle { end, col, row } => format!("handle {} {col} {row}", if *end { "end" } else { "start" }),
            Msg::SelectDone => "select-done".into(),
            Msg::SelectClear => "select-clear".into(),
            Msg::SelectMenu => "select-menu".into(),
            Msg::Context { col, row } => format!("context {col} {row}"),
            Msg::Open(uri) => format!("open {}", enc(uri)),
            Msg::OpenAt { col, row } => format!("open-at {col} {row}"),
            Msg::Key { code, key, mods, action } => {
                let a = match action {
                    KeyAction::Down => "down",
                    KeyAction::Repeat => "repeat",
                    KeyAction::Up => "up",
                };
                format!("key {} {} {mods} {a}", enc(code), enc(key))
            }
            Msg::Focus(on) => format!("focus {}", *on as u8),
            Msg::View(state) => format!("view {state}"),
        }
    }

    /// A message back from its text form; `None` for anything else.
    pub fn parse(text: &str) -> Option<Msg> {
        let mut it = text.split(' ');
        let verb = it.next()?;
        let f: Vec<&str> = it.collect();
        let n = |i: usize| f.get(i)?.parse::<u16>().ok();
        let u = |i: usize| f.get(i)?.parse::<u32>().ok();
        let want = |k: usize| f.len() == k;
        Some(match verb {
            "size" if want(4) => Msg::Size { cols: n(0)?, rows: n(1)?, cell_w: u(2)?, cell_h: u(3)? },
            "font" if want(1) => Msg::Font(f[0].parse::<f32>().ok().filter(|v| v.is_finite())?),
            "view-font" if want(1) => Msg::ViewFont(f[0].parse::<f32>().ok().filter(|v| v.is_finite())?),
            "scroll" if want(1) => Msg::Scroll(f[0].parse().ok()?),
            "bottom" if want(0) => Msg::ScrollBottom,
            "wheel" if want(4) => Msg::Wheel {
                col: n(0)?,
                row: n(1)?,
                up: match f[2] {
                    "up" => true,
                    "down" => false,
                    _ => return None,
                },
                count: n(3)?,
            },
            "mouse" if want(5) => Msg::Mouse {
                action: match f[0] {
                    "press" => MouseAction::Press,
                    "release" => MouseAction::Release,
                    "motion" => MouseAction::Motion,
                    _ => return None,
                },
                button: match f[1] {
                    "none" => Button::None,
                    "left" => Button::Left,
                    "middle" => Button::Middle,
                    "right" => Button::Right,
                    _ => return None,
                },
                col: n(2)?,
                row: n(3)?,
                mods: n(4)?,
            },
            "tap" if want(2) => Msg::Tap { col: n(0)?, row: n(1)? },
            "select" if want(3) => Msg::SelectStart {
                col: n(0)?,
                row: n(1)?,
                unit: match f[2] {
                    "cell" => SelectUnit::Cell,
                    "word" => SelectUnit::Word,
                    "line" => SelectUnit::Line,
                    _ => return None,
                },
            },
            "select-to" if want(2) => Msg::SelectTo { col: n(0)?, row: n(1)? },
            "handle" if want(3) => Msg::SelectHandle {
                end: match f[0] {
                    "end" => true,
                    "start" => false,
                    _ => return None,
                },
                col: n(1)?,
                row: n(2)?,
            },
            "select-done" if want(0) => Msg::SelectDone,
            "select-clear" if want(0) => Msg::SelectClear,
            "select-menu" if want(0) => Msg::SelectMenu,
            "context" if want(2) => Msg::Context { col: n(0)?, row: n(1)? },
            "open" if want(1) => Msg::Open(dec(f[0])?),
            "open-at" if want(2) => Msg::OpenAt { col: n(0)?, row: n(1)? },
            "key" if want(4) => Msg::Key {
                code: dec(f[0])?,
                key: dec(f[1])?,
                mods: n(2)?,
                action: match f[3] {
                    "down" => KeyAction::Down,
                    "repeat" => KeyAction::Repeat,
                    "up" => KeyAction::Up,
                    _ => return None,
                },
            },
            "focus" if want(1) => Msg::Focus(match f[0] {
                "1" => true,
                "0" => false,
                _ => return None,
            }),
            "view" if want(1) => Msg::View(match f[0] {
                "0" => view::HIDDEN,
                "1" => view::VISIBLE,
                "2" => view::FOCUSED,
                _ => return None,
            }),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every() -> Vec<Msg> {
        vec![
            Msg::Size { cols: 48, rows: 47, cell_w: 23, cell_h: 48 },
            Msg::Font(14.5),
            Msg::ViewFont(10.5),
            Msg::Scroll(-3),
            Msg::Scroll(7),
            Msg::ScrollBottom,
            Msg::Wheel { col: 1, row: 2, up: true, count: 3 },
            Msg::Wheel { col: 0, row: 0, up: false, count: 1 },
            Msg::Mouse { action: MouseAction::Press, button: Button::Left, col: 4, row: 5, mods: mods::CTRL },
            Msg::Mouse { action: MouseAction::Motion, button: Button::None, col: 4, row: 6, mods: 0 },
            Msg::Mouse { action: MouseAction::Release, button: Button::Right, col: 0, row: 0, mods: 5 },
            Msg::Tap { col: 9, row: 10 },
            Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word },
            Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Line },
            Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Cell },
            Msg::SelectTo { col: 2, row: 3 },
            Msg::SelectHandle { end: true, col: 5, row: 6 },
            Msg::SelectHandle { end: false, col: 0, row: 6 },
            Msg::SelectDone,
            Msg::SelectClear,
            Msg::SelectMenu,
            Msg::Open("https://example.com/a b?c=d&e=%f".into()),
            Msg::Open(String::new()),
            Msg::Context { col: 12, row: 3 },
            Msg::OpenAt { col: 7, row: 2 },
            Msg::Key { code: "KeyA".into(), key: "a".into(), mods: 0, action: KeyAction::Down },
            Msg::Key { code: "Space".into(), key: " ".into(), mods: mods::SHIFT, action: KeyAction::Repeat },
            Msg::Key { code: "".into(), key: "é".into(), mods: 0, action: KeyAction::Up },
            Msg::Focus(true),
            Msg::Focus(false),
            Msg::View(view::HIDDEN),
            Msg::View(view::VISIBLE),
            Msg::View(view::FOCUSED),
        ]
    }

    #[test]
    fn every_message_round_trips_through_its_text() {
        for m in every() {
            let t = m.to_text();
            assert!(!t.contains("  ") && !t.ends_with(' '), "{t:?}");
            assert_eq!(Msg::parse(&t).as_ref(), Some(&m), "{t:?}");
        }
    }

    #[test]
    fn malformed_messages_are_refused() {
        for bad in [
            "",
            "size 1 2 3",
            "size 1 2 3 4 5",
            "size -1 2 3 4",
            "scroll x",
            "wheel 1 2 sideways 1",
            "mouse hover left 1 1 0",
            "mouse press thumb 1 1 0",
            "select 1 1 paragraph",
            "handle middle 1 1",
            "open a b",
            "open %zz",
            "open %ff",
            "key KeyA a 0 sideways",
            "focus 2",
            "view 3",
            "view",
            "view focused",
            "font NaN",
            "font inf",
            "nope",
            "bottom now",
        ] {
            assert_eq!(Msg::parse(bad), None, "{bad:?} parsed");
        }
    }

    #[test]
    fn a_selection_message_carries_where_it_was_made_and_comes_back_whole() {
        let m = Msg::SelectTo { col: 4, row: 2 };
        let t = with_origin(&m, 120, 7);
        assert_eq!(t, "select-to 4 2 @120:7");
        assert_eq!(split_origin(&t), ("select-to 4 2", Some((120, 7))));
        assert_eq!(Msg::parse(split_origin(&t).0), Some(m));
        // A row id below zero (history was put in above the first row it named).
        assert_eq!(split_origin("tap 1 1 @-3:2"), ("tap 1 1", Some((-3, 2))));
        // Other messages are never marked, and never mistaken for marked ones.
        assert_eq!(with_origin(&Msg::Scroll(-2), 1, 1), "scroll -2");
        assert_eq!(split_origin("open @1:2"), ("open @1:2", None));
        assert_eq!(split_origin("select-done"), ("select-done", None));
        assert_eq!(split_origin("select-done @x:1"), ("select-done @x:1", None));
    }
}
