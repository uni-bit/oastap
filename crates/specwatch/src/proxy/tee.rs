//! `TeeBody<B>`: a pass-through body wrapper that records frames for verification.
//!
//! Hot-path contract (P1): `poll_frame` forwards every frame unchanged and only performs
//! - a reference-counted `Bytes::clone` of data frames,
//! - a non-blocking budget `try_acquire` ([`CaptureBudget::try_grow`]),
//! - a non-blocking `oneshot::Sender::send` once the body finishes.
//!
//! No validation, queue waits, locks, or copies happen here. Chunk concatenation and exact-sized
//! copying are deferred to the `assemble` task via [`CapturedPart::into_body`].

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};

use bytes::{Bytes, BytesMut};
use http_body::{Body, Frame, SizeHint};
use specwatch_core::traffic::{CapturedBody, TruncateReason};
use tokio::sync::{Notify, oneshot};

use super::budget::{BudgetLease, CaptureBudget};

/// Per-body capture limits.
#[derive(Debug, Clone)]
pub struct CaptureLimits {
    /// `--max-body-size`: bodies larger than this are recorded as `Truncated { SizeLimit }`.
    pub max_body_size: u64,
    /// Shared `--capture-budget`.
    pub budget: CaptureBudget,
}

/// Final capture state of one body.
#[derive(Debug)]
enum CaptureResult {
    Complete(Vec<Bytes>),
    Truncated { reason: TruncateReason, seen: u64 },
    Aborted,
}

/// Captured body delivered to the `assemble` task, together with the budget it still holds.
#[derive(Debug)]
pub struct CapturedPart {
    result: CaptureResult,
    lease: BudgetLease,
}

impl CapturedPart {
    /// Builds a part representing a body whose capture result never arrived.
    #[must_use]
    pub fn aborted() -> Self {
        Self {
            result: CaptureResult::Aborted,
            lease: BudgetLease::default(),
        }
    }

    /// Converts into a [`CapturedBody`] (copying into an exact-sized buffer off the response path
    /// so retained memory matches [`CaptureBudget`] accounting) and the lease that must be kept
    /// alive until verification completes.
    #[must_use]
    pub fn into_body(self) -> (CapturedBody, BudgetLease) {
        let body = match self.result {
            CaptureResult::Complete(chunks) => {
                let total: usize = chunks.iter().map(Bytes::len).sum();
                if total == 0 {
                    CapturedBody::Empty
                } else {
                    let mut buf = BytesMut::with_capacity(total);
                    for chunk in chunks {
                        buf.extend_from_slice(&chunk);
                    }
                    CapturedBody::Complete(buf.freeze())
                }
            }
            CaptureResult::Truncated { reason, seen } => CapturedBody::Truncated { reason, seen },
            CaptureResult::Aborted => CapturedBody::Aborted,
        };
        (body, self.lease)
    }
}

#[derive(Debug)]
struct Capture {
    chunks: Vec<Bytes>,
    seen: u64,
    truncated: Option<TruncateReason>,
    limits: CaptureLimits,
    lease: BudgetLease,
    tx: oneshot::Sender<CapturedPart>,
}

impl Capture {
    fn on_data(&mut self, data: &Bytes) {
        let len = data.len() as u64;
        if len == 0 {
            return;
        }
        self.seen = self.seen.saturating_add(len);
        if self.truncated.is_some() {
            return;
        }
        if self.seen > self.limits.max_body_size {
            self.truncate(TruncateReason::SizeLimit);
        } else if !self.limits.budget.try_grow(&mut self.lease, self.seen) {
            self.truncate(TruncateReason::BudgetExhausted);
        } else {
            self.chunks.push(data.clone());
        }
    }

    fn truncate(&mut self, reason: TruncateReason) {
        self.truncated = Some(reason);
        self.chunks = Vec::new();
        self.lease.release();
    }

    fn finish(self, completed: bool) {
        let result = if !completed {
            CaptureResult::Aborted
        } else if let Some(reason) = self.truncated {
            CaptureResult::Truncated {
                reason,
                seen: self.seen,
            }
        } else {
            CaptureResult::Complete(self.chunks)
        };
        // The receiver may already be gone (e.g. forced shutdown); nothing to do then.
        let _ = self.tx.send(CapturedPart {
            result,
            lease: self.lease,
        });
    }
}

/// Signals request body completion and distinguishes a downstream read error from an
/// upstream failure that simply drops the request body without polling it.
#[derive(Debug, Default)]
pub(super) struct UploadState {
    finished: Notify,
    read_failed: AtomicBool,
}

impl UploadState {
    pub(super) async fn wait(&self) {
        self.finished.notified().await;
    }

    pub(super) fn read_failed(&self) -> bool {
        self.read_failed.load(Ordering::Acquire)
    }
}

/// Body wrapper that forwards frames unchanged while recording them.
#[derive(Debug)]
pub struct TeeBody<B: Body<Data = Bytes> + Unpin> {
    inner: B,
    capture: Option<Capture>,
    on_done: Option<Arc<UploadState>>,
}

impl<B: Body<Data = Bytes> + Unpin> TeeBody<B> {
    /// Wraps `inner` and returns the receiver that yields the captured body once it completes,
    /// errors, or is dropped.
    pub fn new(inner: B, limits: CaptureLimits) -> (Self, oneshot::Receiver<CapturedPart>) {
        Self::new_inner(inner, limits, None)
    }

    /// Wraps `inner` like [`Self::new`] and notifies `on_done` as soon as the body finishes
    /// streaming (or immediately if `inner.is_end_stream()` is already `true`).
    pub(super) fn new_with_notify(
        inner: B,
        limits: CaptureLimits,
        on_done: Arc<UploadState>,
    ) -> (Self, oneshot::Receiver<CapturedPart>) {
        Self::new_inner(inner, limits, Some(on_done))
    }

    fn new_inner(
        inner: B,
        limits: CaptureLimits,
        mut on_done: Option<Arc<UploadState>>,
    ) -> (Self, oneshot::Receiver<CapturedPart>) {
        if inner.is_end_stream()
            && let Some(notify) = on_done.take()
        {
            notify.finished.notify_one();
        }
        let (tx, rx) = oneshot::channel();
        let body = Self {
            inner,
            capture: Some(Capture {
                chunks: Vec::new(),
                seen: 0,
                truncated: None,
                limits,
                lease: BudgetLease::default(),
                tx,
            }),
            on_done,
        };
        (body, rx)
    }

    /// Wraps `inner` without recording anything (exchange dropped under `--max-pending`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn passthrough(inner: B) -> Self {
        Self {
            inner,
            capture: None,
            on_done: None,
        }
    }

    /// Wraps `inner` without recording anything while still notifying `on_done` when the body ends.
    pub(super) fn passthrough_with_notify(inner: B, on_done: Arc<UploadState>) -> Self {
        let on_done = if inner.is_end_stream() {
            on_done.finished.notify_one();
            None
        } else {
            Some(on_done)
        };
        Self {
            inner,
            capture: None,
            on_done,
        }
    }

    fn finish(&mut self, completed: bool) {
        if let Some(capture) = self.capture.take() {
            capture.finish(completed);
        }
        if let Some(notify) = self.on_done.take() {
            notify.finished.notify_one();
        }
    }
}

impl<B: Body<Data = Bytes> + Unpin> Body for TeeBody<B> {
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = &mut *self;
        let polled = ready!(Pin::new(&mut this.inner).poll_frame(cx));
        match &polled {
            Some(Ok(frame)) => {
                if let Some(capture) = &mut this.capture
                    && let Some(data) = frame.data_ref()
                {
                    capture.on_data(data);
                }
                // hyper stops polling once `is_end_stream()` is true, so finish eagerly.
                if this.inner.is_end_stream() {
                    this.finish(true);
                }
            }
            Some(Err(_)) => {
                if let Some(upload) = &this.on_done {
                    upload.read_failed.store(true, Ordering::Release);
                }
                this.finish(false);
            }
            None => this.finish(true),
        }
        Poll::Ready(polled)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl<B: Body<Data = Bytes> + Unpin> Drop for TeeBody<B> {
    fn drop(&mut self) {
        // A body dropped without ever being polled (e.g. an empty body) is `Complete` when the
        // inner body reports end-of-stream, otherwise `Aborted`.
        if self.capture.is_some() || self.on_done.is_some() {
            let completed = self.inner.is_end_stream();
            self.finish(completed);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use http_body_util::{BodyExt, Empty, Full};

    use super::*;

    fn limits(max_body_size: u64, budget: u64) -> CaptureLimits {
        CaptureLimits {
            max_body_size,
            budget: CaptureBudget::new(budget),
        }
    }

    /// Multi-frame test body (simulates chunked transfer).
    struct Chunks(std::collections::VecDeque<Bytes>);

    impl Body for Chunks {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            Poll::Ready(self.get_mut().0.pop_front().map(|b| Ok(Frame::data(b))))
        }

        fn is_end_stream(&self) -> bool {
            self.0.is_empty()
        }
    }

    fn chunked(parts: &[&'static [u8]]) -> Chunks {
        Chunks(parts.iter().map(|p| Bytes::from_static(p)).collect())
    }

    #[tokio::test]
    async fn forwards_all_bytes_and_captures_complete_body() {
        let (tee, rx) = TeeBody::new(chunked(&[b"hello ", b"world"]), limits(1024, 4096));
        let out = tee.collect().await.unwrap().to_bytes();
        assert_eq!(&out[..], b"hello world");
        let (body, _lease) = rx.await.unwrap().into_body();
        assert_eq!(
            body,
            CapturedBody::Complete(Bytes::from_static(b"hello world"))
        );
    }

    #[tokio::test]
    async fn unpolled_empty_body_is_complete_not_aborted() {
        let (tee, rx) = TeeBody::new(Empty::<Bytes>::new(), limits(1024, 4096));
        drop(tee);
        let (body, _lease) = rx.await.unwrap().into_body();
        assert_eq!(body, CapturedBody::Empty);
    }

    #[tokio::test]
    async fn unpolled_non_empty_body_is_aborted() {
        let (tee, rx) = TeeBody::new(Full::new(Bytes::from_static(b"x")), limits(1024, 4096));
        drop(tee);
        let (body, _lease) = rx.await.unwrap().into_body();
        assert_eq!(body, CapturedBody::Aborted);
    }

    #[tokio::test]
    async fn distinguishes_client_body_read_failure_from_an_unpolled_drop() {
        struct BrokenBody;
        impl Body for BrokenBody {
            type Data = Bytes;
            type Error = std::io::Error;

            fn poll_frame(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
                Poll::Ready(Some(Err(std::io::ErrorKind::UnexpectedEof.into())))
            }
        }

        let failed = Arc::new(UploadState::default());
        let (tee, rx) = TeeBody::new_with_notify(BrokenBody, limits(1024, 4096), failed.clone());
        assert!(tee.collect().await.is_err());
        failed.wait().await;
        assert!(failed.read_failed());
        assert_eq!(rx.await.unwrap().into_body().0, CapturedBody::Aborted);

        let unpolled = Arc::new(UploadState::default());
        drop(TeeBody::passthrough_with_notify(
            BrokenBody,
            unpolled.clone(),
        ));
        unpolled.wait().await;
        assert!(!unpolled.read_failed());
    }

    #[tokio::test]
    async fn size_limit_and_budget_truncate_without_altering_forwarded_bytes() {
        let (tee, rx) = TeeBody::new(chunked(&[b"0123456789", b"abcdef"]), limits(12, 4096));
        assert_eq!(
            &tee.collect().await.unwrap().to_bytes()[..],
            b"0123456789abcdef"
        );
        let (body, _) = rx.await.unwrap().into_body();
        assert_eq!(
            body,
            CapturedBody::Truncated {
                reason: TruncateReason::SizeLimit,
                seen: 16
            }
        );

        let budget = CaptureBudget::new(1024);
        let mut hog = BudgetLease::default();
        assert!(budget.try_grow(&mut hog, 1024));
        let (tee, rx) = TeeBody::new(
            chunked(&[b"abc"]),
            CaptureLimits {
                max_body_size: 1 << 20,
                budget: budget.clone(),
            },
        );
        assert_eq!(&tee.collect().await.unwrap().to_bytes()[..], b"abc");
        let (body, _) = rx.await.unwrap().into_body();
        assert_eq!(
            body,
            CapturedBody::Truncated {
                reason: TruncateReason::BudgetExhausted,
                seen: 3
            }
        );
    }
}
