//! The local socket (COMPAT P4, P5, P9): where clients reach the core and
//! the core reaches its holders. A Unix socket, or on Windows a named pipe
//! (`regina_holder::pipe` holds the pipe security both ends use).

use crate::conn::{BoxRead, BoxWrite};
use std::io;
use std::path::Path;

#[cfg(unix)]
pub use tokio::net::unix::{OwnedReadHalf as ReadHalf, OwnedWriteHalf as WriteHalf};

#[cfg(windows)]
pub use pipe::{ReadHalf, WriteHalf};

/// Connects to a local socket, split for one reader and one writer.
pub async fn connect(path: &Path) -> io::Result<(ReadHalf, WriteHalf)> {
    #[cfg(unix)]
    {
        Ok(tokio::net::UnixStream::connect(path).await?.into_split())
    }
    #[cfg(windows)]
    pipe::connect(path).await
}

/// Whether something answers at `path` now (a blocking check).
pub fn answers(path: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(path).is_ok()
    }
    #[cfg(windows)]
    regina_holder::pipe::connect(path).is_ok()
}

/// Whether something may be listening at `path` yet (a socket file, or on
/// Windows a pipe of that name).
pub fn may_listen(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.exists()
    }
    #[cfg(windows)]
    regina_holder::pipe::exists(path)
}

/// The core's listening socket.
pub struct Listener {
    #[cfg(unix)]
    inner: tokio::net::UnixListener,
    #[cfg(windows)]
    inner: pipe::Server,
}

impl Listener {
    /// Listens at `path`, replacing a stale Unix socket file. On Windows it
    /// fails when another process already serves the pipe.
    pub fn bind(path: &Path) -> io::Result<Listener> {
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(path);
            Ok(Listener { inner: tokio::net::UnixListener::bind(path)? })
        }
        #[cfg(windows)]
        Ok(Listener { inner: pipe::Server::bind(path)? })
    }

    /// The next client, split.
    pub async fn accept(&mut self) -> io::Result<(BoxRead, BoxWrite)> {
        #[cfg(unix)]
        loop {
            let (s, _) = self.inner.accept().await?;
            // Only this user's processes talk to its core (P2). (A Windows
            // pipe's DACL admits only this user and SYSTEM.)
            if !s.peer_cred().is_ok_and(|c| c.uid() == unsafe { libc::geteuid() }) {
                crate::log("refused a local connection from another user");
                continue;
            }
            let (r, w) = s.into_split();
            return Ok((Box::new(r), Box::new(w)));
        }
        #[cfg(windows)]
        self.inner.accept().await
    }
}

#[cfg(windows)]
mod pipe {
    use crate::conn::{BoxRead, BoxWrite};
    use regina_holder::pipe::Security;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, ready};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncRead, ReadBuf};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

    /// The read side of a connected pipe.
    pub struct ReadHalf(Arc<NamedPipeClient>);

    /// The write side: non-blocking writes, the way a Unix socket's write half is used.
    pub struct WriteHalf(Arc<NamedPipeClient>);

    impl AsyncRead for ReadHalf {
        fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            loop {
                ready!(self.0.poll_read_ready(cx))?;
                match self.0.try_read(buf.initialize_unfilled()) {
                    Ok(n) => {
                        buf.advance(n);
                        return Poll::Ready(Ok(()));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Poll::Ready(Err(e)),
                }
            }
        }
    }

    impl WriteHalf {
        pub fn try_write(&self, buf: &[u8]) -> io::Result<usize> {
            self.0.try_write(buf)
        }
        pub async fn writable(&self) -> io::Result<()> {
            self.0.writable().await
        }
    }

    impl tokio::io::AsyncWrite for WriteHalf {
        fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            loop {
                ready!(self.0.poll_write_ready(cx))?;
                match self.0.try_write(buf) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    r => return Poll::Ready(r),
                }
            }
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    pub async fn connect(path: &Path) -> io::Result<(ReadHalf, WriteHalf)> {
        let deadline = Instant::now() + Duration::from_secs(2);
        let client = loop {
            match ClientOptions::new().open(path) {
                Ok(c) => break c,
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => return Err(e),
            }
        };
        regina_holder::pipe::check_server(&client, path)?;
        let c = Arc::new(client);
        Ok((ReadHalf(c.clone()), WriteHalf(c)))
    }

    /// A pipe name served with the P9 security; one instance always waits.
    pub struct Server {
        name: PathBuf,
        sec: Security,
        next: NamedPipeServer,
    }

    fn instance(name: &Path, sec: &Security, first: bool) -> io::Result<NamedPipeServer> {
        let mut o = ServerOptions::new();
        o.first_pipe_instance(first).reject_remote_clients(true);
        unsafe { o.create_with_security_attributes_raw(name, sec.attributes().cast_mut().cast()) }
    }

    impl Server {
        pub fn bind(name: &Path) -> io::Result<Server> {
            let sec = Security::new()?;
            let next = instance(name, &sec, true)?;
            Ok(Server { name: name.to_path_buf(), sec, next })
        }

        pub async fn accept(&mut self) -> io::Result<(BoxRead, BoxWrite)> {
            if let Err(e) = self.next.connect().await {
                // That instance is spent: wait on a fresh one.
                self.next = instance(&self.name, &self.sec, false)?;
                return Err(e);
            }
            let fresh = instance(&self.name, &self.sec, false)?;
            let s = std::mem::replace(&mut self.next, fresh);
            let (r, w) = tokio::io::split(s);
            Ok((Box::new(r), Box::new(w)))
        }
    }
}
