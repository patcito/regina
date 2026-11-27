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

/// Per-channel sequence deduplication/ordering tracker for incoming `KeyDatagram`s.
#[derive(Default)]
pub struct SeqDeduper {
    last_seq: std::collections::HashMap<u32, u64>,
}

impl SeqDeduper {
    /// Returns `true` if `seq` is strictly newer than the last seen sequence for `channel`
    /// (advancing the watermark), or `false` if it is a duplicate / out-of-order retransmit.
    pub fn accept(&mut self, channel: u32, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        let entry = self.last_seq.entry(channel).or_insert(0);
        if seq > *entry {
            *entry = seq;
            true
        } else {
            false
        }
    }

    pub fn last(&self, channel: u32) -> u64 {
        self.last_seq.get(&channel).copied().unwrap_or(0)
    }
}
