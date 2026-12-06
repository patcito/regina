/// Converts whole seconds without overflowing the configured millisecond count.
pub(super) fn integer_millis(seconds: i64) -> Option<u64> {
    if seconds < 0 {
        return None;
    }
    (seconds as u64).checked_mul(1000)
}
