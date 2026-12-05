//! A thin owner of one libghostty-vt terminal (raw bindings from
//! shared/ghostty-sys): its effects (query replies, titles, OSC 7501), the
//! formatter, snapshots, tracked rows and the mouse encoder.

use ghostty_sys as g;
use std::ffi::c_void;
use std::ptr;

pub type Rgb = [u8; 3];

/// One OSC 7501 report, exactly as the program sent it (strings decoded).
#[derive(Clone, Debug, PartialEq)]
pub struct StatusReport {
    /// idle, working, done, blocked, error, or clear (remove records).
    pub state: &'static str,
    /// permission, question or auth, only when blocked and said.
    pub kind: Option<&'static str>,
    /// 0..=100, only for working and blocked when sent.
    pub progress: Option<u8>,
    /// Empty for the root record.
    pub id: String,
    pub app: String,
    pub title: String,
    pub message: String,
}

/// What the effects callbacks collect between calls (boxed: the C side keeps a pointer).
pub(crate) struct Hooks {
    pub responses: Vec<u8>,
    pub statuses: Vec<StatusReport>,
    pub title_changed: bool,
    pub xtversion: String,
    pub cell: (u32, u32),
    pub cols: u16,
    pub rows: u16,
    pub bg: Rgb,
}

pub(crate) struct Vt {
    pub t: g::GhosttyTerminal,
    pub hooks: Box<Hooks>,
}

// The terminal is used by one thread at a time (callers hold a lock).
unsafe impl Send for Vt {}

fn bytes_of(s: &g::GhosttyString) -> &[u8] {
    if s.ptr.is_null() || s.len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(s.ptr, s.len) } }
}

fn string_of(s: &g::GhosttyString) -> String {
    String::from_utf8_lossy(bytes_of(s)).into_owned()
}

unsafe extern "C" fn on_write_pty(_: g::GhosttyTerminal, ud: *mut c_void, data: *const u8, len: usize) {
    let h = unsafe { &mut *ud.cast::<Hooks>() };
    if !data.is_null() && len > 0 {
        h.responses.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
    }
}

unsafe extern "C" fn on_xtversion(_: g::GhosttyTerminal, ud: *mut c_void) -> g::GhosttyString {
    let h = unsafe { &*ud.cast::<Hooks>() };
    g::GhosttyString { ptr: h.xtversion.as_ptr(), len: h.xtversion.len() }
}

unsafe extern "C" fn on_title(_: g::GhosttyTerminal, ud: *mut c_void) {
    unsafe { (*ud.cast::<Hooks>()).title_changed = true };
}

unsafe extern "C" fn on_size(_: g::GhosttyTerminal, ud: *mut c_void, out: *mut g::GhosttySizeReportSize) -> bool {
    let h = unsafe { &*ud.cast::<Hooks>() };
    unsafe {
        (*out).rows = h.rows;
        (*out).columns = h.cols;
        (*out).cell_width = h.cell.0;
        (*out).cell_height = h.cell.1;
    }
    true
}

pub fn dark(bg: Rgb) -> bool {
    (299 * u32::from(bg[0]) + 587 * u32::from(bg[1]) + 114 * u32::from(bg[2])) / 1000 < 128
}

unsafe extern "C" fn on_color_scheme(_: g::GhosttyTerminal, ud: *mut c_void, out: *mut g::GhosttyColorScheme) -> bool {
    let h = unsafe { &*ud.cast::<Hooks>() };
    unsafe { *out = if dark(h.bg) { g::GHOSTTY_COLOR_SCHEME_DARK } else { g::GHOSTTY_COLOR_SCHEME_LIGHT } };
    true
}

unsafe extern "C" fn on_device_attributes(_: g::GhosttyTerminal, _: *mut c_void, out: *mut g::GhosttyDeviceAttributes) -> bool {
    let a = unsafe { &mut *out };
    a.primary.conformance_level = 62;
    a.primary.features[0] = 22;
    a.primary.num_features = 1;
    a.secondary.device_type = 1;
    a.secondary.firmware_version = 10;
    a.secondary.rom_cartridge = 0;
    a.tertiary.unit_id = 0;
    true
}

unsafe extern "C" fn on_program_status(_: g::GhosttyTerminal, ud: *mut c_void, r: *const g::GhosttyTerminalProgramStatus) {
    let h = unsafe { &mut *ud.cast::<Hooks>() };
    let r = unsafe { &*r };
    let state = match r.state {
        g::GHOSTTY_PROGRAM_STATUS_STATE_IDLE => "idle",
        g::GHOSTTY_PROGRAM_STATUS_STATE_WORKING => "working",
        g::GHOSTTY_PROGRAM_STATUS_STATE_DONE => "done",
        g::GHOSTTY_PROGRAM_STATUS_STATE_BLOCKED => "blocked",
        g::GHOSTTY_PROGRAM_STATUS_STATE_ERROR => "error",
        g::GHOSTTY_PROGRAM_STATUS_STATE_CLEAR => "clear",
        _ => return,
    };
    let kind = match r.kind {
        g::GHOSTTY_PROGRAM_STATUS_KIND_PERMISSION => Some("permission"),
        g::GHOSTTY_PROGRAM_STATUS_KIND_QUESTION => Some("question"),
        g::GHOSTTY_PROGRAM_STATUS_KIND_AUTH => Some("auth"),
        _ => None,
    };
    h.statuses.push(StatusReport {
        state,
        kind,
        progress: u8::try_from(r.progress).ok().filter(|p| *p <= 100),
        id: string_of(&r.id),
        app: string_of(&r.app),
        title: string_of(&r.title),
        message: string_of(&r.message),
    });
}

unsafe extern "C" fn write_vec(ud: *mut c_void, data: *const u8, len: usize) -> bool {
    let v = unsafe { &mut *ud.cast::<Vec<u8>>() };
    if len > 0 {
        v.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
    }
    true
}

fn rgb(c: Rgb) -> g::GhosttyColorRgb {
    g::GhosttyColorRgb { r: c[0], g: c[1], b: c[2] }
}

/// Unfinished escape sequences kept for snapshots.
const CONTINUATION: usize = 64 * 1024;

impl Vt {
    pub fn new(cols: u16, rows: u16, scrollback: usize, xtversion: &str) -> Vt {
        let mut t: g::GhosttyTerminal = ptr::null_mut();
        let r = unsafe { g::ghostty_terminal_new(ptr::null(), &mut t, cols.max(1), rows.max(1)) };
        assert!(r == g::GHOSTTY_SUCCESS && !t.is_null(), "libghostty-vt: cannot create a terminal");
        let mut vt = Vt { t, hooks: Box::new(Hooks::new(cols.max(1), rows.max(1), xtversion)) };
        vt.install(scrollback, true);
        vt
    }

    /// Wraps a decoded terminal.
    pub fn adopt(t: g::GhosttyTerminal, scrollback: usize, xtversion: &str) -> Vt {
        let mut vt = Vt { t, hooks: Box::new(Hooks::new(1, 1, xtversion)) };
        let (c, r) = vt.size();
        vt.hooks.cols = c;
        vt.hooks.rows = r;
        vt.install(scrollback, false);
        vt
    }

    fn set(&self, opt: g::GhosttyTerminalOption, v: *const c_void) {
        unsafe { g::ghostty_terminal_set(self.t, opt, v) };
    }

    /// `continuation`: start tracking unfinished input (a decoded terminal
    /// already tracks it, and setting the limit again would lose it).
    fn install(&mut self, scrollback: usize, continuation: bool) {
        let ud: *mut Hooks = &mut *self.hooks;
        self.set(g::GHOSTTY_TERMINAL_OPT_USERDATA, ud.cast());
        let wp: unsafe extern "C" fn(g::GhosttyTerminal, *mut c_void, *const u8, usize) = on_write_pty;
        self.set(g::GHOSTTY_TERMINAL_OPT_WRITE_PTY, wp as *const c_void);
        let xv: unsafe extern "C" fn(g::GhosttyTerminal, *mut c_void) -> g::GhosttyString = on_xtversion;
        self.set(g::GHOSTTY_TERMINAL_OPT_XTVERSION, xv as *const c_void);
        let ti: unsafe extern "C" fn(g::GhosttyTerminal, *mut c_void) = on_title;
        self.set(g::GHOSTTY_TERMINAL_OPT_TITLE_CHANGED, ti as *const c_void);
        let sz: unsafe extern "C" fn(g::GhosttyTerminal, *mut c_void, *mut g::GhosttySizeReportSize) -> bool = on_size;
        self.set(g::GHOSTTY_TERMINAL_OPT_SIZE, sz as *const c_void);
        let cs: unsafe extern "C" fn(g::GhosttyTerminal, *mut c_void, *mut g::GhosttyColorScheme) -> bool = on_color_scheme;
        self.set(g::GHOSTTY_TERMINAL_OPT_COLOR_SCHEME, cs as *const c_void);
        let da: unsafe extern "C" fn(g::GhosttyTerminal, *mut c_void, *mut g::GhosttyDeviceAttributes) -> bool = on_device_attributes;
        self.set(g::GHOSTTY_TERMINAL_OPT_DEVICE_ATTRIBUTES, da as *const c_void);
        let ps: unsafe extern "C" fn(g::GhosttyTerminal, *mut c_void, *const g::GhosttyTerminalProgramStatus) = on_program_status;
        self.set(g::GHOSTTY_TERMINAL_OPT_PROGRAM_STATUS, ps as *const c_void);
        self.set(g::GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, (&scrollback as *const usize).cast());
        if continuation {
            let cont = CONTINUATION;
            self.set(g::GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES, (&cont as *const usize).cast());
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            unsafe { g::ghostty_terminal_vt_write(self.t, bytes.as_ptr(), bytes.len()) };
        }
    }

    pub fn set_colors(&mut self, fg: Option<Rgb>, bg: Option<Rgb>, cursor: Option<Rgb>) {
        for (opt, c) in [
            (g::GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, fg),
            (g::GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, bg),
            (g::GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, cursor),
        ] {
            if let Some(c) = c {
                let v = rgb(c);
                self.set(opt, (&v as *const g::GhosttyColorRgb).cast());
            }
        }
        if let Some(b) = bg {
            self.hooks.bg = b;
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (cw, ch) = self.hooks.cell;
        unsafe { g::ghostty_terminal_resize(self.t, cols, rows, cw, ch) };
        self.hooks.cols = cols;
        self.hooks.rows = rows;
    }

    fn get<T: Default>(&self, data: g::GhosttyTerminalData) -> Option<T> {
        let mut v = T::default();
        let r = unsafe { g::ghostty_terminal_get(self.t, data, (&mut v as *mut T).cast()) };
        (r == g::GHOSTTY_SUCCESS).then_some(v)
    }

    pub fn size(&self) -> (u16, u16) {
        (self.get::<u16>(g::GHOSTTY_TERMINAL_DATA_COLS).unwrap_or(1), self.get::<u16>(g::GHOSTTY_TERMINAL_DATA_ROWS).unwrap_or(1))
    }

    pub fn alt_screen(&self) -> bool {
        self.get::<g::GhosttyTerminalScreen>(g::GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN) == Some(g::GHOSTTY_TERMINAL_SCREEN_ALTERNATE)
    }

    /// A DEC private mode (or an ANSI one with `ansi`).
    pub fn mode(&self, mode: u16, ansi: bool) -> bool {
        let mut c = g::GhosttyTerminalModeConfig { mode: (mode & 0x7fff) | if ansi { 0x8000 } else { 0 }, value: false };
        let r = unsafe { g::ghostty_terminal_get(self.t, g::GHOSTTY_TERMINAL_DATA_MODE, (&mut c as *mut g::GhosttyTerminalModeConfig).cast()) };
        r == g::GHOSTTY_SUCCESS && c.value
    }

    pub fn kitty_flags(&self) -> u8 {
        self.get::<u8>(g::GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS).unwrap_or(0)
    }

    pub fn mouse_tracking(&self) -> bool {
        self.get::<bool>(g::GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING).unwrap_or(false)
    }

    pub fn cursor_visible(&self) -> bool {
        self.get::<bool>(g::GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE).unwrap_or(true)
    }

    pub fn title(&self) -> String {
        self.get::<g::GhosttyString>(g::GHOSTTY_TERMINAL_DATA_TITLE).map(|s| string_of(&s)).unwrap_or_default()
    }

    /// Scrollback rows of the active screen.
    pub fn scrollback_rows(&self) -> u32 {
        self.get::<usize>(g::GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS).unwrap_or(0) as u32
    }

    pub fn memory(&self) -> u64 {
        let mut m = g::GhosttyTerminalMemoryUsage { size: std::mem::size_of::<g::GhosttyTerminalMemoryUsage>(), ..Default::default() };
        let r = unsafe { g::ghostty_terminal_get(self.t, g::GHOSTTY_TERMINAL_DATA_MEMORY_USAGE, (&mut m as *mut g::GhosttyTerminalMemoryUsage).cast()) };
        if r != g::GHOSTTY_SUCCESS {
            return 0;
        }
        m.primary_resident_bytes + m.alternate_resident_bytes + m.primary_image_bytes + m.alternate_image_bytes
    }

    pub fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.hooks.responses)
    }

    // ---------------------------------------------------------- formatter

    fn grid_ref(&self, tag: g::GhosttyPointTag, x: u16, y: u32) -> Option<g::GhosttyGridRef> {
        let p = g::GhosttyPoint { tag, value: g::GhosttyPointValue { coordinate: g::GhosttyPointCoordinate { x, y } } };
        let mut out = g::GhosttyGridRef { size: std::mem::size_of::<g::GhosttyGridRef>(), ..Default::default() };
        let r = unsafe { g::ghostty_terminal_grid_ref(self.t, p, &mut out) };
        (r == g::GHOSTTY_SUCCESS).then_some(out)
    }

    /// A selection of whole rows `y0..=y1` in the coordinate system `tag`.
    pub fn rows_selection(&self, tag: g::GhosttyPointTag, y0: u32, y1: u32) -> Option<g::GhosttySelection> {
        let cols = self.size().0;
        Some(g::GhosttySelection {
            size: std::mem::size_of::<g::GhosttySelection>(),
            start: self.grid_ref(tag, 0, y0)?,
            end: self.grid_ref(tag, cols.saturating_sub(1), y1)?,
            rectangle: false,
        })
    }

    /// Runs the formatter. `extra`: include modes, cursor and other state.
    pub fn format(&self, emit: g::GhosttyFormatterFormat, unwrap: bool, trim: bool, extra: bool, sel: Option<&g::GhosttySelection>) -> Vec<u8> {
        let mut o = g::GhosttyFormatterTerminalOptions {
            size: std::mem::size_of::<g::GhosttyFormatterTerminalOptions>(),
            emit,
            unwrap,
            trim,
            ..Default::default()
        };
        o.extra.size = std::mem::size_of::<g::GhosttyFormatterTerminalExtra>();
        o.extra.screen.size = std::mem::size_of::<g::GhosttyFormatterScreenExtra>();
        if extra {
            o.extra.palette = false;
            o.extra.modes = true;
            o.extra.scrolling_region = true;
            o.extra.tabstops = true;
            o.extra.keyboard = true;
            o.extra.screen.cursor = true;
            o.extra.screen.style = true;
            o.extra.screen.hyperlink = true;
            o.extra.screen.protection = true;
            o.extra.screen.kitty_keyboard = true;
            o.extra.screen.charsets = true;
        }
        o.selection = sel.map_or(ptr::null(), |s| s as *const g::GhosttySelection);
        let mut f: g::GhosttyFormatter = ptr::null_mut();
        if unsafe { g::ghostty_formatter_terminal_new(ptr::null(), &mut f, self.t, o) } != g::GHOSTTY_SUCCESS {
            return Vec::new();
        }
        let mut out: Vec<u8> = Vec::new();
        let w = g::GhosttyWriter { write: Some(write_vec), userdata: (&mut out as *mut Vec<u8>).cast() };
        unsafe {
            g::ghostty_formatter_format(f, w);
            g::ghostty_formatter_free(f);
        }
        out
    }

    // ---------------------------------------------------------- snapshots

    pub fn snapshot(&self) -> Option<Vec<u8>> {
        let mut p: *mut u8 = ptr::null_mut();
        let mut n = 0usize;
        let r = unsafe { g::ghostty_snapshot_encode_alloc(self.t, ptr::null(), &mut p, &mut n) };
        if r != g::GHOSTTY_SUCCESS || p.is_null() {
            return None;
        }
        let v = unsafe { std::slice::from_raw_parts(p, n) }.to_vec();
        unsafe { g::ghostty_free(ptr::null(), p, n) };
        Some(v)
    }

    pub fn decode(bytes: &[u8]) -> Option<g::GhosttyTerminal> {
        let mut d: g::GhosttySnapshotDecoder = ptr::null_mut();
        if unsafe { g::ghostty_snapshot_decoder_new_buf(ptr::null(), &mut d, bytes.as_ptr(), bytes.len()) } != g::GHOSTTY_SUCCESS {
            return None;
        }
        // Keep tracking unfinished input on the restored terminal (later snapshots need it).
        let retain = true;
        let max = CONTINUATION;
        unsafe {
            g::ghostty_snapshot_decoder_set(d, g::GHOSTTY_SNAPSHOT_DECODER_OPT_MAX_CONTINUATION_BYTES, (&max as *const usize).cast());
            g::ghostty_snapshot_decoder_set(d, g::GHOSTTY_SNAPSHOT_DECODER_OPT_RETAIN_CONTINUATION, (&retain as *const bool).cast());
        }
        let mut t: g::GhosttyTerminal = ptr::null_mut();
        let r = unsafe { g::ghostty_snapshot_decoder_decode(d, &mut t) };
        unsafe { g::ghostty_snapshot_decoder_free(d) };
        (r == g::GHOSTTY_SUCCESS && !t.is_null()).then_some(t)
    }

    /// A tracked reference to scrollback row `y` (0 oldest).
    pub fn track_history_row(&self, y: u32) -> Option<g::GhosttyTrackedGridRef> {
        let p = g::GhosttyPoint { tag: g::GHOSTTY_POINT_TAG_HISTORY, value: g::GhosttyPointValue { coordinate: g::GhosttyPointCoordinate { x: 0, y } } };
        let mut out: g::GhosttyTrackedGridRef = ptr::null_mut();
        let r = unsafe { g::ghostty_terminal_grid_ref_track(self.t, p, &mut out) };
        (r == g::GHOSTTY_SUCCESS && !out.is_null()).then_some(out)
    }

    // -------------------------------------------------------------- mouse

    pub fn encode_mouse(&self, action: g::GhosttyMouseAction, button: Option<i32>, mods: u16, pressed: bool, col: u16, row: u16) -> Vec<u8> {
        let (cols, rows) = self.size();
        let (cw, ch) = self.hooks.cell;
        unsafe {
            let mut enc: g::GhosttyMouseEncoder = ptr::null_mut();
            if g::ghostty_mouse_encoder_new(ptr::null(), &mut enc) != g::GHOSTTY_SUCCESS {
                return Vec::new();
            }
            g::ghostty_mouse_encoder_setopt_from_terminal(enc, self.t);
            let size = g::GhosttyMouseEncoderSize {
                size: std::mem::size_of::<g::GhosttyMouseEncoderSize>(),
                screen_width: u32::from(cols) * cw,
                screen_height: u32::from(rows) * ch,
                cell_width: cw,
                cell_height: ch,
                ..Default::default()
            };
            g::ghostty_mouse_encoder_setopt(enc, g::GHOSTTY_MOUSE_ENCODER_OPT_SIZE, (&size as *const g::GhosttyMouseEncoderSize).cast());
            g::ghostty_mouse_encoder_setopt(enc, g::GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, (&pressed as *const bool).cast());
            let mut ev: g::GhosttyMouseEvent = ptr::null_mut();
            if g::ghostty_mouse_event_new(ptr::null(), &mut ev) != g::GHOSTTY_SUCCESS {
                g::ghostty_mouse_encoder_free(enc);
                return Vec::new();
            }
            g::ghostty_mouse_event_set_action(ev, action);
            match button {
                Some(b) => g::ghostty_mouse_event_set_button(ev, b as g::GhosttyMouseButton),
                None => g::ghostty_mouse_event_clear_button(ev),
            }
            g::ghostty_mouse_event_set_mods(ev, mods);
            let pos = g::GhosttyMousePosition {
                x: (u32::from(col) * cw + cw / 2) as f32,
                y: (u32::from(row) * ch + ch / 2) as f32,
            };
            g::ghostty_mouse_event_set_position(ev, pos);
            let mut buf = [0 as std::os::raw::c_char; 128];
            let mut n = 0usize;
            let r = g::ghostty_mouse_encoder_encode(enc, ev, buf.as_mut_ptr(), buf.len(), &mut n);
            g::ghostty_mouse_event_free(ev);
            g::ghostty_mouse_encoder_free(enc);
            if r != g::GHOSTTY_SUCCESS {
                return Vec::new();
            }
            buf[..n].iter().map(|c| *c as u8).collect()
        }
    }
}

impl Hooks {
    fn new(cols: u16, rows: u16, xtversion: &str) -> Hooks {
        Hooks {
            responses: Vec::new(),
            statuses: Vec::new(),
            title_changed: false,
            xtversion: xtversion.to_string(),
            cell: (10, 20),
            cols,
            rows,
            bg: [0x28, 0x2c, 0x34],
        }
    }
}

impl Drop for Vt {
    fn drop(&mut self) {
        unsafe { g::ghostty_terminal_free(self.t) };
    }
}

/// A scrollback row that keeps its place while output scrolls the terminal.
/// Use it only with the screen that made it, under the same lock.
pub struct Anchor(pub(crate) g::GhosttyTrackedGridRef);

unsafe impl Send for Anchor {}

impl Anchor {
    /// The row's scrollback index now (0 is the oldest), or None once it is
    /// gone or back on the screen.
    pub fn history_row(&self) -> Option<u32> {
        unsafe {
            if !g::ghostty_tracked_grid_ref_has_value(self.0) {
                return None;
            }
            let mut c = g::GhosttyPointCoordinate::default();
            (g::ghostty_tracked_grid_ref_point(self.0, g::GHOSTTY_POINT_TAG_HISTORY, &mut c) == g::GHOSTTY_SUCCESS).then_some(c.y)
        }
    }
}

impl Drop for Anchor {
    fn drop(&mut self) {
        unsafe { g::ghostty_tracked_grid_ref_free(self.0) };
    }
}
