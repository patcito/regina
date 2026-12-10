//! PTYs and the programs in them (Unix).

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

pub struct Spawned {
    pub master: OwnedFd,
    pub pid: libc::pid_t,
    /// The slave's name (`pts/3`), for login records.
    pub line: String,
}

fn cstr(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a NUL byte in an argument"))
}

fn winsize(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: 0, ws_ypixel: 0 }
}

/// Finds `prog` the way a shell would, on the PATH of the program's own environment.
fn resolve(prog: &str, env: &[(String, String)], cwd: &str) -> Option<String> {
    if prog.contains('/') {
        return Some(if prog.starts_with('/') { prog.to_string() } else { format!("{cwd}/{prog}") });
    }
    let path = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.as_str()).unwrap_or("/usr/local/bin:/usr/bin:/bin");
    for dir in path.split(':') {
        let dir = if dir.is_empty() { "." } else { dir };
        let p = format!("{dir}/{prog}");
        let c = CString::new(p.clone()).ok()?;
        if unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0 {
            let md = std::fs::metadata(&p).ok()?;
            if md.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Starts `argv` on a new PTY, as the leader of a new session with the PTY as
/// its controlling terminal. Errors are worded for `spawn_failed`.
pub fn spawn(argv: &[String], env: &[(String, String)], cwd: &str, cols: u16, rows: u16) -> io::Result<Spawned> {
    let prog = argv.first().ok_or_else(|| io::Error::other("nothing to run"))?;
    let path = resolve(prog, env, cwd).ok_or_else(|| io::Error::other(format!("cannot start {prog:?}: no such program on PATH")))?;
    let c_path = cstr(&path)?;
    let c_argv: Vec<CString> = argv.iter().map(|a| cstr(a)).collect::<io::Result<_>>()?;
    let c_env: Vec<CString> = env.iter().map(|(k, v)| cstr(&format!("{k}={v}"))).collect::<io::Result<_>>()?;
    let c_cwd = cstr(cwd)?;
    let mut argv_p: Vec<*const libc::c_char> = c_argv.iter().map(|c| c.as_ptr()).collect();
    argv_p.push(std::ptr::null());
    let mut env_p: Vec<*const libc::c_char> = c_env.iter().map(|c| c.as_ptr()).collect();
    env_p.push(std::ptr::null());

    let (mut master, mut slave) = (0, 0);
    let mut ws = winsize(cols, rows);
    // libc declares the termios and winsize pointers const on Linux and mutable
    // on the BSDs and macOS; openpty only reads them either way.
    if unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &raw mut ws) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    let line = tty_name(slave.as_raw_fd());
    // A pipe that closes on exec: the child writes errno to it when exec fails.
    let mut fds = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let (rd, wr) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    set_cloexec(rd.as_raw_fd());
    set_cloexec(wr.as_raw_fd());
    set_cloexec(master.as_raw_fd());

    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        // The child: only async-signal-safe calls from here.
        unsafe {
            let fail = |step: i32| -> ! {
                let e = io::Error::last_os_error().raw_os_error().unwrap_or(0);
                let msg = [step, e];
                libc::write(wr.as_raw_fd(), msg.as_ptr().cast(), 8);
                libc::_exit(127);
            };
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            for sig in [libc::SIGCHLD, libc::SIGPIPE, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU] {
                libc::signal(sig, libc::SIG_DFL);
            }
            if libc::setsid() < 0 {
                fail(1);
            }
            let s = slave.as_raw_fd();
            if libc::ioctl(s, libc::TIOCSCTTY as _, 0) < 0 {
                fail(2);
            }
            for fd in 0..3 {
                if libc::dup2(s, fd) < 0 {
                    fail(3);
                }
            }
            if s > 2 {
                libc::close(s);
            }
            libc::close(master.as_raw_fd());
            if libc::chdir(c_cwd.as_ptr()) != 0 {
                fail(4);
            }
            libc::execve(c_path.as_ptr(), argv_p.as_ptr(), env_p.as_ptr());
            fail(5);
        }
    }
    drop(wr);
    drop(slave);
    let mut msg = [0i32; 2];
    let n = loop {
        let n = unsafe { libc::read(rd.as_raw_fd(), msg.as_mut_ptr().cast(), 8) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        break n;
    };
    if n == 8 {
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        let err = io::Error::from_raw_os_error(msg[1]);
        let what = match msg[0] {
            4 => format!("cannot start {prog:?} in {cwd}: {err}"),
            5 => format!("cannot start {prog:?}: {err}"),
            _ => format!("cannot start {prog:?}: setting up its terminal failed: {err}"),
        };
        return Err(io::Error::other(what));
    }
    set_nonblocking(master.as_raw_fd());
    Ok(Spawned { master, pid, line })
}

pub fn set_cloexec(fd: RawFd) {
    unsafe {
        let f = libc::fcntl(fd, libc::F_GETFD);
        libc::fcntl(fd, libc::F_SETFD, f | libc::FD_CLOEXEC);
    }
}

pub fn set_nonblocking(fd: RawFd) {
    unsafe {
        let f = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, f | libc::O_NONBLOCK);
    }
}

fn tty_name(fd: RawFd) -> String {
    let mut buf = [0 as libc::c_char; 128];
    if unsafe { libc::ttyname_r(fd, buf.as_mut_ptr(), buf.len()) } != 0 {
        return String::new();
    }
    let name = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned();
    name.strip_prefix("/dev/").map(String::from).unwrap_or(name)
}

pub fn resize(master: RawFd, cols: u16, rows: u16) {
    let ws = winsize(cols, rows);
    unsafe { libc::ioctl(master, libc::TIOCSWINSZ, &ws) };
}

/// ECHO (bit 0) and ICANON (bit 1) of the PTY's line discipline.
pub fn termios_flags(master: RawFd) -> u8 {
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(master, &mut t) } != 0 {
        return 0;
    }
    u8::from(t.c_lflag & libc::ECHO != 0) | (u8::from(t.c_lflag & libc::ICANON != 0) << 1)
}

/// The foreground process group, -1 when none.
pub fn foreground(master: RawFd) -> i32 {
    let pg = unsafe { libc::tcgetpgrp(master) };
    if pg <= 0 { -1 } else { pg }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_reads_output_and_exit() {
        let env = vec![("PATH".to_string(), "/usr/bin:/bin".to_string())];
        let s = spawn(&["sh".into(), "-c".into(), "stty size; exit 3".into()], &env, "/", 77, 11).unwrap();
        assert_eq!(termios_flags(s.master.as_raw_fd()) & 3, 3, "a fresh PTY echoes and is canonical");
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let n = unsafe { libc::read(s.master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                out.extend_from_slice(&buf[..n as usize]);
            } else if n == 0 || io::Error::last_os_error().kind() != io::ErrorKind::WouldBlock {
                break;
            } else {
                std::thread::yield_now();
            }
        }
        assert!(String::from_utf8_lossy(&out).contains("11 77"), "{:?}", String::from_utf8_lossy(&out));
        let mut status = 0;
        unsafe { libc::waitpid(s.pid, &mut status, 0) };
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 3);
    }

    #[test]
    fn missing_program_is_an_error() {
        let env = vec![("PATH".to_string(), "/nonexistent".to_string())];
        let e = spawn(&["no-such-program-here".into()], &env, "/", 80, 24).err().unwrap();
        assert!(e.to_string().contains("cannot start"));
        let e = spawn(&["/bin/sh".into()], &env, "/no/such/dir", 80, 24).err().unwrap();
        assert!(e.to_string().contains("/no/such/dir"), "{e}");
    }
}
