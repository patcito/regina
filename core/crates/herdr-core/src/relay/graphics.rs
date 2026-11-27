//! Kitty reply framing, remote file-to-direct rewriting, and per-viewer correlation.
#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("herdr-kitty-{tag}-{}", std::process::id()))
    }

    #[test]
    fn non_kitty_apcs_do_not_affect_answer_correlation() {
        let mut answers = Answers::default();
        answers.expect(key(b"\x1b_Gi=31;OK\x1b\\").unwrap(), Query::new(1));
        assert!(answers.feed(b"\x1b_;OK\x1b\\").is_empty());
        assert!(answers.feed(b"\x1b_;ERROR:bad\x1b\\").is_empty());
        assert_eq!(answers.feed(b"\x1b_Gi=31;OK\x1b\\"), [(12, 1)]);
    }

    #[test]
    fn number_answers_can_include_an_allocated_id_and_silent_viewers_use_bounded_memory() {
        assert!(expects_answer(b"\x1b_Ga=T,i=31,U=1;AAAA\x1b\\"));
        assert!(!expects_answer(b"\x1b_Ga=q,i=31,U=1\x1b\\"));
        assert!(!expects_answer(b"\x1b_Gi=31,q=2\x1b\\"));
        assert!(!expects_answer(b"\x1b_Gi=31,U=1,a=q\x1b\\"));
        let mut answers = Answers::default();
        answers.expect(key(b"\x1b_GI=3,a=q;AAAA\x1b\\").unwrap(), Query::new(1));
        assert_eq!(answers.feed(b"\x1b_Gi=42,I=3;OK\x1b\\"), [(16, 1)]);
        let key = key(b"\x1b_Gi=31;OK\x1b\\").unwrap();
        for query in 1..10_000 {
            answers.expect(key.clone(), Query::new(query));
        }
        assert!(answers.saturated);
        assert!(answers.pending.is_empty());
        assert!(answers.feed(b"\x1b_Gi=31;OK\x1b\\").is_empty(), "uncertain history cannot release a newer wait");
    }

    #[test]
    fn rewrites_file_transmission_into_chunked_direct_frames_and_keeps_file() {
        let path = temp_path("tf-multi");
        let payload: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &payload).unwrap();
        let encoded_path = encode_base64(path.to_str().unwrap().as_bytes());
        let apc =
            format!("\x1b_Ga=T,f=100,s=10,v=20,i=7,p=1,q=1,o=z,c=2,r=3,x=1,y=2,z=-1,U=1,t=f;{encoded_path}\x1b\\");

        let mut screen = super::super::Screen::new(80, 24, 1 << 20);
        let mut relay = super::super::Relay::with_allowed_roots(&[std::env::temp_dir()]);
        let out = relay.feed(&mut screen, apc.as_bytes());
        let out_str = String::from_utf8(out).unwrap();
        assert!(path.exists(), "t=f must never delete the source file");
        let _ = std::fs::remove_file(&path);

        let frames: Vec<&str> = out_str.strip_suffix("\x1b\\").unwrap().split("\x1b\\").collect();
        assert!(frames.len() >= 4, "expected >12KB base64 split into 4096-byte chunks: {}", frames.len());
        let (first_hdr, first_data) = frames[0].strip_prefix("\x1b_G").unwrap().split_once(';').unwrap();
        assert!(first_hdr.contains("t=d"));
        assert!(!first_hdr.contains("t=f"));
        assert!(first_hdr.ends_with(",m=1"));
        for k in ["a=T", "f=100", "s=10", "v=20", "i=7", "p=1", "q=1", "o=z", "c=2", "r=3", "x=1", "y=2", "z=-1", "U=1"]
        {
            assert!(first_hdr.split(',').any(|f| f == k), "missing {k} in {first_hdr}");
        }
        assert_eq!(first_data.len(), KITTY_CHUNK_B64_BYTES);

        let mut b64_all = first_data.to_string();
        for (idx, frame) in frames[1..].iter().enumerate() {
            let (hdr, data) = frame.strip_prefix("\x1b_G").unwrap().split_once(';').unwrap();
            let is_last = idx + 2 == frames.len();
            let expected_m = if is_last { "m=0" } else { "m=1" };
            assert!(hdr.split(',').any(|f| f == expected_m), "bad chunk header {hdr}");
            if !is_last {
                assert_eq!(data.len(), KITTY_CHUNK_B64_BYTES);
            }
            b64_all.push_str(data);
        }
        assert_eq!(decode_base64(b64_all.as_bytes()).unwrap(), payload);
    }

    #[test]
    fn rewrites_temp_transmission_and_unlinks_only_spec_temp_files() {
        let dir = std::env::temp_dir();
        let spec_tmp = dir.join(format!("tty-graphics-protocol-herdr-test-{}", std::process::id()));
        let other_tmp = dir.join(format!("other-herdr-test-{}", std::process::id()));
        std::fs::write(&spec_tmp, b"PNGDATA").unwrap();
        std::fs::write(&other_tmp, b"KEEPDATA").unwrap();

        let mut screen = super::super::Screen::new(80, 24, 1 << 20);
        let mut relay = super::super::Relay::with_allowed_roots(&[std::env::temp_dir()]);

        let spec_apc =
            format!("\x1b_Ga=T,t=t,f=100,i=1;{}\x1b\\", encode_base64(spec_tmp.to_str().unwrap().as_bytes()));
        let out1 = String::from_utf8(relay.feed(&mut screen, spec_apc.as_bytes())).unwrap();
        assert_eq!(out1, format!("\x1b_Ga=T,t=d,f=100,i=1,m=0;{}\x1b\\", encode_base64(b"PNGDATA")));
        assert!(!spec_tmp.exists(), "spec temp file must be unlinked after t=t rewrite");

        let other_apc =
            format!("\x1b_Ga=T,t=t,f=100,i=2;{}\x07", encode_base64(other_tmp.to_str().unwrap().as_bytes()));
        let out2 = String::from_utf8(relay.feed(&mut screen, other_apc.as_bytes())).unwrap();
        assert_eq!(out2, other_apc, "non-tty-graphics-protocol temp file must NOT be read or rewritten");
        assert!(other_tmp.exists(), "non-tty-graphics-protocol temp file must NOT be unlinked");
        let _ = std::fs::remove_file(&other_tmp);

        // Pasted t=t inside bracketed paste must neither rewrite nor unlink.
        let pasted_file = dir.join(format!("tty-graphics-protocol-pasted-{}", std::process::id()));
        std::fs::write(&pasted_file, b"SECRET").unwrap();
        let pasted = format!(
            "\x1b[200~\x1b_Ga=T,t=t;{}\x1b\\\x1b[201~",
            encode_base64(pasted_file.to_str().unwrap().as_bytes())
        );
        let out3 = relay.feed(&mut screen, pasted.as_bytes());
        assert_eq!(out3, pasted.as_bytes());
        assert!(pasted_file.exists());
        let _ = std::fs::remove_file(&pasted_file);
    }

    #[test]
    fn direct_transmission_passes_through_and_fragmented_apc_rewrites() {
        let mut screen = super::super::Screen::new(80, 24, 1 << 20);
        let mut relay = super::super::Relay::with_allowed_roots(&[std::env::temp_dir()]);

        let direct = b"before\x1b_Ga=T,t=d,f=24,s=1,v=1,i=3;AAAA\x1b\\after";
        assert_eq!(relay.feed(&mut screen, direct), direct);

        let path = temp_path("fragmented");
        std::fs::write(&path, b"FRAG").unwrap();
        let apc = format!("hi \x1b_Ga=T,t=f,i=9;{}\x1b\\ bye", encode_base64(path.to_str().unwrap().as_bytes()));

        let mut collected = Vec::new();
        for chunk in apc.as_bytes().chunks(3) {
            collected.extend(relay.feed(&mut screen, chunk));
        }
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            String::from_utf8(collected).unwrap(),
            format!("hi \x1b_Ga=T,t=d,i=9,m=0;{}\x1b\\ bye", encode_base64(b"FRAG"))
        );
    }

    #[test]
    fn missing_directory_invalid_base64_and_oversize_files_pass_through_safely() {
        let mut screen = super::super::Screen::new(80, 24, 1 << 20);
        let mut relay = super::super::Relay::with_allowed_roots(&[std::env::temp_dir()]);

        let missing = format!("\x1b_Ga=T,t=f,i=1;{}\x1b\\", encode_base64(b"/nonexistent/kitty-image-xyz.png"));
        assert_eq!(relay.feed(&mut screen, missing.as_bytes()), missing.as_bytes());

        let dir_path = std::env::temp_dir();
        let dir_apc = format!("\x1b_Ga=T,t=f,i=2;{}\x1b\\", encode_base64(dir_path.to_str().unwrap().as_bytes()));
        assert_eq!(relay.feed(&mut screen, dir_apc.as_bytes()), dir_apc.as_bytes());

        let bad_b64 = b"\x1b_Ga=T,t=f,i=3;not!valid*b64\x1b\\";
        assert_eq!(relay.feed(&mut screen, bad_b64), bad_b64);

        let big = std::env::temp_dir().join(format!("tty-graphics-protocol-big-{}", std::process::id()));
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(MAX_KITTY_FILE_BYTES as u64 + 1).unwrap();
        drop(f);
        let big_apc = format!("\x1b_Ga=T,t=t,i=4;{}\x1b\\", encode_base64(big.to_str().unwrap().as_bytes()));
        assert_eq!(relay.feed(&mut screen, big_apc.as_bytes()), big_apc.as_bytes());
        assert!(big.exists(), "oversize t=t file must not be deleted on fallback");
        let _ = std::fs::remove_file(&big);
    }

    #[test]
    fn default_empty_roots_and_unauthorized_paths_are_not_read_or_unlinked() {
        let base = temp_path("sec");
        let allowed = base.join("allowed");
        let evil_prefix = base.join("allowed-evil");
        let outside = base.join("outside");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&evil_prefix).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let in_allowed_tf = allowed.join("img.png");
        let outside_tf = outside.join("secret.png");
        let prefix_tf = evil_prefix.join("prefix.png");
        let outside_tt = outside.join(format!("tty-graphics-protocol-outside-{}", std::process::id()));
        let tmp_tt = std::env::temp_dir().join(format!("tty-graphics-protocol-sec-{}", std::process::id()));
        std::fs::write(&in_allowed_tf, b"ALLOWED").unwrap();
        std::fs::write(&outside_tf, b"SECRET").unwrap();
        std::fs::write(&prefix_tf, b"PREFIX").unwrap();
        std::fs::write(&outside_tt, b"OUT_TT").unwrap();
        std::fs::write(&tmp_tt, b"TMP_TT").unwrap();

        let apc_tf = |p: &Path| format!("\x1b_Ga=T,t=f,i=1;{}\x1b\\", encode_base64(p.to_str().unwrap().as_bytes()));
        let apc_tt = |p: &Path| format!("\x1b_Ga=T,t=t,i=2;{}\x1b\\", encode_base64(p.to_str().unwrap().as_bytes()));

        // Default Relay (empty allowed_roots) must pass through untouched and never read or unlink.
        let mut screen = super::super::Screen::new(80, 24, 1 << 20);
        let mut default_relay = super::super::Relay::default();
        assert_eq!(default_relay.feed(&mut screen, apc_tf(&in_allowed_tf).as_bytes()), apc_tf(&in_allowed_tf).as_bytes());
        assert_eq!(default_relay.feed(&mut screen, apc_tt(&tmp_tt).as_bytes()), apc_tt(&tmp_tt).as_bytes());
        assert!(tmp_tt.exists(), "default empty allowed_roots must not unlink t=t files");

        // Relay authorized only for `allowed` must reject outside, sibling-prefix, and temp_dir outside `allowed`.
        let mut scoped_relay = super::super::Relay::with_allowed_roots(std::slice::from_ref(&allowed));
        assert_eq!(scoped_relay.feed(&mut screen, apc_tf(&outside_tf).as_bytes()), apc_tf(&outside_tf).as_bytes());
        assert_eq!(scoped_relay.feed(&mut screen, apc_tf(&prefix_tf).as_bytes()), apc_tf(&prefix_tf).as_bytes());
        assert_eq!(scoped_relay.feed(&mut screen, apc_tt(&outside_tt).as_bytes()), apc_tt(&outside_tt).as_bytes());
        assert!(outside_tt.exists(), "unauthorized t=t outside root must not be unlinked");
        assert_eq!(scoped_relay.feed(&mut screen, apc_tt(&tmp_tt).as_bytes()), apc_tt(&tmp_tt).as_bytes());
        assert!(tmp_tt.exists(), "t=t outside configured allowed_roots must not be read or unlinked");

        #[cfg(unix)]
        {
            let link_in_allowed = allowed.join("escape.png");
            std::os::unix::fs::symlink(&outside_tf, &link_in_allowed).unwrap();
            assert_eq!(
                scoped_relay.feed(&mut screen, apc_tf(&link_in_allowed).as_bytes()),
                apc_tf(&link_in_allowed).as_bytes()
            );

            let tmp_link = std::env::temp_dir().join(format!("tty-graphics-protocol-link-{}", std::process::id()));
            std::os::unix::fs::symlink(&tmp_tt, &tmp_link).unwrap();
            let mut tmp_relay = super::super::Relay::with_allowed_roots(&[std::env::temp_dir()]);
            assert_eq!(tmp_relay.feed(&mut screen, apc_tt(&tmp_link).as_bytes()), apc_tt(&tmp_link).as_bytes());
            assert!(tmp_link.symlink_metadata().is_ok(), "symlink t=t target must not be unlinked");
            assert!(tmp_tt.exists());
            let _ = std::fs::remove_file(&tmp_link);
        }

        // Authorized file inside `allowed` still rewrites cleanly.
        let ok_out = String::from_utf8(scoped_relay.feed(&mut screen, apc_tf(&in_allowed_tf).as_bytes())).unwrap();
        assert_eq!(ok_out, format!("\x1b_Ga=T,t=d,i=1,m=0;{}\x1b\\", encode_base64(b"ALLOWED")));

        let _ = std::fs::remove_file(&tmp_tt);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn max_kitty_file_bytes_fits_wire_outbox_without_dropping() {
        assert_eq!(MAX_KITTY_FILE_BYTES, 2 * 1024 * 1024);
        let dir = temp_path("size-cap");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("max.bin");
        let payload = vec![0x5au8; MAX_KITTY_FILE_BYTES];
        std::fs::write(&path, &payload).unwrap();

        let mut screen = super::super::Screen::new(80, 24, 1 << 20);
        let mut relay = super::super::Relay::with_allowed_roots(std::slice::from_ref(&dir));
        let apc = format!("\x1b_Ga=T,t=f,i=7;{}\x1b\\", encode_base64(path.to_str().unwrap().as_bytes()));
        let out = relay.feed(&mut screen, apc.as_bytes());
        assert!(out.starts_with(b"\x1b_Ga=T,t=d,i=7,m=1;"));
        assert!(out.len() <= crate::wire::MAX_PENDING);

        let mut outbox = crate::wire::Outbox::default();
        outbox.open(1);
        assert!(outbox.data(1, &out), "valid max-sized rewritten image must fit Outbox::data without repaint drop");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// 2 MiB raw -> ~2.67 MiB base64 (+ chunk framing), safely under `wire::MAX_PENDING` (4 MiB).
pub(super) const MAX_KITTY_FILE_BYTES: usize = 2 * 1024 * 1024;
const KITTY_CHUNK_B64_BYTES: usize = 4096;
const MAX_HEADER_BYTES: usize = 4096;
const MAX_PATH_APC_BYTES: usize = 64 * 1024;
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = match chunk.len() {
            3 => (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]),
            2 => (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8),
            1 => u32::from(chunk[0]) << 16,
            _ => unreachable!(),
        };
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() >= 2 { B64[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() == 3 { B64[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn b64_val(b: u8) -> Option<u32> {
    match b {
        b'A'..=b'Z' => Some(u32::from(b - b'A')),
        b'a'..=b'z' => Some(u32::from(b - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(b - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64(input: &[u8]) -> Option<Vec<u8>> {
    if input.is_empty() {
        return Some(Vec::new());
    }
    let pad = input.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 || (pad > 0 && !input.len().is_multiple_of(4)) {
        return None;
    }
    let data = &input[..input.len() - pad];
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((data.len() * 3) / 4);
    let mut acc = 0u32;
    let mut bits = 0u8;
    for &b in data {
        acc = (acc << 6) | b64_val(b)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    (acc == 0).then_some(out)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum RewriteState {
    #[default]
    Idle,
    AwaitingG,
    Header,
    Payload,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransmissionMode {
    File,
    Temp,
}

pub(super) enum RewriteOutcome {
    ReleaseOpen { prefix: Vec<u8>, replay_byte: bool },
    CompletePassthrough { seq: Vec<u8>, st_terminated: bool },
    Rewritten { bytes: Vec<u8>, first_frame: Vec<u8> },
    AbortEsc { prefix: Vec<u8> },
}

#[derive(Default)]
pub(super) struct Rewriter {
    state: RewriteState,
    buf: Vec<u8>,
    prev: u8,
}

impl Rewriter {
    pub(super) fn is_idle(&self) -> bool {
        self.state == RewriteState::Idle
    }

    pub(super) fn begin(&mut self) {
        self.buf.clear();
        self.buf.extend_from_slice(b"\x1b_");
        self.state = RewriteState::AwaitingG;
        self.prev = b'_';
    }

    pub(super) fn take_buffered(&mut self) -> Vec<u8> {
        self.state = RewriteState::Idle;
        self.prev = 0;
        std::mem::take(&mut self.buf)
    }

    pub(super) fn push(&mut self, byte: u8, allowed_roots: &[PathBuf]) -> Option<RewriteOutcome> {
        match self.state {
            RewriteState::Idle => None,
            RewriteState::AwaitingG => {
                if byte == b'G' {
                    self.buf.push(b'G');
                    self.state = RewriteState::Header;
                    self.prev = b'G';
                    None
                } else {
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    Some(RewriteOutcome::ReleaseOpen { prefix: std::mem::take(&mut self.buf), replay_byte: true })
                }
            }
            RewriteState::Header => {
                if self.prev == 0x1b && byte == b'\\' {
                    self.buf.push(byte);
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(RewriteOutcome::CompletePassthrough {
                        seq: std::mem::take(&mut self.buf),
                        st_terminated: true,
                    });
                }
                if matches!(byte, 0x07 | 0x18 | 0x1a) {
                    self.buf.push(byte);
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(RewriteOutcome::CompletePassthrough {
                        seq: std::mem::take(&mut self.buf),
                        st_terminated: false,
                    });
                }
                if self.prev == 0x1b && byte != b'\\' {
                    let prefix = self.buf[..self.buf.len() - 1].to_vec();
                    self.buf.clear();
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(RewriteOutcome::AbortEsc { prefix });
                }
                self.buf.push(byte);
                self.prev = byte;
                if byte == b';' {
                    let header = &self.buf[3..self.buf.len() - 1];
                    if !allowed_roots.is_empty() && header.split(|&b| b == b',').any(|f| f == b"t=f" || f == b"t=t") {
                        self.state = RewriteState::Payload;
                        return None;
                    }
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(RewriteOutcome::ReleaseOpen {
                        prefix: std::mem::take(&mut self.buf),
                        replay_byte: false,
                    });
                }
                if self.buf.len() >= MAX_HEADER_BYTES && byte != 0x1b {
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(RewriteOutcome::ReleaseOpen {
                        prefix: std::mem::take(&mut self.buf),
                        replay_byte: false,
                    });
                }
                None
            }
            RewriteState::Payload => {
                if self.prev == 0x1b && byte == b'\\' {
                    self.buf.push(byte);
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(rewrite_or_fallback(std::mem::take(&mut self.buf), 2, allowed_roots));
                }
                if byte == 0x07 {
                    self.buf.push(byte);
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(rewrite_or_fallback(std::mem::take(&mut self.buf), 1, allowed_roots));
                }
                if matches!(byte, 0x18 | 0x1a) {
                    self.buf.push(byte);
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(RewriteOutcome::CompletePassthrough {
                        seq: std::mem::take(&mut self.buf),
                        st_terminated: false,
                    });
                }
                if self.prev == 0x1b && byte != b'\\' {
                    let prefix = self.buf[..self.buf.len() - 1].to_vec();
                    self.buf.clear();
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(RewriteOutcome::AbortEsc { prefix });
                }
                self.buf.push(byte);
                self.prev = byte;
                if self.buf.len() >= MAX_PATH_APC_BYTES && byte != 0x1b {
                    self.state = RewriteState::Idle;
                    self.prev = 0;
                    return Some(RewriteOutcome::ReleaseOpen {
                        prefix: std::mem::take(&mut self.buf),
                        replay_byte: false,
                    });
                }
                None
            }
        }
    }
}

fn has_kitty_temp_name(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains("tty-graphics-protocol"))
}

fn is_authorized_path(canonical_file: &Path, allowed_roots: &[PathBuf]) -> bool {
    allowed_roots
        .iter()
        .filter(|r| !r.as_os_str().is_empty())
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .filter(|root| root.is_dir())
        .any(|root| canonical_file.starts_with(&root))
}

fn open_verified_regular_file(path: &Path) -> Option<(std::fs::File, std::fs::Metadata)> {
    let lmeta = std::fs::symlink_metadata(path).ok()?;
    if lmeta.file_type().is_symlink() || !lmeta.is_file() || lmeta.len() > MAX_KITTY_FILE_BYTES as u64 {
        return None;
    }
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .ok()?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path).ok()?;
    let fmeta = file.metadata().ok()?;
    if !fmeta.is_file() || fmeta.len() > MAX_KITTY_FILE_BYTES as u64 {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if lmeta.dev() != fmeta.dev() || lmeta.ino() != fmeta.ino() {
            return None;
        }
    }
    Some((file, fmeta))
}

fn same_regular_file(path: &Path, opened_meta: &std::fs::Metadata) -> bool {
    let Ok(lmeta) = std::fs::symlink_metadata(path) else { return false };
    if lmeta.file_type().is_symlink() || !lmeta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        lmeta.dev() == opened_meta.dev() && lmeta.ino() == opened_meta.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = opened_meta;
        true
    }
}

fn try_rewrite(seq: &[u8], term_len: usize, allowed_roots: &[PathBuf]) -> Option<(Vec<u8>, Vec<u8>)> {
    if allowed_roots.is_empty() {
        return None;
    }
    let body = seq.get(3..seq.len().checked_sub(term_len)?)?;
    let sep = body.iter().position(|&b| b == b';')?;
    let (header, payload) = (&body[..sep], &body[sep + 1..]);

    let mut mode = None;
    let mut offset: usize = 0;
    let mut size: Option<usize> = None;
    let mut quiet: Option<&[u8]> = None;
    let mut first_keys: Vec<&[u8]> = Vec::new();
    let mut saw_t = false;

    for field in header.split(|&b| b == b',') {
        if field.is_empty() {
            continue;
        }
        if field == b"t=f" {
            mode = Some(TransmissionMode::File);
            if !saw_t {
                first_keys.push(b"t=d");
                saw_t = true;
            }
        } else if field == b"t=t" {
            mode = Some(TransmissionMode::Temp);
            if !saw_t {
                first_keys.push(b"t=d");
                saw_t = true;
            }
        } else if field.starts_with(b"m=") {
            continue;
        } else if let Some(val) = field.strip_prefix(b"O=") {
            offset = std::str::from_utf8(val).ok()?.parse::<usize>().ok()?;
        } else if let Some(val) = field.strip_prefix(b"S=") {
            size = Some(std::str::from_utf8(val).ok()?.parse::<usize>().ok()?);
        } else {
            if field.starts_with(b"q=") {
                quiet = Some(field);
            }
            first_keys.push(field);
        }
    }
    let mode = mode?;

    let path_bytes = decode_base64(payload)?;
    if path_bytes.is_empty() || path_bytes.contains(&0) {
        return None;
    }
    let path_str = std::str::from_utf8(&path_bytes).ok()?;
    let path = Path::new(path_str);
    let canonical_file = std::fs::canonicalize(path).ok()?;
    if !is_authorized_path(&canonical_file, allowed_roots) {
        return None;
    }
    if mode == TransmissionMode::Temp {
        let canon_tmp = std::fs::canonicalize(std::env::temp_dir()).ok()?;
        if !canonical_file.starts_with(&canon_tmp)
            || !has_kitty_temp_name(path)
            || !has_kitty_temp_name(&canonical_file)
        {
            return None;
        }
        let lmeta = std::fs::symlink_metadata(path).ok()?;
        if lmeta.file_type().is_symlink() || !lmeta.is_file() {
            return None;
        }
    }

    let (file, fmeta) = open_verified_regular_file(&canonical_file)?;
    let mut raw = Vec::with_capacity(fmeta.len() as usize);
    file.take(MAX_KITTY_FILE_BYTES as u64 + 1).read_to_end(&mut raw).ok()?;
    if raw.len() > MAX_KITTY_FILE_BYTES {
        return None;
    }
    if offset > raw.len() {
        return None;
    }
    let slice = &raw[offset..];
    let slice = match size {
        Some(sz) => &slice[..sz.min(slice.len())],
        None => slice,
    };

    if mode == TransmissionMode::Temp && same_regular_file(path, &fmeta) {
        let _ = std::fs::remove_file(path);
    }

    let b64 = encode_base64(slice);
    let b64_bytes = b64.as_bytes();
    let total_chunks = b64_bytes.len().div_ceil(KITTY_CHUNK_B64_BYTES).max(1);
    let mut out = Vec::with_capacity(b64_bytes.len() + total_chunks * 64);
    let mut first_frame = Vec::new();

    if b64_bytes.is_empty() {
        out.extend_from_slice(b"\x1b_G");
        for (i, k) in first_keys.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(k);
        }
        out.extend_from_slice(b",m=0;\x1b\\");
        first_frame.extend_from_slice(&out);
    } else {
        for (idx, chunk) in b64_bytes.chunks(KITTY_CHUNK_B64_BYTES).enumerate() {
            let start = out.len();
            let more = if idx + 1 < total_chunks { b'1' } else { b'0' };
            out.extend_from_slice(b"\x1b_G");
            if idx == 0 {
                for (i, k) in first_keys.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    out.extend_from_slice(k);
                }
                out.extend_from_slice(b",m=");
            } else {
                if let Some(q) = quiet {
                    out.extend_from_slice(q);
                    out.push(b',');
                }
                out.extend_from_slice(b"m=");
            }
            out.push(more);
            out.push(b';');
            out.extend_from_slice(chunk);
            out.extend_from_slice(b"\x1b\\");
            if idx == 0 {
                first_frame.extend_from_slice(&out[start..]);
            }
        }
    }

    Some((out, first_frame))
}

fn rewrite_or_fallback(seq: Vec<u8>, term_len: usize, allowed_roots: &[PathBuf]) -> RewriteOutcome {
    match try_rewrite(&seq, term_len, allowed_roots) {
        Some((bytes, first_frame)) => RewriteOutcome::Rewritten { bytes, first_frame },
        None => RewriteOutcome::CompletePassthrough { seq, st_terminated: term_len == 2 },
    }
}

#[derive(Default)]
pub(super) struct Parser {
    state: u8,
    bytes: Vec<u8>,
    previous: u8,
    paste: bool,
    overflow: bool,
}

impl Parser {
    pub(super) fn in_paste(&self) -> bool {
        self.paste
    }

    pub(super) fn can_skip_plain(&self) -> bool {
        self.state == 0 || (self.state == 2 && self.overflow)
    }

    pub(super) fn note_plain(&mut self, bytes: &[u8]) {
        if let Some(&last) = bytes.last() {
            self.previous = last;
        }
    }

    pub(super) fn reset_apc(&mut self) {
        self.state = 0;
        self.previous = 0;
        self.overflow = false;
        self.bytes.clear();
    }

    fn partial_kitty_len(&self) -> usize {
        let opener = b"\x1b_G";
        match self.state {
            1 => 1,
            2 if !self.overflow && (opener.starts_with(&self.bytes) || self.bytes.starts_with(opener)) => {
                self.bytes.len()
            }
            _ => 0,
        }
    }

    pub(super) fn push(&mut self, byte: u8) -> Option<Vec<u8>> {
        match self.state {
            0 => {
                if byte == 0x1b {
                    self.bytes.clear();
                    self.bytes.push(byte);
                    self.state = 1;
                }
            }
            1 => {
                self.bytes.push(byte);
                self.state = match byte {
                    b'_' if self.paste => 0,
                    b'_' => 2,
                    b'[' => 3,
                    0x1b => {
                        self.bytes.pop();
                        1
                    }
                    _ => 0,
                };
                self.overflow = false;
            }
            2 => {
                if self.bytes.len() < 512 {
                    self.bytes.push(byte);
                } else {
                    self.overflow = true;
                }
                if self.previous == 0x1b && byte == b'\\' {
                    self.state = 0;
                    self.previous = 0;
                    if !self.paste {
                        return Some(std::mem::take(&mut self.bytes));
                    }
                }
            }
            _ => {
                self.bytes.push(byte);
                if (0x40..=0x7e).contains(&byte) || self.bytes.len() > 64 {
                    if self.bytes == b"\x1b[200~" {
                        self.paste = true;
                    } else if self.bytes == b"\x1b[201~" {
                        self.paste = false;
                    }
                    self.state = 0;
                }
            }
        }
        self.previous = byte;
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Key(Vec<(u8, u32)>);

fn header(sequence: &[u8]) -> Option<&[u8]> {
    // Long uploads retain only their prefix; complete commands include ST.
    let sequence = sequence.strip_suffix(b"\x1b\\").unwrap_or(sequence);
    sequence.strip_prefix(b"\x1b_G")?.split(|b| *b == b';').next()
}

pub(super) fn key(sequence: &[u8]) -> Option<Key> {
    let header = header(sequence)?;
    let mut ids = Vec::new();
    for field in header.split(|b| *b == b',') {
        if matches!(field.first(), Some(b'i' | b'I' | b'p')) {
            if field.get(1) != Some(&b'=') {
                return None;
            }
            let number = std::str::from_utf8(&field[2..]).ok()?.parse::<u32>().ok()?;
            ids.push((field[0], number));
        }
    }
    ids.sort_unstable();
    (!ids.is_empty()).then_some(Key(ids))
}

pub(super) fn expects_answer(sequence: &[u8]) -> bool {
    let Some(header) = header(sequence) else {
        return false;
    };
    let fields: Vec<_> = header.split(|b| *b == b',').collect();
    // Extended feature queries may deliberately receive no answer. U=1 on
    // an upload, however, is an ordinary Unicode-placeholder image.
    let feature =
        fields.contains(&b"a=q".as_slice()) && fields.iter().any(|f| f.starts_with(b"e=") || f.starts_with(b"U="));
    !fields.contains(&b"q=2".as_slice()) && !feature
}

pub(super) struct Query {
    number: u64,
    // A slow viewer keeps this decision until it consumes its own expectation.
    replied: AtomicBool,
}

impl Query {
    pub(super) fn new(number: u64) -> Arc<Self> {
        Arc::new(Self { number, replied: AtomicBool::new(false) })
    }
}

#[derive(Default)]
pub(crate) struct Answers {
    parser: Parser,
    pending: VecDeque<(Key, Arc<Query>)>,
    held: Vec<u8>,
    saturated: bool,
}

impl Answers {
    pub(super) fn expect(&mut self, key: Key, query: Arc<Query>) {
        if self.saturated {
            return;
        }
        // A silent viewer must not retain unbounded history. Once correlation
        // is ambiguous, this viewer uses the bounded timeout until reattached.
        if self.pending.len() == 4096 {
            self.pending.clear();
            self.saturated = true;
        } else {
            self.pending.push_back((key, query));
        }
    }

    pub(crate) fn input(&mut self, bytes: &[u8], automatic: bool) -> (Vec<u8>, Vec<(usize, u64)>) {
        let mut held = std::mem::take(&mut self.held);
        let prefix = held.len();
        let input = if prefix == 0 {
            bytes
        } else {
            held.extend_from_slice(bytes);
            &held
        };
        let mut output = Vec::with_capacity(input.len());
        let mut answered = Vec::new();
        let mut from = 0;
        for (end, len, query) in self.matches(bytes) {
            let end = prefix + end;
            if !query.replied.swap(true, Ordering::Relaxed) {
                output.extend_from_slice(&input[from..end]);
                answered.push((output.len(), query.number));
            } else {
                // Legacy DATA can be typing. Its incomplete escapes have already gone through.
                let start = end.checked_sub(len).unwrap_or(end);
                output.extend_from_slice(&input[from..start]);
            }
            from = end;
        }
        let mut end = input.len();
        // Hold only a possible duplicate. A partial reply must be discarded in full.
        if automatic
            && self.pending.iter().any(|(_, q)| Arc::strong_count(q) > 1 || q.replied.load(Ordering::Relaxed))
            && let Some(start) = end.checked_sub(self.parser.partial_kitty_len()).filter(|&at| at >= from)
        {
            self.held.extend_from_slice(&input[start..]);
            end = start;
        }
        output.extend_from_slice(&input[from..end]);
        (output, answered)
    }

    #[cfg(test)]
    pub(super) fn feed(&mut self, input: &[u8]) -> Vec<(usize, u64)> {
        self.input(input, false).1
    }

    fn matches(&mut self, input: &[u8]) -> Vec<(usize, usize, Arc<Query>)> {
        let mut answered = Vec::new();
        for (at, &byte) in input.iter().enumerate() {
            let Some(sequence) = self.parser.push(byte) else { continue };
            if self.parser.overflow {
                continue;
            }
            let Some(body) =
                sequence.strip_suffix(b"\x1b\\").and_then(|s| s.iter().position(|b| *b == b';').map(|at| &s[at + 1..]))
            else {
                continue;
            };
            let error = body
                .iter()
                .position(|b| *b == b':')
                .is_some_and(|at| at > 1 && body[..at].iter().all(u8::is_ascii_uppercase) && body[0] == b'E');
            if body != b"OK" && !error {
                continue;
            }
            let Some(header) = header(&sequence) else { continue };
            if header.split(|b| *b == b',').any(|f| {
                !matches!(f.first(), Some(b'i' | b'I' | b'p'))
                    && !f.strip_prefix(b"r=").is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
            }) {
                continue;
            }
            let Some(key) = key(&sequence) else { continue };
            if let Some(pending) =
                self.pending.iter().position(|(expected, _)| expected.0.iter().all(|id| key.0.contains(id)))
            {
                answered.push((at + 1, sequence.len(), self.pending.remove(pending).unwrap().1));
            }
        }
        answered
    }
}
