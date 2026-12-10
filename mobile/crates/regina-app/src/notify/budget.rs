pub const PER_MINUTE: usize = 6;
/// At most this many of the global budget can go to one terminal.
pub const PER_TERMINAL_MINUTE: usize = 3;

pub(super) fn global_room(recent: usize) -> bool {
    recent < PER_MINUTE
}

pub(super) fn terminal_room(recent: usize) -> bool {
    recent < PER_TERMINAL_MINUTE
}
