//! System login records, so `who` and `last` show a terminal another machine
//! started like an SSH login. Best-effort: without permission nothing is
//! written and the terminal's `login.reason` says why.
//!
//! Linux writes the utmp file itself (glibc's format, so it also works in a
//! musl build) when it may, else asks the system's setgid `utempter` helper,
//! as xterm and tmux do. macOS uses `pututxline`, which only root may call.
//! `HC_LOGIN_FILES=<dir>` points both at `<dir>/utmp` and `<dir>/wtmp` and
//! never runs the helper: the tests' scratch files.

use super::Pty;
use crate::terminals::Login;

/// What `login_end` needs to close the record `login_start` opened.
pub struct LoginEntry {
    #[cfg(unix)]
    inner: imp::Entry,
}

/// Writes the login record for `pid` running on `pty`, from `host`.
pub fn login_start(pty: &Pty, pid: u32, host: &str) -> (Login, Option<LoginEntry>) {
    #[cfg(unix)]
    {
        let (login, inner) = imp::start(&imp::Files::current(), pty.master(), pty.line(), pid, host);
        (login, inner.map(|inner| LoginEntry { inner }))
    }
    #[cfg(not(unix))]
    {
        let _ = (pty, pid);
        let login = Login {
            host: host.into(),
            reason: Some("Windows keeps no utmp login records".into()),
            ..Default::default()
        };
        (login, None)
    }
}

/// Marks the record dead (logged out), as login(1) does when the shell exits.
pub fn login_end(entry: LoginEntry, pty: &Pty) {
    #[cfg(unix)]
    imp::end(&imp::Files::current(), entry.inner, pty.master());
    #[cfg(not(unix))]
    let _ = (entry, pty);
}

#[cfg(unix)]
mod imp {
    use crate::terminals::Login;
    use std::fs::File;
    use std::io;
    use std::path::PathBuf;

    pub struct Files {
        pub utmp: PathBuf,
        pub wtmp: PathBuf,
        pub helpers: Vec<PathBuf>,
    }

    impl Files {
        pub fn current() -> Files {
            if let Some(dir) = std::env::var_os("HC_LOGIN_FILES").filter(|d| !d.is_empty()) {
                let dir = PathBuf::from(dir);
                return Files { utmp: dir.join("utmp"), wtmp: dir.join("wtmp"), helpers: Vec::new() };
            }
            if cfg!(target_os = "macos") {
                return Files { utmp: "/var/run/utmpx".into(), wtmp: PathBuf::new(), helpers: Vec::new() };
            }
            let arch = std::env::consts::ARCH;
            Files {
                utmp: "/var/run/utmp".into(),
                wtmp: "/var/log/wtmp".into(),
                helpers: [
                    "/usr/lib/utempter/utempter".into(),
                    "/usr/libexec/utempter/utempter".into(),
                    format!("/usr/lib/{arch}-linux-gnu/utempter/utempter"),
                ]
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            }
        }
    }

    pub struct Entry {
        line: String,
        pid: u32,
        /// The helper that wrote it, which must also end it.
        helper: Option<PathBuf>,
    }

    pub fn start(files: &Files, master: &File, line: Option<&str>, pid: u32, host: &str) -> (Login, Option<Entry>) {
        let mut login = Login { host: host.into(), ..Default::default() };
        let Some(line) = line else {
            login.reason = Some("the terminal has no device name".into());
            return (login, None);
        };
        login.line = Some(line.into());
        let user = user_name().unwrap_or_default();
        let direct = match os::write(files, os::USER_PROCESS, line, pid, &user, host) {
            Ok(()) => {
                login.written = true;
                login.how = Some("utmp".into());
                return (login, Some(Entry { line: line.into(), pid, helper: None }));
            }
            Err(e) => e,
        };
        // The helper is the system's own libc: it may write what the core may not or cannot.
        let permission = matches!(direct.raw_os_error(), Some(libc::EACCES | libc::EPERM | libc::EROFS));
        let denied = permission || matches!(direct.kind(), io::ErrorKind::InvalidData | io::ErrorKind::Unsupported);
        let mut reason = format!("{}: {direct}", files.utmp.display());
        if permission {
            reason.push_str(" (needs root or the utmp group)");
        }
        let Some(helper) = files.helpers.iter().find(|h| h.is_file()).filter(|_| denied) else {
            login.reason = Some(if denied { format!("{reason}, and no utempter helper is installed") } else { reason });
            return (login, None);
        };
        match run_helper(helper, master, &["add", host]) {
            Ok(()) => {
                login.written = true;
                login.how = Some("utempter".into());
                (login, Some(Entry { line: line.into(), pid, helper: Some(helper.clone()) }))
            }
            Err(e) => {
                login.reason = Some(format!("{reason}; {}: {e}", helper.display()));
                (login, None)
            }
        }
    }

    pub fn end(files: &Files, entry: Entry, master: &File) {
        let ended = match &entry.helper {
            Some(helper) => run_helper(helper, master, &["del"]),
            None => os::write(files, os::DEAD_PROCESS, &entry.line, entry.pid, "", ""),
        };
        if let Err(e) = ended {
            let _ = std::io::Write::write_all(
                &mut io::stderr(),
                format!("holder: closing the login record for {}: {e}\n", entry.line).as_bytes(),
            );
        }
    }

    /// The helper finds the terminal from the PTY master on its stdin.
    fn run_helper(helper: &std::path::Path, master: &File, args: &[&str]) -> io::Result<()> {
        use std::process::{Command, Stdio};
        let mut child = Command::new(helper)
            .args(args)
            .env_clear()
            .stdin(master.try_clone()?)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Some(status) = child.try_wait()? {
                return match status.success() {
                    true => Ok(()),
                    false => Err(io::Error::other(format!("exited with {status}"))),
                };
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(io::ErrorKind::TimedOut, "did not finish in 2 s"));
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn user_name() -> Option<String> {
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut buffer = vec![0u8; 16384];
        let mut result = std::ptr::null_mut();
        let error = unsafe {
            libc::getpwuid_r(libc::geteuid(), entry.as_mut_ptr(), buffer.as_mut_ptr().cast(), buffer.len(), &mut result)
        };
        if error != 0 || result.is_null() {
            return None;
        }
        Some(unsafe { std::ffi::CStr::from_ptr((*result).pw_name) }.to_string_lossy().into_owned())
    }

    fn now() -> (i64, i32) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        (t.as_secs() as i64, t.subsec_micros() as i32)
    }

    /// The last four bytes of the line, as login(1), sshd and utempter pick it.
    fn line_id(line: &str) -> [u8; 4] {
        let bytes = line.as_bytes();
        let tail = &bytes[bytes.len().saturating_sub(4)..];
        let mut id = [0u8; 4];
        id[..tail.len()].copy_from_slice(tail);
        id
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) mod os {
        //! The utmp file format glibc reads (`struct utmp`), written with
        //! glibc's locking and slot rules. Its size depends on the ABI: 384
        //! bytes where 64-bit glibc keeps 32-bit times for compatibility
        //! (x86-64), 400 where it does not (aarch64, riscv64, loongarch64).
        //! Elsewhere the layout is not known here: only the helper writes.
        use super::Files;
        use std::fs::{File, OpenOptions};
        use std::io::{self, Read, Write};
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::FileExt;

        pub const USER_PROCESS: i16 = 7;
        pub const DEAD_PROCESS: i16 = 8;
        const LINE: std::ops::Range<usize> = 8..40;
        const ID: std::ops::Range<usize> = 40..44;
        const USER: std::ops::Range<usize> = 44..76;
        const HOST: std::ops::Range<usize> = 76..332;

        /// One ABI's `struct utmp`: its size, and whether `ut_session` and
        /// `ut_tv` are 64-bit (`long`, `struct timeval`) or 32-bit.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Layout {
            pub size: usize,
            pub wide: bool,
        }

        pub const COMPAT: Layout = Layout { size: 384, wide: false };
        pub const WIDE: Layout = Layout { size: 400, wide: true };

        /// This build's layout, if known.
        pub const NATIVE: Option<Layout> = if cfg!(target_arch = "x86_64") {
            Some(COMPAT)
        } else if cfg!(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "loongarch64")) {
            Some(WIDE)
        } else {
            None
        };

        pub fn write(files: &Files, kind: i16, line: &str, pid: u32, user: &str, host: &str) -> io::Result<()> {
            let Some(layout) = NATIVE else {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "the utmp layout of this architecture is not known here",
                ));
            };
            let session = unsafe { libc::getsid(pid as i32) };
            let record = encode(layout, kind, pid, line, user, host, session.max(0), super::now());
            if put(&files.utmp, layout, &record)? {
                // wtmp is the history (`last`); the live record above is what matters.
                let _ = append(&files.wtmp, layout, &record);
            }
            Ok(())
        }

        #[allow(clippy::too_many_arguments)]
        pub fn encode(
            layout: Layout,
            kind: i16,
            pid: u32,
            line: &str,
            user: &str,
            host: &str,
            session: i32,
            at: (i64, i32),
        ) -> Vec<u8> {
            let mut r = vec![0u8; layout.size];
            let text = |r: &mut [u8], at: std::ops::Range<usize>, s: &str| {
                let n = s.len().min(at.len());
                r[at.start..at.start + n].copy_from_slice(&s.as_bytes()[..n]);
            };
            r[0..2].copy_from_slice(&kind.to_ne_bytes());
            r[4..8].copy_from_slice(&(pid as i32).to_ne_bytes());
            text(&mut r, LINE, line);
            r[ID].copy_from_slice(&super::line_id(line));
            text(&mut r, USER, user);
            text(&mut r, HOST, host);
            let addr = if layout.wide {
                r[336..344].copy_from_slice(&i64::from(session).to_ne_bytes());
                r[344..352].copy_from_slice(&at.0.to_ne_bytes());
                r[352..360].copy_from_slice(&i64::from(at.1).to_ne_bytes());
                360
            } else {
                r[336..340].copy_from_slice(&session.to_ne_bytes());
                r[340..344].copy_from_slice(&(at.0 as i32).to_ne_bytes());
                r[344..348].copy_from_slice(&at.1.to_ne_bytes());
                348
            };
            match host.parse::<std::net::IpAddr>() {
                Ok(std::net::IpAddr::V4(ip)) => r[addr..addr + 4].copy_from_slice(&ip.octets()),
                Ok(std::net::IpAddr::V6(ip)) => r[addr..addr + 16].copy_from_slice(&ip.octets()),
                Err(_) => {}
            }
            r
        }

        /// Type, pid, line, user and host of one record.
        #[cfg(test)]
        pub fn decode(r: &[u8]) -> (i16, i32, String, String, String) {
            let text = |at: std::ops::Range<usize>| {
                let field = &r[at];
                let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
                String::from_utf8_lossy(&field[..end]).into_owned()
            };
            let kind = i16::from_ne_bytes([r[0], r[1]]);
            (kind, i32::from_ne_bytes(r[4..8].try_into().unwrap()), text(LINE), text(USER), text(HOST))
        }

        /// A file whose length is not whole records of this layout was written
        /// with another one: writing it would corrupt other logins.
        fn whole_records(path: &std::path::Path, len: usize, layout: Layout) -> io::Result<()> {
            match len % layout.size {
                0 => Ok(()),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {len} bytes is not whole {}-byte records", path.display(), layout.size),
                )),
            }
        }

        /// Reuse the slot for this PTY. A logout may only close the login
        /// belonging to the same child, since a PTY number can be reused.
        pub(super) fn put(path: &std::path::Path, layout: Layout, record: &[u8]) -> io::Result<bool> {
            let mut file = OpenOptions::new().read(true).write(true).open(path)?;
            lock(&file)?;
            let mut all = Vec::new();
            file.read_to_end(&mut all)?;
            whole_records(path, all.len(), layout)?;
            let ending = i16::from_ne_bytes([record[0], record[1]]) == DEAD_PROCESS;
            let slot = all.chunks_exact(layout.size).position(|r| {
                let kind = i16::from_ne_bytes([r[0], r[1]]);
                r[ID] == record[ID]
                    && r[LINE] == record[LINE]
                    && if ending { kind == USER_PROCESS && r[4..8] == record[4..8] } else { (5..=8).contains(&kind) }
            });
            if ending && slot.is_none() {
                return Ok(false);
            }
            let at = slot.map_or(all.len(), |i| i * layout.size);
            file.write_all_at(record, at as u64)?;
            Ok(true)
        }

        fn append(path: &std::path::Path, layout: Layout, record: &[u8]) -> io::Result<()> {
            let mut file = OpenOptions::new().append(true).open(path)?;
            lock(&file)?;
            whole_records(path, file.metadata()?.len() as usize, layout)?;
            file.write_all(record)
        }

        /// A write lock on the whole file, like glibc's; released when the file closes.
        fn lock(file: &File) -> io::Result<()> {
            let mut lock: libc::flock = unsafe { std::mem::zeroed() };
            lock.l_type = libc::F_WRLCK as _;
            lock.l_whence = libc::SEEK_SET as _;
            for _ in 0..100 {
                if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &lock) } == 0 {
                    return Ok(());
                }
                let e = io::Error::last_os_error();
                if !matches!(e.raw_os_error(), Some(libc::EACCES | libc::EAGAIN | libc::EINTR)) {
                    return Err(e);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(io::Error::new(io::ErrorKind::TimedOut, "the file stayed locked for 1 s"))
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) mod os {
        //! macOS keeps utmpx behind libc; `pututxline` also logs the history.
        use super::Files;
        use std::io;

        pub const USER_PROCESS: i16 = libc::USER_PROCESS;
        pub const DEAD_PROCESS: i16 = libc::DEAD_PROCESS;

        static FILE: std::sync::Mutex<()> = std::sync::Mutex::new(());

        pub fn write(files: &Files, kind: i16, line: &str, pid: u32, user: &str, host: &str) -> io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            let mut ut: libc::utmpx = unsafe { std::mem::zeroed() };
            let copy = |to: &mut [libc::c_char], s: &str| {
                for (to, b) in to.iter_mut().zip(s.as_bytes()) {
                    *to = *b as libc::c_char;
                }
            };
            ut.ut_type = kind;
            ut.ut_pid = pid as libc::pid_t;
            copy(&mut ut.ut_line, line);
            copy(&mut ut.ut_user, user);
            copy(&mut ut.ut_host, host);
            for (to, b) in ut.ut_id.iter_mut().zip(super::line_id(line)) {
                *to = b as libc::c_char;
            }
            let (secs, micros) = super::now();
            ut.ut_tv.tv_sec = secs as _;
            ut.ut_tv.tv_usec = micros as _;
            let path = std::ffi::CString::new(files.utmp.as_os_str().as_bytes()).map_err(io::Error::other)?;
            let _only = FILE.lock().unwrap_or_else(|p| p.into_inner());
            unsafe {
                libc::utmpxname(path.as_ptr());
                libc::setutxent();
                let written = libc::pututxline(&ut);
                let error = io::Error::last_os_error();
                libc::endutxent();
                match written.is_null() {
                    true if error.raw_os_error() == Some(0) => Err(io::Error::other("not written")),
                    true => Err(error),
                    false => Ok(()),
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn scratch(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("hc-login-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn files(dir: &std::path::Path) -> Files {
            Files { utmp: dir.join("utmp"), wtmp: dir.join("wtmp"), helpers: Vec::new() }
        }

        fn pty() -> (crate::platform::Pty, std::process::Child) {
            let env = [("PATH".to_string(), "/usr/bin:/bin".to_string())].into();
            crate::platform::spawn_pty(&["sleep".into(), "30".into()], &env, "/", 80, 24).unwrap()
        }

        #[cfg(not(target_os = "macos"))]
        fn records(path: &std::path::Path) -> Vec<(i16, i32, String, String, String)> {
            let size = os::NATIVE.expect("a known layout").size;
            std::fs::read(path).unwrap().chunks_exact(size).map(os::decode).collect()
        }

        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        #[test]
        fn the_record_layout_is_glibcs() {
            let Some(layout) = os::NATIVE else { return };
            let (session, tv, addr) = if layout.wide { (336, 344, 360) } else { (336, 340, 348) };
            assert_eq!(std::mem::size_of::<libc::utmpx>(), layout.size);
            assert_eq!(std::mem::offset_of!(libc::utmpx, ut_line), 8);
            assert_eq!(std::mem::offset_of!(libc::utmpx, ut_id), 40);
            assert_eq!(std::mem::offset_of!(libc::utmpx, ut_user), 44);
            assert_eq!(std::mem::offset_of!(libc::utmpx, ut_host), 76);
            assert_eq!(std::mem::offset_of!(libc::utmpx, ut_session), session);
            assert_eq!(std::mem::offset_of!(libc::utmpx, ut_tv), tv);
            assert_eq!(std::mem::offset_of!(libc::utmpx, ut_addr_v6), addr);
        }

        // aarch64 glibc (no 32-bit time compat): long ut_session, struct timeval ut_tv, 400 bytes.
        #[cfg(not(target_os = "macos"))]
        #[test]
        fn the_wide_layout_puts_session_time_and_address_where_aarch64_glibc_reads_them() {
            let r = os::encode(os::WIDE, os::USER_PROCESS, 42, "pts/3", "me", "100.64.0.7", 9, (1_800_000_000, 5));
            assert_eq!(r.len(), 400);
            assert_eq!(os::decode(&r), (os::USER_PROCESS, 42, "pts/3".into(), "me".into(), "100.64.0.7".into()));
            assert_eq!(i64::from_ne_bytes(r[336..344].try_into().unwrap()), 9);
            assert_eq!(i64::from_ne_bytes(r[344..352].try_into().unwrap()), 1_800_000_000);
            assert_eq!(i64::from_ne_bytes(r[352..360].try_into().unwrap()), 5);
            assert_eq!(&r[360..364], &[100, 64, 0, 7]);
            let r = os::encode(os::COMPAT, os::USER_PROCESS, 42, "pts/3", "me", "100.64.0.7", 9, (7, 5));
            assert_eq!((r.len(), &r[340..344], &r[348..352]), (384, &7i32.to_ne_bytes()[..], &[100, 64, 0, 7][..]));
        }

        #[cfg(not(target_os = "macos"))]
        #[test]
        fn a_utmp_of_another_record_size_is_never_written_directly() {
            let dir = scratch("layout");
            let files = files(&dir);
            // One record of the other layout: writing ours after it would split it.
            let foreign = if os::NATIVE == Some(os::WIDE) { os::COMPAT } else { os::WIDE };
            let other = os::encode(foreign, os::USER_PROCESS, 1, "pts/999", "root", "10.0.0.9", 1, (1, 0));
            std::fs::write(&files.utmp, &other).unwrap();
            std::fs::write(&files.wtmp, &other).unwrap();
            let (pty, mut child) = pty();
            let (login, entry) = start(&files, pty.master(), pty.line(), child.id(), "box");
            assert!(!login.written && entry.is_none(), "{login:?}");
            assert!(login.reason.unwrap().contains("not whole"));
            assert_eq!(std::fs::read(&files.utmp).unwrap(), other, "untouched");
            assert_eq!(std::fs::read(&files.wtmp).unwrap(), other, "untouched");
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(dir);
        }

        #[cfg(not(target_os = "macos"))]
        #[test]
        fn a_login_never_replaces_a_different_line_or_logs_out_a_reused_line() {
            let dir = scratch("slots");
            let files = files(&dir);
            for layout in [os::COMPAT, os::WIDE] {
                let login = |kind, pid, line| os::encode(layout, kind, pid, line, "me", "", 0, (0, 0));
                let old = login(os::USER_PROCESS, 10, "pts/11234");
                let ours = login(os::USER_PROCESS, 11, "pts/1234");
                std::fs::write(&files.utmp, &old).unwrap();
                assert!(os::put(&files.utmp, layout, &ours).unwrap());
                assert_eq!(std::fs::read(&files.utmp).unwrap(), [&old[..], &ours[..]].concat());

                let replaced = login(os::USER_PROCESS, 12, "pts/1234");
                assert!(os::put(&files.utmp, layout, &replaced).unwrap());
                let late = login(os::DEAD_PROCESS, 11, "pts/1234");
                assert!(!os::put(&files.utmp, layout, &late).unwrap());
                assert_eq!(std::fs::read(&files.utmp).unwrap(), [&old[..], &replaced[..]].concat());
            }
            std::fs::remove_dir_all(dir).unwrap();
        }

        #[cfg(not(target_os = "macos"))]
        #[test]
        fn a_login_is_recorded_like_ssh_and_marked_dead_at_logout() {
            let Some(layout) = os::NATIVE else { return };
            let dir = scratch("direct");
            let files = files(&dir);
            // Someone else's login keeps its slot.
            let other = os::encode(layout, os::USER_PROCESS, 1, "pts/999", "root", "10.0.0.9", 1, (1, 0));
            std::fs::write(&files.utmp, other).unwrap();
            std::fs::write(&files.wtmp, b"").unwrap();
            let (pty, mut child) = pty();
            let line = pty.line().expect("a pts name").to_string();
            assert!(line.starts_with("pts/") || line.starts_with("tty"), "{line}");

            let (login, entry) = start(&files, pty.master(), pty.line(), child.id(), "100.64.0.7");
            assert_eq!((login.written, login.how.as_deref(), login.reason), (true, Some("utmp"), None));
            assert_eq!(login.line.as_deref(), Some(line.as_str()));
            let user = user_name().unwrap();
            let live = records(&files.utmp);
            assert_eq!(live.len(), 2);
            assert_eq!(live[1], (os::USER_PROCESS, child.id() as i32, line.clone(), user.clone(), "100.64.0.7".into()));

            end(&files, entry.unwrap(), pty.master());
            let live = records(&files.utmp);
            assert_eq!(live.len(), 2, "the slot is reused, not appended");
            assert_eq!(live[0].4, "10.0.0.9");
            assert_eq!(live[1], (os::DEAD_PROCESS, child.id() as i32, line, String::new(), String::new()));
            let history = records(&files.wtmp);
            assert_eq!(history.iter().map(|r| r.0).collect::<Vec<_>>(), [os::USER_PROCESS, os::DEAD_PROCESS]);
            assert_eq!(history[0].3, user);
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(dir);
        }

        #[test]
        fn without_permission_nothing_is_written_and_the_reason_is_given() {
            if unsafe { libc::geteuid() } == 0 {
                return; // root may write anything
            }
            let dir = scratch("denied");
            let files = files(&dir);
            std::fs::write(&files.utmp, b"").unwrap();
            std::fs::set_permissions(&files.utmp, std::fs::Permissions::from_mode(0o444)).unwrap();
            let (pty, mut child) = pty();
            let (login, entry) = start(&files, pty.master(), pty.line(), child.id(), "box");
            assert!(!login.written && entry.is_none());
            let reason = login.reason.unwrap();
            assert!(reason.contains("utmp") && reason.contains("no utempter helper"), "{reason}");
            assert_eq!(std::fs::read(&files.utmp).unwrap(), b"");

            std::fs::remove_file(&files.utmp).unwrap();
            let (login, _) = start(&files, pty.master(), pty.line(), child.id(), "box");
            assert!(!login.written && !login.reason.unwrap().contains("helper"), "missing is not denied");
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(dir);
        }

        #[cfg(not(target_os = "macos"))]
        #[test]
        fn denied_falls_back_to_the_utempter_helper_with_the_pty_on_its_stdin() {
            if unsafe { libc::geteuid() } == 0 {
                return;
            }
            let dir = scratch("helper");
            let mut files = files(&dir);
            std::fs::write(&files.utmp, b"").unwrap();
            std::fs::set_permissions(&files.utmp, std::fs::Permissions::from_mode(0o444)).unwrap();
            let calls = dir.join("calls");
            let helper = dir.join("utempter");
            // A real helper checks stdin is the PTY master; this one records that it is a tty master.
            std::fs::write(
                &helper,
                format!("#!/bin/sh\nreadlink /proc/self/fd/0 >> {0}\necho \"$*\" >> {0}\n", calls.display()),
            )
            .unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
            files.helpers = vec![dir.join("missing"), helper];
            let (pty, mut child) = pty();
            let (login, entry) = start(&files, pty.master(), pty.line(), child.id(), "100.64.0.7");
            assert_eq!((login.written, login.how.as_deref()), (true, Some("utempter")), "{:?}", login.reason);
            end(&files, entry.unwrap(), pty.master());
            let calls = std::fs::read_to_string(calls).unwrap();
            let lines: Vec<&str> = calls.lines().collect();
            assert_eq!(lines.len(), 4, "{calls}");
            assert!(lines[0].contains("ptmx") || lines[0].contains("pts/ptmx"), "{calls}");
            assert_eq!((lines[1], lines[3]), ("add 100.64.0.7", "del"));
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
