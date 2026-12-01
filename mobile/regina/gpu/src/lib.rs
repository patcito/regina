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
use exact_gpu::{Frame as GpuFrame, InputEvent, PointerKind, PointerPhase, Registry, Surface, SurfaceError, SurfaceWaker, Value};
use regina_frame::gesture::{Gesture, Phase, View as GestureView};
use regina_frame::metrics::{Insets, Layout, clamp_font};
use regina_frame::msg::{KeyAction, Msg, mods};
use regina_frame::{Frame, Rgb};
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
    /// The scroll position thumb stays (the `scrollbar` input, the `pane_scrollbars` setting).
    scrollbar: bool,
    gpu: Option<Gpu>,
    waker: Option<SurfaceWaker>,
    published: Option<String>,
    error: Option<SurfaceError>,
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
            scrollbar: true,
            gpu: None,
            waker: None,
            published: None,
            error: None,
        }
    }
}

/// The scroll indicator shows for this long after a scroll, then fades.
const INDICATOR_MS: f64 = 900.0;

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
            Some(r) => r.glyphs.set_size(px),
            None => self.renderer = Some(Renderer::new(Fonts::shared(), font, self.scale)),
        }
        if let Some(r) = self.renderer.as_mut() {
            r.glyphs.set_cell_width(self.cell_width);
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
        self.published = Some(format!(
            r#"{{"cols":{},"rows":{},"font":{},"cellWidth":{},"cellHeight":{}}}"#,
            layout.cols,
            layout.rows,
            self.font,
            m.cell_w as f32 / self.scale,
            m.cell_h as f32 / self.scale
        ));
    }

    fn post(&mut self, m: Msg) {
        match &m {
            Msg::Scroll(_) => self.scrolled_at = self.now_ms,
            Msg::Font(f) => {
                self.font = clamp_font(*f);
                self.relayout();
            }
            _ => {}
        }
        self.out.push_back(m.to_text());
        if let Some(w) = &self.waker {
            w.wake();
        }
    }

    fn gesture_view<'a>(&self, link: &'a dyn Fn(u16, u16) -> Option<String>) -> Option<GestureView<'a>> {
        let layout = self.layout?;
        Some(GestureView {
            layout,
            mouse: self.frame.mode(regina_frame::frame::modes::MOUSE),
            handles: (self.frame.marks.start, self.frame.marks.end),
            link_at: link,
            font: self.font,
        })
    }

    fn pointer(&mut self, id: u32, phase: PointerPhase, x: f32, y: f32, at: f64) {
        let frame = self.frame.clone();
        let link = move |c: u16, r: u16| frame.link_at(c, r).map(|l| l.uri.clone());
        let Some(view) = self.gesture_view(&link) else { return };
        let phase = match phase {
            PointerPhase::Down => Phase::Down,
            PointerPhase::Move => Phase::Move,
            PointerPhase::Up => Phase::Up,
            PointerPhase::Cancel => Phase::Cancel,
        };
        let zoom = self.gesture.zoom();
        let msgs = self.gesture.pointer(&view, id, phase, x, y, at);
        for m in msgs {
            self.post(m);
        }
        if zoom != self.gesture.zoom() {
            self.relayout();
        }
    }

    fn mouse(&mut self, phase: PointerPhase, buttons: u32, held: u16, x: f32, y: f32, at: f64) {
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
        let Some(view) = self.gesture_view(&link) else { return };
        let phase = match phase {
            PointerPhase::Down => Phase::Down,
            PointerPhase::Move => Phase::Move,
            PointerPhase::Up => Phase::Up,
            PointerPhase::Cancel => Phase::Cancel,
        };
        for m in self.gesture.mouse(&view, phase, buttons, held, x, y, at) {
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
}
fn number(v: &Value, name: &str) -> Result<f32, SurfaceError> {
    v.as_number().filter(|n| n.is_finite()).map(|n| n as f32).ok_or_else(|| SurfaceError(format!("terminal.{name}: expected a number")))
}

impl Surface for Terminal {
    fn set_waker(&mut self, waker: SurfaceWaker) {
        self.waker = Some(waker);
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
        ]
    }

    fn bind(&mut self, inputs: &[Value], _at_ms: Option<f64>) -> Result<(), SurfaceError> {
        let [frame, font, padding, focused, scrollbar, padding_y, cell_width] = inputs else {
            return Err(SurfaceError(format!("terminal: expected 7 inputs, got {}", inputs.len())));
        };
        let padding_y = number(padding_y, "padding_y")?.clamp(0.0, 64.0);
        let cell_width = number(cell_width, "cell_width")?.clamp(0.8, 2.0);
        self.scrollbar = scrollbar.as_bool().ok_or_else(|| SurfaceError("terminal.scrollbar: expected a boolean".into()))?;
        let font = clamp_font(number(font, "font")?);
        let padding = number(padding, "padding")?.clamp(0.0, 64.0);
        let focused = focused.as_bool().ok_or_else(|| SurfaceError("terminal.focused: expected a boolean".into()))?;
        let text = frame.as_str().ok_or_else(|| SurfaceError("terminal.frame: expected a string".into()))?;
        // Validate everything before changing what is drawn.
        let decoded = if text.is_empty() { None } else { Some(Frame::decode(text).map_err(|e| SurfaceError(format!("terminal.frame: {e}")))?) };
        if let Some(f) = decoded {
            let scrolled = f.scroll.offset != self.frame.scroll.offset;
            self.frame = f;
            if scrolled {
                self.scrolled_at = self.now_ms;
            }
        }
        let relayout = font != self.font || padding != self.padding || padding_y != self.padding_y || cell_width != self.cell_width;
        self.padding_y = padding_y;
        self.cell_width = cell_width;
        self.font = font;
        self.padding = padding;
        if focused != self.focused {
            self.focused = focused;
            self.post(Msg::Focus(focused));
        }
        if relayout {
            self.relayout();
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
        if self.gesture.animating() || self.gesture.zoom().is_some() || self.now_ms - self.scrolled_at < INDICATOR_MS * 1.5 || self.now_ms - self.hovered_at < 300.0 {
            0
        } else {
            5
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
                let held = (*shift_key as u16 * mods::SHIFT)
                    | (*ctrl_key as u16 * mods::CTRL)
                    | (*alt_key as u16 * mods::ALT)
                    | (*meta_key as u16 * mods::SUPER);
                self.mouse(*phase, *buttons, held, *x, *y, *at_ms);
            }
            InputEvent::Pointer { id, phase, x, y, at_ms, .. } => {
                self.now_ms = self.now_ms.max(*at_ms);
                self.pointer(*id, *phase, *x, *y, *at_ms);
            }
            InputEvent::Wheel { dy, x, y, ctrl_key, .. } => {
                if *ctrl_key {
                    // A trackpad pinch (or Ctrl+wheel): the font.
                    self.post(Msg::Font(clamp_font(self.font * (1.0 - dy / 200.0))));
                } else if let Some(layout) = self.layout {
                    // A wheel step is a line, a macOS trackpad many small pixel
                    // deltas: the recognizer keeps the part row for the next one.
                    let rows = self.gesture.wheel(*dy, layout.cell_h);
                    if rows != 0 {
                        if self.frame.mode(regina_frame::frame::modes::MOUSE) {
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
                    (Some("bottom"), None) => self.post(Msg::ScrollBottom),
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
        if frame.scale != self.scale || (frame.width, frame.height) != self.size {
            self.scale = frame.scale;
            self.size = (frame.width, frame.height);
            self.relayout();
        }
        // The gesture clock: long presses and flings.
        let frame_now = self.frame.clone();
        let link = move |c: u16, r: u16| frame_now.link_at(c, r).map(|l| l.uri.clone());
        if let Some(view) = self.gesture_view(&link) {
            for m in self.gesture.tick(&view, frame.now_ms) {
                self.post(m);
            }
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
        let quads = renderer.build(&self.frame, &view);
        let bytes = instances(quads);
        let count = quads.len() as u32;

        let gpu = match self.gpu.take() {
            Some(g) if g.format == format => g,
            _ => build(device, format, (renderer.glyphs.atlas.width, renderer.glyphs.atlas.height)),
        };
        let mut gpu = gpu;
        // The atlas: a new texture when it grew, the rows written since otherwise.
        let atlas = &mut renderer.glyphs.atlas;
        if gpu.atlas_size != (atlas.width, atlas.height) {
            gpu = build(device, format, (atlas.width, atlas.height));
            atlas.dirty = Some((0, atlas.height));
        }
        if gpu.atlas_generation != Some(atlas.generation) {
            atlas.dirty = Some((0, atlas.height));
            gpu.atlas_generation = Some(atlas.generation);
        }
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
            if count > 0 {
                pass.set_pipeline(&gpu.pipeline);
                pass.set_bind_group(0, &gpu.bind, &[]);
                pass.set_vertex_buffer(0, gpu.vertices.slice(..bytes.len() as u64));
                pass.draw(0..4, 0..count);
            }
        }
        self.gpu = Some(gpu);
        // Keep drawing while something moves: a fling, a pinch, the indicator
        // fading, a blinking cursor or text (paced by `max_fps`).
        let blinking = self.focused
            && (self.frame.cursor.is_some_and(|c| c.blinking)
                || self.frame.cells.iter().any(|c| c.attrs.has(regina_frame::Attrs::BLINK)));
        self.gesture.animating()
            || self.gesture.zoom().is_some()
            || since_scroll < INDICATOR_MS + 400.0
            || blinking
            || !self.out.is_empty()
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
    Box::new(Terminal::default())
}

/// The module's surfaces.
pub static REGISTRY: Registry = Registry { surfaces: &[("terminal", 4, terminal)], shaders: &[] };

exact_gpu::module!(REGISTRY);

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
}
