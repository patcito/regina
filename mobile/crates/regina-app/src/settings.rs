//! Settings: their bounds, the values a kept setting is clamped to, and the
//! index behind Settings' search field. The values themselves live in the
//! view's persisted state (Exact `persist`, UserDefaults on iOS); the screens
//! hand the ones the data side needs to it as arguments.

mod bounds;

use bounds::clamp_scrollback;
pub use bounds::SCROLLBACK;
use serde::Serialize;

/// The terminal's settings, as the terminal canvas takes them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TerminalSettings {
    pub font_family: String,
    pub font_size: f64,
    pub line_height: f64,
    /// `block`, `bar` or `underline`.
    pub cursor_shape: String,
    pub cursor_blink: bool,
    pub scrollback_lines: u32,
    pub bell_haptic: bool,
    pub echo_prediction: bool,
    pub prediction_underline: bool,
    pub theme: String,
}

pub const FONT_FAMILIES: &[&str] = &["System Mono", "JetBrains Mono", "Geist Mono", "Fira Code", "Iosevka", "Menlo"];

/// Whether `name` can be a font family: any installed font may be named (the canvas keeps the bundled font for one it does
/// not find), but not an empty name, a long one or one with control characters.
pub fn plausible_family(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n.chars().count() <= 100 && !n.chars().any(char::is_control)
}
pub const CURSOR_SHAPES: &[&str] = &["block", "bar", "underline"];
pub const FONT_SIZE: (f64, f64) = (8.0, 28.0);
pub const LINE_HEIGHT: (f64, f64) = (1.0, 1.6);

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            font_family: FONT_FAMILIES[0].into(),
            font_size: 13.0,
            line_height: 1.2,
            cursor_shape: "block".into(),
            cursor_blink: true,
            scrollback_lines: 10_000,
            bell_haptic: true,
            echo_prediction: true,
            prediction_underline: false,
            theme: crate::themes::DEFAULT.into(),
        }
    }
}

impl TerminalSettings {
    /// A kept or typed value brought into range: an unknown name takes the
    /// default, a number its nearest bound.
    pub fn clamped(mut self) -> Self {
        let d = Self::default();
        if !plausible_family(&self.font_family) {
            self.font_family = d.font_family;
        }
        if !CURSOR_SHAPES.contains(&self.cursor_shape.as_str()) {
            self.cursor_shape = d.cursor_shape;
        }
        self.font_size = if self.font_size.is_finite() {
            self.font_size.clamp(FONT_SIZE.0, FONT_SIZE.1).round()
        } else {
            d.font_size
        };
        self.line_height = if self.line_height.is_finite() {
            (self.line_height.clamp(LINE_HEIGHT.0, LINE_HEIGHT.1) * 10.0).round() / 10.0
        } else {
            d.line_height
        };
        self.scrollback_lines = clamp_scrollback(self.scrollback_lines);
        self.theme = crate::themes::by_id(&self.theme).id.to_string();
        self
    }
}

/// One searchable setting: where it lives and the words that find it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingEntry {
    pub id: &'static str,
    pub title: &'static str,
    /// The settings page it is on, which is the route the result opens.
    pub page: &'static str,
    pub page_title: &'static str,
    pub keywords: &'static str,
}

const fn e(
    id: &'static str,
    title: &'static str,
    page: &'static str,
    page_title: &'static str,
    keywords: &'static str,
) -> SettingEntry {
    SettingEntry { id, title, page, page_title, keywords }
}

/// Every setting, in the order the pages show them.
pub const INDEX: &[SettingEntry] = &[
    e("haptics", "Haptics", "general", "General", "vibration feedback taps"),
    e("notify", "Notifications", "general", "General", "alerts blocked done banner"),
    e("reconnect", "Reconnect Automatically", "general", "General", "connection resume network"),
    e("confirm-close", "Confirm Before Closing", "general", "General", "close session ask"),
    e("sounds", "Attention Sounds", "general", "General", "sound audio chime blocked done mp3 bell file"),
    e("core", "This Computer's Core", "general", "General", "regina-core install update start rgn local daemon"),
    e("updates", "Updates", "general", "General", "release version available aur new"),
    e("network-mode", "Network Mode", "network", "Network", "headscale tailscale network vpn mesh embedded system"),
    e("headscale", "Embedded Headscale", "network", "Network", "headscale tailscale network vpn mesh control server auth key embedded"),
    e("machines", "Machines", "machines", "Machines", "ssh add remote rgn host reach"),
    e("hosts", "Remote Hosts", "hosts", "Remote Hosts", "servers pair connect machines qr manual"),
    e("appearance", "Appearance", "interface", "Interface", "light dark auto mode system"),
    e("theme", "Terminal Theme", "themes", "Themes", "colors palette solarized gruvbox nord dracula light dark"),
    e("font", "Font", "terminal", "Terminal", "family typeface monospace"),
    e("font-size", "Font Size", "terminal", "Terminal", "text points zoom"),
    e("line-height", "Line Height", "terminal", "Terminal", "spacing leading"),
    e("cursor", "Cursor Shape", "terminal", "Terminal", "block bar underline caret"),
    e("cursor-blink", "Blinking Cursor", "terminal", "Terminal", "blink caret"),
    e("scrollback", "Scrollback Lines", "terminal", "Terminal", "history buffer lines"),
    e("bell", "Bell Haptic", "terminal", "Terminal", "beep bell vibrate"),
    e("copy-on-select", "Copy on Select", "terminal", "Terminal", "clipboard mouse selection copy release"),
    e("clipboard-write", "Programs May Copy Text", "terminal", "Terminal", "clipboard osc 52 copy write ssh"),
    e("scrollbar", "Scrollbar", "terminal", "Terminal", "scroll thumb position pane"),
    e("padding", "Padding", "terminal", "Terminal", "margin space edge gutter"),
    e("contrast", "Minimum Contrast", "terminal", "Terminal", "readable colours ratio accessibility"),
    e("scroll-speed", "Scroll Speed", "terminal", "Terminal", "wheel trackpad multiplier fast slow"),
    e("cell-width", "Cell Width", "terminal", "Terminal", "character spacing letter width stretch"),
    e("prediction", "Echo Prediction", "terminal", "Terminal", "latency predict typing local echo"),
    e("prediction-underline", "Underline Predictions", "terminal", "Terminal", "predicted text underline"),
    e("accessory", "Accessory Bar", "keyboard", "Keyboard", "keys esc tab ctrl arrows extra row"),
    e("accessory-keys", "Accessory Keys", "keyboard", "Keyboard", "layout customize function keys pipe tilde"),
    e("ctrl", "Ctrl Key", "keyboard", "Keyboard", "control sticky modifier"),
    e("alt", "Option as Alt", "keyboard", "Keyboard", "meta alt option escape modifier"),
    e("key-haptics", "Key Haptics", "keyboard", "Keyboard", "vibration keys feedback"),
    e("demo", "Demo Mode", "developer", "Developer", "mock simulated sample hosts"),
    e("logs", "Connection Log", "developer", "Developer", "logs events debug"),
    e("diagnostics", "Connection Diagnostics", "developer", "Developer", "quic tcp fallback rtt transport udp"),
    e("export", "Export Diagnostics", "developer", "Developer", "share report support"),
    e("version", "Version", "about", "About", "build release"),
    e("licenses", "Licenses", "about", "About", "open source acknowledgements"),
];

/// The settings whose title, page or keywords hold every word of `query`.
pub fn search(query: &str) -> Vec<&'static SettingEntry> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    if words.is_empty() {
        return vec![];
    }
    INDEX
        .iter()
        .filter(|s| {
            let hay = format!("{} {} {}", s.title, s.page_title, s.keywords).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamping_keeps_values_in_range() {
        let s = TerminalSettings {
            font_family: "Bad\u{7}Font".into(),
            font_size: 99.0,
            line_height: 0.2,
            cursor_shape: "heart".into(),
            scrollback_lines: 5,
            theme: "gone".into(),
            ..Default::default()
        }
        .clamped();
        assert_eq!(s.font_family, "System Mono");
        assert_eq!(s.font_size, 28.0);
        assert_eq!(s.line_height, 1.0);
        assert_eq!(s.cursor_shape, "block");
        assert_eq!(s.scrollback_lines, 500);
        assert_eq!(s.theme, crate::themes::DEFAULT);
        let n = TerminalSettings { font_size: f64::NAN, line_height: 1.26, ..Default::default() }.clamped();
        assert_eq!(n.font_size, 13.0);
        assert_eq!(n.line_height, 1.3);
    }

    #[test]
    fn search_matches_every_word_anywhere() {
        let ids = |q: &str| search(q).iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(ids("quic"), vec!["diagnostics"]);
        assert_eq!(ids("FONT size"), vec!["font-size"]);
        assert!(ids("dark").contains(&"appearance") && ids("dark").contains(&"theme"));
        assert!(ids("").is_empty());
        assert!(ids("zzz").is_empty());
        // Every page an entry names is a page the settings screen has.
        for s in INDEX {
            assert!(
                ["general", "network", "hosts", "machines", "interface", "themes", "terminal", "keyboard", "developer", "about"]
                    .contains(&s.page),
                "{}",
                s.id
            );
        }
    }

    #[test]
    fn search_finds_headscale_and_tailscale_network_settings() {
        let ids = |q: &str| search(q).iter().map(|s| (s.id, s.page)).collect::<Vec<_>>();
        for q in ["headscale", "tailscale", "vpn", "mesh", "embedded"] {
            let hits = ids(q);
            assert!(
                hits.iter().any(|(id, page)| *id == "headscale" && *page == "network"),
                "query {q:?} did not match headscale on network page: {hits:?}"
            );
        }
        for q in ["control server", "auth key"] {
            let hits = ids(q);
            assert_eq!(hits, vec![("headscale", "network")], "query {q:?}");
        }
    }
}
