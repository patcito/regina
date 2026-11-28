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

/// Maximum number of out-of-order frames held for one attachment.
pub const MAX_OOO_SEQS: usize = 64;
/// Maximum bytes held across those frames. A single large paste behind one lost
/// key fits; the memory an attachment can pin while a gap is open does not grow.
pub const MAX_OOO_BYTES: usize = 4 << 20;

/// Per-attachment sequence state. Only a successful daemon handoff advances the watermark.
#[derive(Default, Debug)]
pub struct SeqLedger {
    applied_seq: u64,
    /// Stream-only mode: the highest sequence taken, for deduplication while the
    /// watermark lags behind it.
    highest_seq: u64,
    /// Stream-only mode: a handoff failed and the sender will not retry. The watermark
    /// stays below that sequence for the rest of the attachment so no later ACK covers it.
    frozen: bool,
    buffered: std::collections::BTreeMap<u64, Vec<u8>>,
    buffered_bytes: usize,
}

impl SeqLedger {
    pub fn applied_seq(&self) -> u64 {
        self.applied_seq
    }

    pub fn next_expected_seq(&self) -> u64 {
        self.applied_seq.saturating_add(1)
    }

    /// Return a batch for the caller to deliver under the viewer lock. `Err` means the
    /// reorder bounds were exceeded and the caller must close the attachment before
    /// releasing that lock.
    pub(crate) fn ready(&mut self, seq: u64, bytes: &[u8], contiguous: bool) -> Result<Vec<(u64, Vec<u8>)>, ()> {
        if !contiguous {
            // Frames arrive in sender order over a reliable stream: offsets and gaps are
            // legitimate, anything not above what was already taken is a duplicate.
            if seq <= self.applied_seq.max(self.highest_seq) {
                return Ok(Vec::new());
            }
            self.highest_seq = seq;
            return Ok(vec![(seq, bytes.to_vec())]);
        }
        if seq <= self.applied_seq {
            return Ok(Vec::new());
        }
        if seq != self.next_expected_seq() {
            if !self.buffered.contains_key(&seq) {
                if !self.reserve(1, bytes.len()) {
                    return Err(());
                }
                self.buffered.insert(seq, bytes.to_vec());
            }
            // A parked expected frame (e.g. a stream INPUT_SEQ that hit a holder
            // relink and will not be retried by the sender) may already sit at
            // next_expected_seq(); drain it so later frames cannot wedge behind it.
            return Ok(self.drain_ready());
        }
        // The expected frame, whether first seen now or kept back after a failed
        // handoff: a retry carries the same bytes, so either copy will do.
        if let Some(kept) = self.buffered.remove(&seq) {
            self.buffered_bytes -= kept.len();
        }
        let mut batch = vec![(seq, bytes.to_vec())];
        let mut last = seq;
        while let Some(next) = last.checked_add(1)
            && let Some(bytes) = self.buffered.remove(&next)
        {
            self.buffered_bytes -= bytes.len();
            batch.push((next, bytes));
            last = next;
        }
        Ok(batch)
    }

    /// Drains any contiguous prefix parked at `next_expected_seq()`, e.g. after a
    /// holder relinks or when a newer frame arrives behind a parked stream frame.
    pub(crate) fn drain_ready(&mut self) -> Vec<(u64, Vec<u8>)> {
        let mut batch = Vec::new();
        let mut expected = self.next_expected_seq();
        while let Some(bytes) = self.buffered.remove(&expected) {
            self.buffered_bytes -= bytes.len();
            batch.push((expected, bytes));
            let Some(next) = expected.checked_add(1) else {
                break;
            };
            expected = next;
        }
        batch
    }

    /// The daemon took `seq` and everything before it in this batch.
    pub(crate) fn delivered(&mut self, seq: u64) {
        debug_assert!(seq > self.applied_seq);
        if !self.frozen {
            self.applied_seq = seq;
        }
    }

    /// The daemon did not take `rest` (the undelivered tail of a batch) but may again later.
    /// Contiguous mode keeps it for the sender's retry of the same numbers; `Err` means the
    /// reorder bounds cannot hold it and the attachment must close. Stream-only senders do
    /// not retry: the frames are gone, later frames still flow, and the watermark never
    /// advances past the gap so no cumulative ACK claims what was discarded.
    pub(crate) fn undelivered(&mut self, rest: Vec<(u64, Vec<u8>)>, contiguous: bool) -> Result<(), ()> {
        if !contiguous {
            self.frozen = true;
            return Ok(());
        }
        let bytes = rest.iter().map(|(_, b)| b.len()).sum();
        if !self.reserve(rest.len(), bytes) {
            return Err(());
        }
        for (seq, bytes) in rest {
            debug_assert!(seq > self.applied_seq);
            self.buffered.insert(seq, bytes);
        }
        Ok(())
    }

    fn reserve(&mut self, frames: usize, bytes: usize) -> bool {
        let fits = self.buffered.len() + frames <= MAX_OOO_SEQS
            && self.buffered_bytes.checked_add(bytes).is_some_and(|total| total <= MAX_OOO_BYTES);
        if fits {
            self.buffered_bytes += bytes;
        }
        fits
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
        let ledger = self.channels.entry(channel).or_default();
        let ready = ledger.ready(seq, bytes, true).unwrap_or_default();
        if let Some((seq, _)) = ready.last() {
            ledger.delivered(*seq);
        }
        ready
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

    use super::{Datagram, EchoSyncDatagram, KeyDatagram, MAX_DATAGRAM_BYTES, MAX_OOO_BYTES, MAX_OOO_SEQS};

    #[test]
    fn only_handoff_advances_the_prefix() {
        let mut ledger = SeqLedger::default();
        assert!(ledger.ready(2, b"b", true).unwrap().is_empty());
        let ready = ledger.ready(1, b"a", true).unwrap();
        assert_eq!(ready, [(1, b"a".to_vec()), (2, b"b".to_vec())]);
        assert_eq!(ledger.applied_seq(), 0);
        ledger.delivered(1);
        assert_eq!(ledger.applied_seq(), 1);
    }

    #[test]
    fn contiguous_mode_keeps_a_failed_frame_for_its_retry() {
        let mut ledger = SeqLedger::default();
        assert!(ledger.ready(3, b"c", true).unwrap().is_empty());
        let batch = ledger.ready(1, b"a", true).unwrap();
        assert_eq!(batch, [(1, b"a".to_vec())]);
        ledger.delivered(1);
        let batch = ledger.ready(2, b"b", true).unwrap();
        assert_eq!(batch, [(2, b"b".to_vec()), (3, b"c".to_vec())]);
        // The daemon took neither 2 nor 3: both wait, the watermark stays at 1, and a
        // duplicate of a kept frame is not a second copy. Any later arrival retries
        // the parked prefix so stream frames that are never retried cannot wedge.
        ledger.undelivered(batch, true).unwrap();
        assert_eq!(ledger.applied_seq(), 1);
        assert_eq!(ledger.next_expected_seq(), 2);
        let retry = ledger.ready(3, b"c", true).unwrap();
        assert_eq!(retry, [(2, b"b".to_vec()), (3, b"c".to_vec())]);
        ledger.undelivered(retry, true).unwrap();
        // A newer frame 4 joins the parked prefix and drains [2, 3, 4] together.
        let batch = ledger.ready(4, b"d", true).unwrap();
        assert_eq!(batch, [(2, b"b".to_vec()), (3, b"c".to_vec()), (4, b"d".to_vec())]);
        for (seq, _) in &batch {
            ledger.delivered(*seq);
        }
        assert_eq!(ledger.applied_seq(), 4);
        assert_eq!(ledger.buffered_bytes, 0);
        assert!(ledger.buffered.is_empty());
    }

    #[test]
    fn stream_only_mode_freezes_the_watermark_below_a_lost_frame() {
        let mut ledger = SeqLedger::default();
        assert_eq!(ledger.ready(10, b"a", false).unwrap(), [(10, b"a".to_vec())]);
        ledger.delivered(10);
        let lost = ledger.ready(11, b"b", false).unwrap();
        ledger.undelivered(lost, false).unwrap();
        // Later frames still flow (gaps are fine on a stream) but the watermark never covers 11.
        assert_eq!(ledger.ready(13, b"d", false).unwrap(), [(13, b"d".to_vec())]);
        ledger.delivered(13);
        assert_eq!(ledger.applied_seq(), 10);
        // Nothing at or below the highest frame taken is accepted twice, frozen or not.
        assert!(ledger.ready(11, b"b", false).unwrap().is_empty());
        assert!(ledger.ready(13, b"d", false).unwrap().is_empty());
        assert!(ledger.ready(0, b"z", false).unwrap().is_empty());
        assert_eq!(ledger.ready(14, b"e", false).unwrap(), [(14, b"e".to_vec())]);
    }

    #[test]
    fn reorder_bounds_count_frames_and_total_bytes_but_not_in_order_size() {
        let mut ledger = SeqLedger::default();
        for seq in 2..2 + MAX_OOO_SEQS as u64 {
            assert!(ledger.ready(seq, b"x", true).unwrap().is_empty());
        }
        assert!(ledger.ready(1000, b"x", true).is_err(), "frame count bound");
        assert!(ledger.ready(5, b"x", true).unwrap().is_empty(), "a duplicate of a kept frame is not an overflow");
        let batch = ledger.ready(1, b"a", true).unwrap();
        assert_eq!(batch.len(), 1 + MAX_OOO_SEQS);
        assert_eq!(ledger.buffered_bytes, 0);

        let mut ledger = SeqLedger::default();
        let big = vec![b'p'; MAX_OOO_BYTES / 2 + 1];
        assert!(ledger.ready(2, &big, true).unwrap().is_empty(), "one large paste behind a lost key fits");
        assert!(ledger.ready(3, &big, true).is_err(), "total bytes bound");
        assert_eq!(ledger.buffered_bytes, big.len(), "a refused frame reserves nothing");
        let in_order = vec![b'q'; MAX_OOO_BYTES + 1];
        let batch = ledger.ready(1, &in_order, true).unwrap();
        assert_eq!(batch.len(), 2, "in-order frames are never size-limited by the reorder buffer");
        assert_eq!(ledger.buffered_bytes, 0);
        // What a failed handoff cannot keep closes the attachment instead of being dropped.
        let mut ledger = SeqLedger::default();
        assert!(ledger.undelivered(vec![(1, vec![0; MAX_OOO_BYTES + 1])], true).is_err());
        assert_eq!(ledger.buffered_bytes, 0);
    }

    #[test]
    fn sequence_edges_never_panic() {
        for contiguous in [false, true] {
            let mut ledger = SeqLedger::default();
            assert!(ledger.ready(0, b"z", contiguous).unwrap().is_empty(), "zero is never a sequence");
            assert_eq!(ledger.applied_seq(), 0);
        }
        // The end of the number space: the last frame is taken, nothing can follow it.
        let mut ledger = SeqLedger { applied_seq: u64::MAX - 1, ..SeqLedger::default() };
        assert_eq!(ledger.next_expected_seq(), u64::MAX);
        assert_eq!(ledger.ready(u64::MAX, b"a", true).unwrap(), [(u64::MAX, b"a".to_vec())]);
        ledger.delivered(u64::MAX);
        assert_eq!(ledger.next_expected_seq(), u64::MAX);
        assert!(ledger.ready(u64::MAX, b"a", true).unwrap().is_empty());
        let mut ledger = SeqLedger::default();
        assert_eq!(ledger.ready(u64::MAX, b"a", false).unwrap(), [(u64::MAX, b"a".to_vec())]);
        ledger.delivered(u64::MAX);
        assert!(ledger.ready(u64::MAX, b"a", false).unwrap().is_empty());
        // A far-ahead number in contiguous mode is only ever one bounded entry.
        let mut ledger = SeqLedger::default();
        assert!(ledger.ready(u64::MAX, b"a", true).unwrap().is_empty());
        assert_eq!(ledger.buffered.len(), 1);
    }

    /// xorshift64*: deterministic, no dependency.
    fn rng(state: &mut u64) -> u64 {
        *state ^= *state >> 12;
        *state ^= *state << 25;
        *state ^= *state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[test]
    fn decoders_survive_arbitrary_bytes_and_round_trip_valid_datagrams() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut decoded = 0usize;
        for _ in 0..20_000 {
            let len = (rng(&mut state) % 1_400) as usize;
            let mut buf: Vec<u8> = (0..len).map(|_| rng(&mut state) as u8).collect();
            // Steer a share of inputs at the real kinds so the body parsers run too.
            if !buf.is_empty() && rng(&mut state).is_multiple_of(2) {
                buf[0] = 1 + (rng(&mut state) % 2) as u8;
            }
            if let Ok(dg) = Datagram::decode(&buf) {
                decoded += 1;
                assert!(buf.len() <= MAX_DATAGRAM_BYTES);
                assert_eq!(dg.encode().unwrap(), buf, "decode then encode must reproduce the datagram");
            }
            let _ = KeyDatagram::decode(&buf);
            let _ = EchoSyncDatagram::decode(&buf);
        }
        assert!(decoded > 1_000, "the steered share must exercise the body parsers ({decoded})");

        for _ in 0..2_000 {
            let n = (rng(&mut state) % 1_200) as usize;
            let bytes: Vec<u8> = (0..n).map(|_| rng(&mut state) as u8).collect();
            let key = KeyDatagram { channel: rng(&mut state) as u32, seq: rng(&mut state), bytes: bytes.clone() };
            match key.encode() {
                Ok(wire) => assert_eq!(Datagram::decode(&wire).unwrap(), Datagram::Key(key)),
                Err(_) => assert!(super::KEY_HEADER_LEN + n > MAX_DATAGRAM_BYTES),
            }
            let sync = EchoSyncDatagram {
                channel: rng(&mut state) as u32,
                ack_seq: rng(&mut state),
                flags: rng(&mut state) as u8,
                payload: bytes,
            };
            match sync.encode() {
                Ok(wire) => assert_eq!(Datagram::decode(&wire).unwrap(), Datagram::EchoSync(sync)),
                Err(_) => assert!(super::ECHO_SYNC_HEADER_LEN + n > MAX_DATAGRAM_BYTES),
            }
        }
    }

    #[test]
    fn ledger_invariants_hold_under_random_reordering_loss_and_retries() {
        let mut state = 0xD1B5_4A32_D192_ED03u64;
        for contiguous in [true, false] {
            let mut ledger = SeqLedger::default();
            let mut delivered: Vec<u64> = Vec::new();
            let mut open = true;
            let mut last_sent = 0u64;
            for _ in 0..5_000 {
                if !open {
                    break;
                }
                // Contiguous mode: few enough distinct numbers that the walk can never fill the
                // reorder buffer (ordering, duplicates and failed handoffs are under test, not the
                // bound). Stream-only mode: what a reliable stream carries, numbers that only go
                // up with gaps, plus the odd duplicate.
                let seq = if contiguous {
                    rng(&mut state) % 24
                } else {
                    last_sent += rng(&mut state) % 3;
                    last_sent
                };
                let bytes = vec![seq as u8; (rng(&mut state) % 3) as usize];
                let before = ledger.applied_seq();
                let batch = match ledger.ready(seq, &bytes, contiguous) {
                    Ok(batch) => batch,
                    Err(()) => {
                        assert!(contiguous, "stream-only mode never overflows");
                        open = false;
                        continue;
                    }
                };
                assert!(ledger.buffered.len() <= MAX_OOO_SEQS);
                assert_eq!(ledger.buffered_bytes, ledger.buffered.values().map(Vec::len).sum::<usize>());
                if contiguous {
                    assert!(batch.windows(2).all(|w| w[1].0 == w[0].0 + 1), "contiguous batches are consecutive");
                    assert!(batch.first().is_none_or(|(s, _)| *s == before + 1));
                }
                // Every number the daemon takes is taken once; a random share of handoffs fails.
                let mut rest = batch.into_iter();
                while let Some((seq, bytes)) = rest.next() {
                    if rng(&mut state).is_multiple_of(7) {
                        let mut tail = vec![(seq, bytes)];
                        tail.extend(rest);
                        if ledger.undelivered(tail, contiguous).is_err() {
                            open = false;
                        }
                        break;
                    }
                    assert!(!delivered.contains(&seq), "sequence {seq} delivered twice ({contiguous})");
                    delivered.push(seq);
                    ledger.delivered(seq);
                }
                assert!(ledger.applied_seq() >= before, "the watermark never moves backwards");
                if contiguous {
                    assert!((1..=ledger.applied_seq()).all(|s| delivered.contains(&s)), "an ACK covers only delivered input");
                } else {
                    assert!(ledger.applied_seq() == 0 || delivered.contains(&ledger.applied_seq()));
                }
            }
            assert!(delivered.len() > 10, "the walk must deliver something ({contiguous})");
        }
    }

    #[test]
    fn parked_frame_drains_on_later_frame_and_on_relink() {
        // Scenario 1: seq 1 parked during holder relink, then seq 2 arrives without
        // seq 1 being retried (e.g. reliable stream INPUT_SEQ). ready(2) must drain [1, 2].
        let mut ledger = SeqLedger::default();
        let batch = ledger.ready(1, b"paste", true).unwrap();
        assert_eq!(batch, vec![(1, b"paste".to_vec())]);
        ledger.undelivered(batch, true).unwrap();
        assert_eq!(ledger.applied_seq(), 0);
        assert_eq!(ledger.buffered.len(), 1);

        let drained = ledger.ready(2, b"x", true).unwrap();
        assert_eq!(drained, vec![(1, b"paste".to_vec()), (2, b"x".to_vec())]);
        assert!(ledger.buffered.is_empty());
        assert_eq!(ledger.buffered_bytes, 0);

        // Scenario 2: holder relinks before any further keystroke arrives -> drain_ready
        // flushes the parked prefix immediately.
        let mut ledger2 = SeqLedger::default();
        let b1 = ledger2.ready(1, b"abc", true).unwrap();
        ledger2.undelivered(b1, true).unwrap();
        let flushed = ledger2.drain_ready();
        assert_eq!(flushed, vec![(1, b"abc".to_vec())]);
        assert!(ledger2.buffered.is_empty());
        assert_eq!(ledger2.buffered_bytes, 0);
    }
}
