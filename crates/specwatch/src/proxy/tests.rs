//! In-process proxy integration tests against a local hyper upstream.
//!
//! Every listener binds `127.0.0.1:0`; synchronization uses channels and notifications instead of
//! fixed sleeps so the tests stay deterministic on all platforms.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body::{Body, Frame};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use specwatch_core::aggregate::Aggregate;
use specwatch_core::check::{CheckOptions, CheckOutcome, Engine, RuleId};
use specwatch_core::spec::{LoadOptions, Spec};
use specwatch_core::traffic::{CapturedBody, Exchange, TruncateReason};
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};

use super::budget::CaptureBudget;
use super::pipeline::{self, Checker, LiveMode, PipelineConfig, Workers};
use super::server::{self, DrainReport, ForwardConfig};
use super::tee::CaptureLimits;

const MIB: usize = 1024 * 1024;

// ---------------------------------------------------------------------------------------------
// Upstream test server
// ---------------------------------------------------------------------------------------------

/// Multi-frame body without a size hint: hyper frames it with `Transfer-Encoding: chunked`.
struct ChunkedBody(VecDeque<Bytes>);

impl Body for ChunkedBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(self.get_mut().0.pop_front().map(|b| Ok(Frame::data(b))))
    }
}

type UpBody = http_body_util::combinators::BoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

fn boxed<B>(body: B) -> UpBody
where
    B: Body<Data = Bytes> + Send + Sync + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    body.map_err(Into::into).boxed()
}

/// Deterministic pseudo-random payload so corruption anywhere is detected.
fn payload(len: usize) -> Bytes {
    let mut state = 0x9e37_79b9_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        })
        .collect::<Vec<u8>>()
        .into()
}

fn chunk(bytes: &Bytes, size: usize) -> ChunkedBody {
    ChunkedBody(
        bytes
            .chunks(size.max(1))
            .map(Bytes::copy_from_slice)
            .collect(),
    )
}

fn query_param(req: &Request<Incoming>, key: &str) -> Option<String> {
    req.uri().query().and_then(|q| {
        form_pairs(q)
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    })
}

fn form_pairs(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[derive(Default)]
struct UpstreamControl {
    /// Notified when `/v1/pets/1` is entered.
    arrived: Notify,
    /// `/v1/pets/1` waits for this before answering.
    release: Notify,
}

async fn upstream_handler(
    ctl: Arc<UpstreamControl>,
    req: Request<Incoming>,
) -> Result<Response<UpBody>, Infallible> {
    let path = req.uri().path().to_owned();
    let res = match (req.method().clone(), path.as_str()) {
        // Raw payload in Content-Length or chunked framing: `?size=N&mode=cl|chunked`.
        (Method::GET, "/v1/blob") => {
            let size: usize = query_param(&req, "size").unwrap().parse().unwrap();
            let body = payload(size);
            let mut res = if query_param(&req, "mode").as_deref() == Some("chunked") {
                Response::new(boxed(chunk(&body, 16 * 1024 + 7)))
            } else {
                Response::new(boxed(Full::new(body)))
            };
            res.headers_mut()
                .insert("content-type", "application/octet-stream".parse().unwrap());
            res
        }
        // Echoes the request body back (streamed, chunked).
        (Method::POST, "/v1/echo") => {
            let body = req.into_body().collect().await.unwrap().to_bytes();
            Response::new(boxed(chunk(&body, 64 * 1024)))
        }
        // Reports the headers seen by the upstream as `name: value` lines.
        (_, "/v1/headers") => {
            let mut lines: Vec<String> = req
                .headers()
                .iter()
                .map(|(k, v)| format!("{}: {}", k, v.to_str().unwrap_or("")))
                .collect();
            lines.sort();
            let mut res = Response::new(boxed(Full::new(Bytes::from(lines.join("\n")))));
            res.headers_mut()
                .insert("connection", "x-hop-resp".parse().unwrap());
            res.headers_mut().insert("x-hop-resp", "1".parse().unwrap());
            res.headers_mut()
                .insert("x-end-to-end", "1".parse().unwrap());
            res
        }
        // Large valid JSON list of pets: `?count=N`.
        (Method::GET, "/v1/pets") => {
            let count: usize = query_param(&req, "count").map_or(1, |c| c.parse().unwrap());
            let items: Vec<String> = (0..count)
                .map(|i| format!(r#"{{"id":{i},"name":"pet-{i}"}}"#))
                .collect();
            let mut res = Response::new(boxed(Full::new(Bytes::from(format!(
                "[{}]",
                items.join(",")
            )))));
            res.headers_mut()
                .insert("content-type", "application/json".parse().unwrap());
            res
        }
        // Waits for the test to release it (in-flight shutdown test).
        (Method::GET, "/v1/pets/1") => {
            ctl.arrived.notify_one();
            ctl.release.notified().await;
            let mut res = Response::new(boxed(Full::new(Bytes::from_static(
                br#"{"id":1,"name":"rex"}"#,
            ))));
            res.headers_mut()
                .insert("content-type", "application/json".parse().unwrap());
            res
        }
        // Never answers (504 test).
        (_, "/v1/hang") => std::future::pending().await,
        _ => {
            let mut res = Response::new(boxed(Full::new(Bytes::from_static(b"not found"))));
            *res.status_mut() = StatusCode::NOT_FOUND;
            res
        }
    };
    Ok(res)
}

async fn start_upstream() -> (SocketAddr, Arc<UpstreamControl>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ctl = Arc::new(UpstreamControl::default());
    let ctl_accept = Arc::clone(&ctl);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let ctl = Arc::clone(&ctl_accept);
            tokio::spawn(async move {
                let svc = service_fn(move |req| upstream_handler(Arc::clone(&ctl), req));
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (addr, ctl)
}

// ---------------------------------------------------------------------------------------------
// Proxy harness
// ---------------------------------------------------------------------------------------------

struct ProxyOptions {
    upstream_timeout: Duration,
    drain_timeout: Duration,
    max_body_size: u64,
    capture_budget: u64,
    workers: usize,
    queue_capacity: usize,
    max_pending: usize,
    preserve_host: bool,
}

impl Default for ProxyOptions {
    fn default() -> Self {
        Self {
            upstream_timeout: Duration::from_secs(30),
            drain_timeout: Duration::from_secs(30),
            max_body_size: 1024 * 1024,
            capture_budget: 256 * 1024 * 1024,
            workers: 2,
            queue_capacity: 64,
            max_pending: 1024,
            preserve_host: false,
        }
    }
}

struct RunningProxy {
    addr: SocketAddr,
    shutdown: oneshot::Sender<()>,
    serve: tokio::task::JoinHandle<DrainReport>,
    workers: Workers,
}

impl RunningProxy {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    async fn finish(self) -> (DrainReport, Aggregate) {
        let _ = self.shutdown.send(());
        let drain = self.serve.await.unwrap();
        let result = tokio::task::spawn_blocking(move || self.workers.join())
            .await
            .unwrap();
        (drain, result.aggregate)
    }
}

fn petstore_engine(max_body_size: u64) -> Engine {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/petstore-3.1.yaml");
    let spec = Spec::load_file(&path, &LoadOptions::default()).unwrap();
    Engine::new(
        Arc::new(spec),
        CheckOptions {
            max_body_size,
            ..CheckOptions::default()
        },
    )
}

fn engine_checker(max_body_size: u64) -> Checker {
    let engine = petstore_engine(max_body_size);
    Arc::new(move |ex: &Exchange| engine.check(ex))
}

async fn start_proxy(upstream: SocketAddr, opts: ProxyOptions, checker: Checker) -> RunningProxy {
    let (handle, workers) = pipeline::start(
        PipelineConfig {
            workers: opts.workers,
            queue_capacity: opts.queue_capacity,
            max_pending: opts.max_pending,
            live: LiveMode::Off,
            har: None,
            infer: false,
        },
        checker,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let config = ForwardConfig {
        upstream: upstream.to_string().parse().unwrap(),
        preserve_host: opts.preserve_host,
        upstream_timeout: opts.upstream_timeout,
        limits: CaptureLimits {
            max_body_size: opts.max_body_size,
            budget: CaptureBudget::new(opts.capture_budget),
        },
    };
    let serve = tokio::spawn(server::serve(
        listener,
        config,
        handle,
        async {
            let _ = shutdown_rx.await;
        },
        opts.drain_timeout,
    ));
    RunningProxy {
        addr,
        shutdown: shutdown_tx,
        serve,
        workers,
    }
}

// ---------------------------------------------------------------------------------------------
// Client helpers
// ---------------------------------------------------------------------------------------------

struct Fetched {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

fn client() -> Client<HttpConnector, Full<Bytes>> {
    Client::builder(TokioExecutor::new()).build(HttpConnector::new())
}

async fn fetch(
    client: &Client<HttpConnector, Full<Bytes>>,
    method: Method,
    url: &str,
    headers: &[(&str, &str)],
    body: Bytes,
) -> Fetched {
    let mut builder = Request::builder().method(method).uri(url);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let res = client
        .request(builder.body(Full::new(body)).unwrap())
        .await
        .unwrap();
    let (parts, body) = res.into_parts();
    Fetched {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_bytes(),
    }
}

async fn get(url: &str) -> Fetched {
    fetch(&client(), Method::GET, url, &[], Bytes::new()).await
}

fn findings_of(aggregate: &Aggregate, rule: RuleId) -> usize {
    aggregate.findings.iter().filter(|f| f.rule == rule).count()
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxied_bodies_and_framing_match_direct_for_content_length_and_chunked() {
    let (upstream, _) = start_upstream().await;
    let proxy = start_proxy(
        upstream,
        ProxyOptions::default(),
        engine_checker(MIB as u64),
    )
    .await;

    for mode in ["cl", "chunked"] {
        for size in [0usize, 1, 4096, 10 * MIB] {
            let path = format!("/v1/blob?size={size}&mode={mode}");
            let direct = get(&format!("http://{upstream}{path}")).await;
            let proxied = get(&proxy.url(&path)).await;
            assert_eq!(direct.status, StatusCode::OK);
            assert_eq!(proxied.status, direct.status, "{mode}/{size}");
            assert_eq!(proxied.body.len(), size, "{mode}/{size}");
            assert!(
                proxied.body == direct.body,
                "body mismatch for {mode}/{size}"
            );
            assert_eq!(
                proxied.headers.get("content-length"),
                direct.headers.get("content-length"),
                "content-length framing for {mode}/{size}"
            );
            assert_eq!(
                proxied.headers.get("transfer-encoding"),
                direct.headers.get("transfer-encoding"),
                "transfer-encoding framing for {mode}/{size}"
            );
        }
    }
    let cl = get(&proxy.url("/v1/blob?size=10&mode=cl")).await;
    assert_eq!(cl.headers["content-length"], "10");
    let chunked = get(&proxy.url("/v1/blob?size=10&mode=chunked")).await;
    assert_eq!(chunked.headers["transfer-encoding"], "chunked");

    // 10 MiB request body (Content-Length) echoed back through the proxy.
    let upload = payload(10 * MIB);
    let echoed = fetch(
        &client(),
        Method::POST,
        &proxy.url("/v1/echo"),
        &[("content-type", "application/octet-stream")],
        upload.clone(),
    )
    .await;
    assert!(echoed.body == upload, "echoed request body mismatch");

    let (_, aggregate) = proxy.finish().await;
    // 8 blob GETs + 2 framing checks + 1 echo; nothing dropped.
    assert_eq!(aggregate.stats.exchanges_total, 11);
    assert_eq!(aggregate.stats.dropped, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verification_distinguishes_bodyless_requests_from_streamed_uploads() {
    let (upstream, _) = start_upstream().await;
    let (tx, rx) = std::sync::mpsc::channel();
    let check = engine_checker(MIB as u64);
    let proxy = start_proxy(
        upstream,
        ProxyOptions::default(),
        Arc::new(move |exchange| {
            tx.send((
                exchange.request.method.clone(),
                exchange.request.body.clone(),
            ))
            .unwrap();
            check(exchange)
        }),
    )
    .await;

    let http = client();
    let first = fetch(
        &http,
        Method::GET,
        &proxy.url("/v1/pets"),
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(first.status, StatusCode::OK);
    let payload = Bytes::from_static(b"body through the proxy");
    let posted = fetch(
        &http,
        Method::POST,
        &proxy.url("/v1/echo"),
        &[("content-type", "application/octet-stream")],
        payload.clone(),
    )
    .await;
    assert_eq!(posted.body, payload);

    let (_, aggregate) = proxy.finish().await;
    assert_eq!(aggregate.stats.exchanges_total, 2);
    assert_eq!(aggregate.stats.dropped, 0);
    let bodies: std::collections::HashMap<_, _> = rx.try_iter().collect();
    assert_eq!(bodies[&Method::GET], CapturedBody::Empty);
    assert_eq!(bodies[&Method::POST], CapturedBody::Complete(payload));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upstream_down_yields_502_and_upstream_error_finding() {
    // Reserve a port, then close it so connections are refused.
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let proxy = start_proxy(dead, ProxyOptions::default(), engine_checker(MIB as u64)).await;
    let res = get(&proxy.url("/v1/pets")).await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
    assert!(res.body.starts_with(b"specwatch: upstream error:"));
    let unknown = get(&proxy.url("/not-in-spec")).await;
    assert_eq!(unknown.status, StatusCode::BAD_GATEWAY);
    let (_, aggregate) = proxy.finish().await;
    assert_eq!(findings_of(&aggregate, RuleId::ProxyUpstreamError), 2);
    assert_eq!(findings_of(&aggregate, RuleId::RouteUndocumentedPath), 0);
    assert!(aggregate.coverage.operations.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upstream_timeout_yields_504() {
    let (upstream, _) = start_upstream().await;
    let proxy = start_proxy(
        upstream,
        ProxyOptions {
            upstream_timeout: Duration::from_millis(200),
            ..ProxyOptions::default()
        },
        engine_checker(MIB as u64),
    )
    .await;
    let res = get(&proxy.url("/v1/hang")).await;
    assert_eq!(res.status, StatusCode::GATEWAY_TIMEOUT);
    assert!(res.body.starts_with(b"specwatch: upstream error:"));
    let (_, aggregate) = proxy.finish().await;
    assert_eq!(aggregate.stats.exchanges_total, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exhausted_budget_and_size_limit_truncate_capture_but_not_the_response() {
    let (upstream, _) = start_upstream().await;

    // Budget: 4 KiB total, body ~40 KiB.
    let proxy = start_proxy(
        upstream,
        ProxyOptions {
            capture_budget: 4 * 1024,
            ..ProxyOptions::default()
        },
        engine_checker(MIB as u64),
    )
    .await;
    let direct = get(&format!("http://{upstream}/v1/pets?count=2000")).await;
    let proxied = get(&proxy.url("/v1/pets?count=2000")).await;
    assert_eq!(proxied.status, StatusCode::OK);
    assert!(proxied.body == direct.body);
    let (_, aggregate) = proxy.finish().await;
    assert_eq!(aggregate.stats.truncated_bodies, 1);
    let truncated: Vec<_> = aggregate
        .findings
        .iter()
        .filter(|f| f.rule == RuleId::BodyTruncated)
        .collect();
    assert_eq!(truncated.len(), 1);
    assert_eq!(
        truncated[0].details["reason"],
        TruncateReason::BudgetExhausted.as_str()
    );

    // Size limit: 1 KiB per body.
    let proxy = start_proxy(
        upstream,
        ProxyOptions {
            max_body_size: 1024,
            ..ProxyOptions::default()
        },
        engine_checker(1024),
    )
    .await;
    let proxied = get(&proxy.url("/v1/pets?count=2000")).await;
    assert!(proxied.body == direct.body);
    let (_, aggregate) = proxy.finish().await;
    assert_eq!(aggregate.stats.truncated_bodies, 1);
    let reason = &aggregate
        .findings
        .iter()
        .find(|f| f.rule == RuleId::BodyTruncated)
        .unwrap()
        .details["reason"];
    assert_eq!(reason, TruncateReason::SizeLimit.as_str());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saturated_workers_and_full_queue_drop_exchanges_without_failing_clients() {
    let (upstream, _) = start_upstream().await;
    // The checker blocks until the test releases it, simulating a stalled verification worker.
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Mutex::new(release_rx);
    let engine = petstore_engine(MIB as u64);
    let checker: Checker = Arc::new(move |ex: &Exchange| -> CheckOutcome {
        let _ = release_rx.lock().unwrap().recv();
        engine.check(ex)
    });
    let proxy = start_proxy(
        upstream,
        ProxyOptions {
            workers: 1,
            queue_capacity: 1,
            max_pending: 3,
            ..ProxyOptions::default()
        },
        checker,
    )
    .await;

    // 1 exchange is stuck in the worker, 1 sits in the queue, 1 waits in its assemble task
    // (queue full), and the remaining 2 exceed --max-pending and are dropped.
    let direct = get(&format!("http://{upstream}/v1/pets?count=3")).await;
    for _ in 0..5 {
        let res =
            tokio::time::timeout(Duration::from_secs(10), get(&proxy.url("/v1/pets?count=3")))
                .await
                .expect("client response must not wait for verification");
        assert_eq!(res.status, StatusCode::OK);
        assert!(res.body == direct.body);
    }
    drop(release_tx); // unblock the worker
    let (_, aggregate) = proxy.finish().await;
    assert_eq!(aggregate.stats.exchanges_total, 3);
    assert_eq!(aggregate.stats.dropped, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_with_in_flight_requests_keeps_their_results() {
    let (upstream, ctl) = start_upstream().await;
    let proxy = start_proxy(
        upstream,
        ProxyOptions::default(),
        engine_checker(MIB as u64),
    )
    .await;

    let url = proxy.url("/v1/pets/1");
    let in_flight = tokio::spawn(async move { get(&url).await });
    ctl.arrived.notified().await;

    // Begin shutdown while the request is still waiting on the upstream.
    let _ = proxy.shutdown.send(());
    ctl.release.notify_one();

    let res = in_flight.await.unwrap();
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(&res.body[..], br#"{"id":1,"name":"rex"}"#);

    let drain = proxy.serve.await.unwrap();
    assert!(!drain.connections_forced);
    assert!(!drain.assemble_cancelled);
    let workers = proxy.workers;
    let aggregate = tokio::task::spawn_blocking(move || workers.join())
        .await
        .unwrap()
        .aggregate;
    assert_eq!(aggregate.stats.exchanges_total, 1);
    assert_eq!(aggregate.stats.exchanges_checked, 1);
    assert_eq!(aggregate.stats.truncated_bodies, 0);
    assert!(aggregate.findings.is_empty(), "{:?}", aggregate.findings);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rewrites_host_strips_hop_by_hop_and_rejects_upgrades() {
    let (upstream, _) = start_upstream().await;
    let proxy = start_proxy(
        upstream,
        ProxyOptions::default(),
        engine_checker(MIB as u64),
    )
    .await;
    let c = client();
    let res = fetch(
        &c,
        Method::GET,
        &proxy.url("/v1/headers"),
        &[
            ("connection", "x-hop-req"),
            ("x-hop-req", "1"),
            ("x-end-to-end", "1"),
        ],
        Bytes::new(),
    )
    .await;
    let seen = String::from_utf8(res.body.to_vec()).unwrap();
    assert!(seen.contains(&format!("host: {upstream}")), "{seen}");
    assert!(!seen.contains("x-hop-req"), "{seen}");
    assert!(seen.contains("x-end-to-end: 1"), "{seen}");
    assert!(!res.headers.contains_key("x-hop-resp"));
    assert_eq!(res.headers["x-end-to-end"], "1");

    let upgrade = fetch(
        &c,
        Method::GET,
        &proxy.url("/v1/ws"),
        &[("connection", "upgrade"), ("upgrade", "websocket")],
        Bytes::new(),
    )
    .await;
    assert_eq!(upgrade.status, StatusCode::NOT_IMPLEMENTED);
    let (_, aggregate) = proxy.finish().await;
    assert_eq!(findings_of(&aggregate, RuleId::SpecUnsupported), 1);

    let proxy = start_proxy(
        upstream,
        ProxyOptions {
            preserve_host: true,
            ..ProxyOptions::default()
        },
        engine_checker(MIB as u64),
    )
    .await;
    let res = fetch(
        &client(),
        Method::GET,
        &proxy.url("/v1/headers"),
        &[("host", "api.example.test")],
        Bytes::new(),
    )
    .await;
    let seen = String::from_utf8(res.body.to_vec()).unwrap();
    assert!(seen.contains("host: api.example.test"), "{seen}");
    proxy.finish().await;
}
