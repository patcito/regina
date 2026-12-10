/// Requires `start <= n` and a nonzero `width`.
pub(super) fn in_block(n: u64, start: u64, width: u64) -> bool {
    (n - start) / width < 9
}
