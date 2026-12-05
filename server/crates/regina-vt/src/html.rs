//! `terminal.read` with `format: html`: SGR-styled lines as one `<pre>` with spans.

#[derive(Default, Clone, PartialEq)]
struct Pen {
    fg: Option<String>,
    bg: Option<String>,
    bold: bool,
    italic: bool,
    underline: bool,
}

impl Pen {
    fn style(&self) -> String {
        let mut s = Vec::new();
        if let Some(c) = &self.fg {
            s.push(format!("color:{c}"));
        }
        if let Some(c) = &self.bg {
            s.push(format!("background-color:{c}"));
        }
        if self.bold {
            s.push("font-weight:bold".into());
        }
        if self.italic {
            s.push("font-style:italic".into());
        }
        if self.underline {
            s.push("text-decoration:underline".into());
        }
        s.join(";")
    }
}

const BASE: [&str; 16] = [
    "#000000", "#cd0000", "#00cd00", "#cdcd00", "#0000ee", "#cd00cd", "#00cdcd", "#e5e5e5", "#7f7f7f", "#ff0000",
    "#00ff00", "#ffff00", "#5c5cff", "#ff00ff", "#00ffff", "#ffffff",
];

fn palette(n: u16) -> String {
    match n {
        0..=15 => BASE[n as usize].to_string(),
        16..=231 => {
            let n = n - 16;
            let v = |x: u16| if x == 0 { 0 } else { 55 + x * 40 };
            format!("#{:02x}{:02x}{:02x}", v(n / 36), v((n / 6) % 6), v(n % 6))
        }
        _ => {
            let g = 8 + (n.min(255) - 232) * 10;
            format!("#{g:02x}{g:02x}{g:02x}")
        }
    }
}

fn apply(pen: &mut Pen, params: &str) {
    let ps: Vec<u16> = params.split([';', ':']).map(|p| p.parse().unwrap_or(0)).collect();
    let mut i = 0;
    while i < ps.len() {
        match ps[i] {
            0 => *pen = Pen::default(),
            1 => pen.bold = true,
            3 => pen.italic = true,
            4 => pen.underline = true,
            22 => pen.bold = false,
            23 => pen.italic = false,
            24 => pen.underline = false,
            n @ 30..=37 => pen.fg = Some(palette(n - 30)),
            n @ 90..=97 => pen.fg = Some(palette(n - 90 + 8)),
            39 => pen.fg = None,
            n @ 40..=47 => pen.bg = Some(palette(n - 40)),
            n @ 100..=107 => pen.bg = Some(palette(n - 100 + 8)),
            49 => pen.bg = None,
            n @ (38 | 48) => {
                let c = match ps.get(i + 1) {
                    Some(5) => {
                        i += 2;
                        ps.get(i).map(|n| palette(*n))
                    }
                    Some(2) => {
                        i += 4;
                        Some(format!("#{:02x}{:02x}{:02x}", ps.get(i - 2).unwrap_or(&0), ps.get(i - 1).unwrap_or(&0), ps.get(i).unwrap_or(&0)))
                    }
                    _ => None,
                };
                if n == 38 { pen.fg = c } else { pen.bg = c }
            }
            _ => {}
        }
        i += 1;
    }
}

fn escape(out: &mut String, c: char) {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        c => out.push(c),
    }
}

pub fn from_styled(lines: &[String]) -> String {
    let mut out = String::from("<pre style=\"font-family:monospace;white-space:pre\">");
    for (n, line) in lines.iter().enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let mut pen = Pen::default();
        let mut open = false;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                let mut params = String::new();
                for d in chars.by_ref() {
                    if d == 'm' {
                        break;
                    }
                    params.push(d);
                }
                let before = pen.clone();
                apply(&mut pen, &params);
                if pen != before {
                    if open {
                        out.push_str("</span>");
                        open = false;
                    }
                    let st = pen.style();
                    if !st.is_empty() {
                        out.push_str(&format!("<span style=\"{st}\">"));
                        open = true;
                    }
                }
                continue;
            }
            escape(&mut out, c);
        }
        if open {
            out.push_str("</span>");
        }
    }
    out.push_str("</pre>");
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn spans() {
        let h = super::from_styled(&["\x1b[0mplain \x1b[31mred\x1b[0m <x>".into(), "\x1b[0mtwo".into()]);
        assert_eq!(
            h,
            "<pre style=\"font-family:monospace;white-space:pre\">plain <span style=\"color:#cd0000\">red</span> &lt;x&gt;\ntwo</pre>"
        );
    }
}
