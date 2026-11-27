//! Lingering close for client connections.
//!
//! When a request is refused before its body has been read (the 2 MB JSON
//! limit, an upload that already exists, a size limit, shutdown), the server
//! answers and closes while the client is still sending. Closing a socket that
//! still holds unread data makes the OS send a reset (RST). The client then
//! fails its writes, and on Windows the reset also discards the response it
//! has not read yet, so it sees "connection aborted" instead of the error.
//!
//! [`LingerListener`] fixes that at the socket level, which hyper doesn't
//! expose: when a connection ends before the client has closed its side, we
//! send our FIN (the client reads the full response and EOF), then keep
//! reading and discarding what the client still sends, for a bounded time and
//! size, before really closing.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::serve::Listener;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};

/// How long a closed connection may keep discarding the client's data.
const LINGER_TIME: Duration = Duration::from_secs(5);
/// How much it may discard before giving up (and resetting as before).
const LINGER_MAX_BYTES: u64 = 128 << 20;

/// A [`TcpListener`] whose connections close lingeringly (see module docs).
pub struct LingerListener {
    inner: TcpListener,
}

impl LingerListener {
    pub fn new(inner: TcpListener) -> Self {
        Self { inner }
    }
}

impl Listener for LingerListener {
    type Io = LingerStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        // The `TcpListener` impl logs and retries accept errors for us.
        let (io, addr) = Listener::accept(&mut self.inner).await;
        (
            LingerStream {
                io: Some(io),
                peer_done: false,
            },
            addr,
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

pub struct LingerStream {
    /// `None` only while dropping.
    io: Option<TcpStream>,
    /// The client closed its side (we read EOF), so there is nothing to drain.
    peer_done: bool,
}

impl LingerStream {
    fn io(&mut self) -> Pin<&mut TcpStream> {
        Pin::new(self.io.as_mut().expect("stream used after drop"))
    }
}

impl AsyncRead for LingerStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let r = self.io().poll_read(cx, buf);
        match &r {
            Poll::Ready(Ok(())) if buf.filled().len() == before => self.peer_done = true,
            Poll::Ready(Err(_)) => self.peer_done = true,
            _ => {}
        }
        r
    }
}

impl AsyncWrite for LingerStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.io().poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.io().poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.io().poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.io().poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.as_ref().is_some_and(TcpStream::is_write_vectored)
    }
}

impl Drop for LingerStream {
    fn drop(&mut self) {
        if self.peer_done {
            return;
        }
        let Some(io) = self.io.take() else { return };
        // No runtime (or it is shutting down): close normally.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(linger(io));
        }
    }
}

/// Send FIN, then read and discard until the client closes, a limit is hit, or
/// an error occurs.
async fn linger(mut io: TcpStream) {
    // Flushes our response and tells the client it is complete.
    let _ = io.shutdown().await;
    let drain = async {
        let mut sink = [0u8; 16 * 1024];
        let mut total = 0u64;
        while let Ok(n) = io.read(&mut sink).await {
            total += n as u64;
            if n == 0 || total >= LINGER_MAX_BYTES {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(LINGER_TIME, drain).await;
}
