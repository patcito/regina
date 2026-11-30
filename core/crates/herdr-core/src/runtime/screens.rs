//! One parsed screen per live terminal, in memory or parked on disk. A
//! parked terminal costs a file and the fd the holder already watches: its
//! emulator is gone until the program prints again. Reading it (a probe for
//! its modes, a viewer's first paint, `rgn read`) decodes what is needed from
//! the file and drops it; only `get_mut` brings it back for good.

use crate::park::Vault;
use ghostty_vt::{Facts, Terminal as Screen};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

pub struct Parked {
    facts: Facts,
    path: PathBuf,
    size: (u16, u16),
    pub bytes: u64,
}

/// A screen to look at: the live one, or decoded from its parked file and dropped after.
pub enum ScreenRef<'a> {
    Live(&'a Screen),
    Decoded(Box<Screen>),
}

impl std::ops::Deref for ScreenRef<'_> {
    type Target = Screen;
    fn deref(&self) -> &Screen {
        match self {
            ScreenRef::Live(s) => s,
            ScreenRef::Decoded(s) => s,
        }
    }
}

#[derive(Default)]
pub struct Screens {
    live: HashMap<u32, Screen>,
    parked: HashMap<u32, Parked>,
    /// Since when each live screen has been in memory (new or unparked).
    since: HashMap<u32, Instant>,
    /// Unparked from a file that would not open: a blank screen stands in.
    damaged: HashSet<u32>,
    /// Counts changes to each live screen, so a park sealed outside the lock
    /// only lands if nothing touched the screen meanwhile.
    changes: HashMap<u32, u64>,
    // Kept terminals can replace their screen under the same ID while a job
    // is sealing. Replacements must never reuse the old screen's version.
    next_change: u64,
    vault: Arc<Vault>,
    dir: Option<PathBuf>,
}

/// A park in progress: the encoded snapshot, sealed to disk without the state lock.
pub struct ParkJob {
    id: u32,
    change: u64,
    raw: Vec<u8>,
    facts: Facts,
    size: (u16, u16),
    path: PathBuf,
    vault: Arc<Vault>,
}

impl ParkJob {
    /// Compresses, encrypts and writes it: the slow part, done off the lock.
    pub fn seal(&self) -> io::Result<u64> {
        self.vault.seal(&self.path, |w| w.write_all(&self.raw))
    }

    pub fn discard(self) {
        let _ = std::fs::remove_file(self.path);
    }
}

impl Screens {
    /// Where parked files go. Anything already there belongs to a core that
    /// is gone (its key with it): removed.
    pub fn set_dir(&mut self, dir: PathBuf) {
        let _ = std::fs::remove_dir_all(&dir);
        self.dir = Some(dir);
    }

    pub fn contains_key(&self, id: &u32) -> bool {
        self.live.contains_key(id) || self.parked.contains_key(id)
    }

    pub fn is_parked(&self, id: u32) -> bool {
        self.parked.contains_key(&id)
    }

    pub fn parked(&self) -> impl Iterator<Item = (&u32, &Parked)> {
        self.parked.iter()
    }

    /// A parked screen decoded without history, to change and drop.
    pub fn probe(&self, id: u32) -> Option<Screen> {
        self.decode(id, Some(0)).ok()
    }

    /// New facts for a parked screen (a viewer's colors), applied when it comes back.
    pub fn set_facts(&mut self, id: u32, facts: Facts) {
        if let Some(p) = self.parked.get_mut(&id) {
            p.facts = facts;
        }
    }

    /// What a parked screen was told (colors, cell size), to compare a viewer's against.
    pub fn facts(&self, id: u32) -> Option<&Facts> {
        self.parked.get(&id).map(|p| &p.facts)
    }

    /// The live screen only: never touches disk.
    pub fn live(&self, id: &u32) -> Option<&Screen> {
        self.live.get(id)
    }

    /// The screen with its modes, cursor and visible rows (a parked one without history).
    pub fn get(&self, id: &u32) -> Option<ScreenRef<'_>> {
        self.view(*id, Some(0))
    }

    /// The screen with at least `history` rows of scrollback (`None`: all of it).
    pub fn view(&self, id: u32, history: Option<u64>) -> Option<ScreenRef<'_>> {
        if let Some(s) = self.live.get(&id) {
            return Some(ScreenRef::Live(s));
        }
        let p = self.parked.get(&id)?;
        // A file gone or damaged reads as a blank screen of its size, never as no screen:
        // the terminal is still live. Its next output unparks it and says it is inexact.
        let screen = self.decode(id, history).unwrap_or_else(|_| Screen::with_facts(p.size.0, p.size.1, &p.facts));
        Some(ScreenRef::Decoded(Box::new(screen)))
    }

    fn decode(&self, id: u32, history: Option<u64>) -> io::Result<Screen> {
        let p = self.parked.get(&id).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let mut src = io::BufReader::with_capacity(crate::park::CHUNK, self.vault.open(&p.path)?);
        Screen::decode_from(&mut src, &p.facts, history).ok_or_else(|| io::Error::other("snapshot does not decode"))
    }

    /// The screen to change; a parked one is brought back first.
    pub fn get_mut(&mut self, id: &u32) -> Option<&mut Screen> {
        self.unpark(*id);
        let screen = self.live.get_mut(id)?;
        self.next_change += 1;
        self.changes.insert(*id, self.next_change);
        Some(screen)
    }

    pub fn insert(&mut self, id: u32, screen: Screen) {
        self.forget(id);
        self.changed(id);
        self.since.insert(id, Instant::now());
        self.live.insert(id, screen);
    }

    pub fn remove(&mut self, id: &u32) -> Option<Screen> {
        self.unpark(*id);
        self.changes.remove(id);
        self.since.remove(id);
        self.damaged.remove(id);
        self.live.remove(id)
    }

    /// Live screens (parked ones stay on disk).
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&u32, &mut Screen)> {
        self.next_change += 1;
        for version in self.changes.values_mut() {
            *version = self.next_change;
        }
        self.live.iter_mut()
    }

    pub fn since(&self, id: u32) -> Option<Instant> {
        self.since.get(&id).copied()
    }

    /// Moves a live screen to disk and frees it, all at once. On any failure it stays live.
    pub fn park(&mut self, id: u32) -> io::Result<u64> {
        let job = self.begin_park(id)?;
        let bytes = job.seal()?;
        self.finish_park(job, bytes);
        Ok(bytes)
    }

    /// Encodes a live screen for parking; it stays live until `finish_park`.
    pub fn begin_park(&self, id: u32) -> io::Result<ParkJob> {
        let dir = self.dir.clone().ok_or_else(|| io::Error::other("no place to park"))?;
        let screen = self.live.get(&id).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        crate::platform::private_dir(&dir)?;
        let mut raw = Vec::new();
        screen.encode_to(&mut raw)?;
        Ok(ParkJob {
            id,
            change: self.changes.get(&id).copied().unwrap_or(0),
            raw,
            facts: screen.facts(),
            size: screen.size(),
            path: dir.join(format!("{}.park", crate::terminals::address(id))),
            vault: self.vault.clone(),
        })
    }

    /// Frees the screen a sealed job holds, unless it changed (or went) since
    /// `begin_park`: then the file is dropped and the screen stays live.
    pub fn finish_park(&mut self, job: ParkJob, bytes: u64) -> bool {
        let unchanged = self.live.contains_key(&job.id)
            && !self.parked.contains_key(&job.id)
            && self.changes.get(&job.id).copied().unwrap_or(0) == job.change;
        if !unchanged {
            job.discard();
            return false;
        }
        self.live.remove(&job.id);
        self.since.remove(&job.id);
        let ParkJob { facts, path, size, .. } = job;
        self.parked.insert(job.id, Parked { facts, path, size, bytes });
        true
    }

    fn changed(&mut self, id: u32) {
        self.next_change += 1;
        self.changes.insert(id, self.next_change);
    }

    /// Brings a parked screen back. `Some(false)`: its file would not open
    /// (it is noted as damaged and a blank screen of its size stands in).
    pub fn unpark(&mut self, id: u32) -> Option<bool> {
        if !self.parked.contains_key(&id) {
            return None;
        }
        let decoded = self.decode(id, None);
        let p = self.parked.remove(&id).expect("parked");
        let _ = std::fs::remove_file(&p.path);
        let ok = decoded.is_ok();
        let screen = decoded.unwrap_or_else(|e| {
            let _ = writeln!(io::stderr(), "core: cannot unpark {}: {e}", crate::terminals::address(id));
            self.damaged.insert(id);
            Screen::with_facts(p.size.0, p.size.1, &p.facts)
        });
        self.changed(id);
        self.since.insert(id, Instant::now());
        self.live.insert(id, screen);
        Some(ok)
    }

    /// Whether `id` came back blank since the last call.
    pub fn take_damaged(&mut self, id: u32) -> bool {
        self.damaged.remove(&id)
    }

    /// The plain snapshot of a parked screen, for the next core to restore.
    pub fn export(&self, id: u32, to: &std::path::Path) -> io::Result<()> {
        let p = self.parked.get(&id).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let tmp = to.with_extension("tmp");
        let mut file = crate::platform::open_state_temp(&tmp)?;
        io::copy(&mut self.vault.open(&p.path)?, &mut file)?;
        file.sync_all()?;
        std::fs::rename(tmp, to)
    }

    fn forget(&mut self, id: u32) {
        if let Some(p) = self.parked.remove(&id) {
            let _ = std::fs::remove_file(p.path);
        }
        self.damaged.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screens() -> (Screens, PathBuf) {
        let parent = crate::test_tmp();
        std::fs::create_dir_all(&parent).unwrap();
        let dir = parent.join(format!("hc-screens-{}", crate::platform::random_hex()));
        let mut s = Screens::default();
        s.set_dir(dir.clone());
        (s, dir)
    }

    fn full(lines: usize) -> Screen {
        let mut t = Screen::new(40, 5, 1 << 20);
        for i in 0..lines {
            t.write(format!("\x1b[1msecret token {i}\x1b[0m\r\n").as_bytes());
        }
        t.write(b"\x1b]2;title\x07\x1b[?2004h");
        t
    }

    #[test]
    fn parking_frees_the_screen_and_reading_it_does_not_bring_it_back() {
        let (mut s, dir) = screens();
        let t = full(500);
        let (text, rows, paint) = (t.plain_text(), t.screen_rows(), t.paint(20));
        s.insert(1, t);
        let bytes = s.park(1).unwrap();
        assert!(s.live(&1).is_none() && s.is_parked(1) && s.contains_key(&1));
        let file = std::fs::read(dir.join("t1.park")).unwrap();
        assert_eq!(file.len() as u64, bytes);
        assert!(!file.windows(6).any(|w| w == b"secret"), "encrypted on disk");
        assert_eq!(s.get(&1).unwrap().screen_rows(), rows);
        assert!(s.get(&1).unwrap().dec_mode(2004));
        assert_eq!(s.view(1, Some(20)).unwrap().paint(20), paint);
        assert_eq!(s.view(1, None).unwrap().plain_text(), text);
        assert!(s.is_parked(1), "looking never unparks");
        assert_eq!(s.unpark(1), Some(true));
        assert_eq!(s.live(&1).unwrap().plain_text(), text);
        assert!(!dir.join("t1.park").exists(), "unparked: the file is gone");
        assert_eq!(s.unpark(1), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_will_not_open_unparks_to_a_blank_screen_marked_damaged() {
        let (mut s, dir) = screens();
        s.insert(1, full(50));
        s.park(1).unwrap();
        let path = dir.join("t1.park");
        let file = std::fs::read(&path).unwrap();
        std::fs::write(&path, &file[..file.len() / 2]).unwrap(); // cut short, like a crash mid-write
        let blank = s.view(1, None).expect("a damaged parked screen still reads, blank");
        assert_eq!(blank.size(), (40, 5));
        assert!(!blank.plain_text().contains("secret"));
        drop(blank);
        assert_eq!(s.unpark(1), Some(false));
        assert!(s.take_damaged(1) && !s.take_damaged(1));
        let blank = s.live(&1).unwrap();
        assert_eq!(blank.size(), (40, 5));
        assert!(!blank.plain_text().contains("secret"));
        // The same with another core's key.
        s.park(1).unwrap();
        s.vault = std::sync::Arc::new(Vault::default());
        assert!(s.get_mut(&1).is_some());
        assert!(s.take_damaged(1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_parked_file_that_is_gone_reads_as_a_blank_screen_not_as_no_screen() {
        let (mut s, dir) = screens();
        s.insert(1, full(50));
        s.park(1).unwrap();
        std::fs::remove_file(dir.join("t1.park")).unwrap();
        // What key encoding and a first paint ask for: both used to find nothing and panic.
        assert!(!s.get(&1).unwrap().dec_mode(2004));
        assert_eq!(s.view(1, Some(100)).unwrap().screen_rows().len(), 5);
        assert!(s.contains_key(&1));
        assert_eq!(s.unpark(1), Some(false));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_park_sealed_off_the_lock_lands_only_if_the_screen_did_not_change() {
        let (mut s, dir) = screens();
        s.insert(1, full(50));
        let job = s.begin_park(1).unwrap();
        let bytes = job.seal().unwrap();
        s.get_mut(&1).unwrap().write(b"printed meanwhile");
        assert!(!s.finish_park(job, bytes), "it printed while sealing: stays live");
        assert!(s.live(&1).unwrap().plain_text().contains("printed meanwhile"));
        assert!(!dir.join("t1.park").exists(), "the stale file is dropped");
        let job = s.begin_park(1).unwrap();
        let bytes = job.seal().unwrap();
        assert!(s.finish_park(job, bytes));
        assert!(s.view(1, None).unwrap().plain_text().contains("printed meanwhile"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_park_for_a_replaced_kept_terminal_cannot_take_its_new_screen() {
        let (mut screens, dir) = screens();
        screens.insert(1, full(50));
        let job = screens.begin_park(1).unwrap();
        let bytes = job.seal().unwrap();

        screens.remove(&1);
        let mut replacement = Screen::new(40, 5, 1 << 20);
        replacement.write(b"replacement screen");
        screens.insert(1, replacement);

        assert!(!screens.finish_park(job, bytes));
        assert!(screens.live(&1).unwrap().plain_text().contains("replacement screen"));
        assert!(!dir.join("t1.park").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_park_that_cannot_write_keeps_the_screen_live() {
        let (mut s, dir) = screens();
        std::fs::write(&dir, b"not a folder").unwrap();
        s.insert(1, full(10));
        assert!(s.park(1).is_err());
        assert!(s.live(&1).is_some() && !s.is_parked(1));
        std::fs::remove_file(dir).unwrap();
    }
}
