//! Compact binary datagram codec (<= 1150B payload for Tailscale 1200-byte MTU).

/// Maximum encoded datagram size to fit comfortably inside a 1200-byte QUIC MTU.
pub const MAX_DATAGRAM_BYTES: usize = 1150;

pub const KIND_KEY: u8 = 1;
pub const KIND_ECHO_SYNC: u8 = 2;

pub const KEY_HEADER_LEN: usize = 1 + 4 + 8; // kind + channel + seq
pub const ECHO_SYNC_HEADER_LEN: usize = 1 + 4 + 8 + 1; // kind + channel + ack_seq + flags

/// Low-latency keystroke datagram: client -> server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyDatagram {
    pub channel: u32,
    pub seq: u64,
    pub bytes: Vec<u8>,
}

/// Echo synchronization datagram: server -> client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EchoSyncDatagram {
    pub channel: u32,
    pub ack_seq: u64,
    pub flags: u8,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Datagram {
    Key(KeyDatagram),
    EchoSync(EchoSyncDatagram),
}

impl KeyDatagram {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let total = KEY_HEADER_LEN + self.bytes.len();
        if total > MAX_DATAGRAM_BYTES {
            return Err(format!("KeyDatagram of {total} bytes exceeds {MAX_DATAGRAM_BYTES}"));
        }
        let mut out = Vec::with_capacity(total);
        out.push(KIND_KEY);
        out.extend_from_slice(&self.channel.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.bytes);
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < KEY_HEADER_LEN {
            return Err(format!("KeyDatagram too short: {} bytes", buf.len()));
        }
        if buf.len() > MAX_DATAGRAM_BYTES {
            return Err(format!("KeyDatagram too large: {} bytes", buf.len()));
        }
        if buf[0] != KIND_KEY {
            return Err(format!("unexpected KeyDatagram kind {}", buf[0]));
        }
        let channel = u32::from_le_bytes(buf[1..5].try_into().unwrap());
        let seq = u64::from_le_bytes(buf[5..13].try_into().unwrap());
        let bytes = buf[13..].to_vec();
        Ok(Self { channel, seq, bytes })
    }
}

impl EchoSyncDatagram {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let total = ECHO_SYNC_HEADER_LEN + self.payload.len();
        if total > MAX_DATAGRAM_BYTES {
            return Err(format!("EchoSyncDatagram of {total} bytes exceeds {MAX_DATAGRAM_BYTES}"));
        }
        let mut out = Vec::with_capacity(total);
        out.push(KIND_ECHO_SYNC);
        out.extend_from_slice(&self.channel.to_le_bytes());
        out.extend_from_slice(&self.ack_seq.to_le_bytes());
        out.push(self.flags);
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < ECHO_SYNC_HEADER_LEN {
            return Err(format!("EchoSyncDatagram too short: {} bytes", buf.len()));
        }
        if buf.len() > MAX_DATAGRAM_BYTES {
            return Err(format!("EchoSyncDatagram too large: {} bytes", buf.len()));
        }
        if buf[0] != KIND_ECHO_SYNC {
            return Err(format!("unexpected EchoSyncDatagram kind {}", buf[0]));
        }
        let channel = u32::from_le_bytes(buf[1..5].try_into().unwrap());
        let ack_seq = u64::from_le_bytes(buf[5..13].try_into().unwrap());
        let flags = buf[13];
        let payload = buf[14..].to_vec();
        Ok(Self { channel, ack_seq, flags, payload })
    }
}

impl Datagram {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        match self {
            Datagram::Key(k) => k.encode(),
            Datagram::EchoSync(e) => e.encode(),
        }
    }

    pub fn decode(buf: &[u8]) -> Result<Self, String> {
        let Some(&kind) = buf.first() else {
            return Err("empty datagram".into());
        };
        match kind {
            KIND_KEY => KeyDatagram::decode(buf).map(Datagram::Key),
            KIND_ECHO_SYNC => EchoSyncDatagram::decode(buf).map(Datagram::EchoSync),
            other => Err(format!("unknown datagram kind {other}")),
        }
    }
}

/// Maximum out-of-order sequence entries buffered per channel before dropping further gaps.
pub const MAX_OOO_SEQS: usize = 64;

/// Per-channel contiguous ordered delivery ledger.
///
/// Tracks `applied_seq` (`next_expected_seq == applied_seq + 1`), rejects duplicates
/// (`seq == 0 || seq <= applied_seq`), and buffers bounded out-of-order entries until
/// any gap closes so input is always delivered strictly in sequence order.
#[derive(Default, Debug)]
pub struct SeqLedger {
    /// Highest cumulative sequence confirmed delivered to the daemon/holder with no known failed prefix.
    applied_seq: u64,
    /// Highest sequence processed (for deduplication even if an earlier write failed delivery).
    accepted_seq: u64,
    /// Lowest sequence that failed downstream holder delivery on a reliable stream and was not retried.
    /// While `Some(_)`, `applied_seq` cannot advance past the pre-gap watermark so cumulative ACKs
    /// never silently retire a known failed write.
    failed_seq: Option<u64>,
    /// True once unordered datagram mode (`accept`) has been observed on this ledger.
    datagram_seen: bool,
    buffered: std::collections::BTreeMap<u64, Vec<u8>>,
}

impl SeqLedger {
    pub fn applied_seq(&self) -> u64 {
        self.applied_seq
    }

    pub fn next_expected_seq(&self) -> u64 {
        self.accepted_seq.saturating_add(1)
    }

    pub fn buffered_len(&self) -> usize {
        self.buffered.len()
    }

    /// Accepts `(seq, bytes)` into the contiguous ledger and returns every contiguous
    /// `(seq, bytes)` entry now ready to apply in order.
    pub fn accept(&mut self, seq: u64, bytes: &[u8]) -> Vec<(u64, Vec<u8>)> {
        self.datagram_seen = true;
        self.accept_inner(seq, bytes)
    }

    /// Accepts `(seq, bytes)` from an ordered reliable stream (`INPUT_SEQ`).
    ///
    /// In pure reliable-stream mode (no datagram mode observed and no buffered out-of-order entries),
    /// frames arrive in sender order: deduplicate `seq <= accepted_seq` and deliver any higher `seq`
    /// immediately without blocking on gaps from older relays. If an earlier write failed holder
    /// delivery (`failed_seq.is_some()`), later sequences are still delivered once the holder
    /// recovers, but cumulative `applied_seq` stays frozen below the failed write so ACKs never
    /// silently retire discarded input.
    ///
    /// If datagram mode has been used on this channel, falls back to strict contiguous ordering so
    /// stream fallback frames never skip over in-flight or buffered datagrams.
    pub fn accept_reliable(&mut self, seq: u64, bytes: &[u8]) -> Vec<(u64, Vec<u8>)> {
        if self.datagram_seen || !self.buffered.is_empty() {
            return self.accept_inner(seq, bytes);
        }
        if seq == 0 || seq <= self.accepted_seq {
            return Vec::new();
        }
        if self.failed_seq == Some(seq) {
            self.failed_seq = None;
        }
        self.accepted_seq = seq;
        if self.failed_seq.is_none() {
            self.applied_seq = seq;
        }
        vec![(seq, bytes.to_vec())]
    }

    fn accept_inner(&mut self, seq: u64, bytes: &[u8]) -> Vec<(u64, Vec<u8>)> {
        if seq == 0 || seq <= self.accepted_seq {
            return Vec::new();
        }
        if seq == self.accepted_seq + 1 {
            let mut ready = vec![(seq, bytes.to_vec())];
            self.accepted_seq = seq;
            if self.failed_seq == Some(seq) {
                self.failed_seq = None;
            }
            if self.failed_seq.is_none() {
                self.applied_seq = seq;
            }
            while let Some(next_bytes) = self.buffered.remove(&(self.accepted_seq + 1)) {
                self.accepted_seq += 1;
                if self.failed_seq.is_none() {
                    self.applied_seq = self.accepted_seq;
                }
                ready.push((self.accepted_seq, next_bytes));
            }
            return ready;
        }
        if !self.buffered.contains_key(&seq) {
            if self.buffered.len() < MAX_OOO_SEQS {
                self.buffered.insert(seq, bytes.to_vec());
            } else if self.buffered.keys().next_back().is_some_and(|&max| seq < max) {
                self.buffered.pop_last();
                self.buffered.insert(seq, bytes.to_vec());
            }
        }
        Vec::new()
    }

    /// Rewinds ledger state when downstream holder delivery fails after taking `ready`.
    /// On a reliable stream (`rebuffer = false`), records the failed sequence so cumulative
    /// `applied_seq` never advances past it unless that sequence is retried and succeeds.
    pub fn rollback(&mut self, previous_applied: u64, failed: Vec<(u64, Vec<u8>)>, rebuffer: bool) {
        self.applied_seq = self.applied_seq.min(previous_applied);
        self.accepted_seq = previous_applied;
        if rebuffer {
            for (seq, bytes) in failed {
                if seq > previous_applied && self.buffered.len() < MAX_OOO_SEQS {
                    self.buffered.entry(seq).or_insert(bytes);
                }
            }
        } else if let Some((first_failed, _)) = failed.first() {
            self.failed_seq = Some(self.failed_seq.map_or(*first_failed, |f| f.min(*first_failed)));
        }
    }
}

/// Per-channel sequence deduplication/ordering tracker for incoming `KeyDatagram`s.
#[derive(Default)]
pub struct SeqDeduper {
    channels: std::collections::HashMap<u32, SeqLedger>,
}

impl SeqDeduper {
    /// Accepts `(channel, seq, bytes)` into that channel's contiguous ordered ledger,
    /// returning any contiguous `(seq, bytes)` entries ready to apply in order.
    pub fn accept_ordered(&mut self, channel: u32, seq: u64, bytes: &[u8]) -> Vec<(u64, Vec<u8>)> {
        self.channels.entry(channel).or_default().accept(seq, bytes)
    }

    /// Returns `true` if `seq` immediately advances contiguous applied state for `channel`
    /// (empty-payload convenience wrapper around [`Self::accept_ordered`]).
    pub fn accept(&mut self, channel: u32, seq: u64) -> bool {
        !self.accept_ordered(channel, seq, &[]).is_empty()
    }

    /// Highest contiguous applied sequence for `channel`.
    pub fn last(&self, channel: u32) -> u64 {
        self.channels.get(&channel).map_or(0, SeqLedger::applied_seq)
    }

    /// Next contiguous sequence expected on `channel`.
    pub fn next_expected(&self, channel: u32) -> u64 {
        self.channels.get(&channel).map_or(1, SeqLedger::next_expected_seq)
    }
}

#[cfg(test)]
mod seq_ledger_tests {
    use super::SeqLedger;

    #[test]
    fn reliable_stream_failed_write_freezes_cumulative_ack_after_recovery() {
        let mut ledger = SeqLedger::default();
        assert_eq!(ledger.accept_reliable(1, b"a"), vec![(1, b"a".to_vec())]);
        assert_eq!(ledger.applied_seq(), 1);

        // seq 2 is accepted from stream, then fails holder delivery and rolls back.
        let taken = ledger.accept_reliable(2, b"b");
        assert_eq!(taken, vec![(2, b"b".to_vec())]);
        ledger.rollback(1, taken, false);
        assert_eq!(ledger.applied_seq(), 1);

        // Once the holder recovers and seq 3 arrives, seq 3 is delivered (terminal does not stall)
        // BUT cumulative applied_seq MUST stay frozen at 1 so no ACK silently retires failed seq 2.
        assert_eq!(ledger.accept_reliable(3, b"c"), vec![(3, b"c".to_vec())]);
        assert_eq!(ledger.applied_seq(), 1);

        // Duplicate seq 3 is still deduplicated.
        assert!(ledger.accept_reliable(3, b"c").is_empty());
        assert_eq!(ledger.applied_seq(), 1);
    }

    #[test]
    fn mixed_datagram_and_stream_does_not_skip_in_flight_datagram() {
        let mut ledger = SeqLedger::default();
        assert_eq!(ledger.accept(1, b"a"), vec![(1, b"a".to_vec())]);
        assert_eq!(ledger.applied_seq(), 1);

        // Datagram seq 3 arrives out of order (seq 2 still in flight).
        assert!(ledger.accept(3, b"c").is_empty());
        assert_eq!(ledger.applied_seq(), 1);

        // Stream fallback seq 4 must NOT skip missing datagram seq 2.
        assert!(ledger.accept_reliable(4, b"d").is_empty());
        assert_eq!(ledger.applied_seq(), 1);

        // Once datagram seq 2 arrives, 2, 3, and 4 drain contiguously in order.
        assert_eq!(
            ledger.accept(2, b"b"),
            vec![(2, b"b".to_vec()), (3, b"c".to_vec()), (4, b"d".to_vec())]
        );
        assert_eq!(ledger.applied_seq(), 4);
        assert_eq!(ledger.buffered_len(), 0);
    }
}
