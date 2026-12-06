//! Splits a program's output into the pieces the core treats differently:
//! plain bytes, terminal queries the core may answer, kitty graphics
//! commands, and the few sequences it watches (mode 9001, OSC 7577, and the
//! agent signals: OSC 9, 99, 777 and 21337, see [`AGENT_OSCS`]).
//! Streaming: an escape sequence cut by a read is held until it completes,
//! unless it grows past a bound (then it is passed on as plain bytes).

#[path = "scan/step.rs"]
mod step;

use step::{Escape, HOLD_CSI, escape_byte, hold_string, string_ends};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Bytes for the emulator and the viewers.
    Plain(Vec<u8>),
    /// A query: feed alone; if the emulator answered, viewers never see it.
    Query(Vec<u8>),
    /// A kitty graphics command (APC G): viewers get it, the emulator's own reply is dropped.
    Kitty(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    Csi,
    /// OSC, DCS or APC string, until BEL (OSC) or ST.
    Str(u8),
    StrEsc(u8),
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    /// The program set (Some(true)) or reset (Some(false)) win32-input-mode.
    pub win32: Option<bool>,
}

pub struct Scanner {
    state: State,
    /// The sequence being collected (from its ESC).
    seq: Vec<u8>,
    /// The sequence is being streamed out as plain bytes (too long to hold).
    passing: bool,
    /// OSC 7577 bodies seen.
    pub resume: Vec<Vec<u8>>,
    /// Agent signal bodies seen (number included, e.g. `99;i=1;hi`), at most
    /// [`MAX_AGENT`] between two drains; only while `agent_signals` is on,
    /// except OSC 133 shell marks ([`SHELL_MARKS`]), always.
    pub agent: Vec<Vec<u8>>,
    /// Watch the agent signals (config `agent_signals`, on by default).
    pub agent_signals: bool,
}

/// OSC numbers carrying what a program (an agent) says it does or finished:
/// desktop notifications (iTerm2 OSC 9, kitty OSC 99, OSC 777;notify),
/// ConEmu progress (OSC 9;4), shell command marks (OSC 133) and the tab
/// status line (OSC 21337).
pub const AGENT_OSCS: &[&[u8]] = &[b"9;", b"99;", b"133;", b"777;", b"21337;"];
/// Shell command marks (OSC 133) are collected even with agent signals off:
/// `terminal.wait {until: "command"}` reads them.
pub const SHELL_MARKS: &[u8] = b"133;";
/// Bodies kept between two drains; more are dropped (a flood costs nothing).
pub const MAX_AGENT: usize = 32;

impl Default for Scanner {
    fn default() -> Self {
        Scanner { state: State::Ground, seq: Vec::new(), passing: false, resume: Vec::new(), agent: Vec::new(), agent_signals: true }
    }
}

fn push_plain(out: &mut Vec<Piece>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Some(Piece::Plain(p)) = out.last_mut() {
        p.extend_from_slice(bytes);
    } else {
        out.push(Piece::Plain(bytes.to_vec()));
    }
}

/// Whether a complete CSI sequence (ESC [ ... final) is a query.
fn csi_query(s: &[u8]) -> bool {
    let body = &s[2..];
    let Some((&fin, params)) = body.split_last() else { return false };
    match fin {
        b'c' => matches!(params, b"" | b"0" | b">" | b">0" | b"=" | b"=0"),
        b'q' => matches!(params, b">" | b">0"),
        b'n' => matches!(params, b"5" | b"6" | b"?6" | b"?996" | b"?15" | b"?25" | b"?26"),
        b't' => matches!(params, b"14" | b"16" | b"18" | b"19"),
        b'u' => params == b"?",
        b'p' => params.ends_with(b"$") && params.len() > 1,
        _ => false,
    }
}

/// Mode 9001 in a CSI ? ... h/l.
fn csi_win32(s: &[u8]) -> Option<bool> {
    let body = &s[2..];
    let (&fin, params) = body.split_last()?;
    if !(fin == b'h' || fin == b'l') || params.first() != Some(&b'?') {
        return None;
    }
    params[1..].split(|b| *b == b';').any(|p| p == b"9001").then_some(fin == b'h')
}

/// The longest prefix [`str_interest`] compares (`7501;?`, `21337;`), with room.
const INTEREST_PREFIX: usize = 8;

/// Whether an OSC/DCS/APC prefix (after ESC and the introducer) may still
/// become a sequence we act on, and whether it is one once complete.
fn str_interest(kind: u8, body: &[u8], agent: bool) -> (bool, Option<Piece>) {
    match kind {
        b']' => {
            let cands: &[&[u8]] = &[b"10;?", b"11;?", b"12;?", b"7501;?", b"4;", b"7577;"];
            let hit = |c: &&[u8]| c.starts_with(body) || body.starts_with(c);
            let maybe = cands.iter().any(hit) || hit(&SHELL_MARKS) || (agent && AGENT_OSCS.iter().any(hit));
            (maybe, None)
        }
        b'P' => {
            let maybe = [&b"+q"[..], b"$q"].iter().any(|c| c.starts_with(body) || body.starts_with(c));
            (maybe, None)
        }
        b'_' => (body.is_empty() || body[0] == b'G', None),
        _ => (false, None),
    }
}

fn osc_query(body: &[u8]) -> bool {
    if [&b"10;"[..], b"11;", b"12;", b"7501;"].iter().any(|p| body.starts_with(p)) {
        return body.split(|b| *b == b';').skip(1).all(|x| x == b"?");
    }
    if let Some(rest) = body.strip_prefix(b"4;") {
        let parts: Vec<&[u8]> = rest.split(|b| *b == b';').collect();
        return parts.len() >= 2 && parts.chunks(2).any(|c| c.len() == 2 && c[1] == b"?");
    }
    false
}

impl Scanner {
    /// Splits `input`; `seen` collects the watched modes.
    pub fn feed(&mut self, input: &[u8], seen: &mut Seen) -> Vec<Piece> {
        let mut out = Vec::new();
        let mut plain_from = 0;
        let mut i = 0;
        while i < input.len() {
            let b = input[i];
            match self.state {
                State::Ground => {
                    if b == 0x1b {
                        push_plain(&mut out, &input[plain_from..i]);
                        self.seq.clear();
                        self.seq.push(b);
                        self.passing = false;
                        self.state = State::Esc;
                    } else if let Some(n) = input[i..].iter().position(|c| *c == 0x1b) {
                        i += n;
                        continue;
                    } else {
                        i = input.len();
                        continue;
                    }
                }
                State::Esc => {
                    let action = escape_byte(self.seq.len(), b);
                    self.seq.push(b);
                    match action {
                        Escape::Csi => self.state = State::Csi,
                        Escape::String => self.state = State::Str(b),
                        Escape::Restart => {
                            let prefix = self.seq.len() - 1;
                            push_plain(&mut out, &self.seq[..prefix]);
                            self.seq.drain(..prefix);
                        }
                        Escape::Hold => {}
                        Escape::Flush => {
                            push_plain(&mut out, &self.seq);
                            self.seq.clear();
                            self.state = State::Ground;
                        }
                    }
                    plain_from = i + 1;
                }
                State::Csi => {
                    self.seq.push(b);
                    if (0x40..=0x7e).contains(&b) {
                        if let Some(w) = csi_win32(&self.seq) {
                            seen.win32 = Some(w);
                        }
                        let s = std::mem::take(&mut self.seq);
                        if csi_query(&s) { out.push(Piece::Query(s)) } else { push_plain(&mut out, &s) }
                        self.state = State::Ground;
                    } else if b == 0x1b || b == 0x18 || b == 0x1a {
                        // Cancelled: pass what we had, re-scan this byte.
                        self.seq.pop();
                        push_plain(&mut out, &std::mem::take(&mut self.seq));
                        self.state = State::Ground;
                        plain_from = i;
                        continue;
                    } else if self.seq.len() > HOLD_CSI {
                        push_plain(&mut out, &std::mem::take(&mut self.seq));
                        self.state = State::Ground;
                    }
                    plain_from = i + 1;
                }
                State::Str(k) | State::StrEsc(k) => {
                    let esc_before = matches!(self.state, State::StrEsc(_));
                    let end = string_ends(k, esc_before, b);
                    if self.passing {
                        // Streaming a long string: find its end.
                        if end {
                            push_plain(&mut out, &input[plain_from..=i]);
                            plain_from = i + 1;
                            self.state = State::Ground;
                            self.passing = false;
                        } else {
                            self.state = if b == 0x1b { State::StrEsc(k) } else { State::Str(k) };
                            if esc_before && b != b'\\' && b != 0x1b {
                                // ESC then something else: the string ended at the ESC.
                                // (Rare; keep streaming as plain.)
                            }
                        }
                        i += 1;
                        continue;
                    }
                    self.seq.push(b);
                    if end {
                        let s = std::mem::take(&mut self.seq);
                        // A string passed on as plain bytes gives its buffer back: a stream of
                        // watched sequences allocates nothing per sequence.
                        if let Some(mut buf) = self.finish_str(k, s, &mut out) {
                            buf.clear();
                            self.seq = buf;
                        }
                        self.state = State::Ground;
                    } else {
                        self.state = if b == 0x1b { State::StrEsc(k) } else { State::Str(k) };
                        let body_end = self.seq.len() - usize::from(b == 0x1b);
                        // Every prefix str_interest watches is at most INTEREST_PREFIX bytes: past
                        // that its answer cannot change (it was yes, or the string would stream
                        // already), so a long held body costs nothing more per byte.
                        let maybe = body_end - 2 > INTEREST_PREFIX || str_interest(k, &self.seq[2..body_end], self.agent_signals).0;
                        if !hold_string(k, self.seq.len(), maybe) {
                            push_plain(&mut out, &std::mem::take(&mut self.seq));
                            self.passing = true;
                        }
                    }
                    plain_from = i + 1;
                }
            }
            i += 1;
        }
        if self.state == State::Ground || self.passing {
            push_plain(&mut out, &input[plain_from.min(input.len())..]);
        }
        out
    }

    /// Hands a complete string on; returns its buffer when it went out as plain bytes.
    fn finish_str(&mut self, kind: u8, s: Vec<u8>, out: &mut Vec<Piece>) -> Option<Vec<u8>> {
        let term = if s.ends_with(b"\x1b\\") { 2 } else { 1 };
        let body = &s[2..s.len() - term];
        match kind {
            b']' if osc_query(body) => {
                out.push(Piece::Query(s));
                return None;
            }
            b']' if body.starts_with(b"7577;") => {
                self.resume.push(body[5..].to_vec());
                push_plain(out, &s);
            }
            b']' if (self.agent_signals && AGENT_OSCS.iter().any(|p| body.starts_with(p))) || body.starts_with(SHELL_MARKS) => {
                // A progress value right after another replaces it (a bar that moves fast is one
                // value per drain and never crowds a notification out), unless that one was an error.
                let progress = |b: &[u8]| b.starts_with(b"9;4;") || b == b"9;4";
                let replace = progress(body) && self.agent.last().is_some_and(|l| progress(l) && !l.starts_with(b"9;4;2"));
                if let Some(last) = self.agent.last_mut().filter(|_| replace) {
                    last.clear();
                    last.extend_from_slice(body);
                } else if self.agent.len() < MAX_AGENT {
                    self.agent.push(body.to_vec());
                }
                push_plain(out, &s);
            }
            b'P' if body.starts_with(b"+q") || body.starts_with(b"$q") => {
                out.push(Piece::Query(s));
                return None;
            }
            b'_' if body.first() == Some(&b'G') => {
                out.push(Piece::Kitty(s));
                return None;
            }
            _ => push_plain(out, &s),
        }
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esc_restarts_after_an_intermediate() {
        let bytes = b"\x1b \x1b[5n";
        for split in 0..=bytes.len() {
            let mut s = Scanner::default();
            let mut seen = Seen::default();
            let mut pieces = s.feed(&bytes[..split], &mut seen);
            pieces.extend(s.feed(&bytes[split..], &mut seen));
            assert_eq!(pieces, [Piece::Plain(b"\x1b ".to_vec()), Piece::Query(b"\x1b[5n".to_vec())]);
        }
    }

    #[test]
    fn only_a_bare_esc_introduces_a_control_string() {
        let bytes = b"\x1b ]9;plain\x07";
        let mut s = Scanner::default();
        assert_eq!(s.feed(bytes, &mut Seen::default()), [Piece::Plain(bytes.to_vec())]);
        assert!(s.agent.is_empty());
        // `[` or `]` after an intermediate is a final byte: it neither opens a CSI
        // (`ESC SP [$p` would read as a DECRQM query) nor a string that would
        // swallow the query after it.
        let cases: [(&[u8], &[Piece]); 2] = [
            (b"\x1b [$p", &[Piece::Plain(b"\x1b [$p".to_vec())]),
            (b"\x1b ]\x1b[5n", &[Piece::Plain(b"\x1b ]".to_vec()), Piece::Query(b"\x1b[5n".to_vec())]),
        ];
        for (bytes, want) in cases {
            for split in 0..=bytes.len() {
                let mut s = Scanner::default();
                let mut seen = Seen::default();
                // Plain bytes from separate reads are separate pieces; join them.
                let mut pieces = Vec::new();
                for piece in s.feed(&bytes[..split], &mut seen).into_iter().chain(s.feed(&bytes[split..], &mut seen)) {
                    match (pieces.last_mut(), piece) {
                        (Some(Piece::Plain(p)), Piece::Plain(q)) => p.extend_from_slice(&q),
                        (_, piece) => pieces.push(piece),
                    }
                }
                assert_eq!(pieces, want, "split at {split}");
            }
        }
    }

    fn run(chunks: &[&[u8]]) -> (Vec<Piece>, Seen, Vec<Vec<u8>>) {
        let mut s = Scanner::default();
        let mut seen = Seen::default();
        let mut all = Vec::new();
        for c in chunks {
            for p in s.feed(c, &mut seen) {
                match (all.last_mut(), p) {
                    (Some(Piece::Plain(a)), Piece::Plain(b)) => a.extend_from_slice(&b),
                    (_, p) => all.push(p),
                }
            }
        }
        (all, seen, s.resume)
    }

    #[test]
    fn plain_passes() {
        let (p, _, _) = run(&[b"hello \x1b[31mred\x1b[0m\r\n"]);
        assert_eq!(p, vec![Piece::Plain(b"hello \x1b[31mred\x1b[0m\r\n".to_vec())]);
    }

    #[test]
    fn queries_split_out_even_across_reads() {
        let (p, _, _) = run(&[b"a\x1b[", b"c", b"b\x1b]11;", b"?\x07c"]);
        assert_eq!(
            p,
            vec![
                Piece::Plain(b"a".to_vec()),
                Piece::Query(b"\x1b[c".to_vec()),
                Piece::Plain(b"b".to_vec()),
                Piece::Query(b"\x1b]11;?\x07".to_vec()),
                Piece::Plain(b"c".to_vec()),
            ]
        );
        for q in [&b"\x1b[6n"[..], b"\x1b[>q", b"\x1b[?996n", b"\x1b[18t", b"\x1b[?u", b"\x1b[?2004$p", b"\x1bP+q544e\x1b\\", b"\x1b]4;1;?\x1b\\", b"\x1b]7501;?\x07"] {
            let (p, _, _) = run(&[q]);
            assert_eq!(p, vec![Piece::Query(q.to_vec())], "{:?}", String::from_utf8_lossy(q));
        }
        for not in [&b"\x1b[2J"[..], b"\x1b]2;title\x07", b"\x1b]4;1;rgb:00/00/00\x07", b"\x1b[?1049h"] {
            let (p, _, _) = run(&[not]);
            assert_eq!(p, vec![Piece::Plain(not.to_vec())]);
        }
    }

    #[test]
    fn watches_9001_and_7577() {
        let (_, seen, _) = run(&[b"\x1b[?1;9001h"]);
        assert_eq!(seen.win32, Some(true));
        let (_, seen, _) = run(&[b"\x1b[?9001l"]);
        assert_eq!(seen.win32, Some(false));
        let (p, _, r) = run(&[b"x\x1b]7577;argv=YQ==:mac=00\x1b\\y"]);
        assert_eq!(r, vec![b"argv=YQ==:mac=00".to_vec()]);
        assert_eq!(p, vec![Piece::Plain(b"x\x1b]7577;argv=YQ==:mac=00\x1b\\y".to_vec())]);
    }

    #[test]
    fn long_strings_stream_and_kitty_is_marked() {
        let big = vec![b'A'; 100_000];
        let mut seq = b"\x1b]52;c;".to_vec();
        seq.extend_from_slice(&big);
        seq.push(0x07);
        seq.extend_from_slice(b"z");
        let chunks: Vec<&[u8]> = seq.chunks(4096).collect();
        let (p, _, _) = run(&chunks);
        assert_eq!(p, vec![Piece::Plain(seq.clone())]);
        let (p, _, _) = run(&[b"\x1b_Ga=q,i=1;AAAA\x1b\\"]);
        assert_eq!(p, vec![Piece::Kitty(b"\x1b_Ga=q,i=1;AAAA\x1b\\".to_vec())]);
    }

    /// A lone ESC followed by endless intermediates is bounded: the bytes go
    /// out as plain output, nothing is held past HOLD_CSI.
    #[test]
    fn lone_esc_with_endless_intermediates_is_bounded() {
        let mut s = Scanner::default();
        let mut seen = Seen::default();
        let mut got = Vec::new();
        let mut input = vec![0x1b];
        input.extend(std::iter::repeat_n(b' ', 1 << 20));
        for c in input.chunks(4096) {
            for p in s.feed(c, &mut seen) {
                let (Piece::Plain(b) | Piece::Query(b) | Piece::Kitty(b)) = p;
                got.extend_from_slice(&b);
            }
            assert!(s.seq.len() <= HOLD_CSI + 1, "held {} bytes", s.seq.len());
        }
        got.extend_from_slice(&s.seq);
        assert_eq!(got, input);
    }

    #[test]
    fn agent_signals_are_seen_and_still_passed_on() {
        let input: &[u8] = b"a\x1b]99;i=1:d=0;Claude Code\x1b\\b\x1b]9;4;3;\x07\x1b]777;notify;T;B\x07\x1b]21337;status=x\x07\x1b]2;title\x07\x1b]9;done\x1b\\";
        for split in [1, 3, input.len()] {
            let mut s = Scanner::default();
            let mut seen = Seen::default();
            let mut got = Vec::new();
            for c in input.chunks(split) {
                for p in s.feed(c, &mut seen) {
                    let Piece::Plain(b) = p else { panic!("only plain bytes here") };
                    got.extend_from_slice(&b);
                }
            }
            assert_eq!(got, input, "split {split}");
            let bodies: Vec<&[u8]> = s.agent.iter().map(Vec::as_slice).collect();
            assert_eq!(bodies, vec![&b"99;i=1:d=0;Claude Code"[..], b"9;4;3;", b"777;notify;T;B", b"21337;status=x", b"9;done"]);
        }
        // Off: no agent signal is collected or held.
        let mut s = Scanner { agent_signals: false, ..Scanner::default() };
        let mut seen = Seen::default();
        let p = s.feed(b"\x1b]99;", &mut seen);
        assert_eq!(p, vec![Piece::Plain(b"\x1b]99;".to_vec())]);
        s.feed(b"x\x07\x1b]9;y\x07", &mut seen);
        assert!(s.agent.is_empty());
        // Shell command marks are read either way (terminal.wait until command).
        s.feed(b"\x1b]133;D;3\x07", &mut seen);
        assert_eq!(s.agent, vec![b"133;D;3".to_vec()]);
        // A flood keeps a bounded list until the next drain.
        let mut s = Scanner::default();
        let flood = b"\x1b]99;;x\x07".repeat(1000);
        s.feed(&flood, &mut seen);
        assert_eq!(s.agent.len(), MAX_AGENT);
        // A progress bar moving fast is one value per drain: the notification after it still fits.
        let mut s = Scanner::default();
        let mut bar: Vec<u8> = (0..1000).flat_map(|i| format!("\x1b]9;4;1;{}\x07", i % 100).into_bytes()).collect();
        bar.extend_from_slice(b"\x1b]9;4;2;50\x07\x1b]9;4;1;60\x07\x1b]777;notify;Build;done\x07");
        s.feed(&bar, &mut seen);
        let bodies: Vec<&[u8]> = s.agent.iter().map(Vec::as_slice).collect();
        assert_eq!(bodies, vec![&b"9;4;2;50"[..], b"9;4;1;60", b"777;notify;Build;done"]);
        // Not ours: OSC 90, 999, 7770 are plain and unheld.
        let mut s = Scanner::default();
        for not in [&b"\x1b]90;x\x07"[..], b"\x1b]999;x\x07", b"\x1b]7770;x\x07", b"\x1b]213;x\x07"] {
            s.feed(not, &mut seen);
        }
        assert!(s.agent.is_empty());
    }

    /// Every prefix str_interest compares fits INTEREST_PREFIX: past it the answer is fixed.
    #[test]
    fn interest_prefixes_fit_the_bound() {
        let osc: &[&[u8]] = &[b"10;?", b"11;?", b"12;?", b"7501;?", b"4;", b"7577;", b"+q", b"$q"];
        for p in osc.iter().chain(AGENT_OSCS) {
            assert!(p.len() <= INTEREST_PREFIX, "{:?}", String::from_utf8_lossy(p));
        }
    }

    /// Both bounds in one stream, agent signals on: a lone ESC with endless
    /// intermediates is never held past HOLD_CSI, the agent signals after it
    /// are still collected, a flood of them keeps at most MAX_AGENT, and
    /// every byte goes out in order.
    #[test]
    fn esc_hold_bound_and_agent_flood_bound_together() {
        let mut s = Scanner::default();
        let mut seen = Seen::default();
        let mut input = b"a\x1b".to_vec();
        input.extend(std::iter::repeat_n(b' ', 1 << 16));
        input.extend_from_slice(b"x\x1b]9;first\x07");
        input.extend(b"\x1b]99;;flood\x07".repeat(1000));
        let mut got = Vec::new();
        for c in input.chunks(4093) {
            for p in s.feed(c, &mut seen) {
                let (Piece::Plain(b) | Piece::Query(b) | Piece::Kitty(b)) = p;
                got.extend_from_slice(&b);
            }
            assert!(s.seq.len() <= HOLD_CSI + 1, "held {} bytes", s.seq.len());
            assert!(s.agent.len() <= MAX_AGENT);
        }
        got.extend_from_slice(&s.seq);
        assert_eq!(got, input);
        assert_eq!(s.agent.len(), MAX_AGENT);
        assert_eq!(s.agent[0], b"9;first");
        assert!(s.agent[1..].iter().all(|b| b == b"99;;flood"));
    }

    /// Whatever the split, the bytes come back complete and in order.
    #[test]
    fn fuzz_never_loses_bytes() {
        let mut x = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let alphabet: &[&[u8]] = &[b"\x1b", b"[", b"]", b"?", b"c", b"6n", b"\x07", b"\\", b"P", b"+q", b"a", b"11;", b"_G", b"9001h", b";", b"\r\n", b"99;", b"9;4;", b"777;notify;", b"21337;"];
        for _ in 0..3000 {
            let mut input = Vec::new();
            for _ in 0..(next() % 40) {
                input.extend_from_slice(alphabet[(next() % alphabet.len() as u64) as usize]);
            }
            let mut s = Scanner::default();
            let mut seen = Seen::default();
            let mut got = Vec::new();
            let mut at = 0;
            while at < input.len() {
                let n = ((next() % 7) as usize + 1).min(input.len() - at);
                for p in s.feed(&input[at..at + n], &mut seen) {
                    match p {
                        Piece::Plain(b) | Piece::Query(b) | Piece::Kitty(b) => got.extend_from_slice(&b),
                    }
                }
                at += n;
            }
            // Whatever is still held is an unfinished sequence at the very end.
            got.extend_from_slice(&s.seq);
            assert_eq!(got, input, "{:?}", String::from_utf8_lossy(&input));
        }
    }
}
