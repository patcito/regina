//! Parking: a terminal whose program printed nothing for `park_after`
//! (config, default 60 s, 0 off) moves its screen to disk, sealed (see
//! `park.rs`), and frees it. The holder keeps watching its PTY. Only output
//! brings it back: typing, focus and viewers that come and go read what they
//! need from the file. A resize also brings it back (the screen reflows); a
//! viewer's new colors reach the program from a probe and wait in the file.

use super::{Core, State};
use crate::viewers::Display;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

impl Core {
    /// The screen text of a live or finished terminal. A parked screen is read
    /// from its file and stays parked.
    pub fn screen_text(&self, st: &State, id: u32) -> Option<String> {
        match st.screens.view(id, None) {
            Some(screen) => Some(screen.plain_text()),
            None => std::fs::read(self.snapshot_path(id))
                .ok()
                .and_then(|bytes| ghostty_vt::Terminal::restore(&bytes, self.history_bytes()))
                .map(|s| s.plain_text()),
        }
    }

    /// Parks quiet terminals, one per lock so typing elsewhere never waits on a batch.
    pub async fn park_when_idle(self: Arc<Self>) {
        loop {
            let after = self.settings().park_after();
            let tick = after
                .map_or(Duration::from_secs(5), |a| (a / 4).clamp(Duration::from_millis(20), Duration::from_secs(5)));
            tokio::time::sleep(tick).await;
            let Some(after) = after else { continue };
            let due: Vec<u32> = {
                let st = self.lock();
                let now = Instant::now();
                st.reg.terminals.keys().copied().filter(|&id| parkable(&st, id, after, now)).collect()
            };
            for id in due {
                // Under the lock only to encode (libghostty's part); compressing,
                // sealing and writing run off it, and the runtime gets a turn between
                // terminals, so a batch never holds up typing or output elsewhere.
                let job = {
                    let st = self.lock();
                    if !parkable(&st, id, after, Instant::now()) {
                        continue;
                    }
                    st.screens.begin_park(id)
                };
                let sealed = match job {
                    Ok(mut job) => seal_on_worker(move || {
                        let sealed = job.seal();
                        (job, sealed)
                    }).await,
                    Err(e) => Err(e),
                };
                match sealed {
                    Ok((job, Ok(bytes))) => {
                        let mut st = self.lock();
                        if parkable(&st, id, after, Instant::now()) {
                            st.screens.finish_park(job, bytes);
                        } else {
                            job.discard();
                        }
                    }
                    Ok((_, Err(e))) | Err(e) => {
                        let _ = writeln!(std::io::stderr(), "core: cannot park {}: {e}", crate::terminals::address(id));
                    }
                }
                tokio::task::yield_now().await;
            }
        }
    }

    /// Brings a parked screen back before something changes it. A file that
    /// would not open leaves a blank screen, and the terminal says it is inexact.
    pub(crate) fn unpark(&self, st: &mut State, id: u32) {
        if st.screens.unpark(id) == Some(false)
            && let Some(t) = st.reg.terminals.get_mut(&id)
        {
            t.screen = "inexact".into();
            self.save_soon();
        }
    }

    /// A viewer takes the size of a parked terminal. A new size brings it
    /// back (the screen reflows). New colors or cell size do not: the program
    /// hears of them from a probe (mode 2031), and the file keeps them for later.
    pub(crate) fn unpark_for(&self, st: &mut State, id: u32, size: (u16, u16), display: Option<&Display>) {
        let Some(before) = st.screens.facts(id).cloned() else { return };
        let rec = &st.reg.terminals[&id];
        if (rec.cols, rec.rows) != size && size.0 != 0 && size.1 != 0 {
            return self.unpark(st, id);
        }
        let Some(display) = display else { return };
        let mut check = ghostty_vt::Terminal::with_facts(1, 1, &before);
        display.apply(&mut check);
        if check.facts() == before {
            return;
        }
        let Some(mut probe) = st.screens.probe(id) else {
            return self.unpark(st, id);
        };
        display.apply(&mut probe);
        st.screens.set_facts(id, probe.facts());
        let replies = crate::viewers::ordered_replies(st.gates.entry(id).or_default(), &probe.take_responses());
        if let Some(link) = st.link(id) {
            link.input(id, &replies);
        }
    }
}

/// Compression and filesystem writes must not run on the daemon's executor.
async fn seal_on_worker<T: Send + 'static>(
    seal: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<T> {
    tokio::task::spawn_blocking(seal).await.map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    #[tokio::test(flavor = "current_thread")]
    async fn sealing_runs_off_the_daemon_executor() {
        let executor = std::thread::current().id();
        let worker = super::seal_on_worker(|| std::thread::current().id()).await.unwrap();
        assert_ne!(worker, executor);
    }
}

/// Whether terminal `id` may park now: running, quiet for `after`, and
/// nothing in flight that lives outside its screen (a reply or image wait,
/// a half-received sequence, a read scrolling it, a viewer owed a paint).
pub(crate) fn parkable(st: &State, id: u32, after: Duration, now: Instant) -> bool {
    let screen_ok = if let Some(screen) = st.screens.live(&id) {
        // Kitty images are not part of a snapshot.
        screen.pending_responses() == 0 && !screen.memory().1
    } else if st.screens.is_raw(id) {
        true
    } else {
        return false;
    };
    let quiet = [st.last_output.get(&id).copied(), st.screens.since(id)].into_iter().flatten().max();
    screen_ok
        && st.reg.terminals.get(&id).is_some_and(|t| t.is_live() && t.pid.is_some())
        && quiet.is_some_and(|t| now.saturating_duration_since(t) >= after)
        && !st.stopping
        && st.link(id).is_some()
        && !st.stitching.contains(&id)
        && !st.image_deadlines.contains_key(&id)
        && !st.pending.contains_key(&id)
        && !st.killing.contains(&id)
        && st.relays.get(&id).is_none_or(|r| r.settled())
        && st.viewers.get(&id).into_iter().flatten().all(|v| v.settled())
}
