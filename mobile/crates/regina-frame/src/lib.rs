//! What the Regina mobile terminal canvas draws, and how it talks back.
//!
//! The app is split the way Exact splits it: the data crate (statically
//! linked into the app) holds the connection and the terminal model
//! (`regina-terminal`), and the canvas is drawn by a GPU module (a separate
//! library Exact loads after first pixel). The two only meet through the
//! plan: the data crate answers a [`Frame`], encoded to one string
//! ([`Frame::encode`]), which the view binds to the canvas, and the canvas
//! posts [`Msg`]s (touches turned into scrolls, selections, mouse reports,
//! its size in cells) to the view's `message=` action, which sends them back
//! to the data crate. Neither side needs libghostty to read the other.
//!
//! - [`frame`]: the resolved picture of the viewport (colours, attributes,
//!   cursor, selection, links, prediction) and its codec.
//! - [`theme`]: the terminal themes, the desktop's presets.
//! - [`msg`]: the canvas's messages and their text form.
//! - [`gesture`]: the canvas's touch recognizer (tap, long press, drag to
//!   scroll with momentum, pinch, two-finger scroll, selection handles).
//! - [`metrics`]: font size to cell size to the grid that fits.
//! - [`select`]: the canvas's own copy of a selection while it is placed, so
//!   the highlight follows the finger in the frame it moves in.
//! - [`viewport`]: the part of a grid larger than the canvas that it shows, and
//!   where that part moves (another screen's grid on a phone, COMPAT W7a).

#![deny(missing_docs)]

pub mod frame;
pub mod gesture;
pub mod metrics;
pub mod msg;
pub mod perf;
pub mod select;
pub mod theme;
pub mod viewport;

pub use frame::{Abs, Attrs, CursorShape, Frame, FrameCell, FrameCursor, Link, ScrollInfo, SelectionMarks};
pub use msg::Msg;
pub use theme::Theme;

/// A colour as 8-bit RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// A colour from its three channels.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Rgb { r, g, b }
    }

    /// From `0xrrggbb`.
    pub const fn hex24(v: u32) -> Self {
        Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
    }

    /// `#rrggbb`.
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// `#rrggbb` (or `rrggbb`) back to a colour.
    pub fn parse(s: &str) -> Option<Rgb> {
        let h = s.trim().trim_start_matches('#');
        (h.len() == 6).then(|| u32::from_str_radix(h, 16).ok().map(Rgb::hex24)).flatten()
    }

    /// `self` moved toward `other` by `t` (0 = self, 1 = other), per channel.
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8;
        Rgb { r: m(self.r, other.r), g: m(self.g, other.g), b: m(self.b, other.b) }
    }

    /// WCAG relative luminance, 0 (black) to 1 (white).
    pub fn luminance(self) -> f32 {
        let lin = |c: u8| {
            let c = c as f32 / 255.0;
            if c <= 0.039_28 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// The WCAG contrast ratio between two colours, 1 to 21.
    pub fn contrast(self, other: Rgb) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_parse_mix_and_contrast() {
        assert_eq!(Rgb::parse("#17191d"), Some(Rgb::hex24(0x17191d)));
        assert_eq!(Rgb::parse("17191d"), Some(Rgb::new(0x17, 0x19, 0x1d)));
        assert_eq!(Rgb::parse("#1719"), None);
        assert_eq!(Rgb::hex24(0x102030).hex(), "#102030");
        assert_eq!(Rgb::new(0, 0, 0).mix(Rgb::new(255, 255, 255), 0.5), Rgb::new(128, 128, 128));
        let c = Rgb::new(0, 0, 0).contrast(Rgb::new(255, 255, 255));
        assert!((c - 21.0).abs() < 0.01, "{c}");
        assert!((Rgb::new(9, 9, 9).contrast(Rgb::new(9, 9, 9)) - 1.0).abs() < 1e-6);
    }
}
