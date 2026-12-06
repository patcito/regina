/// Longest incomplete CSI or ESC sequence held back.
pub(super) const HOLD_CSI: usize = 256;
/// Longest incomplete string held back, except for APC.
const HOLD_STR: usize = 16_384;
const HOLD_APC: usize = 65_536;

pub(super) enum Escape {
    Restart,
    Csi,
    String,
    Hold,
    Flush,
}

#[allow(clippy::manual_range_contains)] // Scalar comparisons keep extraction independent of range traits.
pub(super) fn escape_byte(held: usize, b: u8) -> Escape {
    if b == 0x1b {
        Escape::Restart
    } else if held == 1 && b == b'[' {
        Escape::Csi
    } else if held == 1 && (b == b']' || b == b'P' || b == b'_' || b == b'^' || b == b'X') {
        Escape::String
    } else if b >= 0x20 && b <= 0x2f && held < HOLD_CSI {
        Escape::Hold
    } else {
        Escape::Flush
    }
}

pub(super) fn string_ends(kind: u8, after_escape: bool, b: u8) -> bool {
    (kind == b']' && b == 0x07) || (after_escape && b == b'\\')
}

pub(super) fn hold_string(kind: u8, len: usize, interesting: bool) -> bool {
    let limit = if kind == b'_' { HOLD_APC } else { HOLD_STR };
    interesting && len <= limit
}
