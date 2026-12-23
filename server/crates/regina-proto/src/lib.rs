//! Regina's protocol, without I/O. Everything a client, another core or a
//! holder sees on a wire lives here, so it can be tested without processes.
//! The contract is docs/rewrite/COMPAT.md.

pub mod blocks;
pub mod direct;
pub mod frame;
pub mod holder;
pub mod ids;
pub mod keys;
pub mod pair;
pub mod rpc;

pub use rpc::{RpcError, RpcResult};

/// The server's release.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Protocol generation (B4).
pub const GENERATION: u64 = 1;

/// What `hello.features` lists (A3), in this order.
pub const FEATURES: &[&str] = &[
    "framed",
    "attach",
    "events",
    "status",
    "shell",
    "resize_notifications",
    "automatic_input",
    "restart_environment",
    "put_chunks",
    "regina_echo",
    "regina_seq_v2",
    "deferred_history",
    "terminal_complete",
    "forward_loopback_host",
    "project_icon",
    "agent_theme",
    "telegram_bridge",
    "wait_command",
    "forward_persist",
    "size_policy",
    "terminal_paths",
    "file_list",
    "blocks",
];

/// The OpenRPC document `rpc.discover` serves (the API baseline of 0.1.39,
/// which only grows), with this release's version.
pub fn openrpc() -> serde_json::Value {
    let mut doc: serde_json::Value = serde_json::from_str(include_str!("openrpc.json")).expect("embedded OpenRPC");
    doc["info"]["version"] = VERSION.into();
    doc
}

/// Every method name, in the document's order.
pub fn methods() -> Vec<String> {
    let doc: serde_json::Value = serde_json::from_str(include_str!("openrpc.json")).expect("embedded OpenRPC");
    doc["methods"].as_array().into_iter().flatten().filter_map(|m| m["name"].as_str().map(String::from)).collect()
}

#[cfg(test)]
pub(crate) mod testrng {
    /// xorshift64*: deterministic noise for the round-trip tests.
    pub struct Rng(pub u64);
    impl Rng {
        pub fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        pub fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn openrpc_lists_the_51_methods_and_the_added_ones() {
        let m = super::methods();
        // 0.1.39's 51, server.import_previous (0.1.40), terminal.notify (0.1.41), project.icon, agent.theme
        // the eight telegram.* methods, terminal.command, terminal.paths, file.list, and the 16 block.* methods.
        assert_eq!(m.len(), 82);
        assert!(m.contains(&"terminal.command".to_string()));
        for t in ["status", "general.set", "link.get", "link.set", "link.clear", "link.mute", "link.approve", "link.test"] {
            assert!(m.contains(&format!("telegram.{t}")), "telegram.{t}");
        }
        assert!(m.contains(&"server.import_previous".to_string()));
        assert!(m.contains(&"terminal.notify".to_string()));
        assert!(m.contains(&"project.icon".to_string()));
        assert!(m.contains(&"agent.theme".to_string()));
        assert_eq!(m[0], "hello");
        assert!(m.contains(&"rpc.discover".to_string()));
        assert_eq!(super::openrpc()["info"]["version"], super::VERSION);
    }

    /// project.icon is announced by the `project_icon` feature, added after every 0.1.39 one: a
    /// client gates on the name, and one that does not know it ignores it.
    #[test]
    fn project_icon_is_a_feature_added_at_the_end() {
        let f = super::FEATURES;
        assert_eq!(f.iter().position(|x| *x == "project_icon"), Some(f.len() - 9));
        assert_eq!(f.iter().position(|x| *x == "forward_loopback_host"), Some(f.len() - 10));
    }

    /// agent.theme is announced by `agent_theme`, after project_icon (the same rules).
    #[test]
    fn agent_theme_comes_after_project_icon() {
        let f = super::FEATURES;
        assert_eq!(f.iter().position(|x| *x == "agent_theme"), Some(f.len() - 8));
    }

    /// The telegram.* methods are announced by `telegram_bridge`, after agent_theme (the same rules).
    #[test]
    fn telegram_bridge_follows_agent_theme() {
        let f = super::FEATURES;
        assert_eq!(f.iter().position(|x| *x == "telegram_bridge"), Some(f.len() - 7));
    }

    /// terminal.command and `terminal.wait {until: "command"}` are announced by
    /// `wait_command`, after telegram_bridge (the same rules).
    #[test]
    fn wait_command_follows_telegram_bridge() {
        let f = super::FEATURES;
        assert_eq!(f.iter().position(|x| *x == "wait_command"), Some(f.len() - 6));
    }

    /// Saved forwards (`forward.add {persist}`, forward states) are announced by
    /// `forward_persist`, after wait_command (the same rules).
    #[test]
    fn forward_persist_follows_wait_command() {
        let f = super::FEATURES;
        assert_eq!(f.iter().position(|x| *x == "forward_persist"), Some(f.len() - 5));
    }

    /// The viewer size policy (W7a) is announced by `size_policy`: an
    /// old client never sees it and keeps the last-active rule (W7).
    #[test]
    fn size_policy_follows_forward_persist() {
        let f = super::FEATURES;
        assert_eq!(f.iter().position(|x| *x == "size_policy"), Some(f.len() - 4));
    }

    /// terminal.paths is announced by `terminal_paths`, after size_policy (the same rules).
    #[test]
    fn terminal_paths_follows_size_policy() {
        let f = super::FEATURES;
        assert_eq!(f.iter().position(|x| *x == "terminal_paths"), Some(f.len() - 3));
        assert!(super::methods().contains(&"terminal.paths".to_string()));
    }

    /// file.list is announced by `file_list`, after terminal_paths.
    #[test]
    fn file_list_follows_terminal_paths() {
        let f = super::FEATURES;
        assert_eq!(f.iter().position(|x| *x == "file_list"), Some(f.len() - 2));
        assert!(super::methods().contains(&"file.list".to_string()));
    }

    /// Custom blocks (`block.*`) are announced by `blocks`, the newest feature.
    #[test]
    fn blocks_is_the_newest_feature() {
        assert_eq!(super::FEATURES.last(), Some(&"blocks"));
        for name in [
            "block.register",
            "block.unregister",
            "block.types",
            "block.list",
            "block.new",
            "block.get",
            "block.draw",
            "block.render",
            "block.key",
            "block.input",
            "block.action",
            "block.call",
            "block.paradigm",
            "block.reload",
            "block.close",
            "block.server_info",
        ] {
            assert!(super::methods().contains(&name.to_string()), "missing {name}");
        }
    }

    /// Every parser of client- or peer-supplied bytes, fed noise (raw bytes,
    /// and the same bytes as lossy UTF-8 with multibyte characters): none
    /// panics. A panic aborts the core (panic = "abort").
    #[test]
    fn hostile_input_never_panics() {
        use crate::{direct, frame, holder, ids, keys, pair, rpc};
        let mut rng = crate::testrng::Rng(0x0123_4567_89ab_cdef);
        let pieces: [&[u8]; 10] = [b"\x1b", "é".as_bytes(), "€".as_bytes(), "😀".as_bytes(), b"\0", b"\xff", b"{", b"\"", b"regina://pair?", b"t9"];
        for round in 0..4000 {
            let mut b: Vec<u8> = Vec::new();
            for _ in 0..rng.below(64) {
                if rng.below(3) == 0 {
                    b.extend_from_slice(pieces[rng.below(pieces.len() as u64) as usize]);
                } else {
                    b.push(rng.next() as u8);
                }
            }
            if round % 7 == 0 {
                // Lengths that claim more than there is.
                b.splice(0..0, u32::MAX.to_le_bytes());
            }
            let s = String::from_utf8_lossy(&b).into_owned();
            let mut fd = frame::Decoder::default();
            fd.push(&b);
            while let Ok(Some(_)) = fd.next_frame() {}
            let mut hd = holder::Decoder::default();
            hd.push(&b);
            while let Ok(Some(_)) = hd.next_msg() {}
            let _ = (frame::parse_size(&b), frame::parse_pty_state(&b), frame::parse_ready(&b), frame::parse_history(&b), frame::parse_input_seq(&b));
            let _ = (frame::u16_at(&b, usize::MAX - 1), frame::u32_at(&b, usize::MAX - 3), frame::u64_at(&b, usize::MAX - 7));
            let _ = direct::parse_datagram(&b);
            let _ = (direct::normalize_pin(&s), direct::unhex(&s), direct::token_ok(&s), direct::ct_eq(&b, &b[..b.len() / 2]));
            let _ = rpc::classify(&b);
            let _ = (ids::number(&s), ids::is_id(&s), ids::name_ok(&s), ids::clean_name(&s));
            let _ = (keys::parse(&s), pair::Pairing::parse(&s), pair::encode_value(&s));
            let _ = holder::is_holder_socket(&s, &s);
        }
    }
}
