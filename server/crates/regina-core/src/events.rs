//! The event stream (COMPAT E1, E2, W13): one sequence per core process,
//! filtered per subscriber, with heartbeats and `missed` on overflow.

use crate::conn::{BoxRead, BoxWrite, Chan, Conn};
use crate::outbox::Outbox;
use bytes::Bytes;
use regina_proto::frame;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

const PLAIN_LIMIT: usize = 1024;
const FRAMED_LIMIT: usize = 4 << 20;

#[derive(Default, Clone, Debug)]
pub struct Filter {
    pub terminal: Option<String>,
    pub children_of: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub docs: Option<Vec<String>>,
    /// A peer core: only this core's own terminals, no core events.
    pub peer: bool,
}

impl Filter {
    pub fn unfiltered(&self) -> bool {
        self.terminal.is_none() && self.children_of.is_none() && self.labels.is_empty() && self.docs.is_none()
    }

    fn terminal_filters(&self) -> bool {
        self.terminal.is_some() || self.children_of.is_some() || !self.labels.is_empty()
    }

    /// Whether a terminal with this address, parent and labels passes.
    pub fn matches(&self, addr: &str, parent: Option<&str>, labels: &BTreeMap<String, String>) -> bool {
        if self.peer && addr.contains('/') {
            return false;
        }
        if self.docs.is_some() && !self.terminal_filters() {
            return false;
        }
        if let Some(t) = &self.terminal
            && t != addr
        {
            return false;
        }
        if let Some(p) = &self.children_of
            && parent != Some(p.as_str())
        {
            return false;
        }
        self.labels.iter().all(|(k, v)| labels.get(k) == Some(v))
    }

    pub fn matches_doc(&self, name: &str) -> bool {
        if self.terminal_filters() {
            return false;
        }
        match &self.docs {
            None => true,
            Some(list) => list.iter().any(|d| match d.strip_suffix('*') {
                Some(prefix) => name.starts_with(prefix),
                None => d == name,
            }),
        }
    }
}

/// What an event is about, for filtering.
pub enum Subject<'a> {
    Terminal { addr: &'a str, parent: Option<&'a str>, labels: &'a BTreeMap<String, String> },
    Doc(&'a str),
    /// Forwards and other core-wide events: unfiltered, non-peer subscribers only.
    Core,
}

pub struct Sub {
    pub filter: Filter,
    q: Mutex<SubQ>,
    wake: Notify,
    /// Framed: the channel and its outbox.
    framed: Option<(Weak<Conn>, u32)>,
    out: Mutex<Outbox>,
    core: Weak<crate::core::Core>,
}

#[derive(Default)]
struct SubQ {
    lines: VecDeque<Bytes>,
    missed: bool,
    closed: bool,
}

/// An in-process observer of every event (the Telegram bridge): called
/// before the event goes out, must not block or take a terminal's lock.
pub type Tap = Box<dyn Fn(&str, Option<&str>, &Value) + Send + Sync>;

#[derive(Default)]
pub struct Events {
    inner: Mutex<(u64, Vec<Weak<Sub>>)>,
    taps: Mutex<Vec<Arc<Tap>>>,
}

pub fn event_line(seq: u64, ty: &str, terminal: Option<&str>, data: &Value) -> Value {
    let mut p = json!({"seq": seq, "type": ty, "data": data});
    if let Some(t) = terminal {
        p["terminal"] = json!(t);
    }
    json!({"jsonrpc": "2.0", "method": "event", "params": p})
}

impl Events {
    pub fn seq(&self) -> u64 {
        self.inner.lock().unwrap().0
    }

    /// Sets / registers an in-process observer.
    pub fn set_tap(&self, tap: Tap) {
        self.taps.lock().unwrap().push(Arc::new(tap));
    }

    /// Emits one event to every subscriber it concerns.
    pub fn emit(&self, ty: &str, terminal: Option<&str>, subject: Subject, data: Value, record: Option<&Value>) {
        let taps: Vec<Arc<Tap>> = self.taps.lock().unwrap().clone();
        for tap in &taps {
            tap(ty, terminal, &data);
        }
        let mut g = self.inner.lock().unwrap();
        g.0 += 1;
        let seq = g.0;
        let mut line: Option<Bytes> = None;
        g.1.retain(|w| w.strong_count() > 0);
        for s in g.1.iter().filter_map(Weak::upgrade) {
            let pass = match &subject {
                Subject::Terminal { addr, parent, labels } => {
                    let pass = s.filter.matches(addr, *parent, labels);
                    if pass && ty == "labels" && !s.filter.labels.is_empty() && record.is_some() {
                        // Newly matching a label filter: the whole record comes along.
                        let mut d = data.clone();
                        d["record"] = record.cloned().unwrap();
                        s.push(Bytes::from(line_bytes(&event_line(seq, ty, terminal, &d))));
                        continue;
                    }
                    pass
                }
                Subject::Doc(name) => !s.filter.peer && s.filter.matches_doc(name),
                Subject::Core => !s.filter.peer && s.filter.unfiltered(),
            };
            if pass {
                let l = line.get_or_insert_with(|| Bytes::from(line_bytes(&event_line(seq, ty, terminal, &data))));
                s.push(l.clone());
            }
        }
    }

    /// Tells the subscribers `pick` selects that they missed events (a fresh snapshot follows).
    pub fn missed_where(&self, pick: impl Fn(&Filter) -> bool) {
        let subs: Vec<Arc<Sub>> = self.inner.lock().unwrap().1.iter().filter_map(Weak::upgrade).collect();
        for s in subs {
            if pick(&s.filter) {
                s.missed();
            }
        }
    }

    /// Registers a subscriber; returns it and the sequence number its snapshot starts at.
    pub fn subscribe(&self, core: &Arc<crate::core::Core>, filter: Filter, framed: Option<(Weak<Conn>, u32)>) -> (Arc<Sub>, u64) {
        let s = Arc::new(Sub {
            filter,
            q: Mutex::new(SubQ::default()),
            wake: Notify::new(),
            framed,
            out: Mutex::new(Outbox { paused: true, ..Default::default() }),
            core: Arc::downgrade(core),
        });
        let mut g = self.inner.lock().unwrap();
        g.1.push(Arc::downgrade(&s));
        (s, g.0)
    }
}

fn line_bytes(v: &Value) -> Vec<u8> {
    let mut b = serde_json::to_vec(v).unwrap();
    b.push(b'\n');
    b
}

impl Sub {
    fn push(&self, line: Bytes) {
        if let Some((conn, _)) = &self.framed {
            let mut o = self.out.lock().unwrap();
            if o.queued + line.len() > FRAMED_LIMIT {
                o.drop_backlog_lines();
                drop(o);
                self.send_missed();
                return;
            }
            o.push_data(line);
            drop(o);
            if let Some(c) = conn.upgrade() {
                c.wake.notify_one();
            }
            return;
        }
        let mut q = self.q.lock().unwrap();
        if q.lines.len() >= PLAIN_LIMIT {
            q.lines.clear();
            q.missed = true;
        } else {
            q.lines.push_back(line);
        }
        drop(q);
        self.wake.notify_one();
    }

    fn missed_line(&self) -> Option<Bytes> {
        let core = self.core.upgrade()?;
        let seq = core.events.seq();
        let terminals = core.snapshot(&self.filter);
        Some(Bytes::from(line_bytes(&json!({"jsonrpc": "2.0", "method": "missed", "params": {"seq": seq, "terminals": terminals}}))))
    }

    fn send_missed(&self) {
        if let Some(l) = self.missed_line() {
            let mut o = self.out.lock().unwrap();
            o.push_data(l);
        }
    }

    /// The machine's subscription restarted or fell behind: tell this one too.
    pub fn missed(&self) {
        if self.framed.is_some() {
            self.send_missed();
            if let Some((c, _)) = &self.framed
                && let Some(c) = c.upgrade()
            {
                c.wake.notify_one();
            }
        } else {
            let mut q = self.q.lock().unwrap();
            q.lines.clear();
            q.missed = true;
            drop(q);
            self.wake.notify_one();
        }
    }

    /// Starts delivery on a framed channel (after the subscribe reply).
    pub fn start_framed(self: &Arc<Self>) {
        self.out.lock().unwrap().paused = false;
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            let period = heartbeat();
            loop {
                tokio::time::sleep(period).await;
                let Some(s) = me.upgrade() else { return };
                let Some(core) = s.core.upgrade() else { return };
                let Some((c, _)) = &s.framed else { return };
                let Some(conn) = c.upgrade() else { return };
                if conn.closed.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                let mut o = s.out.lock().unwrap();
                if o.closing {
                    return;
                }
                if o.q.is_empty() {
                    o.push_data(Bytes::from(line_bytes(&heartbeat_line(core.events.seq()))));
                    drop(o);
                    conn.wake.notify_one();
                }
            }
        });
    }
}

fn heartbeat() -> Duration {
    Duration::from_millis(std::env::var("REGINA_HEARTBEAT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(15_000).max(10))
}

fn heartbeat_line(seq: u64) -> Value {
    json!({"jsonrpc": "2.0", "method": "heartbeat", "params": {"seq": seq}})
}

impl Outbox {
    /// Cuts the unsent backlog at a line boundary (whole lines only are queued).
    pub fn drop_backlog_lines(&mut self) {
        self.q.clear();
        self.queued = 0;
    }
}

impl Chan for Sub {
    fn outbox(&self) -> &Mutex<Outbox> {
        &self.out
    }
    fn incoming(&self, kind: u8, payload: &[u8]) {
        match kind {
            frame::CREDIT => {
                if let Some(n) = frame::u32_at(payload, 0) {
                    self.out.lock().unwrap().add_credit(n);
                }
            }
            frame::CLOSE => {
                self.out.lock().unwrap().close(Vec::new());
                self.q.lock().unwrap().closed = true;
            }
            _ => {}
        }
        if let Some((c, _)) = &self.framed
            && let Some(c) = c.upgrade()
        {
            c.wake.notify_one();
        }
    }
    fn gone(&self) {
        self.q.lock().unwrap().closed = true;
        if let Some(core) = self.core.upgrade()
            && let Some((c, _)) = &self.framed
            && let Some(c) = c.upgrade()
        {
            c.subscriptions.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            let _ = core;
        }
    }
}

/// A plain-mode subscription: the connection becomes a one-way stream of
/// notification lines; further input is read and ignored.
pub async fn plain_stream(sub: Arc<Sub>, mut read: BoxRead, mut write: BoxWrite, _rest: Vec<u8>) {
    let period = heartbeat();
    let reader = tokio::spawn(async move {
        let mut b = vec![0u8; 4096];
        while let Ok(n) = read.read(&mut b).await {
            if n == 0 {
                break;
            }
        }
    });
    let mut idle = tokio::time::Instant::now() + period;
    loop {
        let (lines, missed) = {
            let mut q = sub.q.lock().unwrap();
            (q.lines.drain(..).collect::<Vec<_>>(), std::mem::take(&mut q.missed))
        };
        let mut out = Vec::new();
        if missed && let Some(l) = sub.missed_line() {
            out.extend_from_slice(&l);
        }
        for l in &lines {
            out.extend_from_slice(l);
        }
        if !out.is_empty() {
            let w = tokio::time::timeout(Duration::from_secs(30), async {
                write.write_all(&out).await?;
                write.flush().await
            })
            .await;
            if !matches!(w, Ok(Ok(()))) {
                break;
            }
            idle = tokio::time::Instant::now() + period;
            continue;
        }
        if reader.is_finished() {
            break;
        }
        tokio::select! {
            _ = sub.wake.notified() => {}
            _ = tokio::time::sleep_until(idle) => {
                let Some(core) = sub.core.upgrade() else { break };
                let l = line_bytes(&heartbeat_line(core.events.seq()));
                if write.write_all(&l).await.is_err() || write.flush().await.is_err() {
                    break;
                }
                idle = tokio::time::Instant::now() + period;
            }
        }
    }
    reader.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters() {
        let l = BTreeMap::from([("role".to_string(), "x".to_string())]);
        let f = Filter { terminal: Some("t1".into()), ..Default::default() };
        assert!(f.matches("t1", None, &l));
        assert!(!f.matches("t2", None, &l));
        assert!(!f.matches_doc("d"));
        let f = Filter { docs: Some(vec!["app-*".into()]), ..Default::default() };
        assert!(!f.matches("t1", None, &l), "naming only documents: no terminals");
        assert!(f.matches_doc("app-layout") && !f.matches_doc("other"));
        let f = Filter { labels: BTreeMap::from([("role".into(), "y".into())]), ..Default::default() };
        assert!(!f.matches("t1", None, &l));
        let f = Filter { peer: true, ..Default::default() };
        assert!(!f.matches("box/t1", None, &l) && f.matches("t1", None, &l));
    }
}
