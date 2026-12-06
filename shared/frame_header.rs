//! Binary header shared by the server and client frame codecs.

pub const HEADER: usize = 9;
pub const MAX_PAYLOAD: usize = 16_777_216;

pub fn encode_header(channel: u32, kind: u8, len: u32) -> [u8; HEADER] {
    let [a, b, c, d] = channel.to_le_bytes();
    let [w, x, y, z] = len.to_le_bytes();
    [a, b, c, d, kind, w, x, y, z]
}

pub fn header_fields([a, b, c, d, kind, w, x, y, z]: [u8; HEADER]) -> (u32, u8, u32) {
    (u32::from_le_bytes([a, b, c, d]), kind, u32::from_le_bytes([w, x, y, z]))
}

/// End of the payload relative to the frame start, after the header is read.
pub fn payload_end(available: usize, len: usize) -> Option<usize> {
    if len > MAX_PAYLOAD {
        return None;
    }
    let end = HEADER + len;
    if end > available { None } else { Some(end) }
}
