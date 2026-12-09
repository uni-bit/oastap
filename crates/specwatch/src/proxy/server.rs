//! TCP accept loop, HTTP/1.1 service, `assemble` tasks, and graceful drain.

use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::uri::Authority;
use http::{HeaderMap, Method, Request, Response, StatusCode, Uri};
use http_body::Body as _;
use http_body_util::{Either, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use specwatch_core::traffic::{
    CapturedBody, Exchange, ExchangeOrigin, HarEntryTiming, RequestRecord, ResponseRecord,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::forward;
use super::pipeline::{CapturedExchange, PendingSlot, PipelineHandle, WorkItem};
use super::tee::{CaptureLimits, CapturedPart, TeeBody, UploadState};

/// Response body returned to clients: streamed upstream body or a proxy-generated message.
pub type ProxyBody = Either<TeeBody<Incoming>, Full<Bytes>>;

type UpstreamClient = Client<HttpConnector, TeeBody<Incoming>>;

/// Maximum clamped drain deadline offset when `Instant::checked_add` would overflow.
const MAX_DRAIN_FALLBACK: Duration = Duration::from_secs(60 * 60 * 24 * 365);

/// Forwarding settings.
#[derive(Debug, Clone)]
pub struct ForwardConfig {
    pub upstream: Authority,
    pub preserve_host: bool,
    pub upstream_timeout: Duration,
    pub limits: CaptureLimits,
}

/// Counters describing how the server shut down.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DrainReport {
    /// `true` when open connections did not finish within `--drain-timeout` and were cut.
    pub connections_forced: bool,
    /// `true` when `assemble` tasks had to be cancelled after the deadline.
    pub assemble_cancelled: bool,
}

struct State {
    client: UpstreamClient,
    config: ForwardConfig,
    pipeline: PipelineHandle,
    tracker: TaskTracker,
    cancel: CancellationToken,
    next_seq: AtomicU64,
}

/// Counts an in-flight exchange as `dropped` if `handle` is cancelled/dropped before handing the
/// exchange off to `spawn_assemble` (e.g. client disconnect while awaiting upstream headers, or
/// forced shutdown after `--drain-timeout`).
struct InFlightGuard {
    pipeline: Option<PipelineHandle>,
}

impl InFlightGuard {
    fn arm(pipeline: PipelineHandle) -> Self {
        Self {
            pipeline: Some(pipeline),
        }
    }

    fn disarm(&mut self) {
        self.pipeline = None;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Some(pipeline) = self.pipeline.take() {
            pipeline.record_dropped();
        }
    }
}

/// Serves proxied HTTP/1.1 traffic on `listener` until `shutdown` resolves, then performs the
/// drain sequence of `docs/architecture.md` §5.2 steps 1–3:
///
/// 1. stop accepting (drop the listener),
/// 2. `GracefulShutdown` of open connections within `drain_timeout` (force-close afterwards),
/// 3. `TaskTracker::close` + `wait` for `assemble` tasks within the remaining time.
///
/// The caller then drops its [`PipelineHandle`] and joins the workers (steps 4–5).
pub async fn serve<F>(
    listener: TcpListener,
    config: ForwardConfig,
    pipeline: PipelineHandle,
    shutdown: F,
    drain_timeout: Duration,
) -> DrainReport
where
    F: Future<Output = ()>,
{
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    let client = Client::builder(TokioExecutor::new())
        .pool_timer(TokioTimer::new())
        .build(connector);

    let state = Arc::new(State {
        client,
        config,
        pipeline,
        tracker: TaskTracker::new(),
        cancel: CancellationToken::new(),
        next_seq: AtomicU64::new(0),
    });

    let graceful = GracefulShutdown::new();
    let mut connections = JoinSet::new();
    let mut next_conn = 0u64;
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            biased;
            () = &mut shutdown => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, _peer)) => {
                    let _ = stream.set_nodelay(true);
                    let conn_id = next_conn;
                    next_conn += 1;
                    let st = Arc::clone(&state);
                    let service = service_fn(move |req| {
                        let st = Arc::clone(&st);
                        async move { Ok::<_, Infallible>(handle(st, conn_id, req).await) }
                    });
                    // Disable hyper's default 30s header_read_timeout on idle keep-alive
                    // connections so long-lived test runners reusing pooled connections are not
                    // prematurely disconnected.
                    let conn = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(None)
                        .serve_connection(TokioIo::new(stream), service);
                    let watched = graceful.watch(conn);
                    connections.spawn(async move {
                        if let Err(err) = watched.await {
                            tracing::debug!("connection {conn_id} ended with error: {err}");
                        }
                    });
                }
                Err(err) => {
                    // Typically EMFILE/ECONNABORTED: keep serving.
                    tracing::warn!("accept failed: {err}");
                    tokio::task::yield_now().await;
                }
            },
        }
    }

    // 1. Stop accepting.
    drop(listener);
    let now = tokio::time::Instant::now();
    let deadline = now
        .checked_add(drain_timeout)
        .unwrap_or_else(|| now + MAX_DRAIN_FALLBACK);
    let mut report = DrainReport::default();

    // 2. Graceful drain of open connections.
    if tokio::time::timeout_at(deadline, graceful.shutdown())
        .await
        .is_err()
    {
        report.connections_forced = true;
        tracing::warn!(
            "drain timeout ({}ms) exceeded; closing remaining connections",
            drain_timeout.as_millis()
        );
        connections.abort_all();
    }
    while connections.join_next().await.is_some() {}

    // 3. Wait for in-flight `assemble` tasks (they finish once their bodies are done or aborted).
    state.tracker.close();
    if tokio::time::timeout_at(deadline, state.tracker.wait())
        .await
        .is_err()
    {
        report.assemble_cancelled = true;
        state.cancel.cancel();
        state.tracker.wait().await;
    }
    report
}

async fn handle(st: Arc<State>, conn: u64, req: Request<Incoming>) -> Response<ProxyBody> {
    let started = SystemTime::now();
    let t0 = Instant::now();
    let seq = st.next_seq.fetch_add(1, Ordering::Relaxed);
    let (mut parts, body) = req.into_parts();

    if parts.method == Method::CONNECT || forward::is_upgrade_request(&parts.headers) {
        let reason = if parts.method == Method::CONNECT {
            format!(
                "CONNECT tunneling ({} {}) is not supported; proxy answered 501",
                parts.method, parts.uri
            )
        } else {
            format!(
                "protocol upgrade request ({} {}) is not supported; proxy answered 501",
                parts.method, parts.uri
            )
        };
        st.pipeline.try_submit(WorkItem::Unsupported {
            seq,
            conn,
            method: parts.method.as_str().to_owned(),
            url: parts.uri.to_string(),
            status: 501,
            message: reason,
        });
        let res = forward::plain_response(
            StatusCode::NOT_IMPLEMENTED,
            "specwatch: CONNECT/protocol upgrade is not supported".to_owned(),
        );
        return res.map(Either::Right);
    }

    // End-of-stream is known before forwarding a bodyless request. Only a streaming
    // upload needs an observer to start the timeout and distinguish read failures.
    let req_done = (!body.is_end_stream()).then(|| Arc::new(UploadState::default()));

    // Reserve a verification slot without waiting; on overload forward without capture.
    let (req_body, capture, mut guard) = match st.pipeline.try_reserve() {
        Some(slot) => {
            let (tee, rx) = if let Some(on_done) = &req_done {
                let (tee, rx) =
                    TeeBody::new_with_notify(body, st.config.limits.clone(), Arc::clone(on_done));
                (tee, Some(rx))
            } else {
                (TeeBody::passthrough(body), None)
            };
            let meta = RequestMeta {
                method: parts.method.clone(),
                uri: parts.uri.clone(),
                headers: parts.headers.clone(),
            };
            let guard = InFlightGuard::arm(st.pipeline.clone());
            (tee, Some((rx, meta, slot)), Some(guard))
        }
        None => {
            st.pipeline.record_dropped();
            (
                match &req_done {
                    Some(on_done) => TeeBody::passthrough_with_notify(body, Arc::clone(on_done)),
                    None => TeeBody::passthrough(body),
                },
                None,
                None,
            )
        }
    };

    if let Err(err) =
        forward::rewrite_request(&mut parts, &st.config.upstream, st.config.preserve_host)
    {
        if let Some((req_rx, meta, slot)) = capture {
            if let Some(g) = guard.as_mut() {
                g.disarm();
            }
            spawn_assemble(&st, conn, seq, started, t0, meta, req_rx, None, slot);
        }
        return forward::plain_response(
            StatusCode::BAD_GATEWAY,
            format!("specwatch: upstream error: {err}"),
        )
        .map(Either::Right);
    }

    let upstream_req = Request::from_parts(parts, req_body);
    let req_fut = st.client.request(upstream_req);

    // Measure `--upstream-timeout` starting after the request body finishes uploading so slow
    // client uploads do not trigger false 504 timeouts.
    let timeout = st.config.upstream_timeout;
    let result = if let Some(on_done) = &req_done {
        tokio::select! {
            res = req_fut => Ok(res),
            () = async {
                on_done.wait().await;
                tokio::time::sleep(timeout).await;
            } => Err(()),
        }
    } else {
        tokio::time::timeout(timeout, req_fut).await.map_err(|_| ())
    };

    if req_done.as_ref().is_some_and(|state| state.read_failed()) && !matches!(&result, Ok(Ok(_))) {
        // No upstream response because the downstream upload failed. Let the reservation guard
        // account for this incomplete exchange without reporting an upstream contract failure.
        return forward::plain_response(
            StatusCode::BAD_REQUEST,
            "specwatch: failed to read request body".to_owned(),
        )
        .map(Either::Right);
    }

    let (status, detail) = match result {
        Ok(Ok(res)) => {
            let (mut res_parts, res_body) = res.into_parts();
            forward::strip_hop_by_hop(&mut res_parts.headers);
            let body = match capture {
                Some((req_rx, meta, slot)) => {
                    let (tee, res_rx) = TeeBody::new(res_body, st.config.limits.clone());
                    let res_meta = ResponseMeta {
                        status: res_parts.status,
                        headers: res_parts.headers.clone(),
                        body: res_rx,
                    };
                    if let Some(g) = guard.as_mut() {
                        g.disarm();
                    }
                    spawn_assemble(
                        &st,
                        conn,
                        seq,
                        started,
                        t0,
                        meta,
                        req_rx,
                        Some(res_meta),
                        slot,
                    );
                    tee
                }
                None => TeeBody::passthrough(res_body),
            };
            return Response::from_parts(res_parts, Either::Left(body));
        }
        Ok(Err(err)) => (StatusCode::BAD_GATEWAY, forward::error_chain(&err)),
        Err(()) => (
            StatusCode::GATEWAY_TIMEOUT,
            format!(
                "no response within --upstream-timeout ({}ms)",
                st.config.upstream_timeout.as_millis()
            ),
        ),
    };

    if let Some((req_rx, meta, slot)) = capture {
        if let Some(g) = guard.as_mut() {
            g.disarm();
        }
        spawn_assemble(&st, conn, seq, started, t0, meta, req_rx, None, slot);
    }
    forward::plain_response(status, format!("specwatch: upstream error: {detail}"))
        .map(Either::Right)
}

struct RequestMeta {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
}

struct ResponseMeta {
    status: StatusCode,
    headers: HeaderMap,
    body: oneshot::Receiver<CapturedPart>,
}

#[allow(clippy::too_many_arguments)]
fn spawn_assemble(
    st: &Arc<State>,
    conn: u64,
    seq: u64,
    started: SystemTime,
    t0: Instant,
    req: RequestMeta,
    req_body: Option<oneshot::Receiver<CapturedPart>>,
    res: Option<ResponseMeta>,
    slot: PendingSlot,
) {
    let pipeline = st.pipeline.clone();
    let cancel = st.cancel.clone();
    st.tracker.spawn(async move {
        let work = async {
            let item = assemble(conn, seq, started, t0, req, req_body, res, slot).await;
            pipeline.submit(item).await;
        };
        tokio::select! {
            biased;
            () = work => {}
            () = cancel.cancelled() => pipeline.record_dropped(),
        }
    });
}

/// Joins request/response capture results into an [`Exchange`] (runs off the response path).
#[allow(clippy::too_many_arguments)]
async fn assemble(
    conn: u64,
    seq: u64,
    started: SystemTime,
    t0: Instant,
    req: RequestMeta,
    req_body: Option<oneshot::Receiver<CapturedPart>>,
    res: Option<ResponseMeta>,
    slot: PendingSlot,
) -> WorkItem {
    let (req_captured, req_lease) = match req_body {
        Some(body) => body
            .await
            .unwrap_or_else(|_| CapturedPart::aborted())
            .into_body(),
        None => (CapturedBody::Empty, super::budget::BudgetLease::default()),
    };
    let (response, res_lease) = match res {
        Some(meta) => {
            let (body, lease) = meta
                .body
                .await
                .unwrap_or_else(|_| CapturedPart::aborted())
                .into_body();
            (
                Some(ResponseRecord {
                    status: meta.status.as_u16(),
                    headers: forward::header_list(&meta.headers),
                    body,
                    // The proxy records the bytes on the wire, still `Content-Encoding`d.
                    content_decoded: false,
                }),
                lease,
            )
        }
        None => (None, super::budget::BudgetLease::default()),
    };

    let path_and_query = req
        .uri
        .path_and_query()
        .map_or_else(|| "/".to_owned(), |pq| pq.as_str().to_owned());
    let exchange = Exchange {
        seq,
        origin: ExchangeOrigin::Proxy { conn },
        request: RequestRecord {
            method: req.method,
            raw_url: path_and_query.clone(),
            path_and_query,
            headers: forward::header_list(&req.headers),
            body: req_captured,
        },
        response,
        har_issues: Vec::new(),
    };

    let started_unix_ms = started
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    WorkItem::Exchange(Box::new(CapturedExchange {
        exchange,
        timing: HarEntryTiming {
            started_unix_ms,
            time_ms: t0.elapsed().as_secs_f64() * 1000.0,
        },
        leases: [req_lease, res_lease],
        slot,
    }))
}
