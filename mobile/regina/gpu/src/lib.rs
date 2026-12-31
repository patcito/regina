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
use std::time::Duration;

use exact_gpu_surface::device::{
    AddressMode, BufferDesc, BufferUsage, ByteRange, Filter, Kind, Rect, SampleCount, Sampler,
    SamplerDesc, Size, TextureDesc, TextureUsage, TextureView,
};
use exact_gpu_surface::{
    Arg, Args, BindGroup, Binding, BindingKind, BindingLayout, BindingResource, Blend, Buffer,
    Command, Cx, Edit, Format, Gpu as SurfaceGpu, Handle, Input, Key, Modifiers, Next,
    Phase as SurfacePhase, Pipeline, PointerKind, Refusal, Rows, Stages, Surface,
    Texture, Topology, VertexBuffer, VertexFormat, View as SurfaceView, Waker, wgsl,
};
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

/// Terminal quad pipeline + optional background image pipeline, compiled ahead of time by Exact 3.
const TERMINAL_BINDINGS: &[BindingLayout] = &[
    BindingLayout {
        binding: 0,
        visibility: Stages::VertexFragment,
        kind: BindingKind::Uniform,
    },
    BindingLayout {
        binding: 1,
        visibility: Stages::Fragment,
        kind: BindingKind::Texture,
    },
];

const BACKGROUND_BINDINGS: &[BindingLayout] = &[
    BindingLayout {
        binding: 0,
        visibility: Stages::VertexFragment,
        kind: BindingKind::Uniform,
    },
    BindingLayout {
        binding: 1,
        visibility: Stages::Fragment,
        kind: BindingKind::Texture,
    },
    BindingLayout {
        binding: 2,
        visibility: Stages::Fragment,
        kind: BindingKind::Sampler,
    },
];

const TERMINAL_PIPELINES: [Pipeline; 2] = [
    Pipeline {
        wgsl: wgsl!("terminal.wgsl"),
        vertex: "vs",
        fragment: "fs",
        instance: &[
            VertexFormat::Float32x4,
            VertexFormat::Float32x4,
            VertexFormat::Float32x4,
            VertexFormat::Uint32,
            VertexFormat::Float32,
        ],
        bindings: TERMINAL_BINDINGS,
        topology: Topology::TriangleStrip,
        blend: Blend::Over,
    },
    Pipeline {
        wgsl: wgsl!("background.wgsl"),
        vertex: "vs",
        fragment: "fs",
        instance: &[],
        bindings: BACKGROUND_BINDINGS,
        topology: Topology::TriangleStrip,
        blend: Blend::Over,
    },
];

/// The terminal surface's declared arguments (Exact 3 `Surface::ARGS`).
const TERMINAL_ARGS: &[Arg] = &[
    Arg::string("frame"),
    Arg::number("font"),
    Arg::number("padding"),
    Arg::boolean("focused"),
    Arg::boolean("scrollbar"),
    Arg::number("padding_y"),
    Arg::number("cell_width"),
    Arg::number("scroll_speed"),
    Arg::boolean("ligatures"),
    Arg::string("family"),
    Arg::string("bg"),
    Arg::number("bg_opacity"),
    Arg::string("bg_fit"),
    Arg::number("view_font"),
];

struct GpuState {
    uniform: Handle<Buffer>,
    atlas: Option<(Handle<Texture>, Handle<TextureView>, Handle<BindGroup>, (u32, u32))>,
    atlas_generation: Option<u64>,
    vertices: VertexBuffer,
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
    /// Offset subtracted from `view.time` when waking from `Next::Rest` / `Next::At` on pointer down
    /// so stale draw timestamps never inflate tap durations into false long-presses.
    clock_shift_ms: f64,
    resting: bool,
    resync_on_draw: bool,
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
    gpu: Option<GpuState>,
    waker: Option<Waker>,
    published: Option<String>,
    /// Mouse buttons currently held on the canvas (bit 0 = primary, bit 1 = middle, bit 2 = secondary).
    mouse_buttons: u32,
    /// Uncommitted IME composition draft and its marked UTF-16 range.
    ime_draft: String,
    ime_marked: [u32; 2],
    /// COMPAT W7a: the host shows the canvas (Exact 3 `Input::Visibility`:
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
            clock_shift_ms: 0.0,
            resting: true,
            resync_on_draw: false,
            scrolled_at: f64::NEG_INFINITY,
            hover: None,
            hovered_at: f64::NEG_INFINITY,
            fresh: false,
            active_at: f64::NEG_INFINITY,
            scrollbar: true,
            gpu: None,
            waker: None,
            published: None,
            mouse_buttons: 0,
            ime_draft: String::new(),
            ime_marked: [0, 0],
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

    fn pointer(&mut self, id: u32, phase: SurfacePhase, x: f32, y: f32, at: f64) {
        let phase = match phase {
            SurfacePhase::Down => {
                self.touches += 1;
                Phase::Down
            }
            SurfacePhase::Move => Phase::Move,
            SurfacePhase::Up => {
                self.touches = self.touches.saturating_sub(1);
                Phase::Up
            }
            SurfacePhase::Cancel => {
                self.touches = self.touches.saturating_sub(1);
                Phase::Cancel
            }
            SurfacePhase::Hover | SurfacePhase::Leave => return,
        };
        let frame = self.frame.clone();
        let link = |c: u16, r: u16| frame.link_at(c, r).map(|l| l.uri.clone());
        let blank = |c: u16, r: u16| frame.cell(c, r).is_none_or(|cell| cell.text.trim().is_empty());
        let Some(view) = self.gesture_view(&link, &blank) else { return };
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

    fn mouse(&mut self, phase: SurfacePhase, buttons: u32, held: u16, x: f32, y: f32, at: f64) {
        if phase == SurfacePhase::Leave {
            if self.hover.take().is_some() {
                self.hovered_at = at;
            }
            return;
        }
        // The scroll thumb: a press on its strip takes the pointer until the button is up.
        match phase {
            SurfacePhase::Down if buttons & 1 != 0 && self.on_scroll_strip(x) => {
                self.bar_drag = true;
                self.scroll_thumb_to(y);
                return;
            }
            SurfacePhase::Move if self.bar_drag && buttons & 1 != 0 => {
                self.scroll_thumb_to(y);
                return;
            }
            SurfacePhase::Up | SurfacePhase::Cancel if self.bar_drag => {
                self.bar_drag = false;
                return;
            }
            SurfacePhase::Move if self.bar_drag => {
                // The button went up where nothing saw it.
                self.bar_drag = false;
            }
            _ => {}
        }
        // A mouse moving with no button down is a hover: the link under it is underlined.
        if (buttons == 0 && phase == SurfacePhase::Move) || phase == SurfacePhase::Hover {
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
            SurfacePhase::Down => Phase::Down,
            SurfacePhase::Move => Phase::Move,
            SurfacePhase::Up => Phase::Up,
            SurfacePhase::Cancel => Phase::Cancel,
            SurfacePhase::Hover | SurfacePhase::Leave => return,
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
fn number(args: &Args, name: &str) -> Result<f32, Refusal> {
    let n = args.number(name)?;
    if n.is_finite() {
        Ok(n as f32)
    } else {
        Err(Refusal(format!("terminal.{name}: expected a finite number")))
    }
}

fn modifiers_bits(m: Modifiers) -> u16 {
    (m.shift as u16 * mods::SHIFT)
        | (m.control as u16 * mods::CTRL)
        | (m.alt as u16 * mods::ALT)
        | (m.meta as u16 * mods::SUPER)
}

fn button_mask(button: u8) -> u32 {
    match button {
        0 => 1,
        1 => 4,
        2 => 2,
        other if other < 31 => 1 << other,
        _ => 0,
    }
}

fn is_srgb_format(format: Format) -> bool {
    matches!(format, Format::Rgba8UnormSrgb | Format::Bgra8UnormSrgb)
}

impl Terminal {
    /// Applies a new set of Exact 3 `Args` (used by `Surface::args` and unit tests).
    pub fn apply_args(&mut self, args: &Args) -> Result<(), Refusal> {
        let view_font = number(args, "view_font")?;
        let view_font = if view_font > 0.0 { clamp_font(view_font) } else { 0.0 };
        let bg = args.string("bg")?.to_string();
        let bg_opacity = number(args, "bg_opacity")?.clamp(0.0, 1.0);
        let bg_fit = match args.string("bg_fit")? {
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
        self.scroll_speed = number(args, "scroll_speed")?.clamp(0.1, 5.0);
        let ligatures = args.boolean("ligatures")?;
        let family = args.string("family")?.to_string();
        let padding_y = number(args, "padding_y")?.clamp(0.0, 64.0);
        let cell_width = number(args, "cell_width")?.clamp(0.8, 2.0);
        let scrollbar = args.boolean("scrollbar")?;
        let scrollbar_changed = scrollbar != self.scrollbar;
        self.scrollbar = scrollbar;
        let font = clamp_font(number(args, "font")?);
        let padding = number(args, "padding")?.clamp(0.0, 64.0);
        let focused = args.boolean("focused")?;
        let text = args.string("frame")?;
        // Validate everything before changing what is drawn.
        // Identical encoded frame strings need neither a full Frame::decode nor a GPU repaint.
        let t0 = std::time::Instant::now();
        let decoded = if text.is_empty() || text == self.last_frame {
            None
        } else {
            let f = Frame::decode(text).map_err(|e| Refusal(format!("terminal.frame: {e}")))?;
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
            let scrolled = f.scroll.offset != self.frame.scroll.offset
                && f.scroll.total == self.frame.scroll.total
                && f.scroll.len == self.frame.scroll.len
                && (f.cols, f.rows) == (self.frame.cols, self.frame.rows);
            let grid = (f.cols, f.rows);
            misfit = grid != (self.frame.cols, self.frame.rows)
                && self.gesture.zoom().is_none()
                && self.layout.is_some_and(|l| (l.cols, l.rows) != grid);
            if !self.fresh && !f.visually_eq(&self.frame) {
                self.fresh = true;
            }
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
            if f.mode(regina_frame::frame::modes::FITTED) {
                misfit = false;
                refit = regrid || fitted_changed;
            } else {
                refit = fitted_changed;
            }
            self.frame = f;
            if let Some(l) = &self.local {
                let caught_up = !l.placing && self.frame.sel_ack >= l.seq;
                let lost = !l.placing && self.now_ms - l.done_at > LOCAL_SELECTION_MS;
                if caught_up || lost || new_session || regrid {
                    self.local = None;
                }
            }
            let top_now = self.frame.scroll.offset as i64 + self.frame.row_base;
            let shown = self.pending_top.is_some_and(|(top, seq)| seq != u32::MAX && (self.frame.sel_ack >= seq || top == top_now));
            if self.drag.is_none() || shown || new_session || regrid {
                self.pending_top = None;
            }
            if new_session {
                self.out.retain(|t| msgs::split_origin(t).1.is_none());
            }
            self.repaint();
            if new_session {
                announce = true;
            }
            if scrolled {
                self.scrolled_at = self.now_ms;
            }
        }
        if misfit {
            self.told = None;
        }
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

    /// Handles IME composition, committed text, and deletions from Exact 3 `Input::Edit`.
    fn handle_edit(&mut self, edit: &Edit) {
        self.fresh = true;
        match edit {
            Edit::Compose { text, marked } => {
                self.ime_draft.clone_from(text);
                self.ime_marked = *marked;
            }
            Edit::Commit(text) => {
                self.ime_draft.clear();
                self.ime_marked = [0, 0];
                for ch in text.chars() {
                    if ch == '\n' || ch == '\r' {
                        self.post(Msg::Key {
                            code: "Enter".into(),
                            key: "Enter".into(),
                            mods: 0,
                            action: KeyAction::Down,
                        });
                        self.post(Msg::Key {
                            code: "Enter".into(),
                            key: "Enter".into(),
                            mods: 0,
                            action: KeyAction::Up,
                        });
                    } else {
                        let s = ch.to_string();
                        self.post(Msg::Key {
                            code: String::new(),
                            key: s,
                            mods: 0,
                            action: KeyAction::Down,
                        });
                    }
                }
            }
            Edit::Delete { before, .. } => {
                self.ime_draft.clear();
                self.ime_marked = [0, 0];
                for _ in 0..(*before).min(64) {
                    self.post(Msg::Key {
                        code: "Backspace".into(),
                        key: "Backspace".into(),
                        mods: 0,
                        action: KeyAction::Down,
                    });
                    self.post(Msg::Key {
                        code: "Backspace".into(),
                        key: "Backspace".into(),
                        mods: 0,
                        action: KeyAction::Up,
                    });
                }
            }
        }
    }

    /// Handles an Exact 3 `Input::Key`, combining `key.modifiers` and `key.text()`.
    fn handle_key(&mut self, key: Key<'_>) {
        // Sync modifier state from Exact 3's authoritative `key.modifiers`, then also
        // apply physical modifier key transitions so tests that only set `code` still work.
        let m = modifiers_bits(key.modifiers);
        if m != 0 {
            self.held |= m;
        }
        // When the host reports a layout-translated character via `key.text()`, forward it
        // cleanly without Alt/Ctrl/Meta bits (matching AltGr / macOS Option composition).
        if let Some(text) = key.text() {
            let bit = match key.code {
                "ShiftLeft" | "ShiftRight" => mods::SHIFT,
                "ControlLeft" | "ControlRight" => mods::CTRL,
                "AltLeft" | "AltRight" => mods::ALT,
                "MetaLeft" | "MetaRight" => mods::SUPER,
                _ => 0,
            };
            self.fresh = true;
            let action = if key.repeat { KeyAction::Repeat } else { KeyAction::Down };
            let shift = if key.modifiers.shift { mods::SHIFT } else { self.held & mods::SHIFT };
            let _ = bit;
            self.post(Msg::Key {
                code: key.code.into(),
                key: text.into(),
                mods: shift,
                action,
            });
            return;
        }
        self.key(key.code, key.key, key.down, key.repeat);
    }

    /// Handles an Exact 3 `Input` event (used by `Surface::input` and tests).
    pub fn handle_input(&mut self, input: Input<'_>) {
        match input {
            Input::Pointer(p) => {
                let at_ms = self.now_ms;
                match p.kind {
                    PointerKind::Mouse | PointerKind::Pen => {
                        let mask = button_mask(p.button);
                        match p.phase {
                            SurfacePhase::Down => {
                                self.mouse_buttons |= mask;
                                self.engage(at_ms, true);
                            }
                            SurfacePhase::Up | SurfacePhase::Cancel => {
                                self.mouse_buttons &= !mask;
                            }
                            SurfacePhase::Hover | SurfacePhase::Leave => {
                                self.mouse_buttons = 0;
                            }
                            SurfacePhase::Move => {}
                        }
                        let held = modifiers_bits(p.modifiers);
                        self.mouse(p.phase, self.mouse_buttons, held, p.at[0], p.at[1], at_ms);
                    }
                    PointerKind::Touch | PointerKind::Unknown => {
                        self.pointer(u32::from(p.contact), p.phase, p.at[0], p.at[1], at_ms);
                    }
                }
            }
            Input::Wheel(w) => {
                let dx = w.delta[0];
                let dy = w.delta[1];
                let ctrl_key = w.modifiers.control;
                if let (Some(c), true) = (self.cam, dx != 0.0 && !ctrl_key) {
                    let to = (c.x.clamp(self.cam_at.0 + dx * self.scroll_speed), self.cam_at.1);
                    self.cam_at = to;
                    self.cam_goal = to;
                    self.cam_pinned = Some(self.focus());
                    self.place_camera();
                    self.fresh = true;
                }
                if ctrl_key {
                    self.post(Msg::Font(clamp_font(self.font * (1.0 - dy / 200.0))));
                } else if let Some(layout) = self.layout {
                    let rows = self.gesture.wheel(dy * self.scroll_speed, layout.cell_h);
                    if rows != 0 {
                        if self.frame.mode(regina_frame::frame::modes::MOUSE) && self.frame.mode(regina_frame::frame::modes::ALT_SCREEN) {
                            let (col, row) = layout.cell_at(w.at[0], w.at[1], 0.0);
                            self.post(Msg::Wheel { col, row, up: rows < 0, count: rows.unsigned_abs() as u16 });
                        } else {
                            self.post(Msg::Scroll(rows));
                        }
                    }
                }
            }
            Input::Pinch(pinch) => {
                if pinch.scale.is_finite() && pinch.scale > 0.0 && (pinch.scale - 1.0).abs() > 1e-4 {
                    if self.cam.is_some() {
                        let base = if self.view_font > 0.0 { self.view_font } else { self.readable_font() };
                        self.post(Msg::ViewFont(clamp_font(base * pinch.scale)));
                    } else {
                        self.post(Msg::Font(clamp_font(self.font * pinch.scale)));
                    }
                }
            }
            Input::Key(key) => self.handle_key(key),
            Input::Edit(edit) => self.handle_edit(edit),
            Input::Focus(on) => {
                let was = self.window_focus;
                self.window_focus = on;
                if !on {
                    self.held = 0;
                    self.mouse_buttons = 0;
                    self.ime_draft.clear();
                    self.ime_marked = [0, 0];
                    for m in self.gesture.reset() {
                        self.post(m);
                    }
                    self.drag = None;
                } else if !was && self.blinking() {
                    self.repaint();
                }
                self.post_view(false);
            }
            Input::Visibility(shown) => {
                let was = self.shown;
                self.shown = shown;
                if !shown {
                    self.held = 0;
                    self.mouse_buttons = 0;
                    self.drag = None;
                } else if !was && self.blinking() {
                    self.repaint();
                }
                self.post_view(false);
            }
            Input::Message(text) => {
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

    /// Tells Exact 3's host where the IME text cursor sits in canvas points.
    fn update_text_cursor(&self) {
        let (Some(waker), Some(layout), Some(cursor)) = (&self.waker, self.layout, self.frame.cursor) else {
            return;
        };
        let x = (layout.origin.0 + f32::from(cursor.col) * layout.cell_w).clamp(0.0, self.size.0.max(1.0));
        let y = (layout.origin.1 + f32::from(cursor.row) * layout.cell_h).clamp(0.0, self.size.1.max(1.0));
        waker.set_text_cursor([x, y], layout.cell_h.max(1.0));
    }

    /// Builds screen-reader rows for TalkBack / VoiceOver when `view.read` is true.
    fn describe_rows(&self) -> Option<Rows> {
        let layout = self.layout?;
        let frame = self.drawn();
        let cols = frame.cols as usize;
        let rows = frame.rows as usize;
        if cols == 0 || rows == 0 {
            return None;
        }
        let mut text = String::new();
        let mut cursor_byte = None;
        let cursor = frame.cursor;
        for r in 0..rows {
            if r > 0 {
                text.push('\n');
            }
            let row_start = text.len();
            let mut last_non_space = row_start;
            for c in 0..cols {
                if cursor.is_some_and(|cur| cur.row as usize == r && cur.col as usize == c) {
                    cursor_byte = Some(text.len());
                }
                let cell = &frame.cells[r * cols + c];
                if cell.text.is_empty() {
                    text.push(' ');
                } else {
                    text.push_str(&cell.text);
                    if !cell.text.trim().is_empty() {
                        last_non_space = text.len();
                    }
                }
            }
            if cursor.is_some_and(|cur| cur.row as usize == r && cur.col as usize >= cols) {
                cursor_byte = Some(text.len());
            }
            // Keep trailing spaces only up to the cursor when the cursor is on this row.
            let keep = cursor_byte
                .filter(|&b| b >= row_start)
                .map_or(last_non_space, |b| last_non_space.max(b));
            text.truncate(keep);
        }
        Some(Rows {
            text,
            top: layout.origin.1,
            height: layout.cell_h,
            selected: cursor_byte.map(|at| at..at),
        })
    }

    fn flush_cx(&mut self, cx: &mut Cx) {
        if let Some(json) = self.published.take() {
            let _ = cx.publish(json);
        }
        while let Some(msg) = self.out.pop_front() {
            if cx.send(msg.clone()).is_err() {
                self.out.push_front(msg);
                break;
            }
        }
    }

    fn flush_waker(&mut self) {
        let Some(waker) = &self.waker else { return };
        while let Some(msg) = self.out.pop_front() {
            if waker.send(msg.clone()).is_err() {
                self.out.push_front(msg);
                break;
            }
        }
    }

    /// Whether the surface should run unpaced (`0`) vs idle cursor cadence (`2` fps).
    pub fn max_fps(&self) -> u32 {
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

    /// Resizes the logical canvas size in points (helper for unit tests).
    pub fn size(&mut self, width: f32, height: f32) -> bool {
        if (width, height) == self.size {
            return false;
        }
        self.size = (width, height);
        self.relayout();
        true
    }

    /// Drains queued outbound messages (helper for unit tests without a `Stage`).
    pub fn messages(&mut self) -> Vec<String> {
        self.out.drain(..).collect()
    }

    /// Takes the latest published JSON record (helper for unit tests).
    pub fn published(&mut self) -> Option<String> {
        self.published.take()
    }
}

impl Surface for Terminal {
    const ARGS: &'static [Arg] = TERMINAL_ARGS;
    const PIPELINES: &'static [Pipeline] = &TERMINAL_PIPELINES;

    fn new(cx: &mut Cx) -> Result<Self, Refusal> {
        perf::mark("gpu.surface", String::new);
        let mut t = Self::default();
        t.waker = Some(cx.waker());
        Ok(t)
    }

    fn device(&mut self, gpu: &mut SurfaceGpu<'_>) -> Result<(), Refusal> {
        self.gpu = Some(GpuState::new(gpu)?);
        self.background = Some(Background::new(gpu));
        Ok(())
    }

    fn args(&mut self, args: &Args, cx: &mut Cx) -> Result<(), Refusal> {
        self.apply_args(args)?;
        self.flush_cx(cx);
        Ok(())
    }

    fn input(&mut self, input: Input<'_>, cx: &mut Cx) {
        if matches!(input, Input::Pointer(p) if p.phase == SurfacePhase::Down) && self.resting {
            self.resync_on_draw = true;
            self.resting = false;
        }
        self.handle_input(input);
        self.flush_cx(cx);
    }

    fn draw(&mut self, view: &SurfaceView, gpu: &mut SurfaceGpu<'_>) -> Result<Next, Refusal> {
        let raw_ms = view.time.as_secs_f64() * 1000.0;
        if std::mem::take(&mut self.resync_on_draw) {
            self.clock_shift_ms = raw_ms - self.now_ms;
        }
        let now_ms = raw_ms - self.clock_shift_ms;
        self.now_ms = now_ms;
        if std::mem::take(&mut self.fresh) {
            self.active_at = now_ms;
        }
        let scale = view.scale.max(0.1);
        let width_pt = view.size[0] as f32 / scale;
        let height_pt = view.size[1] as f32 / scale;
        if (scale - self.scale).abs() > 1e-4 || (width_pt - self.size.0).abs() > 1e-3 || (height_pt - self.size.1).abs() > 1e-3 {
            self.scale = scale;
            self.size = (width_pt, height_pt);
            self.relayout();
        }
        if self.gesture.animating() {
            let frame_now = self.frame.clone();
            let link = |c: u16, r: u16| frame_now.link_at(c, r).map(|l| l.uri.clone());
            let blank = |c: u16, r: u16| frame_now.cell(c, r).is_none_or(|cell| cell.text.trim().is_empty());
            if let Some(gview) = self.gesture_view(&link, &blank) {
                for m in self.gesture.tick(&gview, now_ms) {
                    self.post(m);
                }
            }
        }
        self.take_camera((self.size.0 / 2.0, self.size.1 / 2.0));
        self.tap_focus_due(now_ms);
        let easing = self.ease_camera(now_ms);
        self.edge_scroll(now_ms);
        if self.local.as_ref().is_some_and(|l| !l.placing && now_ms - l.done_at > LOCAL_SELECTION_MS) {
            self.local = None;
            self.repaint();
        }
        self.update_text_cursor();
        if view.read {
            if let Some(rows) = self.describe_rows() {
                gpu.describe(rows);
            }
        }
        self.flush_waker();

        let (Some(renderer), Some(layout)) = (self.renderer.as_mut(), self.layout) else {
            return Ok(Next::Rest);
        };
        renderer.glyphs.set_max_atlas(4096);
        let (w, h) = (view.size[0].max(1), view.size[1].max(1));
        let origin = ((layout.origin.0 * self.scale).round() as i32, (layout.origin.1 * self.scale).round() as i32);
        let since_scroll = now_ms - self.scrolled_at;
        let indicator = if since_scroll < INDICATOR_MS { 1.0 } else { (1.0 - (since_scroll - INDICATOR_MS) / 400.0).max(0.0) as f32 };
        let hover_link = self.hover.and_then(|(c, r)| self.frame.cell(c, r)).map_or(0, |cell| cell.link);
        let rview = View {
            hover_link,
            scrollbar: self.scrollbar,
            width: w,
            height: h,
            origin,
            shift: (self.gesture.shift() * self.scale).round() as i32,
            now_ms,
            focused: self.focused,
            indicator,
            scale: self.scale,
        };
        let t_build = std::time::Instant::now();
        let quads = renderer.build(self.drawn.as_ref().unwrap_or(&self.frame), &rview);
        let build_ms = t_build.elapsed().as_secs_f64() * 1000.0;
        let total_quads = quads.len() as u32;

        let t_gpu = std::time::Instant::now();
        let format = gpu.format();
        let srgb = if is_srgb_format(format) { 1.0f32 } else { 0.0 };

        // Background image setup (pipeline 1).
        let bg_bind = if self.bg_path.is_empty() || self.bg_opacity <= 0.0 {
            if let Some(b) = self.background.as_mut() {
                b.unload(gpu);
            }
            None
        } else {
            let bgr = self.background.get_or_insert_with(|| Background::new(gpu));
            bgr.load(gpu, format, &self.bg_path)?;
            if bgr.place(gpu, (w as f32, h as f32), self.bg_opacity, self.bg_fit)? {
                bgr.bind_group()
            } else {
                None
            }
        };
        let has_picture = bg_bind.is_some();
        let cell_range = cell_instances(total_quads, has_picture);
        let draw_quads = &quads[cell_range.start as usize..cell_range.end as usize];
        let bytes = instances(draw_quads);
        let draw_count = draw_quads.len() as u32;

        // Terminal atlas + uniforms + vertex buffer (pipeline 0).
        let mut state = match self.gpu.take() {
            Some(s) => s,
            None => GpuState::new(gpu)?,
        };
        let atlas = &mut renderer.glyphs.atlas;
        let (aw, ah) = (atlas.width.max(1), atlas.height.max(1));
        let mut recreated = false;
        let needs_atlas = state.atlas.as_ref().is_none_or(|(_, _, _, sz)| *sz != (aw, ah));
        if needs_atlas {
            state.recreate_atlas(gpu, (aw, ah))?;
            atlas.dirty = Some((0, ah));
            recreated = true;
        }
        if state.atlas_generation != Some(atlas.generation) {
            atlas.dirty = Some((0, ah));
            state.atlas_generation = Some(atlas.generation);
        }
        let uploaded = atlas.dirty;
        if let (Some((tex, _, _, _)), Some((y0, y1))) = (state.atlas, atlas.dirty.take()) {
            let y1 = y1.min(ah);
            if y1 > y0 {
                let start = (y0 * aw * 4) as usize;
                let end = (y1 * aw * 4) as usize;
                if end <= atlas.pixels.len() {
                    write_texture(gpu, tex, Rect { x: 0, y: y0, width: aw, height: y1 - y0 }, &atlas.pixels[start..end], aw * 4)?;
                }
            }
        }
        if bytes.len() as u64 > state.vertices.size {
            let old = state.vertices.handle;
            gpu.frame().commands.push(Command::Destroy(Kind::Buffer, Handle::new(old.index, old.generation)));
            let capacity = (bytes.len() as u64).next_power_of_two().max(INSTANCE_SIZE * 1024);
            state.vertices = gpu.vertex_buffer(capacity)?;
        }
        if !bytes.is_empty() {
            gpu.write(state.vertices, 0, &bytes)?;
        }
        let uniform: Vec<u8> = [w as f32, h as f32, aw as f32, ah as f32, srgb, 0.0, 0.0, 0.0]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        gpu.write(state.uniform, 0, &uniform)?;

        let term_bind = state.atlas.map(|(_, _, bind, _)| bind);
        let term_vertices = state.vertices;
        let bg = self.frame.bg;
        let lin = |c: u8| -> f32 {
            let c = f32::from(c) / 255.0;
            if srgb > 0.5 {
                if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
            } else {
                c
            }
        };
        let clear = [lin(bg.r), lin(bg.g), lin(bg.b), 1.0];
        gpu.pass(clear, |pass| {
            if let Some(bg_group) = bg_bind {
                pass.pipeline(1);
                pass.bind(bg_group);
                pass.draw(4, 1);
            }
            if draw_count > 0 {
                if let Some(group) = term_bind {
                    pass.pipeline(0);
                    pass.bind(group);
                    pass.vertices(term_vertices);
                    pass.draw(4, draw_count);
                }
            }
        })?;
        self.gpu = Some(state);

        if perf::on() {
            let shown = self.frame.cells.iter().filter(|c| !c.text.trim().is_empty()).count();
            let gpu_ms = t_gpu.elapsed().as_secs_f64() * 1000.0;
            perf::mark("gpu.render", || {
                format!(
                    "{}x{} shown={shown} quads={total_quads} build={build_ms:.2}ms gpu={gpu_ms:.2}ms recreated={recreated} atlas={aw}x{ah} upload={uploaded:?}",
                    self.frame.cols, self.frame.rows
                )
            });
        }

        let active_anim = self.gesture.animating()
            || self.gesture.zoom().is_some()
            || self.gesture.view_zoom().is_some()
            || easing
            || self.touches > 0
            || self.tap_focus.is_some()
            || (now_ms - self.active_at) < ACTIVE_MS
            || since_scroll < INDICATOR_MS + 400.0
            || self.at_edge().is_some()
            || self.camera_edge().is_some()
            || !self.out.is_empty();
        if active_anim {
            self.resting = false;
            Ok(Next::Frame)
        } else if self.blinking() {
            self.resting = true;
            Ok(Next::At(view.time + Duration::from_millis(500)))
        } else {
            self.resting = true;
            Ok(Next::Rest)
        }
    }
}

/// The quads drawn over the picture: all of them, or, with a picture, all but the first.
fn cell_instances(count: u32, picture: bool) -> std::ops::Range<u32> {
    (if picture { 1.min(count) } else { 0 })..count
}

fn write_texture(gpu: &mut SurfaceGpu<'_>, texture: Handle<Texture>, region: Rect, pixels: &[u8], pitch: u32) -> Result<(), Refusal> {
    let frame = gpu.frame();
    let offset: u32 = frame
        .bytes
        .len()
        .try_into()
        .map_err(|_| Refusal("Write less than 4 GiB in one frame.".into()))?;
    let length: u32 = pixels
        .len()
        .try_into()
        .map_err(|_| Refusal("Write less than 4 GiB in one frame.".into()))?;
    frame.bytes.extend_from_slice(pixels);
    frame.commands.push(Command::WriteTexture(
        texture,
        region,
        ByteRange { offset, length },
        pitch,
        0,
    ));
    Ok(())
}

impl GpuState {
    fn new(gpu: &mut SurfaceGpu<'_>) -> Result<Self, Refusal> {
        let uniform = gpu.handle();
        gpu.frame().commands.push(Command::CreateBuffer(
            uniform,
            BufferDesc {
                size: 32,
                usage: BufferUsage::UNIFORM | BufferUsage::COPY_DST,
            },
        ));
        let vertices = gpu.vertex_buffer(INSTANCE_SIZE * 4096)?;
        Ok(Self {
            uniform,
            atlas: None,
            atlas_generation: None,
            vertices,
        })
    }

    fn recreate_atlas(&mut self, gpu: &mut SurfaceGpu<'_>, (w, h): (u32, u32)) -> Result<(), Refusal> {
        if let Some((tex, view, bind, _)) = self.atlas.take() {
            gpu.frame().commands.extend([
                Command::Destroy(Kind::BindGroup, Handle::new(bind.index, bind.generation)),
                Command::Destroy(Kind::TextureView, Handle::new(view.index, view.generation)),
                Command::Destroy(Kind::Texture, Handle::new(tex.index, tex.generation)),
            ]);
        }
        let layout = gpu.layout(0)?;
        let tex: Handle<Texture> = gpu.handle();
        let view: Handle<TextureView> = gpu.handle();
        let bind: Handle<BindGroup> = gpu.handle();
        gpu.frame().commands.extend([
            Command::CreateTexture(
                tex,
                TextureDesc {
                    size: Size { width: w, height: h },
                    format: Format::Rgba8Unorm,
                    usage: TextureUsage::TEXTURE_BINDING | TextureUsage::COPY_DST,
                    samples: SampleCount::One,
                    layers: 0,
                },
            ),
            Command::CreateTextureView(view, tex),
            Command::CreateBindGroup(
                bind,
                layout,
                vec![
                    Binding {
                        binding: 0,
                        resource: BindingResource::Buffer(self.uniform, 0, 32),
                    },
                    Binding {
                        binding: 1,
                        resource: BindingResource::Texture(view),
                    },
                ],
            ),
        ]);
        self.atlas = Some((tex, view, bind, (w, h)));
        Ok(())
    }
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

/// The background image's shader source (for WGSL validation tests).
pub const BACKGROUND_SHADER: &str = include_str!("background.wgsl");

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

/// The background image on the GPU: its sampler, uniform buffer, and the texture of the file last read.
struct Background {
    sampler: Handle<Sampler>,
    uniform: Handle<Buffer>,
    loaded: String,
    texture: Option<(Handle<Texture>, Handle<TextureView>, Handle<BindGroup>, f32, f32)>,
}

impl Background {
    fn new(gpu: &mut SurfaceGpu<'_>) -> Self {
        let sampler = gpu.handle();
        let uniform = gpu.handle();
        gpu.frame().commands.extend([
            Command::CreateSampler(
                sampler,
                SamplerDesc {
                    address: AddressMode::ClampToEdge,
                    mag: Filter::Linear,
                    min: Filter::Linear,
                    mipmap: Filter::Nearest,
                    compare: None,
                },
            ),
            Command::CreateBuffer(
                uniform,
                BufferDesc {
                    size: 48,
                    usage: BufferUsage::UNIFORM | BufferUsage::COPY_DST,
                },
            ),
        ]);
        Self {
            sampler,
            uniform,
            loaded: String::new(),
            texture: None,
        }
    }

    fn bind_group(&self) -> Option<Handle<BindGroup>> {
        self.texture.map(|(_, _, bind, _, _)| bind)
    }

    fn unload(&mut self, gpu: &mut SurfaceGpu<'_>) {
        self.loaded.clear();
        if let Some((tex, view, bind, _, _)) = self.texture.take() {
            gpu.frame().commands.extend([
                Command::Destroy(Kind::BindGroup, Handle::new(bind.index, bind.generation)),
                Command::Destroy(Kind::TextureView, Handle::new(view.index, view.generation)),
                Command::Destroy(Kind::Texture, Handle::new(tex.index, tex.generation)),
            ]);
        }
    }

    fn load(&mut self, gpu: &mut SurfaceGpu<'_>, format: Format, path: &str) -> Result<(), Refusal> {
        if self.loaded == path {
            return Ok(());
        }
        self.unload(gpu);
        self.loaded = path.to_string();
        let Some((w, h, pixels)) = read_rgba(path) else {
            return Ok(());
        };
        if w > 4096 || h > 4096 {
            return Ok(());
        }
        let tex_format = if is_srgb_format(format) { Format::Rgba8UnormSrgb } else { Format::Rgba8Unorm };
        let layout = gpu.layout(1)?;
        let tex: Handle<Texture> = gpu.handle();
        let view: Handle<TextureView> = gpu.handle();
        let bind: Handle<BindGroup> = gpu.handle();
        gpu.frame().commands.extend([
            Command::CreateTexture(
                tex,
                TextureDesc {
                    size: Size { width: w, height: h },
                    format: tex_format,
                    usage: TextureUsage::TEXTURE_BINDING | TextureUsage::COPY_DST,
                    samples: SampleCount::One,
                    layers: 0,
                },
            ),
            Command::CreateTextureView(view, tex),
            Command::CreateBindGroup(
                bind,
                layout,
                vec![
                    Binding {
                        binding: 0,
                        resource: BindingResource::Buffer(self.uniform, 0, 48),
                    },
                    Binding {
                        binding: 1,
                        resource: BindingResource::Texture(view),
                    },
                    Binding {
                        binding: 2,
                        resource: BindingResource::Sampler(self.sampler),
                    },
                ],
            ),
        ]);
        write_texture(gpu, tex, Rect { x: 0, y: 0, width: w, height: h }, &pixels, w * 4)?;
        self.texture = Some((tex, view, bind, w as f32, h as f32));
        Ok(())
    }

    fn place(&self, gpu: &mut SurfaceGpu<'_>, (w, h): (f32, f32), opacity: f32, fit: Fit) -> Result<bool, Refusal> {
        let Some((_, _, _, iw, ih)) = self.texture else {
            return Ok(false);
        };
        if w <= 0.0 || h <= 0.0 {
            return Ok(false);
        }
        let rect = placement(w, h, iw, ih, fit);
        let data: Vec<u8> = rect
            .iter()
            .chain(&[0.0, 0.0, 1.0, 1.0])
            .chain(&[opacity, 0.0, 0.0, 0.0])
            .flat_map(|f| f.to_le_bytes())
            .collect();
        gpu.write(self.uniform, 0, &data)?;
        Ok(true)
    }
}

/// Helper to construct a full `Args` map for `Terminal` with defaults.
pub fn default_args(frame: &str) -> Args {
    Args::default()
        .with_string("frame", frame)
        .with_number("font", f64::from(regina_frame::metrics::DEFAULT_FONT))
        .with_number("padding", 4.0)
        .with_boolean("focused", true)
        .with_boolean("scrollbar", true)
        .with_number("padding_y", 4.0)
        .with_number("cell_width", 1.0)
        .with_number("scroll_speed", 1.0)
        .with_boolean("ligatures", false)
        .with_string("family", "")
        .with_string("bg", "")
        .with_number("bg_opacity", 0.0)
        .with_string("bg_fit", "cover")
        .with_number("view_font", 0.0)
}

#[cfg(test)]
mod selection_tests;

#[cfg(test)]
mod viewport_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use exact_gpu_surface::{Pinch, Pointer, Stage, Surface, Wheel};

    fn press(t: &mut Terminal, code: &str, key: &str, down: bool) {
        t.handle_input(Input::Key(Key {
            code,
            key,
            down,
            repeat: false,
            modifiers: Modifiers {
                shift: t.held & mods::SHIFT != 0,
                control: t.held & mods::CTRL != 0,
                alt: t.held & mods::ALT != 0,
                meta: t.held & mods::SUPER != 0,
            },
        }));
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
        let inputs = |frame: &Frame| default_args(&frame.encode());
        let same = inputs(&Frame::blank(80, 24, fg, bg));
        let echoed = inputs(&Frame::blank(81, 24, fg, bg));
        t.apply_args(&same).unwrap();
        assert_eq!(t.max_fps(), 2, "the same screen again changes nothing");
        t.apply_args(&echoed).unwrap();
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
                t.handle_input(Input::Message("font 20"));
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
            let wheel = Input::Wheel(Wheel {
                at: [100.0, 100.0],
                delta: [0.0, cell_h / 8.0],
                precise: true,
                phase: None,
                modifiers: Modifiers::default(),
                momentum: false,
            });
            t.handle_input(wheel);
            for m in t.messages() {
                if let Some(n) = m.strip_prefix("scroll ") {
                    rows += n.parse::<i32>().unwrap();
                }
            }
        }
        assert_eq!(rows, 2, "sixteen eighth-row deltas are two rows");
    }

    fn mouse_event(phase: SurfacePhase, x: f32, y: f32, buttons: u32) -> Input<'static> {
        let button = if buttons & 2 != 0 { 2 } else if buttons & 4 != 0 { 1 } else { 0 };
        Input::Pointer(Pointer {
            kind: PointerKind::Mouse,
            phase,
            at: [x, y],
            contact: 0,
            button,
            modifiers: Modifiers::default(),
        })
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
        t.handle_input(mouse_event(SurfacePhase::Down, 395.0, l.origin.1, 1));
        // (A press is also use, W7a: "view 2" goes with it.)
        let sent: Vec<String> = t.messages().into_iter().filter(|m| !m.starts_with("view ")).collect();
        assert_eq!(sent, vec![format!("scroll {}", -800)], "to the top from row 800");
        // A drag to the bottom scrolls to the newest.
        t.handle_input(mouse_event(SurfacePhase::Move, 395.0, 299.0, 1));
        let want = (1000 - l.rows as i64) - 800;
        assert_eq!(t.messages(), vec![format!("scroll {want}")]);
        // Released: the next press elsewhere is the terminal's own (a selection starts, no scroll).
        t.handle_input(mouse_event(SurfacePhase::Up, 395.0, 299.0, 0));
        t.handle_input(mouse_event(SurfacePhase::Down, 50.0, 50.0, 1));
        assert!(t.messages().iter().all(|m| !m.starts_with("scroll")));
    }

    #[test]
    fn a_press_beside_the_strip_or_with_nothing_to_scroll_is_not_a_thumb_grab() {
        let mut t = scrolled_terminal();
        t.handle_input(mouse_event(SurfacePhase::Down, 200.0, 100.0, 1));
        assert!(t.messages().iter().all(|m| !m.starts_with("scroll")), "the middle of the pane");
        let mut t = scrolled_terminal();
        t.frame.scroll.total = t.frame.scroll.len;
        t.handle_input(mouse_event(SurfacePhase::Down, 395.0, 100.0, 1));
        assert!(t.messages().iter().all(|m| !m.starts_with("scroll")), "no scrollback: no thumb");
        let mut t = scrolled_terminal();
        t.scrollbar = false;
        t.handle_input(mouse_event(SurfacePhase::Down, 395.0, 100.0, 1));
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
        t.handle_input(Input::Wheel(Wheel {
            at: [100.0, 100.0],
            delta: [0.0, cell_h],
            precise: false,
            phase: None,
            modifiers: Modifiers::default(),
            momentum: false,
        }));
        // Scrolling is strictly local reading: it never sends a VIEW/focus update.
        assert_eq!(t.messages(), vec!["scroll 3".to_string()]);
    }

    /// A frame bound with `frame` as its only change from the defaults.
    fn bind_frame(t: &mut Terminal, frame: &Frame) {
        t.apply_args(&default_args(&frame.encode())).unwrap();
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
    fn the_declared_args_match_terminal_contract() {
        assert_eq!(Terminal::ARGS.len(), 14);
        assert!(Terminal::ARGS.iter().any(|a| a.name == "frame"));
        assert!(Terminal::ARGS.iter().any(|a| a.name == "focused"));
        assert!(Terminal::ARGS.iter().any(|a| a.name == "view_font"));
    }

    #[test]
    fn the_family_input_picks_the_font_and_an_unknown_family_keeps_the_bundled_one() {
        let mut t = Terminal::default();
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        let bundled = t.renderer.as_ref().unwrap().glyphs.metrics();
        let bind = |t: &mut Terminal, family: &str| {
            let args = Args::default()
                .with_string("frame", "")
                .with_number("font", 13.0)
                .with_number("padding", 4.0)
                .with_boolean("focused", true)
                .with_boolean("scrollbar", true)
                .with_number("padding_y", 4.0)
                .with_number("cell_width", 1.0)
                .with_number("scroll_speed", 1.0)
                .with_boolean("ligatures", false)
                .with_string("family", family)
                .with_string("bg", "")
                .with_number("bg_opacity", 0.0)
                .with_string("bg_fit", "cover")
                .with_number("view_font", 0.0);
            t.apply_args(&args).unwrap()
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
        t.set_scale(1.0);
        t.size(400.0, 300.0);
        assert!(!t.renderer.as_ref().unwrap().glyphs.ligatures(), "off unless the setting asks");
        let bind = |t: &mut Terminal, on: bool| {
            let args = Args::default()
                .with_string("frame", "")
                .with_number("font", 13.0)
                .with_number("padding", 4.0)
                .with_boolean("focused", true)
                .with_boolean("scrollbar", true)
                .with_number("padding_y", 4.0)
                .with_number("cell_width", 1.0)
                .with_number("scroll_speed", 1.0)
                .with_boolean("ligatures", on)
                .with_string("family", "")
                .with_string("bg", "")
                .with_number("bg_opacity", 0.0)
                .with_string("bg_fit", "cover")
                .with_number("view_font", 0.0);
            t.apply_args(&args).unwrap()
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
        let args = Args::default()
            .with_string("frame", "")
            .with_number("font", 13.0)
            .with_number("padding", 4.0)
            .with_boolean("focused", true)
            .with_boolean("scrollbar", true)
            .with_number("padding_y", 4.0)
            .with_number("cell_width", 1.0)
            .with_number("scroll_speed", 1.0)
            .with_boolean("ligatures", false)
            .with_string("family", "")
            .with_string("bg", good.to_str().unwrap())
            .with_number("bg_opacity", 0.4)
            .with_string("bg_fit", "contain")
            .with_number("view_font", 0.0);
        t.apply_args(&args).unwrap();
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
        let d = std::env::temp_dir().join(format!("regina-gpu-bg-unload-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let copy = d.join("a.rgba");
        let mut data = b"RGBA".to_vec();
        data.extend(2u32.to_le_bytes());
        data.extend(2u32.to_le_bytes());
        data.extend([255u8, 0, 0, 255].repeat(4));
        std::fs::write(&copy, &data).unwrap();
        let mut stage = Stage::<Terminal>::new().unwrap();
        let mk_args = |path: &str| {
            Args::default()
                .with_string("frame", "")
                .with_number("font", 13.0)
                .with_number("padding", 4.0)
                .with_boolean("focused", true)
                .with_boolean("scrollbar", false)
                .with_number("padding_y", 4.0)
                .with_number("cell_width", 1.0)
                .with_number("scroll_speed", 1.0)
                .with_boolean("ligatures", false)
                .with_string("family", "")
                .with_string("bg", path)
                .with_number("bg_opacity", 0.5)
                .with_string("bg_fit", "cover")
                .with_number("view_font", 0.0)
        };
        stage.args(&mk_args(copy.to_str().unwrap())).unwrap();
        stage.run(Duration::from_millis(100)).unwrap();
        assert!(stage.surface().background.as_ref().is_some_and(|b| b.texture.is_some()), "the picture is on the GPU");
        stage.args(&mk_args("")).unwrap();
        stage.run(Duration::from_millis(200)).unwrap();
        assert!(stage.surface().background.as_ref().is_none_or(|b| b.texture.is_none()), "and let go once removed");
        // Device loss recovery: device() recreates all handles cleanly.
        stage.lose();
        stage.run(Duration::from_millis(300)).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    fn bind_focused(t: &mut Terminal, frame: &Frame, focused: bool) {
        let args = Args::default()
            .with_string("frame", frame.encode())
            .with_number("font", 13.0)
            .with_number("padding", 4.0)
            .with_boolean("focused", focused)
            .with_boolean("scrollbar", true)
            .with_number("padding_y", 4.0)
            .with_number("cell_width", 1.0)
            .with_number("scroll_speed", 1.0)
            .with_boolean("ligatures", false)
            .with_string("family", "")
            .with_string("bg", "")
            .with_number("bg_opacity", 0.0)
            .with_string("bg_fit", "cover")
            .with_number("view_font", 0.0);
        t.apply_args(&args).unwrap();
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
        t.handle_input(Input::Visibility(false));
        assert_eq!(views(&mut t), vec!["view 0"], "the app went to the background");
        t.handle_input(Input::Visibility(true));
        assert_eq!(views(&mut t), vec!["view 2"], "back in front");
        t.handle_input(Input::Focus(false));
        assert_eq!(views(&mut t), vec!["view 1"], "the window lost the focus");
        t.handle_input(Input::Focus(true));
        assert_eq!(views(&mut t), vec!["view 2"]);
        bind_focused(&mut t, &fitted(80, 24, 3), false);
        assert_eq!(views(&mut t), vec!["view 1"], "another pane has the focus");
        bind_focused(&mut t, &fitted(80, 24, 3), true);
        assert_eq!(views(&mut t), vec!["view 2"]);
        // Nothing changed: nothing said, whatever the grid does (no ping-pong).
        bind_frame(&mut t, &fitted(120, 30, 3));
        assert!(views(&mut t).is_empty());
        // A press is use: "focused" again, at most once a second.
        t.handle_input(mouse_event(SurfacePhase::Down, 50.0, 50.0, 1));
        t.handle_input(mouse_event(SurfacePhase::Up, 50.0, 50.0, 1));
        assert_eq!(views(&mut t), vec!["view 2"]);
        // Another terminal opened in this canvas: it hears how it is shown.
        bind_frame(&mut t, &fitted(80, 24, 4));
        assert_eq!(views(&mut t), vec!["view 2"]);
        t.handle_input(Input::Focus(false));
        assert_eq!(views(&mut t), vec!["view 1"]);
        // A wheel over the window behind is reading, not a focus.
        let wheel = || {
            Input::Wheel(Wheel {
                at: [50.0, 50.0],
                delta: [0.0, 40.0],
                precise: false,
                phase: None,
                modifiers: Modifiers::default(),
                momentum: false,
            })
        };
        t.now_ms = 5000.0;
        t.handle_input(wheel());
        t.now_ms = 9000.0;
        t.handle_input(wheel());
        assert!(views(&mut t).is_empty(), "a wheel behind says nothing");
        assert_eq!(t.view_now(), view::VISIBLE);
        t.handle_input(Input::Focus(true));
        assert_eq!(views(&mut t), vec!["view 2"]);
        t.now_ms = 20000.0;
        t.handle_input(wheel());
        assert!(views(&mut t).is_empty(), "a wheel in front is not a focus");
        t.now_ms = 30000.0;
        t.handle_input(mouse_event(SurfacePhase::Down, 50.0, 50.0, 1));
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
        t.now_ms = 100.0;
        t.handle_input(Input::Wheel(Wheel {
            at: [100.0, 100.0],
            delta: [0.0, -l.cell_h * 2.0],
            precise: false,
            phase: None,
            modifiers: Modifiers::default(),
            momentum: false,
        }));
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

        t.handle_input(Input::Focus(false));
        assert!(!t.blinking(), "unfocused window must not request cursor blink frames");

        t.handle_input(Input::Focus(true));
        assert!(t.blinking(), "resumed window resumes cursor blink");

        t.handle_input(Input::Visibility(false));
        assert!(!t.blinking(), "hidden window must not request cursor blink frames");

        t.handle_input(Input::Visibility(true));
        assert!(t.blinking(), "visible window resumes cursor blink");
    }

    #[test]
    fn exact3_ime_edit_and_text_cursor_and_screen_reader_work() {
        let mut stage = Stage::<Terminal>::new().unwrap();
        let mut f = Frame::blank(40, 10, Rgb::new(220, 220, 220), Rgb::new(10, 10, 10));
        f.cells[0].text = "$".into();
        f.cells[2].text = "h".into();
        f.cells[3].text = "i".into();
        f.cursor = Some(regina_frame::FrameCursor {
            col: 4,
            row: 0,
            shape: regina_frame::CursorShape::Block,
            color: Rgb::new(220, 220, 220),
            text_color: Rgb::new(10, 10, 10),
            blinking: false,
            wide: false,
        });
        stage.args(&default_args(&f.encode())).unwrap();
        stage.read(true);
        stage.run(Duration::from_millis(16)).unwrap();
        let desc = stage.description().expect("screen reader description");
        assert!(desc.starts_with("$ hi"), "unexpected screen reader text: {desc:?}");

        // IME compose -> commit -> delete flow.
        stage.input(Input::Edit(&Edit::Compose { text: "にほん".into(), marked: [0, 3] }));
        assert_eq!(stage.surface().ime_draft, "にほん");
        stage.input(Input::Edit(&Edit::Commit("日本\n".into())));
        assert!(stage.surface().ime_draft.is_empty());
        let mut msgs = Vec::new();
        while let Some(m) = stage.message() {
            msgs.push(m);
        }
        assert!(msgs.iter().any(|m| m.contains("Enter")), "commit newline posts Enter: {msgs:?}");
        stage.input(Input::Edit(&Edit::Delete { before: 1, after: 0, code_points: true }));
        let mut del_msgs = Vec::new();
        while let Some(m) = stage.message() {
            del_msgs.push(m);
        }
        assert!(del_msgs.iter().any(|m| m.contains("Backspace")), "delete posts Backspace: {del_msgs:?}");

        // Pinch zoom updates font size (gesture starts with Down, then Move, then Up).
        let before = stage.surface().font;
        stage.input(Input::Pinch(Pinch { at: [100.0, 100.0], scale: 1.0, phase: SurfacePhase::Down }));
        stage.input(Input::Pinch(Pinch { at: [100.0, 100.0], scale: 1.25, phase: SurfacePhase::Move }));
        stage.input(Input::Pinch(Pinch { at: [100.0, 100.0], scale: 1.0, phase: SurfacePhase::Up }));
        assert!(stage.surface().font > before);
    }
}
