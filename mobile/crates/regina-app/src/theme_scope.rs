//! Themes set for one tab, one space or one host, over the app's theme (Settings > Themes).
//!
//! The view keeps the choices as one persisted list of entries (`themeScopes`, kept with the app on
//! this device: no host document and no protocol change), each `kind|host|space|tab|theme`:
//!
//! - `tab|<host>|<space>|<tab>|<theme>`: one tab. `<tab>` is the tab's id in its space's document, or the
//!   terminal's key for a terminal no tab holds (its space is then empty).
//! - `space|<host>|<space>||<theme>`: every tab of a space.
//! - `host|<host>|||<theme>`: every tab of a host.
//!
//! A terminal is drawn in the first of its tab's, its space's and its host's theme that is set and still
//! exists, else in the app's theme. It is resolved each time a terminal is drawn, so a change to a space
//! or a host reaches every tab under it that has no theme of its own, and taking one away falls back up.

/// The scope of an entry: one tab, one space or one host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tab,
    Space,
    Host,
}

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Kind::Tab => "tab",
            Kind::Space => "space",
            Kind::Host => "host",
        }
    }
}

/// Where a terminal sits: its host, its space ("" for none) and its tab (its id, or the terminal's key
/// for a terminal no tab holds).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub host: String,
    pub space: String,
    pub tab: String,
}

/// The entry's key, without the theme: what a new choice for the same scope replaces.
pub fn key(kind: Kind, host: &str, space: &str, tab: &str) -> String {
    match kind {
        Kind::Tab => format!("tab|{host}|{space}|{tab}"),
        Kind::Space => format!("space|{host}|{space}|"),
        Kind::Host => format!("host|{host}||"),
    }
}

/// The theme set for exactly this scope ("" when none).
pub fn get<'a>(scopes: &'a [String], kind: Kind, host: &str, space: &str, tab: &str) -> &'a str {
    let k = format!("{}|", key(kind, host, space, tab));
    scopes.iter().rev().find_map(|e| e.strip_prefix(k.as_str())).unwrap_or("")
}

/// The list with this scope's theme set to `theme`, or taken away when `theme` is "".
pub fn set(scopes: &[String], kind: Kind, host: &str, space: &str, tab: &str, theme: &str) -> Vec<String> {
    let k = format!("{}|", key(kind, host, space, tab));
    let mut out: Vec<String> = scopes.iter().filter(|e| !e.starts_with(k.as_str())).cloned().collect();
    if !theme.is_empty() {
        out.push(format!("{k}{theme}"));
    }
    out
}

/// The theme a terminal at `place` is drawn in: its tab's, else its space's, else its host's, else
/// `global`. A choice whose theme no longer exists (`known` says no: a theme file since removed) is
/// passed over, as if unset.
pub fn resolve(scopes: &[String], place: &Place, global: &str, known: impl Fn(&str) -> bool) -> String {
    let mut chain = Vec::with_capacity(3);
    if !place.tab.is_empty() {
        chain.push(get(scopes, Kind::Tab, &place.host, &place.space, &place.tab));
    }
    if !place.space.is_empty() {
        chain.push(get(scopes, Kind::Space, &place.host, &place.space, ""));
    }
    if !place.host.is_empty() {
        chain.push(get(scopes, Kind::Host, &place.host, "", ""));
    }
    chain.into_iter().find(|t| !t.is_empty() && known(t)).unwrap_or(global).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place() -> Place {
        Place { host: "h1".into(), space: "s1".into(), tab: "t1".into() }
    }
    fn all(_: &str) -> bool {
        true
    }

    #[test]
    fn a_tab_beats_its_space_which_beats_its_host_which_beats_the_app() {
        let p = place();
        let mut s: Vec<String> = Vec::new();
        assert_eq!(resolve(&s, &p, "global", all), "global");
        s = set(&s, Kind::Host, "h1", "", "", "host-theme");
        assert_eq!(resolve(&s, &p, "global", all), "host-theme");
        s = set(&s, Kind::Space, "h1", "s1", "", "space-theme");
        assert_eq!(resolve(&s, &p, "global", all), "space-theme");
        s = set(&s, Kind::Tab, "h1", "s1", "t1", "tab-theme");
        assert_eq!(resolve(&s, &p, "global", all), "tab-theme");
        // Another tab of the same space has no theme of its own: the space's.
        let other = Place { tab: "t2".into(), ..place() };
        assert_eq!(resolve(&s, &other, "global", all), "space-theme");
        // Another space of the host: the host's.
        let elsewhere = Place { space: "s2".into(), tab: "t9".into(), ..place() };
        assert_eq!(resolve(&s, &elsewhere, "global", all), "host-theme");
        // Another host: the app's.
        let away = Place { host: "h2".into(), ..place() };
        assert_eq!(resolve(&s, &away, "global", all), "global");
    }

    #[test]
    fn taking_a_choice_away_falls_back_up_the_chain() {
        let p = place();
        let mut s = set(&[], Kind::Host, "h1", "", "", "host-theme");
        s = set(&s, Kind::Space, "h1", "s1", "", "space-theme");
        s = set(&s, Kind::Tab, "h1", "s1", "t1", "tab-theme");
        s = set(&s, Kind::Tab, "h1", "s1", "t1", "");
        assert_eq!(resolve(&s, &p, "global", all), "space-theme");
        s = set(&s, Kind::Space, "h1", "s1", "", "");
        assert_eq!(resolve(&s, &p, "global", all), "host-theme");
        s = set(&s, Kind::Host, "h1", "", "", "");
        assert_eq!(resolve(&s, &p, "global", all), "global");
        assert!(s.is_empty());
    }

    #[test]
    fn a_new_choice_replaces_the_old_one_for_the_same_scope() {
        let s = set(&[], Kind::Space, "h1", "s1", "", "a");
        let s = set(&s, Kind::Space, "h1", "s1", "", "b");
        assert_eq!(s, vec!["space|h1|s1||b".to_string()]);
        assert_eq!(get(&s, Kind::Space, "h1", "s1", ""), "b");
        // A space id that starts like another is not the other.
        assert_eq!(get(&s, Kind::Space, "h1", "s", ""), "");
    }

    #[test]
    fn a_removed_theme_is_passed_over() {
        let p = place();
        let s = set(&set(&[], Kind::Host, "h1", "", "", "kept"), Kind::Tab, "h1", "s1", "t1", "gone");
        assert_eq!(resolve(&s, &p, "global", |t| t != "gone"), "kept");
    }

    #[test]
    fn a_loose_terminal_has_a_tab_choice_and_no_space() {
        let p = Place { host: "h1".into(), space: String::new(), tab: "h1~7".into() };
        let s = set(&set(&[], Kind::Host, "h1", "", "", "host-theme"), Kind::Tab, "h1", "", "h1~7", "mine");
        assert_eq!(resolve(&s, &p, "global", all), "mine");
    }
}
