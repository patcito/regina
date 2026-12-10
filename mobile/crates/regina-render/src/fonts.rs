//! The terminal's fonts: the desktop's own monospace (JetBrains Mono, upright
//! and italic, both variable so bold is the `wght` axis), its Nerd Font
//! symbols, then whatever the phone has for the rest (colour emoji, CJK),
//! found at the system font paths Android and iOS keep them in.

use std::sync::OnceLock;
use swash::{CacheKey, FontRef};

/// JetBrains Mono, as mobile/assets/fonts ships it (OFL-1.1, notices beside it).
static MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Variable.ttf");
static MONO_ITALIC: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Italic-Variable.ttf");
/// The Nerd Font symbols the desktop draws prompts with (MIT).
static SYMBOLS: &[u8] = include_bytes!("../../../assets/fonts/SymbolsNerdFont-Regular.ttf");
/// Geist Mono, the other monospace 0.1.27's desktop shipped (OFL-1.1, OFL-Geist.txt beside it): a person whose
/// settings name it gets it without installing it, as they did there.
static GEIST_MONO: &[u8] = include_bytes!("../../../assets/fonts/GeistMono-Variable.ttf");
static GEIST_MONO_ITALIC: &[u8] = include_bytes!("../../../assets/fonts/GeistMono-Italic-Variable.ttf");

/// The terminal's text weight and its bold weight: 0.1.27's desktop defaults (`font_weight` 500, Medium;
/// `font_weight_bold` 700), on a variable face's `wght` axis.
pub const WEIGHT: f32 = 500.0;
/// See [`WEIGHT`].
pub const WEIGHT_BOLD: f32 = 700.0;

/// Where phones and this build machine keep the fonts for what the bundled
/// ones lack, in the order tried. Missing files are skipped.
pub const SYSTEM_FALLBACKS: &[&str] = &[
    // Android.
    "/system/fonts/NotoColorEmoji.ttf",
    "/system/fonts/NotoColorEmojiFlags.ttf",
    "/system/fonts/NotoSansCJK-Regular.ttc",
    "/system/fonts/NotoSansSymbols-Regular-Subsetted.ttf",
    "/system/fonts/NotoSansSymbols-Regular-Subsetted2.ttf",
    "/system/fonts/DroidSansFallback.ttf",
    "/system/fonts/Roboto-Regular.ttf",
    // iOS.
    "/System/Library/Fonts/CoreAddition/AppleColorEmoji-160px.ttc",
    "/System/Library/Fonts/Core/AppleColorEmoji.ttc",
    "/System/Library/Fonts/CoreAddition/PingFang.ttc",
    "/System/Library/Fonts/LanguageSupport/PingFang.ttc",
    "/System/Library/Fonts/Core/Helvetica.ttc",
    // Linux (the build machine's tests).
    "/usr/share/fonts/noto/NotoColorEmoji.ttf",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
];

/// One font face: its bytes (for the process's life) and a cache key.
#[derive(Clone, Copy)]
pub struct Face {
    /// The face.
    pub font: FontRef<'static>,
    /// A colour font (emoji): drawn as is, not in the text's colour.
    pub color: bool,
}

impl Face {
    fn new(data: &'static [u8], index: usize) -> Option<Face> {
        let font = FontRef::from_index(data, index)?;
        let color = font.table(swash::tag_from_bytes(b"CBDT")).is_some()
            || font.table(swash::tag_from_bytes(b"sbix")).is_some()
            || font.table(swash::tag_from_bytes(b"COLR")).is_some();
        Some(Face { font, color })
    }

    /// The glyph for `c`, if this face has one.
    pub fn glyph(&self, c: char) -> Option<u16> {
        let g = self.font.charmap().map(c);
        (g != 0).then_some(g)
    }

    /// Its cache key.
    pub fn key(&self) -> CacheKey {
        self.font.key
    }
}

/// Which bundled face a cell's attributes pick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    /// Upright.
    Regular,
    /// Italic.
    Italic,
}

/// Every face the terminal draws with.
pub struct Fonts {
    /// JetBrains Mono.
    pub mono: Face,
    /// JetBrains Mono Italic.
    pub italic: Face,
    /// Nerd Font symbols.
    pub symbols: Face,
    /// The system's, in [`SYSTEM_FALLBACKS`] order (every face of a collection).
    pub fallbacks: Vec<Face>,
}

impl Fonts {
    /// The bundled faces and the system fallbacks found on this machine.
    pub fn load() -> Fonts {
        Self::with_fallbacks(SYSTEM_FALLBACKS.iter().filter_map(|p| std::fs::read(p).ok()))
    }

    /// The bundled faces only (deterministic: what the golden tests draw with).
    pub fn bundled() -> Fonts {
        Self::with_fallbacks(std::iter::empty())
    }

    /// The bundled faces and these font files.
    pub fn with_fallbacks(files: impl IntoIterator<Item = Vec<u8>>) -> Fonts {
        let mut fallbacks = Vec::new();
        for bytes in files {
            // A font is kept for the life of the process: faces borrow it.
            let data: &'static [u8] = Box::leak(bytes.into_boxed_slice());
            let count = swash::FontDataRef::new(data).map_or(0, |d| d.len());
            for i in 0..count.min(4) {
                if let Some(f) = Face::new(data, i) {
                    fallbacks.push(f);
                }
            }
        }
        Fonts {
            mono: Face::new(MONO, 0).expect("bundled JetBrains Mono"),
            italic: Face::new(MONO_ITALIC, 0).expect("bundled JetBrains Mono Italic"),
            symbols: Face::new(SYMBOLS, 0).expect("bundled Nerd Font symbols"),
            fallbacks,
        }
    }

    /// The fonts of the family a person picked (settings.json `font_family`): that installed font as the terminal's
    /// upright face (and its italic), the bundled symbols and the system fallbacks as ever. A family that is not
    /// installed, "", "System Mono" and "JetBrains Mono" are [`Fonts::shared`]. Built once per family name.
    pub fn for_family(family: &str) -> &'static Fonts {
        use std::collections::HashMap;
        use std::sync::Mutex;
        static FAMILIES: Mutex<Option<HashMap<String, &'static Fonts>>> = Mutex::new(None);
        let family = family.trim();
        if family.is_empty() {
            return Self::shared();
        }
        let mut map = FAMILIES.lock().unwrap_or_else(|e| e.into_inner());
        let map = map.get_or_insert_with(HashMap::new);
        if let Some(f) = map.get(family) {
            return f;
        }
        let fonts: &'static Fonts = Self::build_family(family).map(|f| &*Box::leak(Box::new(f))).unwrap_or_else(Self::shared);
        map.insert(family.to_string(), fonts);
        fonts
    }

    fn build_family(family: &str) -> Option<Fonts> {
        if family.eq_ignore_ascii_case("Geist Mono") {
            let shared = Self::shared();
            let mono = Face::new(GEIST_MONO, 0)?;
            let italic = Face::new(GEIST_MONO_ITALIC, 0).unwrap_or(mono);
            return Some(Fonts { mono, italic, symbols: shared.symbols, fallbacks: shared.fallbacks.clone() });
        }
        let found = crate::system_fonts::find(family)?;
        let face = |path: &std::path::Path| -> Option<Face> {
            let data: &'static [u8] = Box::leak(std::fs::read(path).ok()?.into_boxed_slice());
            Face::new(data, 0)
        };
        let mono = face(&found.regular)?;
        let italic = found.italic.as_deref().and_then(face).unwrap_or(mono);
        let shared = Self::shared();
        Some(Fonts { mono, italic, symbols: shared.symbols, fallbacks: shared.fallbacks.clone() })
    }

    /// The process's fonts, loaded once.
    pub fn shared() -> &'static Fonts {
        static FONTS: OnceLock<Fonts> = OnceLock::new();
        FONTS.get_or_init(Fonts::load)
    }

    /// The face that draws `c` in `style`: the bundled monospace if it has the
    /// character, then the symbols, then the system's; `None` if nothing does.
    /// An emoji presentation (a colour face that has it) wins over a text one
    /// for characters that default to emoji.
    pub fn face_for(&self, c: char, style: Style, prefer_color: bool) -> Option<(Face, u16)> {
        let primary = match style {
            Style::Regular => self.mono,
            Style::Italic => self.italic,
        };
        if prefer_color && let Some(f) = self.fallbacks.iter().filter(|f| f.color).find_map(|f| Some((*f, f.glyph(c)?))) {
            return Some(f);
        }
        if let Some(g) = primary.glyph(c) {
            return Some((primary, g));
        }
        if let Some(g) = self.mono.glyph(c) {
            return Some((self.mono, g));
        }
        if let Some(g) = self.symbols.glyph(c) {
            return Some((self.symbols, g));
        }
        self.fallbacks.iter().find_map(|f| Some((*f, f.glyph(c)?)))
    }
}

/// Whether a character presents as emoji by default (it then takes the
/// colour font even where a text font has a glyph), or is followed by VS16.
pub fn emoji_presentation(cluster: &str) -> bool {
    let mut chars = cluster.chars();
    let Some(c) = chars.next() else { return false };
    if cluster.contains('\u{FE0F}') || cluster.contains('\u{200D}') {
        return true;
    }
    if cluster.contains('\u{FE0E}') {
        return false;
    }
    let c = c as u32;
    (0x1F300..=0x1FAFF).contains(&c) || (0x1F1E6..=0x1F1FF).contains(&c) || (0x2600..=0x27BF).contains(&c) && c >= 0x2614
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_faces_cover_ascii_box_drawing_and_symbols() {
        let f = Fonts::bundled();
        for c in ('!'..='~').chain("─│┌┐└┘├┤┬┴┼█▀▄░▒▓".chars()) {
            assert!(f.mono.glyph(c).is_some(), "{c:?}");
        }
        assert!(f.italic.glyph('a').is_some());
        // A Nerd Font icon (the folder), which the monospace lacks.
        assert!(f.mono.glyph('\u{f07b}').is_none());
        let (face, _) = f.face_for('\u{f07b}', Style::Regular, false).expect("nerd font glyph");
        assert_eq!(face.key(), f.symbols.key());
        assert!(!f.mono.color && !f.symbols.color);
    }

    #[test]
    fn an_installed_family_is_the_terminals_font_and_the_bundled_one_stays_for_the_rest() {
        let shared = Fonts::shared();
        assert_eq!(Fonts::for_family("").mono.key(), shared.mono.key());
        assert_eq!(Fonts::for_family("JetBrains Mono").mono.key(), shared.mono.key());
        assert_eq!(Fonts::for_family("No Such Family 12345").mono.key(), shared.mono.key(), "not installed: the bundled font");
        let Some(name) = crate::system_fonts::monospace_families().into_iter().find(|n| !n.contains("JetBrains") && !n.contains("Nerd") && crate::system_fonts::find(n).is_some()) else { return };
        let f = Fonts::for_family(&name);
        assert_ne!(f.mono.key(), shared.mono.key(), "{name} is installed and is the upright face");
        assert_eq!(f.symbols.key(), shared.symbols.key(), "the Nerd symbols stay");
        assert!(std::ptr::eq(Fonts::for_family(&name), f), "built once");
        assert!(f.mono.glyph('a').is_some());
    }

    #[test]
    fn geist_mono_is_bundled_as_on_the_desktop() {
        let shared = Fonts::shared();
        let f = Fonts::for_family("Geist Mono");
        assert_ne!(f.mono.key(), shared.mono.key(), "Geist Mono draws without being installed");
        assert_ne!(f.italic.key(), f.mono.key(), "with its own italic");
        assert_eq!(f.symbols.key(), shared.symbols.key(), "the Nerd symbols stay");
        assert!(f.mono.glyph('a').is_some() && f.italic.glyph('a').is_some());
        assert!(f.mono.font.variations().len() > 0, "variable: the weights are its wght axis");
        assert!(std::ptr::eq(Fonts::for_family("geist mono"), Fonts::for_family("geist mono")));
    }

    #[test]
    fn emoji_presentation_follows_selectors() {
        assert!(emoji_presentation("🚀"));
        assert!(emoji_presentation("❤\u{FE0F}"));
        assert!(!emoji_presentation("❤\u{FE0E}"));
        assert!(emoji_presentation("👩\u{200D}💻"));
        assert!(!emoji_presentation("a"));
        assert!(!emoji_presentation(""));
    }

    #[test]
    fn system_fallbacks_load_when_present() {
        let f = Fonts::load();
        if std::path::Path::new("/usr/share/fonts/noto/NotoColorEmoji.ttf").exists() {
            let (face, _) = f.face_for('🚀', Style::Regular, true).expect("an emoji face");
            assert!(face.color, "the emoji comes from the colour font");
        }
    }
}
