//! Verification pipeline: bounded `flume` queue feeding dedicated verification OS threads.
//!
//! ```text
//! assemble task --send_async--> flume::bounded(queue_capacity) --> worker thread × N
//!                                                                 catch_unwind(check)
//!                                                                 Aggregate::absorb
//!                                                                 ShapeStore::observe (--patch-out)
//!                                                                 live printer / bounded HAR sink
//! ```
//!
//! Workers are plain OS threads (not tokio workers), so CPU-bound validation never competes with
//! the I/O runtime. `--max-pending` bounds the number of exchanges between capture start and
//! verification end; beyond it new exchanges are forwarded without capture and counted as
//! `dropped` instead of waiting (P1).

use std::io::{self, BufWriter, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use serde_json::Map;
use specwatch_core::aggregate::Aggregate;
use specwatch_core::check::{
    CheckOutcome, ExchangeRef, Finding, FindingLocation, MessagePart, RuleId, Severity,
    compute_fingerprint,
};
use specwatch_core::infer::ShapeStore;
use specwatch_core::traffic::{Exchange, ExchangeOrigin, HarEntryTiming, HarWriter};

use super::budget::BudgetLease;

/// Verification function run on worker threads (`Engine::check` in production).
pub type Checker = Arc<dyn Fn(&Exchange) -> CheckOutcome + Send + Sync>;

/// `--live` output mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveMode {
    /// Print only error/warning findings.
    Violations,
    /// Print every exchange and all findings.
    All,
    /// Print nothing.
    Off,
}

/// Pipeline sizing and side outputs.
pub struct PipelineConfig {
    pub workers: usize,
    pub queue_capacity: usize,
    pub max_pending: usize,
    pub live: LiveMode,
    /// Optional HAR sink (`--har-out`), written on its own thread.
    pub har: Option<HarSink>,
    /// Fold observed 2xx JSON response bodies into a per-worker [`ShapeStore`] (`--patch-out`).
    pub infer: bool,
}

/// HAR output destination.
pub struct HarSink {
    pub writer: HarWriter<BufWriter<std::fs::File>>,
}

/// Exchange plus the resources it holds until verification is done.
pub struct CapturedExchange {
    pub exchange: Exchange,
    pub timing: HarEntryTiming,
    /// Capture budget held by the request and response bodies.
    pub leases: [BudgetLease; 2],
    /// `--max-pending` slot released once the worker finishes with this exchange.
    pub slot: PendingSlot,
}

/// Unit of work sent to verification threads.
pub enum WorkItem {
    Exchange(Box<CapturedExchange>),
    /// Request the proxy refused as unsupported (e.g. `Upgrade` / `CONNECT` → 501).
    Unsupported {
        seq: u64,
        conn: u64,
        method: String,
        url: String,
        status: u16,
        message: String,
    },
}

#[derive(Debug)]
struct Shared {
    pending: AtomicUsize,
    dropped: AtomicU64,
    har_dropped: AtomicU64,
    max_pending: usize,
}

/// RAII `--max-pending` slot.
#[derive(Debug)]
pub struct PendingSlot {
    shared: Arc<Shared>,
}

impl Drop for PendingSlot {
    fn drop(&mut self) {
        self.shared.pending.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Cloneable producer side of the pipeline used by the proxy service.
#[derive(Clone)]
pub struct PipelineHandle {
    tx: flume::Sender<WorkItem>,
    shared: Arc<Shared>,
}

impl PipelineHandle {
    /// Reserves a pending slot without waiting; `None` means the exchange must be dropped.
    pub fn try_reserve(&self) -> Option<PendingSlot> {
        let mut current = self.shared.pending.load(Ordering::Acquire);
        loop {
            if current >= self.shared.max_pending {
                return None;
            }
            match self.shared.pending.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(PendingSlot {
                        shared: Arc::clone(&self.shared),
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    /// Counts one exchange that will not be verified.
    pub fn record_dropped(&self) {
        self.shared.dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// Enqueues work, waiting for queue capacity. Must only be called off the response path
    /// (from `assemble` tasks).
    pub async fn submit(&self, item: WorkItem) {
        if self.tx.send_async(item).await.is_err() {
            self.record_dropped();
        }
    }

    /// Enqueues work without waiting; counts it as dropped when the queue is full.
    pub fn try_submit(&self, item: WorkItem) {
        if self.tx.try_send(item).is_err() {
            self.record_dropped();
        }
    }
}

/// Final pipeline output after all producers are gone.
pub struct PipelineResult {
    pub aggregate: Aggregate,
    /// Merged response shapes (empty unless [`PipelineConfig::infer`] was set).
    pub shapes: ShapeStore,
    /// `Some(Err)` when HAR writing failed.
    pub har: Option<io::Result<u64>>,
    /// Number of HAR entries dropped when the bounded `--har-out` channel was full.
    pub har_dropped: u64,
}

/// Consumer side: verification threads and the optional HAR thread.
pub struct Workers {
    threads: Vec<JoinHandle<(Aggregate, ShapeStore)>>,
    har_thread: Option<JoinHandle<io::Result<u64>>>,
    shared: Arc<Shared>,
}

/// Starts the verification threads and returns the producer handle.
///
/// # Errors
///
/// Returns an error if an OS thread cannot be spawned.
pub fn start(config: PipelineConfig, checker: Checker) -> io::Result<(PipelineHandle, Workers)> {
    let queue_cap = config.queue_capacity.max(1);
    let (tx, rx) = flume::bounded::<WorkItem>(queue_cap);
    let shared = Arc::new(Shared {
        pending: AtomicUsize::new(0),
        dropped: AtomicU64::new(0),
        har_dropped: AtomicU64::new(0),
        max_pending: config.max_pending.max(1),
    });

    let (har_tx, har_thread) = match config.har {
        Some(sink) => {
            // Bounded channel prevents unbounded memory growth when disk I/O lags (P1).
            let (har_tx, har_rx) = mpsc::sync_channel::<(Exchange, HarEntryTiming)>(queue_cap);
            let handle = thread::Builder::new()
                .name("specwatch-har".to_owned())
                .spawn(move || run_har_writer(sink, &har_rx))?;
            (Some(har_tx), Some(handle))
        }
        None => (None, None),
    };

    let mut threads = Vec::with_capacity(config.workers.max(1));
    for idx in 0..config.workers.max(1) {
        let rx = rx.clone();
        let checker = Arc::clone(&checker);
        let har_tx = har_tx.clone();
        let shared = Arc::clone(&shared);
        let live = config.live;
        let infer = config.infer;
        threads.push(
            thread::Builder::new()
                .name(format!("specwatch-verify-{idx}"))
                .spawn(move || run_worker(&rx, &checker, har_tx.as_ref(), &shared, live, infer))?,
        );
    }

    Ok((
        PipelineHandle {
            tx,
            shared: Arc::clone(&shared),
        },
        Workers {
            threads,
            har_thread,
            shared,
        },
    ))
}

impl Workers {
    /// Waits for the queue to close (all [`PipelineHandle`]s dropped), joins every thread, and
    /// merges the per-thread aggregates.
    pub fn join(self) -> PipelineResult {
        let mut aggregate = Aggregate::new();
        let mut shapes = ShapeStore::new();
        for handle in self.threads {
            match handle.join() {
                Ok((local, local_shapes)) => {
                    aggregate.merge(local);
                    shapes.merge(local_shapes);
                }
                Err(_) => tracing::error!("verification thread terminated unexpectedly"),
            }
        }
        aggregate.record_dropped(self.shared.dropped.load(Ordering::Relaxed));
        let har_dropped = self.shared.har_dropped.load(Ordering::Relaxed);
        let har = self.har_thread.map(|h| {
            h.join()
                .unwrap_or_else(|_| Err(io::Error::other("HAR writer thread panicked")))
        });
        PipelineResult {
            aggregate,
            shapes,
            har,
            har_dropped,
        }
    }
}

fn run_worker(
    rx: &flume::Receiver<WorkItem>,
    checker: &Checker,
    har_tx: Option<&mpsc::SyncSender<(Exchange, HarEntryTiming)>>,
    shared: &Shared,
    live: LiveMode,
    infer: bool,
) -> (Aggregate, ShapeStore) {
    let mut aggregate = Aggregate::new();
    let mut shapes = ShapeStore::new();
    while let Ok(item) = rx.recv() {
        match item {
            WorkItem::Exchange(captured) => {
                let CapturedExchange {
                    exchange,
                    timing,
                    leases,
                    slot,
                } = *captured;
                let outcome = catch_unwind(AssertUnwindSafe(|| checker(&exchange)))
                    .unwrap_or_else(|payload| internal_error_outcome(&exchange, &payload));
                print_live(live, &exchange, &outcome);
                if infer && let Some(obs) = &outcome.observed_response_json {
                    shapes.record(obs);
                }
                aggregate.absorb(outcome, false);
                if let Some(har_tx) = har_tx
                    && har_tx.try_send((exchange, timing)).is_err()
                {
                    shared.har_dropped.fetch_add(1, Ordering::Relaxed);
                }
                drop(leases);
                drop(slot);
            }
            WorkItem::Unsupported {
                seq,
                conn,
                method,
                url,
                status,
                message,
            } => {
                let location = route_location();
                let fingerprint =
                    compute_fingerprint(RuleId::SpecUnsupported, &method, "", &location);
                let finding = Finding {
                    rule: RuleId::SpecUnsupported,
                    severity: Severity::Warning,
                    message,
                    fingerprint,
                    exchange: ExchangeRef {
                        seq,
                        method,
                        url,
                        status: Some(status),
                        origin: ExchangeOrigin::Proxy { conn },
                    },
                    operation: None,
                    location,
                    details: Map::new(),
                };
                if live != LiveMode::Off {
                    eprintln!("{}", live_finding_line(&finding));
                }
                aggregate.findings.push(finding);
            }
        }
    }
    (aggregate, shapes)
}

fn route_location() -> FindingLocation {
    FindingLocation {
        part: MessagePart::Route,
        instance_pointer: None,
        spec_pointer: None,
        spec_line: None,
        spec_column: None,
    }
}

/// Converts a caught verification panic into an `SW-INTERNAL` finding.
fn internal_error_outcome(ex: &Exchange, payload: &(dyn std::any::Any + Send)) -> CheckOutcome {
    let detail = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic payload".to_owned());
    let location = route_location();
    let method = ex.request.method.as_str().to_owned();
    let fingerprint = compute_fingerprint(RuleId::Internal, &method, "", &location);
    CheckOutcome {
        seq: ex.seq,
        skipped: false,
        truncated_bodies: 0,
        matched_operation: None,
        matched_status_key: None,
        undocumented_status: None,
        findings: vec![Finding {
            rule: RuleId::Internal,
            severity: Severity::Error,
            message: format!("internal error while verifying exchange: {detail}"),
            fingerprint,
            exchange: ExchangeRef {
                seq: ex.seq,
                method,
                url: ex.request.raw_url.clone(),
                status: ex.response.as_ref().map(|r| r.status),
                origin: ex.origin,
            },
            operation: None,
            location,
            details: Map::new(),
        }],
        observed_response_json: None,
    }
}

fn print_live(mode: LiveMode, ex: &Exchange, outcome: &CheckOutcome) {
    if mode == LiveMode::Off {
        return;
    }
    let stderr = io::stderr();
    let mut out = stderr.lock();
    if mode == LiveMode::All {
        let status = ex
            .response
            .as_ref()
            .map_or_else(|| "upstream-error".to_owned(), |r| r.status.to_string());
        let _ = writeln!(
            out,
            "specwatch: #{} {} {} -> {} ({} finding(s))",
            ex.seq,
            ex.request.method,
            ex.request.raw_url,
            status,
            outcome.findings.len()
        );
    }
    for finding in &outcome.findings {
        if mode == LiveMode::All || finding.severity >= Severity::Warning {
            let _ = writeln!(out, "{}", live_finding_line(finding));
        }
    }
}

fn live_finding_line(finding: &Finding) -> String {
    format!(
        "specwatch: #{} {} {} [{}] {}: {}",
        finding.exchange.seq,
        finding.exchange.method,
        finding.exchange.url,
        finding.severity.as_str(),
        finding.rule.meta().code,
        finding.message
    )
}

fn run_har_writer(
    mut sink: HarSink,
    rx: &mpsc::Receiver<(Exchange, HarEntryTiming)>,
) -> io::Result<u64> {
    let mut first_error: Option<io::Error> = None;
    while let Ok((exchange, timing)) = rx.recv() {
        if first_error.is_none()
            && let Err(err) = sink
                .writer
                .write_entry(&exchange, timing)
                .and_then(|()| sink.writer.flush())
        {
            first_error = Some(err);
        }
    }
    let entries = sink.writer.entries();
    let finished = sink.writer.finish();
    match (first_error, finished) {
        (Some(err), _) | (None, Err(err)) => Err(err),
        (None, Ok(_)) => Ok(entries),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bytes::Bytes;
    use http::Method;
    use specwatch_core::traffic::{CapturedBody, RequestRecord};

    use super::*;

    fn exchange(seq: u64) -> Exchange {
        Exchange {
            seq,
            origin: ExchangeOrigin::Proxy { conn: 0 },
            request: RequestRecord {
                method: Method::GET,
                raw_url: "/x".to_owned(),
                path_and_query: "/x".to_owned(),
                headers: Vec::new(),
                body: CapturedBody::Complete(Bytes::from_static(b"{}")),
            },
            response: None,
            har_issues: Vec::new(),
        }
    }

    fn captured(handle: &PipelineHandle, seq: u64) -> WorkItem {
        WorkItem::Exchange(Box::new(CapturedExchange {
            exchange: exchange(seq),
            timing: HarEntryTiming {
                started_unix_ms: 0,
                time_ms: 0.0,
            },
            leases: [BudgetLease::default(), BudgetLease::default()],
            slot: handle.try_reserve().expect("slot"),
        }))
    }

    fn empty_outcome(ex: &Exchange) -> CheckOutcome {
        CheckOutcome {
            seq: ex.seq,
            skipped: false,
            truncated_bodies: 0,
            matched_operation: None,
            matched_status_key: None,
            undocumented_status: None,
            findings: Vec::new(),
            observed_response_json: None,
        }
    }

    #[test]
    fn worker_panics_become_internal_findings_and_all_threads_merge() {
        let checker: Checker = Arc::new(|ex: &Exchange| {
            assert!(ex.seq != 1, "boom on seq 1");
            empty_outcome(ex)
        });
        let (handle, workers) = start(
            PipelineConfig {
                workers: 3,
                queue_capacity: 2,
                max_pending: 16,
                live: LiveMode::Off,
                har: None,
                infer: false,
            },
            checker,
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            for seq in 0..5 {
                handle.submit(captured(&handle, seq)).await;
            }
        });
        drop(handle);
        let result = workers.join();
        assert_eq!(result.aggregate.stats.exchanges_total, 5);
        assert_eq!(result.aggregate.findings.len(), 1);
        assert_eq!(result.aggregate.findings[0].rule, RuleId::Internal);
        assert_eq!(result.aggregate.findings[0].exchange.seq, 1);
    }

    #[test]
    fn max_pending_rejects_without_waiting_and_counts_drops() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        let checker: Checker = Arc::new(move |ex: &Exchange| {
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30));
            empty_outcome(ex)
        });
        let (handle, workers) = start(
            PipelineConfig {
                workers: 1,
                queue_capacity: 1,
                max_pending: 1,
                live: LiveMode::Off,
                har: None,
                infer: false,
            },
            checker,
        )
        .unwrap();
        let first = captured(&handle, 0);
        assert!(handle.try_reserve().is_none(), "max_pending=1 must be full");
        handle.record_dropped();
        handle.try_submit(first);
        release_tx.send(()).unwrap();
        drop(handle);
        let result = workers.join();
        assert_eq!(result.aggregate.stats.exchanges_total, 1);
        assert_eq!(result.aggregate.stats.dropped, 1);
    }
}
