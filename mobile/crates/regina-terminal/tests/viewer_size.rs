//! COMPAT W7a from the viewer's side: a core with the size policy says the
//! grid (RESIZE); the session draws that grid, fitted by the canvas, and only
//! tells the core its own size. It says how the canvas shows the terminal
//! (VIEW). A core without the policy never sends RESIZE, and the session
//! resizes its own screen as before.

use std::time::Instant;

use regina_frame::frame::modes;
use regina_frame::msg::{Msg, view};
use regina_terminal::{RecordingLink, Sent, Settings, StreamEvent, TerminalSession};

type S = TerminalSession<RecordingLink>;

fn session(cols: u16, rows: u16) -> S {
    let mut s = TerminalSession::new(cols, rows, RecordingLink::new(true), Settings::default()).unwrap();
    s.link_mut().take();
    s
}

fn size(cols: u16, rows: u16) -> Msg {
    Msg::Size { cols, rows, cell_w: 8, cell_h: 16 }
}

fn resizes(sent: &[Sent]) -> Vec<(u16, u16)> {
    sent.iter()
        .filter_map(|s| match s {
            Sent::Resize(c, r) => Some((*c, *r)),
            _ => None,
        })
        .collect()
}

/// The phone opens the desktop's terminal: the core says the grid is the
/// desktop's 190x48. The phone draws all of it (the frame is 190 wide and
/// FITTED) and only tells the core its own size; a rotation or the keyboard
/// changes nothing on screen until the core says so.
#[test]
fn a_core_sized_grid_is_drawn_whole_and_never_resized_here() {
    let now = Instant::now();
    let mut s = session(55, 40);
    s.ingest(StreamEvent::Resized { cols: 190, rows: 48 }, now);
    // The first grid of an attachment: the phone says its own size again (one
    // said while the attach was on its way never reached the core).
    assert_eq!(resizes(&s.link_mut().take()), vec![(55, 40)]);
    s.ingest(StreamEvent::Data(b"\x18\x1b[Hdesktop wide line".to_vec()), now);
    let f = s.frame();
    assert_eq!((f.cols, f.rows), (190, 48), "the core's grid, not the phone's");
    assert!(f.mode(modes::FITTED), "the canvas fits it");
    assert!(s.managed());
    // Another grid later: only followed, never answered with a size.
    s.ingest(StreamEvent::Resized { cols: 180, rows: 48 }, now);
    s.ingest(StreamEvent::Resized { cols: 190, rows: 48 }, now);
    assert!(resizes(&s.link_mut().take()).is_empty(), "no ping-pong with the core");
    // The keyboard comes up: the core hears the phone's size, the screen stays.
    s.msg(&size(55, 22), now);
    assert_eq!(resizes(&s.link_mut().take()), vec![(55, 22)]);
    let f = s.frame();
    assert_eq!((f.cols, f.rows), (190, 48), "never resized ahead of the core");
    // Told again with the same size: nothing.
    s.msg(&size(55, 22), now);
    assert!(resizes(&s.link_mut().take()).is_empty());
    // The core applied it (this viewer is in use): the screen follows.
    s.ingest(StreamEvent::Resized { cols: 55, rows: 22 }, now);
    let f = s.frame();
    assert_eq!((f.cols, f.rows), (55, 22));
}

/// Without the policy (an old core, or a relay to one) nothing changes: the
/// canvas's size is the screen's at once, and the frame is not FITTED.
#[test]
fn an_old_core_keeps_the_local_resize() {
    let now = Instant::now();
    let mut s = session(80, 24);
    s.msg(&size(100, 30), now);
    assert_eq!(resizes(&s.link_mut().take()), vec![(100, 30)]);
    let f = s.frame();
    assert_eq!((f.cols, f.rows), (100, 30));
    assert!(!f.mode(modes::FITTED));
    assert!(!s.managed());
}

/// After a reconnect the core says again whether it sizes the screen; the
/// new attachment tells it this viewer's own size. How it is shown rides on
/// the attach (`view`, `resumed`), which is not a focus: VIEW is said again
/// only for what the core has not heard, never `focused` unchanged, which
/// would be a focus and take the size from the screen focused last (W7a).
#[test]
fn a_resumed_attachment_tells_its_own_size_and_never_refocuses() {
    let now = Instant::now();
    let views = |sent: &[Sent]| sent.iter().filter(|x| matches!(x, Sent::View(_))).cloned().collect::<Vec<_>>();
    let mut s = session(55, 40);
    s.ingest(StreamEvent::Resized { cols: 190, rows: 48 }, now);
    s.msg(&Msg::View(view::FOCUSED), now);
    s.link_mut().take();
    s.ingest(StreamEvent::Lost, now);
    s.ingest(StreamEvent::Resumed, now);
    let sent = s.link_mut().take();
    assert_eq!(resizes(&sent), vec![(55, 40)], "its own size, not the core's last grid");
    assert!(views(&sent).is_empty(), "a reconnect is not a focus: {sent:?}");
    assert!(!s.managed(), "until the core says so again");
    // Hidden while the line was down (the app put in the background): the core hears it.
    s.ingest(StreamEvent::Lost, now);
    s.msg(&Msg::View(view::HIDDEN), now);
    s.ingest(StreamEvent::Resumed, now);
    assert_eq!(views(&s.link_mut().take()), vec![Sent::View(view::HIDDEN)]);
    // Back in front while the line was down: that is a focus, said once it is back.
    s.ingest(StreamEvent::Lost, now);
    s.msg(&Msg::View(view::FOCUSED), now);
    s.ingest(StreamEvent::Resumed, now);
    assert_eq!(views(&s.link_mut().take()), vec![Sent::View(view::FOCUSED)]);
    // Focused all along, tapped while the line was down: a focus too.
    s.ingest(StreamEvent::Lost, now);
    s.msg(&Msg::View(view::FOCUSED), now);
    s.ingest(StreamEvent::Resumed, now);
    assert_eq!(views(&s.link_mut().take()), vec![Sent::View(view::FOCUSED)]);
    // And a plain reconnect again says nothing.
    s.ingest(StreamEvent::Lost, now);
    s.ingest(StreamEvent::Resumed, now);
    assert!(views(&s.link_mut().take()).is_empty());
}

/// VIEW goes to the core when it changes, and "focused" again on every press
/// (use); every frame names its session, so a canvas kept for another
/// terminal knows to say how it shows that one.
#[test]
fn the_view_state_reaches_the_core() {
    let now = Instant::now();
    let mut s = session(80, 24);
    s.msg(&Msg::View(view::VISIBLE), now);
    s.msg(&Msg::View(view::VISIBLE), now);
    s.msg(&Msg::View(view::FOCUSED), now);
    s.msg(&Msg::View(view::FOCUSED), now);
    s.msg(&Msg::View(view::HIDDEN), now);
    let views: Vec<Sent> = s.link_mut().take().into_iter().filter(|x| matches!(x, Sent::View(_))).collect();
    assert_eq!(
        views,
        vec![Sent::View(view::VISIBLE), Sent::View(view::FOCUSED), Sent::View(view::FOCUSED), Sent::View(view::HIDDEN)]
    );
    assert_eq!(s.view_state(), Some(view::HIDDEN));
    let other = session(80, 24);
    let (a, b) = (s.frame().session, { let mut o = other; o.frame().session });
    assert!(a != 0 && b != 0 && a != b, "sessions are told apart: {a} {b}");
}
