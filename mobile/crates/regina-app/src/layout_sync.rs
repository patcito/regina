//! One host's copy of the workspace document (`regina-app`) and how edits reach
//! the core. The core keeps the document with a `version`: a write names the
//! version it was made against and is refused (a conflict) when someone else
//! wrote first. Edits are therefore kept as [`Op`]s, not as a finished
//! document: after a conflict the same ops are applied again to what the core
//! now holds, so a rename on the phone and a new tab on the desktop both land.
//!
//! No I/O lives here: the backend asks [`Sync::next_request`] what to send, and
//! reports the answers with [`Sync::got`] and [`Sync::wrote`].

use crate::layout::{Document, Op};
use serde_json::Value;

/// Conflicts in a row before an edit is given up (someone else is writing as fast as we are).
const MAX_CONFLICTS: u32 = 8;

/// What to ask the core next.
#[derive(Clone, Debug, PartialEq)]
pub enum Send {
    Get,
    Set { version: u64, value: Value },
}

/// How a `doc.set` ended.
#[derive(Clone, Debug, PartialEq)]
pub enum SetOutcome {
    Written(u64),
    /// Refused: the core holds this document now.
    Conflict { value: Value, version: u64 },
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Nothing,
    Get,
    Set,
}

#[derive(Clone, Debug)]
pub struct Sync {
    base: Document,
    version: u64,
    loaded: bool,
    /// Edits not sent yet, and edits sent and not answered.
    queue: Vec<Op>,
    inflight: Vec<Op>,
    waiting: Waiting,
    stale: bool,
    /// A read failed (timeout, unreachable machine, undecodable doc): do not
    /// retry on every poll until `changed()` or `reconnected()`, even if the
    /// error text is inspected or taken.
    read_failed: bool,
    conflicts: u32,
    error: String,
    /// Only a failed user write (`doc.set`), surfaced once as a global toast.
    write_error: String,
}

impl Default for Sync {
    fn default() -> Self {
        Self {
            base: Document::default(),
            version: 0,
            loaded: false,
            queue: Vec::new(),
            inflight: Vec::new(),
            waiting: Waiting::Nothing,
            stale: true,
            read_failed: false,
            conflicts: 0,
            error: String::new(),
            write_error: String::new(),
        }
    }
}

impl Sync {
    /// The connection is new: read the document again. Unsent edits are kept;
    /// the one in flight is asked about again (its answer was lost with the link).
    pub fn reconnected(&mut self) {
        let mut again = std::mem::take(&mut self.inflight);
        again.append(&mut self.queue);
        self.queue = again;
        self.waiting = Waiting::Nothing;
        self.loaded = false;
        self.stale = true;
        self.read_failed = false;
        self.conflicts = 0;
    }

    /// Someone changed the document (the core's `doc` event): read it again when idle.
    pub fn changed(&mut self) {
        self.stale = true;
    }

    pub fn push(&mut self, ops: impl IntoIterator<Item = Op>) {
        for op in ops {
            // A divider drag sends a new set of weights per move: the unsent one before it is stale.
            if let (Some(Op::SetWeights { space, tab, container, weights }), Op::SetWeights { space: s, tab: t, container: c, weights: w }) =
                (self.queue.last_mut(), &op)
            {
                let ids = |w: &Vec<(String, f64)>| w.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
                if space == s && tab == t && container == c && ids(weights) == ids(w) {
                    *weights = w.clone();
                    continue;
                }
            }
            self.queue.push(op);
        }
    }

    /// Whether the document was read (an edit never goes out before that).
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// Why the document is not usable, or the last write failed ("" when well).
    pub fn error(&self) -> &str {
        &self.error
    }

    /// Takes the error away once the person has been told.
    pub fn take_error(&mut self) -> String {
        self.write_error.clear();
        std::mem::take(&mut self.error)
    }

    /// Takes a failed write (`doc.set`) error once for the global toast.
    /// Background read (`doc.get`) failures are never returned here.
    pub fn take_write_error(&mut self) -> String {
        let e = std::mem::take(&mut self.write_error);
        if !e.is_empty() && self.error == e {
            self.error.clear();
        }
        e
    }

    pub fn busy(&self) -> bool {
        self.waiting != Waiting::Nothing || !self.queue.is_empty() || !self.inflight.is_empty()
    }

    /// What the screen shows: the core's document with our edits on it.
    pub fn view(&self) -> Document {
        let mut doc = self.base.clone();
        for op in self.inflight.iter().chain(&self.queue) {
            doc.apply(op);
        }
        doc
    }

    /// The next request to send, if any. One is out at a time.
    pub fn next_request(&mut self) -> Option<Send> {
        if self.waiting != Waiting::Nothing {
            return None;
        }
        if !self.loaded || self.stale {
            // A failed read (timeout, unreachable machine, undecodable doc) is not retried on every poll:
            // a change or a reconnect rearms it.
            if !self.loaded && self.read_failed && !self.stale {
                return None;
            }
            self.waiting = Waiting::Get;
            self.stale = false;
            return Some(Send::Get);
        }
        if self.inflight.is_empty() {
            self.inflight = std::mem::take(&mut self.queue);
        }
        while !self.inflight.is_empty() {
            let mut doc = self.base.clone();
            let mut changed = false;
            for op in &self.inflight {
                changed |= doc.apply(op);
            }
            if changed {
                self.waiting = Waiting::Set;
                return Some(Send::Set { version: self.version, value: doc.to_value() });
            }
            // Nothing to write: the edit already holds (or names what is gone).
            self.inflight = std::mem::take(&mut self.queue);
        }
        None
    }

    /// The answer to [`Send::Get`].
    pub fn got(&mut self, result: Result<(Value, u64), String>) {
        if self.waiting != Waiting::Get {
            return;
        }
        self.waiting = Waiting::Nothing;
        match result {
            Ok((value, version)) => match Document::from_value(&value) {
                Ok(doc) => {
                    self.base = doc;
                    self.version = version;
                    self.loaded = true;
                    self.read_failed = false;
                    self.error.clear();
                }
                Err(e) => {
                    // Never write over a document we cannot read.
                    self.loaded = false;
                    self.read_failed = true;
                    self.error = e;
                }
            },
            Err(e) => {
                self.read_failed = true;
                self.error = e;
                // Try again on the next change or reconnect, not in a loop.
            }
        }
    }

    /// The answer to [`Send::Set`].
    pub fn wrote(&mut self, outcome: SetOutcome) {
        if self.waiting != Waiting::Set {
            return;
        }
        self.waiting = Waiting::Nothing;
        match outcome {
            SetOutcome::Written(version) => {
                for op in &self.inflight {
                    self.base.apply(op);
                }
                self.inflight.clear();
                self.version = version;
                self.conflicts = 0;
                self.write_error.clear();
            }
            SetOutcome::Conflict { value, version } => {
                self.conflicts += 1;
                if self.conflicts > MAX_CONFLICTS {
                    self.inflight.clear();
                    self.conflicts = 0;
                    let msg = "The layout kept changing while it was being saved. Try again.".to_string();
                    self.error = msg.clone();
                    self.write_error = msg;
                    self.stale = true;
                    return;
                }
                match Document::from_value(&value) {
                    // The edits stay in flight and go out again on the new document.
                    Ok(doc) => {
                        self.base = doc;
                        self.version = version;
                    }
                    Err(e) => {
                        self.inflight.clear();
                        self.loaded = false;
                        self.read_failed = true;
                        self.error = e.clone();
                        self.write_error = e;
                    }
                }
            }
            SetOutcome::Failed(e) => {
                self.inflight.clear();
                self.error = e.clone();
                self.write_error = e;
                self.stale = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Space, Tab};
    use serde_json::json;

    fn space(id: &str, terminal: &str) -> Space {
        Space { id: id.into(), tabs: vec![Tab::new(&format!("{id}t"), &format!("{id}p"), terminal)], ..Default::default() }
    }

    fn loaded(doc: Value, version: u64) -> Sync {
        let mut s = Sync::default();
        assert_eq!(s.next_request(), Some(Send::Get));
        s.got(Ok((doc, version)));
        assert!(s.loaded());
        s
    }

    #[test]
    fn nothing_is_written_before_the_document_is_read() {
        let mut s = Sync::default();
        s.push([Op::AddSpace { space: space("a", "t1") }]);
        assert_eq!(s.next_request(), Some(Send::Get));
        assert_eq!(s.next_request(), None, "one request at a time");
        s.got(Ok((json!({"spaces": []}), 4)));
        let Some(Send::Set { version, value }) = s.next_request() else { panic!("the edit goes out") };
        assert_eq!(version, 4);
        assert_eq!(value["spaces"][0]["id"], "a");
    }

    #[test]
    fn the_screen_shows_edits_before_the_core_answers() {
        let mut s = loaded(json!({"spaces": []}), 1);
        s.push([Op::AddSpace { space: space("a", "t1") }]);
        assert_eq!(s.view().spaces.len(), 1);
        s.next_request();
        assert_eq!(s.view().spaces.len(), 1);
        s.wrote(SetOutcome::Written(2));
        assert_eq!(s.view().spaces.len(), 1);
        assert!(!s.busy());
    }

    #[test]
    fn a_conflict_applies_the_same_edits_to_what_the_core_holds() {
        let mut s = loaded(json!({"spaces": [{"id": "x", "tabs": []}]}), 1);
        s.push([Op::AddSpace { space: space("mine", "t1") }]);
        let Some(Send::Set { version, .. }) = s.next_request() else { panic!() };
        assert_eq!(version, 1);
        // Another client wrote a space and a field we do not know first.
        let theirs = json!({"spaces": [{"id": "x", "tabs": []}, {"id": "theirs", "tabs": [], "color": "teal"}], "extra": 1});
        s.wrote(SetOutcome::Conflict { value: theirs, version: 2 });
        let Some(Send::Set { version, value }) = s.next_request() else { panic!("sent again") };
        assert_eq!(version, 2);
        let ids: Vec<_> = value["spaces"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap().to_string()).collect();
        assert_eq!(ids, ["x", "theirs", "mine"]);
        assert_eq!(value["spaces"][1]["color"], "teal");
        assert_eq!(value["extra"], 1);
        s.wrote(SetOutcome::Written(3));
        assert_eq!(s.view().spaces.len(), 3);
        assert!(s.error().is_empty());
    }

    #[test]
    fn an_edit_that_changes_nothing_sends_nothing() {
        let mut s = loaded(json!({"spaces": [{"id": "a", "name": "n", "tabs": []}]}), 1);
        s.push([Op::RenameSpace { id: "a".into(), name: "n".into() }, Op::CloseSpace { id: "gone".into() }]);
        assert_eq!(s.next_request(), None);
        assert!(!s.busy());
    }

    #[test]
    fn a_closed_space_edit_after_a_conflict_that_removed_it_is_dropped() {
        let mut s = loaded(json!({"spaces": [{"id": "a", "tabs": []}]}), 1);
        s.push([Op::RenameSpace { id: "a".into(), name: "new".into() }]);
        s.next_request();
        s.wrote(SetOutcome::Conflict { value: json!({"spaces": []}), version: 2 });
        assert_eq!(s.next_request(), None, "nothing left to rename");
        assert!(s.view().spaces.is_empty());
    }

    #[test]
    fn endless_conflicts_end_with_a_message() {
        let mut s = loaded(json!({"spaces": []}), 1);
        s.push([Op::AddSpace { space: space("a", "t1") }]);
        for v in 2..20u64 {
            if s.next_request().is_none() {
                break;
            }
            s.wrote(SetOutcome::Conflict { value: json!({"spaces": []}), version: v });
        }
        assert!(!s.error().is_empty());
        assert!(s.view().spaces.is_empty(), "the edit was given up");
    }

    #[test]
    fn a_document_we_cannot_read_is_never_written_over() {
        let mut s = Sync::default();
        s.push([Op::AddSpace { space: space("a", "t1") }]);
        assert_eq!(s.next_request(), Some(Send::Get));
        s.got(Ok((json!({"spaces": 5}), 7)));
        assert!(!s.loaded());
        assert!(s.error().contains("Cannot read"));
        assert_eq!(s.next_request(), None);
        s.changed();
        assert_eq!(s.next_request(), Some(Send::Get));
    }

    #[test]
    fn a_failed_write_reports_and_reads_again() {
        let mut s = loaded(json!({"spaces": []}), 1);
        s.push([Op::AddSpace { space: space("a", "t1") }]);
        s.next_request();
        s.wrote(SetOutcome::Failed("read-only key".into()));
        assert_eq!(s.take_error(), "read-only key");
        assert!(s.view().spaces.is_empty());
        assert_eq!(s.next_request(), Some(Send::Get));
    }

    #[test]
    fn a_reconnect_reads_again_and_keeps_unsent_edits() {
        let mut s = loaded(json!({"spaces": []}), 1);
        s.push([Op::AddSpace { space: space("a", "t1") }]);
        s.next_request();
        s.reconnected();
        assert!(!s.loaded());
        assert_eq!(s.next_request(), Some(Send::Get));
        s.got(Ok((json!({"spaces": []}), 5)));
        let Some(Send::Set { version, .. }) = s.next_request() else { panic!("edit survives") };
        assert_eq!(version, 5);
    }

    #[test]
    fn a_change_event_reads_again_only_when_idle() {
        let mut s = loaded(json!({"spaces": []}), 1);
        s.changed();
        assert_eq!(s.next_request(), Some(Send::Get));
        s.got(Ok((json!({"spaces": [{"id": "n", "tabs": []}]}), 2)));
        assert_eq!(s.view().spaces[0].id, "n");
    }

    #[test]
    fn a_failed_background_read_never_pops_a_write_toast_or_retries_in_a_loop() {
        let mut s = Sync::default();
        assert_eq!(s.next_request(), Some(Send::Get));
        s.got(Err("no reply from the core in time".into()));
        // Background read failure must not surface as a write toast.
        assert_eq!(s.take_write_error(), "");
        // Even if the diagnostic error is taken, next_request must stay idle until changed/reconnected.
        assert_eq!(s.take_error(), "no reply from the core in time");
        assert_eq!(s.next_request(), None);
        s.reconnected();
        assert_eq!(s.next_request(), Some(Send::Get));
    }

    #[test]
    fn a_failed_refresh_read_after_load_never_pops_a_write_toast() {
        let mut s = loaded(json!({"spaces": []}), 1);
        s.changed();
        assert_eq!(s.next_request(), Some(Send::Get));
        s.got(Err("no reply from the core in time".into()));
        assert_eq!(s.take_write_error(), "");
        assert_eq!(s.next_request(), None);
    }
}
