//! Per-channel output queues with credit (COMPAT W11). A connection's writer
//! pulls frames from the outboxes of its channels; producers (terminals,
//! event subscriptions, tunnels, relays) push into them.

use bytes::Bytes;
use regina_proto::frame;
use std::collections::VecDeque;

/// Unsent bytes past which a viewer's backlog is dropped for a repaint.
pub const BEHIND_LIMIT: usize = 4 << 20;
/// Largest DATA payload per frame.
pub const MAX_DATA: usize = 16 * 1024;

#[derive(Debug, Clone)]
pub enum Item {
    /// Stream bytes (use credit).
    Data(Bytes),
    /// HISTORY payload (uses credit, may overdraw by one chunk).
    History(Vec<u8>),
    /// Any other frame kind (no credit).
    Frame(u8, Vec<u8>),
}

pub struct Outbox {
    pub q: VecDeque<Item>,
    pub queued: usize,
    pub credit: i64,
    /// Not sent yet: the attach reply must go first.
    pub paused: bool,
    /// A CLOSE is queued: the channel ends once it is out.
    pub closing: bool,
    /// The writer may ask its producer for more (deferred history).
    pub wants_more: bool,
}

impl Default for Outbox {
    fn default() -> Self {
        Outbox { q: VecDeque::new(), queued: 0, credit: i64::from(frame::WINDOW), paused: false, closing: false, wants_more: false }
    }
}

/// One frame ready for the wire.
pub struct Out {
    pub kind: u8,
    pub payload: Bytes,
}

impl Outbox {
    pub fn push_data(&mut self, b: Bytes) {
        if b.is_empty() || self.closing {
            return;
        }
        self.queued += b.len();
        self.q.push_back(Item::Data(b));
    }

    pub fn push_frame(&mut self, kind: u8, payload: Vec<u8>) {
        if self.closing {
            return;
        }
        self.q.push_back(Item::Frame(kind, payload));
    }

    pub fn push_history(&mut self, p: Vec<u8>) {
        self.queued += p.len();
        self.q.push_back(Item::History(p));
    }

    /// Queues the final CLOSE; nothing after it.
    pub fn close(&mut self, payload: Vec<u8>) {
        if !self.closing {
            self.q.push_back(Item::Frame(frame::CLOSE, payload));
            self.closing = true;
            self.wants_more = false;
        }
    }

    /// Drops unsent output (keeps the newest PTY_STATE and RESIZE).
    pub fn drop_backlog(&mut self) {
        let mut pty = None;
        let mut resize = None;
        let items: Vec<Item> = self.q.drain(..).collect();
        for it in items {
            match it {
                Item::Frame(frame::PTY_STATE, p) => pty = Some(p),
                Item::Frame(frame::RESIZE, p) => resize = Some(p),
                Item::Frame(frame::CLOSE, p) => {
                    // Never lose a CLOSE.
                    self.closing = false;
                    resize.take();
                    pty.take();
                    self.q.push_back(Item::Frame(frame::CLOSE, p));
                    self.closing = true;
                    break;
                }
                _ => {}
            }
        }
        if let Some(p) = resize {
            self.q.push_front(Item::Frame(frame::RESIZE, p));
        }
        if let Some(p) = pty {
            self.q.push_back(Item::Frame(frame::PTY_STATE, p));
        }
        self.queued = 0;
    }

    pub fn add_credit(&mut self, n: u32) {
        self.credit = (self.credit + i64::from(n)).min(i64::from(u32::MAX) * 4);
    }

    /// Takes the next frames the credit allows, at most `budget` payload bytes.
    pub fn pull(&mut self, budget: usize, out: &mut Vec<Out>) {
        if self.paused {
            return;
        }
        let mut used = 0;
        while used < budget {
            let Some(front) = self.q.front_mut() else { break };
            match front {
                Item::Frame(..) => {
                    let Some(Item::Frame(kind, p)) = self.q.pop_front() else { unreachable!() };
                    used += p.len() + frame::HEADER;
                    out.push(Out { kind, payload: Bytes::from(p) });
                }
                Item::Data(b) => {
                    if self.credit <= 0 {
                        break;
                    }
                    let n = b.len().min(MAX_DATA).min(self.credit as usize);
                    let chunk = b.split_to(n);
                    let empty = b.is_empty();
                    self.credit -= n as i64;
                    self.queued -= n;
                    used += n;
                    out.push(Out { kind: frame::DATA, payload: chunk });
                    if empty {
                        self.q.pop_front();
                    }
                }
                Item::History(_) => {
                    if self.credit <= 0 {
                        break;
                    }
                    let Some(Item::History(p)) = self.q.pop_front() else { unreachable!() };
                    self.credit -= p.len() as i64;
                    self.queued -= p.len();
                    used += p.len();
                    out.push(Out { kind: frame::HISTORY, payload: Bytes::from(p) });
                }
            }
        }
    }

    /// Whether the writer has anything it could send now.
    pub fn ready(&self) -> bool {
        !self.paused
            && match self.q.front() {
                Some(Item::Frame(..)) => true,
                Some(_) => self.credit > 0,
                None => false,
            }
    }

    pub fn has_data(&self) -> bool {
        self.q.iter().any(|i| matches!(i, Item::Data(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credit_bounds_data_but_not_frames() {
        let mut o = Outbox { credit: 10, ..Default::default() };
        o.push_data(Bytes::from_static(b"0123456789abcdef"));
        o.push_frame(frame::PTY_STATE, vec![0; 9]);
        let mut out = Vec::new();
        o.pull(usize::MAX, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0].payload[..], b"0123456789");
        assert!(!o.ready(), "the frame waits behind the data");
        o.add_credit(100);
        out.clear();
        o.pull(usize::MAX, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(&out[0].payload[..], b"abcdef");
        assert_eq!(out[1].kind, frame::PTY_STATE);
    }

    #[test]
    fn backlog_drop_keeps_state_and_close() {
        let mut o = Outbox::default();
        o.push_frame(frame::RESIZE, vec![1, 0, 1, 0]);
        o.push_data(Bytes::from(vec![b'x'; 100]));
        o.push_frame(frame::PTY_STATE, vec![1; 9]);
        o.drop_backlog();
        assert_eq!(o.queued, 0);
        assert_eq!(o.q.len(), 2);
        o.close(Vec::new());
        o.drop_backlog();
        assert!(matches!(o.q.back(), Some(Item::Frame(frame::CLOSE, _))));
    }

    #[test]
    fn data_frames_are_at_most_16k() {
        let mut o = Outbox { credit: 1 << 30, ..Default::default() };
        o.push_data(Bytes::from(vec![0u8; 40_000]));
        let mut out = Vec::new();
        o.pull(usize::MAX, &mut out);
        assert_eq!(out.iter().map(|f| f.payload.len()).collect::<Vec<_>>(), vec![16384, 16384, 7232]);
    }
}
