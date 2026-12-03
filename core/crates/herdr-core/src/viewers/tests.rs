use super::*;
use crate::wire;
use std::cell::Cell;

thread_local! {
    pub(super) static PAINTS: Cell<usize> = const { Cell::new(0) };
}

#[test]
fn resize_drags_serialize_nothing_without_observers_and_only_latest_when_stalled() {
    let root = crate::test_tmp().join(format!("hc-resize-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let id = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() },
                0,
            )
            .unwrap();
        st.screens.insert(id, ghostty_vt::Terminal::new(80, 24, 1 << 20));
        id
    };
    let leader = Arc::new(Conn::default());
    let request = |observe, resize_notifications| AttachRequest {
        observe,
        resize_notifications,
        history: 0,
        size: (80, 24),
        display: Display::default(),
        resumed: false,
        focused: false,
        deferred_history: false,
    };
    let channel = core.attach(&leader, id, request(false, false)).unwrap();
    PAINTS.set(0);
    for cols in 81..100 {
        core.viewer_resize(&leader, channel, cols, 24);
    }
    assert_eq!(PAINTS.get(), 0, "desktop-only drags must not serialize paints");
    let observer = Arc::new(Conn::default());
    let observed = core.attach(&observer, id, request(true, true)).unwrap();
    observer.with(|out| {
        out.resume(observed);
        out.data(observed, &vec![b'x'; wire::WINDOW]);
        while out.next_frame().is_some() {}
    });
    PAINTS.set(0);
    for cols in 100..200 {
        core.viewer_resize(&leader, channel, cols, 24);
        core.prepare_repaints(&observer);
    }
    assert_eq!(PAINTS.get(), 0, "no serialization while credit stalled");
    observer.with(|out| {
        assert_eq!(out.queued(observed), 0, "no obsolete paints accumulated");
        assert!(out.next_frame().is_none());
        out.credit(observed, wire::WINDOW);
    });
    core.prepare_repaints(&observer);
    assert_eq!(PAINTS.get(), 1);
    observer.with(|out| {
        let frame = out.next_frame().unwrap();
        assert_eq!(frame[4], wire::RESIZE);
        assert_eq!(&frame[wire::HEADER..], &[199, 0, 24, 0]);
        let frame = out.next_frame().unwrap();
        assert_eq!(frame[4], wire::DATA);
        assert_eq!(frame[wire::HEADER], 0x18, "cancel a partial old-grid sequence");
    });
    core.prepare_repaints(&observer);
    assert_eq!(PAINTS.get(), 1, "unchanged grid is not repainted twice");
    // Exit before the writer next wakes must still deliver the final screen.
    core.viewer_resize(&leader, channel, 200, 24);
    core.record_finish(&mut core.lock(), id, proto::Exit { code: Some(0), signal: None }, "exited");
    observer.with(|out| {
        let size = out.next_frame().expect("final resize");
        assert_eq!(size[4], wire::RESIZE);
        assert_eq!(&size[wire::HEADER..], &[200, 0, 24, 0]);
        assert_eq!(out.next_frame().unwrap()[4], wire::DATA);
        while let Some(frame) = out.next_frame() {
            if frame[4] == wire::CLOSE {
                break;
            }
        }
    });
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_writer_with_no_repaint_waiting_does_not_wait_for_the_state_lock() {
    let root = crate::test_tmp().join(format!("hc-repaint-lock-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let viewer = Arc::new(Conn::default());
    // Stands in for output being parsed.
    let parsing = core.lock();
    let (done, prepared) = std::sync::mpsc::channel();
    let c = core.clone();
    let writer = std::thread::spawn(move || {
        c.prepare_repaints(&viewer);
        done.send(()).unwrap();
    });
    let waited = prepared.recv_timeout(std::time::Duration::from_secs(2));
    drop(parsing);
    writer.join().unwrap();
    assert_eq!(waited, Ok(()));
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn interactive_attach_reconnect_and_lazy_read_never_keep_a_server_screen() {
    let root = crate::test_tmp().join(format!("hc-raw-ring-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let (holder_tx, holder_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let id = {
        let mut st = core.lock();
        st.holders.push(crate::runtime::Link::for_test("test-holder", holder_tx));
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() },
                0,
            )
            .unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("test-holder".into());
        let ring = crate::runtime::RawRing::new(4 * 1024 * 1024, 80, 24, "test".into(), 1 << 20);
        st.screens.insert_raw(id, ring, None);
        id
    };

    // Output before any viewer attaches: headless query answered, bytes stored in RawRing,
    // and NO server-side ghostty_vt::Terminal instantiated.
    core.output(&mut core.lock(), id, b"hello \x1b[32mraw\x1b[0m\r\n\x1b[c\x1b]2;my-title\x07\x1b[?1004h");
    {
        let st = core.lock();
        assert!(st.screens.is_raw(id));
        assert!(st.screens.live(&id).is_none(), "hot-path output must not instantiate ghostty_vt::Terminal");
        assert_eq!(st.reg.terminals[&id].title, "my-title");
    }
    let headless_replies: Vec<Vec<u8>> = std::iter::from_fn(|| holder_rx.try_recv().ok())
        .filter(|f| f.first() == Some(&crate::holder_proto::INPUT))
        .collect();
    assert!(
        headless_replies.iter().any(|f| f.windows(9).any(|w| w == b"\x1b[?62;22c")),
        "headless DA1 query answered without Screen: {headless_replies:?}"
    );

    // Interactive attach replays raw bytes directly to client emulator without a server Screen.
    let v1 = Arc::new(Conn::default());
    let req = AttachRequest {
        observe: false,
        resize_notifications: false,
        history: 0,
        size: (80, 24),
        display: Display::default(),
        resumed: false,
        focused: true,
        deferred_history: false,
    };
    let ch1 = core.attach(&v1, id, req).unwrap();
    assert!(core.lock().screens.live(&id).is_none(), "attach must not instantiate server Screen");

    let mut client1 = ghostty_vt::Terminal::new(80, 24, 1 << 20);
    v1.with(|out| {
        out.resume(ch1);
        while let Some(frame) = out.next_frame() {
            if frame[4] == wire::DATA {
                client1.write(&frame[wire::HEADER..]);
            }
        }
    });
    assert!(client1.plain_text().contains("hello raw"), "{:?}", client1.plain_text());
    assert_eq!(client1.title(), "my-title");
    assert!(client1.dec_mode(1004));
    assert!(client1.take_responses().is_empty(), "stripped DA1 must not be replayed to client");

    // Focus, resize, and live output all stay in raw-ring mode with zero server Screen.
    core.viewer_focus(&v1, ch1, true);
    core.viewer_resize(&v1, ch1, 100, 30);
    core.output(&mut core.lock(), id, b"live-line\r\n");
    assert!(core.lock().screens.live(&id).is_none(), "focus/resize/output must not instantiate server Screen");

    // Detach and reconnect: new viewer gets full raw-ring replay directly, still zero server Screen.
    core.detach(&v1, Some(ch1));
    let v2 = Arc::new(Conn::default());
    let ch2 = core
        .attach(
            &v2,
            id,
            AttachRequest {
                observe: false,
                resize_notifications: false,
                history: 0,
                size: (100, 30),
                display: Display::default(),
                resumed: false,
                focused: true,
                deferred_history: false,
            },
        )
        .unwrap();
    assert!(core.lock().screens.live(&id).is_none(), "reconnect must not instantiate server Screen");
    let mut client2 = ghostty_vt::Terminal::new(100, 30, 1 << 20);
    v2.with(|out| {
        out.resume(ch2);
        while let Some(frame) = out.next_frame() {
            if frame[4] == wire::DATA {
                client2.write(&frame[wire::HEADER..]);
            }
        }
    });
    let text2 = client2.plain_text();
    assert!(text2.contains("hello raw") && text2.contains("live-line"), "{text2:?}");

    // On-demand `screen_text` (`hc read`) lazily materializes, returns accurate text,
    // and drops the temporary Screen immediately (no lingering live Screen).
    let read_text = core.screen_text(&core.lock(), id).expect("lazy materialized text");
    assert!(read_text.contains("hello raw") && read_text.contains("live-line"), "{read_text:?}");
    assert!(core.lock().screens.live(&id).is_none(), "lazy read must not leave a permanent Screen in memory");
    assert!(core.lock().screens.is_raw(id));

    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn full_4mib_raw_ring_first_paint_fits_within_max_pending_and_utf8_boundary() {
    let root = crate::test_tmp().join(format!("hc-full-ring-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let id = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() },
                0,
            )
            .unwrap();
        let mut ring = crate::runtime::RawRing::new(wire::MAX_PENDING, 80, 24, "test".into(), 1 << 20);
        // Fill the entire 4 MiB ring with multi-byte UTF-8 ("€" = 3 bytes) so slicing
        // mid-ring exercises UTF-8 continuation-byte skipping as well as the size bound.
        let chunk = "€".repeat(4096); // 12 KiB
        while ring.len() < wire::MAX_PENDING {
            ring.push(chunk.as_bytes());
        }
        assert_eq!(ring.len(), wire::MAX_PENDING);
        st.screens.insert_raw(id, ring, None);
        id
    };

    let paint = {
        let st = core.lock();
        first_paint_with_reset(&st, id, 0, false)
    };
    assert!(
        paint.len() <= wire::MAX_PENDING,
        "paint of {} bytes exceeds wire::MAX_PENDING ({})",
        paint.len(),
        wire::MAX_PENDING
    );
    // A ring this large is painted from its materialized screen, not replayed:
    // a screenful, not megabytes, and never a slice that starts mid-character.
    assert!(paint.len() < 64 * 1024, "a full ring paints its screen: {} bytes", paint.len());
    assert!(String::from_utf8_lossy(&paint).contains("€€€€"), "the screen's text is in the paint");
    assert!(std::str::from_utf8(&paint[1..]).is_ok(), "the paint is whole UTF-8");

    let mut out = wire::Outbox::default();
    out.open(1);
    assert!(out.data(1, &paint), "Outbox::data must accept a full-ring first paint without dropping it");

    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_raw_terminal_past_its_ring_or_asked_for_the_cursor_keeps_an_exact_screen() {
    let root = crate::test_tmp().join(format!("hc-raw-exact-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let (holder_tx, holder_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let new_raw = |st: &mut crate::runtime::State| {
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() },
                0,
            )
            .unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("test-holder".into());
        st.screens.insert_raw(id, crate::runtime::RawRing::new(4096, 80, 24, "test".into(), 1 << 20), None);
        id
    };
    let (tui, cpr) = {
        let mut st = core.lock();
        st.holders.push(crate::runtime::Link::for_test("test-holder", holder_tx));
        (new_raw(&mut st), new_raw(&mut st))
    };

    // A full-screen app with modes, then more output than the ring holds.
    core.output(&mut core.lock(), tui, b"\x1b[?1049h\x1b[?1h\x1b[?1000h\x1b[2J\x1b[HHEADER \xe4\xb8\xad\xe6\x96\x87");
    assert!(core.lock().screens.is_raw(tui), "small output stays a raw ring");
    for n in 0..400 {
        core.output(&mut core.lock(), tui, format!("\x1b[5;1Hcounter {n:08}").as_bytes());
    }
    {
        let st = core.lock();
        assert!(!st.screens.is_raw(tui), "a ring that would evict becomes a live screen");
        let text = st.screens.get(&tui).unwrap().plain_text();
        assert!(text.contains("HEADER 中文") && text.contains("counter 00000399"), "{text:?}");
        let paint = first_paint(&st, tui, 0);
        let paint = String::from_utf8_lossy(&paint);
        assert!(paint.contains("\x1b[?1049h") && paint.contains("\x1b[?1h") && paint.contains("\x1b[?1000h"), "{paint:?}");
        assert!(paint.contains("HEADER"), "{paint:?}");
    }

    // A cursor position request is answered where the cursor is, not 1;1.
    let _ = std::iter::from_fn(|| holder_rx.try_recv().ok()).count();
    core.output(&mut core.lock(), cpr, b"a\r\nb\r\nc\r\nd\r\n      \x1b[6n");
    let replies: Vec<u8> = std::iter::from_fn(|| holder_rx.try_recv().ok())
        .filter(|f| f.first() == Some(&crate::holder_proto::INPUT))
        .flatten()
        .collect();
    assert!(replies.windows(6).any(|w| w == b"\x1b[5;7R"), "{:?}", String::from_utf8_lossy(&replies));
    assert!(!replies.windows(6).any(|w| w == b"\x1b[1;1R"), "{:?}", String::from_utf8_lossy(&replies));

    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn raw_ring_cursor_query_and_da1_in_same_chunk_reply_in_wire_order() {
    let root = crate::test_tmp().join(format!("hc-raw-cpr-order-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        socket: root.join("core.sock"),
        holder_socket: root.join("holder.sock"),
        state: root.clone(),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let (holder_tx, holder_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let new_raw = |st: &mut crate::runtime::State| {
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], cols: 80, rows: 24, ..Default::default() },
                0,
            )
            .unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("test-holder".into());
        st.screens.insert_raw(id, crate::runtime::RawRing::new(4096, 80, 24, "test".into(), 1 << 20), None);
        id
    };
    let (same_chunk, split_chunk) = {
        let mut st = core.lock();
        st.holders.push(crate::runtime::Link::for_test("test-holder", holder_tx));
        (new_raw(&mut st), new_raw(&mut st))
    };

    // Attach a viewer to verify stripped queries are never forwarded.
    let v = Arc::new(Conn::default());
    let ch = core
        .attach(
            &v,
            same_chunk,
            AttachRequest {
                observe: false,
                resize_notifications: false,
                history: 0,
                size: (80, 24),
                display: Display::default(),
                resumed: false,
                focused: true,
                deferred_history: false,
            },
        )
        .unwrap();
    v.with(|out| {
        out.resume(ch);
        while out.next_frame().is_some() {}
    });

    // Single chunk containing CSI 6n followed by CSI c (DA1): CPR must arrive strictly BEFORE DA1.
    let _ = std::iter::from_fn(|| holder_rx.try_recv().ok()).count();
    core.output(&mut core.lock(), same_chunk, b"a\r\nb\r\n   \x1b[6n\x1b[c");
    let replies: Vec<u8> = std::iter::from_fn(|| holder_rx.try_recv().ok())
        .filter(|f| f.first() == Some(&crate::holder_proto::INPUT))
        .flat_map(|f| f[5..].to_vec())
        .collect();
    let cpr = b"\x1b[3;4R";
    let da1 = b"\x1b[?62;22c";
    let cpr_pos = replies.windows(cpr.len()).position(|w| w == cpr);
    let da1_pos = replies.windows(da1.len()).position(|w| w == da1);
    assert!(
        matches!((cpr_pos, da1_pos), (Some(c), Some(d)) if c < d),
        "expected CPR strictly before DA1, got {:?}",
        String::from_utf8_lossy(&replies)
    );
    let mut viewer_bytes = Vec::new();
    v.with(|out| {
        while let Some(frame) = out.next_frame() {
            if frame[4] == wire::DATA {
                viewer_bytes.extend_from_slice(&frame[wire::HEADER..]);
            }
        }
    });
    assert!(!viewer_bytes.windows(4).any(|w| w == b"\x1b[6n"), "viewer must not see CSI 6n");
    assert!(!viewer_bytes.windows(3).any(|w| w == b"\x1b[c"), "viewer must not see DA1");

    // Cursor query split across two chunks followed by DA1 in the second chunk.
    core.output(&mut core.lock(), split_chunk, b"xy\x1b[6");
    assert!(core.lock().screens.is_raw(split_chunk), "incomplete CSI 6 stays raw");
    core.output(&mut core.lock(), split_chunk, b"n\x1b[c");
    let split_replies: Vec<u8> = std::iter::from_fn(|| holder_rx.try_recv().ok())
        .filter(|f| f.first() == Some(&crate::holder_proto::INPUT))
        .flat_map(|f| f[5..].to_vec())
        .collect();
    let split_cpr = b"\x1b[1;3R";
    let cpr_pos = split_replies.windows(split_cpr.len()).position(|w| w == split_cpr);
    let da1_pos = split_replies.windows(da1.len()).position(|w| w == da1);
    assert!(
        matches!((cpr_pos, da1_pos), (Some(c), Some(d)) if c < d),
        "expected split CPR strictly before DA1, got {:?}",
        String::from_utf8_lossy(&split_replies)
    );

    drop(core);
    let _ = std::fs::remove_dir_all(root);
}
