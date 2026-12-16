//! Regina's terminal canvas: `canvas surface=terminal(frame, font, padding,
//! focused)`.
//!
//! - `frame`: the data crate's [`Frame`] as [`Frame::encode`] wrote it. A
//!   frame that does not decode is refused (the last one stays drawn).
//! - `font`: the font size in points (Settings › Terminal, and pinches).
//! - `padding`: the space kept around the grid, in points (the view lays the
//!   canvas out inside the safe area already).
//! - `focused`: the terminal screen has the keyboard (a blinking cursor
//!   blinks; an unfocused one is hollow, which the frame says).
//!
//! Touches and hardware keys become [`Msg`]s (regina-frame's gesture
//! recognizer and key messages), posted to the canvas's `message=` action;
//! the size in cells that fits the canvas is one of them, sent whenever it
//! changes (layout, rotation, a pinch), so the terminal and the core follow.
//! Its published record (`exactSurface("terminal")`) has `cols`, `rows`,
//! `font` and `cellWidth`/`cellHeight` in points.

use std::collections::VecDeque;

use exact_gpu::wgpu;
use exact_gpu::{Frame as GpuFrame, InputEvent, Lifecycle, PointerKind, PointerPhase, Registry, Surface, SurfaceError, SurfaceWaker, Value};
use regina_frame::gesture::{Gesture, MULTI_TAP_MS, Phase, View as GestureView};
use regina_frame::metrics::{Insets, Layout, clamp_font};
use regina_frame::msg::{self as msgs, KeyAction, Msg, mods, view};
use regina_frame::select::{self, Local};
use regina_frame::viewport::{self as vp, Axis};
use regina_frame::{Frame, Rgb, perf};
use regina_render::{Quad, Renderer, View};
use regina_render::fonts::Fonts;

/// One instance as the vertex buffer holds it: 13 floats and a kind.
#[repr(C)]
#[derive(Clone, Copy)]
struct Instance {
    rect: [f32; 4],
    uv: [f32; 4],
    color: [f32; 4],
    kind: u32,
    param: f32,
}

/// The smallest font a fitted grid is drawn at, in points (COMPAT W7a): a
/// desktop-wide grid on a phone that is not in use is a thumbnail, still legible
/// enough to follow what runs.
const MIN_FIT_FONT: f32 = 3.0;
/// How much larger than its font a fitted grid may be drawn: a phone's grid
/// on a desktop window fills it one way instead of sitting in a corner, but
/// is never blown up to poster size.
const MAX_FIT_GROWTH: f32 = 2.0;
/// A press posts "focused" again at most this often (it is use, W7a).
const ENGAGE_EVERY_MS: f64 = 1000.0;
/// A selection let go is drawn from the canvas's own copy until the frame says the terminal applied it
/// (`Frame::sel_ack`), or for this long at most (a terminal that went away never says so).
const LOCAL_SELECTION_MS: f64 = 3000.0;
/// A selection dragged past the grid's top or bottom scrolls the scrollback one step this often...
const EDGE_EVERY_MS: f64 = 50.0;
/// ...by a row, plus a row for each row's height further out, at most this many.
const EDGE_MAX_ROWS: i32 = 6;

/// The strip at the canvas's right edge that takes a press as a grab of the scroll thumb, in points.
const SCROLL_STRIP: f32 = 14.0;
/// The thumb's least height in points (regina-render draws it four widths tall at least).
const THUMB_MIN: f32 = 12.0;
const INSTANCE_SIZE: u64 = std::mem::size_of::<Instance>() as u64;

fn instances(quads: &[Quad]) -> Vec<u8> {
    let mut out = Vec::with_capacity(quads.len() * INSTANCE_SIZE as usize);
    for q in quads {
        for v in q.rect.iter().chain(&q.uv).chain(&q.color) {
            out.extend(v.to_le_bytes());
        }
        out.extend((q.kind as u32).to_le_bytes());
        out.extend(q.param.to_le_bytes());
    }
    out
}

struct Gpu {
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,

    uniform: wgpu::Buffer,
    atlas: wgpu::Texture,
    atlas_size: (u32, u32),
    atlas_generation: Option<u64>,
    bind: wgpu::BindGroup,
    vertices: wgpu::Buffer,
    capacity: u64,
}

/// The terminal canvas.
pub struct Terminal {
    renderer: Option<Renderer>,
    frame: Frame,
    font: f32,
    padding: f32,
    /// The space above and below the grid (the `padding_y` input); `padding` is the sides'.
    padding_y: f32,
    /// The cell width setting (the `cell_width` input).
    cell_width: f32,
    /// The wheel and trackpad multiplier (the `scroll_speed` input, the `terminal_scroll_speed` setting).
    scroll_speed: f32,
    /// Programming ligatures (the `ligatures` input, the `font_ligatures` setting), on the phone renderer too: it shares the crate.
    ligatures: bool,
    /// The font family asked for (the `family` input, the `font_family` setting): "" and the bundled names are JetBrains Mono.
    family: String,
    /// A drag of the scroll thumb is in progress.
    bar_drag: bool,
    focused: bool,
    /// The canvas in points, and device pixels per point.
    size: (f32, f32),
    scale: f32,
    layout: Option<Layout>,
    /// The grid size last told to the terminal.
    told: Option<(u16, u16, u32, u32)>,
    gesture: Gesture,
    out: VecDeque<String>,
    held: u16,
    now_ms: f64,
    /// When the last scroll happened (the indicator fades after it).
    scrolled_at: f64,
    /// The cell under a mouse with no button down, and when it moved there (a link under it is underlined).
    hover: Option<(u16, u16)>,
    hovered_at: f64,
    /// A key went to the program, or the terminal's screen changed, since the
    /// last draw; `active_at` is that draw's time. The frames after either are
    /// not paced (see `max_fps`).
    fresh: bool,
    active_at: f64,
    /// The scroll position thumb stays (the `scrollbar` input, the `pane_scrollbars` setting).
    scrollbar: bool,
    /// The theme's background image (the `bg`, `bg_opacity` and `bg_fit` inputs): the data crate's prepared
    /// RGBA copy, drawn behind the text; "" for none.
    bg_path: String,
    bg_opacity: f32,
    bg_fit: Fit,
    background: Option<Background>,
    gpu: Option<Gpu>,
    waker: Option<SurfaceWaker>,
    published: Option<String>,
    error: Option<SurfaceError>,
    /// COMPAT W7a: the host shows the canvas (Exact's `Lifecycle` Hidden/Visible:
    /// the app in the background, the window minimised or covered).
    shown: bool,
    /// The window has the system's focus (Exact's Interrupted/Resumed on the
    /// desktop; a press says so too).
    window_focus: bool,
    /// The view state last posted (`Msg::View`) and when a press last re-posted it.
    view_sent: Option<u8>,
    engaged_at: f64,
    /// A finger's tap not yet told as a focus (W7a), and when it lifted: told once no second tap
    /// follows within [`MULTI_TAP_MS`]. A double tap selects a word or toggles the viewport, which
    /// is reading: it must not hand this screen the size (and reflow the program) before it is one.
    tap_focus: Option<f64>,
    /// Fingers on the canvas now: a tap waiting to be a focus waits for the second tap to lift.
    touches: u32,
    /// The session of the last frame ([`Frame::session`]): another one means
    /// this canvas shows another terminal now, which hears the view state.
    session: u32,
    /// The selection this canvas is placing, ahead of the terminal (regina-frame's `select`): drawn instead of
    /// the frame's from the input event that moved it, until a frame says the terminal applied the last
    /// message that moved it ([`Frame::sel_ack`]). The highlight never waits for the view, the data crate or
    /// the program's output.
    local: Option<Local>,
    /// The number of the last selection message posted ([`msgs::with_origin`]).
    sel_seq: u32,
    /// The frame as drawn: `frame` with the selection painted over its cells (the canvas's own copy while it
    /// is ahead). `None` when there is nothing to paint.
    drawn: Option<Frame>,
    /// The row id of the view's first row once the scrolls this canvas posted while a selection was dragged
    /// to an edge are applied (the frames catch up a moment later), and the number of the selection message
    /// posted after the last of them: a frame that acknowledges it shows that view.
    pending_top: Option<(i64, u32)>,
    /// A selection's pointer (x, y, a mouse) while a finger or the mouse places it.
    drag: Option<(f32, f32, bool)>,
    /// When a selection dragged to an edge last scrolled.
    edge_at: f64,
    /// The viewport's font size (the `view_font` input, the `terminal_view_font` setting; a pinch over
    /// the viewport sets it): 0 is the smallest whose cell is [`vp::MIN_READABLE_CELL`] wide.
    view_font: f32,
    /// The viewport over another screen's grid too large to read whole here (docs/viewer-size.md):
    /// `None` when the canvas draws its grid whole.
    cam: Option<Cam>,
    /// Where the viewport starts now and where it is going, in points from the grid's first
    /// column and row (NaN: not placed yet).
    cam_at: (f32, f32),
    cam_goal: (f32, f32),
    /// When the viewport last eased toward its goal.
    cam_tick: f64,
    /// A finger put the viewport where it is: it stays there until what it follows (the value
    /// kept here) moves.
    cam_pinned: Option<Option<(u16, u16)>>,
    /// A double tap asked for the whole grid instead of the readable view.
    whole: bool,
    /// The last small change of the screen (typing: row, first and last column), followed across
    /// while the program hides its cursor.
    typed: Option<(u16, u16, u16)>,
    /// Last encoded frame string decoded by [`Terminal::update`]; identical updates skip decode & repaint.
    last_frame: String,
}

/// The viewport's geometry for the grid shown now ([`Terminal::fit`]).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cam {
    /// Where the canvas's own grid would start (the area inside the padding), in points.
    origin: (f32, f32),
    /// The cell drawn, in points.
    cell: (f32, f32),
    /// Across (the content's columns) and down (every row).
    x: Axis,
    y: Axis,
    /// The content's columns were drawn larger to fill the width (they fitted at the readable size).
    grown: bool,
}

impl Default for Terminal {
    fn default() -> Self {
        Terminal {
            renderer: None,
            frame: Frame::blank(80, 24, Rgb::hex24(0xd2d4d9), Rgb::hex24(0x17191d)),
            font: regina_frame::metrics::DEFAULT_FONT,
            padding: 4.0,
            padding_y: 4.0,
            cell_width: 1.0,
            scroll_speed: 1.0,
            ligatures: false,
            family: String::new(),
            bg_path: String::new(),
            bg_opacity: 0.0,
            bg_fit: Fit::Cover,
            background: None,
            bar_drag: false,
            focused: true,
            size: (0.0, 0.0),
            scale: 0.0,
            layout: None,
            told: None,
            gesture: Gesture::new(),
            out: VecDeque::new(),
            held: 0,
            now_ms: 0.0,
            scrolled_at: f64::NEG_INFINITY,
            hover: None,
            hovered_at: f64::NEG_INFINITY,
            fresh: false,
            active_at: f64::NEG_INFINITY,
            scrollbar: true,
            gpu: None,
            waker: None,
            published: None,
            error: None,
            shown: true,
            window_focus: true,
            view_sent: None,
            engaged_at: f64::NEG_INFINITY,
            tap_focus: None,
            touches: 0,
            session: 0,
            local: None,
            sel_seq: 0,
            drawn: None,
            pending_top: None,
            drag: None,
            edge_at: f64::NEG_INFINITY,
            view_font: 0.0,
            cam: None,
            cam_at: (f32::NAN, f32::NAN),
            cam_goal: (f32::NAN, f32::NAN),
            cam_tick: f64::NEG_INFINITY,
            cam_pinned: None,
            whole: false,
            typed: None,
            last_frame: String::new(),
        }
    }
}

/// The scroll indicator shows for this long after a scroll, then fades.
const INDICATOR_MS: f64 = 900.0;

/// How long after a key or a change of the screen the canvas draws at the
/// display's rate. A key's echo comes back as a new frame a round trip after
/// the key's own draw; paced at a few frames a second (a blinking cursor's
/// rate) it waited for the next slot, up to 200 ms, on top of the round trip.
const ACTIVE_MS: f64 = 1000.0;

impl Terminal {
    /// The font size shown now (a pinch in progress previews its size).
    fn font_now(&self) -> f32 {
        self.gesture.zoom().unwrap_or(self.font)
    }

    /// Rebuilds the renderer for the font and scale, and the grid for the
    /// canvas; posts the size when it changed.
    fn relayout(&mut self) {
        if self.scale <= 0.0 || self.size.0 <= 0.0 {
            return;
        }
        let font = self.font_now();
        let px = font * self.scale;
        match self.renderer.as_mut() {
            Some(r) => {
                r.glyphs.set_fonts(Fonts::for_family(&self.family));
                r.glyphs.set_size(px);
            }
            None => {
                let t0 = std::time::Instant::now();
                self.renderer = Some(Renderer::new(Fonts::for_family(&self.family), font, self.scale));
                perf::mark("gpu.renderer", || format!("{:.2}ms", t0.elapsed().as_secs_f64() * 1000.0));
            }
        }
        if let Some(r) = self.renderer.as_mut() {
            r.glyphs.set_cell_width(self.cell_width);
            r.glyphs.set_ligatures(self.ligatures);
        }
        let r = self.renderer.as_ref().unwrap();
        let (w, h) = ((self.size.0 * self.scale).round() as u32, (self.size.1 * self.scale).round() as u32);
        let layout = r.layout(w, h, Insets { top: self.padding_y, right: self.padding, bottom: self.padding_y, left: self.padding }, self.scale);
        self.layout = Some(layout);
        let m = r.glyphs.metrics();
        // While pinching the grid previews the size; the terminal hears the size it settles on.
        if self.gesture.zoom().is_none() {
            let size = (layout.cols, layout.rows, m.cell_w, m.cell_h);
            if self.told != Some(size) {
                self.told = Some(size);
                self.post(Msg::Size { cols: layout.cols, rows: layout.rows, cell_w: m.cell_w, cell_h: m.cell_h });
            }
        }
        self.fit(w, h, layout);
        self.published = Some(format!(
            r#"{{"cols":{},"rows":{},"font":{},"cellWidth":{},"cellHeight":{}}}"#,
            layout.cols,
            layout.rows,
            self.font,
            m.cell_w as f32 / self.scale,
            m.cell_h as f32 / self.scale
        ));
    }

    /// COMPAT W7a: a grid the core sized for another viewer (the frame says
    /// [`FITTED`](regina_frame::frame::modes::FITTED)) is drawn whole in this
    /// canvas, instead of the canvas telling the terminal a size to reflow to:
    /// scaled with its cells' own proportions (down to [`MIN_FIT_FONT`], up to
    /// [`MAX_FIT_GROWTH`] times the font) until it fills the canvas one way,
    /// and centred the other way. The canvas keeps its own size and ratio,
    /// the grid keeps its columns and rows; touches map into it.
    fn fit(&mut self, w: u32, h: u32, natural: Layout) {
        let f = &self.frame;
        let grid = (f.cols, f.rows);
        if !f.mode(regina_frame::frame::modes::FITTED) || grid == (natural.cols, natural.rows) || grid.0 == 0 || grid.1 == 0 {
            self.cam = None;
            return;
        }
        let base = self.font_now();
        let (scale, padding, padding_y) = (self.scale, self.padding, self.padding_y);
        let s = scale.max(0.1);
        let avail_w = (w as f32 / s - 2.0 * padding).max(1.0);
        let avail_h = (h as f32 / s - 2.0 * padding_y).max(1.0);
        // Too large to read whole here (a desktop's grid on a phone): the readable view, unless a
        // double tap asked for the whole grid.
        let readable = self.readable_font();
        let Some(r) = self.renderer.as_mut() else { return };
        let m = r.glyphs.metrics();
        let (cw, ch) = (m.cell_w as f32 / s, m.cell_h as f32 / s);
        let k = (avail_w / (grid.0 as f32 * cw)).min(avail_h / (grid.1 as f32 * ch)).min(MAX_FIT_GROWTH);
        let floor = MIN_FIT_FONT.min(base);
        let mut font = (base * k).min(regina_frame::metrics::MAX_FONT.max(base)).max(floor);
        if !self.whole && font < readable && self.camera(avail_w, avail_h, natural, readable) {
            return;
        }
        self.cam = None;
        let r = self.renderer.as_mut().unwrap();
        r.glyphs.set_size(font * scale);
        // Cells are whole pixels: a size can round up past the area. Smaller
        // until the whole grid fits (or the floor is reached).
        for _ in 0..12 {
            let m = r.glyphs.metrics();
            let fits = grid.0 as f32 * m.cell_w as f32 / s <= avail_w + 0.01 && grid.1 as f32 * m.cell_h as f32 / s <= avail_h + 0.01;
            if fits || font <= floor {
                break;
            }
            font = (font * 0.95).max(floor);
            r.glyphs.set_size(font * scale);
        }
        let m = r.glyphs.metrics();
        let (cell_w, cell_h) = (m.cell_w as f32 / s, m.cell_h as f32 / s);
        // Centred in the area the canvas's own grid would take (letterboxed),
        // on whole pixels so the glyphs stay sharp.
        let snap = |v: f32| (v * s).round() / s;
        let x = natural.origin.0 + ((avail_w - grid.0 as f32 * cell_w) / 2.0).max(0.0);
        let y = natural.origin.1 + ((avail_h - grid.1 as f32 * cell_h) / 2.0).max(0.0);
        self.layout = Some(Layout { cols: grid.0, rows: grid.1, cell_w, cell_h, origin: (snap(x), snap(y)) });
    }

    /// The viewport's font: a pinch over it in progress, the size one settled on (`view_font`), or
    /// the smallest whose cell is [`vp::MIN_READABLE_CELL`] points wide.
    fn readable_font(&mut self) -> f32 {
        if let Some(z) = self.gesture.view_zoom() {
            return z;
        }
        if self.view_font > 0.0 {
            return clamp_font(self.view_font);
        }
        let (scale, s) = (self.scale, self.scale.max(0.1));
        let Some(r) = self.renderer.as_mut() else { return regina_frame::metrics::DEFAULT_FONT };
        let keep = r.glyphs.metrics().px;
        let mut font = regina_frame::metrics::MIN_FONT;
        while font < regina_frame::metrics::MAX_FONT {
            r.glyphs.set_size(font * scale);
            if r.glyphs.metrics().cell_w as f32 / s >= vp::MIN_READABLE_CELL {
                break;
            }
            font += 0.25;
        }
        r.glyphs.set_size(keep);
        font
    }

    /// Lays the grid out through a viewport at the readable `font` (docs/viewer-size.md): the
    /// content's columns (blank ones either side cropped) drawn at that size, or larger up to the
    /// canvas's own font when they fit the width; the rows the canvas has room for. False when
    /// there is no renderer.
    fn camera(&mut self, avail_w: f32, avail_h: f32, natural: Layout, font: f32) -> bool {
        let (scale, s) = (self.scale, self.scale.max(0.1));
        let grid = (self.frame.cols, self.frame.rows);
        let (lo, hi) = vp::content_cols(&self.frame).unwrap_or((0, grid.0 - 1));
        let span = (hi - lo + 1) as f32;
        let own = self.font.max(font);
        let Some(r) = self.renderer.as_mut() else { return false };
        r.glyphs.set_size(font * scale);
        let cw = r.glyphs.metrics().cell_w as f32 / s;
        let mut grown = false;
        if span * cw < avail_w {
            // The content fits at the readable size: as large as the width allows, up to the canvas's own font.
            let mut f = (font * avail_w / (span * cw)).min(own);
            r.glyphs.set_size(f * scale);
            for _ in 0..16 {
                if span * r.glyphs.metrics().cell_w as f32 / s <= avail_w + 0.01 || f <= font {
                    break;
                }
                f = (f * 0.97).max(font);
                r.glyphs.set_size(f * scale);
            }
            grown = f > font;
        }
        let m = r.glyphs.metrics();
        let cell = (m.cell_w as f32 / s, m.cell_h as f32 / s);
        let x = Axis { view: avail_w, lo: lo as f32 * cell.0, hi: (hi + 1) as f32 * cell.0 };
        let y = Axis { view: avail_h, lo: 0.0, hi: grid.1 as f32 * cell.1 };
        let fresh = self.cam.is_none_or(|c| c.cell != cell);
        self.cam = Some(Cam { origin: natural.origin, cell, x, y, grown });
        if fresh {
            // Another size: placed at once where it should be, not eased from the last one's points.
            self.cam_at = (f32::NAN, f32::NAN);
        }
        self.aim();
        if fresh {
            self.cam_at = self.cam_goal;
        }
        self.place_camera();
        true
    }

    /// What the viewport follows: the cursor, else (a program that hides it) the last small change.
    fn focus(&self) -> Option<(u16, u16)> {
        self.frame.cursor.map(|c| (c.col, c.row)).or(self.typed.map(|(row, _, last)| (last, row)))
    }

    /// Where the viewport should be ([`vp::follow_x`], [`vp::follow_y`]), unless a finger put it
    /// somewhere and what it follows has not moved since.
    fn aim(&mut self) {
        let Some(c) = self.cam else { return };
        if let Some(at) = self.cam_pinned {
            if at == self.focus() {
                self.cam_goal = (c.x.clamp(self.cam_goal.0), c.y.clamp(self.cam_goal.1));
                return;
            }
            self.cam_pinned = None;
        }
        let (cw, ch) = c.cell;
        let across = match self.frame.cursor {
            Some(cur) => Some((cur.col as f32 * cw, (cur.col + 1 + cur.wide as u16) as f32 * cw)),
            None => self.typed.map(|(_, a, b)| (a as f32 * cw, (b + 1) as f32 * cw)),
        };
        let down = self.frame.cursor.map(|cur| (cur.row as f32 * ch, (cur.row + 1) as f32 * ch));
        let used = vp::last_used_row(&self.frame).map(|r| (r + 1) as f32 * ch);
        let from = if self.cam_goal.0.is_finite() { self.cam_goal.0 } else { c.x.lo };
        self.cam_goal = (vp::follow_x(&c.x, from, across, vp::MARGIN_COLS * cw), vp::follow_y(&c.y, used, down, vp::MARGIN_ROWS * ch));
        if !self.cam_at.0.is_finite() {
            self.cam_at = self.cam_goal;
        }
    }

    /// The layout for where the viewport is now: the grid's origin moved by it, on whole pixels.
    fn place_camera(&mut self) {
        let Some(c) = self.cam else { return };
        let s = self.scale.max(0.1);
        let snap = |v: f32| (v * s).round() / s;
        let (x, y) = (c.x.clamp(self.cam_at.0), c.y.clamp(self.cam_at.1));
        self.layout = Some(Layout { cols: self.frame.cols, rows: self.frame.rows, cell_w: c.cell.0, cell_h: c.cell.1, origin: (snap(c.origin.0 - x), snap(c.origin.1 - y)) });
    }

    /// The viewport is still on its way to where it should be.
    fn camera_moving(&self) -> bool {
        self.cam.is_some() && self.cam_at != self.cam_goal && self.cam_goal.0.is_finite()
    }

    /// One step of the viewport toward its goal at `now` (eased, [`vp::ease`]); true while it moves.
    fn ease_camera(&mut self, now: f64) -> bool {
        let dt = if self.cam_tick.is_finite() { (now - self.cam_tick).clamp(0.0, 100.0) } else { 16.0 };
        self.cam_tick = now;
        if !self.camera_moving() {
            return false;
        }
        self.cam_at = (vp::ease(self.cam_at.0, self.cam_goal.0, dt), vp::ease(self.cam_at.1, self.cam_goal.1, dt));
        self.place_camera();
        self.camera_moving()
    }

    /// The part of the grid the canvas shows (the grid, cut to the area inside the padding when a
    /// viewport shows part of it): top-left and bottom-right, in points.
    fn shown_rect(&self) -> Option<((f32, f32), (f32, f32))> {
        let l = self.layout?;
        let (mut a, mut b) = (l.origin, (l.origin.0 + l.cols as f32 * l.cell_w, l.origin.1 + l.rows as f32 * l.cell_h));
        if let Some(c) = self.cam {
            a = (a.0.max(c.origin.0), a.1.max(c.origin.1));
            b = (b.0.min(c.origin.0 + c.x.view), b.1.min(c.origin.1 + c.y.view));
        }
        Some((a, b))
    }

    /// A selection placed near the edge of a viewport that can move that way: the cells to move it
    /// by (across, down), so the selection goes on past what is shown.
    fn camera_edge(&self) -> Option<(i32, i32)> {
        let (x, y, mouse) = self.drag?;
        let c = self.cam?;
        let ((x0, y0), (x1, y1)) = self.shown_rect()?;
        let (zx, zy) = if mouse { (0.0, 0.0) } else { (c.cell.0 * 1.5, c.cell.1 * 0.5) };
        let at = (c.x.clamp(self.cam_at.0), c.y.clamp(self.cam_at.1));
        let can = |axis: &Axis, pos: f32, d: f32| (axis.clamp(pos + d) - pos).abs() > 0.01;
        let dx = if x < x0 + zx && can(&c.x, at.0, -1.0) { -1 } else if x > x1 - zx && can(&c.x, at.0, 1.0) { 1 } else { 0 };
        let dy = if y < y0 + zy && can(&c.y, at.1, -1.0) { -1 } else if y > y1 - zy && can(&c.y, at.1, 1.0) { 1 } else { 0 };
        (dx != 0 || dy != 0).then_some((dx, dy))
    }

    /// A finger's travel and a double tap's toggle, taken from the recognizer: the viewport follows
    /// the finger (and stays there), and what it cannot take at its top or bottom scrolls the
    /// scrollback, posted with `at` (the finger).
    fn take_camera(&mut self, at: (f32, f32)) {
        let ((dx, dy), toggle) = self.gesture.take_camera();
        if toggle {
            // A double tap on a blank: reading, its first tap was not a focus.
            self.tap_focus = None;
            self.whole = !self.whole;
            self.cam_pinned = None;
            self.relayout();
            return;
        }
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        let Some(c) = self.cam else {
            // The whole grid (no viewport to move): a drag scrolls the scrollback, as it always did.
            let frame = self.frame.clone();
            let link = move |c: u16, r: u16| frame.link_at(c, r).map(|l| l.uri.clone());
            let blank = |_: u16, _: u16| false;
            if let Some(view) = self.gesture_view(&link, &blank) {
                for m in self.gesture.scroll_rest(&view, dy, at) {
                    self.post(m);
                }
            }
            return;
        };
        let want = (self.cam_at.0 - dx, self.cam_at.1 - dy);
        let to = (c.x.clamp(want.0), c.y.clamp(want.1));
        self.cam_at = to;
        self.cam_goal = to;
        self.cam_pinned = Some(self.focus());
        self.place_camera();
        self.fresh = true;
        let rest = to.1 - want.1;
        if rest.abs() > 0.01 {
            let frame = self.frame.clone();
            let link = move |c: u16, r: u16| frame.link_at(c, r).map(|l| l.uri.clone());
            let blank = |_: u16, _: u16| false;
            if let Some(view) = self.gesture_view(&link, &blank) {
                for m in self.gesture.scroll_rest(&view, rest, at) {
                    self.post(m);
                }
            }
        }
    }

    /// How the canvas shows its terminal now (COMPAT W7a).
    fn view_now(&self) -> u8 {
        if !self.shown {
            view::HIDDEN
        } else if self.focused && self.window_focus {
            view::FOCUSED
        } else {
            view::VISIBLE
        }
    }

    /// Posts the view state when it changed, or again when `again` (a press, another terminal).
    fn post_view(&mut self, again: bool) {
        let v = self.view_now();
        if again || self.view_sent != Some(v) {
            self.view_sent = Some(v);
            self.post(Msg::View(v));
        }
    }

    /// A press (`press`) or a wheel in the canvas. A press focuses its
    /// window on every desktop and is a focus of this terminal (W7a: the
    /// screen focused last has the size): `focused` is said again. A wheel
    /// is reading, never a focus: it says only a view state that changed.
    /// Over a window that is not in front it scrolls without focusing it
    /// (Linux, Windows), so it never says the window is in front.
    fn engage(&mut self, at: f64, press: bool) {
        if !press {
            self.post_view(false);
            return;
        }
        self.window_focus = true;
        let again = at - self.engaged_at >= ENGAGE_EVERY_MS;
        if again {
            self.engaged_at = at;
        }
        self.post_view(again && self.view_now() == view::FOCUSED);
    }

    /// A tap waiting to be told as a focus ([`Terminal::tap_focus`]) is told once no second tap can
    /// follow it any more.
    fn tap_focus_due(&mut self, now: f64) {
        if self.tap_focus.is_some_and(|at| self.touches == 0 && now - at > MULTI_TAP_MS) {
            self.tap_focus = None;
            self.engage(now, true);
        }
    }

    fn post(&mut self, m: Msg) {
        match &m {
            Msg::Scroll(_) => self.scrolled_at = self.now_ms,
            Msg::Font(f) => {
                self.font = clamp_font(*f);
                self.relayout();
            }
            Msg::ViewFont(f) => {
                self.view_font = clamp_font(*f);
                self.whole = false;
                self.relayout();
            }
            _ => {}
        }
        let text = if msgs::carries_origin(&m) { self.place(&m) } else { m.to_text() };
        // A move of the selection's end the view has not taken yet is replaced by the newer one: the
        // terminal needs only the last (the highlight already shows it), and the view's queue stays short.
        if matches!(m, Msg::SelectTo { .. }) && self.out.back().is_some_and(|t| t.starts_with("select-to ")) {
            self.out.pop_back();
        }
        self.out.push_back(text);
        if let Some(w) = &self.waker {
            w.wake();
        }
    }

    /// The row id of the first row of the view the canvas shows (or is scrolling to).
    fn top_id(&self) -> i64 {
        match self.pending_top {
            // Past the edge the pointer is on the row the scroll brings in; back over the grid it is on the
            // text drawn under it.
            Some((top, _)) if self.at_edge().is_some() => top,
            _ => self.frame.scroll.offset as i64 + self.frame.row_base,
        }
    }

    /// The selection as drawn now, by row id: the canvas's own copy while it is ahead, else the frame's.
    fn selection_now(&self) -> Option<(select::Id, select::Id)> {
        match &self.local {
            Some(l) => l.range(&self.frame),
            None => self.frame.sel.map(|(a, b)| (select::id(&self.frame, a), select::id(&self.frame, b))),
        }
    }

    /// A selection message (or a tap, which drops the selection) moves the canvas's own copy at once and
    /// is repainted in this input event's frame; the text sent says where it was made and its number.
    fn place(&mut self, m: &Msg) -> String {
        self.sel_seq = self.sel_seq.max(self.frame.sel_ack).wrapping_add(1);
        let (seq, top) = (self.sel_seq, self.top_id());
        let at = |col: u16, row: u16| (top + row as i64, col);
        let current = self.selection_now();
        match *m {
            Msg::SelectStart { col, row, unit } => self.local = Some(Local::start(&self.frame, at(col, row), unit, seq)),
            Msg::SelectTo { col, row } => {
                let mut l = self.local.take().unwrap_or_else(|| Local::handle(None, true, at(col, row), seq));
                l.extend(current, at(col, row), seq);
                l.placing = true;
                self.local = Some(l);
            }
            Msg::SelectHandle { end, col, row } => self.local = Some(Local::handle(current, end, at(col, row), seq)),
            Msg::SelectDone => {
                if let Some(l) = self.local.as_mut() {
                    l.placing = false;
                    l.seq = seq;
                    l.done_at = self.now_ms;
                }
            }
            _ => {
                // A tap or Clear: nothing is selected, from now.
                let mut l = Local::cleared(seq);
                l.done_at = self.now_ms;
                self.local = Some(l);
            }
        }
        self.repaint();
        self.fresh = true;
        msgs::with_origin(m, top, seq)
    }

    /// Paints the selection (the canvas's own while it is ahead, else the frame's) over a copy of the frame.
    fn repaint(&mut self) {
        let f = &self.frame;
        let range = match &self.local {
            Some(l) => l.range(f).and_then(|r| select::abs_range(f, r)),
            None => f.sel,
        };
        self.drawn = if self.local.is_none() && f.sel.is_none() {
            None
        } else {
            let mut d = f.clone();
            d.paint_selection(range);
            Some(d)
        };
    }

    /// The frame the canvas draws: the terminal's, with the selection painted over it.
    pub fn drawn(&self) -> &Frame {
        self.drawn.as_ref().unwrap_or(&self.frame)
    }

    /// A selection being placed by a pointer past the grid's top or bottom (a finger near it: there is no
    /// past on a phone's screen): the rows to scroll toward it, negative toward older output.
    fn at_edge(&self) -> Option<i32> {
        let (_, y, mouse) = self.drag?;
        let l = self.layout?;
        let f = &self.frame;
        if f.mode(regina_frame::frame::modes::ALT_SCREEN) || f.scroll.total <= f.scroll.len {
            return None;
        }
        // A finger cannot go past a phone's screen: the outer part of the first and the last row counts.
        let zone = if mouse { 0.0 } else { l.cell_h * 0.3 };
        // Through a viewport: the rows shown, and only once it can move no further that way.
        let ((_, shown_top), (_, shown_bottom)) = self.shown_rect()?;
        if self.camera_edge().is_some_and(|(_, dy)| dy != 0) {
            return None;
        }
        let (top, bottom) = (shown_top + zone, shown_bottom - zone);
        let past = if y < top { y - top } else if y > bottom { y - bottom } else { return None };
        let rows = (1 + (past.abs() / l.cell_h.max(1.0)) as i32).min(EDGE_MAX_ROWS);
        Some(if past < 0.0 { -rows } else { rows })
    }

    /// A selection dragged to an edge scrolls the scrollback under it and takes in the row it brought in, as
    /// a desktop terminal does: the canvas's own copy moves at once, the terminal follows the same messages.
    fn edge_scroll(&mut self, now: f64) {
        if let (Some((dx, dy)), Some((x, y, _)), Some(placing)) = (self.camera_edge(), self.drag, self.gesture.placing()) {
            if now - self.edge_at < EDGE_EVERY_MS {
                return;
            }
            self.edge_at = now;
            let c = self.cam.unwrap();
            let to = (c.x.clamp(self.cam_at.0 + dx as f32 * c.cell.0), c.y.clamp(self.cam_at.1 + dy as f32 * c.cell.1));
            self.cam_at = to;
            self.cam_goal = to;
            self.cam_pinned = Some(self.focus());
            self.place_camera();
            let Some(l) = self.layout else { return };
            let (col, row) = l.cell_at(x, y, 0.0);
            self.post(match placing {
                Some(end) => Msg::SelectHandle { end, col, row },
                None => Msg::SelectTo { col, row },
            });
            return;
        }
        let (Some(step), Some((x, y, _)), Some(l), Some(placing)) = (self.at_edge(), self.drag, self.layout, self.gesture.placing()) else {
            return;
        };
        if now - self.edge_at < EDGE_EVERY_MS {
            return;
        }
        let (s, base) = (self.frame.scroll, self.frame.row_base);
        let top = self.top_id() - base;
        let next = (top + step as i64).clamp(0, s.total.saturating_sub(s.len) as i64);
        if next == top {
            return;
        }
        self.edge_at = now;
        self.post(Msg::Scroll((next - top) as i32));
        // The message below takes its number; until then no frame can say it shows this view.
        self.pending_top = Some((next + base, u32::MAX));
        let (col, _) = l.cell_at(x, y.clamp(l.origin.1, l.origin.1 + l.rows as f32 * l.cell_h - 1.0), 0.0);
        let row = if step < 0 { 0 } else { l.rows.saturating_sub(1) };
        self.post(match placing {
            Some(end) => Msg::SelectHandle { end, col, row },
            None => Msg::SelectTo { col, row },
        });
        self.pending_top = Some((next + base, self.sel_seq));
    }

    fn gesture_view<'a>(&self, link: &'a dyn Fn(u16, u16) -> Option<String>, blank: &'a dyn Fn(u16, u16) -> bool) -> Option<GestureView<'a>> {
        let layout = self.layout?;
        let camera = self.cam.is_some();
        // The whole grid a double tap asked for: a double tap on a blank goes back to the readable view.
        let toggles = camera || self.whole;
        Some(GestureView {
            layout,
            mouse: self.frame.mode(regina_frame::frame::modes::MOUSE),
            // The handles where they are drawn: a handle follows the finger before the terminal answers.
            handles: (self.drawn().marks.start, self.drawn().marks.end),
            link_at: link,
            // Over a viewport a pinch zooms it: it starts from the viewport's font.
            font: if camera { self.renderer.as_ref().map_or(self.font, |r| r.glyphs.metrics().px / self.scale.max(0.1)) } else { self.font },
            camera: toggles.then_some(blank),
        })
    }

    fn pointer(&mut self, id: u32, phase: PointerPhase, x: f32, y: f32, at: f64) {
        match phase {
            PointerPhase::Down => self.touches += 1,
            PointerPhase::Up | PointerPhase::Cancel => self.touches = self.touches.saturating_sub(1),
            PointerPhase::Move => {}
        }
        let frame = self.frame.clone();
        let link = |c: u16, r: u16| frame.link_at(c, r).map(|l| l.uri.clone());
        let blank = |c: u16, r: u16| frame.cell(c, r).is_none_or(|cell| cell.text.trim().is_empty());
        let Some(view) = self.gesture_view(&link, &blank) else { return };
        let phase = match phase {
            PointerPhase::Down => Phase::Down,
            PointerPhase::Move => Phase::Move,
            PointerPhase::Up => Phase::Up,
            PointerPhase::Cancel => Phase::Cancel,
        };
        let zoom = (self.gesture.zoom(), self.gesture.view_zoom());
        let msgs = self.gesture.pointer(&view, id, phase, x, y, at);
        if msgs.iter().any(|m| matches!(m, Msg::Mouse { action: msgs::MouseAction::Press, .. })) {
            // A click for the program: it is used here now.
            self.tap_focus = None;
            self.engage(at, true);
        } else if msgs.iter().any(|m| matches!(m, Msg::SelectStart { .. })) {
            // The second tap of a double tap (a word, a link): reading, the first one was not a focus.
            self.tap_focus = None;
        } else if msgs.iter().any(|m| matches!(m, Msg::Tap { .. })) {
            // A focus, once it is not the first of a double tap ([`Terminal::tap_focus_due`]).
            self.tap_focus = Some(at);
        }
        // Where the pointer is now, before its messages place the selection: past an edge or back over the grid.
        self.drag = self.gesture.placing().map(|_| (x, y, false));
        for m in msgs {
            self.post(m);
        }
        self.take_camera((x, y));
        self.tap_focus_due(at);
        if zoom != (self.gesture.zoom(), self.gesture.view_zoom()) {
            self.relayout();
        }
    }

    /// Whether a point is on the scroll thumb's strip (the canvas's right edge) while it is drawn.
    fn on_scroll_strip(&self, x: f32) -> bool {
        let s = self.frame.scroll;
        let shown = self.scrollbar || self.frame.mode(regina_frame::frame::modes::SCROLLED);
        let width = if self.scale > 0.0 { self.size.0 } else { 0.0 };
        shown && s.total > s.len && s.len > 0 && width > 0.0 && x >= width - SCROLL_STRIP
    }

    /// Scrolls so the thumb's middle is at `y`: the thumb follows the pointer along the track.
    fn scroll_thumb_to(&mut self, y: f32) {
        let (s, Some(l)) = (self.frame.scroll, self.layout) else { return };
        if s.total <= s.len || s.len == 0 {
            return;
        }
        let track = (l.rows as f32 * l.cell_h).max(1.0);
        let thumb = ((s.len as f64 / s.total as f64) as f32 * track).max(THUMB_MIN).min(track);
        let span = (track - thumb).max(1.0);
        let ratio = ((y - l.origin.1 - thumb / 2.0) / span).clamp(0.0, 1.0);
        let target = (ratio as f64 * (s.total - s.len) as f64).round() as i64;
        let delta = target - s.offset as i64;
        if delta != 0 {
            self.scrolled_at = self.now_ms;
            self.post(Msg::Scroll(delta.clamp(i32::MIN as i64, i32::MAX as i64) as i32));
        }
    }

    fn mouse(&mut self, phase: PointerPhase, buttons: u32, held: u16, x: f32, y: f32, at: f64) {
        // The scroll thumb: a press on its strip takes the pointer until the button is up.
        match phase {
            PointerPhase::Down if buttons & 1 != 0 && self.on_scroll_strip(x) => {
                self.bar_drag = true;
                self.scroll_thumb_to(y);
                return;
            }
            PointerPhase::Move if self.bar_drag && buttons & 1 != 0 => {
                self.scroll_thumb_to(y);
                return;
            }
            PointerPhase::Up | PointerPhase::Cancel if self.bar_drag => {
                self.bar_drag = false;
                return;
            }
            PointerPhase::Move if self.bar_drag => {
                // The button went up where nothing saw it.
                self.bar_drag = false;
            }
            _ => {}
        }
        // A mouse moving with no button down is a hover: the link under it is underlined.
        if buttons == 0 && phase == PointerPhase::Move {
            let cell = self.layout.filter(|l| l.contains(x, y)).map(|l| l.cell_at(x, y, 0.0));
            if cell != self.hover {
                self.hover = cell;
                self.hovered_at = at;
            }
            return;
        }
        let frame = self.frame.clone();
        let link = move |c: u16, r: u16| frame.link_at(c, r).map(|l| l.uri.clone());
        let blank = |_: u16, _: u16| false;
        let Some(view) = self.gesture_view(&link, &blank) else { return };
        let phase = match phase {
            PointerPhase::Down => Phase::Down,
            PointerPhase::Move => Phase::Move,
            PointerPhase::Up => Phase::Up,
            PointerPhase::Cancel => Phase::Cancel,
        };
        let msgs = self.gesture.mouse(&view, phase, buttons, held, x, y, at);
        self.drag = self.gesture.placing().map(|_| (x, y, true));
        for m in msgs {
            self.post(m);
        }
    }

    fn key(&mut self, code: &str, key: &str, down: bool, repeat: bool) {
        let bit = match code {
            "ShiftLeft" | "ShiftRight" => mods::SHIFT,
            "ControlLeft" | "ControlRight" => mods::CTRL,
            "AltLeft" | "AltRight" => mods::ALT,
            "MetaLeft" | "MetaRight" => mods::SUPER,
            _ => 0,
        };
        if down { self.held |= bit } else { self.held &= !bit }
        if down {
            self.fresh = true;
        }
        let action = match (down, repeat) {
            (false, _) => KeyAction::Up,
            (true, true) => KeyAction::Repeat,
            (true, false) => KeyAction::Down,
        };
        let held = self.held & !bit;
        // Ctrl and plus, minus or zero zoom the font, as in a desktop terminal
        // (they are not sent to the program). On a Mac the same chords are on
        // Command, which the host reports as `MetaLeft`/`MetaRight` (Exact's
        // SUPER); Shift is ignored, so Cmd+Shift+Equal (the `+` key) works too.
        if down && held & (mods::CTRL | mods::SUPER) != 0 && held & mods::ALT == 0 {
            let zoom = match code {
                "Equal" | "NumpadAdd" => Some(self.font + 1.0),
                "Minus" | "NumpadSubtract" => Some(self.font - 1.0),
                "Digit0" | "Numpad0" => Some(regina_frame::metrics::DEFAULT_FONT),
                _ => None,
            };
            if let Some(f) = zoom {
                self.post(Msg::Font(clamp_font(f)));
                return;
            }
        }
        self.post(Msg::Key { code: code.into(), key: key.into(), mods: held, action });
    }
}


impl Terminal {
    /// The display's pixels per point before the first frame says so (a
    /// host that knows it early, and the tests).
    pub fn set_scale(&mut self, scale: f32) {
        if scale > 0.0 && scale != self.scale {
            self.scale = scale;
            self.relayout();
        }
    }

    /// Whether this terminal should keep drawing for a blinking cursor or
    /// blinking text: only while the pane is focused and the window is visible
    /// and focused.
    fn blinking(&self) -> bool {
        self.focused
            && self.window_focus
            && self.shown
            && (self.frame.cursor.is_some_and(|c| c.blinking)
                || self.frame.cells.iter().any(|c| c.attrs.has(regina_frame::Attrs::BLINK)))
    }
}
fn number(v: &Value, name: &str) -> Result<f32, SurfaceError> {
    v.as_number().filter(|n| n.is_finite()).map(|n| n as f32).ok_or_else(|| SurfaceError(format!("terminal.{name}: expected a number")))
}

impl Surface for Terminal {
    fn set_waker(&mut self, waker: SurfaceWaker) {
        self.waker = Some(waker);
    }

    /// COMPAT W7a: the host says when the canvas is shown (the app in front,
    /// the window not minimised or covered) and when its window has the focus
    /// (Interrupted/Resumed on the desktops that report it). The terminal hears
    /// how it is shown, and the core sizes it for the viewer in use.
    fn lifecycle(&mut self, event: Lifecycle) {
        let woke = match event {
            Lifecycle::Hidden => {
                self.shown = false;
                false
            }
            Lifecycle::Visible => {
                let was = self.shown;
                self.shown = true;
                !was
            }
            Lifecycle::Interrupted => {
                self.window_focus = false;
                false
            }
            Lifecycle::Resumed => {
                let was = self.window_focus;
                self.window_focus = true;
                !was
            }
            _ => return,
        };
        if woke && self.blinking() {
            self.repaint();
        }
        self.post_view(false);
    }

    fn arguments(&self) -> Vec<(&'static str, Value)> {
        vec![
            ("frame", Value::str("")),
            ("font", Value::Number(regina_frame::metrics::DEFAULT_FONT as f64)),
            ("padding", Value::Number(4.0)),
            ("focused", Value::Bool(true)),
            ("scrollbar", Value::Bool(true)),
            ("padding_y", Value::Number(4.0)),
            ("cell_width", Value::Number(1.0)),
            ("scroll_speed", Value::Number(1.0)),
            ("ligatures", Value::Bool(false)),
            ("family", Value::str("")),
            ("bg", Value::str("")),
            ("bg_opacity", Value::Number(0.0)),
            ("bg_fit", Value::str("cover")),
            ("view_font", Value::Number(0.0)),
        ]
    }

    fn bind(&mut self, inputs: &[Value], _at_ms: Option<f64>) -> Result<(), SurfaceError> {
        // `view_font` came last: a host bound with the 13 inputs before it draws the default viewport.
        let (inputs, view_font) = match inputs {
            [rest @ .., v] if inputs.len() == TERMINAL_ARITY => (rest, number(v, "view_font")?),
            _ => (inputs, 0.0),
        };
        let [frame, font, padding, focused, scrollbar, padding_y, cell_width, scroll_speed, ligatures, family, bg, bg_opacity, bg_fit] = inputs else {
            return Err(SurfaceError(format!("terminal: expected {TERMINAL_ARITY} inputs, got {}", inputs.len())));
        };
        let view_font = if view_font > 0.0 { clamp_font(view_font) } else { 0.0 };
        let bg = bg.as_str().ok_or_else(|| SurfaceError("terminal.bg: expected a string".into()))?.to_string();
        let bg_opacity = number(bg_opacity, "bg_opacity")?.clamp(0.0, 1.0);
        let bg_fit = match bg_fit.as_str().ok_or_else(|| SurfaceError("terminal.bg_fit: expected a string".into()))? {
            "contain" => Fit::Contain,
            "stretch" => Fit::Stretch,
            _ => Fit::Cover,
        };
        let bg_changed = (bg != self.bg_path) || bg_opacity != self.bg_opacity || bg_fit != self.bg_fit;
        if bg_changed {
            self.fresh = true;
        }
        self.bg_path = bg;
        self.bg_opacity = bg_opacity;
        self.bg_fit = bg_fit;
        self.scroll_speed = number(scroll_speed, "scroll_speed")?.clamp(0.1, 5.0);
        let ligatures = ligatures.as_bool().ok_or_else(|| SurfaceError("terminal.ligatures: expected a boolean".into()))?;
        let family = family.as_str().ok_or_else(|| SurfaceError("terminal.family: expected a string".into()))?.to_string();
        let padding_y = number(padding_y, "padding_y")?.clamp(0.0, 64.0);
        let cell_width = number(cell_width, "cell_width")?.clamp(0.8, 2.0);
        let scrollbar = scrollbar.as_bool().ok_or_else(|| SurfaceError("terminal.scrollbar: expected a boolean".into()))?;
        let scrollbar_changed = scrollbar != self.scrollbar;
        self.scrollbar = scrollbar;
        let font = clamp_font(number(font, "font")?);
        let padding = number(padding, "padding")?.clamp(0.0, 64.0);
        let focused = focused.as_bool().ok_or_else(|| SurfaceError("terminal.focused: expected a boolean".into()))?;
        let text = frame.as_str().ok_or_else(|| SurfaceError("terminal.frame: expected a string".into()))?;
        // Validate everything before changing what is drawn.
        // Identical encoded frame strings need neither a full Frame::decode nor a GPU repaint.
        let t0 = std::time::Instant::now();
        let decoded = if text.is_empty() || text == self.last_frame {
            None
        } else {
            let f = Frame::decode(text).map_err(|e| SurfaceError(format!("terminal.frame: {e}")))?;
            self.last_frame.clear();
            self.last_frame.push_str(text);
            Some(f)
        };
        if let Some(f) = &decoded {
            perf::mark("gpu.bind", || {
                let shown = f.cells.iter().filter(|c| !c.text.trim().is_empty()).count();
                format!("{}x{} bytes={} shown={shown} decode={:.2}ms", f.cols, f.rows, text.len(), t0.elapsed().as_secs_f64() * 1000.0)
            });
        }
        let mut misfit = false;
        let mut refit = false;
        let mut announce = false;
        if let Some(f) = decoded {
            // A scroll moves the view over the same rows in the same grid. Another screen (a terminal
            // opened in this canvas, its history arriving, a resize) is not one: it would show the
            // indicator and draw every frame for over a second while the terminal opens.
            let scrolled = f.scroll.offset != self.frame.scroll.offset
                && f.scroll.total == self.frame.scroll.total
                && f.scroll.len == self.frame.scroll.len
                && (f.cols, f.rows) == (self.frame.cols, self.frame.rows);
            // A frame of another grid than the last one, and not this canvas's own: the canvas shows
            // another terminal (a canvas kept while the terminal it draws changes), which has not
            // heard this canvas's size. It is told again below.
            let grid = (f.cols, f.rows);
            misfit = grid != (self.frame.cols, self.frame.rows)
                && self.gesture.zoom().is_none()
                && self.layout.is_some_and(|l| (l.cols, l.rows) != grid);
            if !self.fresh && !f.visually_eq(&self.frame) {
                self.fresh = true;
            }
            // Typing in a program that hides its cursor: the small change the viewport follows across.
            // Only needed when a panned/zoomed viewport camera (`self.cam`) is active.
            if f.session != self.frame.session || (f.cols, f.rows) != (self.frame.cols, self.frame.rows) {
                self.typed = None;
                self.cam_pinned = None;
                self.whole = false;
            } else if self.cam.is_some() {
                if let Some(ch) = vp::changes(&self.frame, &f) {
                    if ch.small.is_some() {
                        self.typed = ch.small;
                    }
                }
            }
            let fitted_changed = f.mode(regina_frame::frame::modes::FITTED) != self.frame.mode(regina_frame::frame::modes::FITTED);
            let regrid = grid != (self.frame.cols, self.frame.rows);
            let new_session = f.session != 0 && f.session != self.session;
            if new_session {
                self.session = f.session;
            }
            // A fitted grid that changed (the core resized for another
            // viewer) is drawn again at its scale; it is never a misfit.
            if f.mode(regina_frame::frame::modes::FITTED) {
                misfit = false;
                refit = regrid || fitted_changed;
            } else {
                refit = fitted_changed;
            }
            self.frame = f;
            // The canvas's own selection gives way to the terminal's once the terminal applied the last
            // message that moved it (never while a finger still places it), or another terminal or grid
            // is shown, or the terminal never answered.
            if let Some(l) = &self.local {
                let caught_up = !l.placing && self.frame.sel_ack >= l.seq;
                let lost = !l.placing && self.now_ms - l.done_at > LOCAL_SELECTION_MS;
                if caught_up || lost || new_session || regrid {
                    self.local = None;
                }
            }
            // The scrolls a drag to an edge posted are in the frame once it acknowledges the message after them.
            let top_now = self.frame.scroll.offset as i64 + self.frame.row_base;
            let shown = self.pending_top.is_some_and(|(top, seq)| seq != u32::MAX && (self.frame.sel_ack >= seq || top == top_now));
            if self.drag.is_none() || shown || new_session || regrid {
                self.pending_top = None;
            }
            if new_session {
                // Selection messages not taken yet name the rows of the terminal shown before.
                self.out.retain(|t| msgs::split_origin(t).1.is_none());
            }
            self.repaint();
            if new_session {
                // Another terminal in this canvas: it hears how it is shown.
                announce = true;
            }
            if scrolled {
                self.scrolled_at = self.now_ms;
            }
        }
        if misfit {
            self.told = None;
        }
        // Through a viewport the content's columns and what it follows change with every frame: it is aimed again, and
        // laid out again when the content no longer fits a width it was drawn larger for.
        if let (false, Some(c)) = (refit, self.cam) {
            let span = vp::content_cols(&self.frame).map_or(self.frame.cols, |(a, b)| b - a + 1) as f32;
            if c.grown && span * c.cell.0 > c.x.view + 0.01 {
                refit = true;
            } else if let Some((a, b)) = vp::content_cols(&self.frame) {
                self.cam = Some(Cam { x: Axis { lo: a as f32 * c.cell.0, hi: (b + 1) as f32 * c.cell.0, ..c.x }, ..c });
            }
        }
        if !refit && self.cam.is_some() {
            self.aim();
            self.place_camera();
        }
        let relayout = misfit || refit || view_font != self.view_font || font != self.font || padding != self.padding || padding_y != self.padding_y || cell_width != self.cell_width || ligatures != self.ligatures || family != self.family;
        self.ligatures = ligatures;
        self.family = family;
        self.view_font = view_font;
        self.padding_y = padding_y;
        self.cell_width = cell_width;
        self.font = font;
        self.padding = padding;
        let focused_changed = focused != self.focused;
        if focused_changed {
            self.focused = focused;
            self.post(Msg::Focus(focused));
            self.post_view(false);
        }
        if announce {
            self.post_view(true);
        }
        if relayout {
            self.relayout();
        } else if bg_changed || scrollbar_changed || focused_changed {
            self.repaint();
        }
        Ok(())
    }

    fn size(&mut self, width: f32, height: f32) -> bool {
        if (width, height) == self.size {
            return false;
        }
        self.size = (width, height);
        self.relayout();
        true
    }

    fn max_fps(&self) -> u32 {
        // Only a blinking cursor animating: a few frames a second are enough.
        // Never while typing or while the screen changes (`ACTIVE_MS`).
        if self.gesture.animating()
            || self.gesture.zoom().is_some()
            || self.gesture.view_zoom().is_some()
            || self.camera_moving()
            || self.now_ms - self.scrolled_at < INDICATOR_MS * 1.5
            || self.now_ms - self.hovered_at < 300.0
            || self.fresh
            || self.at_edge().is_some()
            || self.camera_edge().is_some()
            || self.tap_focus.is_some()
            || self.now_ms - self.active_at < ACTIVE_MS
        {
            0
        } else {
            2
        }
    }

    fn opaque(&self) -> bool {
        true
    }

    fn wants_input(&self) -> bool {
        true
    }

    fn wants_pads(&self) -> bool {
        false
    }

    fn input(&mut self, event: &InputEvent) {
        match event {
            InputEvent::Pointer { kind: PointerKind::Mouse, phase, x, y, at_ms, buttons, shift_key, ctrl_key, alt_key, meta_key, .. } => {
                // A desktop mouse: selects, clicks, reports to a program that asked for it.
                self.now_ms = self.now_ms.max(*at_ms);
                if *phase == PointerPhase::Down {
                    self.engage(*at_ms, true);
                }
                let held = (*shift_key as u16 * mods::SHIFT)
                    | (*ctrl_key as u16 * mods::CTRL)
                    | (*alt_key as u16 * mods::ALT)
                    | (*meta_key as u16 * mods::SUPER);
                self.mouse(*phase, *buttons, held, *x, *y, *at_ms);
            }
            InputEvent::Pointer { id, phase, x, y, at_ms, .. } => {
                // A finger focuses the terminal (W7a: the screen focused last has the size) only by a tap
                // ([`Terminal::pointer`]): a drag, a pinch, a long press to read or select is reading.
                self.now_ms = self.now_ms.max(*at_ms);
                self.pointer(*id, *phase, *x, *y, *at_ms);
            }
            InputEvent::Wheel { dx, dy, x, y, ctrl_key, .. } => {
                // Scrolling is strictly local reading: never send VIEW/focus to the core.
                // A sideways wheel (a trackpad's, Shift+wheel) moves a viewport across.
                if let (Some(c), true) = (self.cam, *dx != 0.0 && !*ctrl_key) {
                    let to = (c.x.clamp(self.cam_at.0 + dx * self.scroll_speed), self.cam_at.1);
                    self.cam_at = to;
                    self.cam_goal = to;
                    self.cam_pinned = Some(self.focus());
                    self.place_camera();
                    self.fresh = true;
                }
                if *ctrl_key {
                    // A trackpad pinch (or Ctrl+wheel): the font.
                    self.post(Msg::Font(clamp_font(self.font * (1.0 - dy / 200.0))));
                } else if let Some(layout) = self.layout {
                    // A wheel step is a line, a macOS trackpad many small pixel
                    // deltas: the recognizer keeps the part row for the next one.
                    let rows = self.gesture.wheel(*dy * self.scroll_speed, layout.cell_h);
                    if rows != 0 {
                        if self.frame.mode(regina_frame::frame::modes::MOUSE) && self.frame.mode(regina_frame::frame::modes::ALT_SCREEN) {
                            let (col, row) = layout.cell_at(*x, *y, 0.0);
                            self.post(Msg::Wheel { col, row, up: rows < 0, count: rows.unsigned_abs() as u16 });
                        } else {
                            self.post(Msg::Scroll(rows));
                        }
                    }
                }
            }
            InputEvent::Key { code, key, down, repeat, .. } => self.key(code, key, *down, *repeat),
            InputEvent::Blur { .. } => {
                self.held = 0;
                for m in self.gesture.reset() {
                    self.post(m);
                }
                self.drag = None;
            }
            InputEvent::Message { text, .. } => {
                // The view's commands: `font <pt>` (Settings), `bottom`, `clear-selection`.
                let mut parts = text.split(' ');
                match (parts.next(), parts.next()) {
                    (Some("font"), Some(v)) => {
                        if let Ok(f) = v.parse::<f32>() {
                            self.font = clamp_font(f);
                            self.relayout();
                        }
                    }
                    (Some("bottom"), None) => {
                        self.cam_pinned = None;
                        self.post(Msg::ScrollBottom)
                    }
                    (Some("clear-selection"), None) => self.post(Msg::SelectClear),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn input_changed(&self) -> bool {
        true
    }

    fn messages(&mut self) -> Vec<String> {
        self.out.drain(..).collect()
    }

    fn published(&mut self) -> Option<String> {
        self.published.take()
    }

    fn take_error(&mut self) -> Option<SurfaceError> {
        self.error.take()
    }

    fn render(
        &mut self,
        frame: &GpuFrame,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
    ) -> bool {
        self.now_ms = frame.now_ms;
        if std::mem::take(&mut self.fresh) {
            self.active_at = frame.now_ms;
        }
        if frame.scale != self.scale || (frame.width, frame.height) != self.size {
            self.scale = frame.scale;
            self.size = (frame.width, frame.height);
            self.relayout();
        }
        // The gesture clock: long presses and flings. Skip cloning the whole Frame when idle.
        if self.gesture.animating() {
            let frame_now = self.frame.clone();
            let link = |c: u16, r: u16| frame_now.link_at(c, r).map(|l| l.uri.clone());
            let blank = |c: u16, r: u16| frame_now.cell(c, r).is_none_or(|cell| cell.text.trim().is_empty());
            if let Some(view) = self.gesture_view(&link, &blank) {
                for m in self.gesture.tick(&view, frame.now_ms) {
                    self.post(m);
                }
            }
        }
        // A fling over the viewport moves it.
        self.take_camera((self.size.0 / 2.0, self.size.1 / 2.0));
        self.tap_focus_due(frame.now_ms);
        let easing = self.ease_camera(frame.now_ms);
        self.edge_scroll(frame.now_ms);
        if self.local.as_ref().is_some_and(|l| !l.placing && frame.now_ms - l.done_at > LOCAL_SELECTION_MS) {
            self.local = None;
            self.repaint();
        }
        let (Some(renderer), Some(layout)) = (self.renderer.as_mut(), self.layout) else { return false };
        // The atlas is one texture: never larger than this device takes.
        renderer.glyphs.set_max_atlas(device.limits().max_texture_dimension_2d);
        let (w, h) = frame.pixels();
        let origin = ((layout.origin.0 * self.scale).round() as i32, (layout.origin.1 * self.scale).round() as i32);
        let since_scroll = frame.now_ms - self.scrolled_at;
        let indicator = if since_scroll < INDICATOR_MS { 1.0 } else { (1.0 - (since_scroll - INDICATOR_MS) / 400.0).max(0.0) as f32 };
        let hover_link = self.hover.and_then(|(c, r)| self.frame.cell(c, r)).map_or(0, |cell| cell.link);
        let view = View {
            hover_link,
            scrollbar: self.scrollbar,
            width: w,
            height: h,
            origin,
            shift: (self.gesture.shift() * self.scale).round() as i32,
            now_ms: frame.now_ms,
            focused: self.focused,
            indicator,
            scale: self.scale,
        };
        let t_build = std::time::Instant::now();
        let quads = renderer.build(self.drawn.as_ref().unwrap_or(&self.frame), &view);
        let build_ms = t_build.elapsed().as_secs_f64() * 1000.0;
        let bytes = instances(quads);
        let count = quads.len() as u32;

        let t_gpu = std::time::Instant::now();
        let mut pipelines = 0;
        let gpu = match self.gpu.take() {
            Some(g) if g.format == format => g,
            _ => {
                pipelines += 1;
                build(device, format, (renderer.glyphs.atlas.width, renderer.glyphs.atlas.height))
            }
        };
        let mut gpu = gpu;
        // The atlas: a new texture when it grew, the rows written since otherwise.
        let atlas = &mut renderer.glyphs.atlas;
        if gpu.atlas_size != (atlas.width, atlas.height) {
            pipelines += 1;
            gpu = build(device, format, (atlas.width, atlas.height));
            atlas.dirty = Some((0, atlas.height));
        }
        if gpu.atlas_generation != Some(atlas.generation) {
            atlas.dirty = Some((0, atlas.height));
            gpu.atlas_generation = Some(atlas.generation);
        }
        let uploaded = atlas.dirty;
        if let Some((y0, y1)) = atlas.dirty.take() {
            let start = (y0 * atlas.width * 4) as usize;
            let end = (y1 * atlas.width * 4) as usize;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &gpu.atlas,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: y0, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &atlas.pixels[start..end],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(atlas.width * 4), rows_per_image: Some(y1 - y0) },
                wgpu::Extent3d { width: atlas.width, height: y1 - y0, depth_or_array_layers: 1 },
            );
        }
        if bytes.len() as u64 > gpu.capacity {
            let capacity = (bytes.len() as u64).next_power_of_two().max(INSTANCE_SIZE * 1024);
            gpu.vertices = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("terminal quads"),
                size: capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            gpu.capacity = capacity;
        }
        if !bytes.is_empty() {
            queue.write_buffer(&gpu.vertices, 0, &bytes);
        }
        let srgb = if format.is_srgb() { 1.0f32 } else { 0.0 };
        let uniform: Vec<u8> = [w as f32, h as f32, atlas.width as f32, atlas.height as f32, srgb, 0.0, 0.0, 0.0]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        queue.write_buffer(&gpu.uniform, 0, &uniform);
        // The background image: read once per file (the data crate's RGBA copy), kept on the GPU, placed each frame.
        let background = if self.bg_path.is_empty() || self.bg_opacity <= 0.0 {
            // No picture (Remove, or a theme switch to one without): the last one's texture is let go, not kept for
            // the canvas's life.
            if let Some(b) = self.background.as_mut() {
                b.unload();
            }
            None
        } else {
            let bgr = match self.background.take() {
                Some(b) if b.format == format => b,
                _ => Background::new(device, format),
            };
            let mut bgr = bgr;
            bgr.load(device, queue, &self.bg_path);
            let placed = bgr.place(queue, (w as f32, h as f32), self.bg_opacity, self.bg_fit);
            self.background = Some(bgr);
            placed.then_some(())
        };
        {
            let bg = self.frame.bg;
            let lin = |c: u8| {
                let c = c as f64 / 255.0;
                if srgb > 0.5 { if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) } } else { c }
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("terminal"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: lin(bg.r), g: lin(bg.g), b: lin(bg.b), a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            // The picture first, over the theme's background: the cells' own backgrounds and the text over it.
            if let (Some(()), Some(b)) = (background, self.background.as_ref()) {
                b.draw(&mut pass);
            }
            let cells = cell_instances(count, background.is_some());
            if !cells.is_empty() {
                pass.set_pipeline(&gpu.pipeline);
                pass.set_bind_group(0, &gpu.bind, &[]);
                pass.set_vertex_buffer(0, gpu.vertices.slice(..bytes.len() as u64));
                pass.draw(0..4, cells);
            }
        }
        self.gpu = Some(gpu);
        if perf::on() {
            let shown = self.frame.cells.iter().filter(|c| !c.text.trim().is_empty()).count();
            let gpu_ms = t_gpu.elapsed().as_secs_f64() * 1000.0;
            let (aw, ah) = (atlas.width, atlas.height);
            perf::mark("gpu.render", || {
                format!(
                    "{}x{} shown={shown} quads={count} build={build_ms:.2}ms gpu={gpu_ms:.2}ms pipelines={pipelines} atlas={}x{} upload={uploaded:?}",
                    self.frame.cols, self.frame.rows, aw, ah
                )
            });
        }
        // Keep drawing while something moves: a fling, a pinch, the indicator
        // fading, a blinking cursor or text (paced by `max_fps`).
        let blinking = self.blinking();
        self.gesture.animating()
            || self.gesture.zoom().is_some()
            || self.gesture.view_zoom().is_some()
            || easing
            || self.tap_focus.is_some()
            || since_scroll < INDICATOR_MS + 400.0
            || blinking
            || self.at_edge().is_some()
            || self.camera_edge().is_some()
            || !self.out.is_empty()
    }
}

/// The quads drawn over the picture: all of them, or, with a picture, all but the first. The scene's first quad
/// paints the whole canvas in the terminal's background, opaque (regina-render's `scene::build`): drawn over the
/// picture it hid it entirely. The pass's clear is that same colour, so without the quad nothing else changes.
fn cell_instances(count: u32, picture: bool) -> std::ops::Range<u32> {
    (if picture { 1.min(count) } else { 0 })..count
}

/// How a background image fills the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    /// Covers the canvas, cut at its edges (CSS's `cover`).
    Cover,
    /// Inside the canvas, whole (CSS's `contain`).
    Contain,
    /// Stretched to the canvas.
    Stretch,
}

/// The background image's shader: one quad, the picture sampled at the opacity asked for, premultiplied.
pub const BACKGROUND_SHADER: &str = r#"
struct B { rect: vec4<f32>, uv: vec4<f32>, a: vec4<f32> }
@group(0) @binding(0) var<uniform> b: B;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
struct O { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) i: u32) -> O {
  let c = vec2<f32>(f32(i & 1u), f32((i >> 1u) & 1u));
  var o: O;
  o.pos = vec4<f32>(mix(b.rect.x, b.rect.z, c.x), mix(b.rect.y, b.rect.w, c.y), 0.0, 1.0);
  o.uv = vec2<f32>(mix(b.uv.x, b.uv.z, c.x), mix(b.uv.y, b.uv.w, c.y));
  return o;
}
@fragment fn fs(i: O) -> @location(0) vec4<f32> {
  let t = textureSample(tex, samp, i.uv);
  let a = t.a * b.a.x;
  return vec4<f32>(t.rgb * a, a);
}
"#;

/// Where the picture goes on a `w` x `h` canvas, in clip space (left, top, right, bottom).
fn placement(w: f32, h: f32, iw: f32, ih: f32, fit: Fit) -> [f32; 4] {
    let (dw, dh) = match fit {
        Fit::Stretch => (w, h),
        Fit::Cover => {
            let s = (w / iw).max(h / ih);
            (iw * s, ih * s)
        }
        Fit::Contain => {
            let s = (w / iw).min(h / ih);
            (iw * s, ih * s)
        }
    };
    let (x0, y0) = ((w - dw) / 2.0, (h - dh) / 2.0);
    let ndc = |x: f32, y: f32| (x / w * 2.0 - 1.0, 1.0 - y / h * 2.0);
    let (l, t) = ndc(x0, y0);
    let (r, b) = ndc(x0 + dw, y0 + dh);
    [l, t, r, b]
}

/// The pixels of a prepared copy: `RGBA`, width and height (little-endian u32), then the pixels.
fn read_rgba(path: &str) -> Option<(u32, u32, Vec<u8>)> {
    let data = std::fs::read(path).ok()?;
    if data.len() < 12 || &data[..4] != b"RGBA" {
        return None;
    }
    let w = u32::from_le_bytes(data[4..8].try_into().ok()?);
    let h = u32::from_le_bytes(data[8..12].try_into().ok()?);
    let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    (w > 0 && h > 0 && data.len() == 12 + len).then(|| (w, h, data[12..].to_vec()))
}

/// The background image on the GPU: its pipeline, and the texture of the file last read.
struct Background {
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform: wgpu::Buffer,
    /// The file read (also when it could not be: it is not read again every frame), and its bind group and size.
    loaded: String,
    texture: Option<(wgpu::BindGroup, f32, f32)>,
}

impl Background {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Background {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("terminal background"), source: wgpu::ShaderSource::Wgsl(BACKGROUND_SHADER.into()) });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("terminal background"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("terminal background"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("terminal background"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("terminal background"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor { label: Some("terminal background"), size: 48, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        Background { format, pipeline, layout, sampler, uniform, loaded: String::new(), texture: None }
    }

    /// Lets the texture go (the pipeline is kept): the next picture is read again.
    fn unload(&mut self) {
        self.loaded.clear();
        self.texture = None;
    }

    /// Reads `path` into a texture when it is not the file read last.
    fn load(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, path: &str) {
        if self.loaded == path {
            return;
        }
        self.loaded = path.to_string();
        self.texture = None;
        let Some((w, h, pixels)) = read_rgba(path) else { return };
        let max = device.limits().max_texture_dimension_2d;
        if w > max || h > max {
            return;
        }
        // The copy holds sRGB values: an sRGB target samples them as linear light, as the text's colours are.
        let tex_format = if self.format.is_srgb() { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("terminal background"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: tex_format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            size,
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terminal background"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        self.texture = Some((bind, w as f32, h as f32));
    }

    /// Writes where the picture goes and how opaque it is; false when there is no picture to draw.
    fn place(&self, queue: &wgpu::Queue, (w, h): (f32, f32), opacity: f32, fit: Fit) -> bool {
        let Some((_, iw, ih)) = &self.texture else { return false };
        if w <= 0.0 || h <= 0.0 {
            return false;
        }
        let rect = placement(w, h, *iw, *ih, fit);
        let data: Vec<u8> = rect.iter().chain(&[0.0, 0.0, 1.0, 1.0]).chain(&[opacity, 0.0, 0.0, 0.0]).flat_map(|f| f.to_le_bytes()).collect();
        queue.write_buffer(&self.uniform, 0, &data);
        true
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some((bind, _, _)) = &self.texture {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..4, 0..1);
        }
    }
}

fn build(device: &wgpu::Device, format: wgpu::TextureFormat, atlas_size: (u32, u32)) -> Gpu {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("terminal"),
        source: wgpu::ShaderSource::Wgsl(regina_render::raster::SHADER.into()),
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("terminal"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("terminal"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let attributes = [
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 0 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 16, shader_location: 1 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 32, shader_location: 2 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint32, offset: 48, shader_location: 3 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32, offset: 52, shader_location: 4 },
    ];
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("terminal"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: INSTANCE_SIZE,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &attributes,
            })],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("terminal uniform"),
        size: 32,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let atlas = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("terminal glyphs"),
        size: wgpu::Extent3d { width: atlas_size.0, height: atlas_size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = atlas.create_view(&wgpu::TextureViewDescriptor::default());
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("terminal"),
        layout: &layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
        ],
    });
    let capacity = INSTANCE_SIZE * 4096;
    let vertices = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("terminal quads"),
        size: capacity,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    Gpu { format, pipeline, uniform, atlas, atlas_size, atlas_generation: None, bind, vertices, capacity }
}

fn terminal() -> Box<dyn Surface> {
    perf::mark("gpu.surface", String::new);
    Box::new(Terminal::default())
}

/// The module's surfaces.
/// The terminal surface's arity: every argument `Terminal::arguments` declares. Exact
/// checks it against that list on each bind (expo/exact f5da9e75b): a mismatch fails the
/// bind, the surface never renders, the canvas never reports its size and the terminal
/// never attaches (it stayed blank on Android).
const TERMINAL_ARITY: usize = 14;

pub static REGISTRY: Registry = Registry { surfaces: &[("terminal", TERMINAL_ARITY, terminal)], shaders: &[] };

exact_gpu::module!(REGISTRY);

#[cfg(test)]
mod selection_tests;

#[cfg(test)]
mod viewport_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use exact_gpu::Surface;

    fn press(t: &mut Terminal, code: &str, key: &str, down: bool) {
        t.input(&InputEvent::Key {
            code: code.into(),
            key: key.into(),
            down,
            repeat: false,
            at_ms: 0.0,
        });
    }

    /// Presses `modifiers` then `code`, answering the font it settled on and the
    /// messages the key's press posted: a zoom chord is the canvas's, never the
    /// program's (the font itself is remembered, no key is sent).
    fn chord(t: &mut Terminal, modifiers: &[&str], code: &str, key: &str) -> (f32, Vec<String>) {
        let _ = t.messages();
        for m in modifiers {
            press(t, m, "", true);
        }
        let _ = t.messages();
        press(t, code, key, true);
        let msgs = t.messages();
        press(t, code, key, false);
        for m in modifiers.iter().rev() {
            press(t, m, "", false);
        }
        (t.font, msgs)
    }

    /// A key's echo comes back as a new frame a round trip after the key was
    /// drawn: paced like a blinking cursor (5 frames a second) it waited up to
    /// 200 ms for its slot. A key and a changed screen lift the pace until a
    /// second after the draw that showed them; an idle cursor is paced again.
    #[test]
    fn a_key_and_a_new_screen_are_drawn_unpaced_and_an_idle_cursor_is_paced() {
        let fg = Rgb::hex24(0xd2d4d9);
        let bg = Rgb::hex24(0x17191d);
        let mut t = Terminal::default();
        assert_eq!(t.max_fps(), 2, "idle: only a blinking cursor draws");
        press(&mut t, "KeyA", "a", true);
        assert_eq!(t.max_fps(), 0, "a key's echo must not wait for a paced slot");
        // The draw that showed it (render takes the time, as here).
        t.now_ms = 10_000.0;
        t.active_at = std::mem::take(&mut t.fresh).then_some(t.now_ms).unwrap();
        t.now_ms = 10_000.0 + ACTIVE_MS - 1.0;
        assert_eq!(t.max_fps(), 0, "still typing: the next echo is drawn at once");
        t.now_ms = 10_000.0 + ACTIVE_MS;
        assert_eq!(t.max_fps(), 2, "a second later only the cursor blinks");
        let inputs = |frame: &Frame| -> Vec<Value> {
            let mut v: Vec<Value> = t.arguments().into_iter().map(|(_, v)| v).collect();
            v[0] = Value::str(&frame.encode());
            v
        };
        let same = inputs(&Frame::blank(80, 24, fg, bg));
        let echoed = inputs(&Frame::blank(81, 24, fg, bg));
        t.bind(&same, None).unwrap();
        assert_eq!(t.max_fps(), 2, "the same screen again changes nothing");
        t.bind(&echoed, None).unwrap();
        assert_eq!(t.max_fps(), 0, "output (an echo) is drawn at the display's rate");
    }

    /// What a zoom posts: the font to remember, and no key for the program.
    fn zoomed(font: f32) -> (f32, Vec<String>) {
        (font, vec![format!("font {font}")])
    }

    #[test]
    fn control_and_command_zoom_the_font_and_send_nothing() {
        // Ctrl as before, and Cmd (Exact's SUPER: the host reports the Mac's
        // Command as MetaLeft/MetaRight) as on a Mac.
        for modifier in ["ControlLeft", "MetaLeft", "MetaRight"] {
            for (code, key, delta) in [
                ("Equal", "=", 1.0),
                ("NumpadAdd", "+", 1.0),
                ("Minus", "-", -1.0),
                ("NumpadSubtract", "-", -1.0),
            ] {
                let mut t = Terminal::default();
                let before = t.font;
                assert_eq!(
                    chord(&mut t, &[modifier], code, key),
                    zoomed(before + delta),
                    "{modifier} and {code}"
                );
            }
            for code in ["Digit0", "Numpad0"] {
                let mut t = Terminal::default();
                t.input(&InputEvent::Message {
                    text: "font 20".into(),
                    at_ms: 0.0,
                });
                let default = regina_frame::metrics::DEFAULT_FONT;
                assert_eq!(
                    chord(&mut t, &[modifier], code, "0"),
                    zoomed(default),
                    "{modifier} and {code} resets"
                );
            }
        }
    }

    #[test]
    fn command_shift_plus_zooms_too() {
        // `+` on a Mac's keyboard is Shift+Equal: the chord ignores Shift.
        let mut t = Terminal::default();
        let before = t.font;
        assert_eq!(
            chord(&mut t, &["MetaLeft", "ShiftLeft"], "Equal", "+"),
            zoomed(before + 1.0)
        );
        assert_eq!(
            chord(&mut t, &["ControlLeft", "ShiftLeft"], "Equal", "+"),
            zoomed(before + 2.0)
        );
    }

    #[test]
    fn option_keeps_the_chord_for_the_program() {
        // Cmd+Option+plus is not a zoom: it is a key for the program.
        let mut t = Terminal::default();
        let before = t.font;
        let (font, msgs) = chord(&mut t, &["MetaLeft", "AltLeft"], "Equal", "=");
        assert_eq!(font, before);
        assert_eq!(msgs, vec!["key Equal = 12 down".to_string()], "SUPER|ALT");
    }

    #[test]
    fn a_small_wheel_delta_waits_until_it_makes_a_row() {
        // A macOS trackpad sends many small pixel deltas: they add up, and none
        // is rounded away (a mouse's line step still goes through whole).
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let cell_h = t.layout.unwrap().cell_h;
        let _ = t.messages();
        let mut rows = 0;
        for _ in 0..16 {
            let wheel = InputEvent::Wheel {
                dx: 0.0,
                dy: cell_h / 8.0,
                x: 100.0,
                y: 100.0,
                shift_key: false,
                ctrl_key: false,
                alt_key: false,
                meta_key: false,
                at_ms: 0.0,
            };
            t.input(&wheel);
            for m in t.messages() {
                if let Some(n) = m.strip_prefix("scroll ") {
                    rows += n.parse::<i32>().unwrap();
                }
            }
        }
        assert_eq!(rows, 2, "sixteen eighth-row deltas are two rows");
    }

    fn mouse_event(phase: PointerPhase, x: f32, y: f32, buttons: u32) -> InputEvent {
        InputEvent::Pointer {
            id: 0,
            phase,
            x,
            y,
            dx: 0.0,
            dy: 0.0,
            kind: PointerKind::Mouse,
            buttons,
            shift_key: false,
            ctrl_key: false,
            alt_key: false,
            meta_key: false,
            at_ms: 0.0,
        }
    }

    fn scrolled_terminal() -> Terminal {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let rows = t.layout.unwrap().rows as u64;
        t.frame.scroll = regina_frame::frame::ScrollInfo { total: 1000, offset: 800, len: rows };
        let _ = t.messages();
        t
    }

    #[test]
    fn the_scroll_thumb_follows_a_drag_on_its_strip() {
        let mut t = scrolled_terminal();
        let l = t.layout.unwrap();
        // A press on the strip at the top of the track scrolls to the oldest row, at once.
        t.input(&mouse_event(PointerPhase::Down, 395.0, l.origin.1, 1));
        // (A press is also use, W7a: "view 2" goes with it.)
        let sent: Vec<String> = t.messages().into_iter().filter(|m| !m.starts_with("view ")).collect();
        assert_eq!(sent, vec![format!("scroll {}", -800)], "to the top from row 800");
        // A drag to the bottom scrolls to the newest.
        t.input(&mouse_event(PointerPhase::Move, 395.0, 299.0, 1));
        let want = (1000 - l.rows as i64) - 800;
        assert_eq!(t.messages(), vec![format!("scroll {want}")]);
        // Released: the next press elsewhere is the terminal's own (a selection starts, no scroll).
        t.input(&mouse_event(PointerPhase::Up, 395.0, 299.0, 0));
        t.input(&mouse_event(PointerPhase::Down, 50.0, 50.0, 1));
        assert!(t.messages().iter().all(|m| !m.starts_with("scroll")));
    }

    #[test]
    fn a_press_beside_the_strip_or_with_nothing_to_scroll_is_not_a_thumb_grab() {
        let mut t = scrolled_terminal();
        t.input(&mouse_event(PointerPhase::Down, 200.0, 100.0, 1));
        assert!(t.messages().iter().all(|m| !m.starts_with("scroll")), "the middle of the pane");
        let mut t = scrolled_terminal();
        t.frame.scroll.total = t.frame.scroll.len;
        t.input(&mouse_event(PointerPhase::Down, 395.0, 100.0, 1));
        assert!(t.messages().iter().all(|m| !m.starts_with("scroll")), "no scrollback: no thumb");
        let mut t = scrolled_terminal();
        t.scrollbar = false;
        t.input(&mouse_event(PointerPhase::Down, 395.0, 100.0, 1));
        assert!(t.messages().iter().all(|m| !m.starts_with("scroll")), "a hidden thumb is not grabbed");
    }

    #[test]
    fn the_scroll_speed_multiplies_the_wheel() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let cell_h = t.layout.unwrap().cell_h;
        t.scroll_speed = 3.0;
        let _ = t.messages();
        t.input(&InputEvent::Wheel { dx: 0.0, dy: cell_h, x: 100.0, y: 100.0, shift_key: false, ctrl_key: false, alt_key: false, meta_key: false, at_ms: 0.0 });
        // Scrolling is strictly local reading: it never sends a VIEW/focus update.
        assert_eq!(t.messages(), vec!["scroll 3".to_string()]);
    }

    /// A frame bound with `frame` as its only change from the defaults.
    fn bind_frame(t: &mut Terminal, frame: &Frame) {
        t.bind(
            &[Value::str(&frame.encode()), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(true), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(""), Value::str(""), Value::Number(0.0), Value::str("cover")],
            None,
        )
        .unwrap();
    }

    /// A canvas kept while the terminal it draws changes (#93 kept one for every terminal): the
    /// terminal opened in it has not heard its size, and the canvas, whose own size did not change,
    /// told none, so that terminal waited for a size. A frame of another grid than the canvas's is
    /// answered with the size again, once; the canvas's own grid is not, and a pinch is not.
    #[test]
    fn a_reused_canvas_tells_its_size_to_a_terminal_of_another_grid() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let layout = t.layout.unwrap();
        let sizes = |t: &mut Terminal| t.messages().into_iter().filter(|m| m.starts_with("size ")).collect::<Vec<_>>();
        assert_eq!(sizes(&mut t).len(), 1, "the first layout tells it");
        let fg = Rgb::hex24(0xd2d4d9);
        let bg = Rgb::hex24(0x17191d);
        // The terminal it shows, at its size: nothing to say.
        bind_frame(&mut t, &Frame::blank(layout.cols, layout.rows, fg, bg));
        assert!(sizes(&mut t).is_empty());
        // Another terminal, still at its own grid: the size again.
        bind_frame(&mut t, &Frame::blank(80, 24, fg, bg));
        assert_eq!(sizes(&mut t), vec![format!("size {} {} {} {}", layout.cols, layout.rows, t.renderer.as_ref().unwrap().glyphs.metrics().cell_w, t.renderer.as_ref().unwrap().glyphs.metrics().cell_h)]);
        // Its next frames at that grid (before it follows) say nothing more: once per grid.
        bind_frame(&mut t, &Frame::blank(80, 24, fg, bg));
        assert!(sizes(&mut t).is_empty());
        // It followed: quiet.
        bind_frame(&mut t, &Frame::blank(layout.cols, layout.rows, fg, bg));
        assert!(sizes(&mut t).is_empty());
    }

    /// The scroll indicator (and drawing every frame while it fades) is for a scroll over the same rows,
    /// not for another screen arriving: a terminal opening, or its history coming in under it, drew
    /// every frame for over a second as it opened.
    #[test]
    fn a_new_screen_is_not_a_scroll() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        t.now_ms = 10_000.0;
        let layout = t.layout.unwrap();
        let mut f = Frame::blank(layout.cols, layout.rows, Rgb::hex24(0xd2d4d9), Rgb::hex24(0x17191d));
        f.scroll = regina_frame::frame::ScrollInfo { total: 24, offset: 0, len: layout.rows as u64 };
        bind_frame(&mut t, &f);
        // History arrives above: more rows, the view still at the bottom.
        f.scroll = regina_frame::frame::ScrollInfo { total: 1024, offset: 1000, len: layout.rows as u64 };
        bind_frame(&mut t, &f);
        assert!(t.scrolled_at < 0.0, "no indicator for a new screen");
        // A resize pushes rows into the scrollback: the same total, another offset, another grid.
        let mut smaller = Frame::blank(layout.cols, layout.rows - 4, Rgb::hex24(0xd2d4d9), Rgb::hex24(0x17191d));
        smaller.scroll = regina_frame::frame::ScrollInfo { total: 1024, offset: 1004, len: layout.rows as u64 - 4 };
        bind_frame(&mut t, &smaller);
        assert!(t.scrolled_at < 0.0, "no indicator for a resize");
        bind_frame(&mut t, &f);
        // A scroll: the same rows, another offset.
        f.scroll.offset = 900;
        bind_frame(&mut t, &f);
        assert_eq!(t.scrolled_at, 10_000.0, "a scroll shows the indicator");
    }

    #[test]
    fn the_registered_arity_is_every_declared_argument() {
        // Exact refuses a bind whose registered arity differs from `arguments()`.
        let (name, arity, make) = REGISTRY.surfaces[0];
        assert_eq!(name, "terminal");
        assert_eq!(arity, Terminal::default().arguments().len());
        assert_eq!(arity, make().arguments().len());
    }

    #[test]
    fn the_family_input_picks_the_font_and_an_unknown_family_keeps_the_bundled_one() {
        let mut t = Terminal::default();
        assert_eq!(Terminal::default().arguments().iter().find(|(n, _)| *n == "family").map(|(n, v)| (*n, v.clone())), Some(("family", Value::str(""))));
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let bundled = t.renderer.as_ref().unwrap().glyphs.metrics();
        let bind = |t: &mut Terminal, family: &str| {
            t.bind(
                &[Value::str(""), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(true), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(family), Value::str(""), Value::Number(0.0), Value::str("cover")],
                None,
            )
            .unwrap()
        };
        bind(&mut t, "A Family That Is Surely Not Installed 12345");
        assert_eq!(t.renderer.as_ref().unwrap().glyphs.metrics(), bundled, "not installed: JetBrains Mono stays");
        bind(&mut t, "JetBrains Mono");
        assert_eq!(t.renderer.as_ref().unwrap().glyphs.metrics(), bundled);
        bind(&mut t, "");
        assert_eq!(t.renderer.as_ref().unwrap().glyphs.metrics(), bundled);
    }

    #[test]
    fn the_ligatures_input_reaches_the_renderer_and_defaults_off() {
        let mut t = Terminal::default();
        assert_eq!(Terminal::default().arguments().iter().find(|(n, _)| *n == "ligatures").map(|(n, v)| (*n, v.clone())), Some(("ligatures", Value::Bool(false))));
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        assert!(!t.renderer.as_ref().unwrap().glyphs.ligatures(), "off unless the setting asks");
        let bind = |t: &mut Terminal, on: bool| {
            t.bind(
                &[Value::str(""), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(true), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(on), Value::str(""), Value::str(""), Value::Number(0.0), Value::str("cover")],
                None,
            )
            .unwrap()
        };
        bind(&mut t, true);
        assert!(t.renderer.as_ref().unwrap().glyphs.ligatures());
        bind(&mut t, false);
        assert!(!t.renderer.as_ref().unwrap().glyphs.ligatures());
    }

    #[test]
    fn a_background_image_covers_fits_or_stretches_over_the_canvas() {
        // A 200x100 picture on a 100x100 canvas.
        let [l, t, r, b] = placement(100.0, 100.0, 200.0, 100.0, Fit::Cover);
        assert_eq!((l, t, r, b), (-2.0, 1.0, 2.0, -1.0), "cover: full height, cut at the sides");
        let [l, t, r, b] = placement(100.0, 100.0, 200.0, 100.0, Fit::Contain);
        assert_eq!((l, t, r, b), (-1.0, 0.5, 1.0, -0.5), "contain: full width, bands above and below");
        assert_eq!(placement(100.0, 100.0, 200.0, 100.0, Fit::Stretch), [-1.0, 1.0, 1.0, -1.0]);
    }

    #[test]
    fn the_background_input_is_bound_and_a_bad_copy_draws_nothing() {
        let mut t = Terminal::default();
        let d = std::env::temp_dir().join(format!("regina-gpu-bg-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let good = d.join("a.rgba");
        let mut data = b"RGBA".to_vec();
        data.extend(2u32.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        data.extend([1, 2, 3, 255, 4, 5, 6, 255]);
        std::fs::write(&good, &data).unwrap();
        assert_eq!(read_rgba(good.to_str().unwrap()), Some((2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255])));
        let short = d.join("b.rgba");
        std::fs::write(&short, &data[..14]).unwrap();
        assert_eq!(read_rgba(short.to_str().unwrap()), None, "a copy cut short is refused");
        assert_eq!(read_rgba(d.join("none").to_str().unwrap()), None);
        let inputs = [Value::str(""), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(true), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(""), Value::str(good.to_str().unwrap()), Value::Number(0.4), Value::str("contain")];
        t.bind(&inputs, None).unwrap();
        assert_eq!((t.bg_path.as_str(), t.bg_opacity, t.bg_fit), (good.to_str().unwrap(), 0.4, Fit::Contain));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The scene's first quad is the whole canvas in the terminal's background, opaque: drawn over a background
    /// image it hid the picture entirely (every real frame has it). With a picture the cells' pass starts after it.
    #[test]
    fn a_background_image_is_not_painted_over_by_the_canvas_ground() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let layout = t.layout.unwrap();
        let bg = Rgb::hex24(0x17191d);
        bind_frame(&mut t, &Frame::blank(layout.cols, layout.rows, Rgb::hex24(0xd2d4d9), bg));
        let frame = t.frame.clone();
        let view = View { hover_link: 0, scrollbar: false, width: 400, height: 300, origin: (0, 0), shift: 0, now_ms: 0.0, focused: true, indicator: 0.0, scale: 1.0 };
        let quads = t.renderer.as_mut().unwrap().build(&frame, &view).to_vec();
        let ground = quads[0];
        assert_eq!(ground.rect, [0.0, 0.0, 400.0, 300.0], "the first quad covers the canvas");
        assert_eq!(ground.color[3], 1.0, "opaque");
        let count = quads.len() as u32;
        assert_eq!(cell_instances(count, true), 1..count, "with a picture the ground quad is not drawn over it");
        assert_eq!(cell_instances(count, false), 0..count, "without one every quad is drawn, as before");
        assert_eq!(cell_instances(0, true), 0..0);
    }

    /// A canvas whose picture is taken away (Remove, or its tab switched to a theme without one) lets the texture go.
    #[test]
    fn a_removed_background_image_lets_its_texture_go() {
        let Some(gpu) = exact_gpu::fixture::device_or_skip(exact_gpu::fixture::device()) else {
            eprintln!("skipped: no GPU adapter on this machine");
            return;
        };
        let d = std::env::temp_dir().join(format!("regina-gpu-bg-unload-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let copy = d.join("a.rgba");
        let mut data = b"RGBA".to_vec();
        data.extend(2u32.to_le_bytes());
        data.extend(2u32.to_le_bytes());
        data.extend([255u8, 0, 0, 255].repeat(4));
        std::fs::write(&copy, &data).unwrap();
        let mut t = Terminal::default();
        let bind = |t: &mut Terminal, path: &str| {
            t.bind(&[Value::str(""), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(false), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(""), Value::str(path), Value::Number(0.5), Value::str("cover")], None).unwrap();
        };
        t.size(100.0, 80.0);
        let f = exact_gpu::Frame { width: 100.0, height: 80.0, scale: 1.0, now_ms: 100.0, seekable: true, period_ms: 0.0, children_generation: 0, shader_generation: 0, headroom: 1.0 };
        bind(&mut t, copy.to_str().unwrap());
        exact_gpu::fixture::render(&gpu, &mut t, &f).expect("render");
        assert!(t.background.as_ref().is_some_and(|b| b.texture.is_some()), "the picture is on the GPU");
        bind(&mut t, "");
        exact_gpu::fixture::render(&gpu, &mut t, &f).expect("render");
        assert!(t.background.as_ref().is_none_or(|b| b.texture.is_none()), "and let go once removed");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn bind_focused(t: &mut Terminal, frame: &Frame, focused: bool) {
        t.bind(
            &[Value::str(&frame.encode()), Value::Number(13.0), Value::Number(4.0), Value::Bool(focused), Value::Bool(true), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(""), Value::str(""), Value::Number(0.0), Value::str("cover")],
            None,
        )
        .unwrap();
    }

    fn fitted(cols: u16, rows: u16, session: u32) -> Frame {
        let mut f = Frame::blank(cols, rows, Rgb::hex24(0xd2d4d9), Rgb::hex24(0x17191d));
        f.modes = regina_frame::frame::modes::FITTED;
        f.session = session;
        f
    }

    /// COMPAT W7a, the screenshots' bug from the phone's side: the desktop's
    /// 190x48 grid opened on a phone is drawn whole, scaled to the phone's
    /// width, and the canvas never answers it with a size of its own (which
    /// made the core reflow the desktop to the phone's 55 columns).
    #[test]
    fn a_fitted_grid_is_drawn_whole_and_never_answered_with_a_size() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(390.0, 700.0);
        let natural = t.layout.unwrap();
        let _ = t.messages();
        bind_frame(&mut t, &fitted(190, 48, 7));
        // Readable by default: a viewport over it (docs/viewer-size.md), the whole grid on a double tap.
        assert!(t.cam.is_some() && t.layout.unwrap().cell_w >= vp::MIN_READABLE_CELL);
        t.whole = true;
        t.relayout();
        assert!(t.cam.is_none());
        let l = t.layout.unwrap();
        assert_eq!((l.cols, l.rows), (190, 48), "the core's grid, whole");
        assert!(l.cols as f32 * l.cell_w <= 390.0 - 8.0 + 0.5, "fits the width: {l:?}");
        assert!(l.cell_w < natural.cell_w, "drawn smaller than the phone's own font");
        assert!(!t.messages().iter().any(|m| m.starts_with("size ")), "no size answers a fitted grid");
        // Without the policy (an old core) the canvas still asks for its own grid.
        let mut legacy = Frame::blank(80, 24, Rgb::hex24(0xd2d4d9), Rgb::hex24(0x17191d));
        legacy.session = 7;
        bind_frame(&mut t, &legacy);
        assert!(t.messages().iter().any(|m| m.starts_with("size ")), "the old behaviour for an old core");
    }

    /// The other way round: the phone's 55x22 grid on the desktop fills the
    /// window one way (up to twice the font) and is centred the other way,
    /// instead of a narrow column in a corner of an empty window; the
    /// window's own grid is still what the canvas tells the core (it is used
    /// when the desktop is in use again).
    #[test]
    fn a_small_fitted_grid_is_centred_and_grows_to_the_canvas() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(1600.0, 900.0);
        let natural = t.layout.unwrap();
        bind_frame(&mut t, &fitted(55, 22, 9));
        let l = t.layout.unwrap();
        assert_eq!((l.cols, l.rows), (55, 22));
        assert!(l.cell_w > natural.cell_w, "grown: {l:?} {natural:?}");
        assert!(l.cell_w <= natural.cell_w * MAX_FIT_GROWTH + 1.0, "never past twice the font: {l:?}");
        assert_letterboxed(&l, &natural, 1.0, (1600.0, 900.0), 4.0, 4.0);
        let published = t.published().unwrap();
        assert!(published.contains(&format!(r#""cols":{}"#, natural.cols)), "its own grid: {published}");
    }

    /// The grid fits the canvas inside its padding and is centred in it: the
    /// space left over is the same on both sides, and one way it is no more
    /// than the next whole-pixel cell size would take (or the growth limit
    /// was reached).
    fn assert_letterboxed(l: &Layout, natural: &Layout, scale: f32, (w, h): (f32, f32), pad: f32, pad_y: f32) {
        let (gw, gh) = (l.cols as f32 * l.cell_w, l.rows as f32 * l.cell_h);
        let (left, top) = (l.origin.0 - pad, l.origin.1 - pad_y);
        let (right, bottom) = (w - pad - (l.origin.0 + gw), h - pad_y - (l.origin.1 + gh));
        assert!(left >= -0.5 && right >= -0.5 && top >= -0.5 && bottom >= -0.5, "inside the canvas: {l:?} in {w}x{h}");
        assert!((left - right).abs() <= 1.0, "centred across: {left} {right} ({l:?})");
        assert!((top - bottom).abs() <= 1.0, "centred down: {top} {bottom} ({l:?})");
        // Cells are whole pixels: the next size up adds a pixel to every cell.
        let across = left + right <= l.cols as f32 / scale + l.cell_w + 1.0;
        let down = top + bottom <= l.rows as f32 / scale + l.cell_h + 1.0;
        let grown_out = l.cell_w >= natural.cell_w * MAX_FIT_GROWTH - 1.0;
        assert!(across || down || grown_out, "fills the canvas one way: {left}+{right} {top}+{bottom} ({l:?})");
    }

    /// The 0.1.44 report, from the canvases' side: a desktop window and a
    /// phone, two different ratios, on one terminal, used in turn. Whichever
    /// grid the core has (the desktop's, then the phone's, then the
    /// desktop's), each canvas draws it whole with its cells' own proportions,
    /// centred in its own area, and never tells a size for it: its own grid
    /// (what it reports, what the core gives it when it is the one in use)
    /// never changes, so neither screen's ratio follows the other's.
    #[test]
    fn two_canvases_of_different_ratios_keep_their_own_while_the_grid_alternates() {
        let mut desk = Terminal::default();
        desk.set_scale(2.0);
        desk.size(1600.0, 900.0);
        let mut phone = Terminal::default();
        phone.set_scale(3.0);
        phone.size(390.0, 700.0);
        let own = |t: &Terminal| (t.layout.unwrap().cols, t.layout.unwrap().rows);
        let desk_own = own(&desk);
        let phone_own = own(&phone);
        assert!(desk_own.0 > phone_own.0 && phone_own.1 > phone_own.0 / 3, "two different ratios: {desk_own:?} {phone_own:?}");
        let natural_desk = desk.layout.unwrap();
        let natural_phone = phone.layout.unwrap();
        let desk_ratio = natural_desk.cell_w / natural_desk.cell_h;
        let phone_ratio = natural_phone.cell_w / natural_phone.cell_h;
        let _ = (desk.messages(), phone.messages(), desk.published(), phone.published());
        // One terminal: the same session throughout.
        let session = 20;
        for grid in [desk_own, phone_own, desk_own, phone_own, desk_own] {
            for (t, own_grid, (w, h), ratio) in [
                (&mut desk, desk_own, (1600.0, 900.0), desk_ratio),
                (&mut phone, phone_own, (390.0, 700.0), phone_ratio),
            ] {
                bind_frame(t, &fitted(grid.0, grid.1, session));
                let l = t.layout.unwrap();
                assert_eq!((l.cols, l.rows), grid, "the core's grid, whole");
                if grid != own_grid && w < 1000.0 {
                    // The desktop's grid on the phone: the readable viewport, cells with their own proportions.
                    assert!(t.cam.is_some() && l.cell_w >= vp::MIN_READABLE_CELL - 0.01, "readable: {l:?}");
                    let drawn = l.cell_w / l.cell_h;
                    assert!(((drawn - ratio) / ratio).abs() <= 0.08, "scaled, not stretched: {drawn} vs {ratio}");
                } else if grid != own_grid {
                    assert_letterboxed(&l, if w > 1000.0 { &natural_desk } else { &natural_phone }, if w > 1000.0 { 2.0 } else { 3.0 }, (w, h), 4.0, 4.0);
                    // Cells keep their proportions (a whole-pixel rounding apart).
                    let drawn = l.cell_w / l.cell_h;
                    assert!(((drawn - ratio) / ratio).abs() <= 0.08, "scaled, not stretched: {drawn} vs {ratio}");
                } else {
                    assert_eq!(l, if w > 1000.0 { natural_desk } else { natural_phone }, "its own grid at its own font");
                }
                let said: Vec<String> = t.messages().into_iter().filter(|m| m.starts_with("size ")).collect();
                assert!(said.is_empty(), "a canvas never answers the other's grid with a size: {said:?}");
                if let Some(p) = t.published() {
                    assert!(p.contains(&format!(r#""cols":{},"rows":{}"#, own_grid.0, own_grid.1)), "its own grid stays: {p}");
                }
            }
        }
    }

    /// COMPAT W7a: how the canvas shows the terminal, from Exact's lifecycle
    /// (shown or not: the app in the background, the window minimised; the
    /// window's focus) and the view's `focused`, goes to the terminal; a press
    /// says "focused" again (use); another terminal in the canvas hears it.
    #[test]
    fn the_canvas_says_how_it_shows_its_terminal() {
        let views = |t: &mut Terminal| t.messages().into_iter().filter(|m| m.starts_with("view ")).collect::<Vec<_>>();
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        bind_frame(&mut t, &fitted(80, 24, 3));
        assert_eq!(views(&mut t), vec!["view 2"], "shown and focused: in use");
        t.lifecycle(Lifecycle::Hidden);
        assert_eq!(views(&mut t), vec!["view 0"], "the app went to the background");
        t.lifecycle(Lifecycle::Visible);
        assert_eq!(views(&mut t), vec!["view 2"], "back in front");
        t.lifecycle(Lifecycle::Interrupted);
        assert_eq!(views(&mut t), vec!["view 1"], "the window lost the focus");
        t.lifecycle(Lifecycle::Resumed);
        assert_eq!(views(&mut t), vec!["view 2"]);
        bind_focused(&mut t, &fitted(80, 24, 3), false);
        assert_eq!(views(&mut t), vec!["view 1"], "another pane has the focus");
        bind_focused(&mut t, &fitted(80, 24, 3), true);
        assert_eq!(views(&mut t), vec!["view 2"]);
        // Nothing changed: nothing said, whatever the grid does (no ping-pong).
        bind_frame(&mut t, &fitted(120, 30, 3));
        assert!(views(&mut t).is_empty());
        // A press is use: "focused" again, at most once a second.
        t.input(&mouse_event(PointerPhase::Down, 50.0, 50.0, 1));
        t.input(&mouse_event(PointerPhase::Up, 50.0, 50.0, 1));
        assert_eq!(views(&mut t), vec!["view 2"]);
        // Another terminal opened in this canvas: it hears how it is shown.
        bind_frame(&mut t, &fitted(80, 24, 4));
        assert_eq!(views(&mut t), vec!["view 2"]);
        t.lifecycle(Lifecycle::Interrupted);
        assert_eq!(views(&mut t), vec!["view 1"]);
        // A wheel over the window behind (Linux, Windows scroll it without
        // focusing it) is not the window in front: were it said, the screen
        // would keep the size while it stays behind and the phone could
        // never take it.
        let wheel = |at_ms: f64| InputEvent::Wheel { dx: 0.0, dy: 40.0, x: 50.0, y: 50.0, shift_key: false, ctrl_key: false, alt_key: false, meta_key: false, at_ms };
        t.input(&wheel(5000.0));
        t.input(&wheel(9000.0));
        assert!(views(&mut t).is_empty(), "a wheel behind says nothing");
        assert_eq!(t.view_now(), view::VISIBLE);
        t.lifecycle(Lifecycle::Resumed);
        assert_eq!(views(&mut t), vec!["view 2"]);
        // In front, a wheel is reading, not a focus (W7a: the screen focused last has the size):
        // scrolling the desktop's window to read never takes the size back from the phone.
        t.input(&wheel(20000.0));
        assert!(views(&mut t).is_empty(), "a wheel in front is not a focus");
        // A press is.
        let press = match mouse_event(PointerPhase::Down, 50.0, 50.0, 1) {
            InputEvent::Pointer { id, phase, x, y, dx, dy, kind, buttons, shift_key, ctrl_key, alt_key, meta_key, .. } => {
                InputEvent::Pointer { id, phase, x, y, dx, dy, kind, buttons, shift_key, ctrl_key, alt_key, meta_key, at_ms: 30000.0 }
            }
            other => other,
        };
        t.input(&press);
        assert_eq!(views(&mut t), vec!["view 2"], "a press in front is a focus");
    }

    /// An agent's TUI laid out for `cols` x `rows`, as it draws itself after
    /// SIGWINCH: a box across the whole width, text wrapped inside, a prompt.
    fn agent_screen(cols: u16, rows: u16) -> Vec<u8> {
        let cols = cols as usize;
        let inner = cols.saturating_sub(4).max(8);
        let text = "Deploy Prod (47699633918) succeeded for ft-api f3c41d18 + migration 0279, and the adapter is deployed and verified on Ethereum, Sonic and BNB with all three proposals queued. Reported both in HQ, sent the PR to an independent reviewer, and restarted the event watcher.";
        let mut lines = vec![String::new()];
        for word in text.split(' ') {
            let last = lines.last_mut().unwrap();
            if !last.is_empty() && last.chars().count() + 1 + word.chars().count() > inner {
                lines.push(String::new());
            }
            let last = lines.last_mut().unwrap();
            if !last.is_empty() {
                last.push(' ');
            }
            last.push_str(word);
        }
        let mut out = format!("\x1b[2J\x1b[H\x1b[36m╭{}╮\x1b[0m\r\n", "─".repeat(cols - 2));
        for l in &lines {
            let pad = inner - l.chars().count().min(inner);
            out.push_str(&format!("\x1b[36m│\x1b[0m \x1b[1m{l}\x1b[0m{} \x1b[36m│\x1b[0m\r\n", " ".repeat(pad)));
        }
        out.push_str(&format!("\x1b[36m╰{}╯\x1b[0m\r\n", "─".repeat(cols - 2)));
        for i in 0..(rows as usize).saturating_sub(lines.len() + 6) {
            out.push_str(&format!("\x1b[33m●\x1b[0m Agent(self) task {} running · {}s\r\n", i + 1, 30 + i * 7));
        }
        out.push_str(&format!("\x1b[2m{}\x1b[0m\r\n\x1b[1m>\x1b[0m this is cool ok. this is ", "─".repeat(cols)));
        out.into_bytes()
    }

    /// A canvas of `screen` (points and scale) at the default font.
    fn canvas(screen: (f32, f32, f32)) -> Terminal {
        let mut t = Terminal::default();
        t.set_scale(screen.2);
        t.size(screen.0, screen.1);
        t
    }

    /// Screenshots of COMPAT W7a (docs/viewer-size.md): the canvas's own
    /// renderer, in the state the canvas put it in (the fitted font included),
    /// drawn by regina-render's CPU compositor, which the parity test holds to
    /// the shader. A desktop window and a phone show one terminal, before the
    /// size policy and after. Ignored by default (it writes files):
    /// `REGINA_SHOTS_DIR=/dir cargo test --lib screenshots -- --ignored`.
    #[test]
    #[ignore = "writes screenshots to REGINA_SHOTS_DIR"]
    fn screenshots_before_and_after_the_size_policy() {
        use regina_terminal::{RecordingLink, Settings, StreamEvent, TerminalSession};
        const DESK: (f32, f32, f32) = (1280.0, 720.0, 1.0);
        const PHONE: (f32, f32, f32) = (390.0, 760.0, 2.0);
        let dir = std::path::PathBuf::from(std::env::var("REGINA_SHOTS_DIR").expect("REGINA_SHOTS_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let natural = |screen| {
            let l = canvas(screen).layout.unwrap();
            (l.cols, l.rows)
        };
        let (desk, phone) = (natural(DESK), natural(PHONE));
        // A session whose screen is `grid` (`fitted`: told by the core, W7a;
        // else its own, the old way) with the agent drawn for `drawn`.
        let frame = |grid: (u16, u16), fitted: bool, drawn: (u16, u16)| {
            let now = std::time::Instant::now();
            let mut s = TerminalSession::new(grid.0, grid.1, RecordingLink::new(true), Settings::default()).unwrap();
            if fitted {
                s.ingest(StreamEvent::Resized { cols: grid.0, rows: grid.1 }, now);
            }
            s.ingest(StreamEvent::Data(agent_screen(drawn.0, drawn.1)), now);
            s.frame()
        };
        let shoot = |name: &str, screen: (f32, f32, f32), f: Frame| {
            let mut t = canvas(screen);
            bind_frame(&mut t, &f);
            let l = t.layout.unwrap();
            let s = t.scale;
            let view = View {
                hover_link: 0,
                scrollbar: false,
                width: (screen.0 * s).round() as u32,
                height: (screen.1 * s).round() as u32,
                origin: ((l.origin.0 * s).round() as i32, (l.origin.1 * s).round() as i32),
                shift: 0,
                now_ms: 100.0,
                focused: true,
                indicator: 0.0,
                scale: s,
            };
            let frame = t.frame.clone();
            let img = t.renderer.as_mut().unwrap().draw(&frame, &view);
            let mut ppm = format!("P6\n{} {}\n255\n", img.width, img.height).into_bytes();
            for p in img.pixels.as_chunks::<4>().0 {
                ppm.extend_from_slice(&p[..3]);
            }
            std::fs::write(dir.join(format!("{name}.ppm")), ppm).unwrap();
            eprintln!("{name}: grid {}x{} on a {}x{} canvas, cell {:.2}x{:.2} pt", f.cols, f.rows, screen.0, screen.1, l.cell_w, l.cell_h);
        };
        // Before: the phone opened the terminal and the PTY took its size; the
        // agent redrew at the phone's width and the desktop showed that narrow
        // column with the rest of its window empty (the bug report).
        shoot("1-before-desktop-after-the-phone-opened-it", DESK, frame(desk, false, phone));
        shoot("2-before-phone", PHONE, frame(phone, false, phone));
        // After: the desktop in use keeps its size; a phone that only shows it
        // (not in front) draws the desktop's whole grid, scaled down.
        shoot("3-after-desktop-in-use", DESK, frame(desk, true, desk));
        shoot("4-after-phone-not-in-use-draws-the-desktop-grid", PHONE, frame(desk, true, desk));
        // The phone picked up (its app in front): the PTY fits the phone like a
        // local terminal; the desktop draws the phone's grid at its own font
        // size, not reflowed. The phone put away: picture 3 again.
        shoot("5-after-phone-in-front", PHONE, frame(phone, true, phone));
        shoot("6-after-desktop-while-the-phone-is-in-front", DESK, frame(phone, true, phone));
    }

    #[test]
    fn reconciled_frame_matching_prediction_skips_gpu_rerender_and_diff_repaints() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let l = t.layout.unwrap();
        let mut predicted = Frame::blank(l.cols, l.rows, Rgb::new(220, 220, 220), Rgb::new(10, 10, 10));
        predicted.generation = 1;
        predicted.modes |= regina_frame::frame::modes::PREDICTING;
        predicted.cells[0].text = "h".into();
        predicted.cells[0].attrs.set(regina_frame::Attrs::PREDICTED, true);
        predicted.cells[1].text = "i".into();
        predicted.cells[1].attrs.set(regina_frame::Attrs::PREDICTED, true);
        bind_frame(&mut t, &predicted);
        assert!(t.fresh, "initial predicted frame paints");
        t.fresh = false;

        // Remote echo confirms the exact same text: generation bumps, PREDICTING/PREDICTED clear.
        let mut confirmed = predicted.clone();
        confirmed.generation = 2;
        confirmed.modes &= !regina_frame::frame::modes::PREDICTING;
        confirmed.cells[0].attrs.set(regina_frame::Attrs::PREDICTED, false);
        confirmed.cells[1].attrs.set(regina_frame::Attrs::PREDICTED, false);
        bind_frame(&mut t, &confirmed);
        assert!(!t.fresh, "visually identical reconciliation must skip GPU re-render");

        // A genuine diff (different character) must trigger a repaint immediately.
        let mut diff = confirmed.clone();
        diff.generation = 3;
        diff.cells[1].text = "o".into();
        bind_frame(&mut t, &diff);
        assert!(t.fresh, "genuine visual diff must repaint");
    }

    #[test]
    fn main_screen_wheel_with_mouse_mode_scrolls_locally_and_never_sends_wheel_or_view() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let l = t.layout.unwrap();
        let mut f = Frame::blank(l.cols, l.rows, Rgb::new(220, 220, 220), Rgb::new(10, 10, 10));
        // Main screen with mouse reporting enabled (e.g. an inline agent prompt):
        f.modes = regina_frame::frame::modes::MOUSE;
        bind_frame(&mut t, &f);
        let _ = t.messages();
        t.input(&InputEvent::Wheel {
            dx: 0.0,
            dy: -l.cell_h * 2.0,
            x: 100.0,
            y: 100.0,
            shift_key: false,
            ctrl_key: false,
            alt_key: false,
            meta_key: false,
            at_ms: 100.0,
        });
        assert_eq!(t.messages(), vec!["scroll -2".to_string()], "main-screen wheel must scroll locally and never send wheel or view");
    }

    #[test]
    fn identical_frame_update_skips_decode_and_repaint() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let l = t.layout.unwrap();
        let mut f = Frame::blank(l.cols, l.rows, Rgb::new(220, 220, 220), Rgb::new(10, 10, 10));
        f.generation = 7;
        f.cells[0].text = "a".into();
        bind_frame(&mut t, &f);
        assert!(t.fresh, "first frame must mark fresh");
        assert_eq!(t.frame.generation, 7);

        // Re-binding the exact same encoded frame string must skip Frame::decode and not mark fresh.
        t.fresh = false;
        t.frame.generation = 999;
        bind_frame(&mut t, &f);
        assert_eq!(t.frame.generation, 999, "identical frame string must skip Frame::decode");
        assert!(!t.fresh, "identical frame string must not trigger repaint");
        // Idle blinking cursor cadence stays low (2 fps, not 5+ fps).
        t.active_at = -10_000.0;
        t.now_ms = 10_000.0;
        assert_eq!(t.max_fps(), 2);
    }

    #[test]
    fn unfocused_or_hidden_window_stops_cursor_blink() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let l = t.layout.unwrap();
        let mut f = Frame::blank(l.cols, l.rows, Rgb::new(220, 220, 220), Rgb::new(10, 10, 10));
        f.cursor = Some(regina_frame::FrameCursor {
            col: 0,
            row: 0,
            shape: regina_frame::CursorShape::Block,
            color: Rgb::new(220, 220, 220),
            text_color: Rgb::new(10, 10, 10),
            blinking: true,
            wide: false,
        });
        bind_frame(&mut t, &f);
        assert!(t.blinking(), "focused visible window with blinking cursor blinks");

        t.lifecycle(Lifecycle::Interrupted);
        assert!(!t.blinking(), "unfocused window must not request cursor blink frames");

        t.lifecycle(Lifecycle::Resumed);
        assert!(t.blinking(), "resumed window resumes cursor blink");

        t.lifecycle(Lifecycle::Hidden);
        assert!(!t.blinking(), "hidden window must not request cursor blink frames");

        t.lifecycle(Lifecycle::Visible);
        assert!(t.blinking(), "visible window resumes cursor blink");
    }
}
