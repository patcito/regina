use super::*;

#[test]
fn resize_replaces_stalled_and_partially_sent_paints_atomically() {
    let mut out = Outbox::default();
    out.open(1);
    out.data(1, &vec![b'a'; WINDOW + 10]);
    while out.next_frame().is_some() {}
    out.resize(1, &[80, 0, 24, 0]);
    out.data(1, b"paint A");
    out.resize(1, &[90, 0, 30, 0]);
    out.data(1, &vec![b'b'; CHUNK * 2]);
    assert!(out.next_frame().is_none(), "no size transition ahead of stalled DATA");
    out.credit(1, CHUNK);
    let size = out.next_frame().unwrap();
    assert_eq!(size[4], RESIZE);
    assert_eq!(&size[HEADER..], &[90, 0, 30, 0]);
    assert_eq!(out.next_frame().unwrap()[4], DATA);
    out.resize(1, &[100, 0, 40, 0]);
    assert!(!out.data(1, &vec![0; MAX_PENDING + 1]));
    out.data(1, b"\x18latest");
    assert!(out.next_frame().is_none());
    out.credit(1, 100);
    let size = out.next_frame().unwrap();
    assert_eq!(size[4], RESIZE);
    assert_eq!(&size[HEADER..], &[100, 0, 40, 0]);
    assert_eq!(&out.next_frame().unwrap()[HEADER..], b"\x18latest");
    assert!(out.next_frame().is_none());
}

#[test]
fn a_relay_keeps_charged_bytes_before_their_resize_boundary() {
    let mut out = Outbox::default();
    out.open(1);
    out.data(1, &vec![b'a'; WINDOW + 10]);
    while out.next_frame().is_some() {}
    out.ordered_resize(1, &[90, 0, 30, 0]);
    out.data(1, b"paint");
    assert_eq!(out.queued(1), 15, "upstream bytes must not lose their eventual CREDIT");
    assert!(out.next_frame().is_none());
    out.credit(1, 15);
    assert_eq!(&out.next_frame().unwrap()[HEADER..], &[b'a'; 10]);
    assert_eq!(out.next_frame().unwrap()[4], RESIZE);
    assert_eq!(&out.next_frame().unwrap()[HEADER..], b"paint");
    assert!(out.next_frame().is_none());
}

#[test]
fn attach_stream_waits_for_its_reply_before_announcing_the_grid() {
    let mut out = Outbox::default();
    out.open_paused(1);
    out.resize(1, &[80, 0, 24, 0]);
    out.data(1, b"paint");
    assert!(out.next_frame().is_none());
    out.control(encode(0, DATA, b"attach reply"));
    out.resume(1);
    assert_eq!(&out.next_frame().unwrap()[HEADER..], b"attach reply");
    assert_eq!(out.next_frame().unwrap()[4], RESIZE);
    assert_eq!(out.next_frame().unwrap()[4], DATA);
}

#[test]
fn round_trips_and_rejects_oversized_frames() {
    let frame = encode(7, DATA, b"hi");
    let (channel, kind, len) = decode_header(frame[..HEADER].try_into().unwrap()).unwrap();
    assert_eq!((channel, kind, len, &frame[HEADER..]), (7, DATA, 2, &b"hi"[..]));

    let mut huge = [0u8; HEADER];
    huge[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(decode_header(&huge).is_err());
}

#[test]
fn replies_past_the_cap_drop_everything_and_take_nothing_more() {
    let mut out = Outbox::default();
    out.control(vec![0; MAX_CONTROL / 2]);
    assert!(out.next_frame().is_some(), "what is sent stops counting");
    out.control(vec![0; MAX_CONTROL / 2]);
    out.control(vec![0; MAX_CONTROL / 2]);
    assert!(!out.overflowed);
    out.control(vec![0; 1]);
    out.control(vec![0; 1]);
    assert!(out.overflowed && out.next_frame().is_none());
}

#[test]
fn a_program_that_ends_still_delivers_its_last_output_first() {
    let mut out = Outbox::default();
    out.open(1);
    assert!(out.data(1, &vec![b'a'; WINDOW]));
    assert!(out.data(1, b"FINAL"));
    out.finish(1, b"{}");
    let kinds = |out: &mut Outbox| {
        std::iter::from_fn(|| out.next_frame()).map(|f| (f[4], f.len() - HEADER)).collect::<Vec<_>>()
    };
    let first = kinds(&mut out);
    assert!(first.iter().all(|(kind, _)| *kind == DATA), "no CLOSE while output waits for credit");
    out.credit(1, 5);
    let rest = kinds(&mut out);
    assert_eq!(rest, [(DATA, 5), (CLOSE, 2)], "the last output, then the end");
}

#[test]
fn a_line_stream_that_falls_behind_still_delivers_whole_lines() {
    let mut out = Outbox::default();
    out.open(1);
    let line = [vec![b'x'; 99], b"\n".to_vec()].concat();
    let mut overflowed = false;
    let mut sent = Vec::new();
    for _ in 0..MAX_PENDING / line.len() + 10_000 {
        if !out.data_lines(1, &line) {
            overflowed = out.data(1, b"MISSED\n");
            break;
        }
        while let Some(f) = out.next_frame() {
            sent.extend(&f[HEADER..]); // the window, ending mid-line
        }
    }
    assert!(overflowed);
    out.credit(1, usize::MAX / 2);
    while let Some(f) = out.next_frame() {
        sent.extend(&f[HEADER..]);
    }
    let text = String::from_utf8(sent).unwrap();
    assert!(text.ends_with("MISSED\n"));
    assert!(text.lines().all(|l| l == "MISSED" || l.len() == 99), "a line was cut");
}

#[test]
fn a_stalled_stream_never_blocks_control_or_other_streams() {
    let mut out = Outbox::default();
    out.open(1);
    out.open(2);
    assert!(out.data(1, &vec![b'a'; WINDOW * 2]));
    // Drain stream 1's whole window: it's now stalled waiting for credit.
    let mut sent = 0;
    while let Some(f) = out.next_frame() {
        sent += f.len() - HEADER;
    }
    assert_eq!(sent, WINDOW);

    out.control(encode(0, DATA, b"reply"));
    assert!(out.data(2, b"other viewer"));
    assert_eq!(&out.next_frame().unwrap()[HEADER..], b"reply");
    assert_eq!(&out.next_frame().unwrap()[HEADER..], b"other viewer");
    assert!(out.next_frame().is_none());

    // Streams take turns rather than one starving the other.
    out.credit(1, 100);
    assert!(out.data(2, b"more"));
    let first = out.next_frame().unwrap();
    let second = out.next_frame().unwrap();
    assert_ne!(first[..4], second[..4]);

    // Too far behind: the backlog is dropped so the caller can repaint.
    assert!(!out.data(1, &vec![b'b'; MAX_PENDING]));
}

#[test]
fn relay_ack_requires_a_known_mapping_in_the_current_attachment() {
    let conn = Conn::default();
    assert_eq!(conn.confirm_relayed_ack(1, 30), 0);
    assert_eq!(conn.record_relayed_send(1, Some(30), true), Some(1));
    assert_eq!(conn.confirm_relayed_ack(1, 2), 0);
    assert_eq!(conn.confirm_relayed_ack(1, 1), 30);
    assert_eq!(conn.record_relayed_send(1, Some(31), true), Some(2));
    assert!(conn.on_relayed_line_lost(1));
    conn.on_relayed_reattach(1);
    assert_eq!(conn.record_relayed_send(1, Some(32), true), Some(1));
    assert_eq!(conn.confirm_relayed_ack(1, 1), 30);
}

#[test]
fn relay_ack_edges_never_confirm_more_than_was_sent() {
    let conn = Conn::default();
    // An ACK beyond anything sent (a peer counting its own numbers) confirms nothing new.
    assert_eq!(conn.confirm_relayed_ack(1, u64::MAX), 0);
    assert_eq!(conn.record_relayed_send(1, Some(u64::MAX - 1), true), Some(1));
    assert_eq!(conn.record_relayed_send(1, Some(u64::MAX), true), Some(2));
    assert_eq!(conn.confirm_relayed_ack(1, u64::MAX), 0, "out of range upstream numbers are not cumulative");
    assert_eq!(conn.confirm_relayed_ack(1, 2), u64::MAX);
    assert_eq!(conn.confirm_relayed_ack(1, 1), u64::MAX, "a stale lower ACK never lowers the translation");
    // A downgraded (unsequenced) write blocks every later confirmation for the attachment.
    let conn = Conn::default();
    assert_eq!(conn.record_relayed_send(1, Some(1), true), Some(1));
    conn.mark_relayed_unconfirmed_data(1, true);
    assert_eq!(conn.record_relayed_send(1, Some(3), true), Some(2));
    assert_eq!(conn.confirm_relayed_ack(1, 2), 0);
    // Legacy DATA without a sequence does not block, and a relay without a sequence
    // mapping (no regina_echo there) never invents one.
    let conn = Conn::default();
    conn.mark_relayed_unconfirmed_data(1, false);
    assert_eq!(conn.record_relayed_send(1, Some(9), false), None);
    assert_eq!(conn.confirm_relayed_ack(1, 1), 0);
}

fn rng(state: &mut u64) -> u64 {
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    state.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

#[tokio::test]
async fn frame_and_payload_codecs_survive_arbitrary_bytes() {
    let mut state = 0xA076_1D64_78BD_642Fu64;
    for _ in 0..20_000 {
        let len = (rng(&mut state) % 40) as usize;
        let bytes: Vec<u8> = (0..len).map(|_| rng(&mut state) as u8).collect();
        match decode_input_seq(&bytes) {
            Some((seq, rest)) => {
                assert!(bytes.len() >= 8);
                assert_eq!(encode_input_seq(seq, rest), bytes);
            }
            None => assert!(bytes.len() < 8),
        }
        match decode_pty_state(&bytes) {
            Some((flags, ack)) => assert_eq!(encode_pty_state(flags, ack).as_slice(), bytes.as_slice()),
            None => assert_ne!(bytes.len(), 9),
        }
        if let Ok(header) = <[u8; HEADER]>::try_from(bytes.as_slice()) {
            match decode_header(&header) {
                Ok((_, _, len)) => assert!(len <= MAX_PAYLOAD),
                Err(_) => assert!(u32::from_le_bytes(header[5..9].try_into().unwrap()) as usize > MAX_PAYLOAD),
            }
        }
    }
    // A header announcing more than a frame may carry is an error before any allocation,
    // and a frame cut anywhere is a clean end or an error, never a panic or a hang.
    let (mut client, mut server) = tokio::io::duplex(1 << 16);
    let mut oversized = encode(1, DATA, b"");
    oversized[5..9].copy_from_slice(&((MAX_PAYLOAD as u32) + 1).to_le_bytes());
    tokio::io::AsyncWriteExt::write_all(&mut client, &oversized).await.unwrap();
    assert!(read_frame(&mut server).await.is_err());
    let frame = encode(7, INPUT_SEQ, &encode_input_seq(3, b"abc"));
    for cut in 0..=frame.len() {
        let (mut client, mut server) = tokio::io::duplex(1 << 16);
        tokio::io::AsyncWriteExt::write_all(&mut client, &frame[..cut]).await.unwrap();
        drop(client);
        match read_frame(&mut server).await {
            Ok(Some(whole)) => {
                assert_eq!(cut, frame.len());
                assert_eq!(whole, (7, INPUT_SEQ, encode_input_seq(3, b"abc")));
            }
            Ok(None) => assert!(cut < HEADER, "a clean end is only between frames"),
            Err(e) => assert!(cut >= HEADER && cut < frame.len(), "{e} at cut {cut}"),
        }
    }
}

#[test]
fn focused_streams_always_drain_before_background_streams() {
    let mut out = Outbox::default();
    out.open(1); // unfocused background
    out.open(2); // focused
    out.open(3); // unfocused background
    out.open(4); // focused
    out.set_focused(2, true);
    out.set_focused(4, true);
    assert!(!out.is_focused(1));
    assert!(out.is_focused(2));

    // Queue multi-chunk output on background streams first, then focused streams.
    assert!(out.data(1, &vec![b'1'; CHUNK * 2]));
    assert!(out.data(3, &vec![b'3'; CHUNK * 2]));
    assert!(out.data(2, &vec![b'2'; CHUNK * 2]));
    assert!(out.data(4, &vec![b'4'; CHUNK * 2]));

    let t0 = Instant::now();
    let mut channels = Vec::new();
    while let Some(f) = out.next_frame_at(t0) {
        channels.push(u32::from_le_bytes(f[..4].try_into().unwrap()));
    }
    assert_eq!(channels.len(), 8);
    assert!(
        channels[..4].iter().all(|ch| *ch == 2 || *ch == 4),
        "focused streams must drain completely before background: {channels:?}"
    );
    assert!(
        channels[4..].iter().all(|ch| *ch == 1 || *ch == 3),
        "background streams drain after focused streams: {channels:?}"
    );

    // Dynamic focus flip immediately reprioritizes the newly focused channel.
    out.set_focused(2, false);
    out.set_focused(1, true);
    assert!(out.data(2, &vec![b'2'; CHUNK * 2]));
    assert!(out.data(1, &vec![b'1'; CHUNK * 2]));
    let mut flipped = Vec::new();
    while let Some(f) = out.next_frame_at(t0) {
        flipped.push(u32::from_le_bytes(f[..4].try_into().unwrap()));
    }
    assert_eq!(flipped, vec![1, 1, 2, 2]);
}

#[test]
fn degraded_link_paces_background_streams_while_focused_stays_unthrottled() {
    let mut out = Outbox::default();
    out.open(1); // focused
    out.open(2); // unfocused background
    out.open(3); // unfocused background
    out.set_focused(1, true);
    let degraded = LinkHealth { rtt_ms: 180, loss_bps: 300, degraded: true };
    out.set_link_health(degraded);
    assert_eq!(out.link_health(), degraded);

    assert!(out.data(1, &vec![b'f'; CHUNK * 3]));
    assert!(out.data(2, &vec![b'b'; CHUNK * 3]));
    assert!(out.data(3, &vec![b'c'; CHUNK * 3]));

    let t0 = Instant::now();
    // Focused stream drains all 3 chunks immediately without pacing.
    for _ in 0..3 {
        let f = out.next_frame_at(t0).expect("focused stream unthrottled");
        assert_eq!(u32::from_le_bytes(f[..4].try_into().unwrap()), 1);
    }

    // Each unfocused stream gets at most 1 chunk in this 250ms window.
    let b1 = out.next_frame_at(t0).expect("first chunk for background stream 2");
    assert_eq!(u32::from_le_bytes(b1[..4].try_into().unwrap()), 2);
    let b2 = out.next_frame_at(t0 + Duration::from_millis(10)).expect("first chunk for background stream 3");
    assert_eq!(u32::from_le_bytes(b2[..4].try_into().unwrap()), 3);

    // Before 250ms elapses, both background streams are throttled.
    assert!(out.next_frame_at(t0 + Duration::from_millis(200)).is_none());
    assert!(out.next_frame_at(t0 + BACKGROUND_DEGRADED_INTERVAL - Duration::from_millis(1)).is_none());

    // Stream 2 becomes eligible again at t0 + 250ms, while stream 3 waits until t0 + 260ms.
    let b1_next = out.next_frame_at(t0 + BACKGROUND_DEGRADED_INTERVAL).expect("stream 2 paced chunk");
    assert_eq!(u32::from_le_bytes(b1_next[..4].try_into().unwrap()), 2);
    assert!(out.next_frame_at(t0 + BACKGROUND_DEGRADED_INTERVAL).is_none());

    let b2_next =
        out.next_frame_at(t0 + BACKGROUND_DEGRADED_INTERVAL + Duration::from_millis(10)).expect("stream 3 paced");
    assert_eq!(u32::from_le_bytes(b2_next[..4].try_into().unwrap()), 3);

    // If paced background chatter fills past MAX_PENDING, the backlog naturally coalesces.
    assert!(!out.data(2, &vec![b'z'; MAX_PENDING]));
    assert_eq!(out.queued(2), 0);
}

#[test]
fn healthy_link_delivers_background_streams_unthrottled() {
    let mut out = Outbox::default();
    out.open(1);
    out.open(2);
    out.set_link_health(LinkHealth { rtt_ms: 25, loss_bps: 0, degraded: false });

    assert!(out.data(1, &vec![b'a'; CHUNK * 4]));
    assert!(out.data(2, &vec![b'b'; CHUNK * 4]));

    let t0 = Instant::now();
    let mut count = 0usize;
    while out.next_frame_at(t0).is_some() {
        count += 1;
    }
    assert_eq!(count, 8, "all background chunks must drain without pacing when degraded == false");

    // Recovering from degraded -> healthy immediately releases throttled chunks.
    out.set_link_health(LinkHealth { rtt_ms: 200, loss_bps: 0, degraded: true });
    assert!(out.data(1, &vec![b'x'; CHUNK * 3]));
    let t1 = t0 + BACKGROUND_DEGRADED_INTERVAL;
    assert!(out.next_frame_at(t1).is_some());
    assert!(out.next_frame_at(t1 + Duration::from_millis(5)).is_none(), "throttled while degraded");

    out.set_link_health(LinkHealth { rtt_ms: 30, loss_bps: 0, degraded: false });
    assert!(out.next_frame_at(t1 + Duration::from_millis(5)).is_some());
    assert!(out.next_frame_at(t1 + Duration::from_millis(5)).is_some());
    assert!(out.next_frame_at(t1 + Duration::from_millis(5)).is_none());
}

#[test]
fn pty_state_drains_in_order_after_attach_reply_and_preceding_data() {
    let mut out = Outbox::default();
    out.open_paused(1);
    out.data(1, b"paint");
    out.pty_state(1, 3, 0);
    // Must not emit PTY_STATE while channel is paused ahead of attach reply.
    assert!(out.next_frame().is_none());

    out.control(encode(0, DATA, b"attach reply"));
    out.resume(1);
    assert_eq!(&out.next_frame().unwrap()[HEADER..], b"attach reply");
    let data = out.next_frame().unwrap();
    assert_eq!((data[4], &data[HEADER..]), (DATA, b"paint".as_slice()));
    let state = out.next_frame().unwrap();
    assert_eq!(state[4], PTY_STATE);
    assert_eq!(decode_pty_state(&state[HEADER..]), Some((3, 0)));

    // Subsequent live output followed by PTY_STATE preserves DATA -> PTY_STATE ordering.
    out.data(1, b"echo");
    out.pty_state(1, 3, 5);
    out.data(1, b"more");
    assert_eq!(&out.next_frame().unwrap()[HEADER..], b"echo");
    let st = out.next_frame().unwrap();
    assert_eq!(decode_pty_state(&st[HEADER..]), Some((3, 5)));
    assert_eq!(&out.next_frame().unwrap()[HEADER..], b"more");
    assert!(out.next_frame().is_none());
}

#[test]
fn next_pace_deadline_reports_earliest_throttled_background_stream() {
    let mut out = Outbox::default();
    out.open(2);
    out.open(3);
    out.set_link_health(LinkHealth { rtt_ms: 200, loss_bps: 300, degraded: true });
    assert!(out.next_pace_deadline().is_none());

    out.data(2, &vec![b'b'; CHUNK * 2]);
    out.data(3, &vec![b'c'; CHUNK * 2]);
    let t0 = Instant::now();
    assert!(out.next_frame_at(t0).is_some());
    assert!(out.next_frame_at(t0 + Duration::from_millis(10)).is_some());
    assert!(out.next_frame_at(t0 + Duration::from_millis(20)).is_none());
    assert_eq!(out.next_pace_deadline(), Some(t0 + BACKGROUND_DEGRADED_INTERVAL));

    out.set_link_health(LinkHealth { rtt_ms: 20, loss_bps: 0, degraded: false });
    assert!(out.next_pace_deadline().is_none());
}

#[test]
fn rtt_probe_tracks_inflight_nonce_and_flags_degraded_at_150ms() {
    let mut probe = RttProbe::default();
    let t0 = Instant::now();
    let (n1, overdue) = probe.next_ping(t0);
    assert!(overdue.is_none());
    assert!(probe.on_pong(n1 + 1, t0 + Duration::from_millis(200)).is_none(), "mismatched nonce ignored");
    let h1 = probe.on_pong(n1, t0 + Duration::from_millis(180)).expect("matching pong yields health");
    assert_eq!(h1.rtt_ms, 180);
    assert_eq!(h1.loss_bps, 0);
    assert!(h1.degraded, "RTT >= 150ms must mark link degraded");
    assert!(probe.on_pong(n1, t0 + Duration::from_millis(190)).is_none(), "duplicate pong ignored");

    let (n2, overdue) = probe.next_ping(t0 + Duration::from_secs(2));
    assert!(overdue.is_none());
    let h2 = probe.on_pong(n2, t0 + Duration::from_secs(2) + Duration::from_millis(40)).unwrap();
    assert_eq!(h2.rtt_ms, 40);
    assert!(!h2.degraded, "RTT < 150ms clears degraded state");

    // When RTT exceeds ping_every(), the next ping immediately flags degraded = true
    // and a late PONG for the earlier nonce still matches.
    let (n3, overdue) = probe.next_ping(t0 + Duration::from_secs(4));
    assert!(overdue.is_none());
    let (n4, overdue) = probe.next_ping(t0 + Duration::from_secs(6));
    let overdue = overdue.expect("unanswered ping >= 150ms must immediately flag degraded");
    assert!(overdue.degraded);
    assert_eq!(overdue.rtt_ms, 2000);
    assert_ne!(n3, n4);
    let late = probe.on_pong(n3, t0 + Duration::from_secs(7)).expect("late pong still matches");
    assert!(late.degraded);
    assert_eq!(late.rtt_ms, 3000);
}

#[test]
fn rtt_probe_does_not_throttle_legacy_peers_that_never_pong() {
    let mut probe = RttProbe::default();
    let t0 = Instant::now();
    // Legacy peers ignore PING and never reply with PONG: overdue must stay None across ticks.
    for tick in 0..5 {
        let (_, overdue) = probe.next_ping(t0 + Duration::from_secs(tick * 2));
        assert!(overdue.is_none(), "un-ponged legacy peer must never be flagged degraded (tick {tick})");
    }
    // Once a peer proves it speaks PONG, subsequent overdue pings DO flag degraded = true.
    let (nonce, overdue) = probe.next_ping(t0 + Duration::from_secs(10));
    assert!(overdue.is_none());
    let healthy = probe.on_pong(nonce, t0 + Duration::from_secs(10) + Duration::from_millis(20)).unwrap();
    assert!(!healthy.degraded);

    let (_, overdue) = probe.next_ping(t0 + Duration::from_secs(12));
    assert!(overdue.is_none());
    let (_, overdue) = probe.next_ping(t0 + Duration::from_secs(14));
    let overdue = overdue.expect("overdue ping after seen_pong must flag degraded");
    assert!(overdue.degraded);
    assert_eq!(overdue.rtt_ms, 2000);
}

#[test]
fn ready_follows_the_paint_and_history_takes_turns_with_live_output() {
    let mut out = Outbox::default();
    out.open_paused(1);
    out.data(1, b"paint");
    out.pty_state(1, 3, 0);
    out.mark(1, encode(1, READY, &encode_ready(80, 24, 9)));
    assert!(!out.history_room(1, false), "nothing before the reply");
    out.control(encode(0, DATA, b"reply"));
    out.resume(1);
    assert!(!out.history_room(1, false), "no history before READY");
    let kinds = |out: &mut Outbox| std::iter::from_fn(|| out.next_frame()).map(|f| f[4]).collect::<Vec<_>>();
    assert_eq!(kinds(&mut out), [DATA, DATA, PTY_STATE, READY]);
    assert!(out.history_room(1, false));
    let chunk = |n: u8| encode(1, HISTORY, &encode_history(1, 80, &[n; 10]));
    out.history(1, chunk(1));
    assert!(!out.history_room(1, false), "one chunk at a time");
    out.data(1, &vec![b'x'; CHUNK * 2]);
    let first = out.next_frame().unwrap();
    assert_eq!(first[4], DATA, "live output first");
    assert_eq!(out.next_frame().unwrap()[4], HISTORY, "then history takes its turn");
    assert_eq!(out.next_frame().unwrap()[4], DATA);
    assert!(out.next_frame().is_none());
    // History uses credit: without any, it waits like DATA.
    while out.credit_left(1) > 0 {
        out.data(1, &vec![b'y'; CHUNK]);
        while out.next_frame().is_some() {}
    }
    assert!(!out.history_room(1, false));
    out.history(1, chunk(2));
    assert!(out.next_frame().is_none());
    out.credit(1, 5);
    assert_eq!(out.next_frame().unwrap()[4], DATA, "the live backlog's turn");
    assert!(out.next_frame().is_none());
    out.credit(1, 5);
    assert_eq!(out.next_frame().unwrap()[4], HISTORY);
    assert_eq!(out.credit_left(1), 0, "charged its payload");
    out.credit(1, 16);
    assert_eq!(out.credit_left(1), 5, "repaid the 11-byte excess before restoring credit");
}

#[test]
fn ready_waits_for_the_paint_that_replaces_the_one_it_followed() {
    let frames = |out: &mut Outbox| std::iter::from_fn(|| out.next_frame()).collect::<Vec<_>>();
    // A resize before the first paint drains: the new grid, its repaint, then READY with the new grid.
    let mut out = Outbox::default();
    out.open_paused(2);
    out.data(2, b"paint");
    out.mark(2, encode(2, READY, &encode_ready(80, 24, 7)));
    out.resize(2, &[90, 0, 30, 0]);
    out.resume(2);
    assert!(frames(&mut out).is_empty(), "nothing to show until the repaint");
    out.data(2, b"repaint");
    out.data(2, b"live");
    let sent = frames(&mut out);
    let kinds: Vec<u8> = sent.iter().map(|f| f[4]).collect();
    assert_eq!(kinds, [RESIZE, DATA, READY, DATA]);
    assert_eq!(&sent[1][HEADER..], b"repaint");
    assert_eq!(decode_ready(&sent[2][HEADER..]), Some((90, 30, 7)), "READY tells the new grid");
    assert_eq!(&sent[3][HEADER..], b"live");
    // Too far behind before READY went: it follows the replacement paint, grid unchanged.
    let mut out = Outbox::default();
    out.open(3);
    out.data(3, b"paint");
    out.mark(3, encode(3, READY, &encode_ready(80, 24, 0)));
    assert!(!out.data(3, &vec![b'x'; MAX_PENDING]));
    out.data(3, b"\x18repaint");
    let sent = frames(&mut out);
    assert_eq!(sent.iter().map(|f| f[4]).collect::<Vec<_>>(), [DATA, READY]);
    assert_eq!(&sent[0][HEADER..], b"\x18repaint");
    assert_eq!(decode_ready(&sent[1][HEADER..]), Some((80, 24, 0)));
}

#[test]
fn a_viewer_that_got_everything_holds_no_buffer_until_more_comes() {
    let mut out = Outbox::default();
    out.open(1);
    out.control(encode(0, DATA, b"attach reply"));
    out.data(1, &vec![b'p'; 200 << 10]); // a first paint with history
    assert!(out.held() >= 200 << 10);
    let mut sent = 0;
    while let Some(frame) = out.next_frame() {
        sent += frame.len();
        out.credit(1, WINDOW);
    }
    assert!(sent > 200 << 10);
    assert_eq!(out.held(), 0, "idle after its first paint");
    out.data(1, b"more");
    assert!(out.held() > 0);
    assert_eq!(&out.next_frame().unwrap()[HEADER..], b"more");
    assert_eq!(out.held(), 0);
}

#[test]
fn history_credit_is_conserved_through_a_relay_and_end_is_free() {
    let mut out = Outbox::default();
    out.open(1);
    out.set_relayed(1, true);
    let payload = encode_history(1, 80, &vec![b'x'; WINDOW]);
    out.mark(1, encode(1, HISTORY, &payload));
    assert_eq!(out.next_frame().unwrap()[4], HISTORY);
    assert_eq!(out.credit_left(1), 0);
    out.mark(1, encode(1, HISTORY_END, &1u32.to_le_bytes()));
    assert_eq!(out.next_frame().unwrap()[4], HISTORY_END);
    out.credit(1, payload.len());
    assert_eq!(out.credit_left(1), WINDOW);

    out.open(2);
    out.history(2, encode(2, HISTORY, &payload));
    assert_eq!(out.next_frame().unwrap()[4], HISTORY);
    assert!(out.history_room(2, true));
    out.resize(2, &[90, 0, 30, 0]);
    out.history(2, encode(2, HISTORY_END, &1u32.to_le_bytes()));
    assert_eq!(out.next_frame().unwrap()[4], HISTORY_END);
    assert!(out.next_frame().is_none(), "an observer's resize still waits for paint credit");
    out.credit(2, payload.len());
    assert_eq!(out.credit_left(2), WINDOW);
    out.data(2, b"paint");
    assert_eq!(out.next_frame().unwrap()[4], RESIZE);
    assert_eq!(out.next_frame().unwrap()[4], DATA);
}

#[test]
fn backpressured_channel_does_not_block_other_channels_and_hits_max_pending() {
    let mut out = Outbox::default();
    out.open(1); // stalled channel
    out.open(2); // healthy channel
    out.set_focused(1, true);
    out.set_focused(2, true);
    out.control(encode(0, DATA, b"ctrl"));
    assert!(out.data(1, b"stalled-output"));
    assert!(out.data(2, b"healthy-output"));

    // Channel 1 is backpressured (e.g. its bounded QUIC uni stream queue is full).
    let f0 = out.next_frame_where(|ch| ch != 1).expect("control frame");
    assert_eq!(u32::from_le_bytes(f0[..4].try_into().unwrap()), 0);
    let f2 = out.next_frame_where(|ch| ch != 1).expect("healthy channel drains");
    assert_eq!(u32::from_le_bytes(f2[..4].try_into().unwrap()), 2);
    assert_eq!(&f2[HEADER..], b"healthy-output");
    assert!(out.next_frame_where(|ch| ch != 1).is_none(), "stalled channel stays queued");
    assert_eq!(out.queued(1), b"stalled-output".len());

    // While channel 1 stays backpressured, overflowing MAX_PENDING drops stale output
    // and returns false so the caller schedules a fresh slow-viewer repaint.
    let big = vec![b'x'; MAX_PENDING];
    assert!(!out.data(1, &big), "backpressured channel must trigger repaint at MAX_PENDING");
    assert_eq!(out.queued(1), 0);

    // A CLOSE for the backpressured channel still drains immediately.
    out.finish(1, b"done");
    let close = out.next_frame_where(|ch| ch != 1).expect("CLOSE bypasses backpressure");
    assert_eq!(u32::from_le_bytes(close[..4].try_into().unwrap()), 1);
    assert_eq!(close[4], CLOSE);
}
