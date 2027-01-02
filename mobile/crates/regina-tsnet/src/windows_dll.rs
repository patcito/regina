//! Dynamic loader for regina_tsnet.dll on Windows.
//!
//! Loading the Go c-shared DLL dynamically avoids MSVC vs MinGW static CRT
//! mismatches while keeping the exact same C ABI as the Unix static archives.

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::PathBuf;
use std::sync::OnceLock;

use libloading::Library;

type FnStart = unsafe extern "C" fn(*const c_char) -> *mut c_char;
type FnNoArgStr = unsafe extern "C" fn() -> *mut c_char;
type FnOpenRelay = unsafe extern "C" fn(*const c_char, c_int) -> *mut c_char;
type FnCloseRelay = unsafe extern "C" fn(u64);
type FnFreeString = unsafe extern "C" fn(*mut c_char);

struct LoadedDll {
    _lib: Library,
    start: FnStart,
    stop: FnNoArgStr,
    logout: FnNoArgStr,
    status: FnNoArgStr,
    open_udp_relay: FnOpenRelay,
    open_tcp_relay: FnOpenRelay,
    close_relay: FnCloseRelay,
    drain_logs: FnNoArgStr,
    free_string: FnFreeString,
}

static DLL: OnceLock<Result<LoadedDll, String>> = OnceLock::new();

fn candidate_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            paths.push(dir.join("regina_tsnet.dll"));
        }
    }
    if let Ok(env_path) = std::env::var("REGINA_TSNET_DLL_PATH") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            paths.push(PathBuf::from(trimmed));
        }
    }
    paths
}

fn load_dll() -> Result<LoadedDll, String> {
    let mut errors = Vec::new();
    for path in candidate_paths() {
        if !path.is_file() {
            errors.push(format!("{} (not found)", path.display()));
            continue;
        }
        // SAFETY: loading regina_tsnet.dll built from shared/regina-tsnet with
        // matching C-ABI exports; the Library lives for the process lifetime.
        let lib = match unsafe { Library::new(&path) } {
            Ok(lib) => lib,
            Err(err) => {
                errors.push(format!("{} ({err})", path.display()));
                continue;
            }
        };
        unsafe {
            let start = *lib
                .get::<FnStart>(b"regina_tsnet_start\0")
                .map_err(|e| format!("missing symbol regina_tsnet_start: {e}"))?;
            let stop = *lib
                .get::<FnNoArgStr>(b"regina_tsnet_stop\0")
                .map_err(|e| format!("missing symbol regina_tsnet_stop: {e}"))?;
            let logout = *lib
                .get::<FnNoArgStr>(b"regina_tsnet_logout\0")
                .map_err(|e| format!("missing symbol regina_tsnet_logout: {e}"))?;
            let status = *lib
                .get::<FnNoArgStr>(b"regina_tsnet_status\0")
                .map_err(|e| format!("missing symbol regina_tsnet_status: {e}"))?;
            let open_udp_relay = *lib
                .get::<FnOpenRelay>(b"regina_tsnet_open_udp_relay\0")
                .map_err(|e| format!("missing symbol regina_tsnet_open_udp_relay: {e}"))?;
            let open_tcp_relay = *lib
                .get::<FnOpenRelay>(b"regina_tsnet_open_tcp_relay\0")
                .map_err(|e| format!("missing symbol regina_tsnet_open_tcp_relay: {e}"))?;
            let close_relay = *lib
                .get::<FnCloseRelay>(b"regina_tsnet_close_relay\0")
                .map_err(|e| format!("missing symbol regina_tsnet_close_relay: {e}"))?;
            let drain_logs = *lib
                .get::<FnNoArgStr>(b"regina_tsnet_drain_logs\0")
                .map_err(|e| format!("missing symbol regina_tsnet_drain_logs: {e}"))?;
            let free_string = *lib
                .get::<FnFreeString>(b"regina_tsnet_free_string\0")
                .map_err(|e| format!("missing symbol regina_tsnet_free_string: {e}"))?;
            return Ok(LoadedDll {
                _lib: lib,
                start,
                stop,
                logout,
                status,
                open_udp_relay,
                open_tcp_relay,
                close_relay,
                drain_logs,
                free_string,
            });
        }
    }
    Err(format!(
        "regina_tsnet.dll could not be loaded (checked: {})",
        errors.join(", ")
    ))
}

fn dll() -> Result<&'static LoadedDll, crate::TsnetError> {
    DLL.get_or_init(load_dll)
        .as_ref()
        .map_err(|msg| crate::TsnetError::Unavailable(msg.clone()))
}

fn take_c_string(d: &LoadedDll, ptr: *mut c_char) -> Result<String, crate::TsnetError> {
    if ptr.is_null() {
        return Err(crate::TsnetError::Protocol(
            "regina_tsnet returned a null pointer".into(),
        ));
    }
    let result = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { (d.free_string)(ptr) };
    Ok(result)
}

pub(crate) fn is_available() -> bool {
    dll().is_ok()
}

pub(crate) fn start(config_json: &str) -> Result<String, crate::TsnetError> {
    let d = dll()?;
    let c_cfg = CString::new(config_json)
        .map_err(|_| crate::TsnetError::InvalidArgument("config contains NUL byte".into()))?;
    let ptr = unsafe { (d.start)(c_cfg.as_ptr()) };
    take_c_string(d, ptr)
}

pub(crate) fn stop() -> Result<String, crate::TsnetError> {
    let d = dll()?;
    let ptr = unsafe { (d.stop)() };
    take_c_string(d, ptr)
}

pub(crate) fn logout() -> Result<String, crate::TsnetError> {
    let d = dll()?;
    let ptr = unsafe { (d.logout)() };
    take_c_string(d, ptr)
}

pub(crate) fn status() -> Result<String, crate::TsnetError> {
    let d = dll()?;
    let ptr = unsafe { (d.status)() };
    take_c_string(d, ptr)
}

pub(crate) fn open_udp_relay(remote_addr: &str, timeout_ms: i32) -> Result<String, crate::TsnetError> {
    let d = dll()?;
    let c_addr = CString::new(remote_addr)
        .map_err(|_| crate::TsnetError::InvalidArgument("remote_addr contains NUL byte".into()))?;
    let ptr = unsafe { (d.open_udp_relay)(c_addr.as_ptr(), timeout_ms as c_int) };
    take_c_string(d, ptr)
}

pub(crate) fn open_tcp_relay(remote_addr: &str, timeout_ms: i32) -> Result<String, crate::TsnetError> {
    let d = dll()?;
    let c_addr = CString::new(remote_addr)
        .map_err(|_| crate::TsnetError::InvalidArgument("remote_addr contains NUL byte".into()))?;
    let ptr = unsafe { (d.open_tcp_relay)(c_addr.as_ptr(), timeout_ms as c_int) };
    take_c_string(d, ptr)
}

pub(crate) fn close_relay(relay_id: u64) {
    if let Ok(d) = dll() {
        unsafe { (d.close_relay)(relay_id) };
    }
}

pub(crate) fn drain_logs() -> Result<String, crate::TsnetError> {
    let d = dll()?;
    let ptr = unsafe { (d.drain_logs)() };
    take_c_string(d, ptr)
}
