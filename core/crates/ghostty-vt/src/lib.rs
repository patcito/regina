//! The few libghostty-vt calls herdr-core needs, behind a safe `Terminal`.

use std::ffi::c_void;
use std::ptr;

/// The version from the vendored Ghostty manifest.
pub const VERSION: &str = env!("GHOSTTY_VERSION");

mod ffi {
    use std::ffi::c_void;

    pub type Terminal = *mut c_void;
    pub type Formatter = *mut c_void;
    pub type TrackedGridRef = *mut c_void;

    #[repr(C)]
    pub struct Writer {
        pub write: extern "C" fn(*mut c_void, *const u8, usize) -> bool,
        pub userdata: *mut c_void,
    }

    pub const SNAPSHOT_RECORD_READY: u16 = 5;
    pub const SNAPSHOT_HISTORY_ROWS_PRIMARY: i32 = 3;
    pub type Decoder = *mut c_void;
    pub type KeyEncoder = *mut c_void;
    pub type KeyEvent = *mut c_void;
    pub type MouseEncoder = *mut c_void;
    pub type MouseEvent = *mut c_void;

    #[repr(C)]
    pub struct MouseSize {
        pub size: usize,
        pub screen_width: u32,
        pub screen_height: u32,
        pub cell_width: u32,
        pub cell_height: u32,
        pub padding_top: u32,
        pub padding_bottom: u32,
        pub padding_right: u32,
        pub padding_left: u32,
    }

    #[repr(C)]
    pub struct MousePosition {
        pub x: f32,
        pub y: f32,
    }

    pub const SUCCESS: i32 = 0;
    pub const OPT_USERDATA: i32 = 0;
    pub const OPT_WRITE_PTY: i32 = 1;
    pub const OPT_XTVERSION: i32 = 4;
    pub const OPT_TITLE_CHANGED: i32 = 5;
    pub const OPT_CLIPBOARD_WRITE: i32 = 26;
    pub const OPT_CLIPBOARD_WRITE_MAX_BYTES: i32 = 39;
    pub const CLIPBOARD_STANDARD: i32 = 0;
    pub const CLIPBOARD_PRIMARY: i32 = 2;
    pub const CLIPBOARD_WRITE_SUCCESS: i32 = 0;

    /// `GhosttyClipboardContent`: one MIME representation of a clipboard write.
    #[repr(C)]
    pub struct ClipboardContent {
        pub mime: Str,
        pub data: Str,
    }

    /// `GhosttyClipboardWriteReply`.
    #[repr(C)]
    pub struct ClipboardWriteReply {
        pub size: usize,
        pub result: i32,
        pub remember: bool,
    }

    /// `GhosttyClipboardWrite`: a program's clipboard write (OSC 52, OSC 1337 Copy, OSC 5522).
    #[repr(C)]
    pub struct ClipboardWrite {
        pub size: usize,
        pub location: i32,
        pub contents: *const ClipboardContent,
        pub contents_len: usize,
        pub name: Str,
        pub granted: bool,
        pub can_remember: bool,
        pub ctx: *const c_void,
        pub reply: Option<unsafe extern "C" fn(*const ClipboardWrite, *const ClipboardWriteReply)>,
    }
    pub const OPT_PROGRAM_STATUS: i32 = 46;
    pub const OPT_SIZE: i32 = 6;
    pub const OPT_COLOR_SCHEME: i32 = 7;
    pub const OPT_DEVICE_ATTRIBUTES: i32 = 8;
    pub const OPT_COLOR_FOREGROUND: i32 = 11;
    pub const OPT_COLOR_BACKGROUND: i32 = 12;
    pub const OPT_COLOR_CURSOR: i32 = 13;
    pub const OPT_SCROLLBACK_MAX_BYTES: i32 = 27;
    pub const OPT_CONTINUATION_MAX_BYTES: i32 = 31;
    pub const OPT_MODE_DEFAULT: i32 = 33;
    pub const DATA_COLS: i32 = 1;
    pub const DATA_ROWS: i32 = 2;
    pub const DATA_ACTIVE_SCREEN: i32 = 6;
    pub const DATA_SCROLLBAR: i32 = 9;
    pub const DATA_TITLE: i32 = 12;
    pub const DATA_COLOR_FOREGROUND_DEFAULT: i32 = 22;
    pub const DATA_COLOR_BACKGROUND_DEFAULT: i32 = 23;
    pub const DATA_COLOR_CURSOR_DEFAULT: i32 = 24;
    pub const DATA_KITTY_KEYBOARD_FLAGS: i32 = 8;
    pub const DATA_MOUSE_TRACKING: i32 = 11;
    pub const DATA_MODE: i32 = 37;
    pub const FORMAT_PLAIN: i32 = 0;
    pub const FORMAT_VT: i32 = 1;
    pub const POINT_ACTIVE: i32 = 0;
    pub const POINT_HISTORY: i32 = 3;

    #[repr(C)]
    #[derive(Default)]
    pub struct ScreenExtra {
        pub size: usize,
        pub cursor: bool,
        pub style: bool,
        pub hyperlink: bool,
        pub protection: bool,
        pub kitty_keyboard: bool,
        pub charsets: bool,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct TerminalExtra {
        pub size: usize,
        pub palette: bool,
        pub modes: bool,
        pub scrolling_region: bool,
        pub tabstops: bool,
        pub pwd: bool,
        pub keyboard: bool,
        pub screen: ScreenExtra,
    }

    #[repr(C)]
    pub struct FormatterOptions {
        pub size: usize,
        pub emit: i32,
        pub unwrap: bool,
        pub trim: bool,
        pub extra: TerminalExtra,
        pub selection: *const Selection,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct GridRef {
        pub size: usize,
        pub node: *mut c_void,
        pub x: u16,
        pub y: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Coord {
        pub x: u16,
        pub y: u32,
    }

    #[repr(C)]
    pub union PointValue {
        pub coord: Coord,
        pub _pad: [u64; 2],
    }

    #[repr(C)]
    pub struct Point {
        pub tag: i32,
        pub value: PointValue,
    }

    #[repr(C)]
    pub struct Selection {
        pub size: usize,
        pub start: GridRef,
        pub end: GridRef,
        pub rectangle: bool,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct Scrollbar {
        pub total: u64,
        pub offset: u64,
        pub len: u64,
    }

    #[repr(C)]
    pub struct Str {
        pub ptr: *const u8,
        pub len: usize,
    }

    #[repr(C)]
    pub struct SizeReport {
        pub rows: u16,
        pub columns: u16,
        pub cell_width: u32,
        pub cell_height: u32,
    }

    #[repr(C)]
    pub struct DeviceAttributes {
        pub conformance_level: u16,
        pub features: [u16; 64],
        pub num_features: usize,
        pub device_type: u16,
        pub firmware_version: u16,
        pub rom_cartridge: u16,
        pub unit_id: u32,
    }

    #[repr(C)]
    pub struct ProgramStatus {
        pub size: usize,
        pub state: i32,
        pub kind: i32,
        pub progress: i8,
        pub id: Str,
        pub app: Str,
        pub title: Str,
        pub message: Str,
    }

    #[repr(C)]
    pub struct ModeConfig {
        pub mode: u16,
        pub value: bool,
    }

    unsafe extern "C" {
        pub fn ghostty_terminal_new(alloc: *const c_void, out: *mut Terminal, cols: u16, rows: u16) -> i32;
        pub fn ghostty_terminal_free(t: Terminal);
        pub fn ghostty_terminal_set(t: Terminal, opt: i32, value: *const c_void) -> i32;
        pub fn ghostty_terminal_get(t: Terminal, data: i32, out: *mut c_void) -> i32;
        pub fn ghostty_terminal_vt_write(t: Terminal, data: *const u8, len: usize);
        pub fn ghostty_terminal_vt_write_until_ground(
            t: Terminal,
            data: *const u8,
            len: usize,
            consumed: *mut usize,
        ) -> i32;
        pub fn ghostty_terminal_continuation_alloc(
            t: Terminal,
            alloc: *const c_void,
            out: *mut *mut u8,
            len: *mut usize,
        ) -> i32;
        pub fn ghostty_color_scheme_report_encode(scheme: i32, buf: *mut u8, cap: usize, len: *mut usize) -> i32;
        pub fn ghostty_terminal_resize(t: Terminal, cols: u16, rows: u16, cw: u32, ch: u32) -> i32;
        pub fn ghostty_terminal_grid_ref(t: Terminal, point: Point, out: *mut GridRef) -> i32;
        pub fn ghostty_terminal_grid_ref_track(t: Terminal, point: Point, out: *mut TrackedGridRef) -> i32;
        pub fn ghostty_tracked_grid_ref_point(r: TrackedGridRef, tag: i32, out: *mut Coord) -> i32;
        pub fn ghostty_tracked_grid_ref_set(r: TrackedGridRef, t: Terminal, point: Point) -> i32;
        pub fn ghostty_tracked_grid_ref_free(r: TrackedGridRef);
        pub fn ghostty_formatter_terminal_new(
            alloc: *const c_void,
            out: *mut Formatter,
            t: Terminal,
            opts: FormatterOptions,
        ) -> i32;
        pub fn ghostty_formatter_format_alloc(
            f: Formatter,
            alloc: *const c_void,
            out: *mut *mut u8,
            len: *mut usize,
        ) -> i32;
        pub fn ghostty_formatter_free(f: Formatter);
        pub fn ghostty_free(alloc: *const c_void, ptr: *mut u8, len: usize);
        pub fn ghostty_snapshot_encode_alloc(
            t: Terminal,
            alloc: *const c_void,
            out: *mut *mut u8,
            len: *mut usize,
        ) -> i32;
        pub fn ghostty_snapshot_decoder_new_buf(
            alloc: *const c_void,
            out: *mut Decoder,
            ptr: *const u8,
            len: usize,
        ) -> i32;
        pub fn ghostty_snapshot_decoder_decode(d: Decoder, out: *mut Terminal) -> i32;
        pub fn ghostty_snapshot_encode(t: Terminal, w: Writer) -> i32;
        pub fn ghostty_snapshot_decoder_ready(d: Decoder, out: *mut Terminal) -> i32;
        pub fn ghostty_snapshot_decoder_get(d: Decoder, data: i32, out: *mut c_void) -> i32;
        pub fn ghostty_snapshot_decoder_free(d: Decoder);
        pub fn ghostty_key_encoder_new(alloc: *const c_void, out: *mut KeyEncoder) -> i32;
        pub fn ghostty_key_encoder_free(e: KeyEncoder);
        pub fn ghostty_key_encoder_setopt_from_terminal(e: KeyEncoder, t: Terminal);
        pub fn ghostty_key_encoder_setopt(e: KeyEncoder, opt: i32, value: *const c_void);
        pub fn ghostty_key_encoder_encode(
            e: KeyEncoder,
            ev: KeyEvent,
            out: *mut u8,
            cap: usize,
            len: *mut usize,
        ) -> i32;
        pub fn ghostty_key_event_new(alloc: *const c_void, out: *mut KeyEvent) -> i32;
        pub fn ghostty_key_event_free(ev: KeyEvent);
        pub fn ghostty_key_event_set_action(ev: KeyEvent, action: i32);
        pub fn ghostty_key_event_set_key(ev: KeyEvent, key: i32);
        pub fn ghostty_key_event_set_mods(ev: KeyEvent, mods: u16);
        pub fn ghostty_key_event_set_consumed_mods(ev: KeyEvent, consumed_mods: u16);
        pub fn ghostty_key_event_set_utf8(ev: KeyEvent, utf8: *const u8, len: usize);
        pub fn ghostty_key_event_set_unshifted_codepoint(ev: KeyEvent, cp: u32);
        pub fn ghostty_mouse_encoder_new(alloc: *const c_void, out: *mut MouseEncoder) -> i32;
        pub fn ghostty_mouse_encoder_free(e: MouseEncoder);
        pub fn ghostty_mouse_encoder_setopt(e: MouseEncoder, opt: i32, value: *const c_void);
        pub fn ghostty_mouse_encoder_setopt_from_terminal(e: MouseEncoder, t: Terminal);
        pub fn ghostty_mouse_encoder_encode(
            e: MouseEncoder,
            ev: MouseEvent,
            out: *mut u8,
            cap: usize,
            len: *mut usize,
        ) -> i32;
        pub fn ghostty_mouse_event_new(alloc: *const c_void, out: *mut MouseEvent) -> i32;
        pub fn ghostty_mouse_event_free(ev: MouseEvent);
        pub fn ghostty_mouse_event_set_action(ev: MouseEvent, action: i32);
        pub fn ghostty_mouse_event_set_button(ev: MouseEvent, button: i32);
        pub fn ghostty_mouse_event_set_position(ev: MouseEvent, pos: MousePosition);
        pub fn ghostty_mouse_event_set_mods(ev: MouseEvent, mods: u16);
    }
}

/// Unfinished escape sequences kept so a snapshot can be taken at any byte.
const CONTINUATION_MAX_BYTES: usize = 64 * 1024;
/// Cell size reported in pixels until a viewer tells us its own.
const DEFAULT_CELL: (u32, u32) = (10, 20);
/// Ghostty's default theme, answered until a viewer tells us its own colors.
const DEFAULT_FG: Rgb = [0xff, 0xff, 0xff];
const DEFAULT_BG: Rgb = [0x28, 0x2c, 0x34];

pub type Rgb = [u8; 3];

/// GhosttyKeyAction values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyAction {
    Release = 0,
    Press = 1,
    Repeat = 2,
}

/// GhosttyMouseAction values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MouseAction {
    Press = 0,
    Release = 1,
    Motion = 2,
}

/// One mouse event for `encode_mouse`.
#[derive(Clone, Copy, Debug)]
pub struct Mouse {
    pub action: MouseAction,
    /// GhosttyMouseButton: left 1, right 2, middle 3, wheel up 4, down 5, left 6, right 7; None for plain motion.
    pub button: Option<i32>,
    /// GHOSTTY_MODS bits: shift 1, ctrl 2, alt 4.
    pub mods: u16,
    /// A button is held (motion is then a drag).
    pub pressed: bool,
}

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

/// What the terminal answers on the program's behalf, set by the core.
/// The most a program may put on the clipboard in one write.
pub const MAX_CLIPBOARD_BYTES: usize = 1 << 20;

struct Hooks {
    /// The last write to the standard clipboard and to the primary selection since they were taken (OSC 52).
    clipboard: [Option<String>; 2],
    responses: Vec<u8>,
    statuses: Vec<StatusReport>,
    title_changed: bool,
    xtversion: String,
    cell: (u32, u32),
    dark: bool,
}

/// One parsed terminal. Owns its libghostty handle.
pub struct Terminal {
    raw: ffi::Terminal,
    hooks: Box<Hooks>,
}

// The handle is only touched through `&mut self` / `&self`; libghostty keeps no thread state.
unsafe impl Send for Terminal {}

/// A scrollback row that keeps its place while output scrolls the terminal:
/// libghostty moves it along, and forgets it once that row is dropped (the
/// scrollback limit, a reset). Use it only with the terminal that made it, and
/// on the same thread or under the same lock as that terminal.
pub struct Anchor(ffi::TrackedGridRef);

// Same rule as the terminal it belongs to.
unsafe impl Send for Anchor {}

impl Anchor {
    /// The row's scrollback index now (0 is the oldest), or None once it is
    /// gone or back on the screen.
    pub fn history_row(&self) -> Option<u32> {
        let mut at = ffi::Coord { x: 0, y: 0 };
        (unsafe { ffi::ghostty_tracked_grid_ref_point(self.0, ffi::POINT_HISTORY, &mut at) } == ffi::SUCCESS)
            .then_some(at.y)
    }

    /// Moves it to scrollback row `y` of `t`, the terminal that made it.
    pub fn set(&mut self, t: &Terminal, y: u32) -> bool {
        let point = ffi::Point { tag: ffi::POINT_HISTORY, value: ffi::PointValue { coord: ffi::Coord { x: 0, y } } };
        unsafe { ffi::ghostty_tracked_grid_ref_set(self.0, t.raw, point) == ffi::SUCCESS }
    }
}

impl Drop for Anchor {
    fn drop(&mut self) {
        unsafe { ffi::ghostty_tracked_grid_ref_free(self.0) }
    }
}

extern "C" fn on_write_pty(_: ffi::Terminal, ud: *mut c_void, data: *const u8, len: usize) {
    let hooks = unsafe { &mut *ud.cast::<Hooks>() };
    hooks.responses.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
}

fn string(s: &ffi::Str) -> String {
    if s.ptr.is_null() {
        return String::new();
    }
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(s.ptr, s.len) }).into_owned()
}

extern "C" fn on_program_status(_: ffi::Terminal, ud: *mut c_void, r: *const ffi::ProgramStatus) {
    let hooks = unsafe { &mut *ud.cast::<Hooks>() };
    let r = unsafe { &*r };
    let Some(state) = ["idle", "working", "done", "blocked", "error", "clear"].get(r.state as usize) else { return };
    hooks.statuses.push(StatusReport {
        state,
        kind: [None, Some("permission"), Some("question"), Some("auth")].get(r.kind as usize).copied().flatten(),
        progress: u8::try_from(r.progress).ok(),
        id: string(&r.id),
        app: string(&r.app),
        title: string(&r.title),
        message: string(&r.message),
    });
}

/// A program's clipboard write: plain text to the standard clipboard (or, on Linux, the primary selection),
/// the last one of each kept until [`Terminal::take_clipboard`]; any other kind is refused.
extern "C" fn on_clipboard_write(_t: ffi::Terminal, ud: *mut c_void, request: *const ffi::ClipboardWrite) {
    let hooks = unsafe { &mut *ud.cast::<Hooks>() };
    let request = unsafe { &*request };
    if request.size < std::mem::size_of::<ffi::ClipboardWrite>() {
        return;
    }
    let slot = match request.location {
        ffi::CLIPBOARD_STANDARD => 0,
        ffi::CLIPBOARD_PRIMARY if cfg!(target_os = "linux") => 1,
        _ => return,
    };
    let text = if request.contents_len == 0 {
        ""
    } else {
        if request.contents_len != 1 || request.contents.is_null() {
            return;
        }
        let content = unsafe { &*request.contents };
        if content.mime.ptr.is_null() || content.data.len > MAX_CLIPBOARD_BYTES {
            return;
        }
        let mime = unsafe { std::slice::from_raw_parts(content.mime.ptr, content.mime.len) };
        if mime != b"text/plain" {
            return;
        }
        let bytes = if content.data.len == 0 {
            &[][..]
        } else if content.data.ptr.is_null() {
            return;
        } else {
            unsafe { std::slice::from_raw_parts(content.data.ptr, content.data.len) }
        };
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        text
    };
    hooks.clipboard[slot] = Some(text.to_owned());
    if let Some(reply) = request.reply {
        let result = ffi::ClipboardWriteReply { size: std::mem::size_of::<ffi::ClipboardWriteReply>(), result: ffi::CLIPBOARD_WRITE_SUCCESS, remember: false };
        unsafe { reply(request, &result) };
    }
}

extern "C" fn on_title_changed(_: ffi::Terminal, ud: *mut c_void) {
    unsafe { (*ud.cast::<Hooks>()).title_changed = true };
}

extern "C" fn on_xtversion(_: ffi::Terminal, ud: *mut c_void) -> ffi::Str {
    let hooks = unsafe { &*ud.cast::<Hooks>() };
    ffi::Str { ptr: hooks.xtversion.as_ptr(), len: hooks.xtversion.len() }
}

extern "C" fn on_size(t: ffi::Terminal, ud: *mut c_void, out: *mut ffi::SizeReport) -> bool {
    let hooks = unsafe { &*ud.cast::<Hooks>() };
    let (mut cols, mut rows) = (0u16, 0u16);
    unsafe {
        ffi::ghostty_terminal_get(t, ffi::DATA_COLS, (&raw mut cols).cast());
        ffi::ghostty_terminal_get(t, ffi::DATA_ROWS, (&raw mut rows).cast());
        *out = ffi::SizeReport { rows, columns: cols, cell_width: hooks.cell.0, cell_height: hooks.cell.1 };
    }
    true
}

extern "C" fn on_color_scheme(_: ffi::Terminal, ud: *mut c_void, out: *mut i32) -> bool {
    let hooks = unsafe { &*ud.cast::<Hooks>() };
    unsafe { *out = hooks.dark as i32 };
    true
}

/// Answers like Ghostty: `CSI ? 62 ; 22 c` and `CSI > 1 ; 10 ; 0 c`.
extern "C" fn on_device_attributes(_: ffi::Terminal, _: *mut c_void, out: *mut ffi::DeviceAttributes) -> bool {
    let mut features = [0u16; 64];
    features[0] = 22;
    unsafe {
        *out = ffi::DeviceAttributes {
            conformance_level: 62,
            features,
            num_features: 1,
            device_type: 1,
            firmware_version: 10,
            rom_cartridge: 0,
            unit_id: 0,
        }
    };
    true
}

impl Terminal {
    pub fn new(cols: u16, rows: u16, scrollback_bytes: usize) -> Terminal {
        let mut raw = ptr::null_mut();
        let rc = unsafe { ffi::ghostty_terminal_new(ptr::null(), &mut raw, cols.max(1), rows.max(1)) };
        assert_eq!(rc, ffi::SUCCESS, "ghostty_terminal_new failed");
        Terminal::wrap(raw, scrollback_bytes)
    }

    fn wrap(raw: ffi::Terminal, scrollback_bytes: usize) -> Terminal {
        let hooks = Box::new(Hooks {
            clipboard: [None, None],
            responses: Vec::new(),
            statuses: Vec::new(),
            title_changed: false,
            xtversion: String::new(),
            cell: DEFAULT_CELL,
            dark: true,
        });
        let term = Terminal { raw, hooks };
        let ud: *const Hooks = &*term.hooks;
        let continuation = CONTINUATION_MAX_BYTES;
        unsafe {
            let set = |opt, value: *const c_void| ffi::ghostty_terminal_set(raw, opt, value);
            set(ffi::OPT_SCROLLBACK_MAX_BYTES, (&raw const scrollback_bytes).cast());
            set(ffi::OPT_CONTINUATION_MAX_BYTES, (&raw const continuation).cast());
            // On from the start, as in Ghostty and the app: VS16 makes ✍️ two cells wide.
            let cluster = ffi::ModeConfig { mode: 2027, value: true };
            set(ffi::OPT_MODE_DEFAULT, (&raw const cluster).cast());
            set(ffi::OPT_USERDATA, ud.cast());
            set(ffi::OPT_WRITE_PTY, on_write_pty as *const c_void);
            set(ffi::OPT_XTVERSION, on_xtversion as *const c_void);
            set(ffi::OPT_SIZE, on_size as *const c_void);
            set(ffi::OPT_COLOR_SCHEME, on_color_scheme as *const c_void);
            set(ffi::OPT_DEVICE_ATTRIBUTES, on_device_attributes as *const c_void);
            set(ffi::OPT_PROGRAM_STATUS, on_program_status as *const c_void);
            set(ffi::OPT_TITLE_CHANGED, on_title_changed as *const c_void);
            set(ffi::OPT_CLIPBOARD_WRITE, on_clipboard_write as *const c_void);
            let max = MAX_CLIPBOARD_BYTES;
            set(ffi::OPT_CLIPBOARD_WRITE_MAX_BYTES, (&raw const max).cast());
        }
        let mut term = term;
        term.set_display(Some(DEFAULT_FG), Some(DEFAULT_BG), Some(DEFAULT_FG), None);
        term
    }

    pub fn write(&mut self, bytes: &[u8]) {
        unsafe { ffi::ghostty_terminal_vt_write(self.raw, bytes.as_ptr(), bytes.len()) }
    }

    /// The libghostty `GhosttyTerminal` handle, for a binding of the calls this
    /// crate does not wrap (the Regina mobile renderer reads the render state
    /// through it). It is valid while `self` lives; use it under the same rules
    /// as `self` (one thread at a time, never freed by the caller).
    pub fn as_raw(&self) -> *mut c_void {
        self.raw
    }

    /// Bytes that reconstruct the unfinished parser state; unavailable past the tracking limit.
    pub fn continuation(&self) -> Option<Vec<u8>> {
        alloc_call(|out, len| unsafe { ffi::ghostty_terminal_continuation_alloc(self.raw, ptr::null(), out, len) })
    }

    /// Consumes through the first clean parser boundary, or the entire slice if none is reached.
    pub fn write_until_ground(&mut self, bytes: &[u8]) -> Option<usize> {
        let mut consumed = 0;
        let rc = unsafe {
            ffi::ghostty_terminal_vt_write_until_ground(self.raw, bytes.as_ptr(), bytes.len(), &mut consumed)
        };
        (rc == ffi::SUCCESS).then_some(consumed)
    }

    /// Query replies and subscribed notifications since the last call, for the program's PTY.
    pub fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.hooks.responses)
    }

    /// Drops replies made after the first `keep` bytes (ones someone else gives).
    pub fn drop_responses_after(&mut self, keep: usize) {
        self.hooks.responses.truncate(keep);
    }

    /// OSC 7501 reports received since the last call, in order.
    pub fn take_status_reports(&mut self) -> Vec<StatusReport> {
        std::mem::take(&mut self.hooks.statuses)
    }

    /// The text programs wrote to the clipboard (OSC 52) since the last call: the last write to the standard
    /// clipboard, then the last to the primary selection.
    pub fn take_clipboard(&mut self) -> [Option<String>; 2] {
        std::mem::take(&mut self.hooks.clipboard)
    }

    /// Whether the title changed since the last call.
    pub fn take_title_changed(&mut self) -> bool {
        std::mem::take(&mut self.hooks.title_changed)
    }

    /// The bytes a key press sends, given the modes the program set (cursor
    /// keys, kitty keyboard, modifyOtherKeys). `key` is a `GhosttyKey` value;
    /// `mods` uses GHOSTTY_MODS bits (shift 1, ctrl 2, alt 4, super 8).
    pub fn encode_key(&self, key: i32, mods: u16, text: &str, unshifted: u32) -> Vec<u8> {
        self.encode_key_action(key, mods, text, unshifted, KeyAction::Press)
    }

    /// `encode_key` for a press, repeat or release. Outside the kitty keyboard
    /// protocol with event reporting, a release encodes to nothing.
    pub fn encode_key_action(&self, key: i32, mods: u16, text: &str, unshifted: u32, action: KeyAction) -> Vec<u8> {
        let (mut enc, mut ev) = (ptr::null_mut(), ptr::null_mut());
        unsafe {
            if ffi::ghostty_key_encoder_new(ptr::null(), &mut enc) != ffi::SUCCESS {
                return Vec::new();
            }
            if ffi::ghostty_key_event_new(ptr::null(), &mut ev) != ffi::SUCCESS {
                ffi::ghostty_key_encoder_free(enc);
                return Vec::new();
            }
            ffi::ghostty_key_encoder_setopt_from_terminal(enc, self.raw);
            // These are named keys, not a Mac keyboard: alt always means alt.
            let option_as_alt: i32 = 1;
            ffi::ghostty_key_encoder_setopt(enc, 6, (&raw const option_as_alt).cast());
            ffi::ghostty_key_event_set_action(ev, action as i32);
            ffi::ghostty_key_event_set_key(ev, key);
            ffi::ghostty_key_event_set_mods(ev, mods);
            // Shift is consumed when it produces printable non-space text
            // (e.g. Shift+';' -> ':', Shift+'a' -> 'A'). Without this, Ghostty's
            // Kitty encoder keeps Shift in effective_mods and emits a CSI u
            // sequence instead of literal text in disambiguate mode.
            let consumed_mods = if mods & 1 != 0 && text.chars().next().is_some_and(|c| !c.is_control() && c != ' ') {
                1u16
            } else {
                0u16
            };
            ffi::ghostty_key_event_set_consumed_mods(ev, consumed_mods);
            ffi::ghostty_key_event_set_utf8(ev, text.as_ptr(), text.len());
            ffi::ghostty_key_event_set_unshifted_codepoint(ev, unshifted);
            let mut buf = [0u8; 128];
            let mut len = 0usize;
            let rc = ffi::ghostty_key_encoder_encode(enc, ev, buf.as_mut_ptr(), buf.len(), &mut len);
            ffi::ghostty_key_event_free(ev);
            ffi::ghostty_key_encoder_free(enc);
            if rc == ffi::SUCCESS { buf[..len].to_vec() } else { Vec::new() }
        }
    }

    /// One mouse-wheel notch at the middle of the screen, the way the program
    /// asked for mouse reports; empty if it didn't ask (it doesn't take the wheel).
    pub fn wheel(&self, up: bool) -> Vec<u8> {
        let (cols, rows) = self.size();
        let at = Mouse { action: MouseAction::Press, button: Some(if up { 4 } else { 5 }), mods: 0, pressed: false };
        self.encode_mouse(at, cols / 2, rows / 2)
    }

    /// A mouse event at cell (`col`, `row`), from 0, encoded the way the program asked
    /// for mouse reports (tracking mode and format); empty when its mode does not
    /// report this event (or it asked for none).
    pub fn encode_mouse(&self, m: Mouse, col: u16, row: u16) -> Vec<u8> {
        self.encode_mouse_on(m, col, row, self.size(), self.hooks.cell)
    }

    /// The program's mouse tracking mode (`x10`, `normal`, `button`, `any`; None when
    /// off) and report format (`x10`, `utf8`, `sgr`, `urxvt`, `sgr_pixels`): the ones
    /// the encoder uses, which are the last set in each group whatever other DEC
    /// flags remain on. Libghostty exposes them only through the encoder, so they
    /// are read back from what it encodes for probe events on a large grid.
    pub fn mouse_mode(&self) -> (Option<&'static str>, &'static str) {
        let (grid, cell) = ((1000, 1000), (10, 20));
        let probe = |action, button, pressed, col| {
            self.encode_mouse_on(Mouse { action, button, mods: 0, pressed }, col, 4, grid, cell)
        };
        // Near the corner, which every format can say.
        let tracking = if !self.mouse_tracking() {
            None
        } else if !probe(MouseAction::Motion, None, false, 2).is_empty() {
            Some("any")
        } else if !probe(MouseAction::Motion, Some(1), true, 2).is_empty() {
            Some("button")
        } else if !probe(MouseAction::Release, Some(1), false, 2).is_empty() {
            Some("normal")
        } else {
            Some("x10")
        };
        // A press at column 301: SGR says 301, SGR pixels 3001; UTF-8 needs two bytes
        // for it where X10 cannot say it at all; urxvt is decimal without `<`.
        let press = probe(MouseAction::Press, Some(1), false, 300);
        let format = match press.strip_prefix(b"\x1b[") {
            Some(rest) if rest.starts_with(b"<0;301;") => "sgr",
            Some(rest) if rest.starts_with(b"<") => "sgr_pixels",
            Some(rest) if rest.starts_with(b"M") && rest.len() > 4 => "utf8",
            Some(rest) if rest.first().is_some_and(u8::is_ascii_digit) => "urxvt",
            _ => "x10",
        };
        (tracking, format)
    }

    fn encode_mouse_on(&self, m: Mouse, col: u16, row: u16, (cols, rows): (u16, u16), (cw, ch): (u32, u32)) -> Vec<u8> {
        unsafe {
            let (mut enc, mut ev) = (ptr::null_mut(), ptr::null_mut());
            if ffi::ghostty_mouse_encoder_new(ptr::null(), &mut enc) != ffi::SUCCESS {
                return Vec::new();
            }
            if ffi::ghostty_mouse_event_new(ptr::null(), &mut ev) != ffi::SUCCESS {
                ffi::ghostty_mouse_encoder_free(enc);
                return Vec::new();
            }
            ffi::ghostty_mouse_encoder_setopt_from_terminal(enc, self.raw);
            let size = ffi::MouseSize {
                size: size_of::<ffi::MouseSize>(),
                screen_width: cols as u32 * cw,
                screen_height: rows as u32 * ch,
                cell_width: cw,
                cell_height: ch,
                padding_top: 0,
                padding_bottom: 0,
                padding_right: 0,
                padding_left: 0,
            };
            ffi::ghostty_mouse_encoder_setopt(enc, 2, (&raw const size).cast());
            ffi::ghostty_mouse_encoder_setopt(enc, 3, (&raw const m.pressed).cast());
            ffi::ghostty_mouse_event_set_action(ev, m.action as i32);
            if let Some(button) = m.button {
                ffi::ghostty_mouse_event_set_button(ev, button);
            }
            ffi::ghostty_mouse_event_set_mods(ev, m.mods);
            let at = ffi::MousePosition { x: col as f32 * cw as f32 + 1.0, y: row as f32 * ch as f32 + 1.0 };
            ffi::ghostty_mouse_event_set_position(ev, at);
            let mut buf = [0u8; 64];
            let mut len = 0usize;
            let rc = ffi::ghostty_mouse_encoder_encode(enc, ev, buf.as_mut_ptr(), buf.len(), &mut len);
            ffi::ghostty_mouse_event_free(ev);
            ffi::ghostty_mouse_encoder_free(enc);
            if rc == ffi::SUCCESS { buf[..len].to_vec() } else { Vec::new() }
        }
    }

    /// The kitty keyboard flags the program set (bit 1: report press/release events).
    pub fn kitty_flags(&self) -> u8 {
        let mut flags = 0u8;
        unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_KITTY_KEYBOARD_FLAGS, (&raw mut flags).cast()) };
        flags
    }

    /// Whether the program asked for any mouse reports (modes 9, 1000, 1002, 1003).
    pub fn mouse_tracking(&self) -> bool {
        let mut on = false;
        unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_MOUSE_TRACKING, (&raw mut on).cast()) };
        on
    }

    /// The visible screen as rows, each padded to the screen width.
    pub fn screen_rows(&self) -> Vec<String> {
        let (cols, rows) = self.size();
        let last = (cols.saturating_sub(1), rows.saturating_sub(1) as u32);
        let Some(sel) = self.select(ffi::POINT_ACTIVE, (0, 0), last) else { return Vec::new() };
        let text = String::from_utf8_lossy(&self.format_with(ffi::FORMAT_PLAIN, Some(&sel), false, false)).into_owned();
        let mut out: Vec<String> =
            text.split('\n').take(rows as usize).map(|r| format!("{r:<w$}", w = cols as usize)).collect();
        out.resize(rows as usize, " ".repeat(cols as usize));
        out
    }

    /// Bytes of replies waiting in `take_responses`.
    pub fn pending_responses(&self) -> usize {
        self.hooks.responses.len()
    }

    /// The program name and version XTVERSION reports.
    pub fn set_xtversion(&mut self, version: &str) {
        self.hooks.xtversion = version.to_string();
    }

    /// Display facts from a viewer: default colors and cell size in pixels.
    /// `None` keeps what was known before. Changed colors queue a mode 2031 report
    /// for subscribers, even within the same light/dark scheme (they may re-query).
    pub fn set_display(&mut self, fg: Option<Rgb>, bg: Option<Rgb>, cursor: Option<Rgb>, cell: Option<(u32, u32)>) {
        let mut changed = false;
        for (opt, data, rgb) in [
            (ffi::OPT_COLOR_FOREGROUND, ffi::DATA_COLOR_FOREGROUND_DEFAULT, fg),
            (ffi::OPT_COLOR_BACKGROUND, ffi::DATA_COLOR_BACKGROUND_DEFAULT, bg),
            (ffi::OPT_COLOR_CURSOR, ffi::DATA_COLOR_CURSOR_DEFAULT, cursor),
        ] {
            if let Some(c) = rgb {
                let mut old: Rgb = [0; 3];
                let rc = unsafe { ffi::ghostty_terminal_get(self.raw, data, old.as_mut_ptr().cast()) };
                changed |= rc != ffi::SUCCESS || old != c;
                unsafe { ffi::ghostty_terminal_set(self.raw, opt, c.as_ptr().cast()) };
            }
        }
        if let Some([r, g, b]) = bg {
            self.hooks.dark = (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000 < 128;
        }
        if let Some(cell) = cell {
            self.hooks.cell = cell;
        }
        if changed && self.dec_mode(2031) {
            let mut buf = [0u8; 16];
            let mut len = 0;
            let rc = unsafe {
                ffi::ghostty_color_scheme_report_encode(self.hooks.dark as i32, buf.as_mut_ptr(), buf.len(), &mut len)
            };
            if rc == ffi::SUCCESS {
                self.hooks.responses.extend_from_slice(&buf[..len]);
            }
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (cw, ch) = self.hooks.cell;
        unsafe { ffi::ghostty_terminal_resize(self.raw, cols.max(1), rows.max(1), cw, ch) };
    }

    pub fn size(&self) -> (u16, u16) {
        let (mut cols, mut rows) = (0u16, 0u16);
        unsafe {
            ffi::ghostty_terminal_get(self.raw, ffi::DATA_COLS, (&raw mut cols).cast());
            ffi::ghostty_terminal_get(self.raw, ffi::DATA_ROWS, (&raw mut rows).cast());
        }
        (cols, rows)
    }

    pub fn alt_screen(&self) -> bool {
        let mut screen: i32 = 0;
        unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_ACTIVE_SCREEN, (&raw mut screen).cast()) };
        screen == 1
    }

    /// A DEC private mode (e.g. 1004 focus reporting).
    pub fn dec_mode(&self, mode: u16) -> bool {
        let mut cfg = ffi::ModeConfig { mode: mode & 0x7FFF, value: false };
        unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_MODE, (&raw mut cfg).cast()) };
        cfg.value
    }

    pub fn title(&self) -> String {
        let mut s = ffi::Str { ptr: ptr::null(), len: 0 };
        let rc = unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_TITLE, (&raw mut s).cast()) };
        if rc != ffi::SUCCESS || s.ptr.is_null() {
            return String::new();
        }
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(s.ptr, s.len) }).into_owned()
    }

    /// The active screen and its scrollback as plain text, soft wraps joined.
    pub fn plain_text(&self) -> String {
        String::from_utf8_lossy(&self.format(ffi::FORMAT_PLAIN, None, false)).into_owned()
    }

    /// Like [`Self::plain_text`], line for line, with each line's colors and
    /// styles as standalone SGR sequences (`\x1b[0m` first; a line never
    /// carries style into the next). Lines end in `\n`.
    pub fn styled_text(&self) -> String {
        let vt = self.format_with(ffi::FORMAT_VT, None, false, true);
        String::from_utf8_lossy(&vt).replace("\r\n", "\n")
    }

    fn grid_ref(&self, tag: i32, x: u16, y: u32) -> Option<ffi::GridRef> {
        let point = ffi::Point { tag, value: ffi::PointValue { coord: ffi::Coord { x, y } } };
        let mut out = ffi::GridRef { size: size_of::<ffi::GridRef>(), node: ptr::null_mut(), x: 0, y: 0 };
        (unsafe { ffi::ghostty_terminal_grid_ref(self.raw, point, &mut out) } == ffi::SUCCESS).then_some(out)
    }

    fn history_rows(&self) -> u32 {
        let mut bar = ffi::Scrollbar::default();
        unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_SCROLLBAR, (&raw mut bar).cast()) };
        bar.total.saturating_sub(self.size().1 as u64) as u32
    }

    fn format(&self, emit: i32, selection: Option<&ffi::Selection>, extras: bool) -> Vec<u8> {
        self.format_with(emit, selection, extras, emit == ffi::FORMAT_PLAIN)
    }

    /// `joined`: soft-wrapped lines joined and trailing space trimmed.
    fn format_with(&self, emit: i32, selection: Option<&ffi::Selection>, extras: bool, joined: bool) -> Vec<u8> {
        let screen = ffi::ScreenExtra {
            size: size_of::<ffi::ScreenExtra>(),
            cursor: extras,
            style: extras,
            hyperlink: extras,
            protection: extras,
            kitty_keyboard: extras,
            charsets: extras,
        };
        let opts = ffi::FormatterOptions {
            size: size_of::<ffi::FormatterOptions>(),
            emit,
            unwrap: joined,
            trim: joined,
            extra: ffi::TerminalExtra {
                size: size_of::<ffi::TerminalExtra>(),
                // The full palette would paint over the viewer's own theme.
                palette: false,
                modes: extras,
                scrolling_region: extras,
                tabstops: extras,
                pwd: extras,
                keyboard: extras,
                screen,
            },
            selection: selection.map_or(ptr::null(), |s| s as *const _),
        };
        let mut f = ptr::null_mut();
        if unsafe { ffi::ghostty_formatter_terminal_new(ptr::null(), &mut f, self.raw, opts) } != ffi::SUCCESS {
            return Vec::new();
        }
        let bytes = alloc_call(|out, len| unsafe { ffi::ghostty_formatter_format_alloc(f, ptr::null(), out, len) });
        unsafe { ffi::ghostty_formatter_free(f) };
        bytes.unwrap_or_default()
    }

    fn select(&self, tag: i32, (x0, y0): (u16, u32), (x1, y1): (u16, u32)) -> Option<ffi::Selection> {
        Some(ffi::Selection {
            size: size_of::<ffi::Selection>(),
            start: self.grid_ref(tag, x0, y0)?,
            end: self.grid_ref(tag, x1, y1)?,
            rectangle: false,
        })
    }

    /// Bytes that repaint this terminal on a fresh viewer: up to `history`
    /// scrollback lines (main screen only), then the screen with its modes,
    /// cursor and title.
    pub fn paint(&self, history: usize) -> Vec<u8> {
        let (cols, rows) = self.size();
        let last = (cols.saturating_sub(1), rows.saturating_sub(1) as u32);
        // A soft reset leaves mouse, focus, paste, sync and key modes alone: turn
        // them off too, so a viewer that missed their "off" (a dropped backlog)
        // ends up with exactly the screen's own modes, replayed below.
        let mut out = b"\x1b[!p\x1b[?2026l\x1b[?9l\x1b[?1000l\x1b[?1001l\x1b[?1002l\x1b[?1003l\x1b[?1004l\
\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\x1b[?2004l\x1b[?1l\x1b[?66l\x1b[?2031l\x1b[?2048l\x1b[=0;1u\
\x1b[?1049l\x1b[?1047l\x1b[?47l\x1b[H\x1b[2J"
            .to_vec();
        // The formatter only exposes the active screen. Leave alternate mode
        // on a snapshot so the viewer also gets its hidden primary screen,
        // without changing the live terminal or consuming its partial VT input.
        // Without history, the copy needs the screens only, not the scrollback.
        let primary = if !self.alt_screen() {
            None
        } else if history == 0 {
            self.screens().map(|(t, _)| t)
        } else {
            self.snapshot().and_then(|s| Self::restore(&s, usize::MAX))
        };
        if let Some(mut primary) = primary {
            primary.write(b"\x18\x1b[?1049l");
            out = primary.paint(history);
        }
        let available = self.history_rows();
        if history > 0 && available > 0 && !self.alt_screen() {
            let from = available.saturating_sub(history as u32);
            if let Some(sel) = self.select(ffi::POINT_HISTORY, (0, from), (last.0, available - 1)) {
                out.extend(self.format(ffi::FORMAT_VT, Some(&sel), false));
                // Push those lines up into the viewer's scrollback before painting the screen.
                out.extend(b"\x1b[0m\r\n".iter().chain(&b"\n".repeat(rows as usize)));
                out.extend(b"\x1b[H\x1b[2J");
            }
        }
        if self.alt_screen() {
            // The primary screen's pen, margins and charsets must not leak into this one.
            out.extend(b"\x1b[?1049h\x1b[!p");
        }
        if let Some(sel) = self.select(ffi::POINT_ACTIVE, (0, 0), last) {
            let screen = self.format(ffi::FORMAT_VT, Some(&sel), true);
            // Alternate-screen aliases can disagree with the active screen. Replay
            // only the screen chosen above, not the formatter's independent mode bits.
            // Synchronized output belongs to the old viewer and would freeze a new one.
            out.extend(strip(&screen, &[b"\x1b[?2026h", b"\x1b[?47h", b"\x1b[?1047h", b"\x1b[?1049h"]));
        }
        let title = self.title();
        if !title.is_empty() {
            out.extend(format!("\x1b]2;{title}\x1b\\").as_bytes());
        }
        out
    }

    /// Scrollback rows above the main screen: of the hidden primary screen while
    /// a full-screen app runs, as `paint` shows them.
    pub fn history_lines(&self) -> u32 {
        if !self.alt_screen() {
            return self.history_rows();
        }
        // Behind a full-screen app: counted from the screens-only copy, not the whole history.
        self.screens().map_or(0, |(_, rows)| u32::try_from(rows).unwrap_or(u32::MAX))
    }

    /// Tracks scrollback row `y` (0 is the oldest) of the active screen.
    pub fn anchor(&self, y: u32) -> Option<Anchor> {
        let point = ffi::Point { tag: ffi::POINT_HISTORY, value: ffi::PointValue { coord: ffi::Coord { x: 0, y } } };
        let mut out = ptr::null_mut();
        let rc = unsafe { ffi::ghostty_terminal_grid_ref_track(self.raw, point, &mut out) };
        (rc == ffi::SUCCESS && !out.is_null()).then_some(Anchor(out))
    }

    /// A copy of the screens without any scrollback, and how many history rows
    /// the main screen has: the snapshot up to its READY record, so it costs
    /// the screens, not the history.
    pub fn screens(&self) -> Option<(Terminal, u64)> {
        let mut prefix = Prefix { bytes: Vec::new(), parsed: 0, ready: false };
        let writer = ffi::Writer { write: prefix_write, userdata: (&raw mut prefix).cast() };
        unsafe { ffi::ghostty_snapshot_encode(self.raw, writer) };
        if !prefix.ready {
            return None;
        }
        let bytes = prefix.bytes;
        let mut d = ptr::null_mut();
        if unsafe { ffi::ghostty_snapshot_decoder_new_buf(ptr::null(), &mut d, bytes.as_ptr(), bytes.len()) }
            != ffi::SUCCESS
        {
            return None;
        }
        let mut raw = ptr::null_mut();
        let mut rows = 0u64;
        let ok = unsafe { ffi::ghostty_snapshot_decoder_ready(d, &mut raw) } == ffi::SUCCESS && !raw.is_null();
        if ok {
            let out = (&raw mut rows).cast();
            unsafe { ffi::ghostty_snapshot_decoder_get(d, ffi::SNAPSHOT_HISTORY_ROWS_PRIMARY, out) };
        }
        unsafe { ffi::ghostty_snapshot_decoder_free(d) };
        ok.then(|| (Terminal::wrap(raw, usize::MAX), rows))
    }

    /// The main screen on its own: a copy with the alternate screen left, or None
    /// when this one is already on it (or the copy fails).
    pub fn primary(&self) -> Option<Terminal> {
        if !self.alt_screen() {
            return None;
        }
        let mut primary = Self::restore(&self.snapshot()?, usize::MAX)?;
        primary.write(b"\x18\x1b[?1049l");
        Some(primary)
    }

    /// Scrollback rows `from..to` (0 is the oldest) with their colors, oldest
    /// first, one row per line: CRLF between rows, none after the last, and
    /// the pen reset at both ends. Feed it to an emulator of this width.
    pub fn history_vt(&self, from: u32, to: u32) -> Vec<u8> {
        let (cols, _) = self.size();
        let to = to.min(self.history_rows());
        if from >= to {
            return Vec::new();
        }
        let Some(sel) = self.select(ffi::POINT_HISTORY, (0, from), (cols.saturating_sub(1), to - 1)) else {
            return Vec::new();
        };
        let mut out = b"\x1b[0m".to_vec();
        out.extend(self.format_with(ffi::FORMAT_VT, Some(&sel), false, false));
        while out.ends_with(b"\r\n") {
            out.truncate(out.len() - 2);
        }
        out.extend(b"\x1b[0m");
        out
    }

    /// The active screen and its scrollback with their colors, but no modes,
    /// cursor or title: what a program left, to show above whatever runs next.
    pub fn replay(&self) -> Vec<u8> {
        let mut out = Vec::new();
        // A full-screen program's last frame goes below the primary screen and scrollback it hid.
        if self.alt_screen()
            && let Some(snapshot) = self.snapshot()
            && let Some(mut primary) = Self::restore(&snapshot, usize::MAX)
        {
            primary.write(b"\x18\x1b[?1049l");
            out = primary.replay();
            out.extend(b"\x1b[0m\r\n");
        }
        out.extend(self.format(ffi::FORMAT_VT, None, false));
        while out.last().is_some_and(|b| b" \r\n".contains(b)) {
            out.pop();
        }
        out
    }

    /// Complete binary snapshot, including any half-received escape sequence.
    pub fn snapshot(&self) -> Option<Vec<u8>> {
        alloc_call(|out, len| unsafe { ffi::ghostty_snapshot_encode_alloc(self.raw, ptr::null(), out, len) })
    }

    /// Restores a snapshot; `None` if it doesn't decode (e.g. another Ghostty version).
    pub fn restore(bytes: &[u8], scrollback_bytes: usize) -> Option<Terminal> {
        let mut d = ptr::null_mut();
        let rc = unsafe { ffi::ghostty_snapshot_decoder_new_buf(ptr::null(), &mut d, bytes.as_ptr(), bytes.len()) };
        if rc != ffi::SUCCESS {
            return None;
        }
        let mut raw = ptr::null_mut();
        let rc = unsafe { ffi::ghostty_snapshot_decoder_decode(d, &mut raw) };
        unsafe { ffi::ghostty_snapshot_decoder_free(d) };
        if rc != ffi::SUCCESS || raw.is_null() {
            return None;
        }
        Some(Terminal::wrap(raw, scrollback_bytes))
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe { ffi::ghostty_terminal_free(self.raw) }
    }
}

/// The start of a snapshot, through its READY record.
struct Prefix {
    bytes: Vec<u8>,
    parsed: usize,
    ready: bool,
}

/// Snapshot record framing: `[tag u16][len u32][crc u32][payload]` after a 10-byte envelope.
extern "C" fn prefix_write(ud: *mut c_void, data: *const u8, len: usize) -> bool {
    let p = unsafe { &mut *ud.cast::<Prefix>() };
    p.bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
    p.parsed = p.parsed.max(10);
    while p.bytes.len() >= p.parsed + 10 {
        let at = p.parsed;
        let tag = u16::from_le_bytes([p.bytes[at], p.bytes[at + 1]]);
        let size = u32::from_le_bytes(p.bytes[at + 2..at + 6].try_into().unwrap()) as usize;
        let end = at + 10 + size;
        if p.bytes.len() < end {
            break;
        }
        p.parsed = end;
        if tag == ffi::SNAPSHOT_RECORD_READY {
            p.bytes.truncate(end);
            p.ready = true;
            return false; // the history is not wanted: stop the encoder here
        }
    }
    true
}

fn strip(haystack: &[u8], needles: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if let Some(needle) = needles.iter().find(|needle| haystack[i..].starts_with(needle)) {
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out
}

fn alloc_call(f: impl FnOnce(*mut *mut u8, *mut usize) -> i32) -> Option<Vec<u8>> {
    let (mut out, mut len): (*mut u8, usize) = (ptr::null_mut(), 0);
    if f(&mut out, &mut len) != ffi::SUCCESS {
        return None;
    }
    if out.is_null() {
        return Some(Vec::new());
    }
    let bytes = unsafe { std::slice::from_raw_parts(out, len) }.to_vec();
    unsafe { ffi::ghostty_free(ptr::null::<c_void>(), out, len) };
    Some(bytes)
}

mod snapshot;
mod viewer;
pub use snapshot::Facts;
pub use viewer::{CursorStyle, ScrollTo, Scrollbar};

#[cfg(test)]
mod tests;
