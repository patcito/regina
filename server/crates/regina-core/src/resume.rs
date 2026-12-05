//! OSC 7577 resume records (COMPAT T8): a program in a kept terminal names
//! the command that resumes it. Authenticated with the per-terminal token.
//! Body: `pid=P:time=T:argv=B64,B64..[:cwd=B64]:mac=<sha256 hex>`.

use base64::Engine;
use sha2::Digest;

const MAX: usize = 8192;

/// The (argv, cwd) a valid record names.
pub fn verify(body: &[u8], token: Option<&str>, root: Option<i64>) -> Option<(Vec<String>, String)> {
    let token = token?;
    if body.len() > MAX {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    let (before, mac) = text.rsplit_once(":mac=")?;
    let want = regina_proto::direct::hex(&sha2::Sha256::digest(format!("{before}:{token}").as_bytes()));
    if !regina_proto::direct::ct_eq(want.as_bytes(), mac.trim().as_bytes()) {
        return None;
    }
    let b64 = base64::engine::general_purpose::STANDARD;
    let (mut pid, mut time, mut argv, mut cwd) = (None, None, None, String::new());
    for kv in before.split(':') {
        let (k, v) = kv.split_once('=')?;
        match k {
            "pid" => pid = v.parse::<i32>().ok(),
            "time" => time = v.parse::<i64>().ok(),
            "argv" => {
                let words: Option<Vec<String>> =
                    v.split(',').map(|w| b64.decode(w).ok().and_then(|b| String::from_utf8(b).ok())).collect();
                argv = words.filter(|w| !w.is_empty());
            }
            "cwd" => cwd = String::from_utf8(b64.decode(v).ok()?).ok()?,
            _ => {}
        }
    }
    let now = crate::store::now_ms() as i64 / 1000;
    if (now - time?).abs() > 60 {
        return None;
    }
    let pid = pid?;
    if !owned_descendant(pid, root?) {
        return None;
    }
    Some((argv?, cwd))
}

/// The process is alive, ours, and under the terminal's root process.
pub(crate) fn owned_descendant(pid: i32, root: i64) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(md) = std::fs::metadata(format!("/proc/{pid}")) else { return false };
        use std::os::unix::fs::MetadataExt;
        if md.uid() != unsafe { libc::getuid() } {
            return false;
        }
        let mut p = pid;
        for _ in 0..64 {
            if i64::from(p) == root {
                return true;
            }
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{p}/stat")) else { return false };
            let Some(after) = stat.rsplit_once(')').map(|x| x.1) else { return false };
            let Some(pp) = after.split_whitespace().nth(1).and_then(|x| x.parse::<i32>().ok()) else { return false };
            if pp <= 1 {
                return false;
            }
            p = pp;
        }
        false
    }
    #[cfg(windows)]
    {
        if pid <= 0 || !regina_holder::pipe::same_user(pid as u32) {
            return false;
        }
        let mut p = pid;
        for _ in 0..64 {
            if i64::from(p) == root {
                return true;
            }
            match crate::platform::parent_pid(p) {
                Some(pp) if pp > 0 && pp != p => p = pp,
                _ => return false,
            }
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        let me = unsafe { libc::getuid() };
        if !crate::platform::parent_and_uid(pid).is_some_and(|(_, uid)| uid == me) {
            return false;
        }
        let mut p = pid;
        for _ in 0..64 {
            if i64::from(p) == root {
                return true;
            }
            match crate::platform::parent_and_uid(p) {
                Some((pp, _)) if pp > 1 && pp != p => p = pp,
                _ => return false,
            }
        }
        false
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (pid, root);
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mac_is_checked() {
        let token = "0123456789abcdef0123456789abcdef";
        let me = std::process::id();
        let body = format!("pid={me}:time={}:argv=Y2xhdWRl,LS1yZXN1bWU=", crate::store::now_ms() / 1000);
        let mac = regina_proto::direct::hex(&<sha2::Sha256 as sha2::Digest>::digest(format!("{body}:{token}").as_bytes()));
        let ok = format!("{body}:mac={mac}");
        let r = super::verify(ok.as_bytes(), Some(token), Some(i64::from(me)));
        assert_eq!(r, Some((vec!["claude".into(), "--resume".into()], String::new())));
        assert!(super::verify(ok.as_bytes(), Some("wrong-token"), Some(i64::from(me))).is_none());
        assert!(super::verify(ok.as_bytes(), Some(token), Some(1)).is_none(), "not under the root");
    }
}
