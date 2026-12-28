//! What the screens show: paired hosts, their connection, and the workspaces
//! and terminals a core reports. These mirror regina-client's records (the
//! brief in mobile/README.md, "Talking to regina-core") so the real client maps
//! onto them field for field.

use serde::{Deserialize, Serialize};

/// A paired host's id: app-generated, `[a-z0-9]`, never containing [`KEY_SEP`].
pub type HostId = String;

/// Separates a host id from a terminal id in a [`TerminalKey`] as text.
pub const KEY_SEP: char = '~';

/// A terminal anywhere: the host it lives on and the core's id for it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TerminalKey {
    pub host: HostId,
    pub terminal: String,
}

impl TerminalKey {
    pub fn new(host: impl Into<String>, terminal: impl Into<String>) -> Self {
        Self { host: host.into(), terminal: terminal.into() }
    }

    /// `host~terminal`: the route parameter and the view's row id.
    pub fn encode(&self) -> String {
        format!("{}{KEY_SEP}{}", self.host, self.terminal)
    }

    /// The inverse of [`TerminalKey::encode`]; the host part never holds the separator.
    pub fn decode(text: &str) -> Option<Self> {
        let (host, terminal) = text.split_once(KEY_SEP)?;
        if host.is_empty() || terminal.is_empty() {
            return None;
        }
        Some(Self::new(host, terminal))
    }
}

/// The address and transport that last completed a handshake: the next dial
/// starts there. Kept with the host (no secret in it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastGood {
    pub address: String,
    pub transport: Transport,
}

/// What a paired host needs to be dialled: the pairing record. Its `Debug`
/// never shows the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HostConfig {
    pub id: HostId,
    pub name: String,
    /// Host name or IP literal, without brackets or port.
    pub address: String,
    pub port: u16,
    /// Lowercase hex SHA-256 of the core's certificate. Always set: regina-core
    /// and regina-client pin the certificate on every dial (no trust on first use).
    pub cert_sha256: String,
    /// The bearer token: the core's `quic_auth_token`, as `rgn pair`'s code
    /// (`tok=`) carries it or as typed. Kept only in the secret store.
    pub token: String,
    /// The pinned TLS-over-TCP fallback `host:port`, when the core has one.
    #[serde(default)]
    pub tcp_address: String,
    /// Every QUIC candidate `rgn pair` listed, best first. `address`/`port` are
    /// one of them. Empty for a manually typed host or one paired by an older
    /// build, which kept one address.
    #[serde(default)]
    pub quic_candidates: Vec<String>,
    /// Every TLS-over-TCP candidate, best first.
    #[serde(default)]
    pub tcp_candidates: Vec<String>,
    /// Where the last handshake completed, tried first next time.
    #[serde(default)]
    pub last_good: Option<LastGood>,
    /// The core's permanent id from the pairing code (empty: not named), so a
    /// different core answering at the address is refused.
    #[serde(default)]
    pub core_id: String,
    /// A core on this very machine, at its own unix socket (or Windows named
    /// pipe). A host that has one is only ever reached there: the socket names
    /// exactly one core, and its own permissions are the authentication.
    #[serde(default)]
    pub local_socket: String,
    /// A core reached over ssh: an ssh target (`user@host`, a config alias),
    /// or, with `ssh_via`, a local command line that runs a shell line there.
    #[serde(default)]
    pub ssh_target: String,
    /// `ssh_target` is a command line, not an ssh target (the old core's `via`).
    #[serde(default)]
    pub ssh_via: bool,
    /// The core-side session to `connect` to over ssh (empty: its default).
    #[serde(default)]
    pub ssh_session: String,
}

impl std::fmt::Debug for HostConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostConfig")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("address", &self.address)
            .field("port", &self.port)
            .field("cert_sha256", &self.cert_sha256)
            .field("token", &format_args!("<{} bytes>", self.token.len()))
            .field("tcp_address", &self.tcp_address)
            .field("quic_candidates", &self.quic_candidates)
            .field("tcp_candidates", &self.tcp_candidates)
            .field("last_good", &self.last_good)
            .field("core_id", &self.core_id)
            .field("local_socket", &self.local_socket)
            .field("ssh_target", &self.ssh_target)
            .field("ssh_via", &self.ssh_via)
            .field("ssh_session", &self.ssh_session)
            .finish()
    }
}

impl HostConfig {
    /// Whether there is a network address to dial at all. A host with none is
    /// reached only by its local socket or over ssh, and there is nothing to
    /// race or fall back to.
    pub fn has_direct(&self) -> bool {
        !self.address.trim().is_empty()
    }

    /// How this host is reached, in one word: `local` (a socket on this
    /// machine), `paired` (a pinned address, with ssh behind it when it has
    /// one), or `ssh` (nothing but an ssh route).
    pub fn route_kind(&self) -> &'static str {
        if !self.local_socket.is_empty() {
            "local"
        } else if self.has_direct() {
            "paired"
        } else {
            "ssh"
        }
    }

    /// What the host list and the editor show for this host: the socket path
    /// for a core on this machine, `ssh <target>` for one reachable only that
    /// way, else `host:port` (bracketing an IPv6 literal).
    pub fn endpoint(&self) -> String {
        if !self.local_socket.is_empty() {
            return self.local_socket.clone();
        }
        if !self.has_direct() {
            // Nothing to dial: name the way in instead of an empty `:0`.
            if self.ssh_target.is_empty() {
                return String::new();
            }
            return if self.ssh_via { format!("via {}", self.ssh_target) } else { format!("ssh {}", self.ssh_target) };
        }
        if self.address.contains(':') {
            format!("[{}]:{}", self.address, self.port)
        } else {
            format!("{}:{}", self.address, self.port)
        }
    }

    /// Every QUIC `host:port` to dial: the candidates the link listed (the
    /// endpoint among them), or the endpoint alone for an older or manual entry.
    pub fn quic_candidates(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |a: &str| {
            if !a.is_empty() && !out.iter().any(|x| x == a) {
                out.push(a.to_string());
            }
        };
        // A host with no address has no endpoint to add: its display text is
        // its socket or its ssh target, which is not a QUIC address.
        if self.has_direct() {
            push(&self.endpoint());
        }
        for a in &self.quic_candidates {
            push(a);
        }
        out
    }

    /// Every TLS-over-TCP `host:port` to dial, the fallback address first.
    pub fn tcp_candidates(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |a: &str| {
            if !a.is_empty() && !out.iter().any(|x| x == a) {
                out.push(a.to_string());
            }
        };
        push(&self.tcp_address);
        for a in &self.tcp_candidates {
            push(a);
        }
        out
    }
}

/// Which wire a connection runs on (regina-core's QUIC, its pinned TLS-over-TCP
/// fallback, a socket on this machine, or `regina-core connect`'s stdio over ssh).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transport {
    Quic,
    Tcp,
    Local,
    Ssh,
}

impl Transport {
    pub fn label(self) -> &'static str {
        match self {
            Transport::Quic => "QUIC",
            Transport::Tcp => "TCP+TLS",
            Transport::Local => "Local socket",
            Transport::Ssh => "SSH",
        }
    }
}

/// A host's connection, as the backend reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected {
        transport: Transport,
    },
    /// Lost and being dialled again; `attempt` counts from 1, and `reason` is
    /// what the last attempt failed with (a bare attempt count says nothing).
    Reconnecting {
        attempt: u32,
        reason: String,
    },
    /// Gave up: the reason is shown as it is.
    Failed {
        reason: String,
    },
}

impl ConnectionState {
    pub fn is_connected(&self) -> bool {
        matches!(self, ConnectionState::Connected { .. })
    }

    /// A short word for the host's header and the banner.
    pub fn label(&self) -> String {
        match self {
            ConnectionState::Disconnected => "Offline".into(),
            ConnectionState::Connecting => "Connecting…".into(),
            ConnectionState::Connected { transport } => format!("Connected over {}", transport.label()),
            ConnectionState::Reconnecting { attempt, reason } if reason.is_empty() => {
                format!("Reconnecting (attempt {attempt})…")
            }
            // The reason, not only a count: "Reconnecting (attempt 6): QUIC
            // handshake with 100.64.0.7:4433 timed out" says what is wrong.
            ConnectionState::Reconnecting { attempt, reason } => {
                format!("Reconnecting (attempt {attempt}): {reason}")
            }
            ConnectionState::Failed { reason } => reason.clone(),
        }
    }

    /// `offline`, `connecting`, `online`, `reconnecting`, `failed`: what the view branches on.
    pub fn kind(&self) -> &'static str {
        match self {
            ConnectionState::Disconnected => "offline",
            ConnectionState::Connecting => "connecting",
            ConnectionState::Connected { .. } => "online",
            ConnectionState::Reconnecting { .. } => "reconnecting",
            ConnectionState::Failed { .. } => "failed",
        }
    }
}

/// What a terminal is doing, in the words the status chip uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Status {
    /// Waiting for the person (an agent asking for approval, a prompt).
    Blocked,
    /// The program finished, or an agent finished its turn.
    Done,
    /// Printing, working.
    Running,
    /// Nothing happening.
    Idle,
}

impl Status {
    pub const ALL: [Status; 4] = [Status::Blocked, Status::Done, Status::Running, Status::Idle];

    pub fn label(self) -> &'static str {
        match self {
            Status::Blocked => "Blocked",
            Status::Done => "Done",
            Status::Running => "Running",
            Status::Idle => "Idle",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Status::Blocked => "blocked",
            Status::Done => "done",
            Status::Running => "running",
            Status::Idle => "idle",
        }
    }

    pub fn from_id(id: &str) -> Option<Status> {
        Status::ALL.into_iter().find(|s| s.id() == id)
    }

    /// Whether the change into this status is worth a notification.
    pub fn notifies(self) -> bool {
        matches!(self, Status::Blocked | Status::Done)
    }
}

/// What runs in a terminal, for its icon tile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AppKind {
    ClaudeCode,
    Codex,
    Gemini,
    Git,
    Neovim,
    Shell,
    #[default]
    Generic,
}

impl AppKind {
    pub const ALL: [AppKind; 7] = [
        AppKind::ClaudeCode,
        AppKind::Codex,
        AppKind::Gemini,
        AppKind::Git,
        AppKind::Neovim,
        AppKind::Shell,
        AppKind::Generic,
    ];

    /// The icon's name in app.forma (`symbol:icon.app-<id>`) and the row's tile.
    pub fn id(self) -> &'static str {
        match self {
            AppKind::ClaudeCode => "claude",
            AppKind::Codex => "codex",
            AppKind::Gemini => "gemini",
            AppKind::Git => "git",
            AppKind::Neovim => "neovim",
            AppKind::Shell => "shell",
            AppKind::Generic => "generic",
        }
    }

    /// The program's name as a row's title shows it when the terminal has no title of its own.
    pub fn display(self) -> &'static str {
        match self {
            AppKind::ClaudeCode => "Claude Code",
            AppKind::Codex => "Codex",
            AppKind::Gemini => "Gemini",
            AppKind::Git => "Git",
            AppKind::Neovim => "Neovim",
            AppKind::Shell => "Shell",
            AppKind::Generic => "Terminal",
        }
    }

    /// What a session's icon draws (the phone's rows, the terminal header, a pane's title bar, the
    /// switcher): `symbol:icon.app-<id>`, a one-colour glyph from app.forma drawn white on
    /// [`AppKind::tile`]; Claude Code is the exception, its one logo everywhere is the program
    /// table's picture (`assets/icons/programs/claude.svg`, the orange creature the desktop sidebar
    /// draws), so Regina never shows two different Claude icons.
    pub fn icon(self) -> String {
        match self {
            AppKind::ClaudeCode => format!("assets/icons/programs/{}", crate::programs::of(None, &["claude".into()]).icon),
            _ => format!("symbol:icon.app-{}", self.id()),
        }
    }

    /// The tile's colour (a fixed brand-neutral hue per kind; the glyph is white). Claude Code's is
    /// the program table's dark tile, under its orange logo.
    pub fn tile(self) -> &'static str {
        match self {
            AppKind::ClaudeCode => "#1c1d21",
            AppKind::Codex => "#2b2b2f",
            AppKind::Gemini => "#5b6ee8",
            AppKind::Git => "#2f9e5b",
            AppKind::Neovim => "#3f7fbf",
            AppKind::Shell => "#4a4a50",
            AppKind::Generic => "#7a7a82",
        }
    }

    /// Which program a terminal runs, from its foreground process (argv0 or a
    /// path to it, a login shell's leading `-`) and, failing that, its title.
    pub fn detect(program: &str, title: &str) -> AppKind {
        let base = program.trim().rsplit('/').next().unwrap_or("").trim_start_matches('-').to_ascii_lowercase();
        let by_program = match base.as_str() {
            "claude" | "claude-code" => Some(AppKind::ClaudeCode),
            "codex" => Some(AppKind::Codex),
            "gemini" | "gemini-cli" => Some(AppKind::Gemini),
            "git" | "lazygit" | "tig" | "gitui" | "gh" => Some(AppKind::Git),
            "nvim" | "vim" | "vi" | "neovim" => Some(AppKind::Neovim),
            "bash" | "zsh" | "fish" | "sh" | "dash" | "ksh" | "tcsh" | "csh" | "nu" | "pwsh" | "elvish" | "xonsh"
            | "login" => Some(AppKind::Shell),
            _ => None,
        };
        if let Some(kind) = by_program {
            return kind;
        }
        // An agent run through node or python shows itself in its title.
        let t = title.to_ascii_lowercase();
        if t.contains("claude") {
            AppKind::ClaudeCode
        } else if t.contains("codex") {
            AppKind::Codex
        } else if t.contains("gemini") {
            AppKind::Gemini
        } else if base.is_empty() {
            AppKind::Shell
        } else {
            AppKind::Generic
        }
    }
}

/// One terminal, as a core reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Terminal {
    pub id: String,
    /// The title the program set (OSC 0/2), or empty.
    pub title: String,
    /// A title the person gave it, which wins over `title`.
    pub custom_title: String,
    pub cwd: String,
    /// The foreground process (argv0).
    pub program: String,
    /// What an agent in it reported itself as (OSC 7501 `app`, `claude-code`), or empty.
    #[serde(default)]
    pub agent: String,
    /// The foreground process's whole argv, when the core gave it.
    #[serde(default)]
    pub argv: Vec<String>,
    pub status: Status,
    /// OSC 7501 blocked kind (`permission`, `question`, `auth`), or empty.
    #[serde(default)]
    pub status_kind: String,
    /// OSC 7501 live status message (e.g. permission prompt or current tool action), or empty.
    #[serde(default)]
    pub status_message: String,
    /// What the program says it does, finished or waits for (the core's `activity`: structured
    /// signals only, already cleaned and capped).
    #[serde(default)]
    pub activity: Activity,
    /// The core's turn counter (+1 each time the program leaves `working`) and whether it ever
    /// reported a status: a finish is told once per turn.
    #[serde(default)]
    pub turn: u64,
    #[serde(default)]
    pub reported: bool,
    /// The OSC 7501 word as reported (`error` shows as Done but is told as a failure).
    #[serde(default)]
    pub state_word: String,
    /// Epoch milliseconds of the last output or input.
    pub last_activity_ms: f64,
    pub cols: u16,
    pub rows: u16,
    /// Whether this terminal is kept (`keep = true` on the core).
    #[serde(default)]
    pub keep: bool,
    /// Whether this kept terminal has a saved/resolvable resume command.
    #[serde(default)]
    pub has_resume: bool,
}

impl Terminal {
    /// True when this terminal is kept (`keep = true`) but has no saved resume.
    pub fn no_saved_resume(&self) -> bool {
        self.keep && !self.has_resume
    }
    pub fn app(&self) -> AppKind {
        AppKind::detect(&self.program, &self.title)
    }

    /// How 0.1.27 showed it ([`crate::programs::of`]): the agent's report, else its argv (else its
    /// program's name). An agent this app knows by its title alone (one run through node) keeps
    /// that agent's logo.
    pub fn shown(&self) -> crate::programs::Program {
        let argv: Vec<String> = if !self.argv.is_empty() {
            self.argv.clone()
        } else if !self.program.trim().is_empty() {
            vec![self.program.trim().to_string()]
        } else {
            Vec::new()
        };
        let p = crate::programs::of(Some(self.agent.trim()).filter(|a| !a.is_empty()), &argv);
        if p.agent || crate::programs::is_agent_key(&p.key) {
            return p;
        }
        match self.app() {
            AppKind::ClaudeCode => crate::programs::of(None, &["claude".into()]),
            AppKind::Codex => crate::programs::of(None, &["codex".into()]),
            AppKind::Gemini => crate::programs::of(None, &["gemini".into()]),
            _ => p,
        }
    }

    /// An agent, for the desktop's Agents panel: it reported itself, or it runs a program 0.1.27's table lists as one.
    pub fn is_agent(&self) -> bool {
        let p = self.shown();
        p.agent || crate::programs::is_agent_key(&p.key)
    }

    /// The row's bold title: the person's name for it, else the program's display name.
    pub fn display_title(&self) -> String {
        if !self.custom_title.trim().is_empty() {
            return self.custom_title.trim().to_string();
        }
        let app = self.app();
        match app {
            // An unknown program goes by the title it set, else by its name.
            AppKind::Generic if !self.title.trim().is_empty() => self.title.trim().to_string(),
            AppKind::Generic if !self.program.is_empty() => self.program.rsplit('/').next().unwrap_or("").to_string(),
            _ => app.display().to_string(),
        }
    }

    /// The second grey line: what the program says it is doing (its own title, without the
    /// spinner or dot agents draw in front of it), when that says more than the program's name.
    pub fn detail(&self) -> String {
        let t = title_task(&self.title);
        let name = self.display_title();
        if t.is_empty()
            || t.eq_ignore_ascii_case(&name)
            || t.eq_ignore_ascii_case(&self.program)
            || t.eq_ignore_ascii_case(self.app().display())
            || generic_title(t)
        {
            String::new()
        } else {
            t.to_string()
        }
    }

    /// What it works on: the core's `doing` (a hook, the status message, the tab line or the
    /// title), else the title as [`Terminal::detail`] reads it.
    pub fn task(&self) -> String {
        let d = self.activity.doing.trim();
        if d.is_empty() { self.detail() } else { d.to_string() }
    }

    /// The live line for the sidebar, by status: why it waits (blocked), what it does (running),
    /// what it finished with (done), else what it worked on. Empty when no signal said anything:
    /// the row then shows its place instead.
    pub fn status_detail(&self) -> String {
        let first = |v: &[&str]| v.iter().map(|s| s.trim()).find(|s| !s.is_empty()).unwrap_or("").to_string();
        let a = &self.activity;
        let notice = a.notice.as_ref().map(|n| n.body.as_str()).unwrap_or("");
        let task = self.task();
        match self.status {
            Status::Blocked => first(&[&a.waiting, &self.status_message, notice, &task]),
            Status::Running => first(&[&a.doing, &self.status_message, &task]),
            Status::Done => first(&[&a.summary, notice, &self.status_message, &task]),
            Status::Idle => first(&[&self.status_message, &task]),
        }
    }

    /// The human-readable blocked header shown in the desktop sidebar when `status == Status::Blocked`.
    pub fn blocked_reason(&self) -> &'static str {
        if self.status != Status::Blocked {
            return "";
        }
        match self.status_kind.trim().to_ascii_lowercase().as_str() {
            "permission" => "Waiting for permission",
            "question" => "Waiting for answer",
            "auth" => "Waiting for authentication",
            _ => {
                let d = self.status_detail().to_ascii_lowercase();
                if d.starts_with("allow ")
                    || d.starts_with("approve ")
                    || d.starts_with("confirm ")
                    || d.starts_with("permit ")
                    || d.contains("permission")
                {
                    "Waiting for permission"
                } else {
                    "Waiting for input"
                }
            }
        }
    }
}

/// The core's `activity` of a terminal (`Activity` in the API schema).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    #[serde(default)]
    pub doing: String,
    #[serde(default)]
    pub doing_from: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub waiting: String,
    #[serde(default)]
    pub notice: Option<Notice>,
    #[serde(default)]
    pub progress: Option<Progress>,
    /// The last turn its program started on its own (nobody typed since the finish before):
    /// that turn's finish is not told. 0: none, or a core from before this rule.
    #[serde(default)]
    pub unasked_turn: u64,
}

/// The newest notification a program (or its hook) asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub source: String,
    /// `done`, `waiting`, `error`, `command` or empty (a plain message).
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub ms: u64,
    #[serde(default)]
    pub urgency: Option<u8>,
    #[serde(default = "yes")]
    pub focus: bool,
    #[serde(default)]
    pub when: String,
    #[serde(default)]
    pub exit: Option<i64>,
    #[serde(default)]
    pub secs: Option<u64>,
    /// A hook's finish of a turn nobody started (nobody typed since the finish before): not told.
    #[serde(default)]
    pub unasked: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub percent: Option<u8>,
}

/// A project directory with its terminals.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub cwd: String,
    pub terminals: Vec<Terminal>,
}

impl Workspace {
    /// The most urgent status among its terminals, for the section header's glyph.
    pub fn status(&self) -> Status {
        for s in [Status::Blocked, Status::Running, Status::Done] {
            if self.terminals.iter().any(|t| t.status == s) {
                return s;
            }
        }
        Status::Idle
    }
}

/// A title without what agents draw in front of it (a spinner, a status dot): every leading
/// character that is not a letter, a digit or a quote. The core reads titles the same way.
pub fn title_task(title: &str) -> &str {
    title.trim_start_matches(|c: char| !(c.is_alphanumeric() || "\"'([{<#@/~.$`".contains(c))).trim()
}

/// A title that only names an agent or says it is busy.
fn generic_title(t: &str) -> bool {
    const WORDS: &[&str] = &["claude", "claude code", "codex", "openai codex", "gemini", "gemini cli", "working", "idle", "waiting", "ready"];
    WORDS.contains(&t.trim().trim_end_matches(['…', '.']).to_lowercase().as_str())
}

/// `~` for the home directory, so a cwd fits a phone's row.
pub fn short_cwd(cwd: &str, home: &str) -> String {
    if !home.is_empty() && home != "/" {
        if cwd == home {
            return "~".into();
        }
        if let Some(rest) = cwd.strip_prefix(home) {
            if rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    cwd.to_string()
}

/// A compact age: `now`, `45s` is still `now`, then `1m`, `12m`, `3h`, `2d`, `5w`.
pub fn relative_time(now_ms: f64, then_ms: f64) -> String {
    if !now_ms.is_finite() || !then_ms.is_finite() || then_ms <= 0.0 {
        return String::new();
    }
    let secs = ((now_ms - then_ms) / 1000.0).max(0.0) as u64;
    match secs {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        86_400..=604_799 => format!("{}d", secs / 86_400),
        _ => format!("{}w", secs / 604_800),
    }
}

/// What a host machine is, for the header's glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MachineKind {
    Desktop,
    Laptop,
    Server,
}

impl MachineKind {
    pub fn symbol(self) -> &'static str {
        match self {
            MachineKind::Desktop => "symbol:icon.host-desktop",
            MachineKind::Laptop => "symbol:icon.host-laptop",
            MachineKind::Server => "symbol:icon.host-server",
        }
    }

    /// A guess from the name the person or the core gave the machine.
    pub fn guess(name: &str) -> MachineKind {
        let n = name.to_ascii_lowercase();
        if n.contains("book") || n.contains("laptop") || n.contains("air") || n.contains("thinkpad") {
            MachineKind::Laptop
        } else if n.contains("server")
            || n.contains("staging")
            || n.contains("prod")
            || n.contains("vm")
            || n.contains("box")
            || n.contains("node")
        {
            MachineKind::Server
        } else {
            MachineKind::Desktop
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_and_refuse_halves() {
        let k = TerminalKey::new("h1", "7");
        assert_eq!(k.encode(), "h1~7");
        assert_eq!(TerminalKey::decode("h1~7"), Some(k));
        // A terminal id may itself hold the separator: only the first one splits.
        assert_eq!(TerminalKey::decode("h1~a~b"), Some(TerminalKey::new("h1", "a~b")));
        assert_eq!(TerminalKey::decode("h1"), None);
        assert_eq!(TerminalKey::decode("~7"), None);
        assert_eq!(TerminalKey::decode("h1~"), None);
    }

    #[test]
    fn app_detection_by_program_then_title() {
        assert_eq!(AppKind::detect("/usr/bin/zsh", ""), AppKind::Shell);
        assert_eq!(AppKind::detect("-bash", ""), AppKind::Shell);
        assert_eq!(AppKind::detect("nvim", "README.md"), AppKind::Neovim);
        assert_eq!(AppKind::detect("vim", ""), AppKind::Neovim);
        assert_eq!(AppKind::detect("lazygit", ""), AppKind::Git);
        assert_eq!(AppKind::detect("git", "git log"), AppKind::Git);
        assert_eq!(AppKind::detect("claude", ""), AppKind::ClaudeCode);
        assert_eq!(AppKind::detect("node", "✳ Claude Code"), AppKind::ClaudeCode);
        assert_eq!(AppKind::detect("codex", ""), AppKind::Codex);
        assert_eq!(AppKind::detect("node", "codex: fixing tests"), AppKind::Codex);
        assert_eq!(AppKind::detect("gemini", ""), AppKind::Gemini);
        assert_eq!(AppKind::detect("htop", ""), AppKind::Generic);
        assert_eq!(AppKind::detect("", ""), AppKind::Shell);
    }

    #[test]
    fn claude_has_one_icon_the_programs_creature_and_no_second_glyph() {
        // Every surface draws Claude Code with the program table's logo (the orange creature the
        // desktop sidebar draws), on its tile: never a second, app.forma glyph of its own.
        let claude = crate::programs::of(None, &["claude".into()]);
        assert_eq!(claude.icon, "claude.svg");
        assert_eq!(AppKind::ClaudeCode.icon(), format!("assets/icons/programs/{}", claude.icon));
        assert_eq!(AppKind::ClaudeCode.tile(), claude.tile);
        let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../regina");
        let logo = std::fs::read_to_string(app.join(AppKind::ClaudeCode.icon())).expect("the creature ships");
        assert!(logo.contains("#D97757"), "the creature is the orange one");
        let forma = std::fs::read_to_string(app.join("app.forma")).expect("app.forma");
        let make = std::fs::read_to_string(app.join("tools/make-icons.mjs")).expect("make-icons.mjs");
        assert!(!forma.contains("icon.app-claude"), "app.forma declares a second Claude icon");
        assert!(!make.contains("'app-claude'"), "make-icons.mjs draws a second Claude icon");
        assert!(!app.join("assets/icons/app-claude.svg").exists(), "a second Claude icon is shipped");
        // The other kinds keep their own app.forma glyph, declared and shipped.
        for k in AppKind::ALL.into_iter().filter(|k| *k != AppKind::ClaudeCode) {
            assert_eq!(k.icon(), format!("symbol:icon.app-{}", k.id()));
            let line = format!("icon.app-{0} = icon(svg \"icons/app-{0}.svg\")", k.id());
            assert!(forma.contains(&line), "{line}");
            assert!(app.join(format!("assets/icons/app-{}.svg", k.id())).exists(), "{}", k.id());
        }
    }

    #[test]
    fn titles_prefer_the_persons_name_then_the_program() {
        let mut t = Terminal {
            id: "1".into(),
            title: "Adding Apple Pay to checkout".into(),
            custom_title: String::new(),
            cwd: "/home/a/code".into(),
            program: "claude".into(),
            agent: String::new(),
            argv: Vec::new(),
            status: Status::Running,
            status_kind: String::new(),
            status_message: String::new(),
            activity: Activity::default(),
            turn: 0,
            reported: false,
            state_word: String::new(),
            last_activity_ms: 0.0,
            cols: 80,
            rows: 24,
            keep: false,
            has_resume: false,
        };
        assert_eq!(t.display_title(), "Claude Code");
        assert_eq!(t.detail(), "Adding Apple Pay to checkout");
        t.custom_title = "  checkout  ".into();
        assert_eq!(t.display_title(), "checkout");
        t.custom_title.clear();
        t.program = "htop".into();
        t.title = "htop".into();
        assert_eq!(t.display_title(), "htop");
        assert_eq!(t.detail(), "");
    }

    #[test]
    fn relative_times() {
        let now = 10_000_000_000.0;
        assert_eq!(relative_time(now, now), "now");
        assert_eq!(relative_time(now, now - 59_000.0), "now");
        assert_eq!(relative_time(now, now - 60_000.0), "1m");
        assert_eq!(relative_time(now, now - 12.0 * 60_000.0), "12m");
        assert_eq!(relative_time(now, now - 3.0 * 3_600_000.0), "3h");
        assert_eq!(relative_time(now, now - 2.0 * 86_400_000.0), "2d");
        assert_eq!(relative_time(now, now - 15.0 * 86_400_000.0), "2w");
        // A clock behind the core's: never a negative age.
        assert_eq!(relative_time(now, now + 5_000.0), "now");
        assert_eq!(relative_time(now, 0.0), "");
        assert_eq!(relative_time(f64::NAN, now), "");
    }

    #[test]
    fn short_cwds() {
        assert_eq!(short_cwd("/home/a/code/storefront", "/home/a"), "~/code/storefront");
        assert_eq!(short_cwd("/home/a", "/home/a"), "~");
        assert_eq!(short_cwd("/home/ab/x", "/home/a"), "/home/ab/x");
        assert_eq!(short_cwd("/etc", ""), "/etc");
    }

    #[test]
    fn workspace_status_is_the_most_urgent() {
        let term = |s| Terminal {
            id: "x".into(),
            title: String::new(),
            custom_title: String::new(),
            cwd: String::new(),
            program: "zsh".into(),
            agent: String::new(),
            argv: Vec::new(),
            status: s,
            status_kind: String::new(),
            status_message: String::new(),
            activity: Activity::default(),
            turn: 0,
            reported: false,
            state_word: String::new(),
            last_activity_ms: 0.0,
            cols: 80,
            rows: 24,
            keep: false,
            has_resume: false,
        };
        let mut w = Workspace { id: "w".into(), name: "w".into(), cwd: "/".into(), terminals: vec![] };
        assert_eq!(w.status(), Status::Idle);
        w.terminals = vec![term(Status::Done), term(Status::Running)];
        assert_eq!(w.status(), Status::Running);
        w.terminals.push(term(Status::Blocked));
        assert_eq!(w.status(), Status::Blocked);
    }

    #[test]
    fn endpoints_bracket_ipv6() {
        let mut c = HostConfig {
            id: "h".into(),
            name: "n".into(),
            address: "studio.local".into(),
            port: 4433,
            ..Default::default()
        };
        assert_eq!(c.endpoint(), "studio.local:4433");
        c.address = "fe80::1".into();
        assert_eq!(c.endpoint(), "[fe80::1]:4433");
        c.token = "a-secret-token-value".into();
        let shown = format!("{c:?}");
        assert!(!shown.contains("a-secret-token-value") && shown.contains("<20 bytes>"), "{shown}");
    }

    /// A host with no address is not a `host:port`: it shows the way in it
    /// actually has (a socket path, an ssh target), and no QUIC candidate is
    /// invented out of that text.
    #[test]
    fn a_host_without_an_address_shows_its_route() {
        let mut c = HostConfig {
            id: "h".into(),
            name: "This computer".into(),
            local_socket: "/run/user/1000/regina-core/default.sock".into(),
            ..Default::default()
        };
        assert_eq!(c.endpoint(), "/run/user/1000/regina-core/default.sock");
        assert_eq!(c.route_kind(), "local");
        assert!(!c.has_direct());
        assert!(c.quic_candidates().is_empty(), "{:?}", c.quic_candidates());
        // An ssh route, by target and by command line.
        c.local_socket.clear();
        c.ssh_target = "can@build-01.lan".into();
        assert_eq!(c.endpoint(), "ssh can@build-01.lan");
        assert_eq!(c.route_kind(), "ssh");
        c.ssh_target = "gh codespace ssh -c abc --".into();
        c.ssh_via = true;
        assert_eq!(c.endpoint(), "via gh codespace ssh -c abc --");
        // A paired host keeps its endpoint and its socket's text is not dialled
        // once it has an address: the address is the direct route.
        c.ssh_via = false;
        c.ssh_target = "can@build-01.lan".into();
        c.address = "192.0.2.10".into();
        c.port = 4433;
        assert_eq!(c.endpoint(), "192.0.2.10:4433");
        assert_eq!(c.route_kind(), "paired");
        assert_eq!(c.quic_candidates(), ["192.0.2.10:4433"]);
        // Nothing at all: nothing to show, and still no invented candidate.
        let empty = HostConfig::default();
        assert_eq!(empty.endpoint(), "");
        assert!(empty.quic_candidates().is_empty());
    }

    #[test]
    fn status_detail_and_blocked_reason_surface_permission_prompts() {
        let mut t = Terminal {
            id: "1".into(),
            title: "Allow pnpm db:migrate?".into(),
            custom_title: String::new(),
            cwd: "/home/a/code".into(),
            program: "codex".into(),
            agent: String::new(),
            argv: Vec::new(),
            status: Status::Blocked,
            status_kind: String::new(),
            status_message: String::new(),
            activity: Activity::default(),
            turn: 0,
            reported: false,
            state_word: String::new(),
            last_activity_ms: 0.0,
            cols: 80,
            rows: 24,
            keep: false,
            has_resume: false,
        };
        assert_eq!(t.status_detail(), "Allow pnpm db:migrate?");
        assert_eq!(t.blocked_reason(), "Waiting for permission");

        // Explicit OSC 7501 status_message and status_kind take precedence.
        t.status_kind = "permission".into();
        t.status_message = "Allow kubectl apply on eu-west-2?".into();
        assert_eq!(t.status_detail(), "Allow kubectl apply on eu-west-2?");
        assert_eq!(t.blocked_reason(), "Waiting for permission");

        t.status_kind = "question".into();
        assert_eq!(t.blocked_reason(), "Waiting for answer");

        t.status_kind = "auth".into();
        assert_eq!(t.blocked_reason(), "Waiting for authentication");

        t.status_kind.clear();
        t.status_message = "Choose target branch".into();
        assert_eq!(t.blocked_reason(), "Waiting for input");

        // Non-blocked terminals have no blocked reason, but still expose live status_message.
        t.status = Status::Running;
        t.status_message = "Editing Pricing.svelte".into();
        assert_eq!(t.blocked_reason(), "");
        assert_eq!(t.status_detail(), "Editing Pricing.svelte");
        assert!(!t.no_saved_resume());
        t.keep = true;
        assert!(t.no_saved_resume());
        t.has_resume = true;
        assert!(!t.no_saved_resume());
    }
}
