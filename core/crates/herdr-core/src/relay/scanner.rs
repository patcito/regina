//! Lightweight stateless byte scanner helpers for the hot path.
//!
//! Handles protocol-level duties without instantiating a server-side
//! `ghostty_vt::Terminal`:
//! - Answering terminal queries (DA1/DA2, DSR, XTVERSION, OSC 10/11/12,
//!   color-scheme 996n, cell/screen size 16t/18t, DECRQM, Kitty keyboard `?u`,
//!   and OSC 7501 capability probe).
//! - Extracting OSC 7501 status reports and OSC 0/2 window titles.
//! - Tracking DEC private modes needed by the core (`1049/1047/47`, `1004`,
//!   `2004`, `2026`, `2031`, `9001`).

use crate::viewers::Display;
use ghostty_vt::StatusReport;

/// Context needed to answer terminal queries without a materialized `Screen`.
pub struct ScanContext<'a> {
    pub cols: u16,
    pub rows: u16,
    pub identity: &'a str,
    pub display: Option<&'a Display>,
    pub alt_screen: bool,
    pub dec_1004: bool,
    pub dec_2004: bool,
    pub dec_2026: bool,
    pub dec_2031: bool,
    pub win32_input: bool,
}

/// Notifications and mode updates extracted from a single `feed_raw` call.
#[derive(Default, Debug)]
pub struct RawScan {
    /// Viewer-safe bytes (with answered queries stripped and any Kitty file rewrites applied).
    pub out: Vec<u8>,
    /// OSC 7501 status reports seen in this chunk.
    pub reports: Vec<StatusReport>,
    /// Last OSC 0/2 title change seen in this chunk, if any.
    pub title: Option<String>,
    /// DEC private mode updates seen in this chunk.
    pub alt_screen: Option<bool>,
    pub dec_1004: Option<bool>,
    pub dec_2004: Option<bool>,
    pub dec_2026: Option<bool>,
    pub dec_2031: Option<bool>,
    /// The program asked where the cursor is (`CSI 6n` / `CSI ?6n`). Only an
    /// emulator knows: the sequence stays in `out` and the caller answers it
    /// from a materialized screen (`Screens::push_raw`).
    pub cursor_query: bool,
}

/// Returns `Some(true)` for a light background, `Some(false)` for dark, or `None` if unset/invalid.
pub fn is_light_bg(display: Option<&Display>) -> Option<bool> {
    let [r, g, b] = parse_hex_rgb(display?.bg.as_deref()?)?;
    // Match ghostty-vt's dark/light threshold: `(r*299 + g*587 + b*114) / 1000 < 128`.
    let dark = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000 < 128;
    Some(!dark)
}

/// Color-scheme notification (`CSI ? 997 ; 1/2 n`) when mode 2031 is active.
pub fn color_scheme_report(light: bool) -> &'static [u8] {
    if light { b"\x1b[?997;2n" } else { b"\x1b[?997;1n" }
}

fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let hex = hex.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

/// Scans a non-query escape sequence for OSC 0/2 title, OSC 7501 status reports,
/// and DEC private mode toggles.
pub(super) fn observe_sequence(seq: &[u8], scan: &mut RawScan) {
    if let Some(rest) = seq.strip_prefix(b"\x1b[?") {
        observe_dec_private_mode(rest, scan);
        return;
    }
    if let Some(body) = strip_osc(seq) {
        if let Some(title) = body.strip_prefix(b"0;").or_else(|| body.strip_prefix(b"2;")) {
            scan.title = Some(String::from_utf8_lossy(title).into_owned());
        } else if let Some(payload) = body.strip_prefix(b"7501;")
            && let Some(report) = parse_osc_7501(payload)
        {
            scan.reports.push(report);
        }
    }
}

fn observe_dec_private_mode(rest: &[u8], scan: &mut RawScan) {
    let Some((&last, params)) = rest.split_last() else { return };
    let on = match last {
        b'h' => true,
        b'l' => false,
        _ => return,
    };
    for p in params.split(|&b| b == b';') {
        match p {
            b"1049" | b"1047" | b"47" => scan.alt_screen = Some(on),
            b"1004" => scan.dec_1004 = Some(on),
            b"2004" => scan.dec_2004 = Some(on),
            b"2026" => scan.dec_2026 = Some(on),
            b"2031" => scan.dec_2031 = Some(on),
            _ => {}
        }
    }
}

/// A cursor position request (`CSI 6n`, `CSI ?6n`): its answer needs the screen.
pub(crate) fn is_cursor_query(seq: &[u8]) -> bool {
    matches!(seq, b"\x1b[6n" | b"\x1b[?6n")
}

/// Attempts to answer a terminal query without a materialized `Screen`.
/// Returns `Some(reply_bytes)` if answered (caller strips the query from viewer
/// output), or `None` if unrecognized (caller passes the sequence through).
pub(super) fn answer_query(seq: &[u8], ctx: &ScanContext<'_>, scan: &RawScan) -> Option<Vec<u8>> {
    if let Some(csi) = seq.strip_prefix(b"\x1b[") {
        return answer_csi_query(csi, ctx, scan);
    }
    if let Some((body, bel)) = strip_osc_with_term(seq) {
        return answer_osc_query(body, bel, ctx);
    }
    None
}

fn answer_csi_query(csi: &[u8], ctx: &ScanContext<'_>, scan: &RawScan) -> Option<Vec<u8>> {
    match csi {
        // DA1 (Primary Device Attributes)
        b"c" | b"0c" => Some(b"\x1b[?62;22c".to_vec()),
        // DA2 (Secondary Device Attributes)
        b">c" | b">0c" => Some(b"\x1b[>1;10;0c".to_vec()),
        // XTVERSION
        b">q" | b">0q" => Some(format!("\x1bP>|{}\x1b\\", ctx.identity).into_bytes()),
        // DSR: Operating Status
        b"5n" => Some(b"\x1b[0n".to_vec()),
        // DSR 6n (cursor position) is not answered here: see `is_cursor_query`.
        // Color scheme query (CSI ? 996 n)
        b"?996n" => Some(color_scheme_report(is_light_bg(ctx.display).unwrap_or(false)).to_vec()),
        // Cell size in pixels (CSI 16 t)
        b"16t" => {
            let [w, h] = ctx.display.and_then(|d| d.cell).unwrap_or([8, 16]);
            Some(format!("\x1b[6;{h};{w}t").into_bytes())
        }
        // Terminal size in characters (CSI 18 t)
        b"18t" => Some(format!("\x1b[8;{};{}t", ctx.rows, ctx.cols).into_bytes()),
        // Kitty keyboard protocol query (CSI ? u)
        b"?u" => Some(b"\x1b[?0u".to_vec()),
        _ => {
            // DECRQM: CSI ? <mode> $ p
            if let Some(mid) = csi.strip_prefix(b"?").and_then(|s| s.strip_suffix(b"$p"))
                && let Ok(mode_str) = std::str::from_utf8(mid)
                && let Ok(mode) = mode_str.parse::<u16>()
            {
                let status = match mode {
                    2027 => 1, // grapheme clustering is always on like Ghostty
                    1049 | 1047 | 47 => if scan.alt_screen.unwrap_or(ctx.alt_screen) { 1 } else { 2 },
                    1004 => if scan.dec_1004.unwrap_or(ctx.dec_1004) { 1 } else { 2 },
                    2004 => if scan.dec_2004.unwrap_or(ctx.dec_2004) { 1 } else { 2 },
                    2026 => if scan.dec_2026.unwrap_or(ctx.dec_2026) { 1 } else { 2 },
                    2031 => if scan.dec_2031.unwrap_or(ctx.dec_2031) { 1 } else { 2 },
                    9001 => if ctx.win32_input { 1 } else { 2 },
                    _ => 0,
                };
                return Some(format!("\x1b[?{mode};{status}$y").into_bytes());
            }
            None
        }
    }
}

fn answer_osc_query(body: &[u8], bel: bool, ctx: &ScanContext<'_>) -> Option<Vec<u8>> {
    let term = if bel { "\x07" } else { "\x1b\\" };
    match body {
        b"10;?" => {
            let [r, g, b] = ctx.display.and_then(|d| parse_hex_rgb(d.fg.as_deref()?)).unwrap_or([0xff, 0xff, 0xff]);
            Some(format!("\x1b]10;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{term}").into_bytes())
        }
        b"11;?" => {
            let [r, g, b] = ctx
                .display
                .and_then(|d| parse_hex_rgb(d.bg.as_deref()?))
                .unwrap_or([0x28, 0x2c, 0x34]);
            Some(format!("\x1b]11;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{term}").into_bytes())
        }
        b"12;?" => {
            let [r, g, b] = ctx
                .display
                .and_then(|d| parse_hex_rgb(d.cursor.as_deref()?))
                .unwrap_or([0xff, 0xff, 0xff]);
            Some(format!("\x1b]12;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{term}").into_bytes())
        }
        b"7501;?" => Some(format!("\x1b]7501;?{term}").into_bytes()),
        _ => None,
    }
}

fn strip_osc(seq: &[u8]) -> Option<&[u8]> {
    strip_osc_with_term(seq).map(|(body, _)| body)
}

fn strip_osc_with_term(seq: &[u8]) -> Option<(&[u8], bool)> {
    let rest = seq.strip_prefix(b"\x1b]")?;
    if let Some(body) = rest.strip_suffix(b"\x07") {
        Some((body, true))
    } else if let Some(body) = rest.strip_suffix(b"\x1b\\") {
        Some((body, false))
    } else {
        None
    }
}

/// Parses an OSC 7501 status report payload (everything after `7501;`).
pub(super) fn parse_osc_7501(payload: &[u8]) -> Option<StatusReport> {
    let text = std::str::from_utf8(payload).ok()?;
    let mut state: Option<&'static str> = None;
    let mut kind: Option<&'static str> = None;
    let mut progress: Option<u8> = None;
    let mut id = String::new();
    let mut app = String::new();
    let mut title = String::new();
    let mut message = String::new();

    for part in text.split(':') {
        let Some((k, v)) = part.split_once('=') else { continue };
        match k {
            "state" => {
                state = match v {
                    "idle" => Some("idle"),
                    "working" => Some("working"),
                    "done" => Some("done"),
                    "blocked" => Some("blocked"),
                    "error" => Some("error"),
                    "clear" => Some("clear"),
                    _ => return None,
                };
            }
            "kind" => {
                kind = match v {
                    "permission" => Some("permission"),
                    "question" => Some("question"),
                    "auth" => Some("auth"),
                    _ => None,
                };
            }
            "progress" => {
                if let Ok(p) = v.parse::<u8>()
                    && p <= 100
                {
                    progress = Some(p);
                }
            }
            "id" => id = v.to_string(),
            "app" => app = v.to_string(),
            "title" => {
                if let Some(bytes) = decode_base64(v.as_bytes()) {
                    title = String::from_utf8_lossy(&bytes).into_owned();
                }
            }
            "msg" => {
                if let Some(bytes) = decode_base64(v.as_bytes()) {
                    message = String::from_utf8_lossy(&bytes).into_owned();
                }
            }
            _ => {}
        }
    }

    let state = state?;
    if state != "blocked" {
        kind = None;
    }
    if state != "working" && state != "blocked" {
        progress = None;
    }

    Some(StatusReport { state, kind, progress, id, app, title, message })
}

fn decode_base64(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for &b in input {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}
