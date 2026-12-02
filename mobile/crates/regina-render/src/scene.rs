//! A frame as quads: every rectangle the GPU draws, in order, in device
//! pixels, snapped to whole pixels (so the CPU rasterizer and the GPU agree
//! pixel for pixel), over the glyph atlas.

use regina_frame::frame::modes;
use regina_frame::{Attrs, CursorShape, Frame, FrameCell, Rgb};

use crate::glyphs::{CellMetrics, Glyphs};

/// What a quad draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Kind {
    /// A solid fill in `color`.
    Solid = 0,
    /// An atlas mask tinted with `color`.
    Mask = 1,
    /// An atlas colour image, at `color`'s alpha.
    Image = 2,
    /// A wavy line across the quad (curly underline), `param` thick.
    Curly = 3,
    /// Dots `param` wide and apart.
    Dotted = 4,
    /// Dashes three `param` long, two apart.
    Dashed = 5,
    /// The quad's outline, `param` thick (a hollow cursor).
    Ring = 6,
    /// A disc filling the quad (a selection handle's knob).
    Disc = 7,
}

/// One instance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad {
    /// x, y, width, height in device pixels (whole numbers).
    pub rect: [f32; 4],
    /// The atlas rectangle in pixels (x, y, w, h), for `Mask` and `Image`.
    pub uv: [f32; 4],
    /// Straight RGBA, 0..1, sRGB-encoded.
    pub color: [f32; 4],
    /// What it draws.
    pub kind: Kind,
    /// Thickness for lines and rings.
    pub param: f32,
}

impl Quad {
    fn solid(x: i32, y: i32, w: i32, h: i32, c: Rgb, a: f32) -> Quad {
        Quad { rect: [x as f32, y as f32, w as f32, h as f32], uv: [0.0; 4], color: rgba(c, a), kind: Kind::Solid, param: 0.0 }
    }
}

/// sRGB-encoded straight RGBA.
pub fn rgba(c: Rgb, a: f32) -> [f32; 4] {
    [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, a]
}

/// What the canvas knows beyond the frame: where the grid sits, the clock, the scroll in progress.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// The canvas's size in device pixels.
    pub width: u32,
    /// Height.
    pub height: u32,
    /// The grid's top-left corner, in device pixels.
    pub origin: (i32, i32),
    /// The grid drawn this many pixels down (a smooth scroll; positive shows
    /// the row above the viewport at the top), less than a row.
    pub shift: i32,
    /// The display clock, for blinking.
    pub now_ms: f64,
    /// The canvas has focus (a blinking cursor blinks).
    pub focused: bool,
    /// Show the scroll indicator (during and just after a scroll).
    pub indicator: f32,
    /// The link under the pointer (its id in the frame's links, 0 for none): every cell of it is underlined.
    pub hover_link: u16,
    /// The scroll position thumb stays while the scrollback is not all in view (the `pane_scrollbars` setting).
    pub scrollbar: bool,
    /// Device pixels per point (handle and indicator sizes).
    pub scale: f32,
}

/// The cursor and text blink: on for 500 ms, off for 500 ms.
pub const BLINK_MS: f64 = 500.0;

/// Whether the blink is in its on phase.
pub fn blink_on(now_ms: f64) -> bool {
    (now_ms / BLINK_MS).floor() as i64 % 2 == 0
}

/// Builds the frame's quads.
pub fn build(frame: &Frame, glyphs: &mut Glyphs, view: &View, out: &mut Vec<Quad>) {
    out.clear();
    let m = glyphs.metrics();
    let (cw, ch) = (m.cell_w as i32, m.cell_h as i32);
    let (ox, oy) = view.origin;
    // The whole canvas in the terminal's background (margins and safe areas too).
    out.push(Quad::solid(0, 0, view.width as i32, view.height as i32, frame.bg, 1.0));
    let shift = view.shift.clamp(-(ch - 1), ch - 1);
    let shift = if (shift > 0 && frame.above.is_none()) || (shift < 0 && frame.below.is_none()) { 0 } else { shift };
    let on = blink_on(view.now_ms);
    let mut rows: Vec<(i32, &[FrameCell])> = (0..frame.rows).map(|r| (r as i32, frame.row(r))).collect();
    if shift > 0
        && let Some(a) = frame.above.as_deref()
    {
        rows.insert(0, (-1, a));
    }
    if shift < 0
        && let Some(b) = frame.below.as_deref()
    {
        rows.push((frame.rows as i32, b));
    }
    // The grid is clipped to its own rows: a shifted row never draws over the margin.
    let clip = (oy, oy + frame.rows as i32 * ch);
    let row_y = |r: i32| oy + r * ch + shift;
    // Backgrounds, merged per run of one colour.
    for (r, cells) in &rows {
        let y = row_y(*r);
        let mut c = 0;
        while c < cells.len() {
            let bg = cells[c].bg;
            let start = c;
            while c < cells.len() && cells[c].bg == bg {
                c += 1;
            }
            if bg != frame.bg {
                push_clipped(out, Quad::solid(ox + start as i32 * cw, y, (c - start) as i32 * cw, ch, bg, 1.0), clip);
            }
        }
    }
    // A block cursor under the text, so the text over it can take the cursor's text colour.
    let cursor = frame.cursor.filter(|c| !c.blinking || on || !view.focused);
    let preedit = !frame.preedit.is_empty();
    if let Some(c) = cursor.filter(|c| c.shape == CursorShape::Block && !preedit) {
        let w = if c.wide { 2 * cw } else { cw };
        push_clipped(out, Quad::solid(ox + c.col as i32 * cw, row_y(c.row as i32), w, ch, c.color, 1.0), clip);
    }
    // Text, then its lines.
    let mut covered: Vec<bool> = Vec::new();
    for (r, cells) in &rows {
        let y = row_y(*r);
        // Runs of cells the font draws as ligatures (the `font_ligatures` setting), shaped as one.
        covered.clear();
        if glyphs.ligatures() {
            covered.resize(cells.len(), false);
            let cursor_col = frame.cursor.filter(|c| *r == c.row as i32).map(|c| c.col as usize);
            ligature_runs(cells, cursor_col, on, glyphs, |start, len, placed, fg| {
                for p in placed {
                    let s = p.sprite;
                    let q = Quad {
                        rect: [(ox + start as i32 * cw + p.x) as f32, (y + p.y) as f32, s.rect[2] as f32, s.rect[3] as f32],
                        uv: [s.rect[0] as f32, s.rect[1] as f32, s.rect[2] as f32, s.rect[3] as f32],
                        color: rgba(fg, 1.0),
                        kind: if s.color { Kind::Image } else { Kind::Mask },
                        param: 0.0,
                    };
                    push_clipped(out, q, clip);
                }
                covered[start..start + len].iter_mut().for_each(|c| *c = true);
            });
        }
        for (col, cell) in cells.iter().enumerate() {
            let x = ox + col as i32 * cw;
            let a = cell.attrs;
            if a.has(Attrs::WIDE_TAIL) {
                continue;
            }
            if covered.get(col).copied().unwrap_or(false) {
                // Drawn with its run; the cell's lines are still its own.
                lines(out, &m, x, y, cw, a, cell.underline_color, cell.fg, clip);
                continue;
            }
            let hidden_by_blink = a.has(Attrs::BLINK) && !on;
            let mut fg = cell.fg;
            if let Some(c) = cursor
                && c.shape == CursorShape::Block
                && !preedit
                && *r == c.row as i32
                && col as u16 == c.col
            {
                fg = c.text_color;
            }
            let mut chars = cell.text.chars();
            let drawn = match (chars.next(), chars.next()) {
                (Some(c), None) if !hidden_by_blink => crate::boxes::shapes(c, cw, ch, m.thickness as i32),
                _ => None,
            };
            if let Some(rects) = drawn {
                for (bx, by, bw, bh, alpha) in rects {
                    push_clipped(out, Quad::solid(x + bx, y + by, bw, bh, fg, alpha), clip);
                }
            } else if !cell.text.is_empty() && !hidden_by_blink {
                let cols = if a.has(Attrs::WIDE) { 2 } else { 1 };
                for p in glyphs.cluster(&cell.text, a.has(Attrs::BOLD), a.has(Attrs::ITALIC), cols) {
                    let s = p.sprite;
                    let q = Quad {
                        rect: [(x + p.x) as f32, (y + p.y) as f32, s.rect[2] as f32, s.rect[3] as f32],
                        uv: [s.rect[0] as f32, s.rect[1] as f32, s.rect[2] as f32, s.rect[3] as f32],
                        color: rgba(fg, 1.0),
                        kind: if s.color { Kind::Image } else { Kind::Mask },
                        param: 0.0,
                    };
                    push_clipped(out, q, clip);
                }
            }
            let w = if a.has(Attrs::WIDE) { 2 * cw } else { cw };
            lines(out, &m, x, y, w, a, cell.underline_color, fg, clip);
        }
    }
    // Link cells the program marked carry a thin underline when not otherwise underlined.
    for (r, cells) in &rows {
        let y = row_y(*r);
        for (col, cell) in cells.iter().enumerate() {
            if cell.link > 0 && cell.attrs.underline() == 0 {
                // The pointer's link is underlined in full, whoever marked it; the ones the program marked, thinly.
                let hovered = cell.link == view.hover_link;
                if hovered || frame.links.get(cell.link as usize - 1).is_some_and(|l| l.explicit) {
                    let t = m.thickness as i32;
                    let alpha = if hovered { 1.0 } else { 0.6 };
                    push_clipped(out, Quad::solid(ox + col as i32 * cw, y + m.underline_y, cw, t, cell.fg, alpha), clip);
                }
            }
        }
    }
    // The input method's text, over the cursor's cell, underlined, on the theme's colours.
    if let (true, Some(c)) = (preedit, frame.cursor) {
        let y = row_y(c.row as i32);
        let mut x = ox + c.col as i32 * cw;
        for g in unicode_cells(&frame.preedit) {
            let cols = if g.1 { 2 } else { 1 };
            out.push(Quad::solid(x, y, cols * cw, ch, frame.selection, 1.0));
            for p in glyphs.cluster(&g.0, false, false, cols as u8) {
                let s = p.sprite;
                out.push(Quad {
                    rect: [(x + p.x) as f32, (y + p.y) as f32, s.rect[2] as f32, s.rect[3] as f32],
                    uv: [s.rect[0] as f32, s.rect[1] as f32, s.rect[2] as f32, s.rect[3] as f32],
                    color: rgba(frame.fg, 1.0),
                    kind: if s.color { Kind::Image } else { Kind::Mask },
                    param: 0.0,
                });
            }
            out.push(Quad::solid(x, y + m.underline_y, cols * cw, m.thickness as i32, frame.fg, 1.0));
            x += cols * cw;
        }
    }
    // The other cursor shapes, over the text.
    if let Some(c) = cursor.filter(|_| !preedit) {
        let (x, y) = (ox + c.col as i32 * cw, row_y(c.row as i32));
        let w = if c.wide { 2 * cw } else { cw };
        let t = (m.thickness as i32).max((view.scale * 1.5).round() as i32).max(1);
        match c.shape {
            CursorShape::Block => {}
            CursorShape::Bar => push_clipped(out, Quad::solid(x, y, t, ch, c.color, 1.0), clip),
            CursorShape::Underline => push_clipped(out, Quad::solid(x, y + ch - t, w, t, c.color, 1.0), clip),
            CursorShape::Hollow => push_clipped(
                out,
                Quad { rect: [x as f32, y as f32, w as f32, ch as f32], uv: [0.0; 4], color: rgba(c.color, 1.0), kind: Kind::Ring, param: t as f32 },
                clip,
            ),
        }
    }
    // Selection handles: a knob under the first cell's left edge and the last cell's right edge.
    let knob = (11.0 * view.scale).round() as i32;
    for (end, mark) in [(false, frame.marks.start), (true, frame.marks.end)] {
        if let Some((c, r)) = mark {
            let x = ox + (c as i32 + end as i32) * cw;
            let y = row_y(r as i32);
            let stem = (2.0 * view.scale).round().max(1.0) as i32;
            out.push(Quad::solid(x - stem / 2, y, stem, ch, frame.fg.mix(frame.selection, 0.25), 1.0));
            out.push(Quad {
                rect: [(x - knob / 2) as f32, (y + ch) as f32, knob as f32, knob as f32],
                uv: [0.0; 4],
                color: rgba(frame.fg.mix(frame.selection, 0.25), 1.0),
                kind: Kind::Disc,
                param: 0.0,
            });
        }
    }
    // The scroll indicator: a thin bar at the right edge, while scrolling or scrolled back.
    let s = frame.scroll;
    let alpha = if frame.mode(modes::SCROLLED) || view.scrollbar { view.indicator.max(0.35) } else { view.indicator };
    if alpha > 0.0 && s.total > s.len && s.len > 0 {
        let track = (frame.rows as i32 * ch).max(1);
        let w = (3.0 * view.scale).round().max(2.0) as i32;
        let h = ((s.len as f64 / s.total as f64) * track as f64).round().max(w as f64 * 4.0) as i32;
        let y = oy + ((s.offset as f64 / (s.total - s.len) as f64) * (track - h) as f64).round() as i32;
        let x = view.width as i32 - w - (2.0 * view.scale).round() as i32;
        out.push(Quad::solid(x, y, w, h, frame.fg, 0.45 * alpha.min(1.0)));
    }
}

/// The longest run shaped as one: a longer line of symbols is cut here.
const MAX_RUN: usize = 64;

/// Finds the runs of a row that the font shapes into ligatures and hands each
/// to `draw(first cell, cells, glyphs, colour)`. A run is cells in a row that
/// hold one ASCII character each and share colours, weight and slant, as a
/// terminal does it: a change of background (a selection too), of colour or
/// of style, a blank, a hidden blinking cell, or the cursor's cell ends a
/// run, so the cursor and the selection's edges show each character on its own.
fn ligature_runs(
    cells: &[FrameCell],
    cursor_col: Option<usize>,
    blink_on: bool,
    glyphs: &mut Glyphs,
    mut draw: impl FnMut(usize, usize, &[crate::glyphs::Placed], Rgb),
) {
    let key = |cell: &FrameCell| (cell.fg, cell.bg, cell.attrs.has(Attrs::BOLD), cell.attrs.has(Attrs::ITALIC));
    let eligible = |col: usize, cell: &FrameCell| {
        let a = cell.attrs;
        let mut chars = cell.text.chars();
        matches!((chars.next(), chars.next()), (Some(c), None) if c.is_ascii_graphic())
            && !a.has(Attrs::WIDE)
            && !a.has(Attrs::WIDE_TAIL)
            && !(a.has(Attrs::BLINK) && !blink_on)
            && cursor_col != Some(col)
    };
    let mut text = String::new();
    let mut col = 0;
    while col < cells.len() {
        if !eligible(col, &cells[col]) {
            col += 1;
            continue;
        }
        let start = col;
        let k = key(&cells[col]);
        text.clear();
        while col < cells.len() && col - start < MAX_RUN && eligible(col, &cells[col]) && key(&cells[col]) == k {
            text.push_str(&cells[col].text);
            col += 1;
        }
        if col - start >= 2
            && let Some(placed) = glyphs.run(&text, k.2, k.3)
        {
            draw(start, col - start, &placed, k.0);
        }
    }
}

/// Underline, double, curly, dotted, dashed, strikethrough and overline.
#[allow(clippy::too_many_arguments)]
fn lines(out: &mut Vec<Quad>, m: &CellMetrics, x: i32, y: i32, w: i32, a: Attrs, ul: Rgb, fg: Rgb, clip: (i32, i32)) {
    let t = m.thickness as i32;
    let uy = y + m.underline_y;
    let line = |kind: Kind, y: i32, h: i32| Quad {
        rect: [x as f32, y as f32, w as f32, h as f32],
        uv: [0.0; 4],
        color: rgba(ul, 1.0),
        kind,
        param: t as f32,
    };
    match a.underline() {
        0 => {}
        1 => push_clipped(out, Quad::solid(x, uy, w, t, ul, 1.0), clip),
        2 => {
            push_clipped(out, Quad::solid(x, uy - t, w, t, ul, 1.0), clip);
            push_clipped(out, Quad::solid(x, (uy + t).min(y + m.cell_h as i32 - t), w, t, ul, 1.0), clip);
        }
        3 => push_clipped(out, line(Kind::Curly, uy - t, (3 * t).max(3)), clip),
        4 => push_clipped(out, line(Kind::Dotted, uy, t), clip),
        _ => push_clipped(out, line(Kind::Dashed, uy, t), clip),
    }
    if a.has(Attrs::STRIKE) {
        push_clipped(out, Quad::solid(x, y + m.strike_y, w, t, fg, 1.0), clip);
    }
    if a.has(Attrs::OVERLINE) {
        push_clipped(out, Quad::solid(x, y, w, t, fg, 1.0), clip);
    }
}

/// Clips a quad's rows to `clip` (a smooth scroll's partial rows), adjusting its atlas rectangle.
fn push_clipped(out: &mut Vec<Quad>, mut q: Quad, (top, bottom): (i32, i32)) {
    let (y, h) = (q.rect[1], q.rect[3]);
    let (t, b) = (top as f32, bottom as f32);
    if y >= b || y + h <= t {
        return;
    }
    let cut_top = (t - y).max(0.0);
    let cut_bottom = (y + h - b).max(0.0);
    if cut_top > 0.0 || cut_bottom > 0.0 {
        if matches!(q.kind, Kind::Curly | Kind::Dotted | Kind::Dashed | Kind::Ring | Kind::Disc) {
            // Patterns are drawn whole or not at all.
            if cut_top > 0.0 || cut_bottom > 0.0 {
                return;
            }
        }
        q.rect[1] += cut_top;
        q.rect[3] -= cut_top + cut_bottom;
        if matches!(q.kind, Kind::Mask | Kind::Image) {
            q.uv[1] += cut_top;
            q.uv[3] -= cut_top + cut_bottom;
        }
    }
    out.push(q);
}

/// The preedit's characters with whether each takes two cells.
fn unicode_cells(s: &str) -> Vec<(String, bool)> {
    s.chars()
        .map(|c| {
            let u = c as u32;
            let wide = (0x1100..=0x115F).contains(&u)
                || (0x2E80..=0xA4CF).contains(&u)
                || (0xAC00..=0xD7A3).contains(&u)
                || (0xF900..=0xFAFF).contains(&u)
                || (0xFF00..=0xFF60).contains(&u)
                || (0x1F300..=0x1FAFF).contains(&u);
            (c.to_string(), wide)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::Fonts;
    use regina_frame::{FrameCursor, Rgb};

    fn glyphs() -> Glyphs {
        Glyphs::new(Box::leak(Box::new(Fonts::bundled())), 26.0)
    }

    fn view() -> View {
        View { width: 400, height: 100, origin: (0, 0), shift: 0, now_ms: 100.0, focused: true, indicator: 0.0, hover_link: 0, scrollbar: false, scale: 2.0 }
    }

    fn text_quads(q: &[Quad]) -> Vec<&Quad> {
        q.iter().filter(|q| q.kind == Kind::Mask).collect()
    }

    #[test]
    fn text_under_a_block_cursor_takes_the_cursors_text_colour() {
        let mut f = Frame::blank(4, 1, Rgb::new(200, 200, 200), Rgb::new(10, 10, 10));
        f.cells[1].text = "x".into();
        let text_color = Rgb::new(1, 2, 3);
        f.cursor = Some(FrameCursor { col: 1, row: 0, shape: CursorShape::Block, color: Rgb::new(250, 250, 0), text_color, blinking: false, wide: false });
        let mut g = glyphs();
        let mut out = Vec::new();
        build(&f, &mut g, &view(), &mut out);
        let t = text_quads(&out);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].color, rgba(text_color, 1.0));
        // A bar cursor leaves the text its own colour.
        f.cursor.as_mut().unwrap().shape = CursorShape::Bar;
        build(&f, &mut g, &view(), &mut out);
        assert_eq!(text_quads(&out)[0].color, rgba(Rgb::new(200, 200, 200), 1.0));
    }

    #[test]
    fn the_link_under_the_pointer_is_underlined_whoever_marked_it() {
        let mut f = Frame::blank(6, 1, Rgb::new(200, 200, 200), Rgb::new(10, 10, 10));
        for c in 1..4 {
            f.cells[c].text = "u".into();
            f.cells[c].link = 1;
            f.cells[c].attrs.set(Attrs::LINK, true);
        }
        // A link found in the text (not marked by the program): no line until the pointer is on it.
        f.links.push(regina_frame::Link { uri: "https://x.example".into(), explicit: false });
        let mut g = glyphs();
        let m = g.metrics();
        let underline = |q: &[Quad]| q.iter().filter(|q| q.kind == Kind::Solid && q.rect[1] == m.underline_y as f32).count();
        let mut out = Vec::new();
        build(&f, &mut g, &view(), &mut out);
        assert_eq!(underline(&out), 0);
        let mut v = view();
        v.hover_link = 1;
        build(&f, &mut g, &v, &mut out);
        assert_eq!(underline(&out), 3, "one line per cell of the link");
        // Another link's cells are left alone.
        v.hover_link = 2;
        build(&f, &mut g, &v, &mut out);
        assert_eq!(underline(&out), 0);
    }

    #[test]
    fn the_scroll_thumb_stays_when_the_setting_asks_and_the_scrollback_is_not_all_in_view() {
        let mut f = Frame::blank(4, 2, Rgb::new(200, 200, 200), Rgb::new(10, 10, 10));
        f.scroll = regina_frame::ScrollInfo { total: 100, offset: 0, len: 2 };
        let mut g = glyphs();
        let thumb = |q: &[Quad]| q.iter().filter(|q| q.kind == Kind::Solid && q.rect[0] > 380.0).count();
        let mut out = Vec::new();
        build(&f, &mut g, &view(), &mut out);
        assert_eq!(thumb(&out), 0, "idle and not asked for: no thumb");
        let mut v = view();
        v.scrollbar = true;
        build(&f, &mut g, &v, &mut out);
        assert_eq!(thumb(&out), 1);
        f.scroll.total = 2;
        build(&f, &mut g, &v, &mut out);
        assert_eq!(thumb(&out), 0, "nothing to scroll to");
    }

    #[test]
    fn blinking_text_and_cursors_follow_the_clock() {
        let mut f = Frame::blank(4, 1, Rgb::new(200, 200, 200), Rgb::new(10, 10, 10));
        f.cells[0].text = "b".into();
        f.cells[0].attrs.set(Attrs::BLINK, true);
        f.cursor = Some(FrameCursor { col: 2, row: 0, shape: CursorShape::Bar, color: Rgb::new(250, 250, 0), text_color: Rgb::default(), blinking: true, wide: false });
        let mut g = glyphs();
        let mut out = Vec::new();
        let cursor = |q: &[Quad]| q.iter().filter(|q| q.color == rgba(Rgb::new(250, 250, 0), 1.0)).count();
        let mut v = view();
        build(&f, &mut g, &v, &mut out);
        assert_eq!((text_quads(&out).len(), cursor(&out)), (1, 1), "the on phase");
        v.now_ms = BLINK_MS + 100.0;
        build(&f, &mut g, &v, &mut out);
        assert_eq!((text_quads(&out).len(), cursor(&out)), (0, 0), "the off phase");
        // Unfocused, a blinking cursor stays on.
        v.focused = false;
        build(&f, &mut g, &v, &mut out);
        assert_eq!(cursor(&out), 1);
    }
}

#[cfg(test)]
mod lines_tests {
    use super::*;
    use crate::fonts::Fonts;

    #[test]
    fn strike_and_overline_are_drawn_across_the_cell() {
        let mut f = Frame::blank(3, 1, Rgb::new(200, 200, 200), Rgb::new(10, 10, 10));
        f.cells[0].text = "o".into();
        f.cells[0].attrs.set(Attrs::OVERLINE | Attrs::STRIKE, true);
        let mut g = Glyphs::new(Box::leak(Box::new(Fonts::bundled())), 26.0);
        let m = g.metrics();
        let mut out = Vec::new();
        let v = View { width: 100, height: 60, origin: (0, 0), shift: 0, now_ms: 0.0, focused: true, indicator: 0.0, hover_link: 0, scrollbar: false, scale: 2.0 };
        build(&f, &mut g, &v, &mut out);
        let solid_at = |y: i32| out.iter().any(|q| q.kind == Kind::Solid && q.rect[1] == y as f32 && q.rect[2] == m.cell_w as f32);
        assert!(solid_at(0), "overline at the cell's top");
        assert!(solid_at(m.strike_y), "strikethrough");
    }
}
