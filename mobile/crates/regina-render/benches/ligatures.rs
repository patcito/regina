//! What ligatures cost: the quads of a 200 x 60 screen of source code, warm
//! (every glyph and run cached), with ligatures off and on, and cold (the
//! first frame, which shapes every distinct run).
//!
//!   cargo bench --manifest-path mobile/crates/regina-render/Cargo.toml --bench ligatures

use std::time::Instant;

use regina_render::{Renderer, View, fonts::Fonts};
use regina_terminal::{RecordingLink, Settings, StreamEvent, TerminalSession};

const CODE: &[&str] = &[
    "\x1b[35mfn\x1b[0m \x1b[33mparse\x1b[0m(input: &str) -> Result<Vec<Token>, Error> {",
    "    \x1b[35mlet\x1b[0m \x1b[35mmut\x1b[0m out = Vec::new();   \x1b[90m// tokens so far\x1b[0m",
    "    \x1b[35mfor\x1b[0m (i, c) \x1b[35min\x1b[0m input.chars().enumerate() {",
    "        \x1b[35mif\x1b[0m c != '\\n' && i >= 2 || c == '=' { out.push(Token::new(c, i)); }",
    "        \x1b[35mmatch\x1b[0m next { Some(n) => n.value <= limit, None => return Err(Error::Eof), }",
    "    }   \x1b[90m/* a block comment that goes on, with => arrows and -> too */\x1b[0m",
    "    <div className=\"row\" onClick={() => setOpen(!open)}>{items.map((x) => x.name)}</div>",
    "    if (a === b || a !== c) { total += x * 2; total -= y; count++; } // www.example.com/a?b=1",
];

fn main() {
    let fonts: &'static Fonts = Box::leak(Box::new(Fonts::bundled()));
    let (cols, rows, scale) = (200u16, 60u16, 2.0);
    let mut s = TerminalSession::new(cols, rows, RecordingLink::new(true), Settings::default()).unwrap();
    let mut screen = Vec::new();
    for r in 0..rows as usize {
        screen.extend(format!("\x1b[{};1H\x1b[0m{}", r + 1, CODE[r % CODE.len()]).as_bytes());
    }
    s.ingest(StreamEvent::Data(screen), Instant::now());
    let f = s.frame();
    println!("200 x 60 screen of code, quads only, ms");
    for (label, on) in [("ligatures off", false), ("ligatures on ", true)] {
        let mut r = Renderer::new(fonts, 13.0, scale);
        r.glyphs.set_ligatures(on);
        let m = r.glyphs.metrics();
        let (w, h) = (cols as u32 * m.cell_w + 24, rows as u32 * m.cell_h + 24);
        let view = View { width: w, height: h, origin: (12, 12), shift: 0, now_ms: 0.0, focused: true, indicator: 0.0, hover_link: 0, scrollbar: false, scale };
        let t = Instant::now();
        let quads = r.build(&f, &view).len();
        let cold = t.elapsed().as_secs_f64() * 1e3;
        let mut v: Vec<f64> = (0..100)
            .map(|_| {
                let t = Instant::now();
                r.build(&f, &view);
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("{label}: cold {cold:.2}   warm median {:.2}  p95 {:.2}   ({quads} quads)", v[50], v[95]);
    }
}
