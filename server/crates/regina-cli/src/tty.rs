//! The terminal `rgn attach` runs in: its size, raw mode, waiting for
//! input, writing output. A tty with termios on Unix; the console on Windows
//! (VT input and output, UTF-8 code page, size polled since there is no
//! SIGWINCH).

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use win::*;

#[cfg(unix)]
mod unix {
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};

    static WINCH: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_winch(_: libc::c_int) {
        WINCH.store(true, Ordering::SeqCst);
    }

    pub fn size() -> (u16, u16) {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            (ws.ws_col, ws.ws_row)
        } else {
            (80, 24)
        }
    }

    /// Restores the tty's settings when dropped.
    pub struct Raw(Option<libc::termios>);

    impl Raw {
        pub fn on() -> Raw {
            let mut t: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(0, &mut t) } != 0 {
                return Raw(None);
            }
            let mut raw = t;
            unsafe {
                libc::cfmakeraw(&mut raw);
                libc::tcsetattr(0, libc::TCSANOW, &raw);
            }
            Raw(Some(t))
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            if let Some(t) = &self.0 {
                unsafe { libc::tcsetattr(0, libc::TCSANOW, t) };
            }
        }
    }

    /// Starts noticing size changes (`resized`).
    pub fn watch_size() {
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_winch as *const () as usize;
            libc::sigaction(libc::SIGWINCH, &sa, std::ptr::null_mut());
        }
    }

    /// The new size when it changed since the last call.
    pub fn resized() -> Option<(u16, u16)> {
        WINCH.swap(false, Ordering::SeqCst).then(size)
    }

    /// Waits up to `ms` for input on stdin.
    pub fn stdin_ready(ms: i32) -> bool {
        let mut pfd = libc::pollfd { fd: std::io::stdin().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut pfd, 1, ms) > 0 }
    }

    pub fn stdout() -> std::io::Stdout {
        std::io::stdout()
    }
}

#[cfg(windows)]
mod win {
    use std::fs::File;
    use std::io::Write;
    use std::mem::ManuallyDrop;
    use std::os::windows::io::FromRawHandle;
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO, DISABLE_NEWLINE_AUTO_RETURN, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
        ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleCP, GetConsoleMode, GetConsoleOutputCP,
        GetConsoleScreenBufferInfo, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCP, SetConsoleMode, SetConsoleOutputCP,
    };
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    const CP_UTF8: u32 = 65001;

    fn handle(which: u32) -> HANDLE {
        unsafe { GetStdHandle(which) }
    }

    pub fn size() -> (u16, u16) {
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        if unsafe { GetConsoleScreenBufferInfo(handle(STD_OUTPUT_HANDLE), &mut info) } != 0 {
            let cols = (info.srWindow.Right - info.srWindow.Left + 1).max(1) as u16;
            let rows = (info.srWindow.Bottom - info.srWindow.Top + 1).max(1) as u16;
            return (cols, rows);
        }
        (80, 24)
    }

    /// Restores the console's modes and code pages when dropped.
    pub struct Raw(Option<(CONSOLE_MODE, CONSOLE_MODE, u32, u32)>);

    impl Raw {
        pub fn on() -> Raw {
            let (i, o) = (handle(STD_INPUT_HANDLE), handle(STD_OUTPUT_HANDLE));
            let (mut im, mut om) = (0, 0);
            if unsafe { GetConsoleMode(i, &mut im) == 0 || GetConsoleMode(o, &mut om) == 0 } {
                return Raw(None);
            }
            let saved = (im, om, unsafe { GetConsoleCP() }, unsafe { GetConsoleOutputCP() });
            unsafe {
                SetConsoleMode(i, (im & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT)) | ENABLE_VIRTUAL_TERMINAL_INPUT);
                SetConsoleMode(o, om | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN);
                SetConsoleCP(CP_UTF8);
                SetConsoleOutputCP(CP_UTF8);
            }
            Raw(Some(saved))
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            if let Some((im, om, icp, ocp)) = self.0 {
                unsafe {
                    SetConsoleMode(handle(STD_INPUT_HANDLE), im);
                    SetConsoleMode(handle(STD_OUTPUT_HANDLE), om);
                    SetConsoleCP(icp);
                    SetConsoleOutputCP(ocp);
                }
            }
        }
    }

    static LAST: Mutex<Option<(u16, u16)>> = Mutex::new(None);

    /// Starts noticing size changes (`resized`): the console has no signal
    /// for it, so the size is compared on every check.
    pub fn watch_size() {
        *LAST.lock().unwrap() = Some(size());
    }

    pub fn resized() -> Option<(u16, u16)> {
        let now = size();
        let mut last = LAST.lock().unwrap();
        (last.replace(now) != Some(now)).then_some(now)
    }

    /// Waits up to `ms` for console input.
    pub fn stdin_ready(ms: i32) -> bool {
        unsafe { WaitForSingleObject(handle(STD_INPUT_HANDLE), ms.max(0) as u32) == WAIT_OBJECT_0 }
    }

    /// Standard output as raw bytes (the std console writer refuses bytes
    /// that are not UTF-8, and terminal output can split or carry them).
    pub struct Out(ManuallyDrop<File>);

    impl Write for Out {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    pub fn stdout() -> Out {
        let _ = std::io::stdout().flush();
        Out(ManuallyDrop::new(unsafe { File::from_raw_handle(handle(STD_OUTPUT_HANDLE)) }))
    }
}
