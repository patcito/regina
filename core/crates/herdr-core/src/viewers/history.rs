//! Deferred history for a viewer that opted in (`deferred_history`): the first
//! paint is the screen alone, READY follows it, then the scrollback goes out
//! in HISTORY frames, newest first, as credit allows, and HISTORY_END closes it.
//!
//! The rows come from the live terminal, a chunk at a time under the state
//! lock, so a large scrollback is never formatted (or copied) in one go. An
//! anchor on the next row to send keeps its place while output scrolls the
//! terminal; the rows that scroll in after the attach reach the viewer as
//! live output, so it never gets a row twice.

use crate::runtime::{Core, State};
use crate::wire::{self, Conn};
use ghostty_vt::{Anchor, Terminal};
use std::sync::Arc;
use std::sync::atomic::Ordering;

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
    Done,
}

impl Feed {
    /// Up to `history` lines above the screen, and how many that is.
    pub(crate) fn start(screen: &Terminal, history: usize) -> (Feed, u32) {
        let want = u32::try_from(history).unwrap_or(u32::MAX);
        let (source, lines) = if want == 0 {
            (Source::Done, 0)
        } else if screen.alt_screen() {
            match screen.primary() {
                Some(primary) => {
                    let end = primary.history_lines();
                    (Source::Copy(primary, end), want.min(end))
                }
                None => (Source::Done, 0),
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

    /// The next frame: a HISTORY chunk, or HISTORY_END once nothing more can come
    /// (all sent, the terminal is gone, or its rows were dropped meanwhile).
    pub(crate) fn next(&mut self, screen: Option<&Terminal>) -> (u8, Vec<u8>) {
        loop {
            if self.left == 0 {
                self.source = Source::Done;
            }
            let (term, to) = match &mut self.source {
                Source::Done => return (wire::HISTORY_END, self.sent.to_le_bytes().to_vec()),
                Source::Copy(term, end) => (&*term, *end),
                Source::Live(anchor) => {
                    let row = anchor.history_row();
                    match (screen, row) {
                        // A full-screen app took over: what is left is on its hidden main screen.
                        (Some(screen), Some(row)) if screen.alt_screen() => {
                            self.source = screen.primary().map_or(Source::Done, |p| Source::Copy(p, row + 1));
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
                Source::Done => false,
            };
            if !moved {
                self.source = Source::Done;
            }
            self.left -= n;
            self.sent += n;
            return (wire::HISTORY, wire::encode_history(n, cols, &vt));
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
                if !conn.outbox().history_room(v.channel) {
                    waiting = true;
                    continue;
                }
                let (kind, payload) = feed.next(screens.get(id));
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

    fn drain(feed: &mut Feed, screen: &Terminal) -> Vec<(u8, Vec<u8>)> {
        let mut frames = Vec::new();
        loop {
            let frame = feed.next(Some(screen));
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
        let (kind, first) = feed.next(Some(&t));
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
        let mut frames = vec![feed.next(Some(&t))];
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
        let first = feed.next(Some(&t));
        t.write(b"\x1bc");
        let rest = drain(&mut feed, &t);
        let (chunk, _, _) = wire::decode_history(&first.1).unwrap();
        assert_eq!(rest, [(wire::HISTORY_END, chunk.to_le_bytes().to_vec())]);
        assert_eq!(feed.next(None).0, wire::HISTORY_END, "no screen: nothing more");

        // Nothing asked or nothing there: READY says 0 and the end comes at once.
        let empty = Terminal::new(40, 5, 1 << 20);
        for (screen, history) in [(&t, 0), (&empty, 100)] {
            let (mut feed, n) = Feed::start(screen, history);
            assert_eq!(n, 0);
            assert_eq!(feed.next(Some(screen)), (wire::HISTORY_END, 0u32.to_le_bytes().to_vec()));
        }
    }
}
