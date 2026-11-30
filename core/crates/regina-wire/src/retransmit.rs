//! The sender's side of key datagrams: keep each until its ACK, resend it on a
//! timer, and hand back what never got through for the reliable stream.

use crate::datagram::KeyDatagram;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

pub const RETRANSMIT_INTERVAL: Duration = Duration::from_millis(75);
pub const MAX_RETRANSMITS: u8 = 8;

/// Unacked `KeyDatagram` tracker for retransmission over QUIC datagrams.
#[derive(Default)]
pub struct RetransmitQueue {
    /// Per-channel queue of (datagram, last_sent, attempts).
    pending: HashMap<u32, VecDeque<(KeyDatagram, Instant, u8)>>,
    /// Datagrams whose retransmit budget elapsed without ACK, retained for ordered fallback.
    exhausted: HashMap<u32, VecDeque<KeyDatagram>>,
}

impl RetransmitQueue {
    pub fn push(&mut self, dg: KeyDatagram, now: Instant) {
        self.pending.entry(dg.channel).or_default().push_back((dg, now, 1));
    }

    /// Removes all pending and exhausted datagrams for `channel` with `seq <= ack_seq`.
    pub fn ack(&mut self, channel: u32, ack_seq: u64) {
        if let Some(q) = self.pending.get_mut(&channel) {
            while q.front().is_some_and(|(d, _, _)| d.seq <= ack_seq) {
                q.pop_front();
            }
            if q.is_empty() {
                self.pending.remove(&channel);
            }
        }
        if let Some(q) = self.exhausted.get_mut(&channel) {
            while q.front().is_some_and(|d| d.seq <= ack_seq) {
                q.pop_front();
            }
            if q.is_empty() {
                self.exhausted.remove(&channel);
            }
        }
    }

    /// Returns datagrams due for retransmission at `now` and moves any that
    /// exceeded `MAX_RETRANSMITS` into `exhausted` for ordered stream fallback.
    pub fn due(&mut self, now: Instant, interval: Duration) -> Vec<KeyDatagram> {
        let mut out = Vec::new();
        let exhausted = &mut self.exhausted;
        self.pending.retain(|&channel, q| {
            q.retain_mut(|(dg, last_sent, attempts)| {
                if *attempts >= MAX_RETRANSMITS {
                    exhausted.entry(channel).or_default().push_back(dg.clone());
                    return false;
                }
                if now.duration_since(*last_sent) >= interval {
                    *last_sent = now;
                    *attempts += 1;
                    out.push(dg.clone());
                }
                true
            });
            !q.is_empty()
        });
        out
    }

    pub fn take_exhausted(&mut self, channel: u32) -> Vec<KeyDatagram> {
        self.exhausted.remove(&channel).map(Vec::from).unwrap_or_default()
    }

    /// Channels that have exhausted datagrams waiting for the stream.
    pub fn exhausted_channels(&self) -> Vec<u32> {
        self.exhausted.keys().copied().collect()
    }

    /// Forgets everything for a channel (its attachment ended).
    pub fn forget(&mut self, channel: u32) {
        self.pending.remove(&channel);
        self.exhausted.remove(&channel);
    }

    pub fn len(&self) -> usize {
        self.pending.values().map(VecDeque::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
