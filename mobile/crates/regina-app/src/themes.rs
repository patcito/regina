//! Terminal themes: the palette a terminal and its thumbnails are drawn in.
//! Independent of the app's light or dark interface (DESIGN.md: the terminal
//! screen is always full bleed in its own colours).

use crate::screen::Color;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalTheme {
    pub id: &'static str,
    pub name: &'static str,
    /// A light theme (dark text on a light ground).
    pub light: bool,
    pub bg: String,
    pub fg: String,
    pub dim: String,
    pub cursor: String,
    pub selection: String,
    pub palette: [String; 16],
}

impl TerminalTheme {
    pub fn resolve(&self, color: Color, foreground: bool) -> String {
        match color {
            Color::Default => {
                if foreground {
                    self.fg.clone()
                } else {
                    self.bg.clone()
                }
            }
            Color::Palette(i) => self.palette[(i as usize) % 16].clone(),
            Color::Rgb(rgb) => format!("#{rgb:06x}"),
        }
    }
}

struct Raw {
    id: &'static str,
    name: &'static str,
    light: bool,
    bg: &'static str,
    fg: &'static str,
    dim: &'static str,
    cursor: &'static str,
    selection: &'static str,
    palette: [&'static str; 16],
}

// The two Regina themes are this project's own; the others are the published
// palettes of well-known open themes, under their usual names.
const RAW: &[Raw] = &[
    Raw {
        id: "regina-dark",
        name: "Regina Dark",
        light: false,
        bg: "#101114",
        fg: "#e4e4e8",
        dim: "#8a8a93",
        cursor: "#f2f2f5",
        selection: "#3a3d4a",
        palette: [
            "#1c1d22", "#f0616d", "#5fcf80", "#e8c15c", "#6aa6f8", "#c58af9", "#4fd2d2", "#d8d8de", "#555862",
            "#ff8089", "#7fe49c", "#f5d37c", "#8fbcff", "#d6a6ff", "#7ae6e6", "#ffffff",
        ],
    },
    Raw {
        id: "regina-light",
        name: "Regina Light",
        light: true,
        bg: "#fbfbfc",
        fg: "#1d1e22",
        dim: "#7b7c84",
        cursor: "#1d1e22",
        selection: "#cfe0ff",
        palette: [
            "#1d1e22", "#c8323f", "#2a8a46", "#9a6b00", "#2558c4", "#8a3cc4", "#16858a", "#c9c9cf", "#6b6c74",
            "#e04452", "#33a355", "#b98300", "#3a6fe0", "#a052e0", "#1fa3a8", "#f2f2f5",
        ],
    },
    Raw {
        id: "solarized-dark",
        name: "Solarized Dark",
        light: false,
        bg: "#002b36",
        fg: "#839496",
        dim: "#586e75",
        cursor: "#93a1a1",
        selection: "#073642",
        palette: [
            "#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5", "#002b36",
            "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3",
        ],
    },
    Raw {
        id: "solarized-light",
        name: "Solarized Light",
        light: true,
        bg: "#fdf6e3",
        fg: "#657b83",
        dim: "#93a1a1",
        cursor: "#586e75",
        selection: "#eee8d5",
        palette: [
            "#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5", "#002b36",
            "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3",
        ],
    },
    Raw {
        id: "gruvbox-dark",
        name: "Gruvbox Dark",
        light: false,
        bg: "#282828",
        fg: "#ebdbb2",
        dim: "#928374",
        cursor: "#ebdbb2",
        selection: "#504945",
        palette: [
            "#282828", "#cc241d", "#98971a", "#d79921", "#458588", "#b16286", "#689d6a", "#a89984", "#928374",
            "#fb4934", "#b8bb26", "#fabd2f", "#83a598", "#d3869b", "#8ec07c", "#ebdbb2",
        ],
    },
    Raw {
        id: "gruvbox-light",
        name: "Gruvbox Light",
        light: true,
        bg: "#fbf1c7",
        fg: "#3c3836",
        dim: "#928374",
        cursor: "#3c3836",
        selection: "#d5c4a1",
        palette: [
            "#fbf1c7", "#cc241d", "#98971a", "#d79921", "#458588", "#b16286", "#689d6a", "#7c6f64", "#928374",
            "#9d0006", "#79740e", "#b57614", "#076678", "#8f3f71", "#427b58", "#3c3836",
        ],
    },
    Raw {
        id: "nord",
        name: "Nord",
        light: false,
        bg: "#2e3440",
        fg: "#d8dee9",
        dim: "#7b88a1",
        cursor: "#d8dee9",
        selection: "#434c5e",
        palette: [
            "#3b4252", "#bf616a", "#a3be8c", "#ebcb8b", "#81a1c1", "#b48ead", "#88c0d0", "#e5e9f0", "#4c566a",
            "#bf616a", "#a3be8c", "#ebcb8b", "#81a1c1", "#b48ead", "#8fbcbb", "#eceff4",
        ],
    },
    Raw {
        id: "dracula",
        name: "Dracula",
        light: false,
        bg: "#282a36",
        fg: "#f8f8f2",
        dim: "#6272a4",
        cursor: "#f8f8f2",
        selection: "#44475a",
        palette: [
            "#21222c", "#ff5555", "#50fa7b", "#f1fa8c", "#bd93f9", "#ff79c6", "#8be9fd", "#f8f8f2", "#6272a4",
            "#ff6e6e", "#69ff94", "#ffffa5", "#d6acff", "#ff92df", "#a4ffff", "#ffffff",
        ],
    },
    Raw {
        id: "tokyo-night",
        name: "Tokyo Night",
        light: false,
        bg: "#1a1b26",
        fg: "#c0caf5",
        dim: "#565f89",
        cursor: "#c0caf5",
        selection: "#33467c",
        palette: [
            "#15161e", "#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7", "#7dcfff", "#a9b1d6", "#414868",
            "#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7", "#7dcfff", "#c0caf5",
        ],
    },
    Raw {
        id: "one-light",
        name: "One Light",
        light: true,
        bg: "#fafafa",
        fg: "#383a42",
        dim: "#a0a1a7",
        cursor: "#526fff",
        selection: "#e5e5e6",
        palette: [
            "#383a42", "#e45649", "#50a14f", "#c18401", "#4078f2", "#a626a4", "#0184bc", "#a0a1a7", "#696c77",
            "#e45649", "#50a14f", "#c18401", "#4078f2", "#a626a4", "#0184bc", "#fafafa",
        ],
    },
];

/// The default theme's id.
pub const DEFAULT: &str = "regina-dark";

fn build(raw: &Raw) -> TerminalTheme {
    TerminalTheme {
        id: raw.id,
        name: raw.name,
        light: raw.light,
        bg: raw.bg.into(),
        fg: raw.fg.into(),
        dim: raw.dim.into(),
        cursor: raw.cursor.into(),
        selection: raw.selection.into(),
        palette: raw.palette.map(String::from),
    }
}

/// Every theme, in the order the Themes screen lists them.
pub fn all() -> Vec<TerminalTheme> {
    RAW.iter().map(build).collect()
}

/// The theme with `id`, or the default for an unknown one (a kept setting from
/// a build that had a theme this one lacks).
pub fn by_id(id: &str) -> TerminalTheme {
    RAW.iter().find(|r| r.id == id).or_else(|| RAW.iter().find(|r| r.id == DEFAULT)).map(build).expect("default theme")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_hex(s: &str) -> bool {
        s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
    }

    #[test]
    fn every_theme_is_well_formed_and_unique() {
        let all = all();
        assert!(all.len() >= 8);
        assert!(all.iter().any(|t| t.light) && all.iter().any(|t| !t.light), "light and dark themes");
        let mut ids: Vec<_> = all.iter().map(|t| t.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len(), "ids are unique");
        for t in &all {
            for c in [&t.bg, &t.fg, &t.dim, &t.cursor, &t.selection].into_iter().chain(t.palette.iter()) {
                assert!(valid_hex(c), "{}: {c}", t.id);
            }
            assert_ne!(t.bg, t.fg, "{}: text must differ from its ground", t.id);
        }
    }

    #[test]
    fn unknown_ids_fall_back_and_colours_resolve() {
        assert_eq!(by_id("no-such-theme").id, DEFAULT);
        let t = by_id("nord");
        assert_eq!(t.resolve(Color::Default, true), "#d8dee9");
        assert_eq!(t.resolve(Color::Default, false), "#2e3440");
        assert_eq!(t.resolve(Color::Palette(17), true), t.palette[1]);
        assert_eq!(t.resolve(Color::Rgb(0x0a0b0c), true), "#0a0b0c");
    }
}

/// What the Themes page previews: a short session using every ANSI colour.
pub fn preview_screen() -> crate::screen::Screen {
    use crate::screen::Run;
    let lines = vec![
        vec![Run::fg("~/regina ", 4).bold(), Run::fg("main ", 5), Run::fg("❯ ", 2), Run::plain("git diff --stat")],
        vec![Run::plain(" core/src/quic/client.rs | "), Run::plain("12 "), Run::fg("++++++++", 2), Run::fg("----", 1)],
        vec![Run::plain(" mobile/DESIGN.md        |  4 "), Run::fg("+++", 2), Run::fg("-", 1)],
        vec![Run::plain(" 2 files changed").dim()],
        vec![Run::fg("~/regina ", 4).bold(), Run::fg("main ", 5), Run::fg("❯ ", 2), Run::plain("cargo test")],
        vec![Run::fg("   Compiling ", 2).bold(), Run::plain("regina-app v0.0.0")],
        vec![Run::plain("test result: "), Run::fg("ok", 2), Run::plain(". 33 passed; "), Run::fg("0 failed", 1)],
        vec![Run::fg("warning", 3).bold(), Run::plain(": unused variable "), Run::fg("`tick`", 6)],
        (0..8).map(|i| Run::plain("  ").on(i)).collect(),
        (8..16).map(|i| Run::plain("  ").on(i)).collect(),
        vec![Run::fg("~/regina ", 4).bold(), Run::fg("main ", 5), Run::fg("❯ ", 2)],
    ];
    crate::screen::Screen { cols: 48, rows: lines.len() as u16, cursor: Some((17, 10)), lines }
}
