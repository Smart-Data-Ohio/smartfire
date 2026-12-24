//! Notices a client that has stopped taking a response: a connection's socket, or one HTTP/2 stream,
//! that accepts nothing for HTTP_WRITE_TIMEOUT. Only the time without progress counts, so a slow
//! client keeps its download, and a response waiting for the app (an event stream) isn't timed.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{Instant, Sleep};

/// What a connection's [`Wire`] has seen, shared with whatever serves the connection above TLS.
#[derive(Debug, Default)]
pub struct WireState {
    written: AtomicU64,
    upgraded: AtomicBool,
}

impl WireState {
    /// The bytes the client's socket has taken so far.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    /// The connection is no longer HTTP (a WebSocket), and has no deadlines from here on.
    pub fn upgraded(&self) {
        self.upgraded.store(true, Ordering::Relaxed);
    }
}

/// A connection that fails once a write has waited `timeout` for the client.
pub struct Wire<S> {
    inner: S,
    timeout: Option<Duration>,
    state: Arc<WireState>,
    waiting: Option<Pin<Box<Sleep>>>,
}

impl<S> Wire<S> {
    pub fn new(inner: S, timeout: Option<Duration>) -> (Self, Arc<WireState>) {
        let state = Arc::new(WireState::default());
        let wire = Self {
            inner,
            timeout,
            state: state.clone(),
            waiting: None,
        };
        (wire, state)
    }

    fn after_write(
        &mut self,
        written: Poll<io::Result<usize>>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<usize>> {
        if let Poll::Ready(result) = written {
            self.waiting = None;
            if let Ok(bytes) = result {
                self.state
                    .written
                    .fetch_add(bytes as u64, Ordering::Relaxed);
            }
            return Poll::Ready(result);
        }
        let Some(timeout) = self
            .timeout
            .filter(|_| !self.state.upgraded.load(Ordering::Relaxed))
        else {
            self.waiting = None;
            return Poll::Pending;
        };
        let waiting = self
            .waiting
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
        ready!(waiting.as_mut().poll(cx));
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "write timeout",
        )))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Wire<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Wire<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.after_write(written, cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        self.after_write(written, cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// The most of a body an HTTP/2 stream hands over at a time.
const CHUNK: usize = 16 * 1024;

/// Since when a stream has waited for the client to take the chunk it was last given.
#[derive(Debug, Default)]
pub struct StreamProgress(Mutex<Option<Instant>>);

impl StreamProgress {
    fn set(&self, waiting_since: Option<Instant>) {
        *self.0.lock().unwrap() = waiting_since;
    }

    fn waiting_since(&self) -> Option<Instant> {
        *self.0.lock().unwrap()
    }
}

/// A response body handed over in chunks. For an HTTP/2 stream hyper asks for the next one once the
/// client's window has taken the last, which is the progress [`StreamExecutor`] watches.
pub struct Chunked<B> {
    inner: B,
    rest: Bytes,
    /// `None` for HTTP/1.1, whose body passes through as it is.
    progress: Option<Arc<StreamProgress>>,
}

impl<B> Chunked<B> {
    pub fn new(inner: B, progress: Option<Arc<StreamProgress>>) -> Self {
        Self {
            inner,
            rest: Bytes::new(),
            progress,
        }
    }

    fn next_chunk(&mut self) -> Bytes {
        if self.rest.len() > CHUNK {
            self.rest.split_to(CHUNK)
        } else {
            // A copy, so what the stream leaves queued doesn't keep a large body in memory.
            Bytes::copy_from_slice(&std::mem::take(&mut self.rest))
        }
    }
}

impl<B: Body<Data = Bytes> + Unpin> Body for Chunked<B> {
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, B::Error>>> {
        let Some(progress) = self.progress.clone() else {
            return Pin::new(&mut self.inner).poll_frame(cx);
        };
        progress.set(None);
        if self.rest.is_empty() {
            match ready!(Pin::new(&mut self.inner).poll_frame(cx)) {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) => self.rest = data,
                    Err(frame) => return Poll::Ready(Some(Ok(frame))),
                },
                end => return Poll::Ready(end),
            }
        }
        progress.set(Some(Instant::now()));
        Poll::Ready(Some(Ok(Frame::data(self.next_chunk()))))
    }

    fn is_end_stream(&self) -> bool {
        self.rest.is_empty() && self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let (inner, rest) = (self.inner.size_hint(), self.rest.len() as u64);
        let mut hint = SizeHint::new();
        hint.set_lower(inner.lower() + rest);
        if let Some(upper) = inner.upper() {
            hint.set_upper(upper + rest);
        }
        hint
    }
}

/// Runs an HTTP/2 connection's streams, and resets one that has waited `timeout` for the client.
#[derive(Clone)]
pub struct StreamExecutor {
    timeout: Option<Duration>,
    /// The stream being started: hyper calls the service and then this, with nothing in between.
    starting: Arc<Mutex<Option<Arc<StreamProgress>>>>,
}

impl StreamExecutor {
    pub fn new(timeout: Option<Duration>) -> Self {
        Self {
            timeout,
            starting: Arc::default(),
        }
    }

    /// The progress of the stream whose request the service was just called with.
    pub fn start_stream(&self) -> Arc<StreamProgress> {
        let progress = Arc::new(StreamProgress::default());
        *self.starting.lock().unwrap() = Some(progress.clone());
        progress
    }
}

impl<F> hyper::rt::Executor<F> for StreamExecutor
where
    F: Future<Output = ()> + Send + 'static,
{
    fn execute(&self, stream: F) {
        let progress = self.starting.lock().unwrap().take();
        match (progress, self.timeout) {
            (Some(progress), Some(timeout)) => {
                tokio::spawn(until_stalled(stream, progress, timeout));
            }
            _ => {
                tokio::spawn(stream);
            }
        }
    }
}

/// Runs `stream` to its end, or drops it (which resets it) once it has stalled.
async fn until_stalled(
    stream: impl Future<Output = ()>,
    progress: Arc<StreamProgress>,
    timeout: Duration,
) {
    let mut stream = std::pin::pin!(stream);
    let mut stalled = std::pin::pin!(tokio::time::sleep(timeout));
    std::future::poll_fn(|cx| {
        if stream.as_mut().poll(cx).is_ready() {
            return Poll::Ready(());
        }
        let Some(since) = progress.waiting_since() else {
            return Poll::Pending;
        };
        if stalled.deadline() != since + timeout {
            stalled.as_mut().reset(since + timeout);
        }
        stalled.as_mut().poll(cx)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const TIMEOUT: Duration = Duration::from_secs(30);

    #[tokio::test(start_paused = true)]
    async fn a_write_fails_only_after_the_whole_timeout_without_progress() {
        let (server, mut client) = tokio::io::duplex(64);
        let (mut wire, state) = Wire::new(server, Some(TIMEOUT));
        let started = Instant::now();
        let writing = tokio::spawn(async move { wire.write_all(&[1; 64 + 5]).await });
        for _ in 0..4 {
            tokio::time::sleep(TIMEOUT - Duration::from_secs(1)).await;
            client.read_u8().await.unwrap();
        }
        let written = tokio::time::timeout(TIMEOUT * 2, writing).await;
        let error = written.expect("an end").unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed().as_secs(), 4 * 29 + 30);
        assert_eq!(state.written(), 64 + 4);
    }

    #[tokio::test(start_paused = true)]
    async fn an_upgraded_connection_waits_for_its_client() {
        let (server, mut client) = tokio::io::duplex(64);
        let (mut wire, state) = Wire::new(server, Some(TIMEOUT));
        state.upgraded();
        let writing = tokio::spawn(async move { wire.write_all(&[1; 65]).await });
        tokio::time::sleep(TIMEOUT * 10).await;
        client.read_exact(&mut [0; 65]).await.unwrap();
        writing.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_ends_when_its_client_stalls_but_not_while_it_waits_for_the_app() {
        let progress = Arc::new(StreamProgress::default());
        let started = Instant::now();
        let stream = {
            let progress = progress.clone();
            async move {
                tokio::time::sleep(TIMEOUT * 10).await;
                for _ in 0..4 {
                    progress.set(Some(Instant::now()));
                    tokio::time::sleep(TIMEOUT - Duration::from_secs(1)).await;
                }
                progress.set(Some(Instant::now()));
                std::future::pending::<()>().await;
            }
        };
        tokio::time::timeout(TIMEOUT * 20, until_stalled(stream, progress, TIMEOUT))
            .await
            .expect("an end");
        assert_eq!(started.elapsed().as_secs(), 10 * 30 + 4 * 29 + 30);
    }

    #[tokio::test]
    async fn a_body_is_handed_over_in_chunks() {
        let progress = Arc::new(StreamProgress::default());
        let full = axum::body::Body::from(vec![7; 2 * CHUNK + 5]);
        let mut body = Chunked::new(full, Some(progress.clone()));
        let mut left = 2 * CHUNK + 5;
        for size in [CHUNK, CHUNK, 5] {
            assert_eq!(body.size_hint().exact(), Some(left as u64));
            assert!(!body.is_end_stream());
            let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
            assert_eq!(frame.unwrap().unwrap().into_data().unwrap().len(), size);
            assert!(progress.waiting_since().is_some());
            left -= size;
        }
        assert!(body.is_end_stream());
    }
}
