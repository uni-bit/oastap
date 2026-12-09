//! `specwatch verify` subcommand implementation (also shared by `specwatch coverage`).

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::sync::Arc;

use anstream::{AutoStream, ColorChoice};
use specwatch_core::aggregate::{Aggregate, FinishOptions};
use specwatch_core::check::{CheckOptions, Engine, RuleId};
use specwatch_core::report::{
    FailOnLevel, InputKind, JsonReporter, MarkdownReporter, Report, ReportResult, Reporter,
    SarifReporter, render_spec_error_sarif,
};
use specwatch_core::source::{LoadLimits, NamedArcSource};
use specwatch_core::spec::{LoadOptions, Spec, read_spec_file};
use specwatch_core::traffic::{HarReadOptions, read_har_file, read_har_reader};

use crate::cli::{CommonArgs, OutputFormat, VerifyArgs};
use crate::cmd::paths::validate_paths;
use crate::exit::ExitStatus;
use crate::term::{render_spec_error, resolve_color_choice, write_terminal_report};

/// Runs `specwatch verify`.
pub fn run(args: VerifyArgs) -> ExitStatus {
    let default_fail_on = FailOnLevel::Error;
    run_har_verification(
        &args.common,
        &args.har_files,
        &args.base_urls,
        args.include_preflight,
        args.max_har_size,
        args.require_complete,
        default_fail_on,
        false,
    )
}

/// Shared execution pipeline for `verify` and `coverage`.
#[allow(clippy::too_many_arguments)]
pub fn run_har_verification(
    common: &CommonArgs,
    har_files: &[String],
    base_urls: &[String],
    include_preflight: bool,
    max_har_size: u64,
    require_complete: bool,
    default_fail_on: FailOnLevel,
    show_uncovered: bool,
) -> ExitStatus {
    let color = resolve_color_choice(common.color);

    // Validate `-` stdin appears at most once (`docs/cli-spec.md` §4.1).
    let stdin_count = har_files.iter().filter(|f| f.as_str() == "-").count();
    if stdin_count > 1 {
        eprintln!("error: `-` (stdin) may only be specified once");
        return ExitStatus::Usage;
    }

    if let Err(msg) = validate_paths(
        &common.spec,
        har_files,
        common
            .reports
            .iter()
            .map(|r| ("--report", r.path.as_path())),
    ) {
        eprintln!("error: {msg}");
        return ExitStatus::Usage;
    }

    let spec = match load_spec(common, color) {
        Ok(spec) => spec,
        Err(status) => return status,
    };

    let har_opts = HarReadOptions {
        base_urls: base_urls.to_vec(),
        include_preflight,
        max_har_size,
        max_body_size: common.max_body_size,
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

    let mut aggregate = Aggregate::new();
    let mut incomplete_exchanges = 0u64;
    let mut next_seq = 0u64;

    for (idx, file_arg) in har_files.iter().enumerate() {
        let file_idx = u16::try_from(idx).unwrap_or(u16::MAX);
        let read_res = if file_arg == "-" {
            let stdin = io::stdin();
            read_har_reader(stdin.lock(), "<stdin>", file_idx, &mut next_seq, &har_opts)
        } else {
            read_har_file(file_arg, file_idx, &mut next_seq, &har_opts)
        };

        let har_res = match read_res {
            Ok(r) => r,
            Err(err) => {
                eprintln!("input error: {err}");
                return ExitStatus::Input;
            }
        };

        aggregate.record_pre_skipped(har_res.skipped_entries);
        for exchange in &har_res.exchanges {
            let outcome = engine.check(exchange);
            // Test capture integrity before --ignore-rule filters findings during aggregation.
            // An intentionally excluded path is not a capture failure.
            if require_complete
                && !outcome.skipped
                && (exchange.request.body.is_truncated_or_aborted()
                    || exchange
                        .response
                        .as_ref()
                        .is_some_and(|r| r.body.is_truncated_or_aborted())
                    || outcome.findings.iter().any(|f| {
                        matches!(
                            f.rule,
                            RuleId::HarEntryIncomplete
                                | RuleId::BodyTruncated
                                | RuleId::BodyUndecodable
                                | RuleId::Internal
                        )
                    }))
            {
                incomplete_exchanges += 1;
            }
            aggregate.absorb(outcome, false);
        }
    }

    let fail_on = common.fail_on.map_or(default_fail_on, FailOnLevel::from);
    let mut report = aggregate.finish(
        &spec,
        &FinishOptions {
            input_kind: InputKind::Har,
            input_files: har_files.to_vec(),
            fail_on,
            min_coverage: common.min_coverage,
            min_response_coverage: common.min_response_coverage,
            ignore_rules: common.ignore_rules.clone(),
            child_exit_code: None,
            patch: None,
        },
    );

    if report.input.exchanges_checked == 0 {
        if require_complete {
            eprintln!(
                "error: --require-complete: no HAR exchanges were checked; check the capture and selection filters"
            );
            report.summary.result = ReportResult::Fail;
        } else if !common.quiet {
            eprintln!("warning: no HAR exchanges were checked; use --require-complete to fail CI");
        }
    } else if incomplete_exchanges > 0 {
        eprintln!(
            "error: --require-complete: {incomplete_exchanges} selected HAR exchange(s) could not be fully verified"
        );
        report.summary.result = ReportResult::Fail;
    }

    // Emit the stdout report and every `--report FMT=PATH` file; one failed output must not
    // prevent the others from being written. Any failure results in exit 4.
    let mut output_failed = false;
    if let Err(err) = write_stdout_report(&report, &spec, common, color, show_uncovered) {
        eprintln!("output error: failed to write report to stdout: {err}");
        output_failed = true;
    }
    for target in &common.reports {
        if let Err(err) = write_file_report(
            &report,
            &spec,
            target.format,
            &target.path,
            common.verbose > 0,
            show_uncovered,
        ) {
            eprintln!(
                "output error: failed to write report to `{}`: {err}",
                target.path.display()
            );
            output_failed = true;
        }
    }
    if output_failed {
        return ExitStatus::Input;
    }

    match report.summary.result {
        ReportResult::Pass => ExitStatus::Ok,
        ReportResult::Fail => ExitStatus::Failed,
    }
}

pub(crate) fn write_stdout_report(
    report: &Report,
    spec: &Spec,
    common: &CommonArgs,
    color: anstream::ColorChoice,
    show_uncovered: bool,
) -> io::Result<()> {
    let stdout = io::stdout();
    let mut stream = AutoStream::new(stdout.lock(), color);
    match common.format {
        OutputFormat::Terminal => write_terminal_report(
            report,
            spec,
            &mut stream,
            color,
            common.verbose > 0,
            show_uncovered,
        ),
        OutputFormat::Json => JsonReporter.write_report(report, &mut stream),
        OutputFormat::Sarif => SarifReporter.write_report(report, &mut stream),
        OutputFormat::Markdown => {
            MarkdownReporter { show_uncovered }.write_report(report, &mut stream)
        }
    }?;
    stream.flush()
}

pub(crate) fn write_file_report(
    report: &Report,
    spec: &Spec,
    format: OutputFormat,
    path: &std::path::Path,
    verbose: bool,
    show_uncovered: bool,
) -> io::Result<()> {
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    match format {
        OutputFormat::Terminal => write_terminal_report(
            report,
            spec,
            &mut writer,
            anstream::ColorChoice::Never,
            verbose,
            show_uncovered,
        ),
        OutputFormat::Json => JsonReporter.write_report(report, &mut writer),
        OutputFormat::Sarif => SarifReporter.write_report(report, &mut writer),
        OutputFormat::Markdown => {
            MarkdownReporter { show_uncovered }.write_report(report, &mut writer)
        }
    }?;
    writer.flush()
}

/// Loads `--spec`, rendering a load error (with a source snippet when the text was read) and
/// writing the failure SARIF files. Returns [`ExitStatus::Spec`] on failure; exit 3 takes
/// precedence over output errors (`docs/cli-spec.md` §5).
pub(crate) fn load_spec(common: &CommonArgs, color: ColorChoice) -> Result<Arc<Spec>, ExitStatus> {
    let load_opts = LoadOptions {
        base_path: common.base_path.clone(),
        external_refs: common.external_refs.into(),
        lenient_spec: common.lenient_spec,
        validate_formats: common.validate_formats,
    };

    // Read the text here (rather than `Spec::load_file`) so a load error can be rendered with a
    // snippet of the specification.
    let text: Arc<str> = match read_spec_file(&common.spec, LoadLimits::default().max_bytes) {
        Ok(text) => Arc::from(text),
        Err(err) => {
            render_spec_error(&err, None, color);
            emit_spec_error_sarif_files(common, &err.to_string());
            return Err(ExitStatus::Spec);
        }
    };
    match Spec::load_from_str(&common.spec, Arc::clone(&text), &load_opts) {
        Ok(s) => Ok(Arc::new(s)),
        Err(err) => {
            let source = NamedArcSource::new(common.spec.display().to_string(), text);
            render_spec_error(&err, Some(&source), color);
            emit_spec_error_sarif_files(common, &err.to_string());
            Err(ExitStatus::Spec)
        }
    }
}

/// Writes the failure SARIF for every `--report sarif=PATH` target. Write errors are reported
/// on stderr; the caller still exits with 3, which outranks output errors.
fn emit_spec_error_sarif_files(common: &CommonArgs, error_message: &str) {
    let spec_path = common.spec.display().to_string();
    let sarif = render_spec_error_sarif(&spec_path, error_message);
    for target in &common.reports {
        if target.format != OutputFormat::Sarif {
            continue;
        }
        let written = File::create(&target.path).and_then(|file| {
            let mut writer = BufWriter::new(file);
            serde_json::to_writer_pretty(&mut writer, &sarif).map_err(io::Error::other)?;
            writer.write_all(b"\n")?;
            writer.flush()
        });
        if let Err(err) = written {
            eprintln!(
                "output error: failed to write SARIF report to `{}`: {err}",
                target.path.display()
            );
        }
    }
}
