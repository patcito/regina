//! Programs on a pseudo console (Windows, COMPAT H4): ConPTY from
//! `conpty\conpty.dll` beside the executable when present, else the
//! system's, and one job object per terminal so its programs end with it.

use crate::pipe::wide;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{COORD, HPCON};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};

type CreateFn = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> i32;
type ResizeFn = unsafe extern "system" fn(HPCON, COORD) -> i32;
type CloseFn = unsafe extern "system" fn(HPCON);

struct Api {
    create: CreateFn,
    resize: ResizeFn,
    close: CloseFn,
}

fn api() -> io::Result<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let load = |dll: &Path, prefix: &str| -> Option<Api> {
            let m = unsafe { LoadLibraryW(wide(dll).as_ptr()) };
            if m.is_null() {
                return None;
            }
            let f = |name: &str| unsafe { GetProcAddress(m, format!("{prefix}{name}\0").as_ptr()) };
            let (c, r, x) = (f("CreatePseudoConsole")?, f("ResizePseudoConsole")?, f("ClosePseudoConsole")?);
            unsafe {
                Some(Api {
                    create: std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateFn>(c),
                    resize: std::mem::transmute::<unsafe extern "system" fn() -> isize, ResizeFn>(r),
                    close: std::mem::transmute::<unsafe extern "system" fn() -> isize, CloseFn>(x),
                })
            }
        };
        let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("conpty").join("conpty.dll")));
        beside.filter(|p| p.is_file()).and_then(|p| load(&p, "Conpty")).or_else(|| load(Path::new("kernel32.dll"), ""))
    })
    .as_ref()
    .ok_or_else(|| io::Error::other("this Windows has no pseudo console (ConPTY needs Windows 10 1809 or later)"))
}

fn coord(cols: u16, rows: u16) -> COORD {
    COORD { X: cols.clamp(1, i16::MAX as u16) as i16, Y: rows.clamp(1, i16::MAX as u16) as i16 }
}

fn owned(h: HANDLE) -> OwnedHandle {
    unsafe { OwnedHandle::from_raw_handle(h) }
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut r, mut w) = (std::ptr::null_mut(), std::ptr::null_mut());
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 64 * 1024) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((owned(r), owned(w)))
}

/// A running program on its pseudo console.
pub struct Pty {
    hpc: Mutex<Option<HPCON>>,
    process: OwnedHandle,
    job: OwnedHandle,
    pub pid: u32,
}

unsafe impl Send for Pty {}
unsafe impl Sync for Pty {}

/// The pipe ends the holder keeps: input to write, output to read.
pub struct Ends {
    pub input: OwnedHandle,
    pub output: OwnedHandle,
}

impl Pty {
    pub fn resize(&self, cols: u16, rows: u16) {
        if let (Ok(api), Some(hpc)) = (api(), *self.hpc.lock().unwrap()) {
            unsafe { (api.resize)(hpc, coord(cols, rows)) };
        }
    }

    /// Ends the pseudo console: its output pipe then reaches its end once
    /// drained (so call it while the output is being read).
    pub fn close_console(&self) {
        let hpc = self.hpc.lock().unwrap().take();
        if let (Ok(api), Some(hpc)) = (api(), hpc) {
            unsafe { (api.close)(hpc) };
        }
    }

    /// Ends every program of the terminal.
    pub fn terminate(&self, code: u32) {
        unsafe { TerminateJobObject(self.job.as_raw_handle(), code) };
    }

    /// Waits for the program to end; its exit code.
    pub fn wait(&self) -> u32 {
        unsafe { WaitForSingleObject(self.process.as_raw_handle(), INFINITE) };
        self.exit_code().unwrap_or(1)
    }

    pub fn exit_code(&self) -> Option<u32> {
        if unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        (unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) } != 0).then_some(code)
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.close_console();
    }
}

fn env_value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str())
}

/// Finds `prog` the way cmd.exe would, on the PATH and PATHEXT of the
/// program's own environment.
pub fn resolve(prog: &str, env: &[(String, String)], cwd: &str) -> Option<PathBuf> {
    let exts: Vec<String> = env_value(env, "PATHEXT").unwrap_or(".COM;.EXE;.BAT;.CMD").split(';').filter(|e| !e.is_empty()).map(str::to_lowercase).collect();
    let has_ext = Path::new(prog).extension().is_some_and(|e| exts.iter().any(|x| x.trim_start_matches('.') == e.to_string_lossy().to_lowercase()));
    let candidates = |base: PathBuf| -> Vec<PathBuf> {
        let mut v = Vec::new();
        if has_ext {
            v.push(base.clone());
        }
        for e in &exts {
            let mut s = base.clone().into_os_string();
            s.push(e);
            v.push(PathBuf::from(s));
        }
        v
    };
    let p = Path::new(prog);
    if p.is_absolute() || prog.contains(['/', '\\']) {
        let base = if p.is_absolute() { p.to_path_buf() } else { Path::new(cwd).join(p) };
        return candidates(base).into_iter().find(|c| c.is_file());
    }
    let path = env_value(env, "PATH").unwrap_or_default();
    std::iter::once(cwd.to_string())
        .chain(path.split(';').filter(|d| !d.is_empty()).map(String::from))
        .flat_map(|d| candidates(Path::new(&d).join(prog)))
        .find(|c| c.is_file())
}

/// One argument, quoted for CommandLineToArgvW and the C runtime.
pub fn quote(arg: &str, out: &mut String) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
}

/// The command line CreateProcessW gets, and the program it runs. Batch
/// files run through `%COMSPEC% /d /s /c`.
fn command_line(path: &Path, argv: &[String], env: &[(String, String)]) -> (PathBuf, String) {
    let mut line = String::new();
    let batch = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    quote(&path.to_string_lossy(), &mut line);
    // cmd.exe takes everything after /c (or /k) as one raw command line, and
    // with /s strips the quotes around it: no C runtime quoting there.
    let is_cmd = path.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("cmd"));
    let run_at = argv.iter().skip(1).position(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k")).map(|i| i + 1).filter(|_| is_cmd);
    for (i, a) in argv.iter().enumerate().skip(1) {
        line.push(' ');
        match run_at {
            Some(at) if i > at => {
                let strip = argv[1..=at].iter().any(|x| x.eq_ignore_ascii_case("/s"));
                let rest = argv[at + 1..].join(" ");
                if strip {
                    line.push('"');
                    line.push_str(&rest);
                    line.push('"');
                } else {
                    line.push_str(&rest);
                }
                break;
            }
            _ => quote(a, &mut line),
        }
    }
    if batch {
        let comspec = env_value(env, "COMSPEC").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));
        let mut wrapped = String::new();
        quote(&comspec.to_string_lossy(), &mut wrapped);
        wrapped.push_str(" /d /s /c \"");
        wrapped.push_str(&line);
        wrapped.push('"');
        return (comspec, wrapped);
    }
    (path.to_path_buf(), line)
}

/// A CREATE_UNICODE_ENVIRONMENT block, sorted the way Windows expects.
fn env_block(env: &[(String, String)]) -> io::Result<Vec<u16>> {
    let mut vars: Vec<&(String, String)> = env.iter().filter(|(k, _)| !k.is_empty()).collect();
    vars.sort_by_key(|(k, _)| k.to_uppercase());
    let mut block = Vec::new();
    for (k, v) in vars {
        if k.contains(['=', '\0']) || v.contains('\0') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("a bad environment variable: {k:?}")));
        }
        block.extend(format!("{k}={v}").encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

fn new_job() -> io::Result<OwnedHandle> {
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = owned(job);
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = unsafe {
        SetInformationJobObject(job.as_raw_handle(), JobObjectExtendedLimitInformation, (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), size_of_val(&info) as u32)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

/// Starts `argv` on a new pseudo console in its own job. Errors are worded
/// for `spawn_failed`.
pub fn spawn(argv: &[String], env: &[(String, String)], cwd: &str, cols: u16, rows: u16) -> io::Result<(Pty, Ends)> {
    let prog = argv.first().ok_or_else(|| io::Error::other("nothing to run"))?;
    if !Path::new(cwd).is_dir() {
        return Err(io::Error::other(format!("cannot start {prog:?} in {cwd}: no such folder")));
    }
    let path = resolve(prog, env, cwd).ok_or_else(|| io::Error::other(format!("cannot start {prog:?}: no such program on PATH")))?;
    let (app, line) = command_line(&path, argv, env);
    let api = api()?;
    let (in_read, in_write) = pipe()?;
    let (out_read, out_write) = pipe()?;
    let mut hpc: HPCON = 0;
    let hr = unsafe { (api.create)(coord(cols, rows), in_read.as_raw_handle(), out_write.as_raw_handle(), 0, &mut hpc) };
    if hr < 0 {
        return Err(io::Error::other(format!("cannot start {prog:?}: no pseudo console (HRESULT {hr:#x})")));
    }
    // The console holds its own copies now.
    drop(in_read);
    drop(out_write);
    let pty_close = |hpc: HPCON| unsafe { (api.close)(hpc) };
    let job = match new_job() {
        Ok(j) => j,
        Err(e) => {
            pty_close(hpc);
            return Err(e);
        }
    };

    let mut size = 0usize;
    unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size) };
    let mut attrs = vec![0u64; size.div_ceil(8)];
    let list: LPPROC_THREAD_ATTRIBUTE_LIST = attrs.as_mut_ptr().cast();
    let started = (|| -> io::Result<PROCESS_INFORMATION> {
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let ok = unsafe { UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize, hpc as *const _, size_of::<HPCON>(), std::ptr::null_mut(), std::ptr::null()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.lpAttributeList = list;
        // Not this holder's own (redirected) standard handles: the console's.
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
        let mut line = wide(&line);
        let block = env_block(env)?;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            CreateProcessW(
                wide(&app).as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
                block.as_ptr().cast(),
                wide(cwd).as_ptr(),
                &si.StartupInfo,
                &mut pi,
            )
        };
        unsafe { DeleteProcThreadAttributeList(list) };
        if ok == 0 {
            let e = io::Error::last_os_error();
            return Err(io::Error::other(format!("cannot start {prog:?}: {e}")));
        }
        Ok(pi)
    })();
    let pi = match started {
        Ok(pi) => pi,
        Err(e) => {
            pty_close(hpc);
            return Err(e);
        }
    };
    let process = owned(pi.hProcess);
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
        let e = io::Error::last_os_error();
        unsafe {
            windows_sys::Win32::System::Threading::TerminateProcess(process.as_raw_handle(), 1);
            CloseHandle(pi.hThread);
        }
        pty_close(hpc);
        return Err(io::Error::other(format!("cannot start {prog:?}: no job object for it: {e}")));
    }
    unsafe {
        ResumeThread(pi.hThread);
        CloseHandle(pi.hThread);
    }
    let pty = Pty { hpc: Mutex::new(Some(hpc)), process, job, pid: pi.dwProcessId };
    Ok((pty, Ends { input: in_write, output: out_read }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(a: &str) -> String {
        let mut s = String::new();
        quote(a, &mut s);
        s
    }

    #[test]
    fn quoting_round_trips_through_the_c_runtime_rules() {
        assert_eq!(q("plain"), "plain");
        assert_eq!(q(""), "\"\"");
        assert_eq!(q("a b"), "\"a b\"");
        assert_eq!(q(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(q(r"C:\dir with space\"), r#""C:\dir with space\\""#);
    }

    #[test]
    fn cmd_gets_its_line_raw() {
        let argv: Vec<String> = ["cmd.exe", "/d", "/s", "/c", r#"echo "a b" & exit 3"#].iter().map(|s| s.to_string()).collect();
        let (app, line) = command_line(Path::new(r"C:\Windows\System32\cmd.exe"), &argv, &[]);
        assert_eq!(app, Path::new(r"C:\Windows\System32\cmd.exe"));
        assert_eq!(line, r#"C:\Windows\System32\cmd.exe /d /s /c "echo "a b" & exit 3""#);
    }

    #[test]
    fn env_block_is_sorted_and_double_terminated() {
        let env = vec![("b".to_string(), "2".to_string()), ("A".to_string(), "1".to_string())];
        let block = env_block(&env).unwrap();
        assert_eq!(String::from_utf16_lossy(&block), "A=1\0b=2\0\0");
    }
}
