//! A buffered reader that holds no buffer while its connection waits: a
//! quiet viewer costs nothing here, and the buffer comes back with its next
//! bytes. Otherwise it reads like `tokio::io::BufReader`.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncBufRead, AsyncRead, ReadBuf};

const READ_BUF: usize = 8 << 10;

pub struct LazyBuf<R> {
    inner: R,
    buf: Vec<u8>,
    pos: usize,
}

impl<R> LazyBuf<R> {
    pub fn new(inner: R) -> Self {
        LazyBuf { inner, buf: Vec::new(), pos: 0 }
    }

    pub fn get_ref(&self) -> &R {
        &self.inner
    }

    /// Bytes of buffer held now (zero while nothing is waiting to be read).
    pub fn held(&self) -> usize {
        self.buf.capacity()
    }
}

impl<R: AsyncRead + Unpin> AsyncBufRead for LazyBuf<R> {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        if this.pos == this.buf.len() {
            let mut space = vec![0u8; READ_BUF];
            let mut read = ReadBuf::new(&mut space);
            // Pending drops `space`: the wait holds nothing.
            ready!(Pin::new(&mut this.inner).poll_read(cx, &mut read))?;
            let n = read.filled().len();
            space.truncate(n);
            this.buf = if n == 0 { Vec::new() } else { space };
            this.pos = 0;
        }
        Poll::Ready(Ok(&this.buf[this.pos..]))
    }

    fn consume(self: Pin<&mut Self>, amt: usize) {
        let this = self.get_mut();
        this.pos = (this.pos + amt).min(this.buf.len());
        if this.pos == this.buf.len() {
            this.buf = Vec::new();
            this.pos = 0;
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for LazyBuf<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        // Nothing buffered and a big read: straight into the caller's buffer.
        if self.pos == self.buf.len() && out.remaining() >= READ_BUF {
            return Pin::new(&mut self.inner).poll_read(cx, out);
        }
        let have = ready!(self.as_mut().poll_fill_buf(cx))?;
        let n = have.len().min(out.remaining());
        out.put_slice(&have[..n]);
        self.as_mut().consume(n);
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn an_idle_reader_holds_no_buffer_and_reads_like_a_bufreader() {
        let (mut tx, rx) = tokio::io::duplex(64 << 10);
        let mut r = LazyBuf::new(rx);
        tx.write_all(b"hello\nframe").await.unwrap();
        let mut line = String::new();
        r.read_line(&mut line).await.unwrap();
        assert_eq!(line, "hello\n");
        assert!(r.held() > 0, "the rest of the read waits in the buffer");
        let mut frame = [0u8; 5];
        tokio::io::AsyncReadExt::read_exact(&mut r, &mut frame).await.unwrap();
        assert_eq!(&frame, b"frame");
        assert_eq!(r.held(), 0, "all of it read: nothing held");
        // Waiting for bytes that don't come holds nothing either.
        let waited = tokio::time::timeout(std::time::Duration::from_millis(20), r.fill_buf()).await;
        assert!(waited.is_err());
        assert_eq!(r.held(), 0);
        let big = vec![7u8; 3 * READ_BUF];
        tx.write_all(&big).await.unwrap();
        drop(tx);
        let mut back = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut r, &mut back).await.unwrap();
        assert_eq!(back, big);
        assert_eq!(r.held(), 0);
    }
}
