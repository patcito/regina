//! Small live pictures of a terminal, for the tab overview and the tab
//! previews (`crate::window::overview`). They paint the screen the terminal
//! view already keeps (every tab's terminals stay attached), scaled into any
//! box: the program never hears of a size change, and nothing is attached
//! or detached for them.
use super::*;

/// One terminal's screen, ready to paint small.
#[derive(Clone)]
pub struct Thumb {
    grid: Rc<RefCell<Grid>>,
}

impl TerminalView {
    pub fn thumb(&self) -> Thumb {
        Thumb {
            grid: self.grid.clone(),
        }
    }

    /// Output as if it came from the core, for tests that draw a screen.
    #[cfg(test)]
    pub(crate) fn feed(&self, bytes: &[u8]) {
        self.grid.borrow_mut().vt.write(bytes);
    }
}

/// Below this font size (px), text is drawn as strokes of ink, not glyphs.
const INK_BELOW: f32 = 3.0;

impl Thumb {
    /// Paints the screen as it is now into `bounds`, its cells stretched to fill it.
    pub fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        // Reading a frame here is safe for the full-size view: it keeps a
        // row's drawing by the row's `Rc`, and rows read here are new `Rc`s.
        let frame = self.grid.borrow_mut().vt.frame();
        window.paint_quad(fill(bounds, hsla(frame.bg)));
        let rows = frame.rows.len().max(1);
        let cols = frame.rows.iter().map(|r| r.len()).max().unwrap_or(0).max(1);
        let cell = size(
            bounds.size.width / cols as f32,
            bounds.size.height / rows as f32,
        );
        let at = |x: usize, y: usize| {
            bounds.origin + point(cell.width * x as f32, cell.height * y as f32)
        };
        for (y, row) in frame.rows.iter().enumerate() {
            for (from, to, color) in bg_runs(row) {
                window.paint_quad(fill(
                    Bounds::new(
                        at(from, y),
                        size(cell.width * (to - from) as f32, cell.height),
                    ),
                    color,
                ));
            }
        }
        let font_size = thumb_font_size(cell, window);
        if font_size < INK_BELOW {
            // Too small to read: strokes where the text is, in its colors.
            for (y, row) in frame.rows.iter().enumerate() {
                for (from, to, color) in ink_runs(row) {
                    let top = at(from, y) + point(px(0.0), cell.height * 0.25);
                    window.paint_quad(fill(
                        Bounds::new(
                            top,
                            size(cell.width * (to - from) as f32, cell.height * 0.5),
                        ),
                        color.opacity(0.75),
                    ));
                }
            }
            return;
        }
        let font_size = px(font_size);
        for (y, row) in frame.rows.iter().enumerate() {
            let Some((text, runs, positions)) = row_text(row, cell.width) else {
                continue;
            };
            let line = window
                .text_system()
                .shape_line(text.into(), font_size, &runs, None)
                .with_cell_positions(&positions, cell.width * cols as f32);
            let _ = line.paint(at(0, y), cell.height, TextAlign::Left, None, window, cx);
        }
    }
}

/// The font size whose glyphs fit `cell` (the terminal font's advance and a
/// little line spacing).
fn thumb_font_size(cell: Size<Pixels>, window: &Window) -> f32 {
    let ts = window.text_system();
    let id = ts.resolve_font(&cell_font(false, false));
    let advance = ts
        .advance(id, px(100.0), 'M')
        .map(|a| f32::from(a.width) / 100.0)
        .unwrap_or(0.6)
        .max(0.1);
    fit_font_size(f32::from(cell.width), f32::from(cell.height), advance)
}

/// The largest size at which a glyph `advance` em wide fits `w` and its line fits `h`.
fn fit_font_size(w: f32, h: f32, advance: f32) -> f32 {
    (w / advance).min(h / 1.15).max(0.0)
}

/// A row's backgrounds: runs of one color (cells without their own are left out).
fn bg_runs(row: &[vt::Cell]) -> Vec<(usize, usize, Hsla)> {
    runs(row, |c| c.bg.map(hsla))
}

/// Where a row has text: runs of one color.
fn ink_runs(row: &[vt::Cell]) -> Vec<(usize, usize, Hsla)> {
    runs(row, |c| (!c.text.trim().is_empty()).then(|| cell_color(c)))
}

fn runs(row: &[vt::Cell], color: impl Fn(&vt::Cell) -> Option<Hsla>) -> Vec<(usize, usize, Hsla)> {
    let mut out: Vec<(usize, usize, Hsla)> = Vec::new();
    for (x, c) in row.iter().enumerate() {
        let Some(k) = color(c) else { continue };
        match out.last_mut() {
            Some((_, to, last)) if *to == x && *last == k => *to = x + 1,
            _ => out.push((x, x + 1, k)),
        }
    }
    out
}

/// A row as one line: its text, its style runs, and where each cell's text starts.
type RowText = (String, Vec<TextRun>, Vec<(usize, Pixels)>);

/// A row's text in one line: every cell with text, at its own column, in
/// runs of one style. None for a blank row.
fn row_text(row: &[vt::Cell], cell_width: Pixels) -> Option<RowText> {
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    let mut positions = Vec::new();
    let mut style = None;
    for (x, c) in row.iter().enumerate() {
        if c.text.is_empty() {
            continue;
        }
        positions.push((text.len(), cell_width * x as f32));
        text.push_str(&c.text);
        let now = (cell_color(c), c.bold, c.italic);
        match runs.last_mut() {
            Some(run) if style == Some(now) => run.len += c.text.len(),
            _ => {
                runs.push(TextRun {
                    len: c.text.len(),
                    font: cell_font(c.bold, c.italic),
                    color: now.0,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                });
                style = Some(now);
            }
        }
    }
    (!text.trim().is_empty()).then_some((text, runs, positions))
}

#[cfg(test)]
mod tests {
    use super::{bg_runs, fit_font_size, ink_runs, row_text};
    use crate::vt::{self, Rgb};
    use gpui::px;

    fn cell(text: &str, fg: Rgb, bg: Option<Rgb>) -> vt::Cell {
        vt::Cell {
            text: text.into(),
            fg,
            bg,
            ..Default::default()
        }
    }

    #[test]
    fn runs_merge_neighbours_of_one_color() {
        let (a, b) = (Rgb(1, 2, 3), Rgb(9, 9, 9));
        let row = [
            cell("a", a, Some(b)),
            cell("b", a, Some(b)),
            cell("", a, None),
            cell("c", b, Some(a)),
        ];
        let bg = bg_runs(&row);
        assert_eq!(
            bg.iter().map(|(f, t, _)| (*f, *t)).collect::<Vec<_>>(),
            [(0, 2), (3, 4)]
        );
        let ink = ink_runs(&row);
        assert_eq!(
            ink.iter().map(|(f, t, _)| (*f, *t)).collect::<Vec<_>>(),
            [(0, 2), (3, 4)]
        );
    }

    #[test]
    fn row_text_keeps_columns_and_skips_blanks() {
        let fg = Rgb(200, 200, 200);
        let row = [
            cell("l", fg, None),
            cell("s", fg, None),
            cell("", fg, None),
            cell("x", Rgb(1, 1, 1), None),
        ];
        let (text, runs, positions) = row_text(&row, px(2.0)).unwrap();
        assert_eq!(text, "lsx");
        assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(positions, [(0, px(0.0)), (1, px(2.0)), (2, px(6.0))]);
        assert!(row_text(&[cell("", fg, None), cell(" ", fg, None)], px(2.0)).is_none());
    }

    #[test]
    fn font_size_fits_the_cell_both_ways() {
        // Wide cells: the height decides; narrow ones: the advance does.
        assert!((fit_font_size(10.0, 11.5, 0.6) - 10.0).abs() < 1e-4);
        assert!((fit_font_size(3.0, 20.0, 0.6) - 5.0).abs() < 1e-4);
        assert_eq!(fit_font_size(0.0, 0.0, 0.6), 0.0);
    }
}
