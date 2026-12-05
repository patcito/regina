//! A space's git, as 0.1.27's sidebar and worktree dialog read it (`app/defaults/mods/spaces`
//! and `mods/worktree` in v0.1.27): which repo and branch the folder of its first terminal is
//! in, how far it is ahead of or behind its upstream, the repo's checkouts, and where a new
//! worktree goes. Everything here is pure: the calls are `machine.exec` runs of `git` on the
//! space's machine ([`crate::exec`]), made and answered by [`crate::core::AppCore`].

use crate::exec::ExecCall;
use std::collections::BTreeMap;

/// How often a visible space's git is read again (0.1.27's `FALLBACK` was 60 s).
pub const REFRESH_MS: f64 = 45_000.0;

/// The setting's default (`worktrees.directory` in settings.json).
pub const DEFAULT_ROOT: &str = "~/.regina/worktrees";

/// One place's git.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitInfo {
    /// The checkout's top folder.
    pub top: String,
    /// The repo's own git folder (`--git-common-dir`): the same for all its checkouts.
    pub common: String,
    /// The repo's name (0.1.27's `repoName`).
    pub name: String,
    /// The branch, or `(detached)`.
    pub branch: String,
    /// A linked worktree, not the repo's main checkout.
    pub linked: bool,
    pub ahead: u32,
    pub behind: u32,
}

/// The one look at a place: its top, its repo and its branch, in one `git rev-parse`.
pub fn look_call(cwd: &str, on: Option<&str>) -> ExecCall {
    ExecCall::git(cwd, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir", "--abbrev-ref", "HEAD"], on)
}

/// How far it is from its upstream (fails without one: then 0 and 0).
pub fn counts_call(cwd: &str, on: Option<&str>) -> ExecCall {
    ExecCall::git(cwd, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"], on)
}

/// `look_call`'s answer: three lines, top, git folder, branch (`HEAD` when detached).
pub fn parse_look(stdout: &str) -> Option<GitInfo> {
    let mut lines = stdout.lines().map(str::trim_end);
    let top = lines.next().filter(|l| !l.is_empty())?.to_string();
    let common = lines.next().filter(|l| !l.is_empty())?.to_string();
    let branch = match lines.next().map(str::trim) {
        Some("HEAD") | Some("") | None => "(detached)".to_string(),
        Some(b) => b.to_string(),
    };
    let linked = common != format!("{}/.git", top.trim_end_matches('/'));
    Some(GitInfo { name: repo_name(&common), top, common, branch, linked, ahead: 0, behind: 0 })
}

/// Whether git said the folder is in no repo (else a failure is asked about again later).
pub fn not_a_repo(stderr: &str) -> bool {
    stderr.to_ascii_lowercase().contains("not a git repository")
}

/// `rev-list --left-right --count`: `ahead<TAB>behind`.
pub fn parse_counts(stdout: &str) -> Option<(u32, u32)> {
    let mut it = stdout.split_whitespace().map(|w| w.parse::<u32>());
    match (it.next(), it.next(), it.next()) {
        (Some(Ok(a)), Some(Ok(b)), None) => Some((a, b)),
        _ => None,
    }
}

fn base(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// A repo's name from its git folder: the folder holding `.git`, a bare repo's own name, or the
/// folder holding a hidden bare repo (`<project>/.bare`).
pub fn repo_name(common: &str) -> String {
    let common = common.trim_end_matches('/');
    if let Some(main) = common.strip_suffix("/.git") {
        return base(main).to_string();
    }
    let own = base(common);
    if own == ".bare" {
        return base(&common[..common.len() - own.len() - 1]).to_string();
    }
    own.strip_suffix(".git").unwrap_or(own).to_string()
}

/// The main checkout's folder of a repo (`<main>/.git` is its git folder).
pub fn main_of(common: &str) -> String {
    let common = common.trim_end_matches('/');
    common.strip_suffix("/.git").unwrap_or(common).to_string()
}

/// A branch's folder name (0.1.27's `slug`): letters, digits, `.`, `_` and `-` kept, every run of
/// anything else one `-`, none at the ends; a name of symbols only is hashed so two do not share
/// a folder. (0.1.27 NFC-normalized the name first; this does not.)
pub fn slug(branch: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in branch.chars() {
        if c.is_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    let name = out.trim_matches('-');
    if !name.is_empty() {
        return name.to_string();
    }
    let mut hash: u32 = 2_166_136_261;
    for c in branch.chars() {
        hash = (hash ^ c as u32).wrapping_mul(16_777_619);
    }
    format!("branch-{hash:08x}")
}

/// Where worktrees go on that machine: the setting with `~` as its home, absolute, no trailing slash.
pub fn root(setting: &str, home: &str) -> Result<String, String> {
    let directory = if setting.trim().is_empty() { DEFAULT_ROOT } else { setting };
    let mut path = directory.replace('\\', "/");
    if path == "~" || path.starts_with("~/") {
        let home = home.replace('\\', "/");
        let home = home.trim_end_matches('/');
        if home.is_empty() {
            return Err("Could not find the home folder.".into());
        }
        path = format!("{home}{}", &path[1..]);
    }
    let windows = path.len() > 2 && path.as_bytes()[0].is_ascii_alphabetic() && &path[1..3] == ":/";
    if !path.starts_with('/') && !windows {
        return Err("worktrees.directory must be an absolute path or start with ~/.".into());
    }
    Ok(path.trim_end_matches('/').to_string())
}

/// `<root>/<repo>/<slug(branch)>`.
pub fn worktree_path(root: &str, repo: &str, branch: &str) -> String {
    format!("{}/{}/{}", root.trim_end_matches('/'), repo, slug(branch))
}

/// The home folder printed by [`home_call`], or why not.
pub fn parse_home(stdout: &str) -> Option<String> {
    let h = stdout.trim();
    (!h.is_empty()).then(|| h.replace('\\', "/"))
}

/// The machine's `$HOME`, from its own shell (0.1.27's `exec("sh", ["-c", 'printf %s "$HOME"'])`).
pub fn home_call(on: Option<&str>) -> ExecCall {
    ExecCall { argv: vec!["sh".into(), "-c".into(), "printf %s \"$HOME\"".into()], on: on.map(str::to_string), ..Default::default() }
}

/// Home as `~` (git says C:/Users/x where Windows says C:\Users\x).
pub fn tilde(path: &str, home: &str) -> String {
    let p = path.replace('\\', "/");
    let h = home.replace('\\', "/");
    let h = h.trim_end_matches('/');
    if !h.is_empty() && (p == h || p.starts_with(&format!("{h}/"))) {
        format!("~{}", &p[h.len()..])
    } else {
        path.to_string()
    }
}

/// One checkout of a repo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout {
    pub path: String,
    /// `None` when detached.
    pub branch: Option<String>,
    pub main: bool,
    /// Its branch's last commit (unix seconds; 0: unknown).
    pub at: u64,
}

/// `git worktree list --porcelain`: each checkout, the first one the main; bare and prunable
/// ones left out.
pub fn parse_porcelain(text: &str) -> Vec<Checkout> {
    let mut out: Vec<Checkout> = Vec::new();
    for block in text.replace("\r\n", "\n").split("\n\n") {
        let lines: Vec<&str> = block.lines().collect();
        let Some(path) = lines.iter().find_map(|l| l.strip_prefix("worktree ")) else { continue };
        if lines.iter().any(|l| *l == "bare" || l.starts_with("prunable")) {
            continue;
        }
        let branch = lines.iter().find_map(|l| l.strip_prefix("branch ")).map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
        let main = out.is_empty();
        out.push(Checkout { path: path.to_string(), branch, main, at: 0 });
    }
    out
}

/// `git for-each-ref --format=%(refname:short)%09%(committerdate:unix) refs/heads`.
pub fn parse_refs(text: &str) -> BTreeMap<String, u64> {
    text.lines()
        .filter_map(|l| {
            let (b, at) = l.split_once('\t')?;
            Some((b.to_string(), at.trim().parse().unwrap_or(0)))
        })
        .collect()
}

pub fn list_call(main: &str, on: Option<&str>) -> ExecCall {
    ExecCall::git(main, &["worktree", "list", "--porcelain"], on)
}

pub fn refs_call(main: &str, on: Option<&str>) -> ExecCall {
    ExecCall::git(main, &["for-each-ref", "--format=%(refname:short)%09%(committerdate:unix)", "refs/heads"], on)
}

/// The checkouts with their dates, the main one first, then the most recently committed.
pub fn checkouts(porcelain: &str, refs: &str) -> Vec<Checkout> {
    let when = parse_refs(refs);
    let mut list = parse_porcelain(porcelain);
    for c in &mut list {
        c.at = c.branch.as_ref().and_then(|b| when.get(b)).copied().unwrap_or(0);
    }
    list.sort_by(|a, b| b.main.cmp(&a.main).then(b.at.cmp(&a.at)));
    list
}

/// `show-ref --verify --quiet refs/heads/<branch>`: exit 0 when the branch exists.
pub fn branch_exists_call(main: &str, branch: &str, on: Option<&str>) -> ExecCall {
    ExecCall::git(main, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")], on)
}

/// `worktree add`: an existing branch is checked out there, a new one starts from HEAD.
pub fn add_call(top: &str, path: &str, branch: &str, exists: bool, on: Option<&str>) -> ExecCall {
    let mut call = if exists {
        ExecCall::git(top, &["worktree", "add", path, branch], on)
    } else {
        ExecCall::git(top, &["worktree", "add", "-b", branch, path, "HEAD"], on)
    };
    call.timeout_secs = Some(600);
    call
}

/// What is wrong with a branch name before git is asked (git says the rest).
pub fn check_branch(branch: &str) -> Result<String, String> {
    let b = branch.trim();
    if b.is_empty() {
        return Err("Type a branch name.".into());
    }
    if b.starts_with('-') {
        return Err("A branch name cannot start with a dash.".into());
    }
    if b.chars().any(|c| c.is_control() || c == ' ') {
        return Err("A branch name cannot have spaces.".into());
    }
    Ok(b.to_string())
}

/// How long ago, as 0.1.27's dialog said it (`5m`, `3h`, `2d`, `4mo`).
pub fn ago(at_secs: u64, now_secs: u64) -> String {
    if at_secs == 0 {
        return String::new();
    }
    let d = now_secs.saturating_sub(at_secs) as f64;
    if d < 3600.0 {
        format!("{}m", (d / 60.0).round().max(1.0))
    } else if d < 86_400.0 {
        format!("{}h", (d / 3600.0).round())
    } else if d < 86_400.0 * 60.0 {
        format!("{}d", (d / 86_400.0).round())
    } else {
        format!("{}mo", (d / 86_400.0 / 30.0).round())
    }
}

/// The space showing a checkout: its place is in it, and in no deeper checkout of the list.
/// `places` are (id, place) of the spaces on the same machine.
pub fn space_showing<'a>(path: &str, all: &[Checkout], places: &'a [(String, String)]) -> Option<&'a str> {
    let inside = |p: &str, dir: &str| p == dir || p.starts_with(&format!("{}/", dir.trim_end_matches('/')));
    places
        .iter()
        .find(|(_, at)| {
            let at = at.replace('\\', "/");
            inside(&at, path) && !all.iter().any(|c| c.path != path && c.path.len() > path.len() && inside(&at, &c.path))
        })
        .map(|(id, _)| id.as_str())
}

/// The grey text after a space's name, as 0.1.27's `gitTail` chose it: the repo, unless the
/// name says it or the space is drawn under its repo; the branch, unless the name says it or
/// it is `main` or `master`.
pub fn tail(info: &GitInfo, space_name: &str, nested: bool) -> String {
    let full = space_name.trim().to_lowercase();
    let same = |a: &str| a.to_lowercase() == full;
    let branch = if same(&info.branch) || info.branch == "main" || info.branch == "master" { "" } else { info.branch.as_str() };
    let repo = if nested || same(&info.name) { "" } else { info.name.as_str() };
    [repo, branch].iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" \u{b7} ")
}

/// The sidebar's order: each linked worktree drawn under the first space of its repo's main
/// checkout (same machine), the rest in the core's order. Answers (index into `list`, tree mark):
/// `""`, `"├─"` or `"└─"` (0.1.27's `ordered`, without moving anything in the document).
/// `list` is (machine, git of the space's place).
pub fn nest(list: &[(String, Option<GitInfo>)]) -> Vec<(usize, &'static str)> {
    let repo = |i: usize| list[i].1.as_ref().map(|g| (list[i].0.clone(), g.common.clone()));
    let mains: Vec<(String, String)> =
        (0..list.len()).filter(|&i| list[i].1.as_ref().is_some_and(|g| !g.linked)).filter_map(repo).collect();
    let nested = |i: usize| list[i].1.as_ref().is_some_and(|g| g.linked) && repo(i).is_some_and(|r| mains.contains(&r));
    let mut out = Vec::new();
    let mut placed: Vec<(String, String)> = Vec::new();
    for i in 0..list.len() {
        if nested(i) {
            continue;
        }
        out.push((i, ""));
        let Some(r) = repo(i) else { continue };
        if list[i].1.as_ref().is_some_and(|g| g.linked) || placed.contains(&r) {
            continue;
        }
        placed.push(r.clone());
        let kids: Vec<usize> = (0..list.len()).filter(|&k| nested(k) && repo(k).as_ref() == Some(&r)).collect();
        for (n, k) in kids.iter().enumerate() {
            out.push((*k, if n + 1 == kids.len() { "\u{2514}\u{2500}" } else { "\u{251c}\u{2500}" }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_becomes_a_folder_name_like_0_1_27s_slug() {
        assert_eq!(slug("feature/apple-pay"), "feature-apple-pay");
        assert_eq!(slug("  fix: login!! "), "fix-login");
        assert_eq!(slug("v1.2_rc-3"), "v1.2_rc-3");
        assert_eq!(slug("ünïcode/ok"), "ünïcode-ok");
        // Symbols only: a stable hash, not one shared folder.
        let a = slug("///");
        assert!(a.starts_with("branch-") && a.len() == 15, "{a}");
        assert_eq!(a, slug("///"));
        assert_ne!(a, slug("***"));
        // FNV-1a as 0.1.27 computed it (Math.imul over code points): "/" alone.
        assert_eq!(slug("/"), format!("branch-{:08x}", (2_166_136_261u32 ^ 0x2f).wrapping_mul(16_777_619)));
    }

    #[test]
    fn the_worktree_root_is_the_setting_with_the_machines_home() {
        assert_eq!(root("", "/home/dev").unwrap(), "/home/dev/.regina/worktrees");
        assert_eq!(root("~/wt/", "/home/dev/").unwrap(), "/home/dev/wt");
        assert_eq!(root("~", "/root").unwrap(), "/root");
        assert_eq!(root("/srv/wt", "").unwrap(), "/srv/wt");
        assert_eq!(root(r"C:\wt", "").unwrap(), "C:/wt");
        assert_eq!(root("~/x", r"C:\Users\pe").unwrap(), "C:/Users/pe/x");
        assert!(root("wt", "/home/dev").is_err(), "relative");
        assert!(root("~/x", "").is_err(), "no home to put it in");
        assert_eq!(worktree_path("/home/dev/.regina/worktrees", "storefront", "feature/apple pay"), "/home/dev/.regina/worktrees/storefront/feature-apple-pay");
    }

    #[test]
    fn the_home_comes_from_the_machines_shell_and_shows_as_a_tilde() {
        assert_eq!(home_call(Some("vps")).argv, ["sh", "-c", "printf %s \"$HOME\""]);
        assert_eq!(home_call(Some("vps")).on.as_deref(), Some("vps"));
        assert_eq!(parse_home("/home/dev"), Some("/home/dev".into()));
        assert_eq!(parse_home(" \n"), None);
        assert_eq!(parse_home(r"C:\Users\pe"), Some("C:/Users/pe".into()));
        assert_eq!(tilde("/home/dev/.regina/worktrees/x", "/home/dev"), "~/.regina/worktrees/x");
        assert_eq!(tilde("/home/dev", "/home/dev/"), "~");
        assert_eq!(tilde("/home/devx/a", "/home/dev"), "/home/devx/a");
        assert_eq!(tilde("/a", ""), "/a");
    }

    #[test]
    fn a_look_reads_the_top_the_repo_and_the_branch() {
        let main = parse_look("/home/dev/code/storefront\n/home/dev/code/storefront/.git\ncheckout-v2\n").unwrap();
        assert_eq!((main.name.as_str(), main.branch.as_str(), main.linked), ("storefront", "checkout-v2", false));
        let wt = parse_look("/home/dev/.regina/worktrees/storefront/apple-pay\n/home/dev/code/storefront/.git\napple-pay\n").unwrap();
        assert!(wt.linked);
        assert_eq!(wt.name, "storefront");
        assert_eq!(main_of(&wt.common), "/home/dev/code/storefront");
        assert_eq!(parse_look("/r\n/r/.git\nHEAD\n").unwrap().branch, "(detached)");
        assert_eq!(parse_look(""), None);
        assert_eq!(repo_name("/srv/git/api.git"), "api");
        assert_eq!(repo_name("/home/dev/proj/.bare"), "proj");
        assert!(not_a_repo("fatal: not a git repository (or any of the parent directories): .git"));
        assert!(!not_a_repo("ssh: connect to host vps: Connection refused"));
        assert_eq!(look_call("/x", None).argv[1..3], ["rev-parse", "--path-format=absolute"]);
    }

    #[test]
    fn ahead_and_behind_come_from_rev_list_counts() {
        assert_eq!(parse_counts("2\t213\n"), Some((2, 213)));
        assert_eq!(parse_counts("0 0"), Some((0, 0)));
        assert_eq!(parse_counts(""), None);
        assert_eq!(parse_counts("x\t1"), None);
        assert_eq!(parse_counts("1 2 3"), None);
        assert_eq!(counts_call("/x", Some("m")).argv.last().unwrap(), "HEAD...@{upstream}");
    }

    #[test]
    fn the_porcelain_list_gives_the_checkouts_main_first_then_newest() {
        let porcelain = "worktree /home/dev/code/storefront\nHEAD 1111\nbranch refs/heads/main\n\n\
worktree /home/dev/.regina/worktrees/storefront/old\nHEAD 2222\nbranch refs/heads/old\n\n\
worktree /home/dev/.regina/worktrees/storefront/apple-pay\nHEAD 3333\nbranch refs/heads/apple-pay\n\n\
worktree /tmp/gone\nHEAD 4444\nbranch refs/heads/gone\nprunable gitdir file points to non-existent location\n\n\
worktree /home/dev/.regina/worktrees/storefront/spike\nHEAD 5555\ndetached\n";
        let refs = "main\t1700000000\nold\t1600000000\napple-pay\t1700000500\n";
        let list = checkouts(porcelain, refs);
        let paths: Vec<_> = list.iter().map(|c| c.path.rsplit('/').next().unwrap()).collect();
        assert_eq!(paths, ["storefront", "apple-pay", "old", "spike"]);
        assert!(list[0].main && !list[1].main);
        assert_eq!(list[3].branch, None);
        assert_eq!(list[1].at, 1_700_000_500);
        // A bare main repo is left out, and the next checkout is the main one then.
        let bare = parse_porcelain("worktree /srv/repo.git\nbare\n\nworktree /srv/wt/a\nbranch refs/heads/a\n");
        assert_eq!(bare.len(), 1);
        assert!(bare[0].main);
        assert_eq!(ago(1_000, 1_000 + 30), "1m");
        assert_eq!(ago(1_000, 1_000 + 7_200), "2h");
        assert_eq!(ago(1_000, 1_000 + 3 * 86_400), "3d");
        assert_eq!(ago(1_000, 1_000 + 90 * 86_400), "3mo");
        assert_eq!(ago(0, 5), "");
    }

    #[test]
    fn a_new_worktree_checks_out_a_branch_that_exists_and_makes_one_that_does_not() {
        let new = add_call("/r", "/wt/r/x", "x", false, Some("vps"));
        assert_eq!(new.argv, ["git", "worktree", "add", "-b", "x", "/wt/r/x", "HEAD"]);
        assert_eq!(new.timeout_secs, Some(600));
        assert_eq!(add_call("/r", "/wt/r/x", "x", true, None).argv, ["git", "worktree", "add", "/wt/r/x", "x"]);
        assert_eq!(branch_exists_call("/r", "x", None).argv.last().unwrap(), "refs/heads/x");
        assert_eq!(check_branch("  fix  ").unwrap(), "fix");
        assert!(check_branch("").is_err());
        assert!(check_branch("-x").is_err());
        assert!(check_branch("a b").is_err());
    }

    #[test]
    fn the_space_showing_a_checkout_is_the_deepest_one() {
        let all = parse_porcelain("worktree /r\nbranch refs/heads/main\n\nworktree /r/nested\nbranch refs/heads/n\n");
        let places = vec![("a".to_string(), "/r/nested/src".to_string()), ("b".to_string(), "/r/docs".to_string())];
        assert_eq!(space_showing("/r", &all, &places), Some("b"));
        assert_eq!(space_showing("/r/nested", &all, &places), Some("a"));
        assert_eq!(space_showing("/elsewhere", &all, &places), None);
    }

    #[test]
    fn the_tail_says_only_what_the_name_does_not() {
        let g = |name: &str, branch: &str| GitInfo { name: name.into(), branch: branch.into(), ..Default::default() };
        assert_eq!(tail(&g("storefront", "checkout-v2"), "storefront", false), "checkout-v2");
        assert_eq!(tail(&g("regina", "spike"), "work", false), "regina \u{b7} spike");
        assert_eq!(tail(&g("regina", "main"), "work", false), "regina");
        assert_eq!(tail(&g("regina", "master"), "regina", false), "");
        assert_eq!(tail(&g("regina", "tls"), "tls", true), "", "a nested worktree named after its branch");
    }

    #[test]
    fn worktrees_nest_under_their_main_checkout_without_reordering_the_rest() {
        let git = |common: &str, linked: bool| Some(GitInfo { common: common.into(), linked, ..Default::default() });
        let list = vec![
            ("".to_string(), git("/a/.git", true)),  // 0: a worktree of a, listed before a
            ("".to_string(), git("/b/.git", false)), // 1
            ("".to_string(), git("/a/.git", false)), // 2: a's main checkout
            ("".to_string(), None),                  // 3: not git
            ("".to_string(), git("/a/.git", true)),  // 4
            ("vps".to_string(), git("/a/.git", true)), // 5: same path, another machine: not a's
            ("".to_string(), git("/c/.git", true)),  // 6: no main checkout open: stays
        ];
        let order = nest(&list);
        assert_eq!(order, vec![(1, ""), (2, ""), (0, "\u{251c}\u{2500}"), (4, "\u{2514}\u{2500}"), (3, ""), (5, ""), (6, "")]);
        assert_eq!(order.len(), list.len(), "nothing lost");
    }
}
