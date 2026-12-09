//! `specwatch proxy` subcommand: run the verification proxy, then report exactly like `verify`.

use std::fs::File;
use std::io::{self, BufWriter};
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use http::uri::Authority;
use specwatch_core::aggregate::FinishOptions;
use specwatch_core::check::{CheckOptions, Engine};
use specwatch_core::infer::{DriftOptions, diff, raw_document};
use specwatch_core::report::{FailOnLevel, InputKind, ReportResult};
use specwatch_core::traffic::{DEFAULT_REDACTED_HEADERS, Exchange, HarWriter};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::cli::{LiveArg, PatchFormat, ProxyArgs, ProxyPatchFormat};
use crate::cmd::patch::{display_name, render, report_skipped, write_atomic};
use crate::cmd::paths::validate_paths;
use crate::cmd::verify::{load_spec, write_file_report, write_stdout_report};
use crate::exit::ExitStatus;
use crate::proxy::budget::CaptureBudget;
use crate::proxy::exec::{self, ChildProcess, ChildSpec};
use crate::proxy::pipeline::{self, Checker, HarSink, LiveMode, PipelineConfig, PipelineHandle};
use crate::proxy::server::{self, ForwardConfig};
use crate::proxy::shutdown::{self, ShutdownReason};
use crate::proxy::tee::CaptureLimits;
use crate::term::resolve_color_choice;

/// Default environment variable receiving the proxy URL for `-- <CMD>`.
const DEFAULT_EXPORT_ENV: &str = "SPECWATCH_PROXY_URL";

/// Runs `specwatch proxy`.
pub fn run(args: ProxyArgs) -> ExitStatus {
    let parsed = args
        .upstream_authority()
        .and_then(|upstream| Ok((upstream, args.listen_addr()?)));
    let (upstream, listen) = match parsed {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitStatus::Usage;
        }
    };
    if let Err(msg) = validate_output_paths(&args) {
        eprintln!("error: {msg}");
        return ExitStatus::Usage;
    }

    let common = &args.common;
    let color = resolve_color_choice(common.color);

    let spec = match load_spec(common, color) {
        Ok(spec) => spec,
        Err(status) => return status,
    };

    let har = match open_har_sink(&args, &upstream) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("output error: failed to create `--har-out` file: {err}");
            return ExitStatus::Input;
        }
    };

    let engine = Engine::new(
        Arc::clone(&spec),
        CheckOptions {
            skip_paths: common.skip_paths.clone(),
            max_body_size: common.max_body_size,
            max_errors_per_body: common.max_errors_per_body,
            downgrade_negative_tests: true,
        },
    );
    let checker: Checker = Arc::new(move |ex: &Exchange| engine.check(ex));
    let (pipeline, workers) = match pipeline::start(
        PipelineConfig {
            workers: args.workers.unwrap_or_else(default_workers),
            queue_capacity: args.queue_capacity,
            max_pending: args.max_pending,
            live: match args.live {
                LiveArg::Violations => LiveMode::Violations,
                LiveArg::All => LiveMode::All,
                LiveArg::Off => LiveMode::Off,
            },
            har,
            infer: args.patch_out.is_some(),
        },
        checker,
    ) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("error: failed to start verification threads: {err}");
            return ExitStatus::Input;
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("specwatch-io")
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to start async runtime: {err}");
            return ExitStatus::Input;
        }
    };

    let session = runtime.block_on(run_session(&args, upstream, listen, pipeline));
    // Dropping the runtime drops every remaining task (and with it every queue sender), so the
    // verification threads observe a closed queue after draining it (shutdown steps 4–5).
    runtime.shutdown_timeout(Duration::from_secs(1));
    let result = workers.join();

    if result.har_dropped > 0 && !common.quiet {
        eprintln!(
            "specwatch: warning: dropped {} HAR entry/entries because `--har-out` writer could not keep up",
            result.har_dropped
        );
    }

    let session = match session {
        Ok(s) => s,
        Err(status) => return status,
    };

    let child_exit_code = match session {
        ShutdownReason::ChildExited(code) => Some(code),
        ShutdownReason::Signal | ShutdownReason::MaxDuration => None,
    };

    // `--patch-out`: infer drift from the merged shapes before the report is finalized so the
    // JSON report can embed it as `patch`.
    let mut patch_status = ExitStatus::Ok;
    let mut report_patch = None;
    if let Some(path) = &args.patch_out {
        match raw_document(&spec) {
            Ok(raw) => {
                let drift = diff(&spec, &raw, &result.shapes, &DriftOptions::default());
                if !common.quiet {
                    report_skipped(&drift);
                }
                let format = match args.patch_format {
                    Some(ProxyPatchFormat::JsonPatch) => PatchFormat::JsonPatch,
                    Some(ProxyPatchFormat::Diff) => PatchFormat::Diff,
                    None if path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("json")) =>
                    {
                        PatchFormat::JsonPatch
                    }
                    None => PatchFormat::Diff,
                };
                let text = render(&spec, &raw, &drift.ops, format, &display_name(&common.spec));
                if let Err(err) = write_atomic(path, &text) {
                    eprintln!(
                        "output error: failed to write `--patch-out` file `{}`: {err}",
                        path.display()
                    );
                    patch_status = ExitStatus::Input;
                }
                report_patch = Some(drift.to_report_patch());
            }
            Err(err) => {
                eprintln!("spec error: failed to re-read specification for `--patch-out`: {err}");
                patch_status = ExitStatus::Spec;
            }
        }
    }

    let fail_on = common.fail_on.map_or(FailOnLevel::Error, FailOnLevel::from);
    let report = result.aggregate.finish(
        &spec,
        &FinishOptions {
            input_kind: InputKind::Proxy,
            input_files: Vec::new(),
            fail_on,
            min_coverage: common.min_coverage,
            min_response_coverage: common.min_response_coverage,
            ignore_rules: common.ignore_rules.clone(),
            child_exit_code,
            patch: report_patch,
        },
    );

    let mut status = match report.summary.result {
        ReportResult::Pass => ExitStatus::Ok,
        ReportResult::Fail => ExitStatus::Failed,
    }
    .combine(patch_status);
    if child_exit_code.is_some_and(|code| code != 0) {
        status = status.combine(ExitStatus::ChildFailed);
    }
    if let Some(Err(err)) = &result.har {
        eprintln!("output error: failed to write `--har-out` file: {err}");
        status = status.combine(ExitStatus::Input);
    }

    if let Err(err) = write_stdout_report(&report, &spec, common, color, false) {
        eprintln!("output error: failed to write report to stdout: {err}");
        return status.combine(ExitStatus::Input);
    }
    for target in &common.reports {
        if let Err(err) = write_file_report(
            &report,
            &spec,
            target.format,
            &target.path,
            common.verbose > 0,
            false,
        ) {
            eprintln!(
                "output error: failed to write report to `{}`: {err}",
                target.path.display()
            );
            return status.combine(ExitStatus::Input);
        }
    }
    status
}

fn validate_output_paths(args: &ProxyArgs) -> Result<(), String> {
    let paths = [
        ("--patch-out", args.patch_out.as_deref()),
        ("--har-out", args.har_out.as_deref()),
        ("--ready-file", args.ready_file.as_deref()),
    ];
    let outputs = paths
        .into_iter()
        .filter_map(|(flag, path)| path.map(|path| (flag, path)))
        .chain(
            args.common
                .reports
                .iter()
                .map(|r| ("--report", r.path.as_path())),
        );
    validate_paths(&args.common.spec, &[], outputs)
}

async fn run_session(
    args: &ProxyArgs,
    upstream: Authority,
    listen: SocketAddr,
    pipeline: PipelineHandle,
) -> Result<ShutdownReason, ExitStatus> {
    // Remove any stale `--ready-file` before binding so watchers never connect to an old port.
    if let Some(path) = &args.ready_file
        && path.exists()
    {
        let _ = std::fs::remove_file(path);
    }

    let listener = TcpListener::bind(listen).await.map_err(|err| {
        eprintln!("input error: failed to bind `--listen {listen}`: {err}");
        ExitStatus::Input
    })?;
    let local = listener.local_addr().map_err(|err| {
        eprintln!("input error: failed to read bound address: {err}");
        ExitStatus::Input
    })?;
    let url = format!("http://{local}");

    if let Some(path) = &args.ready_file {
        write_ready_file(path, &url).map_err(|err| {
            eprintln!(
                "output error: failed to write `--ready-file` `{}`: {err}",
                path.display()
            );
            ExitStatus::Input
        })?;
    }
    if !args.common.quiet {
        eprintln!("specwatch: proxy listening on {url} -> http://{upstream}");
    }

    let child = match args.child_cmd.split_first() {
        Some((program, rest)) => {
            let spec = ChildSpec {
                program: program.clone(),
                args: rest.to_vec(),
                export_env: if args.export_env.is_empty() {
                    vec![DEFAULT_EXPORT_ENV.to_owned()]
                } else {
                    args.export_env.clone()
                },
            };
            Some(exec::spawn(&spec, &url).map_err(|err| {
                if let Some(path) = &args.ready_file {
                    let _ = std::fs::remove_file(path);
                }
                eprintln!("error: failed to start child command `{program}`: {err}");
                ExitStatus::ChildFailed
            })?)
        }
        None => None,
    };

    let (reason_tx, reason_rx) = oneshot::channel();
    let max_duration = args.max_duration;
    let quiet = args.common.quiet;
    let trigger = async move {
        let reason = wait_for_shutdown(child, max_duration).await;
        shutdown::arm_force_exit();
        if !quiet {
            eprintln!("specwatch: shutting down ({reason:?}); draining in-flight requests");
        }
        let _ = reason_tx.send(reason);
    };

    let config = ForwardConfig {
        upstream,
        preserve_host: args.preserve_host,
        upstream_timeout: args.upstream_timeout,
        limits: CaptureLimits {
            max_body_size: args.common.max_body_size,
            budget: CaptureBudget::new(args.capture_budget),
        },
    };
    let drain = server::serve(listener, config, pipeline, trigger, args.drain_timeout).await;
    if drain.connections_forced || drain.assemble_cancelled {
        eprintln!(
            "specwatch: warning: drain timeout exceeded; some in-flight exchanges were not fully recorded"
        );
    }
    Ok(reason_rx.await.unwrap_or(ShutdownReason::Signal))
}

enum Trigger {
    Child(io::Result<std::process::ExitStatus>),
    Signal,
    MaxDuration,
}

async fn wait_for_shutdown(
    child: Option<ChildProcess>,
    max_duration: Option<Duration>,
) -> ShutdownReason {
    let Some(mut child) = child else {
        return tokio::select! {
            () = shutdown::termination_signal() => ShutdownReason::Signal,
            () = shutdown::max_duration(max_duration) => ShutdownReason::MaxDuration,
        };
    };
    let trigger = tokio::select! {
        status = child.wait() => Trigger::Child(status),
        () = shutdown::termination_signal() => Trigger::Signal,
        () = shutdown::max_duration(max_duration) => Trigger::MaxDuration,
    };
    match trigger {
        Trigger::Child(Ok(status)) => ShutdownReason::ChildExited(exec::exit_code(status)),
        Trigger::Child(Err(err)) => {
            eprintln!("error: failed to wait for child command: {err}");
            ShutdownReason::ChildExited(1)
        }
        other => {
            // The proxy is stopping on its own: terminate the entire child process tree and reap
            // it in the background.
            child.terminate();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            if matches!(other, Trigger::MaxDuration) {
                ShutdownReason::MaxDuration
            } else {
                ShutdownReason::Signal
            }
        }
    }
}

fn open_har_sink(args: &ProxyArgs, upstream: &Authority) -> io::Result<Option<HarSink>> {
    let Some(path) = &args.har_out else {
        return Ok(None);
    };
    let mut redact: Vec<String> = if args.no_default_redactions {
        Vec::new()
    } else {
        DEFAULT_REDACTED_HEADERS
            .iter()
            .map(|h| (*h).to_owned())
            .collect()
    };
    redact.extend(args.redact_headers.iter().cloned());
    let file = BufWriter::new(File::create(path)?);
    let writer = HarWriter::new(file, &format!("http://{upstream}"), &redact)?;
    Ok(Some(HarSink { writer }))
}

/// Writes the proxy URL (no trailing newline) atomically: temporary file, then rename.
fn write_ready_file(path: &Path, url: &str) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    std::fs::write(&tmp, url)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

fn default_workers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, NonZeroUsize::get)
        .min(4)
}
