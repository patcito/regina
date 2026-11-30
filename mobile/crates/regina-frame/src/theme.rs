//! Terminal themes: the desktop app's presets (app/src/settings.rs
//! `GRAPHITE`, `INK`, `MOSS`, `PAPER`) and its shipped `atom-one-dark`
//! (app/defaults/themes), with the same colours, so a session looks the same
//! on the phone as on the desk. The desktop picks `graphite` for a dark
//! appearance and `paper` for a light one (`DEFAULT_DARK`, `DEFAULT_LIGHT`);
//! [`Theme::for_appearance`] does the same.
//!
//! As on the desktop, a theme sets the default foreground, background and
//! cursor and the first 16 palette entries; entries 16 to 255 are xterm's
//! colour cube and grey ramp ([`xterm_palette`]).

use crate::Rgb;

/// A terminal theme.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    /// Its name, as the desktop's settings call it.
    pub name: &'static str,
    /// The default background.
    pub bg: Rgb,
    /// The default foreground.
    pub fg: Rgb,
    /// The selection's background.
    pub selection: Rgb,
    /// The cursor.
    pub cursor: Rgb,
    /// ANSI colours 0 to 15.
    pub ansi: [Rgb; 16],
    /// The lowest contrast ratio text may have against its background (1 = off,
    /// the desktop's default `minimum_contrast`).
    pub minimum_contrast: f32,
}

const fn rgbs(v: [u32; 16]) -> [Rgb; 16] {
    let mut out = [Rgb::new(0, 0, 0); 16];
    let mut i = 0;
    while i < 16 {
        out[i] = Rgb::hex24(v[i]);
        i += 1;
    }
    out
}

/// The desktop's dark default.
pub const GRAPHITE: Theme = Theme {
    name: "graphite",
    bg: Rgb::hex24(0x17191d),
    fg: Rgb::hex24(0xd2d4d9),
    selection: Rgb::hex24(0x394454),
    cursor: Rgb::hex24(0xd2d4d9),
    ansi: rgbs([
        0x45484f, 0xdc8c95, 0xa6bd91, 0xd8be87, 0x96b2d7, 0xb5a2ce, 0x8cbdc3, 0xd2d4d9, 0x818793, 0xf0a5ad, 0xbad5a2,
        0xead2a1, 0xb0cbef, 0xcbb7e6, 0xa4d5db, 0xf0f0f2,
    ]),
    minimum_contrast: 1.0,
};

/// Blue-black.
pub const INK: Theme = Theme {
    name: "ink",
    bg: Rgb::hex24(0x111720),
    fg: Rgb::hex24(0xcdd6e4),
    selection: Rgb::hex24(0x344861),
    cursor: Rgb::hex24(0xcdd6e4),
    ansi: rgbs([
        0x414b5a, 0xe58c9a, 0x89c5aa, 0xd9be82, 0x91b6ee, 0xb9a0e2, 0x85c4d0, 0xcdd6e4, 0x7f91a7, 0xf5a5b2, 0xa5dec3,
        0xedd39c, 0xaccbfa, 0xd0b7f4, 0xa0dce5, 0xf0f5fc,
    ]),
    minimum_contrast: 1.0,
};

/// Green-black.
pub const MOSS: Theme = Theme {
    name: "moss",
    bg: Rgb::hex24(0x151c19),
    fg: Rgb::hex24(0xcdd7ce),
    selection: Rgb::hex24(0x354a40),
    cursor: Rgb::hex24(0xcdd7ce),
    ansi: rgbs([
        0x435248, 0xdf978d, 0xa0c4a2, 0xd4bc8b, 0x99b9cd, 0xbba4c8, 0x8bbdb5, 0xcdd7ce, 0x82968a, 0xf1afa3, 0xb8dab9,
        0xe9d2a5, 0xb1d0e2, 0xd1bddc, 0xa4d6ca, 0xeff5ee,
    ]),
    minimum_contrast: 1.0,
};

/// The desktop's light default: white paper, dark ink, every ANSI colour
/// readable on white.
pub const PAPER: Theme = Theme {
    name: "paper",
    bg: Rgb::hex24(0xffffff),
    fg: Rgb::hex24(0x25272c),
    selection: Rgb::hex24(0xcfdcf5),
    cursor: Rgb::hex24(0x25272c),
    ansi: rgbs([
        0x25272c, 0xc62a2a, 0x1a7f37, 0x8f5d00, 0x1f62d0, 0x7a45c8, 0x0f6f74, 0x5f6068, 0x7b7e87, 0xd1242f, 0x1f883d,
        0x9a6700, 0x0969da, 0x8250df, 0x1b7c83, 0x111214,
    ]),
    minimum_contrast: 1.0,
};

/// The desktop's shipped `atom-one-dark.json`.
pub const ATOM_ONE_DARK: Theme = Theme {
    name: "atom-one-dark",
    bg: Rgb::hex24(0x21252b),
    fg: Rgb::hex24(0xabb2bf),
    selection: Rgb::hex24(0x323844),
    cursor: Rgb::hex24(0xabb2bf),
    ansi: rgbs([
        0x454c59, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf, 0x767676, 0xe06c75, 0x98c379,
        0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf,
    ]),
    minimum_contrast: 1.0,
};

/// Every theme, presets first (the desktop's order), then the shipped ones.
pub const ALL: [&Theme; 5] = [&GRAPHITE, &INK, &MOSS, &PAPER, &ATOM_ONE_DARK];

impl Theme {
    /// The theme called `name`.
    pub fn named(name: &str) -> Option<&'static Theme> {
        ALL.into_iter().find(|t| t.name == name)
    }

    /// The desktop's default for a light or dark appearance.
    pub fn for_appearance(dark: bool) -> &'static Theme {
        if dark { &GRAPHITE } else { &PAPER }
    }

    /// Its background is light (the desktop's `is_light`).
    pub fn is_light(&self) -> bool {
        let ch = |c: u8| c as f32 / 255.0;
        0.2126 * ch(self.bg.r) + 0.7152 * ch(self.bg.g) + 0.0722 * ch(self.bg.b) > 0.5
    }

    /// The 256-colour palette: this theme's 16, then xterm's.
    pub fn palette(&self) -> [Rgb; 256] {
        let mut p = xterm_palette();
        p[..16].copy_from_slice(&self.ansi);
        p
    }

    /// `fg` moved just far enough from `bg` to reach [`Theme::minimum_contrast`].
    pub fn contrasted(&self, fg: Rgb, bg: Rgb) -> Rgb {
        if self.minimum_contrast <= 1.0 || fg.contrast(bg) >= self.minimum_contrast {
            return fg;
        }
        let toward = if bg.luminance() > 0.5 { Rgb::new(0, 0, 0) } else { Rgb::new(255, 255, 255) };
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..16 {
            let mid = (lo + hi) / 2.0;
            if fg.mix(toward, mid).contrast(bg) >= self.minimum_contrast { hi = mid } else { lo = mid }
        }
        fg.mix(toward, hi)
    }
}

/// xterm's default 256 colours: the 16 ANSI ones, the 6x6x6 cube (levels 0,
/// 95, 135, 175, 215, 255) and 24 greys from 8 to 238.
pub fn xterm_palette() -> [Rgb; 256] {
    const ANSI: [u32; 16] = [
        0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5, 0x7f7f7f, 0xff0000, 0x00ff00,
        0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
    ];
    let mut p = [Rgb::default(); 256];
    for (i, v) in ANSI.iter().enumerate() {
        p[i] = Rgb::hex24(*v);
    }
    let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
    for i in 0..216 {
        p[16 + i] = Rgb::new(level(i / 36), level(i / 6 % 6), level(i % 6));
    }
    for i in 0..24 {
        let g = (8 + i * 10) as u8;
        p[232 + i] = Rgb::new(g, g, g);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The colours are the desktop's: read straight from app/src/settings.rs
    /// and app/defaults/themes, so a desktop change that is not copied here fails.
    #[test]
    fn presets_match_the_desktop_sources() {
        let settings = include_str!("../../../../app/src/settings.rs");
        for t in [&GRAPHITE, &INK, &MOSS, &PAPER] {
            let start = settings.find(&format!("const {}: Palette", t.name.to_uppercase())).expect(t.name);
            let body = &settings[start..start + settings[start..].find("};").unwrap()];
            let hex = |key: &str| {
                let at = body.find(&format!("{key}: 0x")).unwrap_or_else(|| panic!("{}: {key}", t.name)) + key.len() + 4;
                Rgb::hex24(u32::from_str_radix(&body[at..at + 6], 16).unwrap())
            };
            assert_eq!(t.bg, hex("background"), "{}", t.name);
            assert_eq!(t.fg, hex("foreground"), "{}", t.name);
            assert_eq!(t.selection, hex("selection"), "{}", t.name);
            // The desktop's cursor is the theme's, or its foreground (settings.rs `resolve`).
            let marker = "cursor: Some(0x";
            let cursor = body
                .find(marker)
                .map(|at| Rgb::hex24(u32::from_str_radix(&body[at + marker.len()..at + marker.len() + 6], 16).unwrap()))
                .unwrap_or(t.fg);
            assert_eq!(t.cursor, cursor, "{}", t.name);
            let ansi_at = body.find("ansi: [").unwrap() + 7;
            let ansi: Vec<Rgb> = body[ansi_at..body[ansi_at..].find(']').unwrap() + ansi_at]
                .split(',')
                .filter_map(|v| v.trim().strip_prefix("0x"))
                .map(|v| Rgb::hex24(u32::from_str_radix(v, 16).unwrap()))
                .collect();
            assert_eq!(ansi, t.ansi.to_vec(), "{}", t.name);
        }
        let atom = include_str!("../../../../app/defaults/themes/atom-one-dark.json");
        let colours: Vec<Rgb> = atom.split('"').filter_map(Rgb::parse).collect();
        assert_eq!(colours[..4], [ATOM_ONE_DARK.bg, ATOM_ONE_DARK.fg, ATOM_ONE_DARK.selection, ATOM_ONE_DARK.cursor]);
        assert_eq!(colours[4..20], ATOM_ONE_DARK.ansi);
        assert!(settings.contains("DEFAULT_DARK: &str = \"graphite\"") && settings.contains("DEFAULT_LIGHT: &str = \"paper\""));
    }

    #[test]
    fn appearance_light_and_lookup() {
        assert_eq!(Theme::for_appearance(true).name, "graphite");
        assert_eq!(Theme::for_appearance(false).name, "paper");
        assert!(PAPER.is_light() && !GRAPHITE.is_light() && !ATOM_ONE_DARK.is_light());
        assert_eq!(Theme::named("moss").unwrap().bg, MOSS.bg);
        assert!(Theme::named("nope").is_none());
    }

    #[test]
    fn the_palette_is_the_themes_16_then_xterms() {
        let p = GRAPHITE.palette();
        assert_eq!(p[1], GRAPHITE.ansi[1]);
        assert_eq!(p[16], Rgb::new(0, 0, 0));
        assert_eq!(p[208], Rgb::hex24(0xff8700), "xterm orange");
        assert_eq!(p[231], Rgb::new(255, 255, 255));
        assert_eq!(p[232], Rgb::new(8, 8, 8));
        assert_eq!(p[255], Rgb::new(238, 238, 238));
    }

    #[test]
    fn minimum_contrast_moves_only_what_it_must() {
        let mut t = GRAPHITE.clone();
        let (fg, bg) = (Rgb::hex24(0x202226), GRAPHITE.bg);
        assert_eq!(t.contrasted(fg, bg), fg, "off by default");
        t.minimum_contrast = 4.5;
        let moved = t.contrasted(fg, bg);
        assert!(moved.contrast(bg) >= 4.5 && moved.contrast(bg) < 5.0, "{:?}", moved.contrast(bg));
        assert_eq!(t.contrasted(GRAPHITE.fg, bg), GRAPHITE.fg, "already readable");
    }
}
