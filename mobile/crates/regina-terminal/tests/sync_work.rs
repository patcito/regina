//! The server's output applied off the thread that draws typing (docs/instant-typing.md, "Typing comes
//! first"): a session in the background mode hands out the work that reads its whole scrollback, and
//! the result is the one the session reaches doing it all in place.
//!
//! - History put in above the scrollback is rebuilt from a job that needs nothing of the session; the
//!   output written meanwhile is replayed onto it, and a terminal that changed under it (a resize) keeps
//!   its own and takes the rows again later. Either way the text is the same as the in-place path's.
//! - That job, and find's rescans, wait for typing to pause.
//! - A synchronized redraw that ends in the chunk that begins it keeps no frame (the whole grid read
//!   for nothing): applying an agent's animation costs what parsing it does.

use std::time::{Duration, Instant};

use regina_terminal::regina_frame::frame::modes;
use regina_terminal::{RecordingLink, Settings, StreamEvent, TYPING_PAUSE, TerminalSession};

type S = TerminalSession<RecordingLink>;

fn session(background: bool) -> S {
    let mut s = TerminalSession::new(40, 10, RecordingLink::new(true), Settings::default()).unwrap();
    s.set_background(background);
    s
}

fn lines(prefix: &str, n: usize) -> Vec<u8> {
    (0..n).map(|i| format!("{prefix} {i}\r\n")).collect::<String>().into_bytes()
}

/// A HISTORY chunk of `n` rows (no line break after the last).
fn chunk(prefix: &str, n: u32) -> StreamEvent {
    let vt = (0..n).map(|i| format!("{prefix} {i}")).collect::<Vec<_>>().join("\r\n");
    StreamEvent::History { lines: n, cols: 40, vt: vt.into_bytes() }
}

fn both(a: &mut S, b: &mut S, ev: StreamEvent, now: Instant) {
    a.ingest(ev.clone(), now);
    b.ingest(ev, now);
}

#[test]
fn history_rebuilt_off_the_session_with_output_replayed_reads_as_history_put_in_at_once() {
    let now = Instant::now();
    let (mut at_once, mut bg) = (session(false), session(true));
    both(&mut at_once, &mut bg, StreamEvent::Data(lines("own", 30)), now);
    both(&mut at_once, &mut bg, StreamEvent::Ready { lines: 200 }, now);
    both(&mut at_once, &mut bg, chunk("older", 200), now);
    assert_ne!(at_once.all_text(), bg.all_text(), "the background session waits for its job");
    let job = bg.take_history_job_now().expect("a job");
    assert!(bg.take_history_job_now().is_none(), "one at a time");
    // Output arrives while the job runs: written to the terminal, and replayed onto the rebuilt one.
    both(&mut at_once, &mut bg, StreamEvent::Data(lines("meanwhile", 25)), now);
    let built = job.build();
    assert!(bg.apply_history(built).frame);
    both(&mut at_once, &mut bg, StreamEvent::HistoryEnd { lines: 200 }, now);
    assert_eq!(bg.all_text(), at_once.all_text());
    assert!(bg.all_text().contains("older 0\n") && bg.all_text().contains("meanwhile 24"));
    let (fa, fb) = (at_once.frame(), bg.frame());
    assert_eq!((fb.row_base, fb.modes & modes::HISTORY_LOADING), (fa.row_base, 0), "row ids name the same text");
    assert_eq!(bg.work().history_built, 0, "the rebuild was the job's");
    assert!(at_once.work().history_built > 0);
}

#[test]
fn a_terminal_resized_under_its_history_rebuild_keeps_its_own_and_takes_the_rows_again() {
    let now = Instant::now();
    let (mut at_once, mut bg) = (session(false), session(true));
    both(&mut at_once, &mut bg, StreamEvent::Data(lines("own", 30)), now);
    both(&mut at_once, &mut bg, StreamEvent::Ready { lines: 100 }, now);
    both(&mut at_once, &mut bg, chunk("older", 100), now);
    let job = bg.take_history_job_now().expect("a job");
    both(&mut at_once, &mut bg, StreamEvent::Resized { cols: 40, rows: 8 }, now);
    assert!(!bg.apply_history(job.build()).frame, "built for the old grid: not applied");
    assert!(bg.frame().modes & modes::HISTORY_LOADING != 0, "the rows wait to be taken again");
    let job = bg.take_history_job_now().expect("the rows again");
    assert!(bg.apply_history(job.build()).frame);
    both(&mut at_once, &mut bg, StreamEvent::HistoryEnd { lines: 100 }, now);
    assert_eq!(bg.all_text(), at_once.all_text());
    assert_eq!(bg.frame().modes & modes::HISTORY_LOADING, 0);
}

#[test]
fn the_work_that_reads_the_whole_scrollback_waits_for_typing_to_pause() {
    let t0 = Instant::now();
    let mut s = session(true);
    s.ingest(StreamEvent::Data(lines("needle", 20)), t0);
    s.ingest(StreamEvent::PtyState { flags: 0, ack_seq: 0 }, t0);
    s.find_open(t0);
    s.find_set("needle", false, false, t0);
    assert_eq!(s.find_state().total, 20);
    s.ingest(StreamEvent::Ready { lines: 10 }, t0);
    s.ingest(chunk("older", 10), t0);
    s.text("x", t0);
    s.ingest(StreamEvent::Data(lines("needle more", 5)), t0);
    let soon = t0 + TYPING_PAUSE / 2;
    let later = t0 + TYPING_PAUSE + Duration::from_millis(1);
    // The drawing thread's clock never rescans in the background mode.
    s.tick(later + Duration::from_secs(1));
    assert_eq!(s.find_state().total, 20, "tick leaves it to the sync work");
    assert!(s.next_sync_deadline().is_some_and(|d| d >= t0 + TYPING_PAUSE), "due once typing paused");
    assert!(!s.sync_find(soon).frame && s.take_history_job(soon).is_none(), "nothing while typing");
    let job = s.take_history_job(later).expect("typing paused: the history job");
    s.apply_history(job.build());
    assert!(s.sync_find(later).frame);
    assert_eq!(s.find_state().total, 25);
    assert!(s.all_text().contains("older 0"));
}

#[test]
fn a_synchronized_redraw_finished_in_its_own_chunk_keeps_no_frame() {
    let now = Instant::now();
    let mut s = session(false);
    let redraw = |n: usize| format!("\x1b[?2026h\x1b[H\x1b[2Kframe {n}\x1b[?2026l").into_bytes();
    s.ingest(StreamEvent::Data(redraw(0)), now);
    let before = s.work().frames;
    // An agent's animation: forty redraws, each finished, in one chunk.
    let many: Vec<u8> = (1..=40).flat_map(redraw).collect();
    s.ingest(StreamEvent::Data(many), now);
    assert_eq!(s.work().frames, before, "no frame kept for redraws nobody sees");
    assert_eq!(s.frame().row_text(0).trim_end(), "frame 40");
    // A chunk that leaves a redraw open keeps the last finished screen, as before.
    let mut open = redraw(41);
    open.extend(b"\x1b[?2026h\x1b[H\x1b[2Khalf");
    s.ingest(StreamEvent::Data(open), now);
    assert_eq!(s.frame().row_text(0).trim_end(), "frame 41", "the frame from before the open redraw");
    s.ingest(StreamEvent::Data(b" done\x1b[?2026l".to_vec()), now);
    assert_eq!(s.frame().row_text(0).trim_end(), "half done");
}
