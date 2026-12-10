//! Outgoing terminal input and reconnect buffering. Prediction uses a separate display overlay.

const MAX_DISCONNECTED_BYTES: usize = 4096;

/// Input typed while disconnected outgrew the buffer: all of it was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overflowed;

#[derive(Default)]
pub struct TerminalInput {
    last_seq: u64,
    disconnected: Vec<u8>,
    overflow: bool,
}

impl TerminalInput {
    pub fn new_attachment(&mut self) {
        self.last_seq = 0;
    }

    pub fn sequence(&mut self) -> u64 {
        self.last_seq = self
            .last_seq
            .checked_add(1)
            .expect("input sequence exhausted");
        self.last_seq
    }

    pub fn buffer(&mut self, bytes: &[u8]) {
        if bytes.contains(&0x03) {
            self.disconnected.clear();
            self.overflow = false;
        } else if bytes.len() > MAX_DISCONNECTED_BYTES - self.disconnected.len() {
            self.disconnected.clear();
            self.overflow = true;
        } else if !self.overflow {
            self.disconnected.extend_from_slice(bytes);
        }
    }

    pub fn take_buffer(&mut self) -> Result<Vec<u8>, Overflowed> {
        if std::mem::take(&mut self.overflow) {
            Err(Overflowed)
        } else {
            Ok(std::mem::take(&mut self.disconnected))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_replays_only_complete_input_once() {
        let mut input = TerminalInput::default();
        assert_eq!(input.sequence(), 1);
        input.buffer(b"ab");
        input.new_attachment();
        assert_eq!(input.sequence(), 1);
        assert_eq!(input.take_buffer(), Ok(b"ab".to_vec()));
        assert_eq!(input.take_buffer(), Ok(vec![]));
        input.buffer(&[0; MAX_DISCONNECTED_BYTES]);
        input.buffer(b"cd");
        input.buffer(b"e");
        assert_eq!(input.take_buffer(), Err(Overflowed));
        input.buffer(b"ab");
        input.buffer(&[3]);
        assert_eq!(input.take_buffer(), Ok(vec![]));
    }

    #[test]
    fn a_paste_larger_than_the_buffer_is_refused_whole_and_reported_once() {
        let mut input = TerminalInput::default();
        input.buffer(b"rm -rf ./build");
        input.buffer(&vec![b'x'; MAX_DISCONNECTED_BYTES + 1]);
        input.buffer(b"\r");
        assert_eq!(input.take_buffer(), Err(Overflowed), "no partial command survives an overflow");
        assert_eq!(input.take_buffer(), Ok(vec![]), "the overflow is reported once");
        input.buffer(b"ok");
        assert_eq!(input.take_buffer(), Ok(b"ok".to_vec()));
        let exact = vec![b'y'; MAX_DISCONNECTED_BYTES];
        input.buffer(&exact);
        assert_eq!(input.take_buffer(), Ok(exact), "a frame that exactly fills the buffer fits");
        input.buffer(&[0; MAX_DISCONNECTED_BYTES]);
        input.buffer(&[3]);
        input.buffer(b"after");
        assert_eq!(input.take_buffer(), Ok(b"after".to_vec()), "Ctrl-C after an overflow starts over");
    }
}
