//! Golden images: terminal screens fed through the real terminal model
//! (libghostty-vt) and drawn headless by the CPU compositor, which uses the
//! GPU shader's formulas, compared with the PNGs in tests/golden/.
//!
//! The bundled fonts only, so the pictures are the same on every machine.
//! After an intended change, regenerate and review them:
//!
//!   REGINA_UPDATE_GOLDENS=1 cargo test --manifest-path mobile/crates/regina-render/Cargo.toml --test golden

use std::path::PathBuf;
use std::time::Instant;

use regina_frame::Frame;
use regina_frame::msg::{Msg, SelectUnit};
use regina_render::fonts::Fonts;
use regina_render::{Image, Renderer, View};
use regina_terminal::{RecordingLink, Settings, StreamEvent, TerminalSession};

fn fonts() -> &'static Fonts {
    static F: std::sync::OnceLock<&'static Fonts> = std::sync::OnceLock::new();
    F.get_or_init(|| Box::leak(Box::new(Fonts::bundled())))
}

const SCALE: f32 = 2.0;

fn session(cols: u16, rows: u16, settings: Settings) -> TerminalSession<RecordingLink> {
    TerminalSession::new(cols, rows, RecordingLink::new(true), settings).unwrap()
}

fn draw(frame: &Frame, shift: i32, now_ms: f64) -> Image {
    let mut r = Renderer::new(fonts(), 13.0, SCALE);
    let m = r.glyphs.metrics();
    let pad = 8;
    let (w, h) = (frame.cols as u32 * m.cell_w + 2 * pad, frame.rows as u32 * m.cell_h + 2 * pad);
    let view = View {
        width: w,
        height: h,
        origin: (pad as i32, pad as i32),
        shift,
        now_ms,
        focused: true,
        indicator: 1.0, hover_link: 0, scrollbar: false,
        scale: SCALE,
    };
    r.draw(frame, &view)
}

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(format!("{name}.png"))
}

fn write_png(path: &PathBuf, img: &Image) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Best);
    enc.write_header().unwrap().write_image_data(&img.pixels).unwrap();
}

fn read_png(path: &PathBuf) -> Image {
    let dec = png::Decoder::new(std::fs::File::open(path).unwrap_or_else(|_| panic!("{} is missing: run with REGINA_UPDATE_GOLDENS=1", path.display())));
    let mut reader = dec.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    buf.truncate(info.buffer_size());
    Image { width: info.width, height: info.height, pixels: buf }
}

/// Compares with the golden: at most 0.2% of pixels may differ, by at most 3 per channel
/// (another CPU's sin and pow), anything more fails.
fn check(name: &str, img: &Image) {
    let path = golden_path(name);
    if std::env::var_os("REGINA_UPDATE_GOLDENS").is_some() {
        write_png(&path, img);
        return;
    }
    let want = read_png(&path);
    let (max, over) = img.diff(&want, 3);
    let budget = (img.width * img.height) as usize / 500;
    if over > budget {
        let got = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("{name}.actual.png"));
        write_png(&got, img);
        panic!("{name}: {over} pixels differ by more than 3 (max {max}); the picture drawn is at {}", got.display());
    }
}

#[test]
fn colours_and_attributes() {
    let mut s = session(44, 12, Settings::default());
    let now = Instant::now();
    let mut vt = Vec::new();
    for i in 0..8 {
        vt.extend(format!("\x1b[3{i}m█\x1b[9{i}m█").as_bytes());
    }
    vt.extend(b"\x1b[0m ");
    for i in 0..8 {
        vt.extend(format!("\x1b[4{i}m  ").as_bytes());
    }
    vt.extend(b"\x1b[0m\r\n");
    for i in 0..36 {
        vt.extend(format!("\x1b[48;5;{}m ", 16 + i * 6).as_bytes());
    }
    vt.extend(b"\x1b[0m\r\n");
    for i in 0..44 {
        vt.extend(format!("\x1b[48;2;{};{};{}m ", i * 5, 255 - i * 5, 128).as_bytes());
    }
    vt.extend(b"\x1b[0m\r\n");
    vt.extend(b"\x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[1;3mboth\x1b[0m \x1b[2mdim\x1b[0m \x1b[7minverse\x1b[0m \x1b[8mhidden\x1b[0m!\r\n");
    vt.extend(b"\x1b[4msingle\x1b[0m \x1b[4:2mdouble\x1b[0m \x1b[4:3mcurly\x1b[0m \x1b[4:4mdotted\x1b[0m \x1b[4:5mdashed\x1b[0m\r\n");
    vt.extend(b"\x1b[9mstrike\x1b[0m \x1b[53mover\x1b[0m \x1b[58;2;255;80;80;4mred line\x1b[0m \x1b]8;;https://x.example\x1b\\osc8\x1b]8;;\x1b\\\r\n");
    vt.extend("┌──┬──┐ ▀▄█▒░ e\u{301} ±λ→ ✓\r\n".as_bytes());
    vt.extend("└──┴──┘ $ ls --color=auto \u{f07b}\r\n".as_bytes());
    vt.extend(b"$ ");
    s.ingest(StreamEvent::Data(vt), now);
    let img = draw(&s.frame(), 0, 0.0);
    check("colours", &img);
}

#[test]
fn light_theme_with_a_bar_cursor() {
    let set = Settings { theme: regina_frame::theme::PAPER.clone(), ..Settings::default() };
    let mut s = session(30, 5, set);
    let now = Instant::now();
    s.ingest(StreamEvent::Data(b"\x1b[6 q\x1b[32m~/regina\x1b[0m on \x1b[35mmain\x1b[0m\r\n\x1b[31merror\x1b[0m: \x1b[1mbold red\x1b[0m\r\n$ git st".to_vec()), now);
    check("light", &draw(&s.frame(), 0, 0.0));
}

#[test]
fn selection_handles_prediction_and_the_scroll_indicator() {
    let mut s = session(30, 6, Settings::default());
    let now = Instant::now();
    for i in 0..20 {
        s.ingest(StreamEvent::Data(format!("line {i} of the scrollback\r\n").into_bytes()), now);
    }
    s.ingest(StreamEvent::Data(b"$ ".to_vec()), now);
    s.ingest(StreamEvent::PtyState { flags: 0, ack_seq: 0 }, now);
    for (i, k) in ["l", "s"].iter().enumerate() {
        s.text(k, now);
        s.ingest(StreamEvent::Data(k.as_bytes().to_vec()), now);
        s.ingest(StreamEvent::PtyState { flags: 0, ack_seq: i as u64 + 1 }, now);
    }
    s.text(" -la", now); // predicted, drawn as plain text
    let f = s.frame();
    assert!(f.mode(regina_frame::frame::modes::PREDICTING));
    check("prediction", &draw(&f, 0, 0.0));
    // Scrolling back ends the prediction (as on the desktop); select over the scrollback.
    s.msg(&Msg::Scroll(-3), now);
    s.msg(&Msg::SelectStart { col: 6, row: 1, unit: SelectUnit::Word }, now);
    s.msg(&Msg::SelectTo { col: 9, row: 2 }, now);
    s.msg(&Msg::SelectDone, now);
    // The session sends the selection's range; the canvas paints it over the cells (Frame::paint_selection).
    let mut f = s.frame();
    f.paint_selection(f.sel);
    assert!(!f.selection_text.is_empty());
    assert!(!f.mode(regina_frame::frame::modes::PREDICTING));
    check("selection", &draw(&f, 0, 0.0));
}

#[test]
fn a_smooth_scroll_shows_part_of_the_row_above() {
    let mut s = session(24, 4, Settings::default());
    let now = Instant::now();
    for i in 0..12 {
        s.ingest(StreamEvent::Data(format!("row {i:02}\r\n").into_bytes()), now);
    }
    let f = s.frame();
    let m = Renderer::new(fonts(), 13.0, SCALE).glyphs.metrics();
    let shifted = draw(&f, m.cell_h as i32 / 2, 0.0);
    check("shifted", &shifted);
    // Nothing below the bottom row: a shift that way draws the frame unshifted.
    assert_eq!(draw(&f, -(m.cell_h as i32) / 2, 0.0), draw(&f, 0, 0.0));
}

#[test]
fn the_cursor_blinks_and_the_input_method_composes_at_it() {
    let mut s = session(20, 3, Settings::default());
    let now = Instant::now();
    s.ingest(StreamEvent::Data(b"\x1b[1 q$ ".to_vec()), now); // a blinking block
    let f = s.frame();
    assert!(f.cursor.unwrap().blinking);
    let on = draw(&f, 0, 100.0);
    let off = draw(&f, 0, 600.0);
    assert_ne!(on, off, "the blink's two phases differ");
    assert_eq!(on, draw(&f, 0, 1100.0), "and come back");
    let z = regina_terminal::field::SENTINEL;
    // A held composition (not ASCII: an ASCII one goes out as it is typed).
    s.field_input(&format!("{z}kà"), true, now);
    check("preedit", &draw(&s.frame(), 0, 100.0));
}

#[test]
fn a_colour_emoji_is_drawn_in_colour_when_the_system_has_the_font() {
    let path = "/usr/share/fonts/noto/NotoColorEmoji.ttf";
    let Ok(bytes) = std::fs::read(path) else {
        eprintln!("skipped: {path} is not on this machine");
        return;
    };
    let fonts: &'static Fonts = Box::leak(Box::new(Fonts::with_fallbacks([bytes])));
    let mut s = session(6, 1, Settings::default());
    s.ingest(StreamEvent::Data("🚀".as_bytes().to_vec()), Instant::now());
    let f = s.frame();
    let mut r = Renderer::new(fonts, 13.0, SCALE);
    let m = r.glyphs.metrics();
    let view = View { width: 6 * m.cell_w, height: m.cell_h, origin: (0, 0), shift: 0, now_ms: 0.0, focused: true, indicator: 0.0, hover_link: 0, scrollbar: false, scale: SCALE };
    let img = r.draw(&f, &view);
    // Somewhere in the two cells: a pixel that is neither the background nor grey.
    let coloured = (0..2 * m.cell_w).any(|x| {
        (0..m.cell_h).any(|y| {
            let p = img.at(x, y);
            let spread = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
            spread > 60
        })
    });
    assert!(coloured, "the rocket is in colour");
}

/// The find bar's matches: every one lit, the one the bar is on in orange, on the dark and the light theme.
fn find_screen(settings: Settings) -> TerminalSession<RecordingLink> {
    let mut s = session(40, 8, settings);
    let now = Instant::now();
    s.ingest(
        StreamEvent::Data(
            "\u{4e2d}\u{6587} needle after wide\r\nplain line\r\nNeedle in capitals\r\nthe word wraps at the edge of the scre needle\r\n\x1b[31mred needle\x1b[0m and a link https://example.com/needle\r\n$ ".as_bytes().to_vec(),
        ),
        now,
    );
    s.find_set("needle", false, false, now);
    s.find_step(false, now);
    s
}

#[test]
fn find_lights_every_match_and_the_current_one() {
    let mut s = find_screen(Settings::default());
    check("find-dark", &draw(&s.frame(), 0, 0.0));
    let set = Settings { theme: regina_frame::theme::PAPER.clone(), ..Settings::default() };
    let mut s = find_screen(set);
    check("find-light", &draw(&s.frame(), 0, 0.0));
}

#[test]
fn the_link_under_the_pointer_is_underlined_and_the_scroll_thumb_stays() {
    let mut s = session(40, 6, Settings::default());
    let now = Instant::now();
    for i in 0..12 {
        s.ingest(StreamEvent::Data(format!("line {i}\r\n").into_bytes()), now);
    }
    s.ingest(StreamEvent::Data(b"see https://example.com/a and src/main.rs:12 now\r\n$ ".to_vec()), now);
    let f = s.frame();
    let mut r = Renderer::new(fonts(), 13.0, SCALE);
    let m = r.glyphs.metrics();
    let pad = 8;
    let (w, h) = (f.cols as u32 * m.cell_w + 2 * pad, f.rows as u32 * m.cell_h + 2 * pad);
    let hover = f.cells.iter().find(|c| c.link > 0).map_or(0, |c| c.link);
    assert!(hover > 0, "a link is in the frame");
    let view = View { width: w, height: h, origin: (pad as i32, pad as i32), shift: 0, now_ms: 0.0, focused: true, indicator: 0.0, hover_link: hover, scrollbar: true, scale: SCALE };
    check("hover-scrollbar", &r.draw(&f, &view));
}

#[test]
fn a_wider_cell_keeps_the_text_centred_and_stretches_box_drawing() {
    let mut s = session(24, 5, Settings::default());
    s.ingest(StreamEvent::Data("┌──┬──┐ wide\r\n│ab│cd│ cell\r\n└──┴──┘ width\r\n$ ".as_bytes().to_vec()), Instant::now());
    let f = s.frame();
    let mut r = Renderer::new(fonts(), 13.0, SCALE);
    r.glyphs.set_cell_width(1.5);
    let m = r.glyphs.metrics();
    let pad = 8;
    let (w, h) = (f.cols as u32 * m.cell_w + 2 * pad, f.rows as u32 * m.cell_h + 2 * pad);
    let view = View { width: w, height: h, origin: (pad as i32, pad as i32), shift: 0, now_ms: 0.0, focused: true, indicator: 0.0, hover_link: 0, scrollbar: false, scale: SCALE };
    check("cell-width", &r.draw(&f, &view));
}

const LIGATURE_TEXT: &str = "=> -> != >= <= === !== </> www\r\n<-> :: ++ -- && || /* */ // ## ..\r\n$ ";

fn ligature_picture(f: &Frame, ligatures: bool) -> Image {
    let mut r = Renderer::new(fonts(), 20.0, SCALE);
    r.glyphs.set_ligatures(ligatures);
    let m = r.glyphs.metrics();
    let pad = 8;
    let (w, h) = (f.cols as u32 * m.cell_w + 2 * pad, f.rows as u32 * m.cell_h + 2 * pad);
    let view = View { width: w, height: h, origin: (pad as i32, pad as i32), shift: 0, now_ms: 0.0, focused: true, indicator: 0.0, hover_link: 0, scrollbar: false, scale: SCALE };
    r.draw(f, &view)
}

#[test]
fn ligatures_join_the_cells_of_a_run_when_asked_and_not_otherwise() {
    let mut s = session(34, 3, Settings::default());
    s.ingest(StreamEvent::Data(LIGATURE_TEXT.as_bytes().to_vec()), Instant::now());
    let mut f = s.frame();
    f.cursor = None;
    let off = ligature_picture(&f, false);
    let on = ligature_picture(&f, true);
    check("ligatures-off", &off);
    check("ligatures-on", &on);
    let (_, differ) = on.diff(&off, 3);
    assert!(differ > 200, "the ligatures change the picture ({differ} pixels)");
    // Off is what it always was: cell by cell.
    assert_eq!(ligature_picture(&f, false).pixels, off.pixels);
}

#[test]
fn ligatures_break_at_the_cursor_a_selection_and_a_colour_change() {
    let mut s = session(24, 3, Settings::default());
    s.ingest(StreamEvent::Data("a => b\r\nc != d\r\ne -> f".as_bytes().to_vec()), Instant::now());
    let mut f = s.frame();
    f.cursor = None;
    let whole = ligature_picture(&f, true);
    let plain = ligature_picture(&f, false);
    // The cursor on the second character of "=>" (row 0, col 3): the arrow is drawn cell by cell there.
    let mut cursor = f.clone();
    cursor.cursor = Some(regina_frame::FrameCursor { col: 3, row: 0, shape: regina_frame::CursorShape::Bar, color: regina_frame::Rgb::new(250, 250, 0), text_color: regina_frame::Rgb::default(), blinking: false, wide: false });
    // A selected "!" (row 1, col 3) has the selection's background: no run across it.
    let mut selected = cursor.clone();
    selected.cursor = None;
    selected.cells[24 + 3].bg = f.selection;
    // A recoloured ">" (row 2, col 3).
    let mut coloured = selected.clone();
    coloured.cells[48 + 3].fg = regina_frame::Rgb::new(255, 0, 0);
    let drawn = ligature_picture(&coloured, true);
    check("ligatures-broken", &drawn);
    assert_ne!(drawn.pixels, whole.pixels);
    let on_cursor = ligature_picture(&cursor, true);
    let off_cursor = ligature_picture(&cursor, false);
    let row0 = |img: &Image| {
        let w = img.width as usize;
        let rows = img.height as usize / 3;
        img.pixels[..rows * w * 4].to_vec()
    };
    // Row 0 of the cursor picture: the arrow is broken at the cursor, so it is the cell-by-cell row (no run).
    assert_eq!(row0(&on_cursor)[..], row0(&off_cursor)[..], "no ligature across the cursor's cell");
    assert_ne!(row0(&whole), row0(&plain), "and the arrow is joined when the cursor is elsewhere");
}
