//! Terminal surface integration tests against Exact 3 `exact_gpu_surface::Stage`
//! and naga WGSL validation for both pipelines.

use std::time::{Duration, Instant};

use exact_gpu_surface::{Args, Input, Key, Modifiers, Phase, Pointer, PointerKind, Stage};
use regina_gpu::{Terminal, default_args};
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

#[test]
fn stage_draws_and_recovers_after_device_loss() {
    let mut stage = Stage::<Terminal>::new().unwrap();
    stage.args(&default_args(&frame_string())).unwrap();
    stage.run(Duration::from_millis(100)).unwrap();
    assert!(!stage.frames().is_empty(), "Stage recorded validated GPU commands");
    stage.lose();
    stage.run(Duration::from_millis(200)).unwrap();
    assert!(!stage.frames().is_empty(), "Stage recovered cleanly after device loss");
}

#[test]
fn the_canvas_sizes_the_grid_and_turns_touches_into_messages() {
    let mut t = Terminal::default();
    t.apply_args(&default_args(&frame_string())).unwrap();
    assert_eq!(t.messages(), vec!["view 2".to_string()]);
    t.size(390.0, 600.0);
    t.set_scale(3.0);
    let msgs = t.messages();
    let size = msgs.iter().find(|m| m.starts_with("size ")).expect("a size message");
    let parts: Vec<u32> = size.split(' ').skip(1).map(|v| v.parse().unwrap()).collect();
    assert!(parts[0] >= 40 && parts[0] <= 60, "{size}");
    assert!(parts[1] >= 30, "{size}");
    let tap = |phase, at: f64| {
        (
            at,
            Input::Pointer(Pointer {
                kind: PointerKind::Touch,
                phase,
                at: [50.0, 30.0],
                contact: 1,
                button: 0,
                modifiers: Modifiers::default(),
            }),
        )
    };
    let send = |t: &mut Terminal, (at, input): (f64, Input<'_>)| {
        t.handle_input(input);
        let _ = at;
    };
    // Tap on the grid -> Tap message; double tap -> word select + select-menu.
    let mut stage = Stage::<Terminal>::new().unwrap();
    stage.args(&default_args(&frame_string())).unwrap();
    stage.run(Duration::from_millis(1000)).unwrap();
    while stage.message().is_some() {}
    stage.input(tap(Phase::Down, 1000.0).1);
    stage.run(Duration::from_millis(50)).unwrap();
    stage.input(tap(Phase::Up, 1050.0).1);
    let mut msgs = Vec::new();
    while let Some(m) = stage.message() {
        msgs.push(m);
    }
    assert!(msgs.iter().any(|m| m.starts_with("tap ")), "{msgs:?}");
    stage.run(Duration::from_millis(50)).unwrap();
    stage.input(tap(Phase::Down, 1100.0).1);
    stage.run(Duration::from_millis(40)).unwrap();
    stage.input(tap(Phase::Up, 1140.0).1);
    let mut msgs = Vec::new();
    while let Some(m) = stage.message() {
        msgs.push(regina_frame::msg::split_origin(&m).0.to_string());
    }
    let at = |m: &str| msgs.iter().position(|x| x == m);
    assert!(msgs.iter().any(|m| m.starts_with("select ") && m.ends_with(" word")), "{msgs:?}");
    assert!(at("select-done").is_some() && at("select-done") < at("select-menu"), "{msgs:?}");

    // Hardware key with Ctrl held.
    let _ = send;
    t.handle_input(Input::Key(Key {
        code: "ControlLeft",
        key: "Control",
        down: true,
        repeat: false,
        modifiers: Modifiers { control: true, ..Modifiers::default() },
    }));
    t.handle_input(Input::Key(Key {
        code: "KeyC",
        key: "c",
        down: true,
        repeat: false,
        modifiers: Modifiers { control: true, ..Modifiers::default() },
    }));
    let msgs = t.messages();
    assert!(msgs.contains(&"key KeyC c 2 down".to_string()), "{msgs:?}");
}

#[test]
fn a_desktop_mouse_selects_and_the_keyboard_zooms() {
    let mut t = Terminal::default();
    t.apply_args(&default_args(&frame_string())).unwrap();
    t.size(390.0, 600.0);
    t.set_scale(3.0);
    t.messages();
    let mouse = |phase, x: f32| {
        Input::Pointer(Pointer {
            kind: PointerKind::Mouse,
            phase,
            at: [x, 30.0],
            contact: 0,
            button: 0,
            modifiers: Modifiers::default(),
        })
    };
    t.handle_input(mouse(Phase::Hover, 10.0));
    assert!(t.messages().is_empty());
    t.handle_input(mouse(Phase::Down, 10.0));
    t.handle_input(mouse(Phase::Move, 80.0));
    t.handle_input(mouse(Phase::Up, 80.0));
    let msgs: Vec<String> = t.messages().iter().map(|m| regina_frame::msg::split_origin(m).0.to_string()).collect();
    assert!(msgs.iter().any(|m| m.starts_with("select ")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("select-to ")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m == "select-done"), "{msgs:?}");
    assert!(!msgs.iter().any(|m| m.starts_with("scroll ")), "{msgs:?}");
    t.handle_input(Input::Key(Key {
        code: "ControlLeft",
        key: "Control",
        down: true,
        repeat: false,
        modifiers: Modifiers { control: true, ..Modifiers::default() },
    }));
    t.messages();
    t.handle_input(Input::Key(Key {
        code: "Equal",
        key: "+",
        down: true,
        repeat: false,
        modifiers: Modifiers { control: true, ..Modifiers::default() },
    }));
    let msgs = t.messages();
    assert!(msgs.contains(&"font 14".to_string()), "{msgs:?}");
    assert!(!msgs.iter().any(|m| m.starts_with("key Equal")), "{msgs:?}");
}

#[test]
fn the_shader_validates() {
    let module = naga::front::wgsl::parse_str(regina_render::raster::SHADER).expect("WGSL parses");
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
        .validate(&module)
        .expect("WGSL validates");
    let entries: Vec<&str> = module.entry_points.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(entries, ["vs", "fs"]);
}

#[test]
fn the_background_shader_validates() {
    let module = naga::front::wgsl::parse_str(regina_gpu::BACKGROUND_SHADER).expect("WGSL parses");
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
        .validate(&module)
        .expect("WGSL validates");
    let entries: Vec<&str> = module.entry_points.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(entries, ["vs", "fs"]);
}

#[test]
fn a_background_image_binds_and_records_pipeline_1_draw() {
    let dir = std::env::temp_dir().join(format!("regina-gpu-bg-parity-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("red.rgba");
    let mut data = b"RGBA".to_vec();
    data.extend(4u32.to_le_bytes());
    data.extend(4u32.to_le_bytes());
    data.extend([255u8, 0, 0, 255].repeat(16));
    std::fs::write(&copy, &data).unwrap();
    let coded = frame_string();
    let mut stage = Stage::<Terminal>::new().unwrap();
    let args = Args::default()
        .with_string("frame", coded)
        .with_number("font", 13.0)
        .with_number("padding", 4.0)
        .with_boolean("focused", true)
        .with_boolean("scrollbar", false)
        .with_number("padding_y", 4.0)
        .with_number("cell_width", 1.0)
        .with_number("scroll_speed", 1.0)
        .with_boolean("ligatures", false)
        .with_string("family", "")
        .with_string("bg", copy.to_str().unwrap())
        .with_number("bg_opacity", 0.5)
        .with_string("bg_fit", "cover")
        .with_number("view_font", 0.0);
    stage.args(&args).unwrap();
    stage.run(Duration::from_millis(100)).unwrap();
    let last = stage.frames().last().expect("rendered frame");
    let draw_count = last.commands.iter().filter(|c| matches!(c, exact_gpu_surface::Command::Draw(..))).count();
    assert_eq!(draw_count, 2, "background quad + terminal cells draw");
    let _ = std::fs::remove_dir_all(&dir);
}
