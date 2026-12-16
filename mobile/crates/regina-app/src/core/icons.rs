//! Each sidebar place's project icon ([`crate::project_icons`]): a space's folder (its first
//! terminal's), or a terminal's own folder in a host's folder groups. A place is asked when first
//! shown, when its folder changes, and every [`project_icons::REFRESH_MS`] after, a few per host
//! at a time, only of a core that lists the `project_icon` feature. The calls are asynchronous
//! requests answered on a later tick, so nothing waits for them; a call that fails keeps what was
//! shown (the letter, or the icon already known).

use super::*;
use crate::project_icons;

/// One place's icon, as last read.
#[derive(Clone, Debug, Default)]
pub(super) struct IconSlot {
    /// The `data:` URL ("" for none, or not known yet).
    icon: String,
    /// When it was last asked (ms; 0: never).
    checked: f64,
    busy: bool,
}

/// A place: (host, machine, folder).
pub(super) type IconPlace = (HostId, Option<String>, String);

/// Places kept beyond the ones shown (the oldest go first).
const KEPT: usize = 512;

impl AppCore {
    /// The sidebar's workspaces whose icons are read (`host`, `workspace`): spaces and folder groups.
    pub fn set_icon_visible(&mut self, workspaces: Vec<(HostId, String)>) {
        if self.icon_visible != workspaces {
            self.icon_visible = workspaces;
            self.icons_polled_at = f64::NEG_INFINITY;
        }
    }

    /// A terminal's machine (a `machine/t7` address's machine) and folder.
    pub(super) fn terminal_place(space_machine: Option<&str>, t: &crate::model::Terminal) -> Option<(Option<String>, String)> {
        let cwd = t.cwd.trim();
        if cwd.is_empty() {
            return None;
        }
        let machine = match t.id.split_once('/') {
            Some((m, _)) if !m.is_empty() => Some(m.to_string()),
            _ => space_machine.map(str::to_string),
        };
        Some((machine, cwd.to_string()))
    }

    /// The places the visible workspaces want: a space's folder (its first terminal's, else the one
    /// it was made in, as [`Self::space_place`]), or each terminal's in a folder group.
    fn wanted_places(&self) -> Vec<IconPlace> {
        let mut out: Vec<IconPlace> = Vec::new();
        let mut hosts: Vec<&HostId> = self.icon_visible.iter().map(|(h, _)| h).collect();
        hosts.dedup();
        for host in hosts {
            let doc = self.backend().layout(host).filter(|l| l.loaded).map(|l| l.doc);
            for w in self.backend().workspaces(host) {
                if !self.icon_visible.iter().any(|(h, id)| h == host && *id == w.id) {
                    continue;
                }
                let space = doc.as_ref().and_then(|d| d.space(&w.id));
                let machine = space.and_then(|s| s.machine()).filter(|m| !m.is_empty()).map(str::to_string);
                let places: Vec<(Option<String>, String)> = if space.is_some() {
                    let cwd = w.terminals.iter().map(|t| t.cwd.trim()).find(|c| !c.is_empty()).unwrap_or(w.cwd.trim());
                    (!cwd.is_empty()).then(|| (machine.clone(), cwd.to_string())).into_iter().collect()
                } else {
                    w.terminals.iter().filter_map(|t| Self::terminal_place(machine.as_deref(), t)).collect()
                };
                for (m, cwd) in places {
                    let p = (host.clone(), m, cwd);
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
        }
        out
    }

    /// The icon last read for a place ("" for none).
    pub(super) fn icon_at(&self, host: &str, machine: Option<&str>, cwd: &str) -> String {
        let key = (host.to_string(), machine.filter(|m| !m.is_empty()).map(str::to_string), cwd.trim().to_string());
        self.icon_book.get(&key).map(|s| s.icon.clone()).unwrap_or_default()
    }

    /// Whether a host's core answers `project.icon`.
    fn icons_offered(&self, host: &str) -> bool {
        self.backend().server_info(host).is_some_and(|s| s.features.iter().any(|f| f == project_icons::FEATURE))
    }

    /// Asks the places that are due, a few per host at a time.
    pub(super) fn poll_icons(&mut self, now: f64) {
        if self.icon_visible.is_empty() || now - self.icons_polled_at < 1_000.0 {
            return;
        }
        self.icons_polled_at = now;
        let wanted = self.wanted_places();
        let mut busy: BTreeMap<HostId, usize> = BTreeMap::new();
        for (k, s) in &self.icon_book {
            if s.busy {
                *busy.entry(k.0.clone()).or_default() += 1;
            }
        }
        for place in &wanted {
            let host = &place.0;
            if !self.backend().state(host).is_connected() || !self.icons_offered(host) || busy.get(host).copied().unwrap_or(0) >= project_icons::AT_ONCE {
                continue;
            }
            let slot = self.icon_book.entry(place.clone()).or_default();
            if slot.busy || (slot.checked > 0.0 && now - slot.checked < project_icons::REFRESH_MS) {
                continue;
            }
            slot.checked = now.max(1.0);
            let params = project_icons::params(&place.2, place.1.as_deref());
            if let Ok(token) = self.backend_mut().rpc(host, project_icons::METHOD, params) {
                self.icon_calls.insert((host.clone(), token), place.clone());
                if let Some(s) = self.icon_book.get_mut(place) {
                    s.busy = true;
                }
                *busy.entry(host.clone()).or_default() += 1;
            }
        }
        if self.icon_book.len() > KEPT {
            let mut idle: Vec<(f64, IconPlace)> =
                self.icon_book.iter().filter(|(k, s)| !s.busy && !wanted.contains(k)).map(|(k, s)| (s.checked, k.clone())).collect();
            idle.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, k) in idle.into_iter().take(self.icon_book.len() - KEPT) {
                self.icon_book.remove(&k);
            }
        }
    }

    /// Whether an rpc answer is one of these calls; it is handled if so.
    pub(super) fn icon_answer(&mut self, host: &str, token: u64, result: &Result<String, String>) -> bool {
        let Some(place) = self.icon_calls.remove(&(host.to_string(), token)) else { return false };
        self.icons_polled_at = f64::NEG_INFINITY;
        let Some(slot) = self.icon_book.get_mut(&place) else { return true };
        slot.busy = false;
        match result.as_deref().map_err(|e| e.to_string()).and_then(project_icons::from_answer) {
            Ok(Some(url)) => slot.icon = url,
            Ok(None) => slot.icon.clear(),
            // The machine away, an old machine, a refusal: keep what it showed, ask again later.
            Err(_) => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: f64 = 1_800_007_200_000.0;

    fn demo(old_core: bool) -> AppCore {
        let mut app = AppCore::default();
        app.mock.old_core = old_core;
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
        let all: Vec<(HostId, String)> = app
            .all_configs()
            .iter()
            .flat_map(|h| app.backend().workspaces(&h.id).into_iter().map(|w| (h.id.clone(), w.id)).collect::<Vec<_>>())
            .collect();
        app.set_icon_visible(all);
    }

    fn section_icon(app: &AppCore, host: &str, space: &str) -> String {
        let v = app.home(&HomeQuery::default());
        let key = format!("{host}{}{space}", crate::model::KEY_SEP);
        v.hosts.iter().flat_map(|h| &h.workspaces).find(|w| w.key == key).map(|w| w.icon.clone()).expect("the section")
    }

    #[test]
    fn the_sidebar_reads_each_visible_spaces_project_icon_once_in_a_while() {
        let mut app = demo(false);
        // Nothing visible: nothing asked, every space keeps its letter.
        let t = settle(&mut app, T0 + 1_000.0);
        assert_eq!(app.mock.icon_calls, 0);
        assert_eq!(section_icon(&app, "demostudio", "storefront"), "");
        visible_all(&mut app);
        let t = settle(&mut app, t);
        let sf = section_icon(&app, "demostudio", "storefront");
        assert!(sf.starts_with("data:image/svg+xml;base64,"), "{sf}");
        let ds = section_icon(&app, "demostudio", "design-system");
        assert!(ds.starts_with("data:image/svg+xml;base64,") && ds != sf, "each project its own");
        // A space whose folder is in no project with an icon keeps its letter.
        assert_eq!(section_icon(&app, "demostaging", "deploys"), "");
        // Not asked again before its time, asked again after it.
        let calls = app.mock.icon_calls;
        assert!(calls > 0);
        let t = settle(&mut app, t);
        assert_eq!(app.mock.icon_calls, calls);
        settle(&mut app, t + project_icons::REFRESH_MS);
        assert!(app.mock.icon_calls > calls);
    }

    #[test]
    fn a_core_without_project_icon_is_never_asked_and_its_spaces_keep_their_letters() {
        let mut app = demo(true);
        visible_all(&mut app);
        let t = settle(&mut app, T0 + 1_000.0);
        settle(&mut app, t + project_icons::REFRESH_MS);
        assert_eq!(app.mock.icon_calls, 0);
        assert_eq!(section_icon(&app, "demostudio", "storefront"), "");
    }

    #[test]
    fn a_failed_answer_keeps_what_was_shown_and_a_none_clears_it() {
        let mut app = demo(false);
        visible_all(&mut app);
        settle(&mut app, T0 + 1_000.0);
        let shown = section_icon(&app, "demostudio", "storefront");
        assert!(!shown.is_empty());
        let place = app.icon_book.keys().find(|k| k.0 == "demostudio" && k.2.ends_with("/code/storefront")).cloned().expect("asked");
        app.icon_calls.insert(("demostudio".into(), 77), place.clone());
        assert!(app.icon_answer("demostudio", 77, &Err("needs_update: the machine's rgn is older".into())));
        assert_eq!(section_icon(&app, "demostudio", "storefront"), shown, "an old machine or a lost line keeps it");
        app.icon_calls.insert(("demostudio".into(), 78), place);
        assert!(app.icon_answer("demostudio", 78, &Ok(r#"{"root":"/home/dev/code/storefront","icon":null}"#.into())));
        assert_eq!(section_icon(&app, "demostudio", "storefront"), "", "the icon was removed");
        // An answer to a call this book did not make is someone else's.
        assert!(!app.icon_answer("demostudio", 79, &Ok("{}".into())));
    }

    #[test]
    fn a_terminals_place_is_its_machines_when_its_address_names_one() {
        let app = demo(false);
        let any = app.backend().workspaces("demostudio").into_iter().flat_map(|w| w.terminals).next().expect("a terminal");
        let t = |id: &str, cwd: &str| crate::model::Terminal { id: id.into(), cwd: cwd.into(), ..any.clone() };
        assert_eq!(AppCore::terminal_place(None, &t("t1", "/srv/app")), Some((None, "/srv/app".into())));
        assert_eq!(AppCore::terminal_place(Some("vps"), &t("t1", "/srv/app")), Some((Some("vps".into()), "/srv/app".into())));
        assert_eq!(AppCore::terminal_place(None, &t("box/t3", "/w")), Some((Some("box".into()), "/w".into())));
        assert_eq!(AppCore::terminal_place(None, &t("t1", "  ")), None);
    }
}
