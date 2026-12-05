//! Readiness for the holder loop: level-triggered epoll on Linux (cost does
//! not grow with the number of PTYs), select(2) on macOS (whose poll(2) and
//! kqueue do not report terminal devices reliably; tmux avoids both there
//! too), plain poll(2) elsewhere.

use std::collections::HashMap;
use std::os::fd::RawFd;

pub struct Poller {
    #[cfg(target_os = "linux")]
    ep: RawFd,
    /// What the kernel has now.
    #[cfg(target_os = "linux")]
    regs: HashMap<RawFd, i16>,
    /// What this round wants.
    want: HashMap<RawFd, i16>,
}

impl Poller {
    pub fn new() -> Poller {
        Poller {
            #[cfg(target_os = "linux")]
            ep: unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) },
            #[cfg(target_os = "linux")]
            regs: HashMap::new(),
            want: HashMap::new(),
        }
    }

    /// Interest in `fd` for the next wait (POLLIN/POLLOUT bits; 0: none).
    pub fn want(&mut self, fd: RawFd, events: i16) {
        if fd >= 0 && events != 0 {
            self.want.insert(fd, events);
        }
    }

    /// Waits up to `timeout_ms`; returns (fd, revents) of the ready ones.
    pub fn wait(&mut self, timeout_ms: i32) -> Vec<(RawFd, i16)> {
        let want = std::mem::take(&mut self.want);
        #[cfg(target_os = "linux")]
        {
            let to_ep = |e: i16| -> u32 {
                let mut x = 0u32;
                if e & libc::POLLIN != 0 {
                    x |= libc::EPOLLIN as u32;
                }
                if e & libc::POLLOUT != 0 {
                    x |= libc::EPOLLOUT as u32;
                }
                x
            };
            let gone: Vec<RawFd> = self.regs.keys().filter(|fd| !want.contains_key(fd)).copied().collect();
            for fd in gone {
                unsafe { libc::epoll_ctl(self.ep, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
                self.regs.remove(&fd);
            }
            for (&fd, &ev) in &want {
                if self.regs.get(&fd) == Some(&ev) {
                    continue;
                }
                let mut e = libc::epoll_event { events: to_ep(ev), u64: fd as u64 };
                let op = if self.regs.contains_key(&fd) { libc::EPOLL_CTL_MOD } else { libc::EPOLL_CTL_ADD };
                let mut r = unsafe { libc::epoll_ctl(self.ep, op, fd, &mut e) };
                if r != 0 {
                    // The fd was closed and its number reused, or already known.
                    let alt = if op == libc::EPOLL_CTL_ADD { libc::EPOLL_CTL_MOD } else { libc::EPOLL_CTL_ADD };
                    r = unsafe { libc::epoll_ctl(self.ep, alt, fd, &mut e) };
                }
                if r == 0 {
                    self.regs.insert(fd, ev);
                } else {
                    self.regs.remove(&fd);
                }
            }
            let mut evs: Vec<libc::epoll_event> = vec![libc::epoll_event { events: 0, u64: 0 }; want.len().max(1)];
            let n = unsafe { libc::epoll_wait(self.ep, evs.as_mut_ptr(), evs.len() as i32, timeout_ms) };
            let mut out = Vec::new();
            for e in evs.iter().take(n.max(0) as usize) {
                let mut re = 0i16;
                let ev = e.events;
                if ev & libc::EPOLLIN as u32 != 0 {
                    re |= libc::POLLIN;
                }
                if ev & libc::EPOLLOUT as u32 != 0 {
                    re |= libc::POLLOUT;
                }
                if ev & libc::EPOLLHUP as u32 != 0 {
                    re |= libc::POLLHUP;
                }
                if ev & libc::EPOLLERR as u32 != 0 {
                    re |= libc::POLLERR;
                }
                out.push((e.u64 as RawFd, re));
            }
            out
        }
        #[cfg(target_os = "macos")]
        {
            let mut r: libc::fd_set = unsafe { std::mem::zeroed() };
            let mut w: libc::fd_set = unsafe { std::mem::zeroed() };
            let mut x: libc::fd_set = unsafe { std::mem::zeroed() };
            let mut max = -1;
            for (&fd, &ev) in &want {
                // select(2) cannot name a descriptor past FD_SETSIZE.
                if fd >= libc::FD_SETSIZE as RawFd {
                    continue;
                }
                unsafe {
                    if ev & libc::POLLIN != 0 {
                        libc::FD_SET(fd, &mut r);
                    }
                    if ev & libc::POLLOUT != 0 {
                        libc::FD_SET(fd, &mut w);
                    }
                    libc::FD_SET(fd, &mut x);
                }
                max = max.max(fd);
            }
            let mut tv = libc::timeval { tv_sec: (timeout_ms.max(0) / 1000) as libc::time_t, tv_usec: (timeout_ms.max(0) % 1000 * 1000) as libc::suseconds_t };
            let tvp = if timeout_ms < 0 { std::ptr::null_mut() } else { &mut tv as *mut libc::timeval };
            let n = unsafe { libc::select(max + 1, &mut r, &mut w, &mut x, tvp) };
            if n <= 0 {
                return Vec::new();
            }
            let mut out = Vec::new();
            for &fd in want.keys() {
                if fd >= libc::FD_SETSIZE as RawFd {
                    continue;
                }
                let mut re = 0i16;
                unsafe {
                    if libc::FD_ISSET(fd, &r) {
                        re |= libc::POLLIN;
                    }
                    if libc::FD_ISSET(fd, &w) {
                        re |= libc::POLLOUT;
                    }
                    if libc::FD_ISSET(fd, &x) {
                        re |= libc::POLLERR;
                    }
                }
                if re != 0 {
                    out.push((fd, re));
                }
            }
            out
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let mut fds: Vec<libc::pollfd> = want.iter().map(|(&fd, &events)| libc::pollfd { fd, events, revents: 0 }).collect();
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
            if n <= 0 {
                return Vec::new();
            }
            fds.iter().filter(|p| p.revents != 0).map(|p| (p.fd, p.revents)).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    /// Output a program writes to its terminal wakes the holder: the master
    /// side of a PTY reports readable (on macOS through select(2)).
    #[test]
    fn a_pty_master_becomes_readable() {
        let (mut master, mut slave) = (0, 0);
        assert_eq!(unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, 0);
        let mut p = super::Poller::new();
        p.want(master, libc::POLLIN);
        assert!(p.wait(0).is_empty(), "nothing written yet");
        assert_eq!(unsafe { libc::write(slave, b"hi\n".as_ptr().cast(), 3) }, 3);
        p.want(master, libc::POLLIN);
        let ready = p.wait(2000);
        assert!(ready.iter().any(|(fd, ev)| *fd == master && ev & libc::POLLIN != 0), "{ready:?}");
        unsafe {
            libc::close(slave);
            libc::close(master);
        }
    }
}
