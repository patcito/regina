const MIN_SCROLLBACK: u32 = 500;
const MAX_SCROLLBACK: u32 = 100_000;
pub const SCROLLBACK: (u32, u32) = (MIN_SCROLLBACK, MAX_SCROLLBACK);

#[allow(clippy::manual_clamp)] // Keep the extracted arithmetic independent of Ord::clamp.
pub(super) fn clamp_scrollback(lines: u32) -> u32 {
    if lines < MIN_SCROLLBACK {
        MIN_SCROLLBACK
    } else if lines > MAX_SCROLLBACK {
        MAX_SCROLLBACK
    } else {
        lines
    }
}
