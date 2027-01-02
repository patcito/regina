//! Static C-ABI bindings to libregina_tsnet.a on Unix/mobile platforms.

use std::ffi::{CStr, CString, c_char, c_int};

unsafe extern "C" {
    fn regina_tsnet_start(config_json: *const c_char) -> *mut c_char;
    fn regina_tsnet_stop() -> *mut c_char;
    fn regina_tsnet_logout() -> *mut c_char;
    fn regina_tsnet_status() -> *mut c_char;
    fn regina_tsnet_open_udp_relay(remote_addr: *const c_char, timeout_ms: c_int) -> *mut c_char;
    fn regina_tsnet_open_tcp_relay(remote_addr: *const c_char, timeout_ms: c_int) -> *mut c_char;
    fn regina_tsnet_close_relay(relay_id: u64);
    fn regina_tsnet_drain_logs() -> *mut c_char;
    fn regina_tsnet_free_string(ptr: *mut c_char);
}

fn take_c_string(ptr: *mut c_char) -> Result<String, crate::TsnetError> {
    if ptr.is_null() {
        return Err(crate::TsnetError::Protocol(
            "regina_tsnet returned a null pointer".into(),
        ));
    }
    // SAFETY: ptr is a NUL-terminated UTF-8 string allocated by C.CString in Go
    // and freed via regina_tsnet_free_string immediately after copying.
    let result = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { regina_tsnet_free_string(ptr) };
    Ok(result)
}

pub(crate) fn is_available() -> bool {
    true
}

pub(crate) fn start(config_json: &str) -> Result<String, crate::TsnetError> {
    let c_cfg = CString::new(config_json)
        .map_err(|_| crate::TsnetError::InvalidArgument("config contains NUL byte".into()))?;
    // SAFETY: c_cfg is a valid NUL-terminated string for the duration of the call.
    let ptr = unsafe { regina_tsnet_start(c_cfg.as_ptr()) };
    take_c_string(ptr)
}

pub(crate) fn stop() -> Result<String, crate::TsnetError> {
    let ptr = unsafe { regina_tsnet_stop() };
    take_c_string(ptr)
}

pub(crate) fn logout() -> Result<String, crate::TsnetError> {
    let ptr = unsafe { regina_tsnet_logout() };
    take_c_string(ptr)
}

pub(crate) fn status() -> Result<String, crate::TsnetError> {
    let ptr = unsafe { regina_tsnet_status() };
    take_c_string(ptr)
}

pub(crate) fn open_udp_relay(remote_addr: &str, timeout_ms: i32) -> Result<String, crate::TsnetError> {
    let c_addr = CString::new(remote_addr)
        .map_err(|_| crate::TsnetError::InvalidArgument("remote_addr contains NUL byte".into()))?;
    let ptr = unsafe { regina_tsnet_open_udp_relay(c_addr.as_ptr(), timeout_ms as c_int) };
    take_c_string(ptr)
}

pub(crate) fn open_tcp_relay(remote_addr: &str, timeout_ms: i32) -> Result<String, crate::TsnetError> {
    let c_addr = CString::new(remote_addr)
        .map_err(|_| crate::TsnetError::InvalidArgument("remote_addr contains NUL byte".into()))?;
    let ptr = unsafe { regina_tsnet_open_tcp_relay(c_addr.as_ptr(), timeout_ms as c_int) };
    take_c_string(ptr)
}

pub(crate) fn close_relay(relay_id: u64) {
    unsafe { regina_tsnet_close_relay(relay_id) };
}

pub(crate) fn drain_logs() -> Result<String, crate::TsnetError> {
    let ptr = unsafe { regina_tsnet_drain_logs() };
    take_c_string(ptr)
}
