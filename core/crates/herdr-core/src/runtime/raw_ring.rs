//! Bounded raw PTY output ring buffer per terminal.
//!
//! Stores viewer-safe raw PTY bytes with monotonic byte sequence offsets so
//! interactive attach, reconnect, and slow-viewer catch-up can stream raw bytes
//! directly to the client's terminal emulator without running a server-side
//! `ghostty_vt::Terminal` on every byte.
//!
//! When an agent or CLI explicitly requests screen inspection (`rgn read`,
//! `keys`, `mouse`, `stitch`), a `ghostty_vt::Terminal` is lazily materialized
//! by replaying the retained raw bytes and recorded resizes.

use crate::viewers::Display;
use ghostty_vt::Terminal as Screen;
use std::collections::VecDeque;

/// Default per-terminal raw PTY ring buffer capacity (4 MiB).
pub const DEFAULT_RAW_RING_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct RawRing {
    buf: VecDeque<u8>,
    capacity: usize,
    /// Total bytes ever evicted from the front of the ring.
    base_offset: u64,
    /// Total bytes ever pushed into the ring (`base_offset + buf.len() as u64`).
    head_offset: u64,
    /// Terminal `(cols, rows)` at `base_offset` (starting size for replay).
    initial_size: (u16, u16),
    /// Current terminal `(cols, rows)`.
    size: (u16, u16),
    /// Recorded `(byte_offset, cols, rows)` resizes within `base_offset..=head_offset`.
    resizes: VecDeque<(u64, u16, u16)>,
    /// Terminal XTVERSION identity string.
    identity: String,
    /// Current display facts (colors + cell size) from the active viewer.
    display: Option<Display>,
    /// Scrollback byte budget used when lazily materializing a `Screen`.
    history_bytes: usize,
    /// Lightweight DEC private mode flags tracked on the hot path.
    pub alt_screen: bool,
    pub dec_1004: bool,
    pub dec_2004: bool,
    pub dec_2026: bool,
    pub dec_2031: bool,
    /// Last known background luminance (`Some(true)` = light, `Some(false)` = dark).
    pub light_bg: Option<bool>,
}

impl RawRing {
    pub fn new(
        capacity: usize,
        cols: u16,
        rows: u16,
        identity: String,
        history_bytes: usize,
    ) -> Self {
        let size = (cols.max(1), rows.max(1));
        Self {
            buf: VecDeque::new(),
            capacity,
            base_offset: 0,
            head_offset: 0,
            initial_size: size,
            size,
            resizes: VecDeque::new(),
            identity,
            display: None,
            history_bytes,
            alt_screen: false,
            dec_1004: false,
            dec_2004: false,
            dec_2026: false,
            dec_2031: false,
            light_bg: None,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn base_offset(&self) -> u64 {
        self.base_offset
    }

    pub fn head_offset(&self) -> u64 {
        self.head_offset
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    pub fn set_identity(&mut self, identity: String) {
        self.identity = identity;
    }

    pub fn display(&self) -> Option<&Display> {
        self.display.as_ref()
    }

    pub fn set_display(&mut self, display: Option<Display>) {
        self.display = display;
    }

    pub fn history_bytes(&self) -> usize {
        self.history_bytes
    }

    /// Whether `more` bytes can be appended with nothing ever evicted: only
    /// then does `materialize` rebuild the exact screen (an evicted prefix
    /// takes the modes, the alternate screen and the first rows it set with it,
    /// and can cut a sequence in half).
    pub fn fits(&self, more: usize) -> bool {
        self.base_offset == 0 && self.buf.len().saturating_add(more) <= self.capacity
    }

    /// Appends raw PTY output bytes, evicting the oldest bytes if the ring
    /// exceeds `capacity`. Returns the new `head_offset`.
    pub fn push(&mut self, bytes: &[u8]) -> u64 {
        if bytes.is_empty() {
            return self.head_offset;
        }
        if self.capacity == 0 {
            self.head_offset += bytes.len() as u64;
            self.base_offset = self.head_offset;
            self.prune_resizes();
            return self.head_offset;
        }
        if bytes.len() >= self.capacity {
            self.buf.clear();
            let keep = &bytes[bytes.len() - self.capacity..];
            self.buf.extend(keep);
            self.head_offset += bytes.len() as u64;
            self.base_offset = self.head_offset - self.buf.len() as u64;
        } else {
            let overflow = (self.buf.len() + bytes.len()).saturating_sub(self.capacity);
            if overflow > 0 {
                self.buf.drain(..overflow);
                self.base_offset += overflow as u64;
            }
            self.buf.extend(bytes);
            self.head_offset += bytes.len() as u64;
        }
        self.prune_resizes();
        self.head_offset
    }

    fn prune_resizes(&mut self) {
        while self.resizes.front().is_some_and(|&(off, _, _)| off <= self.base_offset) {
            let (_, c, r) = self.resizes.pop_front().expect("checked front");
            self.initial_size = (c, r);
        }
    }

    /// Records a terminal resize at the current `head_offset`.
    pub fn record_resize(&mut self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 || self.size == (cols, rows) {
            return;
        }
        self.size = (cols, rows);
        if self.buf.is_empty() && self.base_offset == self.head_offset {
            self.initial_size = (cols, rows);
            self.resizes.clear();
        } else if self.resizes.back().is_some_and(|&(off, _, _)| off == self.head_offset) {
            // Coalesce consecutive resizes at the same byte offset.
            if let Some(last) = self.resizes.back_mut() {
                last.1 = cols;
                last.2 = rows;
            }
        } else {
            self.resizes.push_back((self.head_offset, cols, rows));
        }
    }

    /// Returns all retained raw bytes (`base_offset..head_offset`).
    pub fn all_bytes(&self) -> Vec<u8> {
        let (a, b) = self.buf.as_slices();
        let mut out = Vec::with_capacity(self.buf.len());
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        out
    }

    /// Returns the trailing raw bytes covering at most `max_lines` newline-delimited
    /// lines, along with whether any prefix bytes were trimmed.
    pub fn tail_lines(&self, max_lines: usize) -> (Vec<u8>, bool) {
        let bytes = self.all_bytes();
        let mut seen = 0usize;
        for i in (0..bytes.len()).rev() {
            if bytes[i] == b'\n' {
                seen += 1;
                if seen > max_lines {
                    return (bytes[i + 1..].to_vec(), true);
                }
            }
        }
        (bytes, false)
    }

    /// Returns raw bytes starting from `offset..head_offset`, along with a
    /// `truncated` flag that is `true` if `offset < base_offset` (meaning some
    /// requested bytes were already evicted and the returned slice starts at
    /// `base_offset`).
    pub fn slice_from(&self, offset: u64) -> (Vec<u8>, bool) {
        let truncated = offset < self.base_offset;
        let start_offset = offset.max(self.base_offset).min(self.head_offset);
        let skip = (start_offset - self.base_offset) as usize;
        let len = self.buf.len().saturating_sub(skip);
        let mut out = Vec::with_capacity(len);
        let (a, b) = self.buf.as_slices();
        if skip < a.len() {
            out.extend_from_slice(&a[skip..]);
            out.extend_from_slice(b);
        } else {
            let b_skip = skip - a.len();
            out.extend_from_slice(&b[b_skip..]);
        }
        (out, truncated)
    }

    /// Lazily materializes a `ghostty_vt::Terminal` by replaying the retained
    /// raw PTY bytes and recorded resizes.
    pub fn materialize(&self) -> Screen {
        let mut screen = Screen::new(self.initial_size.0, self.initial_size.1, self.history_bytes);
        screen.set_xtversion(&self.identity);
        if let Some(display) = &self.display {
            display.apply(&mut screen);
        }
        let bytes = self.all_bytes();
        let mut pos = 0usize;
        for &(off, cols, rows) in &self.resizes {
            let rel = off.saturating_sub(self.base_offset).min(bytes.len() as u64) as usize;
            if rel > pos {
                screen.write(&bytes[pos..rel]);
                pos = rel;
            }
            if cols > 0 && rows > 0 {
                screen.resize(cols, rows);
            }
        }
        if pos < bytes.len() {
            screen.write(&bytes[pos..]);
        }
        if screen.size() != self.size && self.size.0 > 0 && self.size.1 > 0 {
            screen.resize(self.size.0, self.size.1);
        }
        // Discard any responses/notifications generated during replay.
        let _ = screen.take_responses();
        let _ = screen.take_status_reports();
        let _ = screen.take_title_changed();
        screen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_tracks_offsets_and_evicts_oldest_bytes() {
        let mut ring = RawRing::new(8, 80, 24, "test".into(), 1 << 20);
        assert_eq!(ring.base_offset(), 0);
        assert_eq!(ring.head_offset(), 0);
        assert!(ring.is_empty());

        assert_eq!(ring.push(b"hello"), 5);
        assert_eq!(ring.all_bytes(), b"hello");
        assert_eq!(ring.slice_from(2), (b"llo".to_vec(), false));
        assert_eq!(ring.slice_from(5), (Vec::new(), false));

        // Exceeds capacity 8 -> evicts first 3 bytes ("hel")
        assert_eq!(ring.push(b" world"), 11);
        assert_eq!(ring.base_offset(), 3);
        assert_eq!(ring.head_offset(), 11);
        assert_eq!(ring.all_bytes(), b"lo world");
        assert_eq!(ring.slice_from(0), (b"lo world".to_vec(), true));
        assert_eq!(ring.slice_from(3), (b"lo world".to_vec(), false));
        assert_eq!(ring.slice_from(6), (b"world".to_vec(), false));

        // Single push larger than capacity keeps trailing capacity bytes
        assert_eq!(ring.push(b"0123456789abcdef"), 27);
        assert_eq!(ring.base_offset(), 19);
        assert_eq!(ring.all_bytes(), b"89abcdef");
    }

    #[test]
    fn materialize_replays_bytes_and_resizes() {
        let mut ring = RawRing::new(4096, 40, 10, "herdr-test".into(), 1 << 20);
        ring.push(b"line one\r\n");
        ring.record_resize(80, 24);
        ring.push(b"\x1b[32mline two\x1b[0m\r\n\x1b[?2004h");
        let screen = ring.materialize();
        assert_eq!(screen.size(), (80, 24));
        let text = screen.plain_text();
        assert!(text.contains("line one"), "{text:?}");
        assert!(text.contains("line two"), "{text:?}");
        assert!(screen.dec_mode(2004));
    }
}
