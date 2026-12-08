//! Two screens on one terminal, each drawing it with the app's own VT session
//! (regina-terminal) fed by a real attachment to a real regina-core: the
//! desktop's window and the phone. The 0.1.46 report: the desktop looked
//! right alone, and as soon as the phone opened the same space the desktop's
//! terminal was laid out again at another size. Opening, resizing, focusing,
//! using and closing a second screen must never change what the first one
//! shows: the same grid, the same wrapped lines, the same cells, not a byte
//! more from the core. The second screen draws the first one's grid fitted
//! to its own canvas, on its own.

mod common;

use common::*;
use regina_client::*;
use regina_frame::frame::{Frame, modes};
use regina_terminal::{RecordingLink, Sent, Settings, StreamEvent, TerminalSession};
use regina_wire::frame::{VIEW_FOCUSED, VIEW_HIDDEN, VIEW_VISIBLE};
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(20);
const DESK: (u16, u16) = (190, 48);
const PHONE: (u16, u16) = (55, 40);
/// Longer than the core's VIEW settle (200 ms), with room for a slow runner.
const SETTLE: Duration = Duration::from_millis(700);

/// One screen: its attachment and what it draws.
struct Screen2 {
    att: Attached,
    session: TerminalSession<RecordingLink>,
    /// Every event the core sent it since the last [`Screen2::mark`].
    since: Vec<TermEvent>,
}

impl Screen2 {
    fn open(client: &Client, address: &str, (cols, rows): (u16, u16), view: u8) -> Screen2 {
        let att = client.attach_terminal(address, AttachOptions { cols, rows, history: 1000, observe: false }).unwrap();
        att.view(view).unwrap();
        let session = TerminalSession::new(cols, rows, RecordingLink::new(true), Settings::default()).unwrap();
        Screen2 { att, session, since: Vec::new() }
    }

    /// Takes what the core sent for `wait`, as the canvas's session does, and
    /// passes the session's own size on to the core as the app does.
    fn pump(&mut self, wait: Duration) {
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(e) = self.att.recv_timeout(left.max(Duration::from_millis(1))) else { break };
            self.since.push(e.clone());
            let ev = match e {
                TermEvent::Output(b) => StreamEvent::Data(b),
                TermEvent::PtyState { echo, icanon, ack_seq } => StreamEvent::pty_state(echo, icanon, ack_seq),
                TermEvent::Ready { lines, .. } => StreamEvent::Ready { lines },
                TermEvent::History { lines, cols, vt } => StreamEvent::History { lines, cols, vt },
                TermEvent::HistoryEnd { lines } => StreamEvent::HistoryEnd { lines },
                TermEvent::Resized { cols, rows } => StreamEvent::Resized { cols, rows },
                TermEvent::Suspended => StreamEvent::Lost,
                TermEvent::Resumed => StreamEvent::Resumed,
                TermEvent::Closed { reason, .. } => StreamEvent::Closed(reason),
            };
            self.session.ingest(ev, Instant::now());
            for s in self.session.link_mut().take() {
                if let Sent::Resize(c, r) = s {
                    self.att.resize(c, r).unwrap();
                }
            }
            if Instant::now() >= deadline {
                break;
            }
        }
    }

    fn until(&mut self, what: &str, f: impl Fn(&Frame) -> bool) {
        let deadline = Instant::now() + LONG;
        loop {
            self.pump(Duration::from_millis(50));
            if f(&self.session.frame()) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: never; the screen:\n{}", text(&self.session.frame()));
        }
    }

    fn mark(&mut self) -> Frame {
        self.pump(Duration::from_millis(100));
        self.since.clear();
        self.session.frame()
    }
}

fn text(f: &Frame) -> String {
    (0..f.rows).map(|r| f.row_text(r)).collect::<Vec<_>>().join("\n")
}

fn shows(f: &Frame, needle: &str) -> bool {
    (0..f.rows).any(|r| f.row_text(r).contains(needle))
}

fn size_of(client: &Client, address: &str) -> (u16, u16) {
    let t = client.call("terminal.get", serde_json::json!({"terminal": address})).unwrap();
    (t["cols"].as_u64().unwrap() as u16, t["rows"].as_u64().unwrap() as u16)
}

/// The desktop's screen is exactly what it was: no event from the core at all
/// (no new grid, no repaint, not a byte), the same cells at its own grid (so
/// its canvas keeps the same layout); and the program still has the
/// desktop's size.
fn unchanged(desk: &mut Screen2, before: &Frame, client: &Client, address: &str, step: &str) {
    desk.pump(SETTLE);
    let got: Vec<String> = desk
        .since
        .iter()
        .map(|e| match e {
            TermEvent::Output(b) => format!("{} bytes of output", b.len()),
            other => format!("{other:?}"),
        })
        .collect();
    assert!(got.is_empty(), "{step}: the core sent the desktop {got:?}");
    let now = desk.session.frame();
    // The canvas lays a frame out at its natural size when the grid is the
    // one its own window makes (gpu `fit`): the desktop's grid is its own.
    assert_eq!((now.cols, now.rows), DESK, "{step}: the desktop's grid is its own window's");
    assert_eq!(now.cells, before.cells, "{step}: the desktop's cells changed:\n{}", text(&now));
    assert_eq!(now.cursor, before.cursor, "{step}: the desktop's cursor");
    assert_eq!(size_of(client, address), DESK, "{step}: the program's size");
}

#[test]
fn a_second_screen_never_changes_what_the_first_one_shows() {
    let core = Core::start();
    let desk_client = Client::connect(core.host(), quick());
    assert!(connected(&desk_client).size_policy);
    let address = shell(&desk_client);
    until("the new terminal", LONG, || desk_client.terminals().into_iter().find(|t| t.address == address));

    // The desktop alone: full width, lines wrapped at 190 columns.
    let mut desk = Screen2::open(&desk_client, &address, DESK, VIEW_FOCUSED);
    until("the desktop's size", LONG, || {
        desk.pump(Duration::from_millis(50));
        (size_of(&desk_client, &address) == DESK).then_some(())
    });
    type_keys(&desk.att, "for i in 1 2 3 4 5 6; do printf 'L%s-%0250d\\n' $i 0; done; echo END$((1+1))MARK\r");
    desk.until("the wrapped lines", |f| shows(f, "END2MARK"));
    // 253 characters wrap after 190 columns: each line's tail is on the row
    // after it, as the desktop's window lays it out.
    let f = desk.session.frame();
    let row = (0..f.rows).find(|&r| f.row_text(r).starts_with("L6-")).expect("line 6");
    assert_eq!(f.row_text(row).trim_end().len(), 190, "a full desktop row");
    assert_eq!(f.row_text(row + 1).trim_end().len(), "L6-".len() + 250 - 190, "its wrapped tail");

    // The person picks up the phone: the desktop's window stays on screen
    // without the focus, then is covered. Each time the phone opens the
    // terminal, is resized (keyboard), focused, used, flaps and closes.
    let phone_client = Client::connect(core.host(), quick());
    connected(&phone_client);
    for (desk_view, why) in [(VIEW_FOCUSED, "desktop in front"), (VIEW_VISIBLE, "desktop window unfocused"), (VIEW_HIDDEN, "desktop window covered")] {
        desk.att.view(desk_view).unwrap();
        let before = desk.mark();
        unchanged(&mut desk, &before, &desk_client, &address, &format!("{why}: nothing yet"));

        let mut phone = Screen2::open(&phone_client, &address, PHONE, VIEW_VISIBLE);
        unchanged(&mut desk, &before, &desk_client, &address, &format!("{why}: the phone attached"));
        phone.until("the phone draws the desktop's grid", |f| (f.cols, f.rows) == DESK && shows(f, "END2MARK"));
        let pf = phone.session.frame();
        assert!(pf.mode(modes::FITTED) && (pf.cols, pf.rows) != PHONE, "{why}: the phone fits the desktop's grid into its own canvas");
        assert_eq!(pf.cells, before.cells, "{why}: the phone shows the desktop's very cells");

        // Not focused on it: the phone's own FOCUS frame, its keyboard, hidden and back, a rotation.
        phone.att.focus(true).unwrap();
        unchanged(&mut desk, &before, &desk_client, &address, &format!("{why}: the phone's FOCUS frame"));
        phone.att.resize(55, 22).unwrap();
        unchanged(&mut desk, &before, &desk_client, &address, &format!("{why}: the phone's keyboard"));
        phone.att.view(VIEW_HIDDEN).unwrap();
        phone.att.view(VIEW_VISIBLE).unwrap();
        phone.att.resize(40, 60).unwrap();
        unchanged(&mut desk, &before, &desk_client, &address, &format!("{why}: the phone hidden, back and rotated"));
        // Woken and locked again within the settle: a focus that did not last is none.
        phone.att.view(VIEW_FOCUSED).unwrap();
        phone.att.view(VIEW_HIDDEN).unwrap();
        unchanged(&mut desk, &before, &desk_client, &address, &format!("{why}: the phone flapped"));
        phone.pump(SETTLE);
        assert_eq!((phone.session.frame().cols, phone.session.frame().rows), DESK, "{why}: the phone still fits it");
        drop(phone);
        unchanged(&mut desk, &before, &desk_client, &address, &format!("{why}: the phone closed"));
    }

    // The phone focused (opened in front, tapped, typed into): it is the screen focused last and
    // takes the size. The desktop is told exactly one new grid (the phone's) with its repaint, and
    // the phone lays the program out at its own size. The desktop focused again takes it back.
    desk.att.view(VIEW_VISIBLE).unwrap();
    let mut phone = Screen2::open(&phone_client, &address, PHONE, VIEW_VISIBLE);
    phone.until("the phone draws the desktop's grid", |f| (f.cols, f.rows) == DESK);
    let before = desk.mark();
    unchanged(&mut desk, &before, &desk_client, &address, "the phone attached, not focused");
    phone.att.view(VIEW_FOCUSED).unwrap();
    phone.until("the phone at its own size", |f| (f.cols, f.rows) == PHONE);
    until("the program at the phone's size", LONG, || (size_of(&desk_client, &address) == PHONE).then_some(()));
    desk.until("the desktop told the phone's grid", |f| (f.cols, f.rows) == PHONE);
    desk.pump(SETTLE);
    let grids: Vec<_> = desk.since.iter().filter_map(|e| if let TermEvent::Resized { cols, rows } = e { Some((*cols, *rows)) } else { None }).collect();
    assert_eq!(grids, vec![PHONE], "exactly one new grid for the desktop");
    assert!(desk.since.iter().any(|e| matches!(e, TermEvent::Output(_))), "and its repaint");
    // The phone types: its output is laid out at the phone's width on both.
    desk.since.clear();
    type_keys(&phone.att, "printf 'P-%0230d\\n' 0; echo PHONE$((2+2))\r");
    desk.until("the phone's output on the desktop", |f| shows(f, "PHONE4"));
    phone.until("and on the phone", |f| shows(f, "PHONE4"));
    let f = phone.session.frame();
    let row = (0..f.rows).find(|&r| f.row_text(r).starts_with("P-")).expect("the phone's line");
    assert_eq!(f.row_text(row).trim_end().len(), PHONE.0 as usize, "wrapped at the phone's width");
    // The phone put away, the desktop covered: nothing moves.
    phone.att.view(VIEW_HIDDEN).unwrap();
    desk.att.view(VIEW_HIDDEN).unwrap();
    desk.pump(SETTLE);
    assert!(!desk.since.iter().any(|e| matches!(e, TermEvent::Resized { .. })), "losing the focus hands nothing over");
    assert_eq!(size_of(&desk_client, &address), PHONE);
    // The desktop focused again: its own grid back, once.
    desk.since.clear();
    desk.att.view(VIEW_FOCUSED).unwrap();
    desk.until("the desktop's own grid again", |f| (f.cols, f.rows) == DESK);
    desk.pump(SETTLE);
    let grids: Vec<_> = desk.since.iter().filter_map(|e| if let TermEvent::Resized { cols, rows } = e { Some((*cols, *rows)) } else { None }).collect();
    assert_eq!(grids, vec![DESK], "its own grid back, once");
    assert_eq!(size_of(&desk_client, &address), DESK);
    phone.until("the phone back to the desktop's grid", |f| (f.cols, f.rows) == DESK);
}
