//! `specwatch patch` subcommand and shared patch rendering (also used by `proxy --patch-out`).

use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use specwatch_core::aggregate::{Aggregate, FinishOptions};
use specwatch_core::check::{CheckOptions, Engine};
use specwatch_core::infer::{DriftOptions, DriftReport, ShapeStore, diff, raw_document};
use specwatch_core::patch::{PatchOp, apply, edit_yaml, to_json_patch, unified_diff};
use specwatch_core::report::{FailOnLevel, InputKind};
use specwatch_core::source::{LoadLimits, NamedArcSource};
use specwatch_core::spec::{LoadOptions, Spec, read_spec_file};
use specwatch_core::traffic::{HarReadOptions, read_har_file, read_har_reader};

use crate::cli::{PatchArgs, PatchFormat};
use crate::cmd::paths::validate_paths;
use crate::cmd::verify::write_file_report;
use crate::exit::ExitStatus;
use crate::term::{render_spec_error, resolve_color_choice};

/// Runs `specwatch patch`.
pub fn run(args: PatchArgs) -> ExitStatus {
    let color = resolve_color_choice(args.color);
    if args.har_files.iter().filter(|f| f.as_str() == "-").count() > 1 {
        eprintln!("error: `-` (stdin) may only be specified once");
        return ExitStatus::Usage;
    }
    if let Err(msg) = validate_paths(
        &args.spec,
        &args.har_files,
        args.reports.iter().map(|r| ("--report", r.path.as_path())),
    ) {
        eprintln!("error: {msg}");
        return ExitStatus::Usage;
    }

    let load_opts = LoadOptions {
        base_path: args.base_path.clone(),
        external_refs: args.external_refs.into(),
        lenient_spec: args.lenient_spec,
        validate_formats: args.validate_formats,
    };
    let text: Arc<str> = match read_spec_file(&args.spec, LoadLimits::default().max_bytes) {
        Ok(text) => Arc::from(text),
        Err(err) => {
            render_spec_error(&err, None, color);
            return ExitStatus::Spec;
        }
    };
    let spec = match Spec::load_from_str(&args.spec, Arc::clone(&text), &load_opts) {
        Ok(s) => Arc::new(s),
        Err(err) => {
            let src = NamedArcSource::new(args.spec.display().to_string(), text);
            render_spec_error(&err, Some(&src), color);
            return ExitStatus::Spec;
        }
    };
    if !args.quiet {
        for warning in &spec.warnings {
            eprintln!(
                "specwatch: warning [SW-SPEC-UNSUPPORTED]: {}",
                warning.message
            );
        }
    }
    let raw = match raw_document(&spec) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("spec error: {err}");
            return ExitStatus::Spec;
        }
    };

    let (store, aggregate) = match observe_har_files(&spec, &args) {
        Ok(res) => res,
        Err(status) => return status,
    };

    let opts = DriftOptions {
        only: args.only.iter().copied().collect(),
        nullable_style: args.nullable_style.into(),
        min_samples: args.min_samples,
        max_new_properties: args.max_new_properties,
        infer_required: args.infer_required,
    };
    let drift = diff(&spec, &raw, &store, &opts);
    if !args.quiet {
        report_skipped(&drift);
    }

    let name = display_name(&args.spec);
    let output = render(&spec, &raw, &drift.ops, args.patch_format, &name);

    let patched_for_write = if args.write && !drift.ops.is_empty() {
        match patched_text(&spec, &raw, &drift.ops) {
            Ok(patched) => Some(patched),
            Err(reason) => {
                eprintln!(
                    "error: `--write` cannot rewrite `{name}` without losing formatting ({reason}); \
                     re-run with `--patch-format json-patch` and apply the patch manually"
                );
                return ExitStatus::Input;
            }
        }
    } else {
        None
    };

    if !args.reports.is_empty() {
        let report = aggregate.finish(
            &spec,
            &FinishOptions {
                input_kind: InputKind::Har,
                input_files: args.har_files.clone(),
                fail_on: FailOnLevel::Never,
                min_coverage: None,
                min_response_coverage: None,
                ignore_rules: args.ignore_rules.clone(),
                child_exit_code: None,
                patch: Some(drift.to_report_patch()),
            },
        );
        for target in &args.reports {
            if let Err(err) = write_file_report(
                &report,
                &spec,
                target.format,
                &target.path,
                args.verbose > 0,
                false,
            ) {
                eprintln!(
                    "output error: failed to write report to `{}`: {err}",
                    target.path.display()
                );
                return ExitStatus::Input;
            }
        }
    }

    if let Some(patched) = patched_for_write {
        // Guard against concurrent edits between initial load and atomic replacement.
        match std::fs::read_to_string(&args.spec) {
            Ok(current) if current != *text => {
                eprintln!(
                    "error: `{name}` changed on disk while running `specwatch patch`; refusing to overwrite"
                );
                return ExitStatus::Input;
            }
            Err(err) => {
                eprintln!("output error: failed to re-check `{name}` before writing: {err}");
                return ExitStatus::Input;
            }
            Ok(_) => {}
        }
        if let Err(err) = write_atomic(&args.spec, &patched) {
            eprintln!("output error: failed to write `{name}`: {err}");
            return ExitStatus::Input;
        }
        if !args.quiet {
            eprintln!(
                "specwatch: applied {} patch operation(s) to {name}",
                drift.ops.len()
            );
        }
    }

    let stdout = io::stdout();
    let mut lock = stdout.lock();
    if let Err(err) = lock
        .write_all(output.as_bytes())
        .and_then(|()| lock.flush())
    {
        eprintln!("output error: failed to write patch to stdout: {err}");
        return ExitStatus::Input;
    }

    if args.check && !drift.ops.is_empty() {
        ExitStatus::Failed
    } else {
        ExitStatus::Ok
    }
}

fn observe_har_files(
    spec: &Arc<Spec>,
    args: &PatchArgs,
) -> Result<(ShapeStore, Aggregate), ExitStatus> {
    let har_opts = HarReadOptions {
        base_urls: args.base_urls.clone(),
        include_preflight: args.include_preflight,
        max_har_size: args.max_har_size,
        max_body_size: args.max_body_size,
    };
    let engine = Engine::new(
        Arc::clone(spec),
        CheckOptions {
            skip_paths: args.skip_paths.clone(),
            max_body_size: args.max_body_size,
            max_errors_per_body: args.max_errors_per_body,
            downgrade_negative_tests: true,
        },
    );
    let mut store = ShapeStore::new();
    let mut aggregate = Aggregate::new();
    let mut next_seq = 0u64;
    for (idx, file_arg) in args.har_files.iter().enumerate() {
        let file_idx = u16::try_from(idx).unwrap_or(u16::MAX);
        let read_res = if file_arg == "-" {
            let stdin = io::stdin();
            read_har_reader(stdin.lock(), "<stdin>", file_idx, &mut next_seq, &har_opts)
        } else {
            read_har_file(file_arg, file_idx, &mut next_seq, &har_opts)
        };
        let har = read_res.map_err(|err| {
            eprintln!("input error: {err}");
            ExitStatus::Input
        })?;
        aggregate.record_pre_skipped(har.skipped_entries);
        for exchange in &har.exchanges {
            let outcome = engine.check(exchange);
            if !args.quiet {
                for finding in &outcome.findings {
                    if finding.rule == specwatch_core::check::RuleId::HarEntryIncomplete {
                        eprintln!(
                            "specwatch: warning [SW-HAR-ENTRY-INCOMPLETE] #{}: {}",
                            finding.exchange.seq, finding.message
                        );
                    }
                }
            }
            if let Some(obs) = &outcome.observed_response_json {
                store.record(obs);
            }
            if !args.reports.is_empty() {
                aggregate.absorb(outcome, false);
            }
        }
    }
    Ok((store, aggregate))
}

/// Prints skipped drift locations to stderr (P5: nothing is dropped silently).
pub(crate) fn report_skipped(report: &DriftReport) {
    for item in &report.skipped {
        eprintln!(
            "specwatch: skipped drift at `{}` ({})",
            item.pointer,
            item.reason.as_str()
        );
    }
}

/// Path as shown in diff headers and messages (forward slashes on every platform).
pub(crate) fn display_name(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// Distinguishes genuine JSON specifications from flow-style YAML files whose root starts with `{`
/// (e.g. `{openapi: 3.1.0} # comment`), so flow YAML is never rewritten as JSON and stripped of
/// comments.
fn is_json_source(spec: &Spec) -> bool {
    let ext_is_json = spec
        .source
        .path()
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    if ext_is_json {
        return true;
    }
    let ext_is_yaml = spec
        .source
        .path()
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"));
    if ext_is_yaml {
        return false;
    }
    let trimmed = spec.source.text.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with('{') && serde_json::from_str::<Value>(trimmed).is_ok()
}

/// Produces the full patched specification text: a surgical YAML edit, or pretty JSON for JSON
/// sources. `Err` carries the reason a YAML document cannot be edited in place.
pub(crate) fn patched_text(spec: &Spec, raw: &Value, ops: &[PatchOp]) -> Result<String, String> {
    if ops.is_empty() {
        return Ok(spec.source.text.to_string());
    }
    if is_json_source(spec) {
        let mut doc = raw.clone();
        apply(&mut doc, ops).map_err(|err| err.to_string())?;
        let mut text = serde_json::to_string_pretty(&doc).map_err(|err| err.to_string())?;
        text.push('\n');
        return Ok(text);
    }
    edit_yaml(&spec.source, raw, ops).map_err(|err| err.to_string())
}

fn json_patch_text(ops: &[PatchOp]) -> String {
    let mut text = serde_json::to_string_pretty(&to_json_patch(ops)).unwrap_or_default();
    text.push('\n');
    text
}

/// Renders `ops` in `format`; `diff` / `patched` fall back to JSON Patch (with a stderr warning)
/// when the YAML source cannot be edited in place.
pub(crate) fn render(
    spec: &Spec,
    raw: &Value,
    ops: &[PatchOp],
    format: PatchFormat,
    name: &str,
) -> String {
    if format == PatchFormat::JsonPatch {
        return json_patch_text(ops);
    }
    match patched_text(spec, raw, ops) {
        Ok(patched) if format == PatchFormat::Diff => {
            unified_diff(&spec.source.text, &patched, name)
        }
        Ok(patched) => patched,
        Err(reason) => {
            eprintln!(
                "specwatch: warning: cannot edit `{name}` in place ({reason}); \
                 falling back to `--patch-format json-patch`"
            );
            json_patch_text(ops)
        }
    }
}

/// Writes `contents` to `path` atomically: temporary file in the same directory, then rename.
pub(crate) fn write_atomic(path: &Path, contents: &str) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let tmp = path.with_file_name(format!(
        ".{}.{}.specwatch.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}
