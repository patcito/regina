//! The shader against the CPU compositor: the same frame drawn by the GPU
//! module through Exact's fixture (a real wgpu device, read back) and by
//! regina-render's CPU path must agree pixel for pixel, within rounding. On
//! a machine without a GPU adapter the fixture skips, saying so (with
//! `EXACT_REQUIRED=1` it fails instead).

use std::time::Instant;

use exact_gpu::{Frame as GpuFrame, InputEvent, PointerKind, PointerPhase, Surface, Value};
use regina_gpu::Terminal;
use regina_render::fonts::Fonts;
use regina_render::{Renderer, View};
use regina_terminal::{RecordingLink, Settings, StreamEvent, TerminalSession};

fn frame_string() -> String {
    let mut s = TerminalSession::new(40, 10, RecordingLink::new(true), Settings::default()).unwrap();
    s.ingest(
        StreamEvent::Data(
            "\x1b[1;32mregina\x1b[0m \x1b[4:3mcurly\x1b[0m \x1b[7m inv \x1b[0m ┌─┐ ▒▒\r\n\x1b[38;2;255;128;0mtrue\x1b[0m e\u{301} \x1b[9mx\x1b[0m\r\n$ "
                .as_bytes()
                .to_vec(),
        ),
        Instant::now(),
    );
    s.frame().encode()
}

fn gpu_frame(w: f32, h: f32, scale: f32) -> GpuFrame {
    GpuFrame {
        width: w,
        height: h,
        scale,
        now_ms: 100.0,
        seekable: true,
        period_ms: 0.0,
        children_generation: 0,
        shader_generation: 0,
        headroom: 1.0,
    }
}

#[test]
fn the_shader_draws_what_the_cpu_compositor_draws() {
    let Some(gpu) = exact_gpu::fixture::device_or_skip(exact_gpu::fixture::device()) else {
        eprintln!("skipped: no GPU adapter on this machine");
        return;
    };
    let mut t = Terminal::default();
    let coded = frame_string();
    t.bind(&[Value::str(&coded), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(false), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(""), Value::str(""), Value::Number(0.0), Value::str("cover")], None).unwrap();
    let (w, h, scale) = (360.0, 240.0, 2.0);
    t.size(w, h);
    let f = gpu_frame(w, h, scale);
    let (pixels, _) = exact_gpu::fixture::render(&gpu, &mut t, &f).expect("render");
    // The same frame, view and fonts on the CPU.
    let frame = regina_frame::Frame::decode(&coded).unwrap();
    let mut r = Renderer::new(Fonts::shared(), 13.0, scale);
    let layout = r.layout(720, 480, regina_frame::metrics::Insets::all(4.0), scale);
    let view = View {
        width: 720,
        height: 480,
        origin: ((layout.origin.0 * scale).round() as i32, (layout.origin.1 * scale).round() as i32),
        shift: 0,
        now_ms: 100.0,
        focused: true,
        indicator: 0.0, hover_link: 0, scrollbar: false,
        scale,
    };
    let cpu = r.draw(&frame, &view);
    assert_eq!((pixels.width, pixels.height), (cpu.width, cpu.height));
    let mut over = 0;
    let mut max = 0u8;
    for y in 0..cpu.height {
        for x in 0..cpu.width {
            let a = pixels.at(x, y);
            let b = cpu.at(x, y);
            let d = (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap();
            max = max.max(d);
            if d > 3 {
                over += 1;
            }
        }
    }
    let budget = (cpu.width * cpu.height / 500) as usize;
    assert!(over <= budget, "{over} pixels differ by more than 3 (max {max})");
    // Something was drawn: not one flat colour.
    assert!(pixels.count(|p| p[1] > 150 && p[0] < 120) > 10, "the green text");
}

#[test]
fn the_canvas_sizes_the_grid_and_turns_touches_into_messages() {
    let mut t = Terminal::default();
    t.bind(&[Value::str(&frame_string()), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(false), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(""), Value::str(""), Value::Number(0.0), Value::str("cover")], None).unwrap();
    // No size yet: nothing to tell but how the terminal is shown (COMPAT W7a:
    // a terminal's first frame in a canvas hears it). A size in points at a
    // scale gives cells.
    assert_eq!(t.messages(), vec!["view 2".to_string()]);
    t.size(390.0, 600.0);
    t.set_scale(3.0);
    let msgs = t.messages();
    let size = msgs.iter().find(|m| m.starts_with("size ")).expect("a size message");
    let parts: Vec<u32> = size.split(' ').skip(1).map(|v| v.parse().unwrap()).collect();
    assert!(parts[0] >= 40 && parts[0] <= 60, "{size}");
    assert!(parts[1] >= 30, "{size}");
    // A tap on the grid: a Tap message for its cell.
    let tap = |phase, at| InputEvent::Pointer {
        id: 1,
        phase,
        x: 50.0,
        y: 30.0,
        dx: 0.0,
        dy: 0.0,
        kind: PointerKind::Touch,
        buttons: 1,
        shift_key: false,
        ctrl_key: false,
        alt_key: false,
        meta_key: false,
        at_ms: at,
    };
    t.input(&tap(PointerPhase::Down, 1000.0));
    t.input(&tap(PointerPhase::Up, 1050.0));
    let msgs = t.messages();
    assert!(msgs.iter().any(|m| m.starts_with("tap ")), "{msgs:?}");
    // A second tap there at once: the word (on a URL, all of it) is selected, then the menu (Copy) is asked for.
    t.input(&tap(PointerPhase::Down, 1100.0));
    t.input(&tap(PointerPhase::Up, 1140.0));
    // Selection messages say where the canvas made them (`@top:seq`, regina-frame's `msg::with_origin`).
    let msgs: Vec<String> = t.messages().iter().map(|m| regina_frame::msg::split_origin(m).0.to_string()).collect();
    let at = |m: &str| msgs.iter().position(|x| x == m);
    assert!(msgs.iter().any(|m| m.starts_with("select ") && m.ends_with(" word")), "{msgs:?}");
    assert!(at("select-done").is_some() && at("select-done") < at("select-menu"), "{msgs:?}");
    // A hardware key with Ctrl held.
    t.input(&InputEvent::Key { code: "ControlLeft".into(), key: "Control".into(), down: true, repeat: false, at_ms: 1200.0 });
    t.input(&InputEvent::Key { code: "KeyC".into(), key: "c".into(), down: true, repeat: false, at_ms: 1201.0 });
    let msgs = t.messages();
    assert!(msgs.contains(&"key KeyC c 2 down".to_string()), "{msgs:?}");
}

#[test]
fn a_desktop_mouse_selects_and_the_keyboard_zooms() {
    let mut t = Terminal::default();
    t.bind(&[Value::str(&frame_string()), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(false), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(""), Value::str(""), Value::Number(0.0), Value::str("cover")], None).unwrap();
    t.size(390.0, 600.0);
    t.set_scale(3.0);
    t.messages();
    let mouse = |phase, x: f32, buttons: u32, at: f64| InputEvent::Pointer {
        id: 0,
        phase,
        x,
        y: 30.0,
        dx: 0.0,
        dy: 0.0,
        kind: PointerKind::Mouse,
        buttons,
        shift_key: false,
        ctrl_key: false,
        alt_key: false,
        meta_key: false,
        at_ms: at,
    };
    // A hover (no button) says nothing; a drag with the left button selects, it never scrolls.
    t.input(&mouse(PointerPhase::Move, 10.0, 0, 10.0));
    assert!(t.messages().is_empty());
    t.input(&mouse(PointerPhase::Down, 10.0, 1, 100.0));
    t.input(&mouse(PointerPhase::Move, 80.0, 1, 120.0));
    t.input(&mouse(PointerPhase::Up, 80.0, 0, 140.0));
    let msgs: Vec<String> = t.messages().iter().map(|m| regina_frame::msg::split_origin(m).0.to_string()).collect();
    assert!(msgs.iter().any(|m| m.starts_with("select ")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("select-to ")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m == "select-done"), "{msgs:?}");
    assert!(!msgs.iter().any(|m| m.starts_with("scroll ")), "{msgs:?}");
    // Ctrl and plus makes the font bigger, and is not sent to the program.
    t.input(&InputEvent::Key { code: "ControlLeft".into(), key: "Control".into(), down: true, repeat: false, at_ms: 200.0 });
    t.messages();
    t.input(&InputEvent::Key { code: "Equal".into(), key: "+".into(), down: true, repeat: false, at_ms: 201.0 });
    let msgs = t.messages();
    assert!(msgs.contains(&"font 14".to_string()), "{msgs:?}");
    assert!(!msgs.iter().any(|m| m.starts_with("key Equal")), "{msgs:?}");
}

/// The WGSL parses and validates as wgpu's own front end does when it
/// builds the pipeline, so a machine with no GPU still proves the shader
/// compiles.
#[test]
fn the_shader_validates() {
    let module = naga::front::wgsl::parse_str(regina_render::raster::SHADER).expect("WGSL parses");
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
        .validate(&module)
        .expect("WGSL validates");
    let entries: Vec<&str> = module.entry_points.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(entries, ["vs", "fs"]);
}

/// The background image's shader (a theme's picture behind the text) validates too.
#[test]
fn the_background_shader_validates() {
    let module = naga::front::wgsl::parse_str(regina_gpu::BACKGROUND_SHADER).expect("WGSL parses");
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
        .validate(&module)
        .expect("WGSL validates");
    let entries: Vec<&str> = module.entry_points.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(entries, ["vs", "fs"]);
}

/// A theme's background image is drawn behind the text: half opaque over the terminal's background it lands
/// between the two, and with none the background is the theme's alone.
/// A real frame: the scene's first quad, the whole canvas in its background, must not hide the picture.
#[test]
fn a_background_image_shows_behind_the_terminal_at_its_opacity() {
    let Some(gpu) = exact_gpu::fixture::device_or_skip(exact_gpu::fixture::device()) else {
        eprintln!("skipped: no GPU adapter on this machine");
        return;
    };
    let dir = std::env::temp_dir().join(format!("regina-gpu-bg-parity-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("red.rgba");
    let mut data = b"RGBA".to_vec();
    data.extend(4u32.to_le_bytes());
    data.extend(4u32.to_le_bytes());
    data.extend([255u8, 0, 0, 255].repeat(16));
    std::fs::write(&copy, &data).unwrap();
    let coded = frame_string();
    let centre = |opacity: f64| {
        let mut t = Terminal::default();
        t.bind(&[Value::str(&coded), Value::Number(13.0), Value::Number(4.0), Value::Bool(true), Value::Bool(false), Value::Number(4.0), Value::Number(1.0), Value::Number(1.0), Value::Bool(false), Value::str(""), Value::str(copy.to_str().unwrap()), Value::Number(opacity), Value::str("cover")], None).unwrap();
        let (w, h, scale) = (100.0, 80.0, 1.0);
        t.size(w, h);
        let (pixels, _) = exact_gpu::fixture::render(&gpu, &mut t, &gpu_frame(w, h, scale)).expect("render");
        let p = pixels.at(50, 40);
        [p[0], p[1], p[2]]
    };
    let plain = centre(0.0);
    let half = centre(0.5);
    let full = centre(1.0);
    assert!(full[0] > 240 && full[1] < 15, "opaque: the picture alone, {full:?}");
    assert!(half[0] > plain[0] + 60 && half[0] < full[0], "half: between the two, {plain:?} {half:?} {full:?}");
    assert!(half[1] <= plain[1], "{plain:?} {half:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
