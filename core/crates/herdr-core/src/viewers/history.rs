//! Deferred history for a viewer that opted in (`deferred_history`): the first
//! paint is the screen alone, READY follows it, then the scrollback goes out
//! in HISTORY frames, newest first, as credit allows, and HISTORY_END closes it.
//!
//! The rows come from the live terminal, a chunk at a time under the state
//! lock, so a large scrollback is never formatted (or copied) in one go. An
//! anchor on the next row to send keeps its place while output scrolls the
//! terminal; the rows that scroll in after the attach reach the viewer as
//! live output, so it never gets a row twice.
//!
//! Behind a full-screen app the main screen cannot be formatted live, so its
//! history comes from a copy. Nothing about that copy is on the way to READY:
//! the count comes from the screens alone, and the copy is taken after READY
//! (the encode under the lock, the decode on a thread of its own).

use crate::runtime::{Core, State};
use crate::wire::{self, Conn};
use ghostty_vt::{Anchor, Terminal};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;

/// About this many bytes of text per chunk, whatever the width.
const CHUNK_CELLS: u32 = 32 * 1024;

pub(crate) struct Feed {
    source: Source,
    /// Lines still owed.
    left: u32,
    sent: u32,
}

enum Source {
    /// The next row to send, newest first, on the live main screen.
    Live(Anchor),
    /// A copy of the main screen taken while a full-screen app hides it:
    /// rows below `end` are still owed.
    Copy(Terminal, u32),
    /// Behind a full-screen app since the attach: the copy is not taken yet.
    Hidden,
    /// The copy is being decoded off the lock; `None` end: all of its history.
    Decoding(mpsc::Receiver<Option<Terminal>>, Option<u32>),
    Done,
}

/// Decodes a snapshot of `screen` on its own thread, as its main screen, and wakes `conn`'s writer.
fn decode_primary(screen: &Terminal, end: Option<u32>, conn: &Arc<Conn>) -> Source {
    let Some(snapshot) = screen.snapshot() else { return Source::Done };
    let (tx, rx) = mpsc::channel();
    let conn = conn.clone();
    std::thread::spawn(move || {
        let primary = Terminal::restore(&snapshot, usize::MAX).map(|mut t| {
            t.write(b"\x18\x1b[?1049l");
            t
        });
        let _ = tx.send(primary);
        conn.history.store(true, Ordering::SeqCst);
        conn.wake.notify_one();
    });
    Source::Decoding(rx, end)
}

impl Feed {
    /// Up to `history` lines above the screen, and how many that is.
    pub(crate) fn start(screen: &Terminal, history: usize) -> (Feed, u32) {
        let want = u32::try_from(history).unwrap_or(u32::MAX);
        let (source, lines) = if want == 0 {
            (Source::Done, 0)
        } else if screen.alt_screen() {
            match want.min(screen.history_lines()) {
                0 => (Source::Done, 0),
                lines => (Source::Hidden, lines),
            }
        } else {
            let end = screen.history_lines();
            match end.checked_sub(1).and_then(|newest| screen.anchor(newest)) {
                Some(anchor) => (Source::Live(anchor), want.min(end)),
                None => (Source::Done, 0),
            }
        };
        (Feed { source, left: lines, sent: 0 }, lines)
    }

    fn finished(&self) -> bool {
        self.left == 0 || matches!(self.source, Source::Done)
    }

    /// The next frame: a HISTORY chunk, or HISTORY_END once nothing more can come
    /// (all sent, the terminal is gone, or its rows were dropped meanwhile).
    /// None: a copy is still being decoded; `conn` is woken when it is done.
    pub(crate) fn next(&mut self, screen: Option<&Terminal>, conn: &Arc<Conn>) -> Option<(u8, Vec<u8>)> {
        loop {
            if self.left == 0 {
                self.source = Source::Done;
            }
            let (term, to) = match &mut self.source {
                Source::Done => return Some((wire::HISTORY_END, self.sent.to_le_bytes().to_vec())),
                Source::Copy(term, end) => (&*term, *end),
                Source::Hidden => {
                    // Still behind the app: its main screen has not changed since the attach.
                    self.source = match screen {
                        Some(screen) if screen.alt_screen() => decode_primary(screen, None, conn),
                        _ => Source::Done,
                    };
                    continue;
                }
                Source::Decoding(rx, end) => match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return None,
                    Ok(Some(primary)) => {
                        let end = end.unwrap_or_else(|| primary.history_lines());
                        self.source = Source::Copy(primary, end);
                        continue;
                    }
                    Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                        self.source = Source::Done;
                        continue;
                    }
                },
                Source::Live(anchor) => {
                    let row = anchor.history_row();
                    match (screen, row) {
                        // A full-screen app took over: what is left is on its hidden main screen.
                        (Some(screen), Some(row)) if screen.alt_screen() => {
                            self.source = decode_primary(screen, Some(row + 1), conn);
                            continue;
                        }
                        (Some(screen), Some(row)) => (screen, row + 1),
                        _ => {
                            self.source = Source::Done;
                            continue;
                        }
                    }
                }
            };
            let cols = term.size().0;
            let n = (CHUNK_CELLS / u32::from(cols.max(1))).clamp(16, 4096).min(self.left).min(to);
            if n == 0 {
                self.source = Source::Done;
                continue;
            }
            let from = to - n;
            let vt = term.history_vt(from, to);
            let moved = match &mut self.source {
                _ if from == 0 => false,
                Source::Live(anchor) => anchor.set(screen.expect("a live source has its screen"), from - 1),
                Source::Copy(_, end) => {
                    *end = from;
                    true
                }
                Source::Hidden | Source::Decoding(..) | Source::Done => false,
            };
            if !moved {
                self.source = Source::Done;
            }
            self.left -= n;
            self.sent += n;
            return Some((wire::HISTORY, wire::encode_history(n, cols, &vt)));
        }
    }
}

impl Core {
    /// Queues the next history chunk of every viewer on `conn` with room for one.
    pub fn prepare_history(&self, conn: &Arc<Conn>) {
        // Most wakes have no history to send: they must not wait while output is parsed.
        if !conn.history.load(Ordering::SeqCst) {
            return;
        }
        let mut st = self.lock();
        let State { screens, viewers, .. } = &mut *st;
        let mut waiting = false;
        for (id, vs) in viewers.iter_mut() {
            for v in vs.iter_mut().filter(|v| Arc::ptr_eq(&v.conn, conn)) {
                let Some(feed) = v.history.as_mut() else { continue };
                if !conn.outbox().history_room(v.channel, feed.finished()) {
                    waiting = true;
                    continue;
                }
                let Some((kind, payload)) = feed.next(screens.get(id).as_deref(), conn) else {
                    waiting = true;
                    continue;
                };
                if kind == wire::HISTORY_END {
                    v.history = None;
                } else {
                    waiting = true;
                }
                conn.with(|out| out.history(v.channel, wire::encode(v.channel, kind, &payload)));
            }
        }
        conn.history.store(waiting, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(chunks: &[(u8, Vec<u8>)]) -> Vec<String> {
        let mut out = Vec::new();
        for (_, payload) in chunks.iter().filter(|(k, _)| *k == wire::HISTORY) {
            let (n, cols, vt) = wire::decode_history(payload).unwrap();
            let mut v = Terminal::new(cols, n as u16, 1 << 20);
            v.write(vt);
            let mut chunk: Vec<String> = v.screen_rows().into_iter().map(|r| r.trim_end().to_string()).collect();
            chunk.extend(out);
            out = chunk;
        }
        out
    }

    fn next(feed: &mut Feed, screen: Option<&Terminal>) -> (u8, Vec<u8>) {
        let conn = Arc::new(Conn::default());
        loop {
            match feed.next(screen, &conn) {
                Some(frame) => return frame,
                None => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
    }

    fn drain(feed: &mut Feed, screen: &Terminal) -> Vec<(u8, Vec<u8>)> {
        let mut frames = Vec::new();
        loop {
            let frame = next(feed, Some(screen));
            let end = frame.0 == wire::HISTORY_END;
            frames.push(frame);
            if end {
                return frames;
            }
        }
    }

    #[test]
    fn history_goes_newest_first_and_ignores_rows_that_scroll_in_meanwhile() {
        let mut t = Terminal::new(1000, 5, 64 << 20);
        for i in 0..200 {
            t.write(format!("line {i}\r\n").as_bytes());
        }
        let (mut feed, n) = Feed::start(&t, 150);
        assert_eq!(n, 150);
        let (kind, first) = next(&mut feed, Some(&t));
        assert_eq!(kind, wire::HISTORY);
        let (chunk, cols, _) = wire::decode_history(&first).unwrap();
        assert_eq!((chunk, cols), (32, 1000), "32 KiB of cells at 1000 columns");
        // Live output after the attach reaches the viewer as output, not history.
        t.write(b"late 1\r\nlate 2\r\n");
        let mut frames = vec![(kind, first)];
        frames.extend(drain(&mut feed, &t));
        let got = lines(&frames);
        let want: Vec<String> = (46..196).map(|i| format!("line {i}")).collect();
        assert_eq!(got, want);
        assert_eq!(frames.last().unwrap(), &(wire::HISTORY_END, 150u32.to_le_bytes().to_vec()));
        assert!(frames.iter().all(|(k, p)| *k != wire::HISTORY || p.len() < 64 * 1024));
    }

    #[test]
    fn a_full_screen_app_starting_mid_stream_and_a_dropped_row_are_handled() {
        let mut t = Terminal::new(40, 5, 64 << 20);
        for i in 0..2000 {
            t.write(format!("line {i}\r\n").as_bytes());
        }
        let (mut feed, n) = Feed::start(&t, usize::MAX);
        assert_eq!(n, t.history_lines());
        let mut frames = vec![next(&mut feed, Some(&t))];
        t.write(b"\x1b[?1049hFULL SCREEN");
        frames.extend(drain(&mut feed, &t));
        let got = lines(&frames);
        assert_eq!(got.len() as u32, n);
        assert_eq!(got.last().unwrap(), "line 1995");
        assert_eq!(got[0], "line 0");

        // On the alternate screen from the start: the hidden main screen's history.
        let (mut feed, n) = Feed::start(&t, 3);
        assert_eq!(n, 3);
        assert_eq!(lines(&drain(&mut feed, &t)), ["line 1993", "line 1994", "line 1995"]);

        // Its rows dropped (a reset): the history ends early, saying how much came.
        let mut t = Terminal::new(40, 5, 64 << 20);
        for i in 0..2000 {
            t.write(format!("line {i}\r\n").as_bytes());
        }
        let (mut feed, _) = Feed::start(&t, usize::MAX);
        let first = next(&mut feed, Some(&t));
        t.write(b"\x1bc");
        let rest = drain(&mut feed, &t);
        let (chunk, _, _) = wire::decode_history(&first.1).unwrap();
        assert_eq!(rest, [(wire::HISTORY_END, chunk.to_le_bytes().to_vec())]);
        assert_eq!(next(&mut feed, None).0, wire::HISTORY_END, "no screen: nothing more");

        // Nothing asked or nothing there: READY says 0 and the end comes at once.
        let empty = Terminal::new(40, 5, 1 << 20);
        for (screen, history) in [(&t, 0), (&empty, 100)] {
            let (mut feed, n) = Feed::start(screen, history);
            assert_eq!(n, 0);
            assert_eq!(next(&mut feed, Some(screen)), (wire::HISTORY_END, 0u32.to_le_bytes().to_vec()));
        }
    }

    #[test]
    fn behind_a_full_screen_app_the_attach_does_not_copy_the_history() {
        let mut t = Terminal::new(100, 30, 256 << 20);
        for i in 0..100_000 {
            t.write(format!("\x1b[3{}mline {i} {}\x1b[0m\r\n", i % 7 + 1, "x".repeat(80)).as_bytes());
        }
        t.write(b"\x1b[?1049hvim");
        let copy = std::time::Instant::now();
        let full = Terminal::restore(&t.snapshot().unwrap(), usize::MAX).unwrap();
        let copy = copy.elapsed();
        let attach = std::time::Instant::now();
        let paint = t.paint(0);
        let (mut feed, n) = Feed::start(&t, 2000);
        let attach = attach.elapsed();
        assert!(attach * 4 < copy, "attach {attach:?} must not scale with the history (a copy takes {copy:?})");
        assert_eq!(n, 2000);
        assert!(paint.len() < 64 * 1024);
        drop(full);
        // The copy comes after READY, off the attach path, and the lines are right.
        let got = lines(&drain(&mut feed, &t));
        let want: Vec<String> = (97_971..=99_970).map(|i| format!("line {i} {}", "x".repeat(80))).collect();
        assert_eq!(got.len(), 2000);
        assert_eq!(got.last(), want.last());
        assert_eq!(got.first(), want.first());

        // The app left before the copy was taken: the history ends at once, saying so.
        let (mut feed, n) = Feed::start(&t, 10);
        assert_eq!(n, 10);
        t.write(b"\x1b[?1049lback\r\n");
        assert_eq!(drain(&mut feed, &t), [(wire::HISTORY_END, 0u32.to_le_bytes().to_vec())]);
    }
}
