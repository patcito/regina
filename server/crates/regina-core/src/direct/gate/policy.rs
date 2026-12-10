pub(super) enum Decision {
    Validate,
    Busy,
    Evict,
    Check,
}

/// Pure admission decision before any pending slot is modified.
#[allow(clippy::too_many_arguments)] // The pure policy takes a snapshot from the locked gate.
pub(super) fn decide(
    validated: bool,
    banned: bool,
    cooling_down: bool,
    total: usize,
    pressure: usize,
    bucket: u32,
    per_ip: u32,
    capacity: usize,
) -> Decision {
    if !validated && (banned || total >= pressure) {
        Decision::Validate
    } else if (validated && bucket >= per_ip) || bucket == u32::MAX || (banned && cooling_down) {
        Decision::Busy
    } else if total >= capacity {
        Decision::Evict
    } else {
        Decision::Check
    }
}
