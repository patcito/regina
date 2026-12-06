//! Named pipes on Windows (COMPAT P4, P5, P9): the core's socket and every
//! holder's are pipes only this user and SYSTEM may open, never from another
//! machine, and a client only talks to a pipe this user's process serves.
//! Shared by the holder, the core and the command line.
//!
//! Handles are opened overlapped so one thread can read while another
//! writes (a synchronous pipe handle serializes the two).

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_BAD_PATHNAME, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, WAIT_OBJECT_0, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE,
    GetLastError, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, PeekNamedPipe, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject};

/// A NUL-terminated UTF-16 copy of `s`.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

fn owned(h: HANDLE) -> io::Result<OwnedHandle> {
    if h.is_null() || h == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(unsafe { OwnedHandle::from_raw_handle(h) }) }
}

// ------------------------------------------------------------------ tokens

/// The TOKEN_USER of a process's token, as the raw buffer it lives in.
fn token_user(process: HANDLE) -> io::Result<Vec<u64>> {
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = owned(token)?;
    let mut len = 0u32;
    unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, std::ptr::null_mut(), 0, &mut len) };
    // u64 words keep the SID pointer inside aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
    if unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(buf)
}

fn sid_of(buf: &[u64]) -> *mut core::ffi::c_void {
    unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid }
}

/// This user's SID as a string (`S-1-5-21-...`).
pub fn user_sid() -> io::Result<String> {
    let user = token_user(unsafe { GetCurrentProcess() })?;
    let mut s = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(sid_of(&user), &mut s) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let len = (0..).take_while(|i| unsafe { *s.add(*i) } != 0).count();
    let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, len) });
    unsafe { LocalFree(s as HLOCAL) };
    Ok(out)
}

fn elevated() -> bool {
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let Ok(token) = owned(token) else { return false };
    let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut len = 0;
    let ok = unsafe { GetTokenInformation(token.as_raw_handle(), TokenElevation, (&mut e as *mut TOKEN_ELEVATION).cast(), size_of::<TOKEN_ELEVATION>() as u32, &mut len) };
    ok != 0 && e.TokenIsElevated != 0
}

/// Whether process `pid` runs as this user.
pub fn same_user(pid: u32) -> bool {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    let Ok(h) = owned(h) else { return false };
    match (token_user(h.as_raw_handle()), token_user(unsafe { GetCurrentProcess() })) {
        (Ok(theirs), Ok(mine)) => unsafe { EqualSid(sid_of(&theirs), sid_of(&mine)) != 0 },
        _ => false,
    }
}

// ---------------------------------------------------------------- security

/// The pipe security of P9: `D:P(A;;GA;;;SY)(A;;GA;;;<user>)` with the
/// mandatory label ME (HI when elevated).
pub struct Security {
    sd: PSECURITY_DESCRIPTOR,
    attrs: SECURITY_ATTRIBUTES,
}

unsafe impl Send for Security {}
unsafe impl Sync for Security {}

impl Security {
    pub fn new() -> io::Result<Security> {
        let sid = user_sid()?;
        let dacl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})");
        let label = format!("{dacl}S:(ML;;NW;;;{})", if elevated() { "HI" } else { "ME" });
        let mut sd = std::ptr::null_mut();
        // Without the label when this Windows cannot express it.
        let ok = [label, dacl]
            .iter()
            .any(|sddl| unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(sddl).as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) } != 0);
        if !ok {
            return Err(io::Error::last_os_error());
        }
        let attrs = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        Ok(Security { sd, attrs })
    }

    /// For CreateNamedPipeW and tokio's `create_with_security_attributes_raw`.
    pub fn attributes(&self) -> *const SECURITY_ATTRIBUTES {
        &self.attrs
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        unsafe { LocalFree(self.sd as HLOCAL) };
    }
}

/// Creates one instance of a server pipe (first: fails if the name is taken).
pub fn create_instance(name: &[u16], sec: &Security, first: bool) -> io::Result<OwnedHandle> {
    let flags = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    let h = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            flags,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            sec.attributes(),
        )
    };
    owned(h)
}

/// Fails unless the server end of a connected pipe runs as this user (a
/// pipe name is machine-wide: another user could have taken it first).
pub fn check_server(pipe: &impl AsRawHandle, name: &Path) -> io::Result<()> {
    let mut pid = 0u32;
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if same_user(pid) {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} is served by another user's process ({pid})", name.display())))
    }
}

// ------------------------------------------------------------------ stream

/// One end of a connected pipe; clones share it (each keeps its own read timeout).
#[derive(Clone)]
pub struct PipeStream {
    h: Arc<OwnedHandle>,
    /// Read timeout in ms, 0 for none.
    timeout_ms: Arc<AtomicU64>,
    /// Write timeout in ms, 0 for none.
    write_timeout_ms: Arc<AtomicU64>,
}

struct Event(HANDLE);
impl Event {
    fn new() -> io::Result<Event> {
        let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if h.is_null() { Err(io::Error::last_os_error()) } else { Ok(Event(h)) }
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

fn eof(code: u32) -> bool {
    code == ERROR_BROKEN_PIPE || code == ERROR_PIPE_NOT_CONNECTED || code == ERROR_NO_DATA
}

impl PipeStream {
    pub fn from_handle(h: OwnedHandle) -> PipeStream {
        PipeStream { h: Arc::new(h), timeout_ms: Arc::new(AtomicU64::new(0)), write_timeout_ms: Arc::new(AtomicU64::new(0)) }
    }

    pub fn handle(&self) -> RawHandle {
        self.h.as_raw_handle()
    }

    /// Another handle on the same connection, with its own read timeout.
    pub fn try_clone(&self) -> io::Result<PipeStream> {
        Ok(PipeStream {
            h: self.h.clone(),
            timeout_ms: Arc::new(AtomicU64::new(self.timeout_ms.load(Ordering::Relaxed))),
            write_timeout_ms: Arc::new(AtomicU64::new(self.write_timeout_ms.load(Ordering::Relaxed))),
        })
    }

    /// Reads give up with `TimedOut` after this long (None: wait for ever).
    pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.timeout_ms.store(t.map(|t| (t.as_millis() as u64).max(1)).unwrap_or(0), Ordering::Relaxed);
        Ok(())
    }

    /// Writes give up with `TimedOut` after this long (None: wait for ever),
    /// as a Unix socket's SO_SNDTIMEO does when the reader stops reading.
    pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.write_timeout_ms.store(t.map(|t| (t.as_millis() as u64).max(1)).unwrap_or(0), Ordering::Relaxed);
        Ok(())
    }

    /// A pipe cannot be half-closed: the other end sees the end only when
    /// every handle on this one is gone.
    pub fn shutdown(&self, _: std::net::Shutdown) -> io::Result<()> {
        Ok(())
    }

    fn io(&self, write: bool, ptr: *mut u8, len: usize) -> io::Result<usize> {
        let event = Event::new()?;
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = event.0;
        let len = len.min(u32::MAX as usize) as u32;
        let h = self.handle();
        let ok = unsafe { if write { WriteFile(h, ptr, len, std::ptr::null_mut(), &mut ov) } else { ReadFile(h, ptr, len, std::ptr::null_mut(), &mut ov) } };
        if ok == 0 {
            let e = unsafe { GetLastError() };
            if e != ERROR_IO_PENDING {
                return if !write && eof(e) { Ok(0) } else { Err(io::Error::from_raw_os_error(e as i32)) };
            }
        }
        let timeout = if write { &self.write_timeout_ms } else { &self.timeout_ms }.load(Ordering::Relaxed);
        if timeout > 0 && unsafe { WaitForSingleObject(event.0, timeout.min(u32::MAX as u64 - 1) as u32) } != WAIT_OBJECT_0 {
            // Cancelled before anything moved consumes nothing; a partial
            // transfer reports what moved.
            unsafe { CancelIoEx(h, &ov) };
            let mut n = 0u32;
            if unsafe { GetOverlappedResult(h, &ov, &mut n, 1) } != 0 {
                return Ok(n as usize);
            }
            let e = unsafe { GetLastError() };
            return if e == ERROR_OPERATION_ABORTED {
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else if !write && eof(e) {
                Ok(0)
            } else {
                Err(io::Error::from_raw_os_error(e as i32))
            };
        }
        let mut n = 0u32;
        if unsafe { GetOverlappedResult(h, &ov, &mut n, 1) } == 0 {
            let e = unsafe { GetLastError() };
            return if !write && eof(e) { Ok(0) } else { Err(io::Error::from_raw_os_error(e as i32)) };
        }
        Ok(n as usize)
    }

    /// Bytes ready to read without blocking (an error once the pipe is gone).
    pub fn available(&self) -> io::Result<usize> {
        let mut n = 0u32;
        if unsafe { PeekNamedPipe(self.handle(), std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut n, std::ptr::null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }

    /// Waits up to `ms` for something to read (data or the end): true when a read will not block.
    pub fn wait_readable(&self, ms: u64) -> bool {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            match self.available() {
                Ok(0) => {}
                Ok(_) | Err(_) => return true,
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Server side: drops the client; reads blocked on this pipe end.
    pub fn disconnect(&self) {
        unsafe { DisconnectNamedPipe(self.handle()) };
    }
}

impl AsRawHandle for PipeStream {
    fn as_raw_handle(&self) -> RawHandle {
        self.handle()
    }
}

impl Read for &PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.io(false, buf.as_mut_ptr(), buf.len())
    }
}

impl Write for &PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.io(true, buf.as_ptr().cast_mut(), buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buf)
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self).write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Opens a client end, waiting while every instance is busy, and checks
/// the server runs as this user.
pub fn connect(name: &Path) -> io::Result<PipeStream> {
    let w = wide(name);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let h = unsafe {
            CreateFileW(
                w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE {
            let s = PipeStream::from_handle(owned(h)?);
            check_server(&s, name)?;
            return Ok(s);
        }
        let e = unsafe { GetLastError() };
        if e != ERROR_PIPE_BUSY || Instant::now() >= deadline {
            return Err(io::Error::from_raw_os_error(e as i32));
        }
        unsafe { WaitNamedPipeW(w.as_ptr(), 250) };
    }
}

/// A listening pipe name: one instance always waits for the next client.
pub struct Listener {
    name: Vec<u16>,
    sec: Security,
    next: Option<OwnedHandle>,
}

impl Listener {
    /// Fails when another process already serves `name`.
    pub fn bind(name: &Path) -> io::Result<Listener> {
        let sec = Security::new()?;
        let name = wide(name);
        let first = create_instance(&name, &sec, true)?;
        Ok(Listener { name, sec, next: Some(first) })
    }

    /// The next client (blocking).
    pub fn accept(&mut self) -> io::Result<PipeStream> {
        let h = match self.next.take() {
            Some(h) => h,
            None => create_instance(&self.name, &self.sec, false)?,
        };
        let event = Event::new()?;
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = event.0;
        if unsafe { ConnectNamedPipe(h.as_raw_handle(), &mut ov) } == 0 {
            match unsafe { GetLastError() } {
                ERROR_PIPE_CONNECTED => {}
                ERROR_IO_PENDING => {
                    let mut n = 0;
                    if unsafe { GetOverlappedResult(h.as_raw_handle(), &ov, &mut n, 1) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                e => return Err(io::Error::from_raw_os_error(e as i32)),
            }
        }
        // The next instance before handing this one out: the name never lapses.
        self.next = Some(create_instance(&self.name, &self.sec, false)?);
        Ok(PipeStream::from_handle(h))
    }
}

/// The pipes whose names start with `prefix` (`\\.\pipe\` listing).
pub fn list(prefix: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(r"\\.\pipe\")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(prefix).then(|| PathBuf::from(format!(r"\\.\pipe\{n}")))
        })
        .collect();
    v.sort();
    v
}

/// Whether some process serves `name`, without connecting to it (a busy
/// pipe exists too).
pub fn exists(name: &Path) -> bool {
    if unsafe { WaitNamedPipeW(wide(name).as_ptr(), 1) } != 0 {
        return true;
    }
    let e = unsafe { GetLastError() };
    e != ERROR_FILE_NOT_FOUND && e != ERROR_BAD_PATHNAME
}
