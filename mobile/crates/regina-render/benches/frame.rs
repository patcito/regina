//! Full-screen redraw cost on the build machine, stage by stage, for the
//! grid sizes a phone and a tablet show: the terminal model's frame (VT
//! render state to a resolved Frame), its codec (data crate to canvas), the
//! quads (warm atlas), and, for reference only, the CPU composition the
//! tests use (the phone draws the quads on its GPU instead).
//!
//!   cargo bench --manifest-path mobile/crates/regina-render/Cargo.toml
//!
//! Prints the median and the 95th percentile of each stage in milliseconds.

use std::time::Instant;

use regina_frame::metrics::Insets;
use regina_render::{Renderer, View, fonts::Fonts};
use regina_terminal::{RecordingLink, Settings, StreamEvent, TerminalSession};

/// A screen as busy as a terminal gets: every cell written, colours changing
/// every few cells (16, 256 and true colour), bold and underlines, box drawing.
fn busy(cols: u16, rows: u16) -> Vec<u8> {
    let mut out = Vec::new();
    for r in 0..rows {
        out.extend(format!("\x1b[{};1H", r + 1).as_bytes());
        for c in 0..cols {
            let i = r as u32 * cols as u32 + c as u32;
            if c % 7 == 0 {
                match i % 4 {
                    0 => out.extend(format!("\x1b[0;3{}m", i % 8).as_bytes()),
                    1 => out.extend(format!("\x1b[0;1;38;5;{}m", i % 256).as_bytes()),
                    2 => out.extend(format!("\x1b[0;4;38;2;{};{};{}m", i % 256, (i * 7) % 256, (i * 13) % 256).as_bytes()),
                    _ => out.extend(b"\x1b[0;7m"),
                }
            }
            let ch = match i % 11 {
                0 => '│',
                1 => '─',
                _ => (b'!' + (i % 90) as u8) as char,
            };
            out.extend(ch.to_string().as_bytes());
        }
    }
    out.extend(b"\x1b[0m");
    out
}

fn stats(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (v[v.len() / 2], v[(v.len() * 95 / 100).min(v.len() - 1)])
}

fn main() {
    let fonts: &'static Fonts = Box::leak(Box::new(Fonts::bundled()));
    let scale = 3.0;
    println!("stage                      grid       median ms   p95 ms");
    for (cols, rows, label) in [(48u16, 47u16, "phone portrait"), (96, 22, "phone landscape"), (120, 40, "tablet")] {
        let mut s = TerminalSession::new(cols, rows, RecordingLink::new(true), Settings::default()).unwrap();
        let now = Instant::now();
        s.ingest(StreamEvent::Data(busy(cols, rows)), now);
        let mut r = Renderer::new(fonts, 13.0, scale);
        let m = r.glyphs.metrics();
        let (w, h) = (cols as u32 * m.cell_w + 24, rows as u32 * m.cell_h + 24);
        let _ = r.layout(w, h, Insets::all(4.0), scale);
        let view = View { width: w, height: h, origin: (12, 12), shift: 0, now_ms: 0.0, focused: true, indicator: 0.0, hover_link: 0, scrollbar: false, scale };
        // Warm: every glyph in the atlas.
        let f = s.frame();
        r.build(&f, &view);
        let n = 60;
        let (mut t_frame, mut t_codec, mut t_quads, mut t_cpu) = (vec![], vec![], vec![], vec![]);
        for i in 0..n {
            // A redraw after new output: one cell changes, the whole screen is resolved again.
            s.ingest(StreamEvent::Data(format!("\x1b[1;1H{}", (b'a' + (i % 26) as u8) as char).into_bytes()), now);
            let t = Instant::now();
            let f = s.frame();
            t_frame.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            let coded = f.encode();
            let f = regina_frame::Frame::decode(&coded).unwrap();
            t_codec.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            let q = r.build(&f, &view).len();
            t_quads.push(t.elapsed().as_secs_f64() * 1e3);
            assert!(q > cols as usize * rows as usize / 2);
            if i < 8 {
                let t = Instant::now();
                let img = regina_render::raster::compose(&r.quads, &r.glyphs.atlas, w, h);
                t_cpu.push(t.elapsed().as_secs_f64() * 1e3);
                assert_eq!(img.width, w);
            }
        }
        let grid = format!("{cols}x{rows}");
        for (stage, v) in [
            ("terminal frame", t_frame),
            ("frame encode+decode", t_codec),
            ("quads (warm atlas)", t_quads),
            ("CPU compose (tests only)", t_cpu),
        ] {
            let (med, p95) = stats(v);
            println!("{stage:<26} {grid:<10} {med:>9.2} {p95:>9.2}   ({label}, {}x{} px)", w, h);
        }
        let coded = s.frame().encode();
        println!("{:<26} {grid:<10} {:>9} bytes", "frame string", coded.len());
    }
}
