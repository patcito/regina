//! Login records (utmp/wtmp) for terminals the core asks to record (COMPAT
//! T4): written directly when this user may, else through the setgid
//! `utempter` helper. Best effort: the outcome is reported, never fatal.

use serde_json::{Value, json};
use std::os::fd::RawFd;

const HELPERS: &[&str] = &["/usr/lib/utempter/utempter", "/usr/libexec/utempter/utempter", "/usr/sbin/utempter"];

#[cfg(target_os = "linux")]
const UTMP: &str = "/var/run/utmp";
#[cfg(not(target_os = "linux"))]
const UTMP: &str = "/var/run/utmpx";

/// What the record says, as the core reports it in `login`, and (when written)
/// whether the helper wrote it.
pub fn record(master: RawFd, pid: i32, line: &str, host: &str) -> (Value, Option<bool>) {
    let mut out = json!({"host": host, "line": line, "written": false, "reason": ""});
    let mut how = None;
    match std::fs::OpenOptions::new().write(true).open(UTMP) {
        Ok(_) => match write_direct(pid, line, host, true) {
            Ok(()) => how = Some(false),
            Err(e) => out["reason"] = e.into(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => match helper(master, &["add", host]) {
            Ok(()) => how = Some(true),
            Err(why) => out["reason"] = format!("{UTMP}: {e}; utempter: {why}").into(),
        },
        Err(e) => out["reason"] = format!("{UTMP}: {e}").into(),
    }
    out["written"] = how.is_some().into();
    (out, how)
}

/// Removes a record written by `record`.
pub fn clear(master: RawFd, pid: i32, line: &str, via_helper: bool) {
    if via_helper {
        let _ = helper(master, &["del"]);
    } else {
        let _ = write_direct(pid, line, "", false);
    }
}

fn helper(master: RawFd, args: &[&str]) -> Result<(), String> {
    use std::os::fd::BorrowedFd;
    let path = HELPERS.iter().find(|p| std::path::Path::new(p).exists()).ok_or("no utempter helper here")?;
    let fd = unsafe { BorrowedFd::borrow_raw(master) }.try_clone_to_owned().map_err(|e| e.to_string())?;
    let status = std::process::Command::new(path)
        .args(args)
        .stdin(std::process::Stdio::from(fd))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() { Ok(()) } else { Err(format!("utempter exited {status}")) }
}

#[cfg(unix)]
fn write_direct(pid: i32, line: &str, host: &str, add: bool) -> Result<(), String> {
    fn fill(dst: &mut [libc::c_char], s: &str) {
        for (d, b) in dst.iter_mut().zip(s.bytes().chain(std::iter::repeat(0))) {
            *d = b as libc::c_char;
        }
    }
    let mut ut: libc::utmpx = unsafe { std::mem::zeroed() };
    ut.ut_type = if add { libc::USER_PROCESS } else { libc::DEAD_PROCESS };
    ut.ut_pid = pid;
    fill(&mut ut.ut_line, line);
    let id = line.strip_prefix("pts/").unwrap_or(line);
    fill(&mut ut.ut_id, id);
    if add {
        let user = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_default();
        fill(&mut ut.ut_user, &user);
        fill(&mut ut.ut_host, host);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    ut.ut_tv.tv_sec = now.as_secs() as _;
    ut.ut_tv.tv_usec = now.subsec_micros() as _;
    unsafe {
        libc::setutxent();
        let r = libc::pututxline(&ut);
        libc::endutxent();
        if r.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        #[cfg(target_os = "linux")]
        {
            let wtmp = c"/var/log/wtmp";
            unsafe extern "C" {
                fn updwtmpx(file: *const libc::c_char, ut: *const libc::utmpx);
            }
            updwtmpx(wtmp.as_ptr(), &ut);
        }
    }
    Ok(())
}
