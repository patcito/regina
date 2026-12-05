//! Streaming snapshots: encode a terminal into a writer and restore it from a
//! reader, its renderable state first and only as much history as asked for.
//! A parked terminal lives in one of these; nothing holds a whole snapshot.

use super::{CONTINUATION_MAX_BYTES, Rgb, Terminal, ffi};
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::ptr;

#[repr(C)]
struct Reader {
    read: extern "C" fn(*mut c_void, *mut u8, usize, *mut usize) -> bool,
    userdata: *mut c_void,
}

#[repr(C)]
struct Writer {
    write: extern "C" fn(*mut c_void, *const u8, usize) -> bool,
    userdata: *mut c_void,
}

#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    size: usize,
    compression_supported: bool,
    primary: [u64; 6],
    alternate: [u64; 6],
}

const NO_VALUE: i32 = -4;
const OPT_MAX_CONTINUATION_BYTES: i32 = 0;
const OPT_RETAIN_CONTINUATION: i32 = 1;
const DATA_PROGRESS_ROWS: i32 = 6;
const DATA_SCROLLBACK_MAX_BYTES: i32 = 34;
const DATA_MEMORY_USAGE: i32 = 42;
/// Index of resident and image bytes in a screen's memory fields.
const RESIDENT: usize = 2;
const IMAGES: usize = 5;

unsafe extern "C" {
    fn ghostty_snapshot_encode(t: ffi::Terminal, w: Writer) -> i32;
    fn ghostty_snapshot_decoder_new(alloc: *const c_void, out: *mut ffi::Decoder, r: Reader) -> i32;
    fn ghostty_snapshot_decoder_set(d: ffi::Decoder, opt: i32, value: *const c_void) -> i32;
    fn ghostty_snapshot_decoder_ready(d: ffi::Decoder, out: *mut ffi::Terminal) -> i32;
    fn ghostty_snapshot_decoder_next(d: ffi::Decoder) -> i32;
    fn ghostty_snapshot_decoder_get(d: ffi::Decoder, data: i32, out: *mut c_void) -> i32;
}

/// What the core told a terminal that its snapshot does not carry: the
/// XTVERSION it reports, the viewer's cell size and theme, and its
/// scrollback limit. Restoring puts them back, so queries answer the same.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    xtversion: String,
    cell: (u32, u32),
    dark: bool,
    colors: [Option<Rgb>; 3],
    scrollback_bytes: usize,
}

extern "C" fn write_to(ud: *mut c_void, data: *const u8, len: usize) -> bool {
    let (w, error) = unsafe { &mut *ud.cast::<(&mut dyn Write, Option<io::Error>)>() };
    match w.write_all(unsafe { std::slice::from_raw_parts(data, len) }) {
        Ok(()) => true,
        Err(e) => {
            *error = Some(e);
            false
        }
    }
}

extern "C" fn read_from(ud: *mut c_void, buf: *mut u8, cap: usize, out: *mut usize) -> bool {
    let r = unsafe { &mut *ud.cast::<&mut dyn Read>() };
    match r.read(unsafe { std::slice::from_raw_parts_mut(buf, cap) }) {
        Ok(n) => {
            unsafe { *out = n };
            true
        }
        Err(_) => false,
    }
}

impl Terminal {
    /// Streams a complete snapshot (screens, scrollback, modes, cursor,
    /// title, colors, unfinished escape sequence) into `w`.
    pub fn encode_to(&self, w: &mut dyn Write) -> io::Result<()> {
        let mut state: (&mut dyn Write, Option<io::Error>) = (w, None);
        let writer = Writer { write: write_to, userdata: (&raw mut state).cast() };
        let rc = unsafe { ghostty_snapshot_encode(self.raw, writer) };
        match (rc, state.1) {
            (ffi::SUCCESS, _) => Ok(()),
            (_, Some(e)) => Err(e),
            (rc, None) => Err(io::Error::other(format!("snapshot encode failed ({rc})"))),
        }
    }

    /// Restores a snapshot written by `encode_to`, with `facts` from the
    /// terminal it came from. `history`: scrollback rows to restore at least
    /// (`None`: all of it). `None` if it doesn't decode.
    pub fn decode_from(src: &mut dyn Read, facts: &Facts, history: Option<u64>) -> Option<Terminal> {
        let mut src = src;
        let reader = Reader { read: read_from, userdata: (&raw mut src).cast() };
        let mut d = ptr::null_mut();
        if unsafe { ghostty_snapshot_decoder_new(ptr::null(), &mut d, reader) } != ffi::SUCCESS {
            return None;
        }
        let max = CONTINUATION_MAX_BYTES;
        let retain = true;
        let mut raw = ptr::null_mut();
        let ready = unsafe {
            ghostty_snapshot_decoder_set(d, OPT_MAX_CONTINUATION_BYTES, (&raw const max).cast()) == ffi::SUCCESS
                && ghostty_snapshot_decoder_set(d, OPT_RETAIN_CONTINUATION, (&raw const retain).cast()) == ffi::SUCCESS
                && ghostty_snapshot_decoder_ready(d, &mut raw) == ffi::SUCCESS
                && !raw.is_null()
        };
        let term = ready.then(|| Terminal::wrap(raw, facts.scrollback_bytes));
        // History arrives newest page first; stop once the caller has enough.
        let (mut ok, mut rows) = (term.is_some(), 0u64);
        while ok && history.is_none_or(|want| rows < want) {
            match unsafe { ghostty_snapshot_decoder_next(d) } {
                ffi::SUCCESS => {
                    let mut n = 0usize;
                    unsafe { ghostty_snapshot_decoder_get(d, DATA_PROGRESS_ROWS, (&raw mut n).cast()) };
                    rows += n as u64;
                }
                NO_VALUE => break,
                // Corrupt or cut short: none of it can be trusted.
                _ => ok = false,
            }
        }
        unsafe { ffi::ghostty_snapshot_decoder_free(d) };
        let mut term = term.filter(|_| ok)?;
        term.set_facts(facts);
        // `wrap` set the default theme, which may have queued a color report: nothing changed.
        term.hooks.responses.clear();
        Some(term)
    }

    /// The facts `decode_from` needs to restore this terminal as it is.
    pub fn facts(&self) -> Facts {
        let mut scrollback = usize::MAX;
        unsafe { ffi::ghostty_terminal_get(self.raw, DATA_SCROLLBACK_MAX_BYTES, (&raw mut scrollback).cast()) };
        let color = |data| {
            let mut c: Rgb = [0; 3];
            let rc = unsafe { ffi::ghostty_terminal_get(self.raw, data, c.as_mut_ptr().cast()) };
            (rc == ffi::SUCCESS).then_some(c)
        };
        Facts {
            xtversion: self.hooks.xtversion.clone(),
            cell: self.hooks.cell,
            dark: self.hooks.dark,
            colors: [
                color(ffi::DATA_COLOR_FOREGROUND_DEFAULT),
                color(ffi::DATA_COLOR_BACKGROUND_DEFAULT),
                color(ffi::DATA_COLOR_CURSOR_DEFAULT),
            ],
            scrollback_bytes: scrollback,
        }
    }

    /// A blank terminal with these facts, for one whose snapshot is lost.
    pub fn with_facts(cols: u16, rows: u16, facts: &Facts) -> Terminal {
        let mut t = Terminal::new(cols, rows, facts.scrollback_bytes);
        t.set_facts(facts);
        t.hooks.responses.clear();
        t
    }

    /// Puts facts back without telling the program: nothing changed for it.
    fn set_facts(&mut self, f: &Facts) {
        self.hooks.xtversion = f.xtversion.clone();
        self.hooks.cell = f.cell;
        self.hooks.dark = f.dark;
        for (opt, rgb) in
            [ffi::OPT_COLOR_FOREGROUND, ffi::OPT_COLOR_BACKGROUND, ffi::OPT_COLOR_CURSOR].into_iter().zip(f.colors)
        {
            if let Some(c) = rgb {
                unsafe { ffi::ghostty_terminal_set(self.raw, opt, c.as_ptr().cast()) };
            }
        }
    }

    /// Physical memory its screens and scrollback use now, and whether any
    /// of it holds Kitty images (which snapshots do not carry).
    pub fn memory(&self) -> (u64, bool) {
        let mut m = MemoryUsage { size: size_of::<MemoryUsage>(), ..Default::default() };
        unsafe { ffi::ghostty_terminal_get(self.raw, DATA_MEMORY_USAGE, (&raw mut m).cast()) };
        (m.primary[RESIDENT] + m.alternate[RESIDENT], m.primary[IMAGES] + m.alternate[IMAGES] > 0)
    }
}
