//! Outgoing terminal input. Only the VT output stream supplies terminal glyphs and cursor position.

const MAX_DISCONNECTED_BYTES: usize = 4096;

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

    pub fn take_buffer(&mut self) -> Result<Vec<u8>, ()> {
        if std::mem::take(&mut self.overflow) {
            Err(())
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
        assert_eq!(input.take_buffer(), Err(()));
        input.buffer(b"ab");
        input.buffer(&[3]);
        assert_eq!(input.take_buffer(), Ok(vec![]));
    }
}
