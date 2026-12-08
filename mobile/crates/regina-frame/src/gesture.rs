//! The terminal canvas's touch gestures, as a pure state machine fed raw
//! pointer events (Exact's `InputEvent::Pointer`, in canvas points) and the
//! display clock, producing [`Msg`]s for the terminal.
//!
//! One finger:
//! - **tap**: opens a link under it (once no second tap follows, within
//!   [`MULTI_TAP_MS`]), or (a program that asked for the mouse) clicks there,
//!   or else is a plain [`Msg::Tap`] (the view shows the keyboard). Two taps
//!   select a word, or the whole URL under them, wrapped rows and all (on a
//!   link even when the program has the mouse); three a line. Either then asks
//!   the view for its menu ([`Msg::SelectMenu`]: Copy).
//! - **long press** (held still for [`LONG_PRESS_MS`]): selects the word,
//!   and the drag that follows extends the selection; lifting sets it and
//!   asks the view for its menu ([`Msg::SelectMenu`]), as a double tap does.
//! - **drag**: scrolls the scrollback smoothly, with momentum after a fling.
//!   With a program that asked for the mouse it turns the program's wheel,
//!   one notch per row of travel (a fling too), as two fingers do: a finger
//!   dragged to scroll was a mouse drag, and tmux, vim or less selected text
//!   under it (the owner: "it selects text when I drag my finger to scroll").
//!   Text is selected with a long press, whether the program has the mouse
//!   or not. A mouse or a trackpad ([`Gesture::mouse`]) still drags.
//! - **on a selection handle**: drags that end of the selection; lifting asks
//!   for the menu again. Nothing asks for it while the finger is down.
//!
//! Two fingers:
//! - **pinch**: changes the font size ([`Gesture::zoom`] while pinching,
//!   [`Msg::Font`] when the fingers lift).
//! - **drag**: scrolls; with a program that asked for the mouse, sends it
//!   wheel notches, one per row of travel.

use crate::metrics::{Layout, clamp_font};
use crate::msg::{Button, MouseAction, Msg, SelectUnit, mods as modbits};

/// How far a finger may wander and still tap or long-press, in points.
pub const SLOP: f32 = 8.0;
/// How long a still finger takes to start a selection: under Android's own long
/// press (400 ms, when Exact opens the terminal's menu and takes the touch), so
/// the word is selected first and the menu that opens offers to copy it. At
/// 450 ms the menu always won, and a long press never selected anything.
pub const LONG_PRESS_MS: f64 = 350.0;
/// Taps closer than this in time count as a double or triple tap.
pub const MULTI_TAP_MS: f64 = 320.0;
/// A handle is grabbed within this distance of its point, in points.
pub const HANDLE_REACH: f32 = 28.0;
/// Momentum: the fling's speed decays by this factor per second.
const FRICTION_PER_S: f32 = 0.06;
/// How far a mouse may move during a click and still be a click, in points.
pub const MOUSE_SLOP: f32 = 3.0;
/// Below this speed (points per second) a fling stops.
const MIN_FLING: f32 = 40.0;

/// A selection handle's viewport cell (column, row), when it shows.
pub type Handle = Option<(u16, u16)>;

/// What the recognizer needs to know about the terminal right now.
#[derive(Clone, Copy)]
pub struct View<'a> {
    /// Where the grid is.
    pub layout: Layout,
    /// The program asked for mouse reports.
    pub mouse: bool,
    /// The selection's handles, in viewport cells.
    pub handles: (Handle, Handle),
    /// The link under a cell, if any.
    pub link_at: &'a dyn Fn(u16, u16) -> Option<String>,
    /// The font size now, in points (with [`View::camera`], the viewport's: what a pinch starts from).
    pub font: f32,
    /// The canvas shows the grid through a viewport (a grid larger than it, another screen's:
    /// [`crate::viewport`]); the function says which cells are blank. One finger then moves the
    /// viewport ([`Gesture::take_camera`]) and goes on to scroll the scrollback once the viewport is
    /// at its edge ([`Gesture::scroll_rest`]); a pinch zooms the viewport ([`Gesture::view_zoom`],
    /// [`Msg::ViewFont`]); a double tap on a blank cell toggles between the whole grid and the
    /// readable view. Selection, links and handles are unchanged: the layout already maps points
    /// through the viewport.
    pub camera: Option<&'a dyn Fn(u16, u16) -> bool>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Touch {
    id: u32,
    x: f32,
    y: f32,
}

#[derive(Clone, Debug, PartialEq)]
enum State {
    Idle,
    /// One finger down, not yet a gesture.
    Pressed { touch: Touch, start: (f32, f32), at: f64 },
    /// One finger scrolling.
    Panning { touch: Touch },
    /// Selecting after a long press.
    Selecting { touch: Touch, cell: (u16, u16) },
    /// Dragging a handle.
    Handle { touch: Touch, end: bool, cell: (u16, u16) },
    /// Two fingers: a pinch or a two-finger scroll, decided by what moves.
    Two { a: Touch, b: Touch, dist0: f32, mid0: (f32, f32), pinching: bool, scrolling: bool },
    /// Fingers lifted from a two-finger gesture: ignore the rest until all are up.
    Draining { down: Vec<u32> },
    /// A mouse's left button is down and has not moved: a click, or the start of a drag.
    Click { start: (f32, f32), cell: (u16, u16), opening: bool },
    /// A button held while the program has the mouse: its press went to the program.
    MouseHeld { button: Button, cell: (u16, u16) },
}

/// The recognizer.
#[derive(Debug)]
pub struct Gesture {
    state: State,
    /// Points scrolled not yet sent as whole rows (positive: content moved down).
    pending: f32,
    /// Points a wheel moved not yet sent as whole rows (positive: down). A
    /// macOS trackpad sends many small pixel deltas; they add up here.
    wheeled: f32,
    /// Recent one-finger samples (time, y) for the fling's speed.
    samples: Vec<(f64, f32)>,
    /// The fling's speed in points per second, and when it was last advanced.
    fling: Option<(f32, f64)>,
    /// Where the finger lifted for the fling: where a program's wheel turns.
    fling_at: (f32, f32),
    /// Recent taps (time, cell) for double and triple taps.
    taps: Vec<(f64, (u16, u16))>,
    /// A tap on a link, opened once no second tap follows ([`MULTI_TAP_MS`]):
    /// a double tap on a link selects it instead of leaving for the browser.
    open_after: Option<(f64, String)>,
    /// The pinch's scale against the font when it began.
    zoom: Option<f32>,
    zoom_base: f32,
    /// The pinch zooms the viewport ([`View::camera`]), not the font.
    zoom_camera: bool,
    /// One finger's travel not yet taken by the canvas's viewport ([`Gesture::take_camera`]), and a
    /// double tap that asked to toggle the whole grid and the readable view.
    moved: (f32, f32),
    toggle: bool,
    /// The mouse buttons held after the last mouse event (the web's bit mask).
    buttons: u32,
    /// Consecutive left clicks at one place: when the last began, where, how many.
    clicks: (f64, (u16, u16), u8),
}

impl Default for Gesture {
    fn default() -> Self {
        Self::new()
    }
}

/// A pointer's phase, as Exact's `PointerPhase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Contact began.
    Down,
    /// It moved.
    Move,
    /// It ended.
    Up,
    /// The platform cancelled it.
    Cancel,
}

impl Gesture {
    /// Nothing touching.
    pub fn new() -> Gesture {
        Gesture {
            state: State::Idle,
            pending: 0.0,
            wheeled: 0.0,
            samples: Vec::new(),
            fling: None,
            fling_at: (0.0, 0.0),
            taps: Vec::new(),
            open_after: None,
            zoom: None,
            zoom_base: 0.0,
            zoom_camera: false,
            moved: (0.0, 0.0),
            toggle: false,
            buttons: 0,
            clicks: (f64::NEG_INFINITY, (0, 0), 0),
        }
    }

    /// How far the grid is drawn shifted down right now, in points (less than
    /// a row either way): the part of a scroll not yet sent as a whole row.
    pub fn shift(&self) -> f32 {
        self.pending
    }

    /// The font size to preview while pinching (`None` when not pinching).
    pub fn zoom(&self) -> Option<f32> {
        self.zoom.filter(|_| !self.zoom_camera)
    }

    /// The viewport's font size to preview while pinching it ([`View::camera`]).
    pub fn view_zoom(&self) -> Option<f32> {
        self.zoom.filter(|_| self.zoom_camera)
    }

    /// What a finger did to the viewport since the last call: its travel in points (right and
    /// down positive: the grid follows the finger), and whether a double tap asked to toggle the
    /// whole grid and the readable view.
    pub fn take_camera(&mut self) -> ((f32, f32), bool) {
        (std::mem::take(&mut self.moved), std::mem::take(&mut self.toggle))
    }

    /// The part of a finger's travel `dy` the viewport could not take (it is at its top or
    /// bottom): the scrollback scrolls, or a program with the mouse hears its wheel, as without a
    /// viewport.
    pub fn scroll_rest(&mut self, view: &View, dy: f32, at: (f32, f32)) -> Vec<Msg> {
        let mut out = Vec::new();
        let plain = View { camera: None, ..*view };
        self.pan(&plain, 0.0, dy, at, &mut out);
        out
    }

    /// A fling is still moving: the canvas should keep calling [`Gesture::tick`].
    pub fn animating(&self) -> bool {
        // A finger held still is waiting for its long press: the canvas ticks
        // at its full rate so the press starts on time (an idle canvas draws a
        // few frames a second, which put the selection after Android's menu).
        // A tap on a link waits for a second one: ticking opens it on time.
        self.fling.is_some() || self.open_after.is_some() || matches!(self.state, State::Pressed { .. })
    }

    /// A finger or the mouse is placing a selection: `Some(None)` when it
    /// moves the selection's end (a drag after a long press, a mouse drag),
    /// `Some(Some(end))` when it drags a handle (the end one, else the start).
    pub fn placing(&self) -> Option<Option<bool>> {
        match self.state {
            State::Selecting { .. } => Some(None),
            State::Handle { end, .. } => Some(Some(end)),
            _ => None,
        }
    }

    /// The canvas went away or lost the pointer: forget everything in flight.
    pub fn reset(&mut self) -> Vec<Msg> {
        let mut out = Vec::new();
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Selecting { .. } | State::Handle { .. } => out.push(Msg::SelectDone),
            State::MouseHeld { button, cell } => out.push(mouse(MouseAction::Release, button, cell)),
            _ => {}
        }
        self.buttons = 0;
        self.fling = None;
        self.open_after = None;
        self.zoom = None;
        self.zoom_camera = false;
        self.moved = (0.0, 0.0);
        self.toggle = false;
        self.pending = 0.0;
        self.wheeled = 0.0;
        out
    }

    /// One pointer event.
    pub fn pointer(&mut self, view: &View, id: u32, phase: Phase, x: f32, y: f32, at: f64) -> Vec<Msg> {
        let mut out = Vec::new();
        let cell_h = view.layout.cell_h;
        let cell = |x: f32, y: f32| view.layout.cell_at(x, y, 0.0);
        let state = std::mem::replace(&mut self.state, State::Idle);
        self.state = match (state, phase) {
            (State::Idle, Phase::Down) => {
                // A touch stops a fling where it is.
                self.fling = None;
                self.settle(view, &mut out);
                let touch = Touch { id, x, y };
                let grab = [(false, view.handles.0), (true, view.handles.1)].into_iter().find_map(|(end, h)| {
                    let (c, r) = h?;
                    let (hx, hy) = view.layout.cell_origin(c + end as u16, r + 1);
                    (((hx - x).powi(2) + (hy - y).powi(2)).sqrt() <= HANDLE_REACH).then_some(end)
                });
                match grab {
                    Some(end) => State::Handle { touch, end, cell: cell(x, y) },
                    None => {
                        self.samples.clear();
                        self.samples.push((at, y));
                        State::Pressed { touch, start: (x, y), at }
                    }
                }
            }
            (State::Pressed { touch, start, at: t0 }, Phase::Move) if touch.id == id => {
                let moved = ((x - start.0).powi(2) + (y - start.1).powi(2)).sqrt() > SLOP;
                if !moved {
                    if at - t0 >= LONG_PRESS_MS {
                        self.long_press(view, Touch { id, x, y }, &mut out)
                    } else {
                        State::Pressed { touch: Touch { id, x, y }, start, at: t0 }
                    }
                } else {
                    self.open_after = None;
                    self.samples.push((at, y));
                    self.pan(view, x - start.0, y - start.1, (x, y), &mut out);
                    State::Panning { touch: Touch { id, x, y } }
                }
            }
            (State::Pressed { touch, at: t0, .. }, Phase::Up) if touch.id == id => {
                if at - t0 >= LONG_PRESS_MS {
                    let s = self.long_press(view, touch, &mut out);
                    if matches!(s, State::Selecting { .. }) {
                        out.push(Msg::SelectDone);
                        out.push(Msg::SelectMenu);
                    }
                } else {
                    self.tap(view, cell(touch.x, touch.y), t0, at, &mut out);
                }
                State::Idle
            }
            (State::Pressed { touch, .. } | State::Panning { touch }, Phase::Down) if touch.id != id => {
                self.fling = None;
                self.settle(view, &mut out);
                self.two(view, touch, Touch { id, x, y })
            }
            (State::Panning { touch }, Phase::Move) if touch.id == id => {
                self.samples.push((at, y));
                self.samples.retain(|(t, _)| at - t <= 100.0);
                self.pan(view, x - touch.x, y - touch.y, (x, y), &mut out);
                State::Panning { touch: Touch { id, x, y } }
            }
            (State::Panning { touch }, Phase::Up) if touch.id == id => {
                self.samples.push((at, y));
                self.samples.retain(|(t, _)| at - t <= 100.0);
                let speed = match (self.samples.first(), self.samples.last()) {
                    (Some(&(t0, y0)), Some(&(t1, y1))) if t1 - t0 > 10.0 => (y1 - y0) / ((t1 - t0) as f32 / 1000.0),
                    _ => 0.0,
                };
                if speed.abs() >= MIN_FLING * 4.0 {
                    self.fling = Some((speed, at));
                    self.fling_at = (x, y);
                } else {
                    self.settle(view, &mut out);
                }
                State::Idle
            }
            (State::Selecting { touch, cell: c }, Phase::Move) if touch.id == id => {
                let now = cell(x, y);
                if now != c {
                    out.push(Msg::SelectTo { col: now.0, row: now.1 });
                }
                State::Selecting { touch: Touch { id, x, y }, cell: now }
            }
            // The finger lifted off the selection it placed (a drag after a long press, a handle): the
            // view offers Copy and, unless turned off, copies it once it has stayed still for a moment
            // (docs/selection.md, "Copying on a phone"). A cancelled contact only sets the selection.
            (State::Selecting { touch, .. } | State::Handle { touch, .. }, Phase::Up | Phase::Cancel)
                if touch.id == id =>
            {
                out.push(Msg::SelectDone);
                if phase == Phase::Up {
                    out.push(Msg::SelectMenu);
                }
                State::Idle
            }
            (State::Handle { touch, end, cell: c }, Phase::Move) if touch.id == id => {
                let now = cell(x, y);
                if now != c {
                    out.push(Msg::SelectHandle { end, col: now.0, row: now.1 });
                }
                State::Handle { touch: Touch { id, x, y }, end, cell: now }
            }
            (State::Two { a, b, dist0, mid0, pinching, scrolling }, Phase::Move) if id == a.id || id == b.id => {
                let (a, b) = if id == a.id { (Touch { id, x, y }, b) } else { (a, Touch { id, x, y }) };
                let dist = ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt().max(1.0);
                let mid = ((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
                let ratio = dist / dist0;
                let pinching = pinching || (!scrolling && (ratio - 1.0).abs() > 0.12);
                let scrolling = scrolling || (!pinching && (mid.1 - mid0.1).abs() > SLOP);
                let mut mid0 = mid0;
                if pinching {
                    self.zoom = Some(clamp_font(self.zoom_base * ratio));
                } else if scrolling {
                    let dy = mid.1 - mid0.1;
                    mid0 = mid;
                    if view.mouse {
                        self.pending += dy;
                        let rows = (self.pending / cell_h).trunc();
                        if rows != 0.0 {
                            self.pending -= rows * cell_h;
                            let (col, row) = cell(mid.0, mid.1);
                            out.push(Msg::Wheel { col, row, up: rows > 0.0, count: rows.abs() as u16 });
                        }
                    } else {
                        self.scroll_by(dy, cell_h, &mut out);
                    }
                }
                State::Two { a, b, dist0, mid0, pinching, scrolling }
            }
            (State::Two { a, b, pinching, .. }, Phase::Up | Phase::Cancel) if id == a.id || id == b.id => {
                if pinching && let Some(z) = self.zoom.take() {
                    out.push(if self.zoom_camera { Msg::ViewFont(z) } else { Msg::Font(z) });
                }
                self.zoom_camera = false;
                self.settle(view, &mut out);
                State::Draining { down: vec![if id == a.id { b.id } else { a.id }] }
            }
            (State::Draining { mut down }, Phase::Up | Phase::Cancel) => {
                down.retain(|d| *d != id);
                if down.is_empty() { State::Idle } else { State::Draining { down } }
            }
            (State::Draining { mut down }, Phase::Down) => {
                down.push(id);
                State::Draining { down }
            }
            (State::Pressed { touch, .. } | State::Panning { touch }, Phase::Cancel) if touch.id == id => {
                self.settle(view, &mut out);
                State::Idle
            }
            (s @ State::Selecting { .. } | s @ State::Handle { .. }, Phase::Down) => {
                // A second finger during a selection is ignored.
                s
            }
            (s, _) => s,
        };
        out
    }

    /// The display clock moved: a long press that has waited long enough
    /// begins, and a fling advances.
    pub fn tick(&mut self, view: &View, now: f64) -> Vec<Msg> {
        let mut out = Vec::new();
        // Not while a finger is down: it may be the second tap, which [`Gesture::tap`] counts from its press.
        if !matches!(self.state, State::Pressed { .. })
            && self.open_after.as_ref().is_some_and(|(t, _)| now - t > MULTI_TAP_MS)
            && let Some((_, uri)) = self.open_after.take()
        {
            out.push(Msg::Open(uri));
        }
        if let State::Pressed { touch, at, .. } = self.state.clone()
            && now - at >= LONG_PRESS_MS
        {
            self.state = self.long_press(view, touch, &mut out);
        }
        if let Some((speed, last)) = self.fling {
            let dt = ((now - last) / 1000.0).clamp(0.0, 0.1) as f32;
            let speed = speed * FRICTION_PER_S.powf(dt);
            let at = self.fling_at;
            self.pan(view, 0.0, speed * dt, at, &mut out);
            if speed.abs() < MIN_FLING {
                self.fling = None;
                self.settle(view, &mut out);
            } else {
                self.fling = Some((speed, now));
            }
        }
        out
    }

    /// The scroll can go no further this way (the data side clamped it): drop
    /// the part-row shift and the fling, so the grid does not hang off its edge.
    pub fn hit_edge(&mut self) {
        self.pending = 0.0;
        self.fling = None;
    }

    /// One event of a real mouse (Exact's `PointerKind::Mouse`), with the
    /// buttons held after it (the web's mask: 1 left, 2 right, 4 middle) and
    /// the [`modbits`] held. A desktop terminal's mouse:
    /// - a program that asked for the mouse gets presses, motion and releases
    ///   of every button, unless Shift is held (then the terminal selects);
    /// - otherwise the left button selects: a drag selects cells, a double
    ///   click a word, a triple click a line (a drag after either extends by
    ///   that unit), a plain click is a [`Msg::Tap`], and Ctrl+click opens a link.
    ///
    /// The wheel is not a pointer event and is handled by the canvas.
    #[allow(clippy::too_many_arguments)]
    pub fn mouse(&mut self, view: &View, phase: Phase, buttons: u32, held: u16, x: f32, y: f32, at: f64) -> Vec<Msg> {
        const LEFT: u32 = 1;
        const RIGHT: u32 = 2;
        const MIDDLE: u32 = 4;
        let mut out = Vec::new();
        let before = std::mem::replace(&mut self.buttons, buttons);
        let c = view.layout.cell_at(x, y, 0.0);
        let report = view.mouse && held & modbits::SHIFT == 0;
        let with_mods = |action, button, cell: (u16, u16)| Msg::Mouse { action, button, col: cell.0, row: cell.1, mods: held };
        let state = std::mem::replace(&mut self.state, State::Idle);
        self.state = match (state, phase) {
            (State::Idle, Phase::Down) => {
                self.fling = None;
                let pressed = buttons & !before;
                let button = if pressed & LEFT != 0 {
                    Button::Left
                } else if pressed & MIDDLE != 0 {
                    Button::Middle
                } else if pressed & RIGHT != 0 {
                    Button::Right
                } else {
                    return out;
                };
                let opening = button == Button::Left && held & (modbits::CTRL | modbits::SUPER) != 0;
                // Ctrl+click (Cmd+click on a Mac) on a link opens it even when the program has the mouse;
                // off a link, the click still goes to the program (unless Shift is held).
                if report && !(opening && (view.link_at)(c.0, c.1).is_some()) {
                    out.push(with_mods(MouseAction::Press, button, c));
                    State::MouseHeld { button, cell: c }
                } else if button == Button::Left {
                    let (t0, at_cell, n) = self.clicks;
                    let follows = at - t0 <= MULTI_TAP_MS && at_cell == c;
                    let n = if follows { n.saturating_add(1) } else { 1 };
                    self.clicks = (at, c, if n >= 3 { 0 } else { n });
                    if n >= 2 {
                        let unit = if n == 2 { SelectUnit::Word } else { SelectUnit::Line };
                        out.push(Msg::SelectStart { col: c.0, row: c.1, unit });
                        State::Selecting { touch: Touch { id: 0, x, y }, cell: c }
                    } else {
                        State::Click { start: (x, y), cell: c, opening }
                    }
                } else {
                    // A secondary click the program did not ask for: the view's context menu.
                    if button == Button::Right {
                        out.push(Msg::Context { col: c.0, row: c.1 });
                    }
                    State::Idle
                }
            }
            (State::Click { start, cell, opening }, Phase::Move) => {
                if ((x - start.0).powi(2) + (y - start.1).powi(2)).sqrt() > MOUSE_SLOP {
                    out.push(Msg::SelectStart { col: cell.0, row: cell.1, unit: SelectUnit::Cell });
                    if c != cell {
                        out.push(Msg::SelectTo { col: c.0, row: c.1 });
                    }
                    self.clicks.2 = 0;
                    State::Selecting { touch: Touch { id: 0, x, y }, cell: c }
                } else {
                    State::Click { start, cell, opening }
                }
            }
            (State::Click { cell, opening, .. }, Phase::Up) => {
                // Ctrl+click opens a link, as in a desktop terminal; on a Mac
                // Ctrl+click is the secondary click, so Command (Exact's SUPER,
                // from the host's Cmd) opens it too.
                let opening = opening || held & (modbits::CTRL | modbits::SUPER) != 0;
                match (view.link_at)(cell.0, cell.1) {
                    Some(uri) if opening => out.push(Msg::Open(uri)),
                    _ => {
                        out.push(Msg::Tap { col: cell.0, row: cell.1 });
                        // No link drawn there (yet): the session looks at the text under it, so a
                        // path still being checked, or one not found, says so instead of nothing.
                        if opening {
                            out.push(Msg::OpenAt { col: cell.0, row: cell.1 });
                        }
                    }
                }
                State::Idle
            }
            (State::Selecting { cell, .. }, Phase::Move) => {
                if c != cell {
                    out.push(Msg::SelectTo { col: c.0, row: c.1 });
                }
                State::Selecting { touch: Touch { id: 0, x, y }, cell: c }
            }
            (State::Selecting { .. }, Phase::Up | Phase::Cancel) => {
                out.push(Msg::SelectDone);
                State::Idle
            }
            (State::MouseHeld { button, cell }, Phase::Move) => {
                if c != cell {
                    out.push(with_mods(MouseAction::Motion, button, c));
                }
                State::MouseHeld { button, cell: c }
            }
            (State::MouseHeld { button, .. }, Phase::Up | Phase::Cancel) => {
                out.push(with_mods(MouseAction::Release, button, c));
                State::Idle
            }
            (State::Click { .. }, Phase::Cancel) => State::Idle,
            (s, _) => s,
        };
        out
    }

    /// A wheel's `dy` in points (positive: down, toward newer output) as whole
    /// rows, keeping the part row for the next event. A mouse wheel sends line
    /// steps but a macOS trackpad sends many small pixel deltas with momentum,
    /// most of them well under a row: they add up here instead of being
    /// rounded away to nothing.
    pub fn wheel(&mut self, dy: f32, cell_h: f32) -> i32 {
        if !dy.is_finite() || cell_h <= 0.0 {
            return 0;
        }
        self.wheeled += dy;
        let rows = (self.wheeled / cell_h).round();
        self.wheeled -= rows * cell_h;
        rows as i32
    }

    fn long_press(&mut self, view: &View, touch: Touch, out: &mut Vec<Msg>) -> State {
        // A press held on (or a drag) after a tap on a link is something else: the link stays shut.
        self.open_after = None;
        // Selects even where the program has the mouse: a finger cannot hold
        // Shift, and a drag there turns the wheel, so this is the one way a
        // phone selects in tmux, vim or less (it was the program's right click).
        let c = view.layout.cell_at(touch.x, touch.y, 0.0);
        out.push(Msg::SelectStart { col: c.0, row: c.1, unit: SelectUnit::Word });
        State::Selecting { touch, cell: c }
    }

    /// A tap pressed at `down` and lifted at `at`.
    fn tap(&mut self, view: &View, c: (u16, u16), down: f64, at: f64, out: &mut Vec<Msg>) {
        // A tap continues the series when it is pressed soon after the previous one lifted, at the same
        // place. Timed from the press, as the link's open is ([`Gesture::tick`] waits while a finger is
        // down): a second tap that is slow to lift still selects, and never also opens the link.
        let follows = self
            .taps
            .last()
            .is_some_and(|(t, tc)| down - t <= MULTI_TAP_MS && tc.0.abs_diff(c.0) <= 1 && tc.1 == c.1);
        if !follows {
            self.taps.clear();
        } else {
            // A second or third tap: never the link's open, whatever the tap then does.
            self.open_after = None;
        }
        self.taps.push((at, c));
        match self.taps.len() {
            1 => {
                if let Some(uri) = (view.link_at)(c.0, c.1) {
                    self.open_after = Some((at, uri));
                } else if view.mouse {
                    out.push(mouse(MouseAction::Press, Button::Left, c));
                    out.push(mouse(MouseAction::Release, Button::Left, c));
                } else {
                    out.push(Msg::Tap { col: c.0, row: c.1 });
                }
            }
            // A link selects even where the program has the mouse: its first tap
            // sent the program nothing, and a link is what a double tap is for.
            // With a viewport, a double tap where there is nothing to select toggles the whole grid and the
            // readable view (a word or a link still selects).
            2 if view.camera.is_some_and(|blank| blank(c.0, c.1)) && (view.link_at)(c.0, c.1).is_none() => {
                self.open_after = None;
                self.toggle = true;
                self.taps.clear();
            }
            n if !view.mouse || (view.link_at)(c.0, c.1).is_some() => {
                self.open_after = None;
                let unit = if n == 2 { SelectUnit::Word } else { SelectUnit::Line };
                out.push(Msg::SelectStart { col: c.0, row: c.1, unit });
                out.push(Msg::SelectDone);
                out.push(Msg::SelectMenu);
                if n >= 3 {
                    self.taps.clear();
                }
            }
            _ => {
                out.push(mouse(MouseAction::Press, Button::Left, c));
                out.push(mouse(MouseAction::Release, Button::Left, c));
            }
        }
    }

    fn two(&mut self, view: &View, a: Touch, b: Touch) -> State {
        self.zoom_base = view.font;
        self.zoom = None;
        self.zoom_camera = view.camera.is_some();
        let dist0 = ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt().max(1.0);
        State::Two { a, b, dist0, mid0: ((a.x + b.x) / 2.0, (a.y + b.y) / 2.0), pinching: false, scrolling: false }
    }

    /// One finger's travel of `dx`, `dy` points (right, down positive) at `at`: the
    /// scrollback moves, or, with a program that asked for the mouse, its
    /// wheel turns a notch per row there (finger down: the wheel up, older).
    /// With a viewport the travel is the viewport's ([`Gesture::take_camera`]).
    fn pan(&mut self, view: &View, dx: f32, dy: f32, at: (f32, f32), out: &mut Vec<Msg>) {
        if view.camera.is_some() {
            self.moved.0 += dx;
            self.moved.1 += dy;
            return;
        }
        let cell_h = view.layout.cell_h;
        if !view.mouse {
            self.scroll_by(dy, cell_h, out);
            return;
        }
        self.pending += dy;
        let rows = (self.pending / cell_h).trunc();
        if rows != 0.0 {
            self.pending -= rows * cell_h;
            let (col, row) = view.layout.cell_at(at.0, at.1, 0.0);
            out.push(Msg::Wheel { col, row, up: rows > 0.0, count: rows.abs() as u16 });
        }
    }

    /// Moves the content by `dy` points (down positive) and sends whole rows.
    fn scroll_by(&mut self, dy: f32, cell_h: f32, out: &mut Vec<Msg>) {
        self.pending += dy;
        let rows = (self.pending / cell_h).trunc();
        if rows != 0.0 {
            self.pending -= rows * cell_h;
            // Content moving down shows older rows: a negative scroll.
            out.push(Msg::Scroll(-(rows as i32)));
        }
    }

    /// Rounds a part-row shift to the nearer whole row. With a program that
    /// has the mouse the part is a wheel's part notch: it is dropped, never
    /// sent as a scroll of the local scrollback (a touch catching a fling, a
    /// cancelled drag).
    fn settle(&mut self, view: &View, out: &mut Vec<Msg>) {
        let rows = (self.pending / view.layout.cell_h).round();
        if rows != 0.0 && !view.mouse {
            out.push(Msg::Scroll(-(rows as i32)));
        }
        self.pending = 0.0;
    }
}

fn mouse(action: MouseAction, button: Button, (col, row): (u16, u16)) -> Msg {
    Msg::Mouse { action, button, col, row, mods: 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::Insets;

    fn layout() -> Layout {
        // 10 x 20 pt cells from (0, 0): cell (c, r) spans x 10c..10c+10, y 20r..20r+20.
        Layout::fit(400.0, 800.0, Insets::default(), 10.0, 20.0)
    }

    fn no_link(_: u16, _: u16) -> Option<String> {
        None
    }

    fn link(c: u16, r: u16) -> Option<String> {
        (c == 3 && r == 2).then(|| "https://regina.example".into())
    }

    fn view<'a>(mouse: bool, link_at: &'a dyn Fn(u16, u16) -> Option<String>) -> View<'a> {
        View { layout: layout(), mouse, handles: (None, None), link_at, font: 13.0, camera: None }
    }

    #[test]
    fn a_tap_is_a_tap_a_link_or_a_click() {
        let mut g = Gesture::new();
        let v = view(false, &no_link);
        assert!(g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 0.0).is_empty());
        assert_eq!(g.pointer(&v, 1, Phase::Up, 36.0, 46.0, 80.0), vec![Msg::Tap { col: 3, row: 2 }]);
        let v = view(false, &link);
        g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 1000.0);
        // A link opens once no second tap follows: the canvas ticks until then.
        assert!(g.pointer(&v, 1, Phase::Up, 35.0, 45.0, 1050.0).is_empty());
        assert!(g.animating(), "waiting to see whether a second tap follows");
        assert!(g.tick(&v, 1050.0 + MULTI_TAP_MS).is_empty(), "not yet");
        assert_eq!(g.tick(&v, 1051.0 + MULTI_TAP_MS), vec![Msg::Open("https://regina.example".into())]);
        assert!(!g.animating());
        let v = view(true, &no_link);
        g.pointer(&v, 1, Phase::Down, 5.0, 5.0, 2000.0);
        assert_eq!(
            g.pointer(&v, 1, Phase::Up, 5.0, 5.0, 2050.0),
            vec![mouse(MouseAction::Press, Button::Left, (0, 0)), mouse(MouseAction::Release, Button::Left, (0, 0))]
        );
    }

    #[test]
    fn double_and_triple_taps_select_a_word_then_a_line() {
        let mut g = Gesture::new();
        let v = view(false, &no_link);
        let tap = |g: &mut Gesture, t: f64| {
            g.pointer(&v, 1, Phase::Down, 55.0, 25.0, t);
            g.pointer(&v, 1, Phase::Up, 55.0, 25.0, t + 40.0)
        };
        assert_eq!(tap(&mut g, 0.0), vec![Msg::Tap { col: 5, row: 1 }]);
        assert_eq!(
            tap(&mut g, 200.0),
            vec![Msg::SelectStart { col: 5, row: 1, unit: SelectUnit::Word }, Msg::SelectDone, Msg::SelectMenu]
        );
        assert_eq!(
            tap(&mut g, 400.0),
            vec![Msg::SelectStart { col: 5, row: 1, unit: SelectUnit::Line }, Msg::SelectDone, Msg::SelectMenu]
        );
        // Long after: a fresh single tap.
        assert_eq!(tap(&mut g, 2000.0), vec![Msg::Tap { col: 5, row: 1 }]);
    }

    /// The owner: a double tap on a long URL (a sign-in link) must select it to copy, not open it on
    /// the first tap. The selection is the session's (a word, which on a URL is the whole URL); the
    /// menu (Copy) is asked for after it. With a program that has the mouse, a link still selects.
    #[test]
    fn a_double_tap_on_a_link_selects_it_and_never_opens_it() {
        for mouse_mode in [false, true] {
            let mut g = Gesture::new();
            let v = view(mouse_mode, &link);
            g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 0.0);
            assert!(g.pointer(&v, 1, Phase::Up, 35.0, 45.0, 40.0).is_empty(), "mouse={mouse_mode}: nothing yet");
            assert!(g.tick(&v, 100.0).is_empty());
            g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 150.0);
            assert_eq!(
                g.pointer(&v, 1, Phase::Up, 35.0, 45.0, 190.0),
                vec![Msg::SelectStart { col: 3, row: 2, unit: SelectUnit::Word }, Msg::SelectDone, Msg::SelectMenu],
                "mouse={mouse_mode}"
            );
            // Long after: the link never opened.
            assert!(g.tick(&v, 2000.0).is_empty(), "mouse={mouse_mode}");
            assert!(!g.animating());
        }
        // A drag after a tap on a link scrolls, and the link stays shut.
        let mut g = Gesture::new();
        let v = view(false, &link);
        g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 0.0);
        g.pointer(&v, 1, Phase::Up, 35.0, 45.0, 40.0);
        g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 100.0);
        g.pointer(&v, 1, Phase::Move, 35.0, 105.0, 120.0);
        assert!(!g.tick(&v, 1000.0).iter().any(|m| matches!(m, Msg::Open(_))));
        // Off a link, with the mouse, a double tap is still two clicks.
        let mut g = Gesture::new();
        let v = view(true, &no_link);
        let click = vec![mouse(MouseAction::Press, Button::Left, (5, 1)), mouse(MouseAction::Release, Button::Left, (5, 1))];
        g.pointer(&v, 1, Phase::Down, 55.0, 25.0, 0.0);
        assert_eq!(g.pointer(&v, 1, Phase::Up, 55.0, 25.0, 40.0), click);
        g.pointer(&v, 1, Phase::Down, 55.0, 25.0, 100.0);
        assert_eq!(g.pointer(&v, 1, Phase::Up, 55.0, 25.0, 140.0), click);
    }

    /// A second tap pressed in time but slow to lift: the display ticks past the wait while the
    /// finger is down, and the link must not open then (it would leave for the browser on a double
    /// tap, and open a second time after it). The series is timed from the second press.
    #[test]
    fn a_slow_second_tap_on_a_link_still_selects_and_never_opens_it() {
        for mouse_mode in [false, true] {
            let mut g = Gesture::new();
            let v = view(mouse_mode, &link);
            g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 0.0);
            assert!(g.pointer(&v, 1, Phase::Up, 35.0, 45.0, 40.0).is_empty());
            // Pressed 300 ms after the first lift, lifted 380 ms after it.
            g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 340.0);
            assert!(g.tick(&v, 40.0 + MULTI_TAP_MS + 10.0).is_empty(), "mouse={mouse_mode}: a finger is down");
            assert_eq!(
                g.pointer(&v, 1, Phase::Up, 35.0, 45.0, 420.0),
                vec![Msg::SelectStart { col: 3, row: 2, unit: SelectUnit::Word }, Msg::SelectDone, Msg::SelectMenu],
                "mouse={mouse_mode}"
            );
            assert!(g.tick(&v, 3000.0).is_empty(), "mouse={mouse_mode}: never opened");
        }
        // Pressed too late: two single taps, and the link opens once (the second tap's).
        let mut g = Gesture::new();
        let v = view(false, &link);
        g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 0.0);
        g.pointer(&v, 1, Phase::Up, 35.0, 45.0, 40.0);
        g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 40.0 + MULTI_TAP_MS + 1.0);
        assert!(g.tick(&v, 40.0 + MULTI_TAP_MS + 5.0).is_empty(), "a finger is down");
        assert!(g.pointer(&v, 1, Phase::Up, 35.0, 45.0, 400.0).is_empty());
        let mut opened = g.tick(&v, 500.0);
        opened.extend(g.tick(&v, 3000.0));
        assert_eq!(opened, vec![Msg::Open("https://regina.example".into())]);
        // With the mouse, a second tap beside the link (off it) clicks, and the link stays shut.
        let mut g = Gesture::new();
        let v = view(true, &link);
        g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 0.0);
        g.pointer(&v, 1, Phase::Up, 35.0, 45.0, 40.0);
        g.pointer(&v, 1, Phase::Down, 45.0, 45.0, 100.0);
        assert_eq!(
            g.pointer(&v, 1, Phase::Up, 45.0, 45.0, 140.0),
            vec![mouse(MouseAction::Press, Button::Left, (4, 2)), mouse(MouseAction::Release, Button::Left, (4, 2))]
        );
        assert!(g.tick(&v, 3000.0).is_empty());
    }

    #[test]
    fn a_long_press_selects_and_the_drag_extends_it() {
        let mut g = Gesture::new();
        let v = view(false, &no_link);
        g.pointer(&v, 1, Phase::Down, 15.0, 25.0, 0.0);
        assert!(g.tick(&v, 300.0).is_empty(), "not yet");
        assert_eq!(g.tick(&v, 460.0), vec![Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word }]);
        assert_eq!(g.pointer(&v, 1, Phase::Move, 55.0, 65.0, 500.0), vec![Msg::SelectTo { col: 5, row: 3 }]);
        assert!(g.pointer(&v, 1, Phase::Move, 56.0, 66.0, 510.0).is_empty(), "same cell");
        assert_eq!(g.pointer(&v, 1, Phase::Up, 56.0, 66.0, 600.0), vec![Msg::SelectDone, Msg::SelectMenu]);
        // With the mouse too: a finger has no Shift to hold, and its drag
        // turns the wheel, so the long press is how a phone selects there.
        let v = view(true, &no_link);
        g.pointer(&v, 2, Phase::Down, 15.0, 25.0, 1000.0);
        assert_eq!(g.tick(&v, 1500.0), vec![Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word }]);
        assert_eq!(g.pointer(&v, 2, Phase::Move, 55.0, 25.0, 1550.0), vec![Msg::SelectTo { col: 5, row: 1 }]);
        assert_eq!(g.pointer(&v, 2, Phase::Up, 55.0, 25.0, 1600.0), vec![Msg::SelectDone, Msg::SelectMenu]);
    }

    /// The owner: "scrolling on mobile doesn't work, it selects text when I
    /// drag my finger to scroll". A drag is never a selection: whatever way
    /// it goes and however fast it starts, it scrolls, and nothing selects
    /// until a finger has been held still.
    #[test]
    fn a_drag_never_selects_whichever_way_it_goes() {
        for (dx, dy) in [(0.0, 120.0), (0.0, -120.0), (150.0, 10.0), (90.0, 90.0)] {
            for mouse_mode in [false, true] {
                let mut g = Gesture::new();
                let v = view(mouse_mode, &no_link);
                let mut sent = g.pointer(&v, 1, Phase::Down, 100.0, 300.0, 0.0);
                sent.extend(g.tick(&v, 100.0));
                for i in 1..=6 {
                    let f = i as f32 / 6.0;
                    sent.extend(g.pointer(&v, 1, Phase::Move, 100.0 + dx * f, 300.0 + dy * f, 100.0 + 16.0 * i as f64));
                    sent.extend(g.tick(&v, 108.0 + 16.0 * i as f64));
                }
                sent.extend(g.pointer(&v, 1, Phase::Up, 100.0 + dx, 300.0 + dy, 600.0));
                sent.extend(g.tick(&v, 1200.0));
                assert!(
                    !sent.iter().any(|m| matches!(m, Msg::SelectStart { .. } | Msg::SelectTo { .. } | Msg::Mouse { .. })),
                    "drag ({dx}, {dy}) mouse={mouse_mode}: {sent:?}"
                );
            }
        }
    }

    #[test]
    fn a_drag_scrolls_in_whole_rows_and_keeps_the_rest_as_a_shift() {
        let mut g = Gesture::new();
        let v = view(false, &no_link);
        g.pointer(&v, 1, Phase::Down, 100.0, 100.0, 0.0);
        // 50 points down: 2 rows older, 10 points left over.
        assert_eq!(g.pointer(&v, 1, Phase::Move, 100.0, 150.0, 200.0), vec![Msg::Scroll(-2)]);
        assert_eq!(g.shift(), 10.0);
        // Back up 35: one row newer, -5 left.
        assert_eq!(g.pointer(&v, 1, Phase::Move, 100.0, 115.0, 400.0), vec![Msg::Scroll(1)]);
        assert_eq!(g.shift(), -5.0);
        // A slow lift rounds the shift away.
        assert!(g.pointer(&v, 1, Phase::Up, 100.0, 115.0, 800.0).is_empty());
        assert_eq!(g.shift(), 0.0);
        assert!(!g.animating());
    }

    #[test]
    fn a_fling_keeps_scrolling_and_slows_to_a_stop() {
        let mut g = Gesture::new();
        let v = view(false, &no_link);
        g.pointer(&v, 1, Phase::Down, 100.0, 600.0, 0.0);
        let mut sent = 0i32;
        for (i, y) in [560.0, 520.0, 480.0, 440.0].into_iter().enumerate() {
            for m in g.pointer(&v, 1, Phase::Move, 100.0, y, 16.0 * (i as f64 + 1.0)) {
                if let Msg::Scroll(n) = m {
                    sent += n;
                }
            }
        }
        g.pointer(&v, 1, Phase::Up, 100.0, 430.0, 70.0);
        assert!(g.animating(), "a fast lift flings");
        let mut t = 70.0;
        let mut ticks = 0;
        while g.animating() && ticks < 1000 {
            t += 16.0;
            ticks += 1;
            for m in g.tick(&v, t) {
                if let Msg::Scroll(n) = m {
                    assert!(n > 0, "the fling keeps the drag's direction");
                    sent += n;
                }
            }
        }
        assert!(!g.animating() && ticks < 1000, "it stops");
        assert!(sent > 10, "momentum carried it past the finger's {sent} rows");
        assert_eq!(g.shift(), 0.0);
        // A touch catches a fling.
        g.pointer(&v, 1, Phase::Down, 100.0, 600.0, 5000.0);
        g.pointer(&v, 1, Phase::Move, 100.0, 300.0, 5016.0);
        g.pointer(&v, 1, Phase::Up, 100.0, 290.0, 5030.0);
        assert!(g.animating());
        g.pointer(&v, 2, Phase::Down, 100.0, 600.0, 5040.0);
        assert!(g.tick(&v, 5100.0).is_empty(), "the fling stopped where the finger caught it");
        // The finger held still keeps the canvas ticking until its long press starts, on time.
        assert!(g.animating(), "waiting for the long press");
        assert_eq!(g.tick(&v, 5040.0 + LONG_PRESS_MS), vec![Msg::SelectStart { col: 10, row: 30, unit: SelectUnit::Word }]);
        assert!(!g.animating());
        const { assert!(LONG_PRESS_MS < 400.0, "under Android's long press, when Exact opens the menu") };
    }

    #[test]
    fn with_the_mouse_a_finger_drag_turns_the_wheel_and_flings_it() {
        let mut g = Gesture::new();
        let v = view(true, &no_link);
        g.pointer(&v, 1, Phase::Down, 55.0, 105.0, 0.0);
        // 50 points down (older, the wheel up): two notches where the finger is, 10 points kept.
        assert_eq!(g.pointer(&v, 1, Phase::Move, 55.0, 155.0, 200.0), vec![Msg::Wheel { col: 5, row: 7, up: true, count: 2 }]);
        assert_eq!(g.shift(), 10.0);
        assert_eq!(g.pointer(&v, 1, Phase::Move, 55.0, 125.0, 400.0), vec![Msg::Wheel { col: 5, row: 6, up: false, count: 1 }]);
        // A slow lift leaves no part notch behind, and sends no mouse button at all.
        assert!(g.pointer(&v, 1, Phase::Up, 55.0, 125.0, 900.0).is_empty());
        assert_eq!(g.shift(), 0.0);
        // A fling keeps turning it, the drag's way, and stops.
        g.pointer(&v, 1, Phase::Down, 100.0, 600.0, 1000.0);
        for (i, y) in [560.0, 520.0, 480.0, 440.0].into_iter().enumerate() {
            g.pointer(&v, 1, Phase::Move, 100.0, y, 1000.0 + 16.0 * (i as f64 + 1.0));
        }
        g.pointer(&v, 1, Phase::Up, 100.0, 430.0, 1070.0);
        assert!(g.animating());
        let (mut t, mut notches) = (1070.0, 0);
        while g.animating() && t < 20_000.0 {
            t += 16.0;
            for m in g.tick(&v, t) {
                match m {
                    Msg::Wheel { up: false, count, .. } => notches += count,
                    other => panic!("a fling with the mouse sends the wheel only: {other:?}"),
                }
            }
        }
        assert!(!g.animating() && notches > 5, "{notches} notches");
        assert_eq!(g.shift(), 0.0);
        // A part notch is never a local scroll: not when the drag is cancelled
        // (the system takes the touch), nor when a finger catches a fling.
        g.pointer(&v, 1, Phase::Down, 100.0, 300.0, 30_000.0);
        assert!(g.pointer(&v, 1, Phase::Move, 100.0, 315.0, 30_016.0).is_empty(), "under a row");
        assert!(g.pointer(&v, 1, Phase::Cancel, 100.0, 315.0, 30_032.0).is_empty(), "a cancelled drag sends nothing");
        assert_eq!(g.shift(), 0.0);
        g.pointer(&v, 1, Phase::Down, 100.0, 600.0, 31_000.0);
        for (i, y) in [570.0, 540.0, 510.0, 485.0].into_iter().enumerate() {
            g.pointer(&v, 1, Phase::Move, 100.0, y, 31_000.0 + 16.0 * (i as f64 + 1.0));
        }
        g.pointer(&v, 1, Phase::Up, 100.0, 485.0, 31_070.0);
        assert!(g.animating());
        let caught = g.pointer(&v, 2, Phase::Down, 100.0, 485.0, 31_080.0);
        assert!(!caught.iter().any(|m| matches!(m, Msg::Scroll(_))), "{caught:?}");
        assert_eq!(g.shift(), 0.0);
    }

    #[test]
    fn two_fingers_pinch_the_font_or_scroll() {
        let mut g = Gesture::new();
        let v = view(false, &no_link);
        g.pointer(&v, 1, Phase::Down, 100.0, 300.0, 0.0);
        g.pointer(&v, 2, Phase::Down, 200.0, 300.0, 5.0);
        assert!(g.pointer(&v, 2, Phase::Move, 250.0, 300.0, 20.0).is_empty());
        assert_eq!(g.zoom(), Some(13.0 * 1.5));
        assert_eq!(g.pointer(&v, 2, Phase::Up, 250.0, 300.0, 40.0), vec![Msg::Font(19.5)]);
        assert_eq!(g.zoom(), None);
        // The other finger lifting afterwards does nothing.
        assert!(g.pointer(&v, 1, Phase::Up, 100.0, 300.0, 50.0).is_empty());
        // Two fingers moving together scroll.
        g.pointer(&v, 1, Phase::Down, 100.0, 300.0, 100.0);
        g.pointer(&v, 2, Phase::Down, 200.0, 300.0, 105.0);
        let mut m = g.pointer(&v, 1, Phase::Move, 100.0, 345.0, 120.0);
        m.extend(g.pointer(&v, 2, Phase::Move, 200.0, 345.0, 125.0));
        assert_eq!(m, vec![Msg::Scroll(-1), Msg::Scroll(-1)], "45 pt of travel: two rows, 5 pt shift");
        assert_eq!(g.shift(), 5.0);
        // With the mouse they turn the wheel instead.
        let mut g = Gesture::new();
        let v = view(true, &no_link);
        g.pointer(&v, 1, Phase::Down, 100.0, 300.0, 0.0);
        g.pointer(&v, 2, Phase::Down, 200.0, 300.0, 5.0);
        let mut m = g.pointer(&v, 1, Phase::Move, 100.0, 250.0, 10.0);
        m.extend(g.pointer(&v, 2, Phase::Move, 200.0, 250.0, 15.0));
        assert_eq!(
            m,
            vec![
                Msg::Wheel { col: 15, row: 13, up: false, count: 1 },
                Msg::Wheel { col: 15, row: 12, up: false, count: 1 }
            ]
        );
        assert!(g.pointer(&v, 1, Phase::Down, 1.0, 1.0, 20.0).is_empty(), "a third finger does nothing");
    }

    #[test]
    fn a_handle_is_grabbed_and_dragged() {
        let mut g = Gesture::new();
        let mut v = view(false, &no_link);
        v.handles = (Some((2, 1)), Some((6, 3)));
        // The end handle hangs below the last selected cell's right edge: (70, 80).
        assert!(g.pointer(&v, 1, Phase::Down, 72.0, 85.0, 0.0).is_empty());
        assert_eq!(g.placing(), Some(Some(true)), "the end handle is held");
        assert_eq!(
            g.pointer(&v, 1, Phase::Move, 95.0, 85.0, 20.0),
            vec![Msg::SelectHandle { end: true, col: 9, row: 4 }]
        );
        assert_eq!(g.pointer(&v, 1, Phase::Up, 95.0, 85.0, 30.0), vec![Msg::SelectDone, Msg::SelectMenu]);
        assert_eq!(g.placing(), None);
        // The start handle hangs below the first cell's left edge: (20, 40).
        g.pointer(&v, 1, Phase::Down, 21.0, 42.0, 100.0);
        assert_eq!(
            g.pointer(&v, 1, Phase::Move, 5.0, 42.0, 120.0),
            vec![Msg::SelectHandle { end: false, col: 0, row: 2 }]
        );
    }

    #[test]
    fn reset_releases_what_was_held() {
        let mut g = Gesture::new();
        let v = view(true, &no_link);
        // A mouse button the program heard go down.
        g.mouse(&v, Phase::Down, 1, 0, 45.0, 5.0, 0.0);
        assert_eq!(g.reset(), vec![mouse(MouseAction::Release, Button::Left, (4, 0))]);
        assert!(g.reset().is_empty());
        // A finger's selection.
        g.pointer(&v, 1, Phase::Down, 5.0, 5.0, 100.0);
        g.tick(&v, 600.0);
        assert_eq!(g.reset(), vec![Msg::SelectDone]);
        assert!(g.reset().is_empty());
    }

    #[test]
    fn a_long_press_with_a_trembling_finger_still_selects() {
        // Small moves within the slop, past the long press's time, on the move events themselves.
        let mut g = Gesture::new();
        let v = view(false, &no_link);
        g.pointer(&v, 1, Phase::Down, 15.0, 25.0, 0.0);
        assert!(g.pointer(&v, 1, Phase::Move, 16.0, 26.0, 200.0).is_empty());
        assert_eq!(
            g.pointer(&v, 1, Phase::Move, 17.0, 25.0, 470.0),
            vec![Msg::SelectStart { col: 1, row: 1, unit: SelectUnit::Word }]
        );
        assert_eq!(g.pointer(&v, 1, Phase::Up, 17.0, 25.0, 500.0), vec![Msg::SelectDone, Msg::SelectMenu]);
    }

    /// The owner: a selection on the phone "just stays highlighted", nothing says it can be copied. Every
    /// lift of a finger that placed a selection asks the view for its menu (which copies it), once, and
    /// nothing asks while the finger is still down, nor when the platform cancelled the contact, nor for
    /// a mouse's selection (the desktop has its own copy on select).
    #[test]
    fn only_a_finger_lifted_off_a_selection_asks_for_the_menu() {
        let asks = |m: &[Msg]| m.iter().filter(|m| **m == Msg::SelectMenu).count();
        let v = view(false, &no_link);
        let mut g = Gesture::new();
        let mut all = g.pointer(&v, 1, Phase::Down, 15.0, 25.0, 0.0);
        all.extend(g.tick(&v, 400.0));
        for (i, x) in [25.0, 45.0, 65.0, 85.0].into_iter().enumerate() {
            all.extend(g.pointer(&v, 1, Phase::Move, x, 45.0, 410.0 + i as f64 * 10.0));
        }
        assert_eq!(asks(&all), 0, "mid-drag: {all:?}");
        assert_eq!(g.pointer(&v, 1, Phase::Up, 85.0, 45.0, 500.0), vec![Msg::SelectDone, Msg::SelectMenu]);
        // A handle moved and let go: once, at the lift.
        let mut v = view(false, &no_link);
        v.handles = (Some((1, 1)), Some((8, 2)));
        let mut g = Gesture::new();
        let mut all = g.pointer(&v, 1, Phase::Down, 92.0, 65.0, 0.0);
        all.extend(g.pointer(&v, 1, Phase::Move, 105.0, 65.0, 20.0));
        all.extend(g.pointer(&v, 1, Phase::Move, 125.0, 65.0, 40.0));
        assert_eq!(asks(&all), 0, "a handle mid-drag: {all:?}");
        assert_eq!(asks(&g.pointer(&v, 1, Phase::Up, 125.0, 65.0, 60.0)), 1);
        // Cancelled by the platform: the selection is set, nothing is offered.
        let v = view(false, &no_link);
        let mut g = Gesture::new();
        g.pointer(&v, 1, Phase::Down, 15.0, 25.0, 0.0);
        g.tick(&v, 400.0);
        assert_eq!(g.pointer(&v, 1, Phase::Cancel, 15.0, 25.0, 450.0), vec![Msg::SelectDone]);
        // A mouse drag: the desktop's own copy on select, no menu.
        let mut g = Gesture::new();
        g.mouse(&v, Phase::Down, 1, 0, 35.0, 45.0, 0.0);
        g.mouse(&v, Phase::Move, 1, 0, 75.0, 45.0, 20.0);
        assert_eq!(g.mouse(&v, Phase::Up, 0, 0, 75.0, 45.0, 40.0), vec![Msg::SelectDone]);
    }
    // ---- a real mouse ----

    fn press(g: &mut Gesture, v: &View, x: f32, y: f32, at: f64) -> Vec<Msg> {
        g.mouse(v, Phase::Down, 1, 0, x, y, at)
    }
    fn release(g: &mut Gesture, v: &View, x: f32, y: f32, at: f64) -> Vec<Msg> {
        g.mouse(v, Phase::Up, 0, 0, x, y, at)
    }

    #[test]
    fn a_mouse_drag_selects_cells_and_a_click_taps() {
        let mut g = Gesture::new();
        let v = view(false, &no_link);
        assert!(press(&mut g, &v, 35.0, 45.0, 0.0).is_empty());
        let moved = g.mouse(&v, Phase::Move, 1, 0, 75.0, 45.0, 20.0);
        assert_eq!(
            moved,
            vec![Msg::SelectStart { col: 3, row: 2, unit: SelectUnit::Cell }, Msg::SelectTo { col: 7, row: 2 }]
        );
        assert_eq!(g.mouse(&v, Phase::Move, 1, 0, 85.0, 45.0, 30.0), vec![Msg::SelectTo { col: 8, row: 2 }]);
        assert_eq!(release(&mut g, &v, 85.0, 45.0, 40.0), vec![Msg::SelectDone]);
        // A click that does not move is a tap (it drops the selection); it never scrolls.
        let mut g = Gesture::new();
        press(&mut g, &v, 35.0, 45.0, 0.0);
        assert_eq!(g.mouse(&v, Phase::Move, 1, 0, 36.0, 46.0, 10.0), vec![]);
        assert_eq!(release(&mut g, &v, 36.0, 46.0, 20.0), vec![Msg::Tap { col: 3, row: 2 }]);
    }

    #[test]
    fn double_and_triple_clicks_select_a_word_and_a_line() {
        let mut g = Gesture::new();
        let v = view(false, &no_link);
        press(&mut g, &v, 35.0, 45.0, 0.0);
        release(&mut g, &v, 35.0, 45.0, 30.0);
        assert_eq!(press(&mut g, &v, 35.0, 45.0, 100.0), vec![Msg::SelectStart { col: 3, row: 2, unit: SelectUnit::Word }]);
        assert_eq!(release(&mut g, &v, 35.0, 45.0, 130.0), vec![Msg::SelectDone]);
        assert_eq!(press(&mut g, &v, 35.0, 45.0, 200.0), vec![Msg::SelectStart { col: 3, row: 2, unit: SelectUnit::Line }]);
        release(&mut g, &v, 35.0, 45.0, 230.0);
        // The series restarts after a triple click.
        assert!(press(&mut g, &v, 35.0, 45.0, 300.0).is_empty());
    }

    #[test]
    fn a_program_with_the_mouse_gets_every_button_unless_shift_is_held() {
        let mut g = Gesture::new();
        let v = view(true, &no_link);
        let m = |action, button, col, row, mods| Msg::Mouse { action, button, col, row, mods };
        assert_eq!(g.mouse(&v, Phase::Down, 2, 0, 35.0, 45.0, 0.0), vec![m(MouseAction::Press, Button::Right, 3, 2, 0)]);
        assert_eq!(g.mouse(&v, Phase::Move, 2, 0, 55.0, 45.0, 10.0), vec![m(MouseAction::Motion, Button::Right, 5, 2, 0)]);
        assert_eq!(g.mouse(&v, Phase::Up, 0, 0, 55.0, 45.0, 20.0), vec![m(MouseAction::Release, Button::Right, 5, 2, 0)]);
        // Ctrl is carried in the report; Shift hands the mouse back to the terminal's selection.
        assert_eq!(
            g.mouse(&v, Phase::Down, 1, msg_ctrl(), 35.0, 45.0, 100.0),
            vec![m(MouseAction::Press, Button::Left, 3, 2, modbits::CTRL)]
        );
        g.mouse(&v, Phase::Up, 0, msg_ctrl(), 35.0, 45.0, 110.0);
        assert!(g.mouse(&v, Phase::Down, 1, modbits::SHIFT, 35.0, 45.0, 1000.0).is_empty());
        assert_eq!(
            g.mouse(&v, Phase::Move, 1, modbits::SHIFT, 95.0, 45.0, 1010.0)[0],
            Msg::SelectStart { col: 3, row: 2, unit: SelectUnit::Cell }
        );
    }

    #[test]
    fn a_secondary_click_the_program_did_not_ask_for_is_the_views_context_menu() {
        let mut g = Gesture::new();
        // No mouse mode: a right click is the menu's, at the cell, with nothing sent to a program.
        let v = view(false, &no_link);
        assert_eq!(g.mouse(&v, Phase::Down, 2, 0, 35.0, 45.0, 0.0), vec![Msg::Context { col: 3, row: 2 }]);
        assert!(g.mouse(&v, Phase::Up, 0, 0, 35.0, 45.0, 10.0).is_empty());
        // A program with the mouse keeps it, unless Shift is held: then the menu again.
        let v = view(true, &no_link);
        assert!(matches!(g.mouse(&v, Phase::Down, 2, 0, 35.0, 45.0, 100.0)[0], Msg::Mouse { button: Button::Right, .. }));
        g.mouse(&v, Phase::Up, 0, 0, 35.0, 45.0, 110.0);
        assert_eq!(g.mouse(&v, Phase::Down, 2, modbits::SHIFT, 35.0, 45.0, 200.0), vec![Msg::Context { col: 3, row: 2 }]);
        // The left button is not the menu.
        g.mouse(&v, Phase::Up, 0, 0, 35.0, 45.0, 210.0);
        let v = view(false, &no_link);
        assert!(g.mouse(&v, Phase::Down, 1, 0, 35.0, 45.0, 3000.0).is_empty());
    }

    fn msg_ctrl() -> u16 {
        modbits::CTRL
    }

    #[test]
    fn ctrl_click_opens_a_link_and_a_plain_click_does_not() {
        let mut g = Gesture::new();
        let v = view(false, &link);
        g.mouse(&v, Phase::Down, 1, 0, 35.0, 45.0, 0.0);
        assert_eq!(g.mouse(&v, Phase::Up, 0, 0, 35.0, 45.0, 10.0), vec![Msg::Tap { col: 3, row: 2 }]);
        g.mouse(&v, Phase::Down, 1, modbits::CTRL, 35.0, 45.0, 1000.0);
        assert_eq!(
            g.mouse(&v, Phase::Up, 0, modbits::CTRL, 35.0, 45.0, 1010.0),
            vec![Msg::Open("https://regina.example".into())]
        );
    }

    #[test]
    fn cmd_click_opens_a_link_too() {
        // On a Mac Ctrl+click is the secondary click, so Command opens a link
        // (Exact's SUPER, the host's Meta); a plain click still does not.
        let mut g = Gesture::new();
        let v = view(false, &link);
        g.mouse(&v, Phase::Down, 1, modbits::SUPER, 35.0, 45.0, 0.0);
        assert_eq!(
            g.mouse(&v, Phase::Up, 0, modbits::SUPER, 35.0, 45.0, 10.0),
            vec![Msg::Open("https://regina.example".into())]
        );
        // Off a drawn link it is a plain click, and with Command the session is asked what is there (a
        // path not confirmed yet says so instead of nothing).
        g.mouse(&v, Phase::Down, 1, modbits::SUPER, 5.0, 5.0, 1000.0);
        assert_eq!(g.mouse(&v, Phase::Up, 0, modbits::SUPER, 5.0, 5.0, 1010.0), vec![Msg::Tap { col: 0, row: 0 }, Msg::OpenAt { col: 0, row: 0 }]);
        g.mouse(&v, Phase::Down, 1, 0, 5.0, 5.0, 2000.0);
        assert_eq!(g.mouse(&v, Phase::Up, 0, 0, 5.0, 5.0, 2010.0), vec![Msg::Tap { col: 0, row: 0 }], "a plain click asks nothing");
    }

    /// Ctrl+click on a link the frame marked opens it whatever the link is (a URL, a file path's absolute
    /// form with its line); Ctrl+click elsewhere asks the session; a drag with Ctrl held selects, opens nothing.
    #[test]
    fn ctrl_click_on_a_path_link_opens_it_and_a_ctrl_drag_does_not() {
        let path = |c: u16, r: u16| (r == 2 && (2..=6).contains(&c)).then(|| "/home/u/shots/:3".to_string());
        let mut g = Gesture::new();
        let v = view(false, &path);
        g.mouse(&v, Phase::Down, 1, modbits::CTRL, 35.0, 45.0, 0.0);
        assert_eq!(g.mouse(&v, Phase::Up, 0, modbits::CTRL, 35.0, 45.0, 10.0), vec![Msg::Open("/home/u/shots/:3".into())]);
        g.mouse(&v, Phase::Down, 1, modbits::CTRL, 35.0, 45.0, 1000.0);
        let moved = g.mouse(&v, Phase::Move, 1, modbits::CTRL, 75.0, 45.0, 1010.0);
        assert!(matches!(moved[0], Msg::SelectStart { .. }), "{moved:?}");
        let up = g.mouse(&v, Phase::Up, 0, modbits::CTRL, 75.0, 45.0, 1020.0);
        assert!(!up.iter().any(|m| matches!(m, Msg::Open(_) | Msg::OpenAt { .. })), "{up:?}");
    }

    #[test]
    fn small_wheel_deltas_add_up_until_they_make_a_row() {
        // A macOS trackpad sends many small pixel deltas, most far under a row:
        // they accumulate in the gesture instead of rounding away to nothing.
        let mut g = Gesture::new();
        let mut rows = 0;
        for _ in 0..100 {
            rows += g.wheel(1.0, 20.0);
        }
        assert_eq!(rows, 5, "a hundred 1 pt deltas over 20 pt rows are five rows");
        // A mouse's line step still arrives at once, either way.
        assert_eq!(g.wheel(20.0, 20.0), 1);
        assert_eq!(g.wheel(-20.0, 20.0), -1);
        // A partial row is kept across events, not dropped.
        assert_eq!(g.wheel(6.0, 20.0), 0);
        assert_eq!(g.wheel(6.0, 20.0), 1, "the two 6 pt steps make a row between them");
    }

    /// Another screen's grid shown through a viewport (docs/viewer-size.md): one finger moves the viewport,
    /// both ways, and sends the terminal nothing; what the viewport cannot take scrolls the scrollback.
    #[test]
    fn with_a_viewport_one_finger_moves_it_and_the_rest_scrolls() {
        let blank = |c: u16, _: u16| c > 20;
        let mut g = Gesture::new();
        let v = View { camera: Some(&blank), ..view(false, &no_link) };
        g.pointer(&v, 1, Phase::Down, 200.0, 300.0, 0.0);
        assert!(g.pointer(&v, 1, Phase::Move, 170.0, 290.0, 16.0).is_empty(), "no scroll for the terminal");
        assert!(g.pointer(&v, 1, Phase::Move, 140.0, 250.0, 32.0).is_empty());
        assert_eq!(g.take_camera(), ((-60.0, -50.0), false));
        assert_eq!(g.take_camera(), ((0.0, 0.0), false), "taken once");
        assert!(g.pointer(&v, 1, Phase::Up, 140.0, 250.0, 400.0).is_empty(), "a slow lift: no fling, nothing to settle");
        // The viewport at its top: the finger's 45 points scroll two rows of the scrollback (5 left over).
        assert_eq!(g.scroll_rest(&v, 45.0, (100.0, 100.0)), vec![Msg::Scroll(-2)]);
        assert_eq!(g.shift(), 5.0);
        // A long press still selects, at the cell under the finger.
        let mut g = Gesture::new();
        g.pointer(&v, 1, Phase::Down, 35.0, 45.0, 0.0);
        assert_eq!(g.tick(&v, LONG_PRESS_MS), vec![Msg::SelectStart { col: 3, row: 2, unit: SelectUnit::Word }]);
    }

    /// A double tap on a blank cell toggles the whole grid and the readable view; on a word or a link it
    /// selects, as without a viewport (#161).
    #[test]
    fn with_a_viewport_a_double_tap_on_a_blank_toggles_and_on_text_selects() {
        let blank = |c: u16, _: u16| c > 20;
        let v = View { camera: Some(&blank), ..view(false, &link) };
        let tap2 = |g: &mut Gesture, x: f32, y: f32| {
            g.pointer(&v, 1, Phase::Down, x, y, 0.0);
            let mut m = g.pointer(&v, 1, Phase::Up, x, y, 40.0);
            g.pointer(&v, 1, Phase::Down, x, y, 150.0);
            m.extend(g.pointer(&v, 1, Phase::Up, x, y, 190.0));
            m
        };
        let mut g = Gesture::new();
        assert_eq!(tap2(&mut g, 305.0, 45.0), vec![Msg::Tap { col: 30, row: 2 }], "the first tap still brings the keyboard");
        assert_eq!(g.take_camera(), ((0.0, 0.0), true));
        let mut g = Gesture::new();
        assert_eq!(
            tap2(&mut g, 55.0, 45.0),
            vec![Msg::Tap { col: 5, row: 2 }, Msg::SelectStart { col: 5, row: 2, unit: SelectUnit::Word }, Msg::SelectDone, Msg::SelectMenu]
        );
        assert_eq!(g.take_camera(), ((0.0, 0.0), false));
        let mut g = Gesture::new();
        assert_eq!(tap2(&mut g, 35.0, 45.0), vec![Msg::SelectStart { col: 3, row: 2, unit: SelectUnit::Word }, Msg::SelectDone, Msg::SelectMenu], "a link");
    }

    #[test]
    fn with_a_viewport_a_pinch_zooms_the_viewport_not_the_font() {
        let blank = |_: u16, _: u16| true;
        let mut g = Gesture::new();
        let v = View { camera: Some(&blank), font: 11.0, ..view(false, &no_link) };
        g.pointer(&v, 1, Phase::Down, 100.0, 300.0, 0.0);
        g.pointer(&v, 2, Phase::Down, 200.0, 300.0, 5.0);
        g.pointer(&v, 2, Phase::Move, 300.0, 300.0, 20.0);
        assert_eq!((g.zoom(), g.view_zoom()), (None, Some(22.0)));
        assert_eq!(g.pointer(&v, 2, Phase::Up, 300.0, 300.0, 40.0), vec![Msg::ViewFont(22.0)]);
        assert_eq!(g.view_zoom(), None);
        // Without a viewport the next pinch is the font's again.
        let v = view(false, &no_link);
        g.pointer(&v, 1, Phase::Up, 100.0, 300.0, 50.0);
        g.pointer(&v, 1, Phase::Down, 100.0, 300.0, 100.0);
        g.pointer(&v, 2, Phase::Down, 200.0, 300.0, 105.0);
        g.pointer(&v, 2, Phase::Move, 250.0, 300.0, 120.0);
        assert_eq!((g.zoom(), g.view_zoom()), (Some(19.5), None));
    }

    #[test]
    fn ctrl_click_opens_a_link_even_when_the_program_has_the_mouse() {
        let path = |c: u16, r: u16| (c == 3 && r == 2).then(|| "/home/u/shots/".to_string());
        let mut g = Gesture::new();
        let v = view(true, &path);
        // Ctrl+click on a link opens it instead of sending a mouse press to the program.
        assert!(g.mouse(&v, Phase::Down, 1, modbits::CTRL, 35.0, 45.0, 0.0).is_empty());
        assert_eq!(g.mouse(&v, Phase::Up, 0, modbits::CTRL, 35.0, 45.0, 10.0), vec![Msg::Open("/home/u/shots/".into())]);
        // Cmd+click (macOS) works the same, even if the modifier lifts right before the button.
        assert!(g.mouse(&v, Phase::Down, 1, modbits::SUPER, 35.0, 45.0, 500.0).is_empty());
        assert_eq!(g.mouse(&v, Phase::Up, 0, 0, 35.0, 45.0, 510.0), vec![Msg::Open("/home/u/shots/".into())]);
        // Off a link, Ctrl+click still goes to the program (unless Shift is held).
        assert_eq!(
            g.mouse(&v, Phase::Down, 1, modbits::CTRL, 5.0, 5.0, 1000.0),
            vec![Msg::Mouse { action: MouseAction::Press, button: Button::Left, col: 0, row: 0, mods: modbits::CTRL }]
        );
        g.mouse(&v, Phase::Up, 0, modbits::CTRL, 5.0, 5.0, 1010.0);
    }
}
