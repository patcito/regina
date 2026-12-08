//! The phone's file browser ([`crate::file_browser`], docs/file-manager.md): the folders and files
//! of the machine a terminal runs on. A folder is listed a page at a time with `file.list` and a file
//! read a piece at a time with `file.read_bytes`, on the terminal's host (with `on` for a
//! `machine/tN` terminal). The data crate asks for what the screen shows; this keeps what came back
//! and sends the next call when the screen wants more. Nothing here runs while the browser is shut:
//! the calls are made only from the browser's own sources, never on a key.

use super::*;
use crate::file_browser::{self as fb, Entry, Page};

/// Folders and files kept at most (the oldest go first): the browser's back and forth stays instant,
/// and a long walk keeps no more than this in memory.
const KEEP_LISTS: usize = 24;
const KEEP_VIEWS: usize = 2;

/// A folder as far as it is listed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// The folder as the core resolved it ("" until its first page).
    pub path: String,
    pub entries: Vec<Entry>,
    /// Pages read so far, and whether more follow.
    pub pages: usize,
    pub more: bool,
    pub total: u64,
    pub truncated: bool,
    /// A page is being read.
    pub loading: bool,
    /// Why the last call failed (already in words for the person), "" when it did not.
    pub error: String,
    cursor: Option<String>,
    generation: u64,
    used: u64,
}

/// A file as far as it is read for the viewer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Viewing {
    pub bytes: Vec<u8>,
    /// The file's size, from its first piece.
    pub size: u64,
    pub eof: bool,
    pub loading: bool,
    pub error: String,
    generation: u64,
    used: u64,
}

#[derive(Clone, Debug)]
enum Call {
    List { key: String, dir: String, generation: u64 },
    Read { key: String, path: String, generation: u64 },
}

#[derive(Clone, Debug, Default)]
pub(super) struct FileBrowser {
    lists: BTreeMap<(String, String), Listing>,
    views: BTreeMap<(String, String), Viewing>,
    calls: BTreeMap<(HostId, u64), Call>,
    clock: u64,
}

impl FileBrowser {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn trim(&mut self) {
        while self.lists.len() > KEEP_LISTS {
            let oldest = self.lists.iter().filter(|(_, l)| !l.loading).min_by_key(|(_, l)| l.used).map(|(k, _)| k.clone());
            let Some(k) = oldest else { break };
            self.lists.remove(&k);
        }
        while self.views.len() > KEEP_VIEWS {
            let oldest = self.views.iter().filter(|(_, v)| !v.loading).min_by_key(|(_, v)| v.used).map(|(k, _)| k.clone());
            let Some(k) = oldest else { break };
            self.views.remove(&k);
        }
    }
}

impl AppCore {
    /// The core of `key`'s terminal and the machine (`on`) its files are on; an error in words when it
    /// cannot list folders.
    fn files_target(&self, key: &str) -> Result<(TerminalKey, Option<String>), String> {
        let k = TerminalKey::decode(key).ok_or("No such terminal.")?;
        let offered = self.backend().server_info(&k.host).map(|s| s.features.iter().any(|f| f == fb::FEATURE));
        match offered {
            None => Err("Not connected to the host.".into()),
            Some(false) => Err(fb::explain("unknown method file.list")),
            Some(true) => {
                let machine = crate::transfer::machine_of(&k.terminal).map(str::to_string);
                Ok((k, machine))
            }
        }
    }

    /// Whether `key`'s host can list folders (its core lists `file_list`).
    pub fn files_offered(&self, key: &str) -> bool {
        self.files_target(key).is_ok()
    }

    /// `dir` of the machine `key`'s terminal runs on, with `pages` pages read (more are asked for as
    /// `pages` grows). A new `generation` reads it again from its first page (pull to refresh).
    pub fn files_list(&mut self, key: &str, dir: &str, pages: usize, generation: u64) -> Listing {
        let used = self.file_browser.tick();
        let at = (key.to_string(), dir.to_string());
        let fresh = self.file_browser.lists.get(&at).is_none_or(|l| l.generation != generation);
        if fresh {
            self.file_browser.lists.insert(at.clone(), Listing { generation, more: true, ..Default::default() });
        }
        let want = {
            let l = self.file_browser.lists.get_mut(&at).expect("inserted");
            l.used = used;
            !l.loading && l.error.is_empty() && l.more && (l.pages == 0 || l.pages < pages.max(1))
        };
        if want {
            if !fb::sendable(dir) {
                let l = self.file_browser.lists.get_mut(&at).expect("inserted");
                l.error = "This is not a path Regina can open.".into();
                l.more = false;
            } else {
                let cursor = self.file_browser.lists[&at].cursor.clone();
                let sent = self.files_target(key).and_then(|(k, machine)| {
                    self.backend_mut().rpc(&k.host, fb::METHOD, fb::list_params(machine.as_deref(), dir, cursor.as_deref())).map(|t| (k.host, t)).map_err(|e| fb::explain(&e.to_string()))
                });
                let l = self.file_browser.lists.get_mut(&at).expect("inserted");
                match sent {
                    Ok((host, token)) => {
                        l.loading = true;
                        self.file_browser.calls.insert((host, token), Call::List { key: key.to_string(), dir: dir.to_string(), generation });
                    }
                    Err(e) => {
                        l.error = e;
                        l.more = false;
                    }
                }
            }
        }
        self.file_browser.trim();
        self.file_browser.lists.get(&at).cloned().unwrap_or_default()
    }

    /// `path` of the machine `key`'s terminal runs on, read for the viewer up to `want` bytes (at most
    /// [`fb::VIEW_MAX`]). A new `generation` reads it again.
    pub fn files_view(&mut self, key: &str, path: &str, want: u64, generation: u64) -> Viewing {
        let used = self.file_browser.tick();
        let at = (key.to_string(), path.to_string());
        if self.file_browser.views.get(&at).is_none_or(|v| v.generation != generation) {
            self.file_browser.views.insert(at.clone(), Viewing { generation, ..Default::default() });
        }
        let want = want.clamp(1, fb::VIEW_MAX);
        let next = {
            let v = self.file_browser.views.get_mut(&at).expect("inserted");
            v.used = used;
            let have = v.bytes.len() as u64;
            (!v.loading && v.error.is_empty() && !v.eof && have < want).then_some((have, want - have))
        };
        if let Some((offset, len)) = next {
            let sent = if !fb::sendable(path) {
                Err("This is not a path Regina can open.".to_string())
            } else {
                self.files_target(key).and_then(|(k, machine)| {
                    self.backend_mut().rpc(&k.host, "file.read_bytes", fb::read_params(machine.as_deref(), path, offset, len)).map(|t| (k.host, t)).map_err(|e| fb::explain(&e.to_string()))
                })
            };
            let v = self.file_browser.views.get_mut(&at).expect("inserted");
            match sent {
                Ok((host, token)) => {
                    v.loading = true;
                    self.file_browser.calls.insert((host, token), Call::Read { key: key.to_string(), path: path.to_string(), generation });
                }
                Err(e) => v.error = e,
            }
        }
        self.file_browser.trim();
        self.file_browser.views.get(&at).cloned().unwrap_or_default()
    }

    /// What the listing of its folder said of `path` (its kind, whether it is a program), when that folder was read.
    pub fn files_entry(&self, key: &str, path: &str) -> Option<Entry> {
        let dir = fb::parent(path);
        let name = fb::base(path);
        self.file_browser.lists.get(&(key.to_string(), dir))?.entries.iter().find(|e| e.name == name).cloned()
    }

    /// The browser closed: what it kept is let go.
    pub fn files_forget(&mut self) {
        self.file_browser.lists.clear();
        self.file_browser.views.clear();
    }

    /// Whether an rpc answer is one of these calls; it is handled if so.
    pub(super) fn files_answer(&mut self, host: &str, token: u64, result: &Result<String, String>) -> bool {
        let Some(call) = self.file_browser.calls.remove(&(host.to_string(), token)) else { return false };
        match call {
            Call::List { key, dir, generation } => {
                let Some(l) = self.file_browser.lists.get_mut(&(key, dir)).filter(|l| l.generation == generation) else { return true };
                l.loading = false;
                match result.as_deref().map_err(|e| e.to_string()).and_then(fb::from_list) {
                    Ok(Page { path, entries, next, total, truncated }) => {
                        l.path = path;
                        l.entries.extend(entries);
                        l.pages += 1;
                        l.more = next.is_some();
                        l.cursor = next;
                        l.total = total;
                        l.truncated = truncated;
                    }
                    Err(e) => {
                        l.error = fb::explain(&e);
                        l.more = false;
                    }
                }
            }
            Call::Read { key, path, generation } => {
                let Some(v) = self.file_browser.views.get_mut(&(key, path)).filter(|v| v.generation == generation) else { return true };
                v.loading = false;
                match crate::transfer::read_answer(result.clone()) {
                    Ok((bytes, eof, size)) => {
                        v.size = size;
                        v.eof = eof || bytes.is_empty();
                        let room = fb::VIEW_MAX.saturating_sub(v.bytes.len() as u64) as usize;
                        v.bytes.extend_from_slice(&bytes[..bytes.len().min(room)]);
                    }
                    Err(e) => v.error = fb::explain(&e),
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: f64 = 1_800_007_200_000.0;

    fn demo() -> AppCore {
        let mut app = AppCore::default();
        app.set_demo(true);
        app.tick(T0);
        app.tick(T0 + 1_000.0);
        app
    }

    /// Asks until the answer is in (the demo core answers on the next tick).
    fn listed(app: &mut AppCore, key: &str, dir: &str, pages: usize, generation: u64) -> Listing {
        let mut t = T0 + 1_000.0;
        let mut l = app.files_list(key, dir, pages, generation);
        for _ in 0..20 {
            if !l.loading && (l.pages >= pages || !l.more || !l.error.is_empty()) {
                break;
            }
            t += 100.0;
            app.tick(t);
            l = app.files_list(key, dir, pages, generation);
        }
        l
    }

    fn viewed(app: &mut AppCore, key: &str, path: &str, want: u64) -> Viewing {
        let mut t = T0 + 1_000.0;
        let mut v = app.files_view(key, path, want, 0);
        for _ in 0..40 {
            if !v.loading && (v.eof || v.bytes.len() as u64 >= want.min(fb::VIEW_MAX) || !v.error.is_empty()) {
                break;
            }
            t += 100.0;
            app.tick(t);
            v = app.files_view(key, path, want, 0);
        }
        v
    }

    #[test]
    fn a_folder_is_listed_a_page_at_a_time_as_the_screen_asks() {
        let mut app = demo();
        let l = listed(&mut app, "demoair~2", "/home/dev/code/marketing", 1, 0);
        assert_eq!(l.path, "/home/dev/code/marketing");
        let names: Vec<&str> = l.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names[0], "src", "folders first: {names:?}");
        assert!(names.contains(&"README.md"));
        assert!(!l.more);
        // A big folder: one page, then another when the list nears its end.
        let l = listed(&mut app, "demoair~2", "/home/dev/logs", 1, 0);
        assert_eq!((l.entries.len(), l.pages, l.more), (fb::PAGE, 1, true));
        let l = listed(&mut app, "demoair~2", "/home/dev/logs", 2, 0);
        assert_eq!((l.entries.len(), l.pages, l.more), (2 * fb::PAGE, 2, true));
        let l = listed(&mut app, "demoair~2", "/home/dev/logs", 9, 0);
        assert_eq!(l.entries.len(), 450);
        assert!(!l.more);
        let mut sorted = l.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        sorted.dedup();
        assert_eq!(sorted.len(), 450, "no entry twice");
        // Pull to refresh starts over.
        let l = listed(&mut app, "demoair~2", "/home/dev/logs", 1, 1);
        assert_eq!(l.entries.len(), fb::PAGE);
    }

    #[test]
    fn errors_are_said_in_words_and_never_retried_on_their_own() {
        let mut app = demo();
        let l = listed(&mut app, "demoair~2", "/home/dev/private", 1, 0);
        assert!(l.error.starts_with("Permission denied"), "{l:?}");
        let calls = app.mock.files_calls.len();
        let l = listed(&mut app, "demoair~2", "/home/dev/private", 3, 0);
        assert_eq!(app.mock.files_calls.len(), calls, "a failed folder is asked again only on a refresh");
        assert!(!l.error.is_empty());
        let l = listed(&mut app, "demoair~2", "/home/dev/mnt/dead", 1, 0);
        assert!(l.error.contains("did not answer"), "{l:?}");
        let l = listed(&mut app, "demoair~2", "/home/dev/nope", 1, 0);
        assert!(l.error.contains("not there"), "{l:?}");
        // A path that is not absolute never leaves the phone.
        let l = listed(&mut app, "demoair~2", "rel/x", 1, 0);
        assert!(!l.error.is_empty());
        assert!(!app.mock.files_calls.iter().any(|(_, p)| p.contains("rel/x")));
    }

    #[test]
    fn a_machines_terminal_lists_that_machine_and_an_old_core_is_never_asked() {
        let mut app = demo();
        let _ = listed(&mut app, "demoair~m1/t3", "/srv", 1, 0);
        let (_, params) = app.mock.files_calls.last().cloned().unwrap();
        let v: serde_json::Value = serde_json::from_str(&params).unwrap();
        assert_eq!(v["on"], "m1");
        let mut old = AppCore::default();
        old.mock.old_core = true;
        old.set_demo(true);
        old.tick(T0);
        old.tick(T0 + 1_000.0);
        let l = old.files_list("demoair~2", "/home/dev", 1, 0);
        assert!(l.error.contains("too old"), "{l:?}");
        assert!(old.mock.files_calls.is_empty());
    }

    #[test]
    fn a_file_is_read_for_the_viewer_up_to_what_is_asked_and_never_past_the_cap() {
        let mut app = demo();
        let v = viewed(&mut app, "demoair~2", "/home/dev/code/marketing/README.md", fb::VIEW_STEP);
        assert!(v.eof && std::str::from_utf8(&v.bytes).unwrap().starts_with("# Marketing"), "{v:?}");
        let v = viewed(&mut app, "demoair~2", "/home/dev/logs/build.log", fb::VIEW_STEP);
        assert_eq!(v.bytes.len() as u64, fb::VIEW_STEP);
        assert!(!v.eof && v.size > fb::VIEW_MAX);
        let v = viewed(&mut app, "demoair~2", "/home/dev/logs/build.log", 3 * fb::VIEW_STEP);
        assert_eq!(v.bytes.len() as u64, 3 * fb::VIEW_STEP, "Show More reads on from where it was");
        let v = viewed(&mut app, "demoair~2", "/home/dev/logs/build.log", u64::MAX);
        assert_eq!(v.bytes.len() as u64, fb::VIEW_MAX, "never more than the viewer's cap");
        let v = viewed(&mut app, "demoair~2", "/home/dev/private/key", fb::VIEW_STEP);
        assert!(!v.error.is_empty());
    }

    #[test]
    fn what_is_kept_is_bounded_and_let_go_when_the_browser_closes() {
        let mut app = demo();
        for i in 0..(KEEP_LISTS + 10) {
            let _ = listed(&mut app, "demoair~2", &format!("/home/dev/logs/x{i}"), 1, 0);
        }
        assert!(app.file_browser.lists.len() <= KEEP_LISTS);
        app.files_forget();
        assert!(app.file_browser.lists.is_empty() && app.file_browser.views.is_empty());
    }
}
