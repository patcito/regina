//! The app's own colours (the sidebar, the tab bar, Settings, menus, dialogs), taken from the terminal theme
//! picked in Settings > Themes: a light theme makes the app light, a dark one dark, and the app's grounds, text,
//! lines and accent are the theme's background, foreground and palette, mixed.
//!
//! Every text colour is checked against every ground it is drawn on (WCAG 2's contrast ratio): body text and
//! secondary text at 4.5:1, the faintest hints at 3:1, the accent at 3:1 as a control. A mix that falls short
//! is moved toward the theme's foreground until it reaches the floor, and the foreground itself, when the
//! theme's own pair is too weak, is replaced by black or white.

use crate::themes::TerminalTheme;

/// The floor for text: body and secondary text.
pub const TEXT_FLOOR: f64 = 4.5;
/// The floor for hints, separators' labels and the accent as a control (WCAG's non-text contrast).
pub const UI_FLOOR: f64 = 3.0;

/// The app's colours for one theme, as `#rrggbb`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chrome {
    /// `light` or `dark`: what Exact's scheme is set to (the platform's own controls follow it).
    pub scheme: &'static str,
    /// The window's ground (the theme's background).
    pub bg: String,
    /// A raised ground: dialogs, menus, the settings cards, the sidebar's selected row.
    pub raised: String,
    /// Text (the theme's foreground, or black or white where that is too weak).
    pub fg: String,
    /// Secondary text.
    pub muted: String,
    /// Hints and the least text.
    pub faint: String,
    /// Separators and edges.
    pub border: String,
    /// A pressed or hovered control's fill, a chip.
    pub fill: String,
    /// The row the keyboard or the pointer holds.
    pub selected: String,
    /// The tint: links, focus rings, filled buttons.
    pub accent: String,
    /// Text on the accent.
    pub on_accent: String,
    /// Errors and destructive actions.
    pub danger: String,
}

/// `#rrggbb` as linear-free 0..255 channels (anything else is black).
pub fn rgb(s: &str) -> (u8, u8, u8) {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 {
        return (0, 0, 0);
    }
    let n = u32::from_str_radix(h, 16).unwrap_or(0);
    ((n >> 16) as u8, (n >> 8) as u8, n as u8)
}

fn hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// WCAG 2's relative luminance.
pub fn luminance(s: &str) -> f64 {
    let (r, g, b) = rgb(s);
    let lin = |c: u8| {
        let c = c as f64 / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG 2's contrast ratio of two colours (1 to 21).
pub fn contrast(a: &str, b: &str) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// `a` with `t` (0 to 1) of `b` mixed in, in sRGB.
pub fn mix(a: &str, b: &str, t: f64) -> String {
    let (a, b) = (rgb(a), rgb(b));
    let m = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t).round().clamp(0.0, 255.0) as u8;
    hex((m(a.0, b.0), m(a.1, b.1), m(a.2, b.2)))
}

/// `c` moved toward `toward` in small steps until it reaches `floor` against every ground, else `toward`.
fn lift(c: &str, toward: &str, grounds: &[&str], floor: f64) -> String {
    let ok = |c: &str| grounds.iter().all(|g| contrast(c, g) >= floor);
    let mut t = 0.0;
    let mut out = c.to_string();
    while !ok(&out) {
        t += 0.05;
        if t >= 1.0 {
            return toward.to_string();
        }
        out = mix(c, toward, t);
    }
    out
}

/// The app's colours for `theme`.
pub fn of(theme: &TerminalTheme) -> Chrome {
    let light = theme.light;
    let bg = theme.bg.clone();
    let ink = if light { "#000000" } else { "#ffffff" };
    let raised = mix(&bg, &theme.fg, if light { 0.05 } else { 0.08 });
    let grounds = [bg.as_str(), raised.as_str()];
    // Text: the theme's foreground, unless it is too weak on the app's grounds.
    let fg = lift(&theme.fg, ink, &grounds, TEXT_FLOOR);
    let muted = lift(&mix(&fg, &bg, 0.32), &fg, &grounds, TEXT_FLOOR);
    let faint = lift(&mix(&fg, &bg, 0.5), &fg, &grounds, UI_FLOOR);
    let border = mix(&bg, &fg, if light { 0.14 } else { 0.16 });
    let fill = mix(&bg, &fg, if light { 0.08 } else { 0.10 });
    // The accent: the theme's blue, else its other bright hues, the first that stands out as a control.
    let p = &theme.palette;
    let candidates = [&p[4], &p[12], &p[6], &p[14], &p[5], &p[13], &p[2], &p[10], &theme.cursor];
    let accent = candidates
        .iter()
        .map(|c| c.as_str())
        .find(|c| grounds.iter().all(|g| contrast(c, g) >= UI_FLOOR))
        .map(String::from)
        .unwrap_or_else(|| lift(&p[4], &fg, &grounds, UI_FLOOR));
    let on_accent = if contrast("#ffffff", &accent) >= contrast("#000000", &accent) { "#ffffff" } else { "#000000" }.to_string();
    let selected = mix(&bg, &accent, if light { 0.16 } else { 0.24 });
    let danger = [&p[1], &p[9]]
        .iter()
        .map(|c| c.as_str())
        .find(|c| grounds.iter().all(|g| contrast(c, g) >= UI_FLOOR))
        .map(String::from)
        .unwrap_or_else(|| lift(&p[1], &fg, &grounds, UI_FLOOR));
    Chrome { scheme: if light { "light" } else { "dark" }, bg, raised, fg, muted, faint, border, fill, selected, accent, on_accent, danger }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_contrast_ratio_is_wcags() {
        assert!((contrast("#000000", "#ffffff") - 21.0).abs() < 1e-9);
        assert!((contrast("#777777", "#777777") - 1.0).abs() < 1e-9);
        assert!((contrast("#767676", "#ffffff") - 4.54).abs() < 0.01);
    }

    #[test]
    fn a_light_theme_makes_a_light_app_and_a_dark_one_a_dark_app_from_its_own_colours() {
        let paper = crate::themes::by_id("paper");
        let c = of(&paper);
        assert_eq!(c.scheme, "light");
        assert_eq!(c.bg, paper.bg);
        assert!(luminance(&c.bg) > 0.5);
        let nord = crate::themes::by_id("nord");
        let c = of(&nord);
        assert_eq!(c.scheme, "dark");
        assert_eq!(c.bg, "#2e3440");
        assert_eq!(c.fg, nord.fg, "a strong pair is the theme's own");
        assert_eq!(c.accent, nord.palette[4], "the theme's blue");
    }

    /// Every bundled theme: every text colour on every ground the app draws it on, and the accent.
    #[test]
    fn every_bundled_theme_gives_readable_pairs() {
        // The built-in themes and the theme files the app writes to themes/ (atom-one-dark, win98).
        let mut all = crate::themes::all();
        for (name, text) in crate::theme_files::SHIPPED {
            all.push(crate::theme_files::parse(name, text).expect("a shipped theme file parses"));
        }
        assert!(all.len() >= 10);
        for t in &all {
            let c = of(t);
            assert_eq!(c.scheme == "light", t.light, "{}", t.id);
            for g in [&c.bg, &c.raised] {
                for (name, ink, floor) in [("fg", &c.fg, TEXT_FLOOR), ("muted", &c.muted, TEXT_FLOOR), ("faint", &c.faint, UI_FLOOR), ("accent", &c.accent, UI_FLOOR), ("danger", &c.danger, UI_FLOOR)] {
                    let r = contrast(ink, g);
                    assert!(r >= floor, "{}: {name} {ink} on {g} is {r:.2}:1, under {floor}", t.id);
                }
            }
            assert!(contrast(&c.on_accent, &c.accent) >= TEXT_FLOOR - 0.1, "{}: text on the accent", t.id);
            for s in [&c.bg, &c.raised, &c.fg, &c.muted, &c.faint, &c.border, &c.fill, &c.selected, &c.accent, &c.on_accent, &c.danger] {
                assert!(s.len() == 7 && s.starts_with('#'), "{}: {s}", t.id);
            }
        }
    }

    #[test]
    fn a_weak_theme_pair_falls_back_toward_black_or_white() {
        let mut t = crate::themes::by_id("nord");
        t.fg = "#3b4252".into(); // barely lighter than its ground
        let c = of(&t);
        assert!(contrast(&c.fg, &c.bg) >= TEXT_FLOOR);
        assert!(contrast(&c.muted, &c.raised) >= TEXT_FLOOR);
    }
}
