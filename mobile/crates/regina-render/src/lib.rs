//! Regina mobile's terminal renderer, everything but the GPU calls: the
//! fonts and cell metrics, the glyph atlas, a [`Frame`] turned into quads
//! ([`scene::build`]), the WGSL shader that draws them ([`raster::SHADER`]),
//! and the same quads composed on the CPU ([`raster::compose`]) so the
//! picture is testable headless, pixel for pixel.

#![deny(missing_docs)]

pub mod boxes;
pub mod fonts;
pub mod glyphs;
pub mod raster;
pub mod scene;
pub mod system_fonts;

use regina_frame::Frame;
use regina_frame::metrics::{Insets, Layout};

pub use glyphs::{Atlas, CellMetrics, Glyphs};
pub use raster::Image;
pub use scene::{Kind, Quad, View};

/// A canvas's renderer state: glyphs at a font size, and the quads of the
/// last frame.
pub struct Renderer {
    /// The glyphs and atlas.
    pub glyphs: Glyphs,
    /// The last frame's quads.
    pub quads: Vec<Quad>,
}

impl Renderer {
    /// A renderer at `font_pt` points on a display of `scale` pixels per point.
    pub fn new(fonts: &'static fonts::Fonts, font_pt: f32, scale: f32) -> Renderer {
        Renderer { glyphs: Glyphs::new(fonts, font_pt * scale), quads: Vec::new() }
    }

    /// The grid that fits `width` x `height` device pixels inside `insets` (points).
    pub fn layout(&self, width: u32, height: u32, insets: Insets, scale: f32) -> Layout {
        let m = self.glyphs.metrics();
        let s = scale.max(0.1);
        Layout::fit(width as f32 / s, height as f32 / s, insets, m.cell_w as f32 / s, m.cell_h as f32 / s)
    }

    /// Builds the frame's quads for `view`.
    pub fn build(&mut self, frame: &Frame, view: &View) -> &[Quad] {
        let mut quads = std::mem::take(&mut self.quads);
        let generation = self.glyphs.atlas.generation;
        scene::build(frame, &mut self.glyphs, view, &mut quads);
        if self.glyphs.atlas.generation != generation {
            // The atlas grew or started over part way: the quads built before
            // that may point at glyphs it no longer holds. Once more, in it.
            scene::build(frame, &mut self.glyphs, view, &mut quads);
        }
        self.quads = quads;
        &self.quads
    }

    /// The frame drawn on the CPU.
    pub fn draw(&mut self, frame: &Frame, view: &View) -> Image {
        self.build(frame, view);
        raster::compose(&self.quads, &self.glyphs.atlas, view.width, view.height)
    }
}
