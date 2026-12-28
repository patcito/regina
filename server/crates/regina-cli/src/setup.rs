//! The per-user install on Windows (COMPAT H4, H7): `regina-core-setup.exe`
//! (this binary under that name, double-clicked) and `install.ps1` (which
//! runs `regina-core.exe __setup` from the release zip) both end here.
//!
//! Copies this binary to `%LOCALAPPDATA%\Programs\regina-core` as
//! `regina-core.exe` and `rgn.exe` (a running one is renamed aside, as
//! `rgn update` does), puts that folder on the user's PATH, and restarts a
//! running core so it takes the new binary. No service, task, Run key or
//! admin rights.

use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LPARAM};
use windows_sys::Win32::System::Console::GetConsoleProcessList;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ, REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// `%LOCALAPPDATA%\Programs\regina-core`.
pub fn default_dir() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| regina_core::paths::home().join("AppData").join("Local"));
    local.join("Programs").join("regina-core")
}

/// Whether this binary is the double-clicked setup (its name ends in `-setup`).
pub fn is_setup_exe() -> bool {
    std::env::current_exe().ok().and_then(|e| e.file_stem().map(|s| s.to_string_lossy().to_lowercase())).is_some_and(|s| s.ends_with("-setup"))
}

pub fn main(args: &[String]) -> i32 {
    let mut dir = None;
    let mut path = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dir" => dir = it.next().map(PathBuf::from),
            "--no-path" => path = false,
            other => {
                eprintln!("rgn: setup: unexpected argument {other:?} (takes --dir <folder> and --no-path)");
                return 2;
            }
        }
    }
    let dir = dir.unwrap_or_else(default_dir);
    let code = match install(&dir, path) {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("rgn: setup failed: {e}");
            1
        }
    };
    // The setup exe double-clicked: the console is this process's alone and
    // closes with it. `__setup` run by an installer (install.ps1, the desktop
    // app's setup, which runs it hidden) never waits for a key.
    let mut pids = [0u32; 2];
    if is_setup_exe() && unsafe { GetConsoleProcessList(pids.as_mut_ptr(), 2) } == 1 {
        println!("Press Enter to close this window.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    code
}

fn install(dir: &Path, add_path: bool) -> Result<Vec<String>, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let exe = dir.join("regina-core.exe");
    let rgn = dir.join("rgn.exe");
    let staged = dir.join(format!(".regina-core.new.{}{}", std::process::id(), std::env::consts::EXE_SUFFIX));
    std::fs::copy(&me, &staged).map_err(|e| format!("cannot copy to {}: {e}", dir.display()))?;
    match crate::update::version_of(&staged) {
        Ok(v) if v == regina_proto::VERSION => {}
        _ => {
            let _ = std::fs::remove_file(&staged);
            return Err(format!("the copy in {} does not run", dir.display()));
        }
    }
    if exe.exists() {
        crate::update::swap_in(&staged, &exe).map_err(|e| e.message)?;
    } else {
        std::fs::rename(&staged, &exe).map_err(|e| e.to_string())?;
    }
    if !rgn.exists() {
        std::fs::copy(&exe, &rgn).map_err(|e| format!("cannot write {}: {e}", rgn.display()))?;
    }
    let mut out = vec![format!("installed regina-core {} in {}", regina_proto::VERSION, dir.display())];
    if add_path {
        match add_to_user_path(dir) {
            Ok(true) => out.push(format!("added {} to your PATH (new terminals see it)", dir.display())),
            Ok(false) => {}
            Err(e) => out.push(format!("could not add {} to your PATH: {e}", dir.display())),
        }
    }
    // Install/update Claude Code and Codex resume hooks by default (explicit opt-out via REGINA_NO_AUTO_HOOKS=1).
    let cfg_path = regina_core::paths::config_home().join("regina-core").join("config.toml");
    let (cfg, _) = regina_core::config::load_lenient(&cfg_path);
    let state_dir = regina_core::paths::Paths::resolve(cfg.socket.as_deref()).ok().map(|p| p.state);
    let mut hook_env = regina_core::resume_hooks::Env::from_process();
    // Point hooks at the installed regina-core.exe (not the temporary setup exe).
    hook_env.core_exe = Some(exe.clone());
    let hook_status = regina_core::resume_hooks::ensure_installed(
        &hook_env,
        cfg.auto_resume_hooks,
        state_dir.as_deref(),
    );
    if hook_status.codex_trust_needed {
        out.push(hook_status.codex_trust_message);
    }
    // A running core takes the new binary with a planned restart (H5).
    if let Ok(paths) = regina_core::paths::Paths::resolve(None)
        && regina_core::local::answers(&paths.socket)
    {
        let ok = std::process::Command::new(&exe).args(["server", "restart", "--json"]).output().is_ok_and(|o| o.status.success());
        out.push(if ok { "restarted the running core".into() } else { "the running core did not restart: run `rgn server restart`".into() });
    }
    Ok(out)
}

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

/// Appends `dir` to `HKCU\Environment\Path` unless it is there. True when added.
fn add_to_user_path(dir: &Path) -> Result<bool, String> {
    let mut key: HKEY = std::ptr::null_mut();
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide("Environment").as_ptr(), 0, KEY_READ | KEY_WRITE, &mut key) };
    if r != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(r as i32).to_string());
    }
    let key = Key(key);
    let name = wide("Path");
    let mut len = 0u32;
    let mut ty: REG_VALUE_TYPE = 0;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let current = if unsafe { RegGetValueW(key.0, std::ptr::null(), name.as_ptr(), flags, &mut ty, std::ptr::null_mut(), &mut len) } == ERROR_SUCCESS {
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        if unsafe { RegGetValueW(key.0, std::ptr::null(), name.as_ptr(), flags, &mut ty, buf.as_mut_ptr().cast(), &mut len) } != ERROR_SUCCESS {
            return Err("cannot read the user PATH".into());
        }
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n])
    } else {
        String::new()
    };
    let d = dir.to_string_lossy();
    if current.split(';').any(|p| p.trim_end_matches('\\').eq_ignore_ascii_case(d.trim_end_matches('\\'))) {
        return Ok(false);
    }
    let new = if current.is_empty() { d.into_owned() } else { format!("{};{d}", current.trim_end_matches(';')) };
    let data = wide(&new);
    // Keep %VARIABLES% in it working: REG_EXPAND_SZ.
    let r = unsafe { RegSetValueExW(key.0, name.as_ptr(), 0, REG_EXPAND_SZ, data.as_ptr().cast(), (data.len() * 2) as u32) };
    if r != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(r as i32).to_string());
    }
    let env = wide("Environment");
    unsafe { SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, env.as_ptr() as LPARAM, SMTO_ABORTIFHUNG, 2000, std::ptr::null_mut()) };
    Ok(true)
}
