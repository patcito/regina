//! Terminal lines with SGR styles (`Terminal::styled_text`) as an HTML
//! fragment. Every character the program printed is escaped; only styles
//! become markup, and only as fixed inline CSS (no links, no classes).

/// A color as SGR names it: a palette index or RGB.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Color {
    Index(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Default, PartialEq, Debug)]
struct Style {
    bold: bool,
    faint: bool,
    italic: bool,
    /// 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
    underline: u8,
    inverse: bool,
    invisible: bool,
    strike: bool,
    overline: bool,
    fg: Option<Color>,
    bg: Option<Color>,
}

impl Style {
    /// One SGR sequence's parameters: `;` between parameters, `:` within one.
    fn apply(&mut self, params: &str) {
        let groups: Vec<Vec<u16>> =
            params.split(';').map(|g| g.split(':').map(|n| n.parse().unwrap_or(0)).collect()).collect();
        let mut i = 0;
        while i < groups.len() {
            let g = &groups[i];
            match g[0] {
                0 => *self = Style::default(),
                1 => self.bold = true,
                2 => self.faint = true,
                3 => self.italic = true,
                4 => self.underline = g.get(1).map_or(1, |k| (*k).min(5) as u8),
                7 => self.inverse = true,
                8 => self.invisible = true,
                9 => self.strike = true,
                21 => self.underline = 2,
                22 => (self.bold, self.faint) = (false, false),
                23 => self.italic = false,
                24 => self.underline = 0,
                27 => self.inverse = false,
                28 => self.invisible = false,
                29 => self.strike = false,
                53 => self.overline = true,
                55 => self.overline = false,
                n @ 30..=37 => self.fg = Some(Color::Index((n - 30) as u8)),
                n @ 90..=97 => self.fg = Some(Color::Index((n - 90 + 8) as u8)),
                39 => self.fg = None,
                n @ 40..=47 => self.bg = Some(Color::Index((n - 40) as u8)),
                n @ 100..=107 => self.bg = Some(Color::Index((n - 100 + 8) as u8)),
                49 => self.bg = None,
                n @ (38 | 48 | 58) => {
                    // `38:5:n` in one group, or `38;5;n` across the next ones.
                    let (color, used) = if g.len() > 1 { (color(&g[1..]), 0) } else { extended(&groups[i + 1..]) };
                    i += used;
                    match n {
                        38 => self.fg = color,
                        48 => self.bg = color,
                        _ => {} // underline color: not shown
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn css(&self) -> String {
        let (mut fg, mut bg) = (self.fg.map(hex), self.bg.map(hex));
        if self.inverse {
            // The page's own colors stand in for the terminal's defaults.
            (fg, bg) = (bg.or(Some("Canvas".into())), fg.or(Some("CanvasText".into())));
        }
        let mut css = String::new();
        if let Some(fg) = fg {
            css.push_str(&format!("color:{fg};"));
        }
        if let Some(bg) = bg {
            css.push_str(&format!("background-color:{bg};"));
        }
        if self.bold {
            css.push_str("font-weight:bold;");
        }
        if self.faint {
            css.push_str("opacity:0.6;");
        }
        if self.italic {
            css.push_str("font-style:italic;");
        }
        let lines: Vec<&str> =
            [(self.underline > 0, "underline"), (self.strike, "line-through"), (self.overline, "overline")]
                .into_iter()
                .filter_map(|(on, name)| on.then_some(name))
                .collect();
        if !lines.is_empty() {
            css.push_str(&format!("text-decoration-line:{};", lines.join(" ")));
        }
        if let Some(kind) = [None, None, Some("double"), Some("wavy"), Some("dotted"), Some("dashed")]
            .get(self.underline as usize)
            .copied()
            .flatten()
        {
            css.push_str(&format!("text-decoration-style:{kind};"));
        }
        if self.invisible {
            css.push_str("visibility:hidden;");
        }
        css
    }
}

/// `5;n` or `2;r;g;b` (an optional colorspace id before r is skipped in the colon form).
fn color(rest: &[u16]) -> Option<Color> {
    let byte = |i: usize| rest.get(i).map(|v| (*v).min(255) as u8);
    match rest.first() {
        Some(5) => byte(1).map(Color::Index),
        Some(2) if rest.len() >= 5 => Some(Color::Rgb(byte(2)?, byte(3)?, byte(4)?)),
        Some(2) => Some(Color::Rgb(byte(1)?, byte(2)?, byte(3)?)),
        _ => None,
    }
}

/// The semicolon form: the color and how many groups it took.
fn extended(next: &[Vec<u16>]) -> (Option<Color>, usize) {
    let first = |i: usize| next.get(i).map(|g| g[0]);
    match first(0) {
        Some(5) => (first(1).map(|n| Color::Index(n.min(255) as u8)), 2),
        Some(2) => {
            let rgb = (first(1), first(2), first(3));
            match rgb {
                (Some(r), Some(g), Some(b)) => {
                    (Some(Color::Rgb(r.min(255) as u8, g.min(255) as u8, b.min(255) as u8)), 4)
                }
                _ => (None, next.len()),
            }
        }
        _ => (None, 0),
    }
}

/// A color as CSS: palette indexes by the usual xterm palette.
fn hex(c: Color) -> String {
    const BASE: [(u8, u8, u8); 16] = [
        (0x00, 0x00, 0x00),
        (0xcd, 0x00, 0x00),
        (0x00, 0xcd, 0x00),
        (0xcd, 0xcd, 0x00),
        (0x00, 0x00, 0xee),
        (0xcd, 0x00, 0xcd),
        (0x00, 0xcd, 0xcd),
        (0xe5, 0xe5, 0xe5),
        (0x7f, 0x7f, 0x7f),
        (0xff, 0x00, 0x00),
        (0x00, 0xff, 0x00),
        (0xff, 0xff, 0x00),
        (0x5c, 0x5c, 0xff),
        (0xff, 0x00, 0xff),
        (0x00, 0xff, 0xff),
        (0xff, 0xff, 0xff),
    ];
    let (r, g, b) = match c {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Index(i @ 0..16) => BASE[i as usize],
        Color::Index(i @ 16..232) => {
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            let i = i - 16;
            (level(i / 36), level(i / 6 % 6), level(i % 6))
        }
        Color::Index(i) => {
            let v = 8 + (i - 232) * 10;
            (v, v, v)
        }
    };
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn escape(c: char, out: &mut String) {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\'' => out.push_str("&#39;"),
        '\n' | '\t' => out.push(c),
        c if c.is_control() => {} // nothing a screen holds; never passed through
        c => out.push(c),
    }
}

/// Styled lines as `<pre>…</pre>`, each style run a `<span style>`. Escape
/// sequences other than SGR are dropped.
pub fn from_styled(text: &str) -> String {
    let mut out = String::from("<pre style=\"font-family:monospace;white-space:pre\">");
    let (mut style, mut open) = (Style::default(), String::new());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.next() {
                // CSI: parameters, then one final byte.
                Some('[') => {
                    let mut params = String::new();
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            if c == 'm' {
                                style.apply(&params);
                            }
                            break;
                        }
                        params.push(c);
                    }
                }
                // OSC, DCS, APC, PM, SOS: a string up to BEL or ST.
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {} // a two-byte escape
            }
            continue;
        }
        let css = if c == '\n' { String::new() } else { style.css() };
        if css != open {
            if !open.is_empty() {
                out.push_str("</span>");
            }
            if !css.is_empty() {
                out.push_str(&format!("<span style=\"{css}\">"));
            }
            open = css;
        }
        escape(c, &mut out);
    }
    if !open.is_empty() {
        out.push_str("</span>");
    }
    out.push_str("</pre>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_text_is_always_escaped_and_styles_become_spans() {
        let html = from_styled("\x1b[0m\x1b[1m\x1b[38;5;1m<b>&'x'\x1b[0m plain\n\x1b[0m\x1b[48;2;1;2;3m\"q\"\x1b[0m");
        assert_eq!(
            html,
            "<pre style=\"font-family:monospace;white-space:pre\">\
             <span style=\"color:#cd0000;font-weight:bold;\">&lt;b&gt;&amp;&#39;x&#39;</span> plain\n\
             <span style=\"background-color:#010203;\">&quot;q&quot;</span></pre>"
        );
    }

    #[test]
    fn markup_can_never_be_smuggled_in() {
        // Control characters and non-SGR sequences are dropped, never copied.
        let html = from_styled("a\x1b]8;;javascript:alert(1)\x1b\\b\x07\x1b[2Jc</pre><script>");
        assert_eq!(html, "<pre style=\"font-family:monospace;white-space:pre\">abc&lt;/pre&gt;&lt;script&gt;</pre>");
        for (sgr, css) in [
            ("4:3", "text-decoration-line:underline;text-decoration-style:wavy;"),
            ("7", "color:Canvas;background-color:CanvasText;"),
            ("38:2:0:255:0:0", "color:#ff0000;"),
            ("38;5;196", "color:#ff0000;"),
            ("38;5;232", "color:#080808;"),
            ("9;53", "text-decoration-line:line-through overline;"),
        ] {
            let mut s = Style::default();
            s.apply(sgr);
            assert_eq!(s.css(), css, "{sgr}");
        }
    }
}
