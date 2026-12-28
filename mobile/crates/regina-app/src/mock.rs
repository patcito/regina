//! A full-featured simulated backend: several hosts, workspaces and terminals
//! whose status changes over time, a shell that answers a few commands, and
//! connections that fail, fall back to TCP or drop and come back, all decided
//! by the host's address so a test or a demo can ask for each case. It is
//! deterministic: everything follows from the `now_ms` the caller passes.
//!
//! | address contains | what the connection does |
//! |---|---|
//! | `unreachable`, `.invalid` | fails after 1.5 s: "No route to host" |
//! | `badtoken` | fails after 0.6 s: the core refuses the token |
//! | `badpin` | fails: the certificate does not match the pin |
//! | `udp-blocked` | connects over TCP+TLS, saying why |
//! | `flaky` | connects, drops every 45 s, reconnects 3 s later |
//! | anything else | connects over QUIC in 0.6 s |

use std::collections::BTreeMap;

use crate::backend::{Attached, Backend, BackendError, BackendEvent, Diagnostics, LayoutState, NewIn, ServerInfo, TermStream};
use crate::layout::{Document, Op as LayoutOp, Space, Tab};
use crate::model::{ConnectionState, HostConfig, HostId, Status, Terminal, TerminalKey, Transport, Workspace};
use crate::exec::{ExecCall, ExecOutput};
use crate::screen::{Run, Screen};

const CONNECT_MS: f64 = 600.0;
const FAIL_MS: f64 = 1_500.0;
const FLAKY_UP_MS: f64 = 45_000.0;
const FLAKY_DOWN_MS: f64 = 3_000.0;
const COLS: u16 = 80;
const ROWS: u16 = 24;
/// The fingerprint every simulated core presents.
pub const MOCK_CERT: &str = "5c1b7f0e2a9d4c3b8e6f1a0d9c8b7a6f5e4d3c2b1a09f8e7d6c5b4a392817060";

/// The built-in hosts demo mode shows, beside any the person pairs.
pub fn demo_hosts() -> Vec<HostConfig> {
    let host = |id: &str, name: &str, address: &str| HostConfig {
        id: id.into(),
        name: name.into(),
        address: address.into(),
        port: 4433,
        cert_sha256: MOCK_CERT.into(),
        token: "demo".into(),
        ..Default::default()
    };
    vec![
        host("demostudio", "Studio", "studio.local"),
        host("demoair", "MacBook Air", "air.local"),
        host("demostaging", "staging-1", "staging-1.flaky.example"),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Behavior {
    Healthy,
    Unreachable,
    BadToken,
    BadPin,
    UdpBlocked,
    Flaky,
}

impl Behavior {
    fn of(address: &str) -> Self {
        let a = address.to_ascii_lowercase();
        if a.contains("unreachable") || a.ends_with(".invalid") {
            Behavior::Unreachable
        } else if a.contains("badtoken") {
            Behavior::BadToken
        } else if a.contains("badpin") {
            Behavior::BadPin
        } else if a.contains("udp-blocked") {
            Behavior::UdpBlocked
        } else if a.contains("flaky") {
            Behavior::Flaky
        } else {
            Behavior::Healthy
        }
    }
}

/// A terminal's status over time: `(milliseconds, status)` steps repeated from its start.
#[derive(Clone, Debug)]
struct Script {
    steps: Vec<(f64, Status)>,
    /// Stays at the last step instead of repeating.
    once: bool,
}

impl Script {
    fn fixed(s: Status) -> Self {
        Script { steps: vec![(1.0, s)], once: true }
    }

    fn at(&self, elapsed: f64) -> Status {
        let total: f64 = self.steps.iter().map(|(d, _)| d).sum();
        let mut t = if self.once { elapsed.min(total - 0.5) } else { elapsed.rem_euclid(total) };
        for (d, s) in &self.steps {
            if t < *d {
                return *s;
            }
            t -= d;
        }
        self.steps.last().map(|(_, s)| *s).unwrap_or(Status::Idle)
    }
}

#[derive(Clone, Debug)]
struct MockTerminal {
    term: Terminal,
    script: Script,
    started: f64,
    screen: Screen,
    /// What the person has typed on the shell's prompt line.
    input: String,
    shell: bool,
}

#[derive(Clone, Debug)]
struct MockHost {
    config: HostConfig,
    behavior: Behavior,
    state: ConnectionState,
    /// When the current dial or connection started.
    since: f64,
    workspaces: Vec<(String, String, String)>, // id, name, cwd
    terminals: Vec<(String, MockTerminal)>,    // workspace id, terminal
    /// The workspace document: a space per workspace, a tab per terminal.
    doc: Document,
    built: bool,
    attached: Vec<String>,
    seq: u64,
    acked: u64,
    bytes_in: u64,
    bytes_out: u64,
    last_error: String,
    /// Its repos and checkouts, for `machine.exec` of git.
    git: MockGit,
}

pub struct MockBackend {
    hosts: BTreeMap<HostId, MockHost>,
    events: Vec<BackendEvent>,
    now: f64,
    /// The next terminal's number.
    next_id: u64,
    /// `rpc` tokens: their own count, so a call (the app's `server.status`
    /// to each connected host) never moves the numbers new terminals get.
    rpc_seq: u64,
    /// The machines the demo core "reaches": (name, target), changed by `rpc`.
    machines: Vec<(String, String)>,
    /// `exec` tokens.
    exec_seq: u64,
    /// Stand in for a core older than `project.icon` (no `project_icon` feature, no method), and
    /// how many `project.icon` calls were made.
    pub old_core: bool,
    pub icon_calls: u64,
    /// Each `agent.theme` call: (host, params).
    pub agent_theme_calls: Vec<(String, String)>,
    /// Each `telegram.*` call: (host, method, params).
    pub telegram_calls: Vec<(String, String, String)>,
    /// The demo core's Telegram bridge, per host.
    telegram: BTreeMap<String, crate::telegram::Status>,
    /// Each `terminal.paths` call: (host, params).
    pub paths_calls: Vec<(String, String)>,
    /// Each `file.list` and absolute `file.read_bytes` call of the file browser: (method, params).
    pub files_calls: Vec<(String, String)>,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

const HOME: &str = "/home/dev";

/// The demo host whose core is older than `terminal.paths` (it lists no `terminal_paths`): its paths are
/// links without the core's check.
pub const OLD_PATHS_HOST: &str = "demostaging";

/// A demo project's favicon: a rounded square in its colour with a mark.
/// A path as a demo core resolves it for `terminal.paths`: `~` is the demo home, a relative path is
/// the terminal's folder, `.` and `..` are cleaned.
fn demo_resolve(path: &str, cwd: &str) -> Option<String> {
    let joined = if path == "~" {
        HOME.to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{HOME}/{rest}")
    } else if path.starts_with('~') {
        return None;
    } else if path.starts_with('/') {
        path.to_string()
    } else {
        format!("{cwd}/{path}")
    };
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
    Some(format!("/{}", parts.join("/")))
}

/// The demo machine's folders under its home (docs/file-manager.md walks them).
const DEMO_DIRS: &[&str] = &[
    "", "/code", "/code/marketing", "/code/marketing/src", "/code/storefront", "/code/storefront/src", "/code/storefront/src/checkout", "/code/design-system", "/notes",
    "/infra", "/shots", "/logs", "/logs/old", "/private", "/mnt", "/mnt/dead",
];
/// Its files, besides the logs: (path, executable).
const DEMO_FILES: &[(&str, bool)] = &[
    ("/code/marketing/README.md", false),
    ("/code/marketing/src/index.html", false),
    ("/code/marketing/deploy.sh", true),
    ("/code/marketing/brochure.pdf", false),
    ("/code/storefront/src/checkout/Sheet.tsx", false),
    ("/code/storefront/package.json", false),
    ("/notes/todo.md", false),
    ("/shots/a b.png", false),
    ("/logs/build.log", false),
];
/// `/logs` holds this many dated logs besides build.log and old/ (a folder of several pages).
const DEMO_LOGS: usize = 448;
/// When the demo files last changed (the demo clock's day, 2027-01-15 10:00 UTC, less a while).
const DEMO_MTIME: u64 = 1_800_007_200_000 - 3 * 3_600_000;
/// build.log: more than the file browser's viewer shows, in lines of 40 bytes.
const DEMO_BUILD_LOG: u64 = 9_000_000;

/// The demo's dated log `i` (1-based): `day-001.log`...
fn demo_log(i: usize) -> String {
    format!("/logs/day-{i:03}.log")
}

/// What a demo machine has at `abs`: `dir`, `file`, or nothing.
fn demo_kind(abs: &str) -> Option<&'static str> {
    let rest = abs.strip_prefix(HOME)?.trim_end_matches('/');
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    let log = rest.strip_prefix("/logs/day-").and_then(|n| n.strip_suffix(".log")).and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| (1..=DEMO_LOGS).contains(&n) && rest == demo_log(n));
    if DEMO_DIRS.contains(&rest) {
        Some("dir")
    } else if log || DEMO_FILES.iter().any(|(f, _)| *f == rest) {
        Some("file")
    } else {
        None
    }
}

/// A small picture for the demo's `a b.png`: a PNG of a sunset gradient (stored, uncompressed deflate).
fn demo_png() -> Vec<u8> {
    const W: usize = 96;
    const H: usize = 64;
    fn crc32(bytes: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for b in bytes {
            c ^= u32::from(*b);
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    let mut raw = Vec::with_capacity(H * (W * 3 + 1));
    for y in 0..H {
        raw.push(0);
        for x in 0..W {
            let sun = ((x as i32 - 64).pow(2) + (y as i32 - 40).pow(2)) < 120;
            let (r, g, b) = if sun { (255, 230, 120) } else if y > 44 { (30, 40 + (y as u8), 90) } else { (250 - (y as u8) * 2, 120 + (x as u8) / 2, 90 + (y as u8) * 2) };
            raw.extend_from_slice(&[r, g, b]);
        }
    }
    let mut z = vec![0x78, 0x01];
    for (i, chunk) in raw.chunks(65_535).enumerate() {
        let last = (i + 1) * 65_535 >= raw.len();
        z.push(u8::from(last));
        z.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(chunk.len() as u16)).to_le_bytes());
        z.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for x in &raw {
        a = (a + u32::from(*x)) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        png.extend_from_slice(&body);
        png.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(W as u32).to_be_bytes());
    ihdr.extend_from_slice(&(H as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    png
}

/// The bytes of a demo file from `offset` (at most `limit`) and its size; `Err` as the core says it.
fn demo_read(abs: &str, offset: u64, limit: u64) -> Result<(Vec<u8>, u64), String> {
    let rest = abs.strip_prefix(HOME).unwrap_or(abs);
    if rest.starts_with("/private/") {
        return Err(format!("cannot read {abs}: Permission denied (os error 13)"));
    }
    if demo_kind(abs) != Some("file") {
        return Err(format!("cannot read {abs}: No such file or directory (os error 2)"));
    }
    let whole = |b: Vec<u8>| {
        let size = b.len() as u64;
        let from = offset.min(size) as usize;
        let to = (offset + limit).min(size) as usize;
        (b[from..to].to_vec(), size)
    };
    Ok(match rest {
        "/logs/build.log" => {
            let end = (offset + limit).min(DEMO_BUILD_LOG);
            let bytes = (offset..end)
                .map(|i| {
                    let line = format!("2027-01-15 07:00:{:02} build {:06} passed\n", (i / 40) % 60, i / 40);
                    line.as_bytes()[(i % 40) as usize]
                })
                .collect();
            (bytes, DEMO_BUILD_LOG)
        }
        "/shots/a b.png" => whole(demo_png()),
        "/code/marketing/README.md" => whole(b"# Marketing site\n\nThe landing pages and the brochure.\n\n- `src/index.html`: the home page\n- `deploy.sh`: publishes the site\n\nRun `./deploy.sh staging` to try a change.\n".to_vec()),
        "/code/marketing/src/index.html" => whole(b"<!doctype html>\n<html><head><title>Hello</title><script>alert('never run')</script></head>\n<body><h1>Hello</h1></body></html>\n".to_vec()),
        "/code/marketing/deploy.sh" => whole(b"#!/bin/sh\nset -e\nrsync -a dist/ \"$1\":/srv/www/\n".to_vec()),
        "/code/marketing/brochure.pdf" => whole(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj << /Type /Catalog >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n".to_vec()),
        "/notes/todo.md" => whole(b"# Todo\n\n- [x] ship the file browser\n- [ ] answer the review\n".to_vec()),
        "/code/storefront/package.json" => whole(b"{\n  \"name\": \"storefront\",\n  \"private\": true\n}\n".to_vec()),
        "/code/storefront/src/checkout/Sheet.tsx" => whole(b"export function Sheet() {\n  return <div className=\"sheet\" />;\n}\n".to_vec()),
        _ => whole(format!("2027-01-15 {rest}: nothing happened\n").into_bytes()),
    })
}

/// A demo folder's entries as `file.list` gives them (sorted, unpaged); `Err` as the core says it.
fn demo_list(abs: &str) -> Result<Vec<serde_json::Value>, String> {
    // Above the home: the root holds `home`, which holds `dev`.
    let above = |name: &str| serde_json::json!({"name": name, "kind": "dir", "target": "", "size": 0, "mtime_ms": DEMO_MTIME, "mode": "rwxr-xr-x", "exec": false, "lossy": false});
    match abs.trim_end_matches('/') {
        "" => return Ok(vec![above("home")]),
        "/home" => return Ok(vec![above("dev")]),
        _ => {}
    }
    let rest = abs.strip_prefix(HOME).map(|r| r.trim_end_matches('/'));
    match rest {
        Some("/private") => return Err(format!("{abs} cannot be read by this core's user")),
        Some("/mnt/dead") => return Err("the folder did not answer in time (a slow or hung mount); ask again later".into()),
        _ => {}
    }
    if demo_kind(abs) != Some("dir") {
        return Err(if demo_kind(abs).is_some() { format!("{abs} is not a folder") } else { format!("{abs} does not exist") });
    }
    let rest = rest.unwrap_or_default();
    let child = |p: &str| p.strip_prefix(rest).and_then(|c| c.strip_prefix('/')).filter(|c| !c.is_empty() && !c.contains('/')).map(str::to_string);
    let mut out: Vec<(bool, String, u64, bool)> = DEMO_DIRS.iter().filter_map(|d| child(d).map(|n| (true, n, 0, false))).collect();
    let logs = (1..=DEMO_LOGS).map(demo_log);
    for (f, exec) in DEMO_FILES.iter().map(|(f, e)| (f.to_string(), *e)).chain(logs.map(|l| (l, false))) {
        if let Some(n) = child(&f) {
            let size = demo_read(&format!("{HOME}{f}"), 0, 0).map(|(_, s)| s).unwrap_or(0);
            out.push((false, n, size, exec));
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())).then_with(|| a.1.cmp(&b.1)));
    Ok(out
        .into_iter()
        .enumerate()
        .map(|(i, (dir, name, size, exec))| {
            serde_json::json!({
                "name": name, "kind": if dir { "dir" } else { "file" }, "target": "", "size": size,
                "mtime_ms": if name == "old" { DEMO_MTIME - 40 * 86_400_000 } else { DEMO_MTIME - i as u64 * 60_000 },
                "mode": if dir || exec { "rwxr-xr-x" } else { "rw-r--r--" }, "exec": exec, "lossy": false,
            })
        })
        .collect())
}

/// One page of [`demo_list`] after `cursor` (`d/<name>` or `f/<name>`), as `file.list` answers.
fn demo_page(abs: &str, cursor: Option<&str>, limit: usize) -> Result<serde_json::Value, String> {
    let all = demo_list(abs)?;
    let key = |e: &serde_json::Value| format!("{}/{}", if e["kind"] == "dir" { "d" } else { "f" }, e["name"].as_str().unwrap_or_default());
    let start = match cursor {
        Some(c) => all.iter().position(|e| key(e) == c).map_or(all.len(), |i| i + 1),
        None => 0,
    };
    let page: Vec<serde_json::Value> = all.iter().skip(start).take(limit.clamp(1, 500)).cloned().collect();
    let next = (start + page.len() < all.len()).then(|| page.last().map(key)).flatten();
    let parent = (abs != "/").then(|| crate::file_browser::parent(abs));
    Ok(serde_json::json!({"path": abs.trim_end_matches('/'), "parent": parent, "entries": page, "next": next, "total": all.len(), "truncated": false}))
}

fn demo_icon(project: &str) -> String {
    let (fill, mark) = match project {
        "storefront" => ("#f0592a", r##"<path d="M9 12h14l-1.5 11h-11z" fill="#fff"/><path d="M12.5 12a3.5 3.5 0 0 1 7 0" stroke="#fff" stroke-width="2" fill="none"/>"##),
        _ => ("#6d5ce8", r##"<circle cx="12" cy="13" r="4" fill="#fff"/><rect x="16" y="16" width="8" height="8" rx="1.5" fill="#fff" opacity=".85"/>"##),
    };
    format!(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="7" fill="{fill}"/>{mark}</svg>"##)
}

/// The demo hosts' git: checkouts by folder, each repo's branches (with their last commit's
/// time), and the counts against an upstream. `machine.exec` of `git` (the sidebar's look, the
/// worktree dialogs) answers from it as git would, and `git worktree add` changes it.
/// (folder, the repo's git folder, branch, ahead and behind its upstream when it has one).
type Checkout = (String, String, String, Option<(u32, u32)>);

#[derive(Clone, Debug, Default)]
struct MockGit {
    checkouts: Vec<Checkout>,
    /// The repo's git folder -> its branches and their last commit (unix seconds).
    branches: BTreeMap<String, Vec<(String, u64)>>,
}

/// One process of every agent in 0.1.27's table besides the demo's claude, codex and gemini, as it runs
/// (`run` or `match`): each resolves to its own entry (`crate::programs`).
const ZOO: [&str; 21] = [
    "pi", "pig", "opencode", "cursor-agent", "copilot", "amp", "grok", "deesh", "goose", "agy", "kimi", "kiro-cli", "hermes",
    "mastracode", "qodercli", "muse", "crush", "command-code", "prime-agent", "ollama", "omp",
];

/// The demo's clock for branch dates: 2027-01-15T10:00:00Z, the screenshots' epoch.
const GIT_NOW: u64 = 1_800_007_200;

impl MockGit {
    fn demo(host: &str) -> Self {
        let mut g = MockGit::default();
        let mut repo = |main: &str, branches: &[(&str, u64)]| {
            let common = format!("{main}/.git");
            g.branches.insert(common.clone(), branches.iter().map(|(b, ago)| (b.to_string(), GIT_NOW - ago)).collect());
            common
        };
        let code = |p: &str| format!("{HOME}/code/{p}");
        let wt = |repo: &str, b: &str| format!("{HOME}/.regina/worktrees/{repo}/{b}");
        match host {
            "demostudio" => {
                let sf = repo(&code("storefront"), &[("main", 7_200), ("checkout-v2", 600), ("apple-pay", 3_000), ("old-cart", 40 * 86_400)]);
                let ds = repo(&code("design-system"), &[("main", 86_400)]);
                g.checkouts.push((code("storefront"), sf.clone(), "checkout-v2".into(), Some((2, 0))));
                g.checkouts.push((wt("storefront", "apple-pay"), sf, "apple-pay".into(), Some((3, 1))));
                g.checkouts.push((code("design-system"), ds, "main".into(), Some((0, 213))));
            }
            "demoair" => {
                let m = repo(&code("marketing"), &[("main", 3_600)]);
                g.checkouts.push((code("marketing"), m, "main".into(), Some((0, 0))));
            }
            "demostaging" => {
                let infra = repo(&format!("{HOME}/infra"), &[("main", 5 * 86_400), ("tls-rotation", 1_800)]);
                g.checkouts.push((format!("{HOME}/infra"), infra.clone(), "main".into(), Some((0, 4))));
                g.checkouts.push((wt("infra", "tls-rotation"), infra, "tls-rotation".into(), None));
            }
            _ => {}
        }
        g
    }

    /// The checkout a folder is in (the deepest).
    fn at(&self, cwd: &str) -> Option<&Checkout> {
        let cwd = cwd.trim_end_matches('/');
        self.checkouts
            .iter()
            .filter(|(p, ..)| cwd == p || cwd.starts_with(&format!("{p}/")))
            .max_by_key(|(p, ..)| p.len())
    }

    fn run(&mut self, args: &[String], cwd: &str) -> ExecOutput {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let Some((top, common, branch, counts)) = self.at(cwd).cloned() else {
            return ExecOutput::failed(128, "fatal: not a git repository (or any of the parent directories): .git\n");
        };
        match a.as_slice() {
            ["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir", "--abbrev-ref", "HEAD"] => {
                ExecOutput::done(0, &format!("{top}\n{common}\n{branch}\n"))
            }
            ["rev-list", "--left-right", "--count", "HEAD...@{upstream}"] => match counts {
                Some((ahead, behind)) => ExecOutput::done(0, &format!("{ahead}\t{behind}\n")),
                None => ExecOutput::failed(128, &format!("fatal: no upstream configured for branch '{branch}'\n")),
            },
            ["worktree", "list", "--porcelain"] => {
                let mut mine: Vec<_> = self.checkouts.iter().filter(|c| c.1 == common).collect();
                // The main checkout first, as git lists it.
                mine.sort_by_key(|c| format!("{}/.git", c.0) != c.1);
                let text: Vec<String> = mine.iter().map(|(p, _, b, _)| format!("worktree {p}\nHEAD 0123456789abcdef\nbranch refs/heads/{b}\n")).collect();
                ExecOutput::done(0, &text.join("\n"))
            }
            ["for-each-ref", "--format=%(refname:short)%09%(committerdate:unix)", "refs/heads"] => {
                let refs = self.branches.get(&common).cloned().unwrap_or_default();
                ExecOutput::done(0, &refs.iter().map(|(b, at)| format!("{b}\t{at}\n")).collect::<String>())
            }
            ["show-ref", "--verify", "--quiet", r] => {
                let b = r.strip_prefix("refs/heads/").unwrap_or(r);
                let has = self.branches.get(&common).is_some_and(|l| l.iter().any(|(x, _)| x == b));
                if has { ExecOutput::done(0, "") } else { ExecOutput::failed(1, "") }
            }
            ["worktree", "add", rest @ ..] => {
                let (new_branch, path, b) = match rest {
                    ["-b", b, path, "HEAD"] => (true, *path, *b),
                    [path, b] => (false, *path, *b),
                    _ => return ExecOutput::failed(129, "usage: git worktree add [<options>] <path> [<commit-ish>]\n"),
                };
                if self.checkouts.iter().any(|c| c.0 == path) {
                    return ExecOutput::failed(128, &format!("fatal: '{path}' already exists\n"));
                }
                let has = self.branches.get(&common).is_some_and(|l| l.iter().any(|(x, _)| x == b));
                if new_branch && has {
                    return ExecOutput::failed(255, &format!("fatal: a branch named '{b}' already exists\n"));
                }
                if !new_branch && !has {
                    return ExecOutput::failed(128, &format!("fatal: invalid reference: {b}\n"));
                }
                if let Some(at) = self.checkouts.iter().find(|c| c.1 == common && c.2 == b) {
                    return ExecOutput::failed(128, &format!("fatal: '{b}' is already used by worktree at '{}'\n", at.0));
                }
                if new_branch {
                    self.branches.entry(common.clone()).or_default().push((b.to_string(), GIT_NOW));
                }
                self.checkouts.push((path.to_string(), common, b.to_string(), None));
                ExecOutput::failed(0, &format!("Preparing worktree (new branch '{b}')\nHEAD is now at 0123456 demo\n"))
            }
            _ => ExecOutput::failed(1, &format!("git: '{}' is not something the demo core runs\n", a.join(" "))),
        }
    }
}

fn line(runs: Vec<Run>) -> Vec<Run> {
    runs
}

fn prompt(cwd: &str) -> Vec<Run> {
    let short = crate::model::short_cwd(cwd, HOME);
    vec![Run::fg(short, 4).bold(), Run::plain(" "), Run::fg("❯ ", 5)]
}

fn screen_for(program: &str, cwd: &str, title: &str) -> Screen {
    let short = crate::model::short_cwd(cwd, HOME);
    let lines: Vec<Vec<Run>> = match program {
        "claude" => vec![
            line(vec![Run::fg("╭─────────────────────────────────────────╮", 8)]),
            line(vec![
                Run::fg("│ ", 8),
                Run::fg("✻ ", 3),
                Run::plain("Welcome to the agent").bold(),
                Run::fg("              │", 8),
            ]),
            line(vec![Run::fg("│   ", 8), Run::plain(format!("cwd: {short}")).dim(), Run::fg("", 8)]),
            line(vec![Run::fg("╰─────────────────────────────────────────╯", 8)]),
            line(vec![]),
            line(vec![Run::fg("> ", 8), Run::plain(title).dim()]),
            line(vec![]),
            line(vec![Run::fg("● ", 7), Run::plain("I'll add the button above the card form, shown only")]),
            line(vec![Run::plain("  when the device can make payments.")]),
            line(vec![]),
            line(vec![Run::fg("● ", 2), Run::plain("Search").bold(), Run::plain("(\"paymentRequest\")")]),
            line(vec![Run::plain("  ⎿  Found 3 files").dim()]),
            line(vec![Run::fg("● ", 2), Run::plain("Read").bold(), Run::plain("(src/checkout/Sheet.tsx)")]),
            line(vec![Run::plain("  ⎿  Read 214 lines").dim()]),
            line(vec![Run::fg("● ", 2), Run::plain("Update").bold(), Run::plain("(src/checkout/Sheet.tsx)")]),
            line(vec![Run::plain("  ⎿  Updated with 18 additions and 3 removals").dim()]),
            line(vec![Run::fg("     42 ", 8), Run::fg("+  <PayButton onPay={confirm} />", 2).on(0)]),
            line(vec![Run::fg("     43 ", 8), Run::fg("-  <CardForm onSubmit={pay} />", 1).on(0)]),
            line(vec![Run::fg("● ", 2), Run::plain("Bash").bold(), Run::plain("(pnpm vitest run checkout)")]),
            line(vec![Run::plain("  ⎿  12 passed (1.30s)").dim()]),
            line(vec![]),
            line(vec![Run::fg("✶ ", 3), Run::fg("Wiring up the payment intent… (1m 12s)", 3)]),
            line(vec![Run::fg("╭──────────────────────────────────────────", 8)]),
            line(vec![Run::fg("│ > ", 8)]),
        ],
        "codex" => vec![
            line(vec![Run::fg(">_ ", 6).bold(), Run::plain("codex").bold(), Run::plain(format!("  {short}")).dim()]),
            line(vec![]),
            line(vec![Run::fg("user", 6).bold()]),
            line(vec![Run::plain("migrate the orders table and rerun the seed")]),
            line(vec![]),
            line(vec![Run::fg("thinking", 5).bold()]),
            line(vec![Run::plain("The schema change needs the migration to run first.").dim()]),
            line(vec![]),
            line(vec![Run::fg("exec", 3).bold(), Run::plain(" pnpm db:migrate")]),
            line(vec![]),
            line(vec![Run::fg("Allow command?", 3).bold(), Run::plain("  pnpm db:migrate")]),
            line(vec![Run::fg("  ▶ Yes", 2), Run::plain("   Always   ").dim(), Run::fg("No", 1)]),
        ],
        "gemini" => vec![
            line(vec![Run::fg("✦ ", 4), Run::plain("Gemini").bold(), Run::plain(format!("  {short}")).dim()]),
            line(vec![]),
            line(vec![Run::fg("> ", 4), Run::plain(title)]),
            line(vec![]),
            line(vec![Run::fg("✓ ", 2), Run::plain("ReadFile").bold(), Run::plain(" pages/pricing.mdx")]),
            line(vec![Run::fg("✓ ", 2), Run::plain("WriteFile").bold(), Run::plain(" pages/fr/pricing.mdx")]),
            line(vec![Run::fg("⠼ ", 4), Run::plain("Translating the plan table…").dim()]),
        ],
        "lazygit" | "git" => vec![
            line(vec![Run::fg("On branch ", 7), Run::fg("feature/checkout", 2).bold()]),
            line(vec![Run::plain("Changes not staged for commit:")]),
            line(vec![Run::fg("\tmodified:   src/checkout/Sheet.tsx", 1)]),
            line(vec![Run::fg("\tmodified:   src/checkout/usePayment.ts", 1)]),
            line(vec![]),
            line(vec![Run::plain("Untracked files:")]),
            line(vec![Run::fg("\tsrc/checkout/PayButton.tsx", 1)]),
            line(vec![]),
            line(vec![Run::fg("a1c3e9f ", 3), Run::plain("Show the card form as a fallback")]),
            line(vec![Run::fg("7d02b44 ", 3), Run::plain("Extract the payment hook")]),
        ],
        "nvim" => vec![
            line(vec![
                Run::fg("  1 ", 8),
                Run::fg("import", 5),
                Run::plain(" { useState } "),
                Run::fg("from", 5),
                Run::fg(" 'react'", 2),
            ]),
            line(vec![Run::fg("  2 ", 8)]),
            line(vec![
                Run::fg("  3 ", 8),
                Run::fg("export function", 5),
                Run::fg(" usePayment", 4),
                Run::plain("() {"),
            ]),
            line(vec![
                Run::fg("  4 ", 8),
                Run::plain("  "),
                Run::fg("const", 5),
                Run::plain(" [state, setState] = useState("),
                Run::fg("'idle'", 2),
                Run::plain(")"),
            ]),
            line(vec![Run::fg("  5 ", 8), Run::plain("  "), Run::fg("return", 5), Run::plain(" { state, setState }")]),
            line(vec![Run::fg("  6 ", 8), Run::plain("}")]),
            line(vec![Run::fg("~", 4)]),
            line(vec![Run::fg("~", 4)]),
            line(vec![
                Run::plain(" NORMAL ").bold().on(4),
                Run::plain(" usePayment.ts ").on(8),
                Run::plain("  6:1  All").dim(),
            ]),
        ],
        "pnpm" => vec![
            line(vec![Run::fg("• turbo ", 5).bold(), Run::plain("2.3.0")]),
            line(vec![Run::plain("• Packages in scope: ui, tokens, docs").dim()]),
            line(vec![Run::fg("ui:build: ", 6), Run::plain("cache miss, executing")]),
            line(vec![Run::fg("tokens:build: ", 3), Run::plain("cache hit, replaying logs")]),
            line(vec![Run::fg("docs:build: ", 4), Run::plain("✓ built in 3.2s")]),
            line(vec![]),
            line(vec![Run::plain(" Tasks:    ").bold(), Run::fg("3 successful", 2), Run::plain(", 3 total")]),
        ],
        _ => vec![line(vec![Run::plain("Last login: Sat Nov 29 09:12 on ttys002").dim()]), line(vec![]), prompt(cwd)],
    };
    let cursor = Some((
        lines.last().map(|l| l.iter().map(|r| r.text.chars().count()).sum::<usize>()).unwrap_or(0) as u16,
        (lines.len().max(1) - 1) as u16,
    ));
    Screen { cols: COLS, rows: ROWS, lines, cursor }
}

impl MockBackend {
    pub fn new() -> Self {
        Self {
            hosts: BTreeMap::new(),
            events: Vec::new(),
            now: 0.0,
            next_id: 100,
            rpc_seq: 0,
            machines: vec![("studio".into(), "can@10.0.0.7".into()), ("build-box".into(), "ci@build.example.com".into())],
            exec_seq: 0,
            old_core: false,
            icon_calls: 0,
            agent_theme_calls: Vec::new(),
            telegram_calls: Vec::new(),
            telegram: BTreeMap::new(),
            paths_calls: Vec::new(),
            files_calls: Vec::new(),
        }
    }

    fn log(&mut self, host: &str, line: impl Into<String>) {
        self.events.push(BackendEvent::Log { host: host.into(), line: line.into() });
    }

    fn set_state(&mut self, host: &str, state: ConnectionState) {
        if let Some(h) = self.hosts.get_mut(host) {
            if h.state != state {
                h.state = state.clone();
                h.since = self.now;
                if let ConnectionState::Failed { reason } = &state {
                    h.last_error = reason.clone();
                }
                self.events.push(BackendEvent::State { host: host.into(), state: state.clone() });
                let label = state.label();
                self.log(host, label);
            }
        }
    }

    fn build(h: &mut MockHost, now: f64) {
        if h.built {
            return;
        }
        h.built = true;
        h.git = MockGit::demo(&h.config.id);
        let term = |id: &str, program: &str, title: &str, cwd: &str, script: Script, age_ms: f64| MockTerminal {
            term: Terminal {
                id: id.into(),
                title: title.into(),
                custom_title: String::new(),
                cwd: cwd.into(),
                program: program.into(),
                agent: String::new(),
                argv: Vec::new(),
                status: script.at(0.0),
                status_kind: if title.starts_with("Allow ") { "permission".into() } else { String::new() },
                status_message: String::new(),
                activity: crate::model::Activity::default(),
                turn: 0,
                reported: false,
                state_word: String::new(),
                last_activity_ms: now - age_ms,
                cols: COLS,
                rows: ROWS,
                keep: false,
                has_resume: false,
            },
            screen: screen_for(program, cwd, title),
            script,
            started: now,
            input: String::new(),
            shell: !matches!(program, "claude" | "codex" | "gemini" | "lazygit" | "git" | "nvim" | "pnpm"),
        };
        use Status::*;
        let cycle = |steps: &[(f64, Status)]| Script { steps: steps.to_vec(), once: false };
        let once = |steps: &[(f64, Status)]| Script { steps: steps.to_vec(), once: true };
        let code = |p: &str| format!("{HOME}/code/{p}");
        #[allow(clippy::type_complexity)]
        let (ws, ts): (Vec<(&str, &str, String)>, Vec<(&str, MockTerminal)>) = match h.config.id.as_str() {
            "demostudio" => (
                vec![
                    ("storefront", "storefront", code("storefront")),
                    ("design-system", "design-system", code("design-system")),
                ],
                vec![
                    (
                        "storefront",
                        term(
                            "1",
                            "claude",
                            "Adding Apple Pay to checkout",
                            &code("storefront"),
                            cycle(&[(40_000.0, Running), (30_000.0, Done)]),
                            60_000.0,
                        ),
                    ),
                    (
                        "storefront",
                        term(
                            "2",
                            "codex",
                            "Allow pnpm db:migrate?",
                            &code("storefront"),
                            cycle(&[(25_000.0, Blocked), (20_000.0, Running)]),
                            120_000.0,
                        ),
                    ),
                    (
                        "storefront",
                        term("3", "lazygit", "Git Changes", &code("storefront"), Script::fixed(Idle), 300_000.0),
                    ),
                    (
                        "storefront",
                        term("4", "nvim", "usePayment.ts", &code("storefront"), Script::fixed(Idle), 900_000.0),
                    ),
                    (
                        "design-system",
                        term(
                            "5",
                            "claude",
                            "Tokens for the dark palette",
                            &code("design-system"),
                            Script::fixed(Done),
                            360_000.0,
                        ),
                    ),
                    (
                        "design-system",
                        term(
                            "6",
                            "pnpm",
                            "Turborepo",
                            &code("design-system"),
                            once(&[(20_000.0, Running), (1.0, Done)]),
                            30_000.0,
                        ),
                    ),
                ],
            ),
            "demoair" => (
                vec![
                    ("marketing-site", "marketing-site", code("marketing")),
                    // Two folder groups (terminals no space holds, listed by their folder): a shell of its own, and
                    // a copy of Studio's first terminal, which this computer's core lists because it links to the
                    // machine `studio` (`studio/1`, COMPAT E2). The sidebar shows the copy only while Studio is
                    // not connected in the app (regina_app::AppCore::mirror_hosts).
                    ("dir:notes", "notes", format!("{HOME}/notes")),
                    ("dir:storefront", "storefront", code("storefront")),
                ],
                vec![
                    ("dir:notes", term("3", "zsh", "", &format!("{HOME}/notes"), Script::fixed(Idle), 4.0 * 86_400_000.0)),
                    (
                        "dir:storefront",
                        term("studio/1", "claude", "Adding Apple Pay to checkout", &code("storefront"), Script::fixed(Done), 60_000.0),
                    ),
                    (
                        "marketing-site",
                        term(
                            "1",
                            "gemini",
                            "Translating the pricing page",
                            &code("marketing"),
                            cycle(&[(50_000.0, Running), (15_000.0, Blocked)]),
                            180_000.0,
                        ),
                    ),
                    ("marketing-site", term("2", "zsh", "", &code("marketing"), Script::fixed(Idle), 7_200_000.0)),
                ],
            ),
            "demostaging" => (
                vec![
                    ("api", "api", format!("{HOME}/infra")),
                    ("deploys", "deploys", format!("{HOME}/deploys")),
                    // A worktree of infra (the sidebar draws it under api), and one agent of every program
                    // 0.1.27's table lists (the Agents panel shows each logo).
                    ("tls-rotation", "tls-rotation", format!("{HOME}/.regina/worktrees/infra/tls-rotation")),
                    ("agents", "agents", format!("{HOME}/agents")),
                ],
                {
                    let mut v = vec![
                    (
                        "api",
                        term(
                            "1",
                            "claude",
                            "Rotate the TLS certificates",
                            &format!("{HOME}/infra"),
                            Script::fixed(Done),
                            840_000.0,
                        ),
                    ),
                        ("deploys", term("2", "bash", "", &format!("{HOME}/deploys"), Script::fixed(Idle), 2_400_000.0)),
                        ("tls-rotation", term("3", "bash", "", &format!("{HOME}/.regina/worktrees/infra/tls-rotation"), Script::fixed(Idle), 1_200_000.0)),
                    ];
                    for (i, process) in ZOO.iter().enumerate() {
                        let shown = crate::programs::of(None, &[process.to_string()]);
                        let mut t = term(&(4 + i).to_string(), process, &shown.name, &format!("{HOME}/agents"), Script::fixed(Idle), 3_600_000.0 + i as f64 * 60_000.0);
                        t.term.argv = vec![process.to_string()];
                        v.push(("agents", t));
                    }
                    // An agent nobody listed, known by its own report (OSC 7501 `app`): the generic glyph.
                    let mut t = term(&(4 + ZOO.len()).to_string(), "node", "my-bot", &format!("{HOME}/agents"), Script::fixed(Idle), 7_200_000.0);
                    t.term.agent = "my-bot".into();
                    v.push(("agents", t));
                    v
                },
            ),
            _ => (
                vec![("home", "home", HOME.to_string())],
                vec![
                    ("home", term("1", "zsh", "", HOME, Script::fixed(Idle), 30_000.0)),
                    ("home", term("2", "nvim", "notes.md", HOME, Script::fixed(Idle), 600_000.0)),
                ],
            ),
        };
        let mut ts = ts;
        if h.config.id == "demostudio" {
            // What the agents said through structured signals (the core's `activity`): Claude Code's
            // title is its topic behind a status glyph, and each says what its last turn finished with.
            for (_, t) in ts.iter_mut() {
                let a = &mut t.term.activity;
                match t.term.id.as_str() {
                    "1" => {
                        t.term.title = "✳ Adding Apple Pay to checkout".into();
                        a.doing = "Adding Apple Pay to checkout".into();
                        a.doing_from = "title".into();
                        a.summary = "Apple Pay works in checkout and 31 tests pass; the merchant id still needs its production value.".into();
                    }
                    "2" => a.waiting = "Allow pnpm db:migrate?".into(),
                    "5" => {
                        a.doing = "Tokens for the dark palette".into();
                        a.doing_from = "title".into();
                        a.summary = "Added 24 dark tokens; Button, Card and Input use them and Storybook builds.".into();
                    }
                    _ => {}
                }
            }
        }
        h.workspaces = ws.into_iter().map(|(i, n, c)| (i.to_string(), n.to_string(), c)).collect();
        h.terminals = ts.into_iter().map(|(w, t)| (w.to_string(), t)).collect();
        h.doc = Document {
            // A `dir:` workspace is a folder group: no space of the document holds its terminals.
            spaces: h
                .workspaces
                .iter()
                .filter(|(id, _, _)| !id.starts_with("dir:"))
                .map(|(id, name, cwd)| Space {
                    id: id.clone(),
                    name: name.clone(),
                    folder: cwd.clone(),
                    tabs: h
                        .terminals
                        .iter()
                        .filter(|(w, _)| w == id)
                        .map(|(_, t)| Tab::new(&format!("tb{id}-{}", t.term.id), &format!("p{id}-{}", t.term.id), &t.term.id))
                        .collect(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
    }

    fn terminal_mut(&mut self, key: &TerminalKey) -> Result<&mut MockTerminal, BackendError> {
        let h = self.hosts.get_mut(&key.host).ok_or_else(|| BackendError::NotConnected(key.host.clone()))?;
        if !h.state.is_connected() {
            return Err(BackendError::NotConnected(key.host.clone()));
        }
        h.terminals
            .iter_mut()
            .map(|(_, t)| t)
            .find(|t| t.term.id == key.terminal)
            .ok_or_else(|| BackendError::NotFound(format!("terminal {}", key.terminal)))
    }

    /// The shell's answer to one command line.
    fn run_command(cwd: &str, cmd: &str) -> Vec<Vec<Run>> {
        let cmd = cmd.trim();
        let (name, rest) = cmd.split_once(' ').unwrap_or((cmd, ""));
        match name {
            "" => vec![],
            "ls" => vec![vec![
                Run::fg("README.md  ", 7),
                Run::fg("src/  ", 4).bold(),
                Run::fg("package.json  ", 7),
                Run::fg("node_modules/", 4).bold(),
            ]],
            "pwd" => vec![vec![Run::plain(cwd)]],
            "whoami" => vec![vec![Run::plain("dev")]],
            "echo" => vec![vec![Run::plain(rest)]],
            "date" => vec![vec![Run::plain("Sat Nov 29 09:42:00 UTC 2026")]],
            _ => vec![vec![Run::plain(format!("zsh: command not found: {name}"))]],
        }
    }

    fn type_into(t: &mut MockTerminal, bytes: &[u8]) -> bool {
        // Answers whether the shell asked to close (`exit`).
        let text = String::from_utf8_lossy(bytes).to_string();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' | '\n' => {
                    let cmd = std::mem::take(&mut t.input);
                    if cmd.trim() == "exit" {
                        return true;
                    }
                    if cmd.trim() == "clear" {
                        t.screen.lines.clear();
                    } else {
                        let out = Self::run_command(&t.term.cwd, &cmd);
                        t.screen.lines.extend(out);
                    }
                    t.screen.lines.push(prompt(&t.term.cwd));
                }
                '\x7f' | '\x08' => {
                    t.input.pop();
                    if let Some(last) = t.screen.lines.last_mut() {
                        if last.len() > 3 {
                            if let Some(r) = last.last_mut() {
                                r.text.pop();
                                if r.text.is_empty() {
                                    last.pop();
                                }
                            }
                        }
                    }
                }
                '\x03' => {
                    t.input.clear();
                    if let Some(last) = t.screen.lines.last_mut() {
                        last.push(Run::plain("^C"));
                    }
                    t.screen.lines.push(prompt(&t.term.cwd));
                }
                '\x1b' => {
                    // A key sequence (arrows, Alt): CSI or SS3, consumed, nothing drawn.
                    if let Some(&n) = chars.peek() {
                        if n == '[' || n == 'O' {
                            chars.next();
                            while let Some(&d) = chars.peek() {
                                chars.next();
                                if d.is_ascii_alphabetic() || d == '~' {
                                    break;
                                }
                            }
                        }
                    }
                }
                '\t' => {}
                c if (c as u32) < 0x20 => {}
                c => {
                    t.input.push(c);
                    if let Some(last) = t.screen.lines.last_mut() {
                        last.push(Run::plain(c.to_string()));
                    }
                }
            }
        }
        let max = ROWS as usize * 4;
        if t.screen.lines.len() > max {
            let drop = t.screen.lines.len() - max;
            t.screen.lines.drain(..drop);
        }
        let last_len =
            t.screen.lines.last().map(|l| l.iter().map(|r| r.text.chars().count()).sum::<usize>()).unwrap_or(0);
        t.screen.cursor = Some((last_len as u16, t.screen.lines.len().saturating_sub(1) as u16));
        false
    }
}

impl Backend for MockBackend {
    fn connect(&mut self, host: &HostConfig, now_ms: f64) {
        self.now = self.now.max(now_ms);
        let now = self.now;
        let behavior = Behavior::of(&host.address);
        let entry = self.hosts.entry(host.id.clone()).or_insert_with(|| MockHost {
            config: host.clone(),
            behavior,
            state: ConnectionState::Disconnected,
            since: now,
            workspaces: vec![],
            terminals: vec![],
            doc: Document::default(),
            built: false,
            attached: vec![],
            seq: 0,
            acked: 0,
            bytes_in: 0,
            bytes_out: 0,
            last_error: String::new(),
            git: MockGit::default(),
        });
        entry.config = host.clone();
        entry.behavior = behavior;
        if matches!(entry.state, ConnectionState::Connected { .. } | ConnectionState::Connecting) {
            return;
        }
        let id = host.id.clone();
        self.log(&id, format!("dialling {} (QUIC)", host.endpoint()));
        self.set_state(&id, ConnectionState::Connecting);
    }

    fn disconnect(&mut self, host: &str) {
        self.set_state(host, ConnectionState::Disconnected);
    }

    fn forget(&mut self, host: &str) {
        self.hosts.remove(host);
    }

    fn state(&self, host: &str) -> ConnectionState {
        self.hosts.get(host).map(|h| h.state.clone()).unwrap_or(ConnectionState::Disconnected)
    }

    fn workspaces(&self, host: &str) -> Vec<Workspace> {
        let Some(h) = self.hosts.get(host) else { return vec![] };
        if !h.state.is_connected() {
            return vec![];
        }
        // Like a real core: the document's spaces in its order, under the name it gives them.
        let mut order: Vec<&(String, String, String)> = h.workspaces.iter().collect();
        order.sort_by_key(|(id, _, _)| h.doc.spaces.iter().position(|s| &s.id == id).unwrap_or(usize::MAX));
        order
            .into_iter()
            .map(|(id, name, cwd)| Workspace {
                id: id.clone(),
                name: h.doc.space(id).map(|s| s.name.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| name.clone()),
                cwd: cwd.clone(),
                terminals: h.terminals.iter().filter(|(w, _)| w == id).map(|(_, t)| t.term.clone()).collect(),
            })
            .collect()
    }

    fn server_info(&self, host: &str) -> Option<ServerInfo> {
        let h = self.hosts.get(host)?;
        h.state.is_connected().then(|| ServerInfo {
            version: "rgn 0.1.26".into(),
            features: ["regina_echo", "pty_state", "input_ack", crate::project_icons::FEATURE, crate::agent_theme::FEATURE, crate::telegram::FEATURE, crate::file_links::FEATURE, crate::file_browser::FEATURE]
                .into_iter()
                .filter(|f| !self.old_core || (*f != crate::project_icons::FEATURE && *f != crate::agent_theme::FEATURE && *f != crate::telegram::FEATURE && *f != crate::file_links::FEATURE && *f != crate::file_browser::FEATURE))
                // The staging box's core predates `terminal.paths` (docs/file-links.md: a core not updated since).
                .filter(|f| !(host == OLD_PATHS_HOST && *f == crate::file_links::FEATURE))
                .map(String::from)
                .collect(),
            machine: h.config.name.clone(),
            // Each demo core its own permanent id: the demo machine `studio` is the demo host Studio's core.
            core_id: format!("demo-{}", h.config.id),
            home: HOME.into(),
            cert_sha256: MOCK_CERT.into(),
        })
    }

    fn diagnostics(&self, host: &str) -> Diagnostics {
        let Some(h) = self.hosts.get(host) else { return Diagnostics::default() };
        let transport = match &h.state {
            ConnectionState::Connected { transport } => Some(*transport),
            _ => None,
        };
        Diagnostics {
            transport,
            rtt_ms: transport.map(|t| if t == Transport::Quic { 38.0 } else { 52.0 }),
            bytes_in: h.bytes_in,
            bytes_out: h.bytes_out,
            fallback_reason: if transport == Some(Transport::Tcp) {
                "UDP to the host is blocked on this network; using the pinned TCP+TLS fallback".into()
            } else {
                String::new()
            },
            server: self.server_info(host).unwrap_or_default(),
            last_error: h.last_error.clone(),
        }
    }

    fn attach(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<Attached, BackendError> {
        let t = self.terminal_mut(key)?;
        t.term.cols = cols.max(2);
        t.term.rows = rows.max(2);
        let h = self.hosts.get_mut(&key.host).expect("terminal_mut checked the host");
        if !h.attached.contains(&key.terminal) {
            h.attached.push(key.terminal.clone());
        }
        Ok(Attached::ready(key.clone(), cols.max(2), rows.max(2), true))
    }

    fn detach(&mut self, key: &TerminalKey) {
        if let Some(h) = self.hosts.get_mut(&key.host) {
            h.attached.retain(|t| t != &key.terminal);
        }
    }

    fn send_input(&mut self, key: &TerminalKey, bytes: &[u8], now_ms: f64) -> Result<u64, BackendError> {
        let t = self.terminal_mut(key)?;
        t.term.last_activity_ms = now_ms;
        let closes = if t.shell { Self::type_into(t, bytes) } else { false };
        let h = self.hosts.get_mut(&key.host).expect("checked");
        h.seq += 1;
        h.bytes_out += bytes.len() as u64;
        h.bytes_in += bytes.len() as u64;
        let seq = h.seq;
        if closes {
            self.close_terminal(key)?;
        }
        Ok(seq)
    }

    fn resize(&mut self, key: &TerminalKey, cols: u16, rows: u16) -> Result<(), BackendError> {
        if cols == 0 || rows == 0 {
            return Err(BackendError::Refused("a terminal needs at least one row and column".into()));
        }
        let t = self.terminal_mut(key)?;
        t.term.cols = cols;
        t.term.rows = rows;
        t.screen.cols = cols;
        t.screen.rows = rows;
        Ok(())
    }

    fn create_terminal(&mut self, host: &str, workspace: &str, now_ms: f64) -> Result<(), BackendError> {
        let id = self.next_id;
        let h = self.hosts.get_mut(host).ok_or_else(|| BackendError::NotConnected(host.into()))?;
        if !h.state.is_connected() {
            return Err(BackendError::NotConnected(host.into()));
        }
        let cwd = h
            .workspaces
            .iter()
            .find(|(w, _, _)| w == workspace)
            .map(|(_, _, c)| c.clone())
            .ok_or_else(|| BackendError::NotFound(format!("workspace {workspace}")))?;
        self.next_id += 1;
        let tid = id.to_string();
        h.terminals.push((
            workspace.to_string(),
            MockTerminal {
                term: Terminal {
                    id: tid.clone(),
                    title: String::new(),
                    custom_title: String::new(),
                    cwd: cwd.clone(),
                    program: "zsh".into(),
                    agent: String::new(),
                    argv: Vec::new(),
                    status: Status::Idle,
                    status_kind: String::new(),
                    status_message: String::new(),
                    activity: crate::model::Activity::default(),
                    turn: 0,
                    reported: false,
                    state_word: String::new(),
                    last_activity_ms: now_ms,
                    cols: COLS,
                    rows: ROWS,
                    keep: false,
                    has_resume: false,
                },
                script: Script::fixed(Status::Idle),
                started: now_ms,
                screen: screen_for("zsh", &cwd, ""),
                input: String::new(),
                shell: true,
            },
        ));
        self.events.push(BackendEvent::Topology { host: host.into() });
        self.events.push(BackendEvent::Created { host: host.into(), workspace: workspace.into(), key: TerminalKey::new(host, tid) });
        Ok(())
    }

    fn layout(&self, host: &str) -> Option<LayoutState> {
        let h = self.hosts.get(host).filter(|h| h.state.is_connected())?;
        Some(LayoutState { doc: h.doc.clone(), loaded: true, problem: String::new() })
    }

    fn layout_edit(&mut self, host: &str, ops: Vec<LayoutOp>) -> Result<(), BackendError> {
        let h = self.hosts.get_mut(host).ok_or_else(|| BackendError::NotConnected(host.into()))?;
        for op in &ops {
            h.doc.apply(op);
            if let LayoutOp::CloseSpace { id } = op {
                h.workspaces.retain(|(w, _, _)| w != id);
            }
        }
        self.events.push(BackendEvent::Topology { host: host.into() });
        Ok(())
    }

    fn create_in(&mut self, host: &str, plan: NewIn, now_ms: f64) -> Result<(), BackendError> {
        let (space, ops) = {
            let h = self.hosts.get_mut(host).ok_or_else(|| BackendError::NotConnected(host.into()))?;
            if !h.state.is_connected() {
                return Err(BackendError::NotConnected(host.into()));
            }
            match &plan {
                NewIn::Space { space, name, folder, .. } => {
                    let cwd = if folder.is_empty() { HOME.to_string() } else { folder.clone() };
                    // An unnamed space goes by its folder (a new worktree's, say), as the core names one.
                    let folder_name = cwd.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
                    let label = if !name.trim().is_empty() {
                        name.trim().to_string()
                    } else if !folder.is_empty() && !folder_name.is_empty() {
                        folder_name
                    } else {
                        "Space".to_string()
                    };
                    h.workspaces.push((space.clone(), label, cwd));
                }
                NewIn::Tab { space, .. } if !h.workspaces.iter().any(|(w, _, _)| w == space) => {
                    return Err(BackendError::NotFound(format!("space {space}")));
                }
                NewIn::Tab { .. } | NewIn::Pane { .. } => {}
            }
            let space = match &plan {
                NewIn::Space { space, .. } | NewIn::Tab { space, .. } | NewIn::Pane { space, .. } => space.clone(),
            };
            (space, plan)
        };
        self.create_terminal(host, &space, now_ms)?;
        // The terminal just made is the last one of that workspace.
        let tid = self.hosts[host].terminals.iter().rev().find(|(w, _)| *w == space).map(|(_, t)| t.term.id.clone()).unwrap_or_default();
        let op = match ops {
            NewIn::Space { space, tab, pane, name, folder, machine } => {
                let mut s = Space { id: space, name, folder, tabs: vec![Tab::new(&tab, &pane, &tid)], ..Default::default() };
                // A demo of a machine's space says which machine it is on.
                if let Some(m) = machine {
                    s.rest.insert("machine".into(), serde_json::Value::String(m));
                }
                LayoutOp::AddSpace { space: s }
            }
            NewIn::Tab { space, tab, pane, name, at, .. } => {
                let mut t = Tab::new(&tab, &pane, &tid);
                if !name.trim().is_empty() {
                    t.set_name(&name);
                }
                LayoutOp::AddTab { space, tab: t, at }
            }
            NewIn::Pane { space, tab, target, axis, pane, container, .. } => {
                LayoutOp::SplitPane { space, tab, target, axis, new_pane: pane, terminal: tid, container }
            }
        };
        self.hosts.get_mut(host).expect("checked").doc.apply(&op);
        Ok(())
    }

    fn close_terminal(&mut self, key: &TerminalKey) -> Result<(), BackendError> {
        self.terminal_mut(key)?;
        let h = self.hosts.get_mut(&key.host).expect("checked");
        h.terminals.retain(|(_, t)| t.term.id != key.terminal);
        h.attached.retain(|t| t != &key.terminal);
        self.events.push(BackendEvent::Topology { host: key.host.clone() });
        Ok(())
    }

    fn rename_terminal(&mut self, key: &TerminalKey, title: &str) -> Result<(), BackendError> {
        let t = self.terminal_mut(key)?;
        t.term.custom_title = title.trim().chars().take(80).collect();
        self.events.push(BackendEvent::Topology { host: key.host.clone() });
        Ok(())
    }

    fn screen(&self, key: &TerminalKey) -> Option<Screen> {
        let h = self.hosts.get(&key.host)?;
        h.terminals.iter().find(|(_, t)| t.term.id == key.terminal).map(|(_, t)| t.screen.clone())
    }

    fn poll(&mut self, now_ms: f64) -> Vec<BackendEvent> {
        self.now = self.now.max(now_ms);
        let now = self.now;
        let ids: Vec<HostId> = self.hosts.keys().cloned().collect();
        for id in ids {
            let (behavior, state, since, pin) = {
                let h = &self.hosts[&id];
                (h.behavior, h.state.clone(), h.since, h.config.cert_sha256.clone())
            };
            let elapsed = now - since;
            match state {
                ConnectionState::Connecting | ConnectionState::Reconnecting { .. } => match behavior {
                    Behavior::Unreachable if elapsed >= FAIL_MS => {
                        self.set_state(&id, ConnectionState::Failed { reason: "No route to host".into() })
                    }
                    Behavior::BadToken if elapsed >= CONNECT_MS => self.set_state(
                        &id,
                        ConnectionState::Failed { reason: "The host refused this device's token".into() },
                    ),
                    Behavior::BadPin if elapsed >= CONNECT_MS => self.set_state(
                        &id,
                        ConnectionState::Failed {
                            reason: "The host's certificate does not match the pinned fingerprint".into(),
                        },
                    ),
                    Behavior::Healthy | Behavior::Flaky if elapsed >= CONNECT_MS => {
                        if !pin.is_empty() && pin != MOCK_CERT {
                            // A host the person paired, seen through Demo
                            // Mode's simulated core (BUG-04): say why.
                            self.set_state(
                                &id,
                                ConnectionState::Failed {
                                    reason: "Demo Mode: the simulated host's certificate does not match the pinned fingerprint. Turn Demo Mode off to connect to this host.".into(),
                                },
                            );
                        } else {
                            let h = self.hosts.get_mut(&id).expect("listed");
                            Self::build(h, now);
                            self.set_state(&id, ConnectionState::Connected { transport: Transport::Quic });
                            self.events.push(BackendEvent::Topology { host: id.clone() });
                        }
                    }
                    Behavior::UdpBlocked if elapsed >= CONNECT_MS * 3.0 => {
                        self.log(&id, "QUIC handshake timed out; trying TCP+TLS");
                        let h = self.hosts.get_mut(&id).expect("listed");
                        Self::build(h, now);
                        self.set_state(&id, ConnectionState::Connected { transport: Transport::Tcp });
                        self.events.push(BackendEvent::Topology { host: id.clone() });
                    }
                    _ => {}
                },
                ConnectionState::Connected { .. } if behavior == Behavior::Flaky && elapsed >= FLAKY_UP_MS => {
                    self.log(&id, "connection lost: idle timeout");
                    self.set_state(
                        &id,
                        ConnectionState::Reconnecting {
                            attempt: 1,
                            reason: "the connection dropped: idle timeout".into(),
                        },
                    );
                }
                _ => {}
            }
            // A flaky host comes back after a short gap.
            if let ConnectionState::Reconnecting { .. } = self.hosts[&id].state {
                if behavior == Behavior::Flaky && now - self.hosts[&id].since >= FLAKY_DOWN_MS {
                    self.set_state(&id, ConnectionState::Connected { transport: Transport::Quic });
                    self.log(&id, "resumed: terminals reattached");
                }
            }
            // Status scripts, only while connected (a disconnected host reports nothing new).
            if self.hosts[&id].state.is_connected() {
                let mut changes = vec![];
                let h = self.hosts.get_mut(&id).expect("listed");
                for (_, t) in h.terminals.iter_mut() {
                    let next = t.script.at(now - t.started);
                    if next != t.term.status {
                        changes.push((t.term.id.clone(), t.term.status, next));
                        t.term.status = next;
                        t.term.last_activity_ms = now;
                    } else if next == Status::Running {
                        t.term.last_activity_ms = now;
                    }
                }
                if h.seq > h.acked {
                    let acked = h.seq;
                    h.acked = acked;
                    for a in h.attached.clone() {
                        self.events.push(BackendEvent::Term {
                            key: TerminalKey::new(id.clone(), a),
                            event: TermStream::PtyState { echo: true, icanon: true, ack_seq: acked },
                        });
                    }
                }
                for (tid, from, to) in changes {
                    self.events.push(BackendEvent::StatusChanged { key: TerminalKey::new(id.clone(), tid), from, to });
                }
            }
        }
        std::mem::take(&mut self.events)
    }

    fn rpc(&mut self, host: &str, method: &str, params: String) -> Result<u64, BackendError> {
        if !self.hosts.get(host).is_some_and(|h| h.state.is_connected()) {
            return Err(BackendError::NotConnected(host.into()));
        }
        let p: serde_json::Value = serde_json::from_str(&params).unwrap_or_default();
        let text = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        self.rpc_seq += 1;
        let token = self.rpc_seq;
        let result = match method {
            "machine.list" => Ok(serde_json::json!({
                "machines": self.machines.iter().enumerate().map(|(i, (name, target))| serde_json::json!({
                    "name": name, "target": target, "via": false, "version": "0.1.31", "host": name, "id": format!("demo-{}", if name == "studio" { "demostudio" } else { name.as_str() }),
                    "state": if i == 0 { "connected" } else { "needs_login" },
                })).collect::<Vec<_>>()
            })
            .to_string()),
            "machine.add" => {
                let target = if text("target").is_empty() { text("via") } else { text("target") };
                let name = if text("name").is_empty() { target.rsplit('@').next().unwrap_or(&target).to_string() } else { text("name") };
                if self.machines.iter().any(|(n, _)| *n == name) {
                    Err(format!("machine {name} exists"))
                } else {
                    self.machines.push((name, target));
                    Ok("{}".to_string())
                }
            }
            "machine.rename" => match self.machines.iter_mut().find(|(n, _)| *n == text("machine")) {
                Some(m) => {
                    m.0 = text("new_name");
                    Ok("{}".to_string())
                }
                None => Err("unknown machine".to_string()),
            },
            "machine.rm" => {
                let before = self.machines.len();
                self.machines.retain(|(n, _)| *n != text("machine"));
                if self.machines.len() < before { Ok("{}".to_string()) } else { Err("unknown machine".to_string()) }
            }
            // A file of the demo machine: `demo.bin` is 2.5 MiB of a counting pattern, `huge.bin` 30 MiB of zeros.
            // The file browser's reads (docs/file-manager.md): an absolute path of the demo tree.
            "file.read_bytes" if text("path").starts_with('/') => {
                self.files_calls.push((method.to_string(), params.clone()));
                let offset = p.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
                let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(1 << 20).min(1 << 20);
                demo_read(&text("path"), offset, limit).map(|(bytes, size)| {
                    serde_json::json!({"data": crate::transfer::b64_encode(&bytes), "eof": offset + bytes.len() as u64 >= size, "size": size, "offset": offset, "bytes": bytes.len()}).to_string()
                })
            }
            m if m == crate::file_browser::METHOD && self.old_core => Err(format!("unknown method {m}")),
            m if m == crate::file_browser::METHOD => {
                self.files_calls.push((method.to_string(), params.clone()));
                let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(200) as usize;
                demo_page(&text("path"), p.get("cursor").and_then(|v| v.as_str()), limit).map(|v| v.to_string())
            }
            "file.read_bytes" => {
                let size: usize = match text("path").as_str() {
                    "demo.bin" => 5 << 19,
                    "huge.bin" => 30 << 20,
                    _ => 0,
                };
                let offset = p.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(1 << 20) as usize;
                let end = size.min(offset + limit);
                let bytes: Vec<u8> = (offset..end).map(|i| if size == 30 << 20 { 0 } else { (i % 251) as u8 }).collect();
                if size == 0 {
                    Err("no such file".to_string())
                } else {
                    Ok(serde_json::json!({"data": crate::transfer::b64_encode(&bytes), "eof": end >= size, "size": size}).to_string())
                }
            }
            // The demo projects' icons (the core searches the folder; these stand in): storefront and
            // design-system have one, every other folder none.
            "project.icon" if self.old_core => Err("unknown method project.icon".to_string()),
            "project.icon" => {
                self.icon_calls += 1;
                let cwd = text("cwd");
                let project = ["storefront", "design-system"].into_iter().find(|p| cwd.starts_with(&format!("{HOME}/code/{p}")));
                Ok(match project {
                    Some(p) => {
                        let svg = demo_icon(p);
                        serde_json::json!({
                            "root": format!("{HOME}/code/{p}"),
                            "icon": {"mime": "image/svg+xml", "data": crate::transfer::b64_encode(svg.as_bytes()), "name": "favicon.svg", "bytes": svg.len()},
                        })
                    }
                    None => serde_json::json!({"root": if cwd.is_empty() { serde_json::Value::Null } else { cwd.into() }, "icon": null}),
                }
                .to_string())
            }
            // The demo machine's agents: Claude Code installed (its theme goes to auto), the others not.
            "agent.theme" if self.old_core => Err("unknown method agent.theme".to_string()),
            "agent.theme" => {
                self.agent_theme_calls.push((host.to_string(), params.clone()));
                let restore = p.get("restore").and_then(|v| v.as_bool()).unwrap_or(false);
                let (status, value) = if restore { ("restored", "dark") } else { ("set", "auto") };
                Ok(serde_json::json!({"agents": [
                    {"agent": "claude", "file": format!("{HOME}/.claude.json"), "status": status, "value": value, "live": true, "note": ""},
                    {"agent": "codex", "file": null, "status": "absent", "value": null, "live": false, "note": "not installed here"},
                ]})
                .to_string())
            }
            m if m.starts_with("telegram.") && self.old_core => Err(format!("unknown method {m}")),
            m if m.starts_with("telegram.") => {
                self.telegram_calls.push((host.to_string(), m.to_string(), params.clone()));
                let st = self.telegram.entry(host.to_string()).or_insert_with(|| crate::telegram::Status { enabled: true, input: true, redact_defaults: true, ..Default::default() });
                demo_telegram(st, m, &p)
            }
            // The demo machines' files (docs/file-links.md): a few folders and files under the demo home.
            m if m == crate::file_links::METHOD && (self.old_core || host == OLD_PATHS_HOST) => Err(format!("unknown method {m}")),
            m if m == crate::file_links::METHOD => {
                self.paths_calls.push((host.to_string(), params.clone()));
                let terminal = text("terminal");
                let cwd = self
                    .hosts
                    .get(host)
                    .and_then(|h| h.terminals.iter().find(|(_, t)| t.term.id == terminal))
                    .map(|(_, t)| t.term.cwd.clone())
                    .unwrap_or_else(|| HOME.to_string());
                let entries: Vec<serde_json::Value> = p["paths"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
                    .map(|asked| {
                        let abs = demo_resolve(asked, &cwd);
                        let kind = abs.as_deref().and_then(demo_kind);
                        serde_json::json!({"path": asked, "abs": abs.unwrap_or_default(), "exists": kind.is_some(), "kind": kind.unwrap_or("")})
                    })
                    .collect();
                Ok(serde_json::json!({"cwd": cwd, "user": "dev", "host": host, "entries": entries}).to_string())
            }
            other => Err(format!("the demo core has no {other}")),
        };
        self.events.push(BackendEvent::Rpc { host: host.into(), token, result });
        Ok(token)
    }

    fn exec(&mut self, host: &str, call: ExecCall) -> Result<u64, BackendError> {
        let h = self.hosts.get_mut(host).filter(|h| h.state.is_connected()).ok_or_else(|| BackendError::NotConnected(host.into()))?;
        let out = match (call.argv.first().map(String::as_str), &call.line) {
            // The machine's home, from its shell.
            (Some("sh"), None) if call.argv.get(2).is_some_and(|l| l.contains("$HOME")) => ExecOutput::done(0, HOME),
            (Some("git"), None) => h.git.run(&call.argv[1..], call.cwd.as_deref().unwrap_or(HOME)),
            (Some(p), None) => ExecOutput::failed(127, &format!("{p}: not something the demo core runs\n")),
            _ => ExecOutput::failed(127, "the demo core runs no shell lines\n"),
        };
        // Its own numbers, far from the terminals' (a run must not change the next terminal's id).
        self.exec_seq += 1;
        let token = 1_000_000_000 + self.exec_seq;
        self.events.push(BackendEvent::Rpc { host: host.into(), token, result: Ok(out.to_text()) });
        Ok(token)
    }

    fn kind(&self) -> &'static str {
        "mock"
    }

}

impl MockBackend {
    /// How many `exec` runs the demo answered (tests).
    pub fn exec_count(&self) -> u64 {
        self.exec_seq
    }
}

/// The demo core's Telegram bridge (docs/telegram-bridge.md): the same answers a core gives, kept in
/// memory, with one demo bot `@demo_regina_bot` for any token of the right shape. A token is never kept:
/// only whether one is set, as the core shows it. A tab linked with "Ask before a new sender" on gets one
/// held demo sender (Sam, 777) to allow or refuse.
fn demo_telegram(st: &mut crate::telegram::Status, method: &str, p: &serde_json::Value) -> Result<String, String> {
    use crate::telegram::{Held, Link};
    use serde_json::json;
    const BOT: (i64, &str) = (123456, "demo_regina_bot");
    let token_ok = |v: &serde_json::Value| -> Result<Option<bool>, String> {
        match v {
            serde_json::Value::Null => Ok(Some(false)),
            serde_json::Value::String(t) => {
                let ok = t.split_once(':').is_some_and(|(id, rest)| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && rest.len() >= 20);
                if ok { Ok(Some(true)) } else { Err("refused: that is not a bot token (BotFather gives one like 123456789:AA…)".into()) }
            }
            _ => Ok(None),
        }
    };
    let link_view = |st: &crate::telegram::Status, l: &Link| -> serde_json::Value {
        let has_token = l.token == "own" || (l.token == "general" && st.general);
        let live = st.enabled && st.input && l.input && l.chat.is_some() && has_token && (!l.allow.is_empty() || l.confirm);
        json!({
            "terminal": l.terminal, "linked": true,
            "token": if has_token { l.token.as_str() } else { "none" },
            "bot": if has_token { json!({"id": BOT.0, "username": BOT.1}) } else { serde_json::Value::Null },
            "chat": l.chat, "output": l.output, "screen": l.screen, "input": l.input, "allow": l.allow, "refused": [],
            "confirm": l.confirm, "hear_agents": l.hear_agents, "unaddressed": l.unaddressed, "muted": l.muted,
            "pending": l.pending.iter().map(|h| json!({"user": h.user, "name": h.name, "text": h.text, "ms": 1})).collect::<Vec<_>>(),
            "state": if !st.enabled { "off" } else if has_token { "ok" } else { "no_token" }, "error": null, "live_input": live,
        })
    };
    let status = |st: &crate::telegram::Status| -> String {
        json!({
            "enabled": st.enabled, "input": st.input, "redact_defaults": st.redact_defaults, "redact": st.redact,
            "general": {"token": st.general, "bot": if st.general { json!({"id": BOT.0, "username": BOT.1}) } else { serde_json::Value::Null }},
            "links": st.links.iter().map(|l| link_view(st, l)).collect::<Vec<_>>(),
            "bots": if st.general || st.links.iter().any(|l| l.token == "own") { json!([{"id": BOT.0, "username": BOT.1, "state": "ok", "error": null, "chats_seen": [{"id": -1001234567890i64, "title": "Agents", "type": "supergroup", "ms": 1}]}]) } else { json!([]) },
        })
        .to_string()
    };
    let terminal = p["terminal"].as_str().unwrap_or_default().to_string();
    match method {
        "telegram.status" => Ok(status(st)),
        "telegram.general.set" => {
            if let Some(t) = p.get("token") {
                if let Some(set) = token_ok(t)? {
                    st.general = set;
                }
            }
            for (k, f) in [("enabled", &mut st.enabled), ("input", &mut st.input), ("redact_defaults", &mut st.redact_defaults)] {
                if let Some(b) = p[k].as_bool() {
                    *f = b;
                }
            }
            if let Some(r) = p["redact"].as_array() {
                st.redact = r.iter().filter_map(|x| x.as_str()).map(String::from).collect();
            }
            Ok(status(st))
        }
        "telegram.link.get" => Ok(match st.link(&terminal) {
            Some(l) => link_view(st, l),
            None => json!({"terminal": terminal, "linked": false, "token": "none", "bot": null, "chat": null, "live_input": false}),
        }
        .to_string()),
        "telegram.link.set" => {
            let own = match p.get("token") {
                Some(t) => token_ok(t)?,
                None => None,
            };
            if !st.links.iter().any(|l| l.terminal == terminal) {
                st.links.push(Link { terminal: terminal.clone(), linked: true, token: "general".into(), output: true, screen: true, confirm: true, unaddressed: "one".into(), ..Default::default() });
            }
            let l = st.links.iter_mut().find(|l| l.terminal == terminal).expect("just made");
            if let Some(o) = own {
                l.token = if o { "own".into() } else { "general".into() };
            }
            if let Some(c) = p["chat"].as_i64() {
                l.chat = Some(c);
            }
            for (k, f) in [("output", &mut l.output), ("screen", &mut l.screen), ("input", &mut l.input), ("confirm", &mut l.confirm), ("hear_agents", &mut l.hear_agents)] {
                if let Some(b) = p[k].as_bool() {
                    *f = b;
                }
            }
            if let Some(a) = p["allow"].as_array() {
                l.allow = a.iter().filter_map(|x| x.as_i64()).collect();
            }
            if let Some(u) = p["unaddressed"].as_str() {
                l.unaddressed = u.into();
            }
            if l.chat.is_some() && l.confirm && l.pending.is_empty() && !l.allow.contains(&777) {
                l.pending.push(Held { user: 777, name: "Sam (demo)".into(), text: "git status".into() });
            }
            let l = l.clone();
            Ok(link_view(st, &l).to_string())
        }
        "telegram.link.clear" => {
            let had = st.links.iter().any(|l| l.terminal == terminal);
            st.links.retain(|l| l.terminal != terminal);
            Ok(json!({"cleared": had}).to_string())
        }
        "telegram.link.mute" | "telegram.link.approve" | "telegram.link.test" => {
            let Some(l) = st.links.iter_mut().find(|l| l.terminal == terminal) else { return Err(format!("not_found: {terminal} is not linked to Telegram")) };
            match method {
                "telegram.link.mute" => {
                    let kind = p["kind"].as_str().unwrap_or_default().to_string();
                    l.muted.retain(|k| *k != kind);
                    if p["muted"].as_bool().unwrap_or(true) {
                        l.muted.push(kind);
                    }
                }
                "telegram.link.approve" => {
                    let user = p["user"].as_i64().unwrap_or(0);
                    l.pending.retain(|h| h.user != user);
                    if p["allow"].as_bool().unwrap_or(true) && !l.allow.contains(&user) {
                        l.allow.push(user);
                    }
                }
                _ => return Ok(json!({"sent": true}).to_string()),
            }
            let l = l.clone();
            Ok(link_view(st, &l).to_string())
        }
        other => Err(format!("unknown method {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_cycle_or_stop() {
        let s = Script { steps: vec![(10.0, Status::Running), (5.0, Status::Done)], once: false };
        assert_eq!(s.at(0.0), Status::Running);
        assert_eq!(s.at(9.9), Status::Running);
        assert_eq!(s.at(10.0), Status::Done);
        assert_eq!(s.at(15.0), Status::Running);
        let once = Script { steps: vec![(10.0, Status::Running), (1.0, Status::Done)], once: true };
        assert_eq!(once.at(1e9), Status::Done);
    }

    #[test]
    fn the_shell_answers_and_edits() {
        let mut t = MockTerminal {
            term: Terminal {
                id: "1".into(),
                title: String::new(),
                custom_title: String::new(),
                cwd: "/home/dev/x".into(),
                program: "zsh".into(),
                agent: String::new(),
                argv: Vec::new(),
                status: Status::Idle,
                status_kind: String::new(),
                status_message: String::new(),
                activity: crate::model::Activity::default(),
                turn: 0,
                reported: false,
                state_word: String::new(),
                last_activity_ms: 0.0,
                cols: 80,
                rows: 24,
                keep: false,
                has_resume: false,
            },
            script: Script::fixed(Status::Idle),
            started: 0.0,
            screen: screen_for("zsh", "/home/dev/x", ""),
            input: String::new(),
            shell: true,
        };
        assert!(!MockBackend::type_into(&mut t, b"echo hix\x7f\r"));
        let text = t.screen.text();
        assert!(text.contains("echo hi\n"), "{text}");
        assert!(text.ends_with("hi\n~/x ❯ "), "{text}");
        assert!(!MockBackend::type_into(&mut t, b"\x1b[Apwd\r"));
        assert!(t.screen.text().contains("/home/dev/x"));
        MockBackend::type_into(&mut t, b"clear\r");
        assert_eq!(t.screen.text(), "~/x ❯ ");
        assert!(MockBackend::type_into(&mut t, b"exit\r"));
    }
}
