//! File paths in a terminal as links to the file manager (docs/file-links.md): what the core's
//! `terminal.paths` answers, and the address a confirmed path opens at.
//!
//! A terminal on this computer opens the path itself. A terminal on another machine opens
//! `sftp://user@host/path` (the "File Manager Link" setting's template), which the system's file
//! manager mounts over SSH: the host is the one the app connects to (the ssh target's host, else the
//! paired address), the user the setting's, else the ssh target's, else the one the core runs as.
//!
//! A core older than `terminal.paths` cannot say whether a path exists: the paths are then links
//! without that check ([`unverified`]): absolute and `~/` paths always, `./`, `../` and `dir/file.ext`
//! when the terminal's folder is known. The user is then the one the core's home names
//! (`/home/pat` is `pat`), else this computer's login, so a click still opens `sftp://user@host/path`
//! with nothing to set up.

use serde_json::Value;

/// The hello feature of a core that answers [`METHOD`].
pub const FEATURE: &str = "terminal_paths";
/// The core call that says whether paths exist where a terminal runs.
pub const METHOD: &str = "terminal.paths";
/// The default link template.
pub const DEFAULT_TEMPLATE: &str = "sftp://{user}@{host}{port}{path}";

/// The "File Manager Link" setting (Settings > Terminal): a template and the parts it fills in. An
/// empty field is worked out from the connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkSettings {
    /// `{user}`, `{host}`, `{port}` (`:N`, or nothing) and `{path}` (percent-encoded) are filled in.
    pub template: String,
    pub user: String,
    pub host: String,
    pub port: String,
}

/// Where a terminal runs, as far as a link to its files goes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Machine {
    /// The terminal runs on this computer (its core is reached at a local socket).
    pub local: bool,
    /// The terminal belongs to a machine the core reaches itself (`machine/tN`): the paired
    /// address is not that machine's.
    pub routed: bool,
    /// The paired address the app dials (a host name or an IP literal, no port).
    pub address: String,
    /// The ssh target the app reaches the core through (`user@host`, an alias), when it does.
    pub ssh_target: String,
    /// The user the core runs as and its machine's host name, from its last `terminal.paths` answer.
    pub core_user: String,
    pub core_host: String,
    /// The core user's home as the core's hello reported it (`/home/pat`): names the user when no
    /// answer did (a core older than `terminal.paths`). Empty for a machine the core reaches itself.
    pub home: String,
    /// The machine part of a `machine/tN` terminal (the name the core reaches it by): its host when
    /// nothing better is known.
    pub machine_name: String,
    /// This computer's login name, the user of last resort (`USER`, `LOGNAME`, `USERNAME`).
    pub local_user: String,
}

/// One answer of [`METHOD`]: each path asked and, when it exists, its absolute path and whether
/// it is a folder; and the core's user and host name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub user: String,
    pub host: String,
    pub entries: Vec<(String, Option<(String, bool)>)>,
    /// The core checked each path (`terminal.paths`). `false`: a core without the call, whose paths
    /// are links without that check ([`unverified`]).
    pub checked: bool,
}

/// The call's parameters.
pub fn params(terminal: &str, paths: &[String]) -> String {
    serde_json::json!({"terminal": terminal, "paths": paths}).to_string()
}

/// Reads an answer of [`METHOD`].
pub fn from_answer(text: &str) -> Result<Answer, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not an answer: {e}"))?;
    let entries = v["entries"].as_array().ok_or("no entries in the answer")?;
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    Ok(Answer {
        checked: true,
        user: s(&v["user"]),
        host: s(&v["host"]),
        entries: entries
            .iter()
            .map(|e| {
                let abs = s(&e["abs"]);
                let found = (e["exists"].as_bool() == Some(true) && abs.starts_with('/')).then(|| (abs, e["kind"] == "dir"));
                (s(&e["path"]), found)
            })
            .collect(),
    })
}

/// `abs` percent-encoded for a URL's path: every byte but the unreserved ones, `/` and the
/// sub-delimiters a file name may hold is `%XX` (a space, `%`, `#`, `?`, any non-ASCII byte).
pub fn encode_path(abs: &str) -> String {
    let mut out = String::with_capacity(abs.len());
    for b in abs.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/!$&'()*+,;=:@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The user, host and port a link to `machine` names, the setting's first.
pub fn parts(settings: &LinkSettings, machine: &Machine) -> (String, String, String) {
    let (ssh_user, ssh_host) = match machine.ssh_target.trim().rsplit_once('@') {
        Some((u, h)) => (u.to_string(), h.to_string()),
        None => (String::new(), machine.ssh_target.trim().to_string()),
    };
    let pick = |a: &str, rest: &[&str]| -> String {
        std::iter::once(a).chain(rest.iter().copied()).map(str::trim).find(|s| !s.is_empty()).unwrap_or_default().to_string()
    };
    let home_user = user_of_home(&machine.home);
    let user = pick(&settings.user, &[&ssh_user, &machine.core_user, &home_user, &machine.local_user]);
    let host = if machine.routed {
        let name = if valid_host(machine.machine_name.trim()) { machine.machine_name.as_str() } else { "" };
        pick(&settings.host, &[&machine.core_host, name])
    } else {
        pick(&settings.host, &[&ssh_host, &machine.address, &machine.core_host])
    };
    let port = settings.port.trim().to_string();
    (user, host, port)
}

/// The address a confirmed path `abs` on `machine` opens at: the template with its parts filled in.
/// An IPv6 literal is bracketed, a missing user leaves no `@`, and a template without `{path}` or a
/// scheme is replaced by the default.
pub fn link(settings: &LinkSettings, machine: &Machine, abs: &str) -> Result<String, String> {
    let (user, host, port) = parts(settings, machine);
    if host.is_empty() {
        return Err("no host for the link: set one in Settings > Terminal > File Manager Link".into());
    }
    if !port.is_empty() && port.parse::<u16>().ok().is_none_or(|p| p == 0) {
        return Err(format!("the port {port:?} is not a port number"));
    }
    // The host goes into the link as it is: only a name or an address, never a `/`, `@`, `?`, `#`,
    // a blank or a control character that would make the link point somewhere else (it can come
    // from the core's answer, for a machine the core reaches itself).
    if !valid_host(&host) {
        return Err(format!("the host {host:?} is not a host name or an address"));
    }
    let t = settings.template.trim();
    let template = if t.contains("{path}") && scheme_of(t).is_some_and(|s| scheme_allowed(&s)) { t } else { DEFAULT_TEMPLATE };
    let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host };
    let enc = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
    let mut out = template.to_string();
    if user.is_empty() {
        out = out.replace("{user}@", "");
    }
    out = out.replace("{user}", &enc(&user)).replace("{host}", &host).replace("{port}", &if port.is_empty() { String::new() } else { format!(":{port}") });
    Ok(out.replace("{path}", &encode_path(abs)))
}

/// The user a home folder names: `pat` of `/home/pat` or `/Users/pat`, `root` of `/root`; empty for
/// anything else (or a name with characters a user name has not).
pub fn user_of_home(home: &str) -> String {
    let home = home.trim_end_matches('/');
    if home == "/root" || home == "/var/root" {
        return "root".into();
    }
    let user = home.strip_prefix("/home/").or_else(|| home.strip_prefix("/Users/")).or_else(|| home.strip_prefix("/usr/home/")).unwrap_or_default();
    if !user.is_empty() && user.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) && !user.starts_with('-') { user.to_string() } else { String::new() }
}

/// This computer's login name (`USER`, else `LOGNAME`, else `USERNAME`), empty when none is set.
pub fn local_login() -> String {
    ["USER", "LOGNAME", "USERNAME"].iter().filter_map(|k| std::env::var(k).ok()).map(|v| v.trim().to_string()).find(|v| !v.is_empty()).unwrap_or_default()
}

/// What a path names without asking the core (a core older than `terminal.paths`): its absolute
/// form and whether it is a folder, or `None` when that cannot be told. An absolute path is itself;
/// `~/x` is under `home`; `./x`, `../x` and `dir/file.ext` are in `cwd`; `.` and `..` are cleaned. A
/// trailing `/` is a folder, anything else is taken for a file, which is only ever shown in its folder
/// (never opened), so a wrong guess shows the item selected rather than starting anything.
pub fn unverified(path: &str, cwd: &str, home: &str) -> Option<(String, bool)> {
    let joined = if path.starts_with('/') {
        path.to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        if !home.starts_with('/') {
            return None;
        }
        format!("{}/{rest}", home.trim_end_matches('/'))
    } else if path.starts_with('~') {
        return None;
    } else {
        if !cwd.starts_with('/') {
            return None;
        }
        format!("{}/{path}", cwd.trim_end_matches('/'))
    };
    let dir = path.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for p in joined.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let abs = format!("/{}", parts.join("/"));
    // The root itself is no link anyone printed on purpose.
    (abs != "/").then(|| (if dir { format!("{abs}/") } else { abs }, dir))
}

/// The answer a core without `terminal.paths` stands for: every path [`unverified`] can place, and
/// the user its home names.
pub fn unverified_answer(paths: &[String], cwd: &str, home: &str) -> Answer {
    Answer {
        user: user_of_home(home),
        host: String::new(),
        entries: paths.iter().map(|p| (p.clone(), unverified(p, cwd, home))).collect(),
        checked: false,
    }
}

/// The scheme of `url` (`sftp` of `sftp://…`, lowercased) when it has a well-formed one: a letter,
/// then letters, digits, `+`, `-` or `.` (RFC 3986), then `://`. A leading `-` (an option to the
/// opener) or a blank is never one.
pub fn scheme_of(url: &str) -> Option<String> {
    let (s, _) = url.split_once("://")?;
    let mut b = s.bytes();
    let first = b.next()?;
    (first.is_ascii_alphabetic() && b.all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c))).then(|| s.to_ascii_lowercase())
}

/// Whether a link may use `scheme`: never one that runs script or carries its own content.
pub fn scheme_allowed(scheme: &str) -> bool {
    !matches!(scheme, "javascript" | "vbscript" | "data" | "jar")
}

/// A host name, an IPv4 address or an IPv6 literal (bracketed or not, with a `%zone`).
fn valid_host(host: &str) -> bool {
    let inner = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    !inner.is_empty() && !inner.starts_with('-') && inner.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._:%".contains(&b))
}

/// The folder a file is in (`/` for a file at the root).
pub fn parent(abs: &str) -> String {
    match abs.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((dir, _)) => dir.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote() -> Machine {
        Machine { address: "box.example".into(), core_user: "dev".into(), core_host: "box".into(), ..Default::default() }
    }

    #[test]
    fn a_path_is_percent_encoded_for_the_url() {
        assert_eq!(encode_path("/home/u/a b/#1?.txt"), "/home/u/a%20b/%231%3F.txt");
        assert_eq!(encode_path("/x/100%/é"), "/x/100%25/%C3%A9");
        assert_eq!(encode_path("/a-b_c.d~e/f(1)+g,h=i@j:k"), "/a-b_c.d~e/f(1)+g,h=i@j:k");
    }

    #[test]
    fn the_default_link_is_sftp_to_the_paired_host_as_the_cores_user() {
        let s = LinkSettings::default();
        assert_eq!(link(&s, &remote(), "/home/dev/shots/").unwrap(), "sftp://dev@box.example/home/dev/shots/");
        assert_eq!(link(&s, &remote(), "/home/dev/My Files/a.png").unwrap(), "sftp://dev@box.example/home/dev/My%20Files/a.png");
    }

    #[test]
    fn the_ssh_target_names_the_user_and_host() {
        let m = Machine { ssh_target: "pat@build.example".into(), ..remote() };
        assert_eq!(link(&LinkSettings::default(), &m, "/srv").unwrap(), "sftp://pat@build.example/srv");
        let m = Machine { ssh_target: "buildbox".into(), ..remote() };
        assert_eq!(link(&LinkSettings::default(), &m, "/srv").unwrap(), "sftp://dev@buildbox/srv", "an ssh alias is a host the file manager's ssh knows");
    }

    #[test]
    fn the_setting_wins_and_fills_the_template() {
        let s = LinkSettings { template: "sftp://{user}@{host}{port}{path}".into(), user: "me".into(), host: "files.example".into(), port: "2222".into() };
        assert_eq!(link(&s, &remote(), "/a").unwrap(), "sftp://me@files.example:2222/a");
        let s = LinkSettings { template: "fish://{host}{path}".into(), ..Default::default() };
        assert_eq!(link(&s, &remote(), "/a b").unwrap(), "fish://box.example/a%20b");
        // A template that cannot make a link falls back to the default.
        let s = LinkSettings { template: "no path here".into(), ..Default::default() };
        assert_eq!(link(&s, &remote(), "/a").unwrap(), "sftp://dev@box.example/a");
        let s = LinkSettings { port: "22x".into(), ..Default::default() };
        assert!(link(&s, &remote(), "/a").is_err());
    }

    #[test]
    fn odd_hosts_and_users() {
        let m = Machine { address: "2001:db8::1".into(), ..remote() };
        assert_eq!(link(&LinkSettings::default(), &m, "/a").unwrap(), "sftp://dev@[2001:db8::1]/a");
        let m = Machine { core_user: String::new(), ..remote() };
        assert_eq!(link(&LinkSettings::default(), &m, "/a").unwrap(), "sftp://box.example/a", "no user: no @");
        let s = LinkSettings { user: "a b@c".into(), ..Default::default() };
        assert_eq!(link(&s, &remote(), "/a").unwrap(), "sftp://a%20b%40c@box.example/a");
        // A machine the core reaches itself is named by that machine's own host name.
        let m = Machine { routed: true, ..remote() };
        assert_eq!(link(&LinkSettings::default(), &m, "/a").unwrap(), "sftp://dev@box/a");
        let m = Machine { address: String::new(), core_host: String::new(), ..remote() };
        assert!(link(&LinkSettings::default(), &m, "/a").is_err());
    }

    /// What a core answers, or a setting says, cannot turn the link into another place or an option.
    #[test]
    fn a_link_cannot_be_steered_elsewhere() {
        // A host name with URL syntax in it (from a core's answer for a routed machine) is refused.
        for bad in ["evil.example/x?", "a@b", "h#x", "h x", "h\nx", "-oProxyCommand=x", "h/..", ""] {
            let m = Machine { routed: true, core_host: bad.into(), ..remote() };
            assert!(link(&LinkSettings::default(), &m, "/a").is_err(), "{bad:?}");
        }
        let s = LinkSettings { host: "fe80::1%eth0".into(), ..Default::default() };
        assert_eq!(link(&s, &remote(), "/a").unwrap(), "sftp://dev@[fe80::1%eth0]/a");
        // A template whose scheme is no scheme, starts an option, or runs script falls back to the default.
        for t in ["-x://{host}{path}", "1x://{host}{path}", "javascript://{host}{path}", "JavaScript://{path}", " ://{path}", "data://{path}"] {
            let s = LinkSettings { template: t.into(), ..Default::default() };
            assert_eq!(link(&s, &remote(), "/a").unwrap(), "sftp://dev@box.example/a", "{t:?}");
        }
        // The port is a port number.
        for p in ["0", "65536", "-1", "22 "] {
            let s = LinkSettings { port: p.into(), ..Default::default() };
            assert_eq!(link(&s, &remote(), "/a").is_err(), p != "22 ", "{p:?}");
        }
        // A path's own bytes never end the path part (newline, `#`, `?`, quote).
        assert_eq!(link(&LinkSettings::default(), &remote(), "/a\nb#c?d\"e").unwrap(), "sftp://dev@box.example/a%0Ab%23c%3Fd%22e");
        assert_eq!(scheme_of("sftp://x"), Some("sftp".into()));
        assert_eq!(scheme_of("/a://b"), None);
    }

    /// A core older than `terminal.paths` (Pat's case: the app updated, the core where the terminal runs
    /// not): its paths are links without the check, and the link names a user with nothing set.
    #[test]
    fn an_older_core_s_paths_are_placed_without_asking() {
        let home = "/home/pat";
        assert_eq!(unverified("/home/pat/regina-viewport-shots/", "", home), Some(("/home/pat/regina-viewport-shots/".into(), true)));
        assert_eq!(unverified("/home/pat/shots/a.png", "", home), Some(("/home/pat/shots/a.png".into(), false)));
        assert_eq!(unverified("~/notes/", "", home), Some(("/home/pat/notes/".into(), true)));
        assert_eq!(unverified("~/notes", "", ""), None, "no home: ~ cannot be placed");
        assert_eq!(unverified("~other/x", "/w", home), None);
        assert_eq!(unverified("./src/main.rs", "/w/app", home), Some(("/w/app/src/main.rs".into(), false)));
        assert_eq!(unverified("../up/x/", "/w/app", home), Some(("/w/up/x/".into(), true)));
        assert_eq!(unverified("src/lib.rs", "/w", home), Some(("/w/src/lib.rs".into(), false)));
        assert_eq!(unverified("./x", "", home), None, "no folder: a relative path is skipped");
        assert_eq!(unverified("/a/./b/../c", "", home), Some(("/a/c".into(), false)));
        assert_eq!(unverified("/..", "", home), None);
        let a = unverified_answer(&["/home/pat/x/".into(), "./y".into()], "", home);
        assert!(!a.checked);
        assert_eq!(a.user, "pat");
        assert_eq!(a.entries, vec![("/home/pat/x/".into(), Some(("/home/pat/x/".into(), true))), ("./y".into(), None)]);
        assert!(from_answer(r#"{"entries":[]}"#).unwrap().checked);
    }

    /// Every connection mode names a host and a user, with nothing set in Settings.
    #[test]
    fn user_and_host_in_every_connection_mode() {
        let s = LinkSettings::default();
        let shots = "/home/pat/regina-viewport-shots/";
        // A paired address only, an older core (no answer): the user from the core's home.
        let m = Machine { address: "100.64.1.2".into(), home: "/home/pat".into(), local_user: "laptop".into(), ..Default::default() };
        assert_eq!(link(&s, &m, shots).unwrap(), "sftp://pat@100.64.1.2/home/pat/regina-viewport-shots/");
        // A tailnet or DNS name.
        let m = Machine { address: "devbox.tail1234.ts.net".into(), home: "/home/pat".into(), ..Default::default() };
        assert_eq!(link(&s, &m, shots).unwrap(), "sftp://pat@devbox.tail1234.ts.net/home/pat/regina-viewport-shots/");
        // No home either: this computer's login.
        let m = Machine { address: "10.0.0.5".into(), local_user: "laptop".into(), ..Default::default() };
        assert_eq!(link(&s, &m, "/srv/x").unwrap(), "sftp://laptop@10.0.0.5/srv/x");
        // An ssh target names both; an alias names the host, the home the user.
        let m = Machine { ssh_target: "ops@build.example".into(), address: "127.0.0.1".into(), home: "/home/pat".into(), ..Default::default() };
        assert_eq!(link(&s, &m, "/srv").unwrap(), "sftp://ops@build.example/srv");
        let m = Machine { ssh_target: "buildbox".into(), home: "/home/pat".into(), ..Default::default() };
        assert_eq!(link(&s, &m, "/srv").unwrap(), "sftp://pat@buildbox/srv");
        // The core's own answer wins over its home.
        let m = Machine { address: "box".into(), core_user: "dev".into(), home: "/home/pat".into(), ..Default::default() };
        assert_eq!(link(&s, &m, "/a").unwrap(), "sftp://dev@box/a");
        // A machine the core reaches itself, before (or without) any answer: its name, this login.
        let m = Machine { routed: true, address: "hub.example".into(), machine_name: "gpu-1".into(), local_user: "laptop".into(), ..Default::default() };
        assert_eq!(link(&s, &m, "/data").unwrap(), "sftp://laptop@gpu-1/data");
        let m = Machine { routed: true, machine_name: "bad name/x".into(), ..Default::default() };
        assert!(link(&s, &m, "/data").is_err(), "a machine name that is no host name is not used");
        assert_eq!(user_of_home("/Users/pat/"), "pat");
        assert_eq!(user_of_home("/root"), "root");
        assert_eq!(user_of_home("/srv/svc"), "");
        assert_eq!(user_of_home("/home/a b"), "");
    }

    #[test]
    fn answers_are_read() {
        let a = from_answer(r#"{"cwd":"/w","user":"dev","host":"box","entries":[
            {"path":"a.txt","abs":"/w/a.txt","exists":true,"kind":"file"},
            {"path":"d","abs":"/w/d","exists":true,"kind":"dir"},
            {"path":"x","abs":"/w/x","exists":false,"kind":""},
            {"path":"~u/x","abs":"","exists":false,"kind":""}]}"#)
        .unwrap();
        assert_eq!((a.user.as_str(), a.host.as_str()), ("dev", "box"));
        assert_eq!(a.entries, vec![
            ("a.txt".into(), Some(("/w/a.txt".into(), false))),
            ("d".into(), Some(("/w/d".into(), true))),
            ("x".into(), None),
            ("~u/x".into(), None),
        ]);
        assert!(from_answer("{}").is_err());
        assert_eq!(parent("/a/b.txt"), "/a");
        assert_eq!(parent("/b.txt"), "/");
        assert_eq!(params("t1", &["/a".into()]), r#"{"paths":["/a"],"terminal":"t1"}"#);
    }
}
