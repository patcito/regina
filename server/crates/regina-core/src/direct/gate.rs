//! Admission for direct connections before they authenticate (D3, D4): a cap
//! on connections still handshaking or presenting a token (in total and per
//! source), and a throttle on a source that keeps presenting wrong tokens.
//!
//! A source is an IPv4 address, or the /64 an IPv6 address is in (one host or
//! one home network holds a whole /64, so counting single IPv6 addresses
//! would count nothing).
//!
//! When every slot is taken, the oldest pending connection (if it has had a
//! fair chance) is evicted for the newcomer, so a flood of idle handshakes
//! cannot keep a real client out: a real client authenticates within a
//! round trip or two. Nothing else ever refuses a source it has not seen:
//! what the gate remembers about failures is bounded and the oldest record
//! gives way, so a flood from many addresses cannot fill it.
//!
//! A banned source is not refused outright: one of its connections per
//! second still has its token checked, so a client with the right token that
//! shares an address with a guesser gets in, while guessing slows to one try
//! a second. Its other connections are refused as busy before any crypto
//! (QUIC CONNECTION_REFUSED, TCP closed before TLS), which clients retry with
//! backoff; a wrong token checked is still D4's `unauthorized`.
//!
//! QUIC source addresses are spoofable until the handshake proves them: an
//! unvalidated one is not counted against an address (it shares one bucket),
//! and under pressure, or when it claims a banned source, it is asked to
//! prove its address first with a stateless Retry.

mod policy;

use policy::{Decision, decide};
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Connections handshaking or authenticating at once, per transport.
pub const MAX_PENDING: usize = 128;
/// Of those, from one source.
pub const MAX_PENDING_PER_IP: u32 = 16;
/// A pending connection this old may be evicted for a newcomer.
pub const EVICT_AFTER: Duration = Duration::from_millis(250);
/// Wrong tokens from one source within `FAIL_WINDOW` that start a ban.
pub const MAX_FAILS: u32 = 10;
pub const FAIL_WINDOW: Duration = Duration::from_secs(60);
pub const BAN: Duration = Duration::from_secs(300);
/// While banned, a source has one token checked this often.
pub const BANNED_CHECK_EVERY: Duration = Duration::from_secs(1);
/// Sources with failures remembered at most; the oldest record gives way.
pub const MAX_TRACKED: usize = 16 * 1024;
/// Bans remembered at most; the one that ends first gives way.
pub const MAX_BANS: usize = 4096;

/// Where connections are counted from: an IPv4 address or an IPv6 /64.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    V4(u32),
    V6(u64),
}

impl Source {
    pub fn of(ip: IpAddr) -> Source {
        match ip {
            IpAddr::V4(a) => Source::V4(a.into()),
            IpAddr::V6(a) => match a.to_ipv4_mapped() {
                Some(v4) => Source::V4(v4.into()),
                None => Source::V6((u128::from(a) >> 64) as u64),
            },
        }
    }
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Source::V4(a) => write!(f, "{}", std::net::Ipv4Addr::from(a)),
            Source::V6(p) => write!(f, "{}/64", std::net::Ipv6Addr::from(u128::from(p) << 64)),
        }
    }
}

struct Slot {
    /// None: a QUIC address not validated yet (one shared bucket).
    key: Option<Source>,
    since: Instant,
    evict: Arc<Notify>,
}

struct Fails {
    count: u32,
    since: Instant,
    /// Its key in `Inner::fail_order`.
    order: u64,
}

struct Ban {
    until: Instant,
    /// The last time one of its connections had its token checked.
    checked: Instant,
}

#[derive(Default)]
struct Inner {
    next: u64,
    /// Pending connections, oldest first.
    slots: BTreeMap<u64, Slot>,
    pending: HashMap<Option<Source>, u32>,
    fails: HashMap<Source, Fails>,
    /// Failure records by the start of their window, oldest first.
    fail_order: BTreeMap<u64, Source>,
    bans: HashMap<Source, Ban>,
}

impl Inner {
    /// Frees slot `seq` if it is still held.
    fn free(&mut self, seq: u64) -> Option<Slot> {
        let slot = self.slots.remove(&seq)?;
        if let Some(n) = self.pending.get_mut(&slot.key) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.pending.remove(&slot.key);
            }
        }
        Some(slot)
    }

    fn pending_of(&self, key: &Option<Source>) -> u32 {
        self.pending.get(key).copied().unwrap_or(0)
    }

    fn banned(&self, src: Source, now: Instant) -> bool {
        self.bans.get(&src).is_some_and(|b| b.until > now)
    }

    fn forget_fails(&mut self, src: Source) {
        if let Some(f) = self.fails.remove(&src) {
            self.fail_order.remove(&f.order);
        }
    }

    /// Room for one more failure record: the oldest record gives way (its
    /// window started first, so windows that ended go first). A record is
    /// only failures: bans and slots are kept elsewhere and never give way here.
    fn make_room_for_fails(&mut self) {
        while self.fails.len() >= MAX_TRACKED {
            let Some((&order, &src)) = self.fail_order.iter().next() else { break };
            self.fail_order.remove(&order);
            self.fails.remove(&src);
        }
    }

    fn start_ban(&mut self, src: Source, now: Instant) {
        if self.bans.len() >= MAX_BANS && !self.bans.contains_key(&src) {
            self.bans.retain(|_, b| b.until > now);
            if self.bans.len() >= MAX_BANS
                && let Some(first) = self.bans.iter().min_by_key(|(_, b)| b.until).map(|(s, _)| *s)
            {
                self.bans.remove(&first);
            }
        }
        // The wrong token that started it was the check of this second.
        self.bans.insert(src, Ban { until: now + BAN, checked: now });
    }
}

/// One transport's gate (QUIC and TLS-over-TCP each have their own).
#[derive(Clone)]
pub struct Gate {
    inner: Arc<Mutex<Inner>>,
    max_pending: usize,
    max_per_ip: u32,
    /// Pending connections from which an unvalidated QUIC address is asked to validate first.
    pressure: usize,
}

/// What the gate decided for a new connection.
pub enum Admit {
    /// Go ahead and check its token.
    Check(Ticket),
    /// QUIC: prove the source address first (a stateless Retry), then come back.
    Validate,
    /// Too many unauthenticated connections, from everywhere or from this
    /// source, or a banned source whose next check is not due: refuse it now,
    /// before any crypto, in a way clients retry.
    Busy,
}

/// A slot held while a connection handshakes and authenticates; freed on drop.
pub struct Ticket {
    gate: Gate,
    src: Source,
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
        Gate { inner: Arc::new(Mutex::new(Inner::default())), max_pending, max_per_ip, pressure: (max_pending / 4).max(1) }
    }

    /// A new connection from `ip`; `validated`: the source address is proven
    /// (TCP always; QUIC after a Retry or a completed handshake).
    pub fn admit(&self, ip: IpAddr, validated: bool) -> Admit {
        self.admit_at(ip, validated, Instant::now())
    }

    fn admit_at(&self, ip: IpAddr, validated: bool, now: Instant) -> Admit {
        let src = Source::of(ip);
        let mut g = self.inner.lock().unwrap();
        let active_ban = g.bans.get(&src).filter(|b| b.until > now);
        let banned = active_ban.is_some();
        let key = validated.then_some(src);
        let cooling_down = active_ban.is_some_and(|b| now.duration_since(b.checked) < BANNED_CHECK_EVERY);
        let decision = decide(
            validated, banned, cooling_down, g.slots.len(), self.pressure,
            g.pending_of(&key), self.max_per_ip, self.max_pending,
        );
        match decision {
            Decision::Validate => return Admit::Validate,
            Decision::Busy => return Admit::Busy,
            Decision::Check => {}
            Decision::Evict => {
                // Evict a pending connection that had its chance: the oldest one
                // of the source holding the most slots, so a flood from a few
                // sources gives way before a lone client in the middle of its
                // handshake (a phone on a slow link can take longer than 250 ms).
                let victim = g
                    .slots
                    .iter()
                    .filter(|(_, s)| now.duration_since(s.since) >= EVICT_AFTER)
                    .max_by(|(ka, a), (kb, b)| g.pending_of(&a.key).cmp(&g.pending_of(&b.key)).then(kb.cmp(ka)))
                    .map(|(k, _)| *k);
                match victim.and_then(|k| g.free(k)) {
                    Some(slot) => slot.evict.notify_one(),
                    None => return Admit::Busy,
                }
            }
        }
        if banned && let Some(b) = g.bans.get_mut(&src) {
            b.checked = now;
        }
        *g.pending.entry(key).or_default() += 1;
        let seq = g.next;
        g.next += 1;
        let evict = Arc::new(Notify::new());
        g.slots.insert(seq, Slot { key, since: now, evict: evict.clone() });
        Admit::Check(Ticket { gate: self.clone(), src, seq, evict })
    }

    /// Unauthenticated connections now (for tests and status).
    pub fn pending(&self) -> usize {
        self.inner.lock().unwrap().slots.len()
    }

    pub fn banned(&self, ip: IpAddr) -> bool {
        self.inner.lock().unwrap().banned(Source::of(ip), Instant::now())
    }

    /// A wrong token from `src`: true when this started a ban.
    fn fail_at(&self, src: Source, now: Instant) -> bool {
        let mut g = self.inner.lock().unwrap();
        if g.banned(src, now) {
            // Already throttled to one check a second: nothing to add.
            return false;
        }
        let expired = g.fails.get(&src).is_some_and(|f| now.duration_since(f.since) >= FAIL_WINDOW);
        if expired {
            g.forget_fails(src);
        }
        if !g.fails.contains_key(&src) {
            g.make_room_for_fails();
            let order = g.next;
            g.next += 1;
            g.fail_order.insert(order, src);
            g.fails.insert(src, Fails { count: 0, since: now, order });
        }
        let f = g.fails.get_mut(&src).expect("inserted");
        f.count += 1;
        if f.count < MAX_FAILS {
            return false;
        }
        g.forget_fails(src);
        g.start_ban(src, now);
        true
    }
}

impl Ticket {
    /// Resolves when the gate gave this slot to a newer connection.
    pub async fn evicted(&self) {
        self.evict.notified().await
    }

    /// A wrong token or a bad preamble. Returns true when this started a ban.
    pub fn failed(self) -> bool {
        let started = self.gate.fail_at(self.src, Instant::now());
        if started {
            crate::log(&format!(
                "direct connections from {} presented {MAX_FAILS} wrong tokens within {} s: one token check a second for {} s",
                self.src,
                FAIL_WINDOW.as_secs(),
                BAN.as_secs()
            ));
        }
        started
    }

    /// Authenticated: the slot is free again. Failures of the source are not
    /// touched: the client that got in is not the one that failed.
    pub fn passed(self) {}
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.gate.inner.lock().unwrap().free(self.seq);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn checked(a: Admit) -> Ticket {
        match a {
            Admit::Check(t) => t,
            Admit::Validate => panic!("asked to validate"),
            Admit::Busy => panic!("refused as busy"),
        }
    }

    #[test]
    fn pending_is_capped_in_total_and_per_address() {
        let g = Gate::new(4, 2);
        let a = ip("10.0.0.1");
        let now = Instant::now();
        let t1 = checked(g.admit_at(a, true, now));
        let t2 = checked(g.admit_at(a, true, now));
        assert!(matches!(g.admit_at(a, true, now), Admit::Busy), "per-address cap");
        let t3 = checked(g.admit_at(ip("10.0.0.2"), true, now));
        let t4 = checked(g.admit_at(ip("10.0.0.3"), true, now));
        assert!(matches!(g.admit_at(ip("10.0.0.4"), true, now), Admit::Busy), "total cap while every slot is fresh");
        assert_eq!(g.pending(), 4);
        drop((t1, t2, t3, t4));
        assert_eq!(g.pending(), 0);
        assert!(g.inner.lock().unwrap().pending.is_empty(), "idle sources are forgotten");
        checked(g.admit(a, true));
    }

    #[tokio::test]
    async fn a_full_gate_evicts_the_oldest_stale_handshake() {
        let g = Gate::new(2, 2);
        let t0 = Instant::now();
        let old = checked(g.admit_at(ip("10.0.0.1"), true, t0));
        let _young = checked(g.admit_at(ip("10.0.0.2"), true, t0 + EVICT_AFTER));
        let new = checked(g.admit_at(ip("10.0.0.3"), true, t0 + EVICT_AFTER));
        tokio::time::timeout(Duration::from_secs(1), old.evicted()).await.expect("the evicted one hears it");
        assert_eq!(g.pending(), 2);
        drop(old); // freeing an evicted slot again changes nothing
        assert_eq!(g.pending(), 2);
        assert!(matches!(g.admit_at(ip("10.0.0.4"), true, t0 + EVICT_AFTER), Admit::Busy), "the others are too fresh");
        drop(new);
        assert_eq!(g.pending(), 1);
    }

    #[test]
    fn a_flooding_address_gives_way_before_a_lone_client() {
        let g = Gate::new(4, 3);
        let t0 = Instant::now();
        let lone = checked(g.admit_at(ip("10.0.0.9"), true, t0));
        let flood: Vec<_> = (0..3).map(|i| g.admit_at(ip("10.0.0.1"), true, t0 + Duration::from_millis(i))).collect();
        assert!(flood.iter().all(|a| matches!(a, Admit::Check(_))));
        let later = t0 + EVICT_AFTER + Duration::from_millis(10);
        let _new = checked(g.admit_at(ip("10.0.0.2"), true, later));
        let inner = g.inner.lock().unwrap();
        assert!(inner.slots.values().any(|s| s.key == Some(Source::of(ip("10.0.0.9")))), "the lone client, though oldest, keeps its slot");
        assert_eq!(inner.pending_of(&Some(Source::of(ip("10.0.0.1")))), 2);
        drop(inner);
        drop(lone);
    }

    #[test]
    fn a_banned_source_has_one_token_checked_a_second() {
        let g = Gate::default();
        let (a, b) = (ip("192.0.2.7"), ip("192.0.2.8"));
        let now = Instant::now();
        let src = Source::of(a);
        for i in 0..MAX_FAILS {
            assert_eq!(g.fail_at(src, now), i + 1 == MAX_FAILS);
        }
        assert!(g.banned(a));
        assert!(matches!(g.admit_at(a, true, now), Admit::Busy), "the failure that banned it was this second's check");
        checked(g.admit_at(b, true, now));
        // A second later one connection is checked (the right token gets in),
        // the next one that second is busy.
        let next = now + BANNED_CHECK_EVERY;
        let t = checked(g.admit_at(a, true, next));
        assert!(matches!(g.admit_at(a, true, next), Admit::Busy));
        t.passed();
        assert!(g.banned(a), "a client that got in does not lift the ban of the others");
        // Failures while banned add nothing; the ban ends.
        assert!(!g.fail_at(src, next));
        checked(g.admit_at(a, true, now + BAN + Duration::from_secs(1)));
    }

    #[test]
    fn failures_age_out_of_the_window() {
        let g = Gate::default();
        let a = Source::of(ip("2001:db8::1"));
        let t0 = Instant::now();
        for _ in 0..MAX_FAILS - 1 {
            assert!(!g.fail_at(a, t0));
        }
        // A new window: the count starts again.
        let later = t0 + FAIL_WINDOW + Duration::from_secs(1);
        for _ in 0..MAX_FAILS - 1 {
            assert!(!g.fail_at(a, later));
        }
        assert!(!g.banned(ip("2001:db8::1")));
    }

    #[test]
    fn ticket_outcomes_free_the_slot() {
        let g = Gate::new(2, 2);
        let a = ip("127.0.0.1");
        let t = checked(g.admit(a, true));
        assert!(!t.failed());
        let t = checked(g.admit(a, true));
        t.passed();
        assert_eq!(g.pending(), 0);
        assert_eq!(g.inner.lock().unwrap().fails[&Source::of(a)].count, 1, "the failure is remembered for the window");
    }

    /// P1-A: one wrong token from each of more addresses than the gate
    /// remembers must not lock anyone out: a new client still gets checked.
    #[test]
    fn a_flood_from_more_addresses_than_remembered_keeps_new_clients_in() {
        let g = Gate::default();
        let now = Instant::now();
        let n = MAX_TRACKED as u32 + 500;
        for i in 0..n {
            let a = IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 + i));
            let t = checked(g.admit_at(a, true, now));
            assert!(!t.failed());
        }
        let inner = g.inner.lock().unwrap();
        assert_eq!(inner.fails.len(), MAX_TRACKED, "bounded");
        assert_eq!(inner.fail_order.len(), MAX_TRACKED);
        assert!(inner.bans.is_empty());
        drop(inner);
        assert_eq!(g.pending(), 0);
        for a in ["198.51.100.1", "10.0.0.0", "2001:db8:5::1"] {
            checked(g.admit_at(ip(a), true, now));
        }
        // The newest records are the ones kept.
        let last = Source::of(IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 + n - 1)));
        assert!(g.inner.lock().unwrap().fails.contains_key(&last));
    }

    #[test]
    fn ipv6_counts_and_bans_by_64() {
        let g = Gate::new(64, 3);
        let now = Instant::now();
        let held: Vec<_> = (1..=3).map(|i| checked(g.admit_at(ip(&format!("2001:db8:1:2::{i}")), true, now))).collect();
        assert!(matches!(g.admit_at(ip("2001:db8:1:2:ffff::9"), true, now), Admit::Busy), "same /64");
        checked(g.admit_at(ip("2001:db8:1:3::1"), true, now));
        drop(held);
        for i in 0..MAX_FAILS {
            g.fail_at(Source::of(ip(&format!("2001:db8:1:2::{}", 100 + i))), now);
        }
        assert!(g.banned(ip("2001:db8:1:2::abcd")), "one ban for the /64");
        assert!(!g.banned(ip("2001:db8:1:3::1")));
        // IPv4-mapped IPv6 is the IPv4 address.
        assert_eq!(Source::of(ip("::ffff:192.0.2.1")), Source::of(ip("192.0.2.1")));
        assert_eq!(Source::of(ip("2001:db8:1:2::1")).to_string(), "2001:db8:1:2::/64");
    }

    #[test]
    fn bans_are_bounded_and_the_soonest_to_end_gives_way() {
        let g = Gate::default();
        let t0 = Instant::now();
        for i in 0..MAX_BANS as u32 + 10 {
            let src = Source::V4(0x0b00_0000 + i);
            let at = t0 + Duration::from_millis(u64::from(i));
            for _ in 0..MAX_FAILS {
                g.fail_at(src, at);
            }
        }
        let inner = g.inner.lock().unwrap();
        assert_eq!(inner.bans.len(), MAX_BANS);
        assert!(!inner.bans.contains_key(&Source::V4(0x0b00_0000)), "the first ban gave way");
        assert!(inner.bans.contains_key(&Source::V4(0x0b00_0000 + MAX_BANS as u32 + 9)));
        assert!(inner.fails.is_empty(), "a ban takes the place of its failures");
    }

    /// P2-B: an unvalidated QUIC address is not counted against the address
    /// it claims, and is asked to validate under pressure or when it claims a
    /// banned source.
    #[test]
    fn unvalidated_quic_addresses_are_not_counted_against_the_address() {
        let g = Gate::new(8, 2);
        let now = Instant::now();
        let victim = ip("192.0.2.50");
        // A spoofer claims the victim's address: shares the unvalidated bucket.
        let spoofed: Vec<_> = (0..2).map(|_| checked(g.admit_at(victim, false, now))).collect();
        // The victim itself, validated, still has its own two slots.
        let v1 = checked(g.admit_at(victim, true, now));
        let _v2 = checked(g.admit_at(victim, true, now));
        assert!(matches!(g.admit_at(victim, true, now), Admit::Busy));
        // Under pressure (a quarter of the slots), unvalidated ones validate first.
        assert!(matches!(g.admit_at(ip("192.0.2.51"), false, now), Admit::Validate));
        drop(spoofed);
        drop(v1);
        // A banned source must validate before it gets anything, even a refusal.
        let g = Gate::new(8, 2);
        for _ in 0..MAX_FAILS {
            g.fail_at(Source::of(victim), now);
        }
        assert!(matches!(g.admit_at(victim, false, now + BANNED_CHECK_EVERY), Admit::Validate));
        assert!(g.inner.lock().unwrap().bans[&Source::of(victim)].checked == now, "no check spent on an unproven address");
        checked(g.admit_at(victim, true, now + BANNED_CHECK_EVERY));
    }
}
