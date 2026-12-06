/// End of a fixed-width field, relative to the start of its enclosing buffer.
pub(super) fn field_end(available: usize, at: usize, width: usize) -> Option<usize> {
    if at > available || width > available - at {
        None
    } else {
        Some(at + width)
    }
}

/// History rows per HISTORY chunk for a grid width (W10).
#[allow(clippy::manual_clamp)] // Keep the extracted arithmetic independent of Ord::clamp.
pub fn history_rows_per_chunk(cols: u16) -> u32 {
    let width = if cols == 0 { 1 } else { cols as u32 };
    let rows = 32768 / width;
    if rows < 16 { 16 } else if rows > 4096 { 4096 } else { rows }
}
