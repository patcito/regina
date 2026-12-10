//! A terminal's screen as plain styled runs: what the switcher's thumbnails and
//! the terminal screen's placeholder draw until Lane B's canvas takes over the
//! terminal screen. Colours are references into the terminal theme, so a theme
//! change recolours every thumbnail.

use serde::{Deserialize, Serialize};

use crate::themes::TerminalTheme;

/// A colour as a program asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Color {
    /// The theme's foreground or background.
    Default,
    /// One of the theme's sixteen ANSI colours.
    Palette(u8),
    /// A direct 24-bit colour, `0xRRGGBB`.
    Rgb(u32),
}

/// Text in one style.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub text: String,
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub underline: bool,
}

impl Run {
    pub fn plain(text: impl Into<String>) -> Self {
        Self { text: text.into(), fg: Color::Default, bg: Color::Default, bold: false, dim: false, underline: false }
    }

    pub fn fg(text: impl Into<String>, palette: u8) -> Self {
        Self { fg: Color::Palette(palette), ..Self::plain(text) }
    }

    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    pub fn dim(mut self) -> Self {
        self.dim = true;
        self
    }

    pub fn on(mut self, palette: u8) -> Self {
        self.bg = Color::Palette(palette);
        self
    }
}

/// A screen: rows of runs, the cursor, and the size the core reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Screen {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<Vec<Run>>,
    /// Column and row of the cursor, when shown.
    pub cursor: Option<(u16, u16)>,
}

impl Screen {
    /// Every line's text, for a search, a copy or a test.
    pub fn text(&self) -> String {
        self.lines.iter().map(|l| l.iter().map(|r| r.text.as_str()).collect::<String>()).collect::<Vec<_>>().join("\n")
    }

    /// The last `n` lines (a thumbnail shows the bottom of the screen, where the prompt is).
    pub fn tail(&self, n: usize) -> &[Vec<Run>] {
        let start = self.lines.len().saturating_sub(n);
        &self.lines[start..]
    }
}

/// A run with its colours resolved against a theme: what the view draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Painted {
    pub col: usize,
    pub text: String,
    pub fg: String,
    pub bg: String,
    pub bold: bool,
    pub underline: bool,
}

/// Resolves one line's runs against `theme`, with the column each starts at.
/// Dim text is drawn at the theme's dim foreground.
pub fn paint_line(line: &[Run], theme: &TerminalTheme) -> Vec<Painted> {
    let mut col = 0;
    line.iter()
        .map(|r| {
            let fg = if r.dim && r.fg == Color::Default { theme.dim.clone() } else { theme.resolve(r.fg, true) };
            let painted = Painted {
                col,
                text: r.text.clone(),
                fg,
                bg: theme.resolve(r.bg, false),
                bold: r.bold,
                underline: r.underline,
            };
            col += r.text.chars().count();
            painted
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::themes;

    #[test]
    fn painting_resolves_theme_colours_and_columns() {
        let theme = themes::by_id("regina-dark");
        let line = vec![Run::fg("ok ", 2).bold(), Run::plain("done"), Run::plain(" x").dim(), Run::fg("!", 1).on(4)];
        let p = paint_line(&line, &theme);
        assert_eq!(p.iter().map(|x| x.col).collect::<Vec<_>>(), vec![0, 3, 7, 9]);
        assert_eq!(p[0].fg, theme.palette[2]);
        assert!(p[0].bold);
        assert_eq!(p[1].fg, theme.fg);
        assert_eq!(p[1].bg, theme.bg);
        assert_eq!(p[2].fg, theme.dim);
        assert_eq!(p[3].bg, theme.palette[4]);
        let light = themes::by_id("regina-light");
        assert_ne!(paint_line(&line, &light)[1].fg, p[1].fg, "a theme change recolours");
    }

    #[test]
    fn tail_and_text() {
        let s = Screen {
            cols: 10,
            rows: 3,
            lines: vec![vec![Run::plain("a")], vec![Run::plain("b"), Run::plain("c")], vec![Run::plain("d")]],
            cursor: None,
        };
        assert_eq!(s.text(), "a\nbc\nd");
        assert_eq!(s.tail(2).len(), 2);
        assert_eq!(s.tail(9).len(), 3);
    }
}
