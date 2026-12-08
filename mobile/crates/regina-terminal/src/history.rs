//! Deferred history (regina-core's `deferred_history` attach, the desktop's
//! `HistoryLoad`): the screen arrives first, then the scrollback in chunks,
//! newest chunk first. libghostty cannot insert rows above its scrollback,
//! so the terminal takes older rows by being rebuilt: a new one gets those
//! rows, then the old one's own scrollback and screen, repainted with its
//! modes, cursor and title (`ghostty_vt::Terminal::paint`, what the core
//! itself sends a fresh viewer).

use regina_vt::ghostty_vt;

/// One `HISTORY` frame, kept until it can be put in.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Chunk {
    lines: u32,
    cols: u16,
    vt: Vec<u8>,
}

/// History that a `deferred_history` attach sends after the screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryLoad {
    /// Lines READY announced.
    pub announced: u32,
    /// Lines received so far.
    pub received: u32,
    /// Chunks not yet above the scrollback, newest first, as they came: the
    /// alternate screen hides the scrollback, so they wait for its end.
    pending: Vec<Chunk>,
    /// HISTORY_END came.
    pub done: bool,
    /// Rows taken to be put in off the session's own thread and given back (the terminal changed under the
    /// rebuild, [`crate::TerminalSession::apply_history`]): newer than every chunk still pending, so they
    /// go last, right above the scrollback.
    restored: Option<Vec<u8>>,
}

/// A chunk is refused past these (the sender's chunking policy does not bound memory here).
const MAX_CHUNK_LINES: u32 = 4096;
const MAX_CHUNK_CELLS: u32 = 1 << 20;

impl HistoryLoad {
    /// READY announced `announced` lines.
    pub fn new(announced: u32) -> Self {
        HistoryLoad { announced, ..Default::default() }
    }

    /// One HISTORY frame.
    pub fn add(&mut self, lines: u32, cols: u16, vt: Vec<u8>) {
        self.received = self.received.saturating_add(lines);
        if !vt.is_empty() {
            self.pending.push(Chunk { lines, cols, vt });
        }
    }

    /// Whether chunks wait to be put in.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || self.restored.is_some()
    }

    /// Whether the load is over (every chunk in, the end announced).
    pub fn finished(&self) -> bool {
        self.done && !self.has_pending()
    }

    /// The waiting chunks as one run of rows, oldest first.
    pub fn take_older(&mut self) -> Option<Vec<u8>> {
        let mut chunks: Vec<Vec<u8>> =
            self.pending.drain(..).rev().map(|c| chunk_rows(c.vt, c.lines, c.cols)).filter(|c| !c.is_empty()).collect();
        chunks.extend(self.restored.take());
        (!chunks.is_empty()).then(|| chunks.join(&b"\r\n"[..]))
    }

    /// Rows [`Self::take_older`] gave that were not put in after all: they are taken again next time.
    pub fn restore(&mut self, older: Vec<u8>) {
        self.restored = Some(match self.restored.take() {
            Some(newer) => [older, newer].join(&b"\r\n"[..]),
            None => older,
        });
    }

    /// What the top of the history says while it loads.
    pub fn label(&self) -> String {
        if self.announced == 0 {
            "Loading history…".into()
        } else {
            format!("Loading history… {} of {} lines", self.received.min(self.announced), self.announced)
        }
    }
}

/// A chunk's rows, its trailing blank rows restored (the formatter omits
/// them; the frame's count is authoritative). A chunk of another width than
/// the terminal's is written as it is and wraps where it is wider, which is
/// how the terminal would have reflowed it. Refused (empty) when its
/// geometry is out of bounds or it has more rows than it says.
fn chunk_rows(mut chunk: Vec<u8>, lines: u32, cols: u16) -> Vec<u8> {
    let encoded = chunk.windows(2).filter(|pair| *pair == b"\r\n").count() as u32 + 1;
    if lines == 0 || lines > MAX_CHUNK_LINES || cols == 0 || lines * u32::from(cols) > MAX_CHUNK_CELLS || encoded > lines {
        return Vec::new();
    }
    for _ in encoded..lines {
        chunk.extend(b"\r\n");
    }
    chunk.extend(b"\x1b[0m");
    chunk
}

/// The pen reset, then every row written so far pushed up into the
/// scrollback and the screen cleared.
pub fn push_into_scrollback(out: &mut Vec<u8>, rows: u16) {
    out.extend(b"\x1b[0m\r\n");
    out.extend(b"\n".repeat(rows.saturating_sub(1) as usize));
    out.extend(b"\x1b[H\x1b[2J");
}

/// `term` rebuilt with `older` (VT rows, oldest first) above its own
/// scrollback, same size and scrollback limit; `None` on the alternate
/// screen (its scrollback is hidden until the program leaves it). The
/// caller re-applies its theme, cell size and view position.
pub fn with_history_above(term: &ghostty_vt::Terminal, older: &[u8], scrollback_bytes: usize) -> Option<ghostty_vt::Terminal> {
    history_source(term, older).map(|(out, cols, rows)| history_build(&out, cols, rows, scrollback_bytes))
}

/// The first half of [`with_history_above`]: what the rebuilt terminal is written with (`older`, then
/// `term`'s own scrollback and screen), and its size. Reads `term`; the heavy half, [`history_build`],
/// needs nothing of it, so it can run while `term` takes more output (replayed onto the result after).
pub fn history_source(term: &ghostty_vt::Terminal, older: &[u8]) -> Option<(Vec<u8>, u16, u16)> {
    if term.alt_screen() {
        return None;
    }
    let (cols, rows) = term.size();
    let mut out = b"\x1b[0m".to_vec();
    out.extend(older);
    // Its own scrollback after the older rows, then the screen alone, as the
    // desktop's `with_history_above` writes them.
    let own = term.history_lines();
    if own > 0 {
        out.extend(b"\x1b[0m\r\n");
        out.extend(term.history_vt(0, own));
    }
    push_into_scrollback(&mut out, rows);
    out.extend(term.paint(0));
    Some((out, cols, rows))
}

/// The second half of [`with_history_above`]: a new terminal written with [`history_source`]'s bytes.
pub fn history_build(out: &[u8], cols: u16, rows: u16, scrollback_bytes: usize) -> ghostty_vt::Terminal {
    let mut fresh = ghostty_vt::Terminal::new(cols, rows, scrollback_bytes);
    fresh.write(out);
    // The repaint asked nothing of the program: drop what it would answer.
    let _ = fresh.take_responses();
    let _ = fresh.take_title_changed();
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_rows(t: &ghostty_vt::Terminal) -> Vec<String> {
        let mut lines: Vec<String> = t.plain_text().lines().map(|l| l.trim_end().to_owned()).collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    #[test]
    fn chunks_join_oldest_first_above_the_scrollback() {
        let mut t = ghostty_vt::Terminal::new(20, 3, 1 << 20);
        t.write(b"s1\r\ns2\r\ns3\r\n$ ls\r\nout\r\n$ ");
        t.write(b"\x1b]2;the title\x1b\\");
        let mut load = HistoryLoad::new(4);
        load.add(2, 20, b"\x1b[0mh3\r\nh4\x1b[0m".to_vec());
        load.add(2, 20, b"h1\r\nh2".to_vec());
        assert_eq!(load.label(), "Loading history… 4 of 4 lines");
        assert!(!load.finished());
        load.done = true;
        let older = load.take_older().expect("rows");
        assert!(load.finished());
        let fresh = with_history_above(&t, &older, 1 << 20).expect("primary screen");
        assert_eq!(all_rows(&fresh), ["h1", "h2", "h3", "h4", "s1", "s2", "s3", "$ ls", "out", "$"]);
        assert_eq!(fresh.cursor_xy(), t.cursor_xy());
        assert_eq!(fresh.title(), "the title");
        assert_eq!(fresh.scrollbar().total, t.scrollbar().total + 4);
    }

    #[test]
    fn trailing_blank_rows_count_and_oversized_chunks_are_refused() {
        assert_eq!(chunk_rows(b"a".to_vec(), 3, 10), b"a\r\n\r\n\x1b[0m".to_vec());
        assert!(chunk_rows(b"a\r\nb\r\nc".to_vec(), 2, 10).is_empty(), "more rows than it says");
        assert!(chunk_rows(b"a".to_vec(), 0, 10).is_empty());
        assert!(chunk_rows(b"a".to_vec(), 5000, 10).is_empty());
        assert!(chunk_rows(b"a".to_vec(), 4000, 500).is_empty());
        let mut load = HistoryLoad::new(0);
        assert_eq!(load.label(), "Loading history…");
        load.add(1, 10, Vec::new());
        assert_eq!(load.received, 1);
        assert!(!load.has_pending(), "an empty chunk only counts");
    }

    #[test]
    fn the_alternate_screen_waits() {
        let mut t = ghostty_vt::Terminal::new(20, 3, 1 << 20);
        t.write(b"$ vim\r\n\x1b[?1049hVIM");
        assert!(with_history_above(&t, b"h1", 1 << 20).is_none());
    }
}
