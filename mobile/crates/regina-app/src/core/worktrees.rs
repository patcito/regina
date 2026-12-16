//! A space's git on the desktop sidebar and the worktree dialogs (0.1.27's `spaces` and
//! `worktree` mods), over `machine.exec` on the space's machine ([`crate::exec`], [`crate::git`]).
//!
//! - **The sidebar's look.** Every space the sidebar shows ([`AppCore::set_git_visible`]) is
//!   read when first shown, when its folder changes, when it is opened, and every
//!   [`git::REFRESH_MS`] after: one `git rev-parse` (top, repo, branch), then the
//!   ahead/behind counts. The calls are asynchronous requests answered on a later tick, so
//!   nothing waits for git; a run that fails keeps what was shown (only git's own "not a git
//!   repository" clears it). At most [`AT_ONCE`] spaces per host are read together.
//! - **New Worktree / Open Worktree.** One job at a time: the machine's home and the repo first,
//!   then (Open) the checkouts and their branches' dates; Create checks whether the branch
//!   exists, runs `git worktree add` and opens a space there; Open opens the space that shows
//!   the checkout, or a new one in it.

use super::*;
use crate::exec::{ExecCall, ExecOutput};
use crate::git::{self, GitInfo};

/// Spaces read together per host (0.1.27's `AT_ONCE`).
pub const AT_ONCE: usize = 6;

/// One space's git, as last read.
#[derive(Clone, Debug, Default)]
pub(super) struct GitSlot {
    /// (machine, folder) it was read for.
    place: (Option<String>, String),
    /// `None`: not a repo, or not known yet.
    info: Option<GitInfo>,
    /// When it was last asked (ms; 0: never, or asked to look again now).
    checked: f64,
    busy: bool,
}

/// What an exec in flight was for.
#[derive(Clone, Debug)]
pub(super) enum GitCall {
    Look { slot: String },
    Counts { slot: String },
    Job { seq: u64, step: Step },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Home,
    Repo,
    List,
    Refs,
    Exists,
    Add,
}

/// The repo the dialog's space is in.
#[derive(Clone, Debug, Default, PartialEq)]
struct Repo {
    top: String,
    main: String,
    name: String,
}

/// The worktree dialog's work.
#[derive(Clone, Debug, Default)]
pub(super) struct WorktreeJob {
    seq: u64,
    host: HostId,
    open: bool,
    machine: Option<String>,
    folder: String,
    setting: String,
    home: Option<String>,
    /// `None`: still looking; `Some(None)`: not in a repo.
    repo: Option<Option<Repo>>,
    porcelain: Option<String>,
    refs: Option<String>,
    busy: bool,
    error: String,
    branch: String,
    path: String,
    /// It did what it was asked: the dialog closes (and opens `open_key` when set).
    finished: bool,
    open_key: String,
    /// The space's branch when it opened (New Worktree's first text).
    first: String,
}

/// The worktree dialog as the view draws it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorktreeView {
    pub seq: u64,
    /// `new` or `open` ("" when none is open).
    pub mode: String,
    pub title: String,
    pub detail: String,
    /// Looking (the home, the repo, the list).
    pub loading: bool,
    /// A create or an open is running.
    pub busy: bool,
    /// Create or Open can be asked (the repo is known).
    pub ready: bool,
    pub error: String,
    /// New Worktree's first text: the space's branch.
    pub first: String,
    pub rows: Vec<WorktreeRow>,
    /// `3 checkouts`, `1/3 checkouts`.
    pub count: String,
    pub finished: bool,
    /// The terminal to show once finished (a space already open there), or "".
    pub open_key: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorktreeRow {
    pub path: String,
    /// The path with `~` for the machine's home.
    pub shown: String,
    pub branch: String,
    /// `main checkout`, `open` (a space shows it) or how long ago its branch moved.
    pub note: String,
    pub open: bool,
}

impl AppCore {
    /// A space's machine (`None`: the host core's own) and where it is now: its first
    /// terminal's folder, else the folder it was made in.
    pub fn space_place(&self, host: &str, space: &str) -> Option<(Option<String>, String)> {
        let w = self.backend().workspaces(host).into_iter().find(|w| w.id == space)?;
        let machine = self
            .backend()
            .layout(host)
            .filter(|l| l.loaded)
            .and_then(|l| l.doc.space(space).and_then(|s| s.machine()).map(str::to_string));
        let cwd = w.terminals.iter().map(|t| t.cwd.trim()).find(|c| !c.is_empty()).map(str::to_string).unwrap_or(w.cwd);
        (!cwd.is_empty()).then_some((machine, cwd))
    }

    /// The spaces the desktop sidebar shows now (`host`, `space`): only these are read, now and then.
    pub fn set_git_visible(&mut self, spaces: Vec<(HostId, String)>) {
        if self.git_visible != spaces {
            self.git_visible = spaces;
            self.git_polled_at = f64::NEG_INFINITY;
        }
    }

    /// What the sidebar last read for a space (`None`: not a repo, or not read yet).
    pub fn space_git(&self, host: &str, space: &str) -> Option<GitInfo> {
        let slot = self.git_book.get(&format!("{host}{}{space}", crate::model::KEY_SEP))?;
        let place = self.space_place(host, space)?;
        (slot.place == place).then(|| slot.info.clone()).flatten()
    }

    /// The same, for a space whose place the caller has (the home view: no second read of the lists).
    pub(super) fn git_at(&self, host: &str, space: &str, machine: Option<&str>, cwd: &str) -> Option<GitInfo> {
        let slot = self.git_book.get(&format!("{host}{}{space}", crate::model::KEY_SEP))?;
        (slot.place.0.as_deref() == machine && slot.place.1 == cwd).then(|| slot.info.clone()).flatten()
    }

    /// The space of an opened terminal is read again now (0.1.27 looked again on a switch).
    pub(super) fn git_opened(&mut self, key: &TerminalKey) {
        let space = self.backend().workspaces(&key.host).into_iter().find(|w| w.terminals.iter().any(|t| t.id == key.terminal)).map(|w| w.id);
        if let Some(space) = space {
            if let Some(slot) = self.git_book.get_mut(&format!("{}{}{space}", key.host, crate::model::KEY_SEP)) {
                slot.checked = 0.0;
                self.git_polled_at = f64::NEG_INFINITY;
            }
        }
    }

    /// Reads the visible spaces that are due, a few per host at a time.
    pub(super) fn poll_git(&mut self, now: f64) {
        if self.git_visible.is_empty() || now - self.git_polled_at < 1_000.0 {
            return;
        }
        self.git_polled_at = now;
        let mut busy: BTreeMap<HostId, usize> = BTreeMap::new();
        for (k, s) in &self.git_book {
            if s.busy {
                *busy.entry(k.split(crate::model::KEY_SEP).next().unwrap_or("").to_string()).or_default() += 1;
            }
        }
        for (host, space) in self.git_visible.clone() {
            if !self.backend().state(&host).is_connected() || busy.get(&host).copied().unwrap_or(0) >= AT_ONCE {
                continue;
            }
            let Some(place) = self.space_place(&host, &space) else { continue };
            let key = format!("{host}{}{space}", crate::model::KEY_SEP);
            let slot = self.git_book.entry(key.clone()).or_default();
            if slot.busy {
                continue;
            }
            let moved = slot.place != place;
            if !moved && slot.checked > 0.0 && now - slot.checked < git::REFRESH_MS {
                continue;
            }
            if moved {
                // Another folder: what was known of the old one says nothing of it.
                slot.info = None;
                slot.place = place.clone();
            }
            slot.checked = now.max(1.0);
            let call = git::look_call(&place.1, place.0.as_deref());
            // A host that cannot run commands (an old core) refuses: looked at again later.
            if let Ok(token) = self.backend_mut().exec(&host, call) {
                self.git_calls.insert((host.clone(), token), GitCall::Look { slot: key.clone() });
                if let Some(s) = self.git_book.get_mut(&key) {
                    s.busy = true;
                }
                *busy.entry(host.clone()).or_default() += 1;
            }
        }
    }

    /// Whether an rpc answer is one of these calls; it is handled if so.
    pub(super) fn git_answer(&mut self, host: &str, token: u64, result: Result<String, String>) -> bool {
        let Some(call) = self.git_calls.remove(&(host.to_string(), token)) else { return false };
        self.git_polled_at = f64::NEG_INFINITY;
        let out = result.and_then(|t| ExecOutput::parse(&t));
        match call {
            GitCall::Look { slot } => self.looked(host, &slot, out),
            GitCall::Counts { slot } => {
                if let Some(s) = self.git_book.get_mut(&slot) {
                    s.busy = false;
                    match &out {
                        Ok(o) if o.ok() => {
                            if let (Some(info), Some((a, b))) = (s.info.as_mut(), git::parse_counts(&o.stdout)) {
                                info.ahead = a;
                                info.behind = b;
                            }
                        }
                        // No upstream: nothing to count.
                        Ok(o) if o.stderr.contains("no upstream") => {
                            if let Some(info) = s.info.as_mut() {
                                info.ahead = 0;
                                info.behind = 0;
                            }
                        }
                        // Anything else (the machine away): keep what it showed.
                        _ => {}
                    }
                }
            }
            GitCall::Job { seq, step } => self.job_answer(seq, step, out),
        }
        true
    }

    fn looked(&mut self, host: &str, slot: &str, out: Result<ExecOutput, String>) {
        let Some(s) = self.git_book.get_mut(slot) else { return };
        match out {
            Ok(o) if o.ok() => match git::parse_look(&o.stdout) {
                Some(mut info) => {
                    // The counts come with the next call: keep the last ones meanwhile.
                    if let Some(old) = s.info.as_ref().filter(|old| old.common == info.common && old.branch == info.branch) {
                        info.ahead = old.ahead;
                        info.behind = old.behind;
                    }
                    s.info = Some(info);
                    let (machine, cwd) = s.place.clone();
                    let call = git::counts_call(&cwd, machine.as_deref());
                    match self.backend_mut().exec(host, call) {
                        Ok(token) => {
                            self.git_calls.insert((host.to_string(), token), GitCall::Counts { slot: slot.to_string() });
                        }
                        Err(_) => {
                            if let Some(s) = self.git_book.get_mut(slot) {
                                s.busy = false;
                            }
                        }
                    }
                }
                None => s.busy = false,
            },
            Ok(o) if git::not_a_repo(&o.stderr) => {
                s.info = None;
                s.busy = false;
            }
            _ => s.busy = false,
        }
    }

    // ---- the worktree dialog --------------------------------------------------------------

    /// Opens New Worktree (`open` false) or Open Worktree for a space. `setting` is
    /// settings.json's `worktrees.directory` ("" for the default).
    pub fn worktree_start(&mut self, host: &str, space: &str, open: bool, setting: &str) -> Result<u64, String> {
        let (machine, folder) = self.space_place(host, space).ok_or("That space has no folder to look in.")?;
        self.worktree_seq += 1;
        let seq = self.worktree_seq;
        let first = self.space_git(host, space).map(|g| g.branch).filter(|b| b != "(detached)").unwrap_or_default();
        let mut job = WorktreeJob {
            seq,
            host: host.to_string(),
            open,
            machine: machine.clone(),
            folder: folder.clone(),
            setting: setting.to_string(),
            first,
            ..Default::default()
        };
        // The host core's own home is in its hello; a machine's comes from its shell.
        if machine.is_none() {
            job.home = self.backend().server_info(host).map(|i| i.home).filter(|h| !h.is_empty());
        }
        self.worktree = Some(job);
        if machine.is_some() || self.worktree.as_ref().is_some_and(|j| j.home.is_none()) {
            self.job_call(seq, Step::Home, git::home_call(machine.as_deref()));
        }
        self.job_call(seq, Step::Repo, git::look_call(&folder, machine.as_deref()));
        Ok(seq)
    }

    /// Closes the dialog: answers that still come are dropped.
    pub fn worktree_close(&mut self) {
        self.worktree = None;
    }

    fn job_call(&mut self, seq: u64, step: Step, call: ExecCall) {
        let Some(host) = self.worktree.as_ref().filter(|j| j.seq == seq).map(|j| j.host.clone()) else { return };
        match self.backend_mut().exec(&host, call) {
            Ok(token) => {
                self.git_calls.insert((host, token), GitCall::Job { seq, step });
            }
            Err(e) => {
                if let Some(j) = self.worktree.as_mut() {
                    j.busy = false;
                    j.error = e.to_string();
                    if matches!(step, Step::Repo) {
                        j.repo = Some(None);
                    }
                }
            }
        }
    }

    fn job_answer(&mut self, seq: u64, step: Step, out: Result<ExecOutput, String>) {
        let Some(job) = self.worktree.clone().filter(|j| j.seq == seq) else { return };
        let on = job.machine.clone();
        let edit = |this: &mut Self, f: &mut dyn FnMut(&mut WorktreeJob)| {
            if let Some(j) = this.worktree.as_mut().filter(|j| j.seq == seq) {
                f(j);
            }
        };
        match step {
            Step::Home => match out.as_ref().ok().filter(|o| o.ok()).and_then(|o| git::parse_home(&o.stdout)) {
                Some(h) => edit(self, &mut |j| j.home = Some(h.clone())),
                None => edit(self, &mut |j| j.error = "Could not find the home folder on that machine.".into()),
            },
            Step::Repo => {
                let (repo, error) = match out {
                    Ok(o) if o.ok() => (git::parse_look(&o.stdout).map(|g| Repo { main: git::main_of(&g.common), top: g.top, name: g.name }), String::new()),
                    Ok(o) if git::not_a_repo(&o.stderr) => (None, String::new()),
                    Ok(o) => (None, o.why()),
                    Err(e) => (None, e),
                };
                edit(self, &mut |j| {
                    j.repo = Some(repo.clone());
                    if !error.is_empty() {
                        j.error = error.clone();
                    }
                });
                if let (true, Some(r)) = (job.open, repo) {
                    self.job_call(seq, Step::List, git::list_call(&r.main, on.as_deref()));
                    self.job_call(seq, Step::Refs, git::refs_call(&r.main, on.as_deref()));
                }
            }
            Step::List => {
                let (text, error) = match out {
                    Ok(o) if o.ok() => (o.stdout, String::new()),
                    Ok(o) => (String::new(), o.why()),
                    Err(e) => (String::new(), e),
                };
                edit(self, &mut |j| {
                    j.porcelain = Some(text.clone());
                    if !error.is_empty() {
                        j.error = error.clone();
                    }
                });
            }
            // The dates only order the list: without them it still opens.
            Step::Refs => {
                let text = out.ok().filter(|o| o.ok()).map(|o| o.stdout).unwrap_or_default();
                edit(self, &mut |j| j.refs = Some(text.clone()));
            }
            Step::Exists => {
                let exists = out.as_ref().is_ok_and(|o| o.ok());
                let Some(Some(repo)) = job.repo.clone() else { return };
                self.job_call(seq, Step::Add, git::add_call(&repo.top, &job.path, &job.branch, exists, on.as_deref()));
            }
            Step::Add => match out {
                Ok(o) if o.ok() => {
                    // Left unnamed, the space goes by the checkout's folder (as 0.1.27 did).
                    let made = self.create_space_with(&job.host, "", Some(&job.path), on.as_deref(), RunOnCreate { focus: true, ..Default::default() });
                    match made {
                        Ok(()) => self.job_done(seq, String::new()),
                        Err(e) => self.job_failed(seq, format!("The worktree is at {}, but no space opened there: {e}", job.path)),
                    }
                    // Its repo's other spaces moved too (a new branch, a new checkout).
                    for s in self.git_book.values_mut() {
                        s.checked = 0.0;
                    }
                }
                Ok(o) => self.job_failed(seq, o.why()),
                Err(e) => self.job_failed(seq, e),
            },
        }
    }

    fn job_failed(&mut self, seq: u64, error: String) {
        if let Some(j) = self.worktree.as_mut().filter(|j| j.seq == seq) {
            j.busy = false;
            j.error = error;
        }
    }

    fn job_done(&mut self, seq: u64, open_key: String) {
        if let Some(j) = self.worktree.as_mut().filter(|j| j.seq == seq) {
            j.busy = false;
            j.error.clear();
            j.finished = true;
            j.open_key = open_key;
        }
    }

    fn job_root(&self, job: &WorktreeJob) -> Result<String, String> {
        git::root(&job.setting, job.home.as_deref().unwrap_or(""))
    }

    /// New Worktree's Create: `git worktree add` (a branch that exists is checked out, a new one
    /// starts from the checkout's HEAD), then a space there.
    pub fn worktree_create(&mut self, seq: u64, branch: &str) -> Result<(), String> {
        let job = self.worktree.clone().filter(|j| j.seq == seq && !j.open).ok_or("The dialog is closed.")?;
        if job.busy {
            return Ok(());
        }
        let Some(Some(repo)) = job.repo.clone() else { return Err("That folder is not in a git repository.".into()) };
        let result = git::check_branch(branch).and_then(|b| Ok((b, self.job_root(&job)?)));
        let (branch, root) = match result {
            Ok(r) => r,
            Err(e) => {
                self.job_failed(seq, e.clone());
                return Err(e);
            }
        };
        let path = git::worktree_path(&root, &repo.name, &branch);
        if let Some(j) = self.worktree.as_mut() {
            j.busy = true;
            j.error.clear();
            j.branch = branch.clone();
            j.path = path;
        }
        self.job_call(seq, Step::Exists, git::branch_exists_call(&repo.main, &branch, job.machine.as_deref()));
        Ok(())
    }

    /// Open Worktree's pick: the space already showing that checkout, else a new one in it.
    pub fn worktree_open(&mut self, seq: u64, path: &str) -> Result<(), String> {
        let job = self.worktree.clone().filter(|j| j.seq == seq && j.open).ok_or("The dialog is closed.")?;
        let list = git::checkouts(job.porcelain.as_deref().unwrap_or(""), job.refs.as_deref().unwrap_or(""));
        if !list.iter().any(|c| c.path == path) {
            return Err(format!("{path} is not a checkout of this repo."));
        }
        let places = self.places_on(&job.host, job.machine.as_deref());
        if let Some(space) = git::space_showing(path, &list, &places) {
            let key = self
                .backend()
                .workspaces(&job.host)
                .into_iter()
                .find(|w| w.id == space)
                .and_then(|w| w.terminals.first().map(|t| TerminalKey::new(job.host.clone(), t.id.clone()).encode()))
                .unwrap_or_default();
            self.job_done(seq, key);
            return Ok(());
        }
        if let Some(j) = self.worktree.as_mut() {
            j.busy = true;
        }
        match self.create_space_with(&job.host, "", Some(path), job.machine.as_deref(), RunOnCreate { focus: true, ..Default::default() }) {
            Ok(()) => {
                self.job_done(seq, String::new());
                Ok(())
            }
            Err(e) => {
                self.job_failed(seq, e.to_string());
                Err(e.to_string())
            }
        }
    }

    /// (space, place) of a host's spaces on one machine.
    fn places_on(&self, host: &str, machine: Option<&str>) -> Vec<(String, String)> {
        self.backend()
            .workspaces(host)
            .into_iter()
            .filter_map(|w| {
                let (m, at) = self.space_place(host, &w.id)?;
                (m.as_deref() == machine).then_some((w.id, at))
            })
            .collect()
    }

    /// The dialog, its rows filtered by `filter` (Open Worktree's field).
    pub fn worktree_view(&self, filter: &str) -> WorktreeView {
        let Some(job) = self.worktree.as_ref() else { return WorktreeView::default() };
        let home = job.home.clone().unwrap_or_default();
        let repo = job.repo.clone();
        let name = repo.as_ref().and_then(|r| r.as_ref()).map(|r| r.name.clone());
        let mut v = WorktreeView {
            seq: job.seq,
            mode: if job.open { "open" } else { "new" }.into(),
            busy: job.busy,
            error: job.error.clone(),
            first: job.first.clone(),
            finished: job.finished,
            open_key: job.open_key.clone(),
            ..Default::default()
        };
        let not_git = || format!("{} is not in a git repository.", git::tilde(&job.folder, &home));
        if job.open {
            v.title = match &name {
                Some(n) => format!("Open Worktree of {n}"),
                None => "Open Worktree".into(),
            };
            v.loading = repo.is_none() || (matches!(repo, Some(Some(_))) && (job.porcelain.is_none() || job.refs.is_none()));
            if matches!(repo, Some(None)) {
                v.detail = not_git();
            }
            if !v.loading && matches!(repo, Some(Some(_))) {
                v.ready = true;
                let list = git::checkouts(job.porcelain.as_deref().unwrap_or(""), job.refs.as_deref().unwrap_or(""));
                let places = self.places_on(&job.host, job.machine.as_deref());
                let now = (self.now / 1000.0).max(0.0) as u64;
                let f = filter.trim().to_lowercase();
                let all = list.len();
                for c in &list {
                    let branch = c.branch.clone().unwrap_or_else(|| "detached".into());
                    if !f.is_empty() && !format!("{branch} {}", c.path).to_lowercase().contains(&f) {
                        continue;
                    }
                    let open = git::space_showing(&c.path, &list, &places).is_some();
                    let note = if c.main {
                        "main checkout".to_string()
                    } else if open {
                        "open".to_string()
                    } else {
                        git::ago(c.at, now)
                    };
                    v.rows.push(WorktreeRow { path: c.path.clone(), shown: git::tilde(&c.path, &home), branch, note, open });
                }
                v.count = if v.rows.len() == all { format!("{all} checkouts") } else { format!("{}/{all} checkouts", v.rows.len()) };
            }
        } else {
            v.title = match &name {
                Some(n) => format!("New Worktree of {n}"),
                None => "New Worktree".into(),
            };
            v.loading = repo.is_none() || job.home.is_none() && job.error.is_empty();
            v.detail = match (&repo, self.job_root(job)) {
                (None, _) => String::new(),
                (Some(None), _) => not_git(),
                (Some(Some(r)), Ok(root)) => format!(
                    "A new space on a checkout in {}/{}/. A branch that exists is checked out; a new one starts from here.",
                    git::tilde(&root, &home),
                    r.name
                ),
                (Some(Some(_)), Err(e)) if job.home.is_some() => e,
                (Some(Some(_)), Err(_)) => String::new(),
            };
            v.ready = !v.loading && matches!(repo, Some(Some(_))) && self.job_root(job).is_ok();
        }
        v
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

    fn settle(app: &mut AppCore, from: f64) -> f64 {
        let mut t = from;
        for _ in 0..6 {
            t += 100.0;
            app.tick(t);
        }
        t
    }

    fn visible_all(app: &mut AppCore) {
        let spaces: Vec<(HostId, String)> = app
            .all_configs()
            .iter()
            .flat_map(|h| app.backend().workspaces(&h.id).into_iter().map(|w| (h.id.clone(), w.id)).collect::<Vec<_>>())
            .collect();
        app.set_git_visible(spaces);
    }

    #[test]
    fn the_sidebar_reads_each_visible_spaces_branch_and_counts_and_nothing_else() {
        let mut app = demo();
        // Nothing visible: nothing asked.
        let t = settle(&mut app, T0 + 1_000.0);
        assert!(app.space_git("demostudio", "storefront").is_none());
        visible_all(&mut app);
        let t = settle(&mut app, t);
        let sf = app.space_git("demostudio", "storefront").expect("read");
        assert_eq!((sf.name.as_str(), sf.branch.as_str(), sf.ahead, sf.behind, sf.linked), ("storefront", "checkout-v2", 2, 0, false));
        let ds = app.space_git("demostudio", "design-system").unwrap();
        assert_eq!((ds.branch.as_str(), ds.behind), ("main", 213));
        let wt = app.space_git("demostaging", "tls-rotation").unwrap();
        assert!(wt.linked && wt.name == "infra" && wt.ahead == 0, "{wt:?}");
        assert!(app.space_git("demostaging", "deploys").is_none(), "not a repo");
        // Not asked again before its time; asked again after it.
        let calls = app.mock.exec_count();
        let t = settle(&mut app, t);
        assert_eq!(app.mock.exec_count(), calls);
        settle(&mut app, t + git::REFRESH_MS);
        assert!(app.mock.exec_count() > calls);
    }

    #[test]
    fn a_hidden_space_is_not_read_and_an_opened_one_is_read_again_at_once() {
        let mut app = demo();
        app.set_git_visible(vec![("demostudio".into(), "storefront".into())]);
        let t = settle(&mut app, T0 + 1_000.0);
        assert!(app.space_git("demostudio", "storefront").is_some());
        assert!(app.space_git("demostudio", "design-system").is_none());
        let calls = app.mock.exec_count();
        app.attach("demostudio~1", 80, 24).unwrap();
        settle(&mut app, t);
        assert!(app.mock.exec_count() > calls, "opening a terminal of the space reads it again");
    }

    #[test]
    fn new_worktree_makes_the_branch_there_and_opens_a_space_or_says_why_not() {
        let mut app = demo();
        visible_all(&mut app);
        let mut t = settle(&mut app, T0 + 1_000.0);
        let seq = app.worktree_start("demostudio", "storefront", false, "").unwrap();
        t = settle(&mut app, t);
        let v = app.worktree_view("");
        assert_eq!(v.title, "New Worktree of storefront");
        assert!(v.ready && !v.loading, "{v:?}");
        assert_eq!(v.first, "checkout-v2", "the space's branch is the first text");
        assert!(v.detail.contains("~/.regina/worktrees/storefront/"), "{}", v.detail);
        // A branch another checkout has, and a folder that is taken: git's refusal, in the dialog.
        app.worktree_create(seq, "checkout-v2").unwrap();
        t = settle(&mut app, t);
        let v = app.worktree_view("");
        assert!(v.error.contains("already used by worktree at '/home/dev/code/storefront'"), "{v:?}");
        app.worktree_create(seq, "apple-pay").unwrap();
        t = settle(&mut app, t);
        assert!(app.worktree_view("").error.contains("already exists"));
        let v = app.worktree_view("");
        assert!(!v.finished && !v.busy);
        // A new branch: made, and a space opens on it.
        let before = app.backend().workspaces("demostudio").len();
        assert!(app.worktree_create(seq, "").is_err(), "a name is asked for");
        app.worktree_create(seq, "fix/receipt-email").unwrap();
        t = settle(&mut app, t);
        let v = app.worktree_view("");
        assert!(v.finished, "{v:?}");
        let ws = app.backend().workspaces("demostudio");
        assert_eq!(ws.len(), before + 1);
        let made = ws.last().unwrap();
        assert_eq!(made.cwd, "/home/dev/.regina/worktrees/storefront/fix-receipt-email");
        assert_eq!(made.name, "fix-receipt-email");
        // The sidebar reads it as a worktree of storefront.
        visible_all(&mut app);
        settle(&mut app, t);
        let g = app.space_git("demostudio", &made.id).unwrap();
        assert!(g.linked && g.branch == "fix/receipt-email" && g.name == "storefront", "{g:?}");
    }

    #[test]
    fn new_worktree_outside_git_says_so() {
        let mut app = demo();
        let seq = app.worktree_start("demostaging", "deploys", false, "").unwrap();
        settle(&mut app, T0 + 1_000.0);
        let v = app.worktree_view("");
        assert!(!v.ready);
        assert_eq!(v.detail, "~/deploys is not in a git repository.");
        assert!(app.worktree_create(seq, "x").is_err());
        // A relative setting is refused before git is asked.
        let seq = app.worktree_start("demostudio", "storefront", false, "wt").unwrap();
        settle(&mut app, T0 + 2_000.0);
        assert!(!app.worktree_view("").ready);
        assert!(app.worktree_create(seq, "x").is_err());
    }

    #[test]
    fn open_worktree_lists_the_checkouts_filters_and_opens_the_space_already_there() {
        let mut app = demo();
        let mut t = settle(&mut app, T0 + 1_000.0);
        let seq = app.worktree_start("demostaging", "api", true, "").unwrap();
        t = settle(&mut app, t);
        let v = app.worktree_view("");
        assert_eq!(v.title, "Open Worktree of infra");
        assert_eq!(v.count, "2 checkouts");
        assert_eq!(v.rows[0].note, "main checkout");
        assert_eq!(v.rows[1].shown, "~/.regina/worktrees/infra/tls-rotation");
        assert!(v.rows[1].open, "the tls-rotation space shows it");
        let filtered = app.worktree_view("TLS");
        assert_eq!(filtered.rows.len(), 1);
        assert_eq!(filtered.count, "1/2 checkouts");
        // The space that shows it opens; nothing new is made.
        let before = app.backend().workspaces("demostaging").len();
        app.worktree_open(seq, "/home/dev/.regina/worktrees/infra/tls-rotation").unwrap();
        let v = app.worktree_view("");
        assert!(v.finished);
        assert_eq!(v.open_key, "demostaging~3");
        assert_eq!(app.backend().workspaces("demostaging").len(), before);
        assert!(app.worktree_open(seq + 1, "/x").is_err(), "an old dialog's pick");
        // One no space shows: a new space in it.
        let seq = app.worktree_start("demostudio", "storefront", true, "").unwrap();
        settle(&mut app, t);
        let v = app.worktree_view("");
        let wt = v.rows.iter().find(|r| r.branch == "apple-pay").unwrap();
        assert!(!wt.open && wt.note == "50m", "{wt:?}");
        let before = app.backend().workspaces("demostudio").len();
        app.worktree_open(seq, &wt.path.clone()).unwrap();
        assert!(app.worktree_view("").finished);
        assert_eq!(app.backend().workspaces("demostudio").len(), before + 1);
        app.worktree_close();
        assert_eq!(app.worktree_view("").mode, "");
    }
}
