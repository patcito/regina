//! Glyphs: cell metrics from the font, each grapheme cluster rasterized once
//! (swash: hinted outlines, colour outlines and colour bitmaps) and packed
//! into one RGBA atlas the GPU samples. Mask glyphs are stored as white with
//! their coverage in alpha and tinted by the text colour when drawn; colour
//! glyphs are stored premultiplied, as they are.

use std::collections::HashMap;
use std::sync::Arc;

use swash::scale::{Render, ScaleContext, Source, StrikeWith, image::Content};
use swash::shape::ShapeContext;
use swash::zeno::Format;

use crate::fonts::{Face, Fonts, Style, emoji_presentation};

/// A cell's geometry at one font size, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellMetrics {
    /// The font size in pixels.
    pub px: f32,
    /// A cell's width (the font's, times the cell width setting).
    pub cell_w: u32,
    /// The font's own advance: glyphs are centred in a wider (or narrower) cell by the difference.
    pub natural_w: u32,
    /// A cell's height.
    pub cell_h: u32,
    /// The baseline, from the cell's top.
    pub baseline: i32,
    /// The underline's top, from the cell's top.
    pub underline_y: i32,
    /// Stroke thickness (underline, strikethrough, bar cursor).
    pub thickness: u32,
    /// The strikethrough's top, from the cell's top.
    pub strike_y: i32,
}

impl CellMetrics {
    /// The metrics of JetBrains Mono at `px` pixels.
    pub fn of(fonts: &Fonts, px: f32) -> CellMetrics {
        let px = px.clamp(4.0, 400.0);
        let font = fonts.mono.font;
        let m = font.metrics(&[]).scale(px);
        let g = font.glyph_metrics(&[]).scale(px);
        let advance = g.advance_width(font.charmap().map('M'));
        let cell_w = advance.round().max(1.0) as u32;
        let line = m.ascent + m.descent + m.leading;
        let cell_h = line.ceil().max(1.0) as u32;
        // Extra height (rounding, leading) is split above and below the glyphs.
        let spare = cell_h as f32 - (m.ascent + m.descent);
        let baseline = (m.ascent + spare / 2.0).round() as i32;
        let thickness = m.stroke_size.round().max(1.0) as u32;
        let underline_y = (baseline as f32 - m.underline_offset).round() as i32;
        let underline_y = underline_y.min(cell_h as i32 - thickness as i32).max(baseline + 1);
        let strike_y = (baseline as f32 - m.strikeout_offset.max(m.x_height / 2.0)).round() as i32;
        CellMetrics { px, cell_w, natural_w: cell_w, cell_h, baseline, underline_y, thickness, strike_y }
    }
}

/// Where one glyph is in the atlas, and how it sits on the baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sprite {
    /// The atlas rectangle: x, y, width, height.
    pub rect: [u32; 4],
    /// From the pen to the image's left edge.
    pub left: i32,
    /// From the baseline up to the image's top edge.
    pub top: i32,
    /// A colour glyph (drawn as is).
    pub color: bool,
}

/// One glyph of a cluster, placed relative to the cell's origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    /// The sprite.
    pub sprite: Sprite,
    /// The image's left edge from the cell's left edge.
    pub x: i32,
    /// The image's top edge from the cell's top edge.
    pub y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    face: u64,
    glyph: u16,
    bold: bool,
    /// The box a colour glyph is fitted to (cells wide).
    cols: u8,
}

/// The glyph atlas: RGBA8 pixels, shelf-packed.
pub struct Atlas {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes, premultiplied RGBA.
    pub pixels: Vec<u8>,
    /// Bumps when the atlas is cleared (every sprite moved): drawn quads must be rebuilt.
    pub generation: u64,
    /// Rows written since the last upload (start, end), for a partial upload.
    pub dirty: Option<(u32, u32)>,
    shelves: Vec<(u32, u32, u32)>, // (y, height, next x)
    next_y: u32,
}

impl Atlas {
    /// An empty atlas of `width` x `height`.
    pub fn new(width: u32, height: u32) -> Atlas {
        Atlas {
            width,
            height,
            pixels: vec![0; (width * height * 4) as usize],
            generation: 0,
            dirty: None,
            shelves: Vec::new(),
            next_y: 0,
        }
    }

    fn clear(&mut self) {
        self.pixels.iter_mut().for_each(|p| *p = 0);
        self.shelves.clear();
        self.next_y = 0;
        self.generation += 1;
        self.dirty = Some((0, self.height));
    }

    /// Room for `w` x `h` (plus a pixel of padding), or `None` when full.
    fn place(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let (w, h) = (w + 1, h + 1);
        if w > self.width || h > self.height {
            return None;
        }
        for shelf in self.shelves.iter_mut() {
            if h <= shelf.1 && h * 4 >= shelf.1 * 3 && shelf.2 + w <= self.width {
                let at = (shelf.2, shelf.0);
                shelf.2 += w;
                return Some(at);
            }
        }
        if self.next_y + h > self.height {
            return None;
        }
        let y = self.next_y;
        self.shelves.push((y, h, w));
        self.next_y += h;
        Some((0, y))
    }

    fn write(&mut self, x: u32, y: u32, w: u32, h: u32, rgba: &[u8]) {
        for row in 0..h {
            let dst = (((y + row) * self.width + x) * 4) as usize;
            let src = (row * w * 4) as usize;
            self.pixels[dst..dst + (w * 4) as usize].copy_from_slice(&rgba[src..src + (w * 4) as usize]);
        }
        let (a, b) = self.dirty.unwrap_or((y, y + h));
        self.dirty = Some((a.min(y), b.max(y + h)));
    }
}

/// The largest atlas this grows to.
const MAX_ATLAS: u32 = 4096;
/// Shaped runs kept before the cache starts over.
const MAX_RUNS: usize = 8192;
/// The atlas it starts with.
const INITIAL_ATLAS: u32 = 1024;

/// A grapheme cluster as [`Glyphs::cluster`] caches it: text, bold, italic, cells wide.
type ClusterKey = (String, bool, bool, u8);

/// A run of cells as [`Glyphs::run`] caches it: text, bold, italic.
type RunKey = (String, bool, bool);

/// One cluster out of the shaper: its source byte range and its glyphs (id, x and y offset).
type Shaped = (usize, usize, Vec<(u16, f32, f32)>);

/// Rasterizes and caches every glyph the terminal draws.
pub struct Glyphs {
    fonts: &'static Fonts,
    scale: ScaleContext,
    shape: ShapeContext,
    /// The atlas.
    pub atlas: Atlas,
    metrics: CellMetrics,
    sprites: HashMap<Key, Option<Sprite>>,
    clusters: HashMap<ClusterKey, Vec<Placed>>,
    /// Shaped runs of cells (ligatures), by their text: `None` where shaping changed nothing.
    runs: HashMap<RunKey, Option<Arc<[Placed]>>>,
    /// Draw programming ligatures (the `font_ligatures` setting; off unless asked for).
    ligatures: bool,
    /// The widest atlas the GPU takes (its `max_texture_dimension_2d`), at most [`MAX_ATLAS`].
    max_atlas: u32,
    /// The cell width setting: the cell is this many times the font's advance.
    cell_scale: f32,
}

impl Glyphs {
    /// Glyphs at `px` pixels from `fonts`.
    pub fn new(fonts: &'static Fonts, px: f32) -> Glyphs {
        Glyphs {
            fonts,
            scale: ScaleContext::new(),
            shape: ShapeContext::new(),
            atlas: Atlas::new(INITIAL_ATLAS, INITIAL_ATLAS),
            metrics: CellMetrics::of(fonts, px),
            sprites: HashMap::new(),
            clusters: HashMap::new(),
            runs: HashMap::new(),
            ligatures: false,
            max_atlas: MAX_ATLAS,
            cell_scale: 1.0,
        }
    }

    /// The cell is `scale` times as wide as the font's advance (0.8 to 2, 1 is the font's own): glyphs stay
    /// the font's size, centred in it, and box drawing stretches to fill it, as a terminal's cell width option.
    pub fn set_cell_width(&mut self, scale: f32) {
        let scale = if scale.is_finite() { scale.clamp(0.8, 2.0) } else { 1.0 };
        if (scale - self.cell_scale).abs() < 0.001 {
            return;
        }
        self.cell_scale = scale;
        self.metrics = self.scaled(CellMetrics::of(self.fonts, self.metrics.px));
        self.reset();
    }

    fn scaled(&self, mut m: CellMetrics) -> CellMetrics {
        m.cell_w = (m.natural_w as f32 * self.cell_scale).round().max(1.0) as u32;
        m
    }

    /// The largest texture the GPU takes: the atlas never grows past it (a
    /// GLES 3.0 device may only offer 2048). An atlas already larger starts
    /// over at that size.
    pub fn set_max_atlas(&mut self, max: u32) {
        let max = max.clamp(INITIAL_ATLAS, MAX_ATLAS);
        if max == self.max_atlas {
            return;
        }
        self.max_atlas = max;
        if self.atlas.width > max || self.atlas.height > max {
            let generation = self.atlas.generation + 1;
            self.atlas = Atlas::new(max, max);
            self.atlas.generation = generation;
            self.atlas.dirty = Some((0, max));
            self.sprites.clear();
            self.clusters.clear();
            self.runs.clear();
        }
    }

    /// The cell metrics.
    pub fn metrics(&self) -> CellMetrics {
        self.metrics
    }

    /// A new font size: every glyph is drawn again.
    pub fn set_size(&mut self, px: f32) {
        if (px - self.metrics.px).abs() < 0.01 {
            return;
        }
        self.metrics = self.scaled(CellMetrics::of(self.fonts, px));
        self.reset();
    }

    /// Another set of fonts (a font family picked in Settings): the cell is measured again and the atlas starts over.
    pub fn set_fonts(&mut self, fonts: &'static Fonts) {
        if std::ptr::eq(self.fonts, fonts) {
            return;
        }
        self.fonts = fonts;
        self.metrics = self.scaled(CellMetrics::of(fonts, self.metrics.px));
        self.reset();
    }

    fn reset(&mut self) {
        self.sprites.clear();
        self.clusters.clear();
        self.runs.clear();
        self.atlas.clear();
    }

    /// Programming ligatures on or off (`font_ligatures`). Off draws every cell on its own, as before.
    pub fn set_ligatures(&mut self, on: bool) {
        self.ligatures = on;
    }

    /// Whether ligatures are drawn.
    pub fn ligatures(&self) -> bool {
        self.ligatures
    }

    /// The glyphs of a run of single-cell ASCII characters (one style, one
    /// colour, `text.len()` cells), shaped together with the font's
    /// substitutions (`calt`, `liga`), each glyph placed on the cell grid of
    /// the run: relative to the run's first cell, a glyph at the cell of the
    /// character it stands for, a ligature glyph at the first cell it covers.
    /// `None` when shaping changes nothing (the font has no ligature for the
    /// run, or the run is not one the bundled font shapes): the cells are drawn
    /// one by one as ever.
    pub fn run(&mut self, text: &str, bold: bool, italic: bool) -> Option<Arc<[Placed]>> {
        if !self.ligatures || text.len() < 2 || !text.is_ascii() {
            return None;
        }
        let key = (text.to_string(), bold, italic);
        if let Some(r) = self.runs.get(&key) {
            return r.clone();
        }
        if self.runs.len() >= MAX_RUNS {
            self.runs.clear();
        }
        let generation = self.atlas.generation;
        let mut placed = self.layout_run(text, bold, italic);
        if self.atlas.generation != generation {
            // As in `cluster`: the atlas moved while this was laid out.
            self.clusters.clear();
            self.runs.clear();
            placed = self.layout_run(text, bold, italic);
        }
        let placed = placed.map(Arc::from);
        self.runs.insert(key, placed.clone());
        placed
    }

    fn layout_run(&mut self, text: &str, bold: bool, italic: bool) -> Option<Vec<Placed>> {
        let face = if italic { self.fonts.italic } else { self.fonts.mono };
        let nominal: Vec<u16> = text.chars().map(|c| face.glyph(c)).collect::<Option<_>>()?;
        let m = self.metrics;
        let mut shaped: Vec<Shaped> = Vec::new();
        let mut shaper = self.shape.builder(face.font).size(m.px).build();
        shaper.add_str(text);
        shaper.shape_with(|c| {
            let glyphs = c.glyphs.iter().map(|g| (g.id, g.x, g.y)).collect();
            shaped.push((c.source.start as usize, c.source.end as usize, glyphs));
        });
        let changed = shaped.iter().any(|(start, end, glyphs)| {
            !(*end == *start + 1 && glyphs.len() == 1 && nominal.get(*start) == Some(&glyphs[0].0))
        });
        if !changed {
            return None;
        }
        let mut placed = Vec::new();
        for (start, end, glyphs) in shaped {
            let cols = (end - start).max(1) as i32;
            for (id, dx, dy) in glyphs {
                if id == 0 {
                    continue;
                }
                let Some(sprite) = self.sprite(face, id, bold, 1) else { continue };
                // The cluster's cells share out a wider (or narrower) cell than the font's evenly on both sides.
                let extra = (m.cell_w as i32 - m.natural_w as i32) * cols / 2;
                let x = start as i32 * m.cell_w as i32 + dx.round() as i32 + sprite.left + extra;
                placed.push(Placed { sprite, x, y: m.baseline - sprite.top - dy.round() as i32 });
            }
        }
        Some(placed)
    }

    /// The glyphs of one cell's grapheme cluster, `cols` cells wide (2 for a
    /// wide character), placed in the cell. Empty for a blank or for a
    /// cluster no font draws.
    pub fn cluster(&mut self, text: &str, bold: bool, italic: bool, cols: u8) -> Vec<Placed> {
        if text.is_empty() || text == " " {
            return Vec::new();
        }
        let key = (text.to_string(), bold, italic, cols);
        if let Some(p) = self.clusters.get(&key) {
            return p.clone();
        }
        let generation = self.atlas.generation;
        let mut placed = self.layout(text, bold, italic, cols);
        if self.atlas.generation != generation {
            // The atlas filled up and was cleared while laying this out: the
            // cached clusters point at sprites that are gone, and so may this
            // one's first glyphs. Laid out again in the fresh atlas.
            self.clusters.clear();
            placed = self.layout(text, bold, italic, cols);
        }
        self.clusters.insert(key, placed.clone());
        placed
    }

    fn layout(&mut self, text: &str, bold: bool, italic: bool, cols: u8) -> Vec<Placed> {
        let style = if italic { Style::Italic } else { Style::Regular };
        let first = text.chars().next().unwrap();
        let color = emoji_presentation(text);
        let Some((face, glyph)) = self.fonts.face_for(first, style, color) else {
            return Vec::new();
        };
        let m = self.metrics;
        let box_w = m.cell_w as i32 * cols.max(1) as i32;
        let glyphs: Vec<(u16, f32, f32)> = if text.chars().count() == 1 {
            vec![(glyph, 0.0, 0.0)]
        } else {
            let mut out = Vec::new();
            let mut shaper = self.shape.builder(face.font).size(m.px).build();
            shaper.add_str(text);
            let mut pen = 0.0;
            shaper.shape_with(|c| {
                for g in c.glyphs {
                    out.push((g.id, pen + g.x, g.y));
                }
                pen += c.advance();
            });
            out.retain(|(id, _, _)| *id != 0);
            if out.is_empty() { vec![(glyph, 0.0, 0.0)] } else { out }
        };
        let mut placed = Vec::new();
        for (id, dx, dy) in glyphs {
            let Some(sprite) = self.sprite(face, id, bold, cols) else { continue };
            let (x, y) = if sprite.color {
                // Fitted to the cell box and centred in it.
                let w = sprite.rect[2] as i32;
                let h = sprite.rect[3] as i32;
                ((box_w - w) / 2, (m.cell_h as i32 - h) / 2)
            } else {
                // A cell wider or narrower than the font's is shared out evenly on both sides of the glyph.
                let extra = (m.cell_w as i32 - m.natural_w as i32) * cols.max(1) as i32 / 2;
                (dx.round() as i32 + sprite.left + extra, m.baseline - sprite.top - dy.round() as i32)
            };
            placed.push(Placed { sprite, x, y });
        }
        placed
    }

    fn sprite(&mut self, face: Face, glyph: u16, bold: bool, cols: u8) -> Option<Sprite> {
        let key = Key { face: face.key().value(), glyph, bold: bold && !face.color, cols: if face.color { cols } else { 0 } };
        if let Some(s) = self.sprites.get(&key) {
            return *s;
        }
        let m = self.metrics;
        let variable = face.font.variations().len() > 0;
        let weight = if key.bold { crate::fonts::WEIGHT_BOLD } else { crate::fonts::WEIGHT };
        let mut scaler = self
            .scale
            .builder(face.font)
            .size(m.px)
            .hint(!face.color)
            .variations(if variable { vec![("wght", weight)] } else { vec![] })
            .build();
        let mut render = Render::new(&[Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline]);
        render.format(Format::Alpha);
        if key.bold && !variable {
            render.embolden(m.px / 24.0);
        }
        let image = render.render(&mut scaler, glyph);
        let sprite = image.and_then(|img| {
            let (w, h) = (img.placement.width, img.placement.height);
            if w == 0 || h == 0 {
                return None;
            }
            let (rgba, w, h, color) = match img.content {
                Content::Mask => (img.data.iter().flat_map(|a| [255, 255, 255, *a]).collect::<Vec<u8>>(), w, h, false),
                Content::SubpixelMask => (
                    img.data.chunks(4).flat_map(|p| {
                        let a = ((p[0] as u32 + p[1] as u32 + p[2] as u32) / 3) as u8;
                        [255, 255, 255, a]
                    }).collect(),
                    w,
                    h,
                    false,
                ),
                Content::Color => {
                    // Premultiply, then fit the bitmap's strike to the cell box.
                    let mut px: Vec<u8> = img
                        .data
                        .chunks(4)
                        .flat_map(|p| {
                            let a = p[3] as u32;
                            [(p[0] as u32 * a / 255) as u8, (p[1] as u32 * a / 255) as u8, (p[2] as u32 * a / 255) as u8, p[3]]
                        })
                        .collect();
                    let box_w = m.cell_w * cols.max(1) as u32;
                    let box_h = m.cell_h;
                    let s = (box_w as f32 / w as f32).min(box_h as f32 / h as f32);
                    let (nw, nh) = (((w as f32 * s).round() as u32).max(1), ((h as f32 * s).round() as u32).max(1));
                    if (nw, nh) != (w, h) {
                        px = resample(&px, w, h, nw, nh);
                    }
                    (px, nw, nh, true)
                }
            };
            let at = match self.atlas.place(w, h) {
                Some(at) => at,
                None => {
                    if self.atlas.width * 2 <= self.max_atlas {
                        self.grow();
                    } else {
                        self.reset();
                    }
                    self.atlas.place(w, h)?
                }
            };
            self.atlas.write(at.0, at.1, w, h, &rgba);
            Some(Sprite { rect: [at.0, at.1, w, h], left: img.placement.left, top: img.placement.top, color })
        });
        self.sprites.insert(key, sprite);
        sprite
    }

    /// Doubles the atlas, keeping what is in it.
    fn grow(&mut self) {
        let (ow, oh) = (self.atlas.width, self.atlas.height);
        let mut bigger = Atlas::new(ow * 2, oh * 2);
        for y in 0..oh {
            let src = ((y * ow) * 4) as usize;
            let dst = ((y * ow * 2) * 4) as usize;
            bigger.pixels[dst..dst + (ow * 4) as usize].copy_from_slice(&self.atlas.pixels[src..src + (ow * 4) as usize]);
        }
        bigger.shelves = std::mem::take(&mut self.atlas.shelves);
        bigger.next_y = self.atlas.next_y;
        bigger.generation = self.atlas.generation + 1;
        bigger.dirty = Some((0, bigger.height));
        self.atlas = bigger;
    }
}

/// Box-filtered resample of premultiplied RGBA.
fn resample(src: &[u8], w: u32, h: u32, nw: u32, nh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        let y0 = y * h / nh;
        let y1 = ((y + 1) * h / nh).max(y0 + 1).min(h);
        for x in 0..nw {
            let x0 = x * w / nw;
            let x1 = ((x + 1) * w / nw).max(x0 + 1).min(w);
            let mut acc = [0u32; 4];
            let n = (y1 - y0) * (x1 - x0);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = ((sy * w + sx) * 4) as usize;
                    for (c, a) in acc.iter_mut().enumerate() {
                        *a += src[i + c] as u32;
                    }
                }
            }
            let o = ((y * nw + x) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (acc[c] / n) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fonts() -> &'static Fonts {
        Box::leak(Box::new(Fonts::bundled()))
    }

    #[test]
    fn metrics_are_whole_pixels_and_sane() {
        let m = CellMetrics::of(fonts(), 39.0);
        assert!(m.cell_w > 15 && m.cell_w < 30, "{m:?}");
        assert!(m.cell_h > 40 && m.cell_h < 60, "{m:?}");
        assert!(m.baseline > 0 && m.baseline < m.cell_h as i32);
        assert!(m.underline_y > m.baseline && m.underline_y + m.thickness as i32 <= m.cell_h as i32, "{m:?}");
        assert!(m.strike_y < m.baseline && m.strike_y > 0);
        let small = CellMetrics::of(fonts(), 13.0);
        assert!(small.cell_w < m.cell_w);
    }

    #[test]
    fn a_wider_cell_keeps_the_glyph_centred_and_the_font_size() {
        let mut g = Glyphs::new(fonts(), 26.0);
        let natural = g.metrics();
        assert_eq!(natural.cell_w, natural.natural_w);
        let a = g.cluster("a", false, false, 1)[0];
        g.set_cell_width(1.5);
        let wide = g.metrics();
        assert_eq!(wide.natural_w, natural.cell_w, "the font's own advance is kept");
        assert_eq!(wide.cell_w, (natural.cell_w as f32 * 1.5).round() as u32);
        assert_eq!((wide.px, wide.cell_h), (natural.px, natural.cell_h), "only the width moves");
        let b = g.cluster("a", false, false, 1)[0];
        assert_eq!(b.x - a.x, (wide.cell_w as i32 - natural.cell_w as i32) / 2, "the extra is shared both sides of the glyph");
        assert_eq!(b.sprite.rect[2..], a.sprite.rect[2..], "the glyph is the same size");
        // Out of range is brought in, and 1 is the font's own again.
        g.set_cell_width(9.0);
        assert_eq!(g.metrics().cell_w, natural.cell_w * 2);
        g.set_cell_width(1.0);
        assert_eq!(g.metrics(), natural);
    }

    #[test]
    fn glyphs_are_cached_and_packed_without_overlap() {
        let mut g = Glyphs::new(fonts(), 26.0);
        let a = g.cluster("a", false, false, 1);
        assert_eq!(a.len(), 1);
        assert_eq!(g.cluster("a", false, false, 1), a, "the same sprite again");
        let bold = g.cluster("a", true, false, 1);
        assert_ne!(bold[0].sprite.rect, a[0].sprite.rect, "bold is its own glyph");
        let italic = g.cluster("a", false, true, 1);
        assert_ne!(italic[0].sprite.rect, a[0].sprite.rect);
        assert!(g.cluster(" ", false, false, 1).is_empty());
        assert!(g.cluster("", false, false, 1).is_empty());
        let mut rects = Vec::new();
        for c in ('!'..='~').chain("─│┌┐█▒".chars()) {
            for p in g.cluster(&c.to_string(), false, false, 1) {
                rects.push(p.sprite.rect);
            }
        }
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let apart = a[0] + a[2] <= b[0] || b[0] + b[2] <= a[0] || a[1] + a[3] <= b[1] || b[1] + b[3] <= a[1];
                assert!(apart || a == b, "{a:?} overlaps {b:?}");
            }
        }
        // Coverage reached the atlas: white with alpha.
        let r = a[0].sprite.rect;
        let mut any = false;
        for y in r[1]..r[1] + r[3] {
            for x in r[0]..r[0] + r[2] {
                let i = ((y * g.atlas.width + x) * 4) as usize;
                assert_eq!(&g.atlas.pixels[i..i + 3], &[255, 255, 255]);
                any |= g.atlas.pixels[i + 3] > 0;
            }
        }
        assert!(any);
    }

    #[test]
    fn combining_marks_shape_with_their_base() {
        let mut g = Glyphs::new(fonts(), 26.0);
        let e = g.cluster("e\u{301}", false, false, 1);
        assert!(!e.is_empty(), "{e:?}");
        let plain = g.cluster("e", false, false, 1);
        assert_ne!(e, plain, "the accent is drawn");
    }

    #[test]
    fn a_full_atlas_grows_then_starts_over() {
        let mut g = Glyphs::new(fonts(), 200.0);
        let gen0 = g.atlas.generation;
        for c in ('A'..='Z').chain('a'..='z').chain('0'..='9') {
            assert!(!g.cluster(&c.to_string(), false, false, 1).is_empty(), "{c}");
        }
        assert!(g.atlas.width > 1024 || g.atlas.generation > gen0, "it had to make room");
    }

    /// Whether every glyph of `placed` is one the atlas holds now.
    fn current(g: &Glyphs, placed: &[Placed]) -> bool {
        placed.iter().all(|p| g.sprites.values().any(|s| *s == Some(p.sprite)))
    }

    #[test]
    fn a_frame_drawn_while_the_atlas_starts_over_points_only_at_what_it_holds() {
        let mut r = crate::Renderer::new(fonts(), 400.0, 1.0);
        r.glyphs.set_max_atlas(1024);
        let m = r.glyphs.metrics();
        let (fg, bg) = (regina_frame::Rgb::hex24(0xffffff), regina_frame::Rgb::hex24(0));
        // Other glyphs fill most of the atlas; the frame's own fit in it alone.
        for c in 'a'..='h' {
            r.glyphs.cluster(&c.to_string(), false, false, 1);
        }
        let mut f = regina_frame::Frame::blank(12, 1, fg, bg);
        for (cell, c) in f.cells.iter_mut().zip('A'..='L') {
            cell.text = c.to_string();
        }
        let view = crate::View {
            width: 12 * m.cell_w,
            height: m.cell_h,
            origin: (0, 0),
            shift: 0,
            now_ms: 0.0,
            focused: true,
            indicator: 0.0, hover_link: 0, scrollbar: false,
            scale: 1.0,
        };
        let generation = r.glyphs.atlas.generation;
        let quads = r.build(&f, &view).to_vec();
        assert!(r.glyphs.atlas.generation > generation, "the atlas had to start over during the frame");
        let masks: Vec<_> = quads.iter().filter(|q| q.kind == crate::Kind::Mask).collect();
        assert_eq!(masks.len(), 12);
        for q in masks {
            let held = r.glyphs.sprites.values().flatten().any(|s| [s.rect[0], s.rect[1], s.rect[2], s.rect[3]].map(|v| v as f32) == q.uv);
            assert!(held, "a quad draws from the atlas as it was before it started over: {:?}", q.uv);
        }
    }

    #[test]
    fn the_atlas_stays_within_the_gpus_limit_and_clusters_survive_it_starting_over() {
        let mut g = Glyphs::new(fonts(), 120.0);
        g.set_max_atlas(1024);
        // The base's glyph is cached; then the atlas is full when the mark, the
        // cluster's second glyph, is placed, and at the limit it starts over.
        assert_eq!(g.cluster("x", false, false, 1).len(), 1);
        g.atlas.next_y = g.atlas.height;
        g.atlas.shelves.clear();
        let generation = g.atlas.generation;
        let placed = g.cluster("x\u{323}", false, false, 1);
        assert_eq!(placed.len(), 2, "a base and a mark");
        assert_eq!(g.atlas.generation, generation + 1, "the atlas started over");
        assert_eq!(g.atlas.width, 1024, "never wider than the GPU takes");
        assert!(current(&g, &placed), "a glyph points at the atlas from before it started over");
        let again = g.cluster("x\u{323}", false, false, 1);
        assert!(current(&g, &again), "and so does the cached cluster");
        // A limit below the atlas already in use starts it over at the limit.
        let mut big = Glyphs::new(fonts(), 220.0);
        for c in ('A'..='Z').chain('a'..='z').chain('0'..='9') {
            big.cluster(&c.to_string(), false, false, 1);
        }
        assert!(big.atlas.width > 1024);
        big.set_max_atlas(1024);
        assert_eq!((big.atlas.width, big.atlas.height), (1024, 1024));
        assert!(!big.cluster("Q", false, false, 1).is_empty());
    }
}
