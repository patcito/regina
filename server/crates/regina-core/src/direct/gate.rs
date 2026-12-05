//! Admission for direct connections before they authenticate (D4): a cap
//! on connections still handshaking or presenting a token (in total and per
//! source address), and a temporary ban for a source address that keeps
//! presenting wrong tokens.
//!
//! When every slot is taken, the oldest pending connection (if it has had a
//! fair chance) is evicted for the newcomer, so a flood of idle handshakes
//! cannot keep a real client out: a real client authenticates within a
//! round trip or two.
//!
//! A banned address is still answered the way D4 documents a refusal (QUIC
//! close code 1 `unauthorized`, TCP stream shut before any reply); its token
//! is simply not looked at until the ban ends.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Connections handshaking or authenticating at once, per transport.
pub const MAX_PENDING: usize = 128;
/// Of those, from one source address.
pub const MAX_PENDING_PER_IP: u32 = 16;
/// A pending connection this old may be evicted for a newcomer.
pub const EVICT_AFTER: Duration = Duration::from_millis(250);
/// Wrong tokens from one address within `FAIL_WINDOW` that start a ban.
pub const MAX_FAILS: u32 = 10;
pub const FAIL_WINDOW: Duration = Duration::from_secs(60);
pub const BAN: Duration = Duration::from_secs(300);
/// Addresses remembered at most (failures and bans); older ones are pruned.
const MAX_TRACKED: usize = 16 * 1024;

#[derive(Default)]
struct Entry {
    pending: u32,
    fails: u32,
    window_start: Option<Instant>,
    banned_until: Option<Instant>,
}

impl Entry {
    fn idle(&self, now: Instant) -> bool {
        self.pending == 0
            && self.banned_until.is_none_or(|b| b <= now)
            && self.window_start.is_none_or(|w| now.duration_since(w) >= FAIL_WINDOW)
    }
}

struct Slot {
    ip: IpAddr,
    since: Instant,
    evict: Arc<Notify>,
}

#[derive(Default)]
struct Inner {
    next: u64,
    /// Pending connections, oldest first.
    slots: BTreeMap<u64, Slot>,
    by_ip: HashMap<IpAddr, Entry>,
}

impl Inner {
    /// Frees slot `seq` if it is still held; forgets an address with nothing left.
    fn free(&mut self, seq: u64, now: Instant) -> Option<Slot> {
        let slot = self.slots.remove(&seq)?;
        if let Some(e) = self.by_ip.get_mut(&slot.ip) {
            e.pending = e.pending.saturating_sub(1);
            if e.idle(now) {
                self.by_ip.remove(&slot.ip);
            }
        }
        Some(slot)
    }
}

/// One transport's gate (QUIC and TLS-over-TCP each have their own).
#[derive(Clone)]
pub struct Gate {
    inner: Arc<Mutex<Inner>>,
    max_pending: usize,
    max_per_ip: u32,
}

/// What the gate decided for a new connection.
pub enum Admit {
    /// Go ahead and check its token.
    Check(Ticket),
    /// Answer it as unauthorized without looking at its token.
    Banned(Ticket),
    /// Too many unauthenticated connections: drop it now, cheaply.
    Full,
}

/// A slot held while a connection handshakes and authenticates; freed on drop.
pub struct Ticket {
    gate: Gate,
    ip: IpAddr,
    seq: u64,
    evict: Arc<Notify>,
}

impl Default for Gate {
    fn default() -> Self {
        Gate::new(MAX_PENDING, MAX_PENDING_PER_IP)
    }
}

impl Gate {
    pub fn new(max_pending: usize, max_per_ip: u32) -> Gate {
        Gate { inner: Arc::new(Mutex::new(Inner::default())), max_pending, max_per_ip }
    }

    pub fn admit(&self, ip: IpAddr) -> Admit {
        self.admit_at(ip, Instant::now())
    }

    fn admit_at(&self, ip: IpAddr, now: Instant) -> Admit {
        let mut g = self.inner.lock().unwrap();
        if g.by_ip.get(&ip).is_some_and(|e| e.pending >= self.max_per_ip) {
            return Admit::Full;
        }
        if g.slots.len() >= self.max_pending {
            // Evict a pending connection that had its chance: the oldest one
            // of the address holding the most slots, so a flood from a few
            // addresses gives way before a lone client in the middle of its
            // handshake (a phone on a slow link can take longer than 250 ms).
            let pending_of = |ip: &IpAddr| g.by_ip.get(ip).map_or(0, |e| e.pending);
            let victim = g
                .slots
                .iter()
                .filter(|(_, s)| now.duration_since(s.since) >= EVICT_AFTER)
                .max_by(|(ka, a), (kb, b)| pending_of(&a.ip).cmp(&pending_of(&b.ip)).then(kb.cmp(ka)))
                .map(|(k, _)| *k);
            match victim.and_then(|k| g.free(k, now)) {
                Some(slot) => slot.evict.notify_one(),
                None => return Admit::Full,
            }
        }
        if g.by_ip.len() >= MAX_TRACKED && !g.by_ip.contains_key(&ip) {
            g.by_ip.retain(|_, e| !e.idle(now));
            if g.by_ip.len() >= MAX_TRACKED {
                return Admit::Full;
            }
        }
        let e = g.by_ip.entry(ip).or_default();
        e.pending += 1;
        let banned = e.banned_until.is_some_and(|b| b > now);
        let seq = g.next;
        g.next += 1;
        let evict = Arc::new(Notify::new());
        g.slots.insert(seq, Slot { ip, since: now, evict: evict.clone() });
        let t = Ticket { gate: self.clone(), ip, seq, evict };
        if banned { Admit::Banned(t) } else { Admit::Check(t) }
    }

    /// Unauthenticated connections now (for tests and status).
    pub fn pending(&self) -> usize {
        self.inner.lock().unwrap().slots.len()
    }

    pub fn banned(&self, ip: IpAddr) -> bool {
        self.inner.lock().unwrap().by_ip.get(&ip).and_then(|e| e.banned_until).is_some_and(|b| b > Instant::now())
    }

    fn fail_at(&self, ip: IpAddr, now: Instant) -> bool {
        let mut g = self.inner.lock().unwrap();
        let e = g.by_ip.entry(ip).or_default();
        if e.window_start.is_none_or(|w| now.duration_since(w) >= FAIL_WINDOW) {
            e.window_start = Some(now);
            e.fails = 0;
        }
        e.fails += 1;
        if e.fails >= MAX_FAILS && e.banned_until.is_none_or(|b| b <= now) {
            e.banned_until = Some(now + BAN);
            return true;
        }
        false
    }
}

impl Ticket {
    /// Resolves when the gate gave this slot to a newer connection.
    pub async fn evicted(&self) {
        self.evict.notified().await
    }

    /// A wrong token or a bad preamble. Returns true when this started a ban.
    pub fn failed(self) -> bool {
        let started = self.gate.fail_at(self.ip, Instant::now());
        if started {
            crate::log(&format!(
                "direct connections from {} presented {MAX_FAILS} wrong tokens within {} s: refused for {} s",
                self.ip,
                FAIL_WINDOW.as_secs(),
                BAN.as_secs()
            ));
        }
        started
    }

    /// Authenticated: the slot is free again (the failure count stays; it ages out).
    pub fn passed(self) {}
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.gate.inner.lock().unwrap().free(self.seq, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn pending_is_capped_in_total_and_per_address() {
        let g = Gate::new(4, 2);
        let a = ip("10.0.0.1");
        let now = Instant::now();
        let t1 = g.admit_at(a, now);
        let t2 = g.admit_at(a, now);
        assert!(matches!(t1, Admit::Check(_)) && matches!(t2, Admit::Check(_)));
        assert!(matches!(g.admit_at(a, now), Admit::Full), "per-address cap");
        let t3 = g.admit_at(ip("10.0.0.2"), now);
        let t4 = g.admit_at(ip("10.0.0.3"), now);
        assert!(matches!(g.admit_at(ip("10.0.0.4"), now), Admit::Full), "total cap while every slot is fresh");
        assert_eq!(g.pending(), 4);
        drop((t1, t2, t3, t4));
        assert_eq!(g.pending(), 0);
        assert!(g.inner.lock().unwrap().by_ip.is_empty(), "idle addresses are forgotten");
        assert!(matches!(g.admit(a), Admit::Check(_)));
    }

    #[tokio::test]
    async fn a_full_gate_evicts_the_oldest_stale_handshake() {
        let g = Gate::new(2, 2);
        let t0 = Instant::now();
        let Admit::Check(old) = g.admit_at(ip("10.0.0.1"), t0) else { panic!() };
        let Admit::Check(_young) = g.admit_at(ip("10.0.0.2"), t0 + EVICT_AFTER) else { panic!() };
        let Admit::Check(new) = g.admit_at(ip("10.0.0.3"), t0 + EVICT_AFTER) else { panic!("the oldest gives way") };
        tokio::time::timeout(Duration::from_secs(1), old.evicted()).await.expect("the evicted one hears it");
        assert_eq!(g.pending(), 2);
        drop(old); // freeing an evicted slot again changes nothing
        assert_eq!(g.pending(), 2);
        assert!(matches!(g.admit_at(ip("10.0.0.4"), t0 + EVICT_AFTER), Admit::Full), "the others are too fresh");
        drop(new);
        assert_eq!(g.pending(), 1);
    }

    #[test]
    fn a_flooding_address_gives_way_before_a_lone_client() {
        let g = Gate::new(4, 3);
        let t0 = Instant::now();
        let Admit::Check(lone) = g.admit_at(ip("10.0.0.9"), t0) else { panic!() };
        let flood: Vec<_> = (0..3).map(|i| g.admit_at(ip("10.0.0.1"), t0 + Duration::from_millis(i))).collect();
        assert!(flood.iter().all(|a| matches!(a, Admit::Check(_))));
        let later = t0 + EVICT_AFTER + Duration::from_millis(10);
        let Admit::Check(_new) = g.admit_at(ip("10.0.0.2"), later) else { panic!("a stale flood slot gives way") };
        let inner = g.inner.lock().unwrap();
        assert!(inner.slots.values().any(|s| s.ip == ip("10.0.0.9")), "the lone client, though oldest, keeps its slot");
        assert_eq!(inner.by_ip[&ip("10.0.0.1")].pending, 2);
        drop(inner);
        drop(lone);
    }

    #[test]
    fn wrong_tokens_ban_the_address_then_the_ban_ends() {
        let g = Gate::default();
        let (a, b) = (ip("192.0.2.7"), ip("192.0.2.8"));
        let now = Instant::now();
        for i in 0..MAX_FAILS {
            let started = g.fail_at(a, now);
            assert_eq!(started, i + 1 == MAX_FAILS);
        }
        assert!(g.banned(a));
        assert!(matches!(g.admit_at(a, now), Admit::Banned(_)), "a banned address is still answered, as unauthorized");
        assert!(matches!(g.admit_at(b, now), Admit::Check(_)), "other addresses are not affected");
        assert!(matches!(g.admit_at(a, now + BAN + Duration::from_secs(1)), Admit::Check(_)), "the ban ends");
    }

    #[test]
    fn failures_age_out_of_the_window() {
        let g = Gate::default();
        let a = ip("2001:db8::1");
        let t0 = Instant::now();
        for _ in 0..MAX_FAILS - 1 {
            assert!(!g.fail_at(a, t0));
        }
        // A new window: the count starts again.
        let later = t0 + FAIL_WINDOW + Duration::from_secs(1);
        for _ in 0..MAX_FAILS - 1 {
            assert!(!g.fail_at(a, later));
        }
        assert!(!g.banned(a));
    }

    #[test]
    fn ticket_outcomes_free_the_slot() {
        let g = Gate::new(2, 2);
        let a = ip("127.0.0.1");
        let Admit::Check(t) = g.admit(a) else { panic!() };
        assert!(!t.failed());
        let Admit::Check(t) = g.admit(a) else { panic!() };
        t.passed();
        assert_eq!(g.pending(), 0);
        assert_eq!(g.inner.lock().unwrap().by_ip[&a].fails, 1, "the failure is remembered for the window");
    }
}
