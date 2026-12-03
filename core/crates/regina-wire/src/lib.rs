//! The direct-connection wire format, shared by herdr-core and its clients
//! (schema/README.md "Connecting", "Framed mode", "Sequenced input").
//!
//! herdr-core re-exports these from its own modules (`wire`, `quic::proto`,
//! `quic::cert`, `quic::client`), so there is one implementation of the
//! protocol for the core, its core-to-core dialer and the mobile app. Nothing
//! here does I/O or needs an async runtime.

pub mod auth;
pub mod datagram;
pub mod frame;
pub mod hello;
pub mod pairing;
pub mod pin;
pub mod quic;
pub mod retransmit;

/// TLS ALPN of every direct connection, QUIC and TLS-over-TCP alike.
pub const ALPN: &[u8] = b"regina/1";

/// The protocol generation this crate speaks (`hello.generation`).
pub const GENERATION: u32 = 1;

/// The server name every direct client sends: the certificate is pinned by
/// its hash, so the name only has to be stable.
pub const SERVER_NAME: &str = "regina.local";

/// The format as bytes, written out by hand: a change to any of these is a
/// change to what herdr-core 0.1.19+ and every direct client put on the wire,
/// never a refactor. (These encoders moved here verbatim from herdr-core's
/// wire.rs, quic/proto.rs and quic/cert.rs.)
#[cfg(test)]
mod golden {
    use super::*;

    #[test]
    fn constants_are_the_protocols() {
        assert_eq!(ALPN, b"regina/1");
        assert_eq!(GENERATION, 1);
        assert_eq!(SERVER_NAME, "regina.local");
        assert_eq!(auth::AUTH_MAGIC, b"REGINA-AUTH\n");
        assert_eq!((auth::MIN_AUTH_TOKEN_LEN, auth::MAX_AUTH_TOKEN_LEN), (16, 4096));
        use frame::*;
        assert_eq!((HEADER, MAX_PAYLOAD, WINDOW), (9, 16 << 20, 256 * 1024));
        assert_eq!(
            [
                DATA,
                CREDIT,
                CLOSE,
                RESIZE,
                FOCUS,
                FACTS,
                AUTOMATIC_INPUT,
                PTY_STATE,
                INPUT_SEQ,
                SCHED_FOCUS,
                READY,
                HISTORY,
                HISTORY_END,
                PING,
                PONG
            ],
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]
        );
        assert_eq!((PTY_ECHO, PTY_ICANON), (1, 2));
        assert_eq!(datagram::MAX_DATAGRAM_BYTES, 1150);
        assert_eq!((datagram::KIND_KEY, datagram::KIND_ECHO_SYNC), (1, 2));
        assert_eq!(retransmit::RETRANSMIT_INTERVAL, std::time::Duration::from_millis(75));
        assert_eq!(retransmit::MAX_RETRANSMITS, 8);
        assert_eq!(hello::ORDERED_KEY_DATAGRAMS, "ordered_key_datagrams");
        assert_eq!(hello::STREAM_INPUT_ONLY, "stream_input_only");
        assert_eq!(hello::PER_CHANNEL_STREAMS, "per_channel_streams");
    }

    #[test]
    fn frames_and_payloads_are_byte_exact() {
        use frame::*;
        assert_eq!(encode(7, DATA, b"hi"), [7, 0, 0, 0, 0, 2, 0, 0, 0, b'h', b'i']);
        assert_eq!(encode(0x0102_0304, CLOSE, b""), [4, 3, 2, 1, 2, 0, 0, 0, 0]);
        assert_eq!(decode_header(&[7, 0, 0, 0, 8, 3, 1, 0, 0]), Ok((7, INPUT_SEQ, 259)));
        assert_eq!(encode_pty_state(3, 0x0102_0304_0506_0708), [3, 8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(encode_input_seq(9, b"ls"), [9, 0, 0, 0, 0, 0, 0, 0, b'l', b's']);
        assert_eq!(encode_history(3, 80, b"x"), [3, 0, 0, 0, 80, 0, b'x']);
        assert_eq!(encode_ready(120, 40, 2000), [120, 0, 40, 0, 0xd0, 0x07, 0, 0]);
        assert_eq!(encode_resize(80, 24), [80, 0, 24, 0]);
    }

    #[test]
    fn datagrams_and_the_preamble_are_byte_exact() {
        use datagram::*;
        let key = KeyDatagram { channel: 5, seq: 0x1122, bytes: b"a".to_vec() };
        assert_eq!(key.encode().unwrap(), [1, 5, 0, 0, 0, 0x22, 0x11, 0, 0, 0, 0, 0, 0, b'a']);
        let ack = EchoSyncDatagram { channel: 5, ack_seq: 7, flags: 3, payload: Vec::new() };
        assert_eq!(ack.encode().unwrap(), [2, 5, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 3]);
        let mut want = b"REGINA-AUTH\n".to_vec();
        want.extend([16, 0, 0, 0]);
        want.extend(b"0123456789abcdef");
        assert_eq!(auth::preamble("0123456789abcdef").unwrap(), want);
    }

    #[test]
    fn a_direct_hello_says_what_it_always_said() {
        let (p, offer) = hello::direct_params(&serde_json::json!({"framed": true, "client": "phone"}));
        assert!(!offer);
        assert_eq!(
            p,
            serde_json::json!({"generation": 1, "framed": true, "client": "phone", "features": ["stream_input_only"]})
        );
        let (p, offer) =
            hello::direct_params(&serde_json::json!({"framed": true, "features": ["ordered_key_datagrams"]}));
        assert!(offer);
        assert_eq!(p, serde_json::json!({"generation": 1, "framed": true, "features": ["ordered_key_datagrams"]}));
    }
}
