//! Deterministic verification result aggregation (`absorb` / `merge` / `finish`).

use std::cmp::Reverse;
use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::check::{
    CheckOutcome, Finding, FindingLocation, MessagePart, ObservedResponseJson, RuleId, Severity,
    compute_fingerprint,
};
use crate::coverage::Coverage;
use crate::report::model::{
    AggregatedFinding, FailOnLevel, InputKind, InputReport, Report, ReportExchangeRef,
    ReportLocation, ReportOperationRef, ReportPatch, ReportResult, SpecReport, SummaryReport,
    ToolReport,
};
use crate::spec::Spec;

const MAX_EXCHANGES_PER_FINDING: usize = 20;
const ACCEPTED_INVALID_REQUEST: &str = "accepted_invalid_request";

/// Options controlling report aggregation, rule filtering, and pass/fail evaluation.
#[derive(Debug, Clone)]
pub struct FinishOptions {
    pub input_kind: InputKind,
    pub input_files: Vec<String>,
    pub fail_on: FailOnLevel,
    pub min_coverage: Option<f64>,
    pub min_response_coverage: Option<f64>,
    pub ignore_rules: Vec<String>,
    pub child_exit_code: Option<i32>,
    pub patch: Option<ReportPatch>,
}

impl Default for FinishOptions {
    fn default() -> Self {
        Self {
            input_kind: InputKind::Har,
            input_files: Vec::new(),
            fail_on: FailOnLevel::Error,
            min_coverage: None,
            min_response_coverage: None,
            ignore_rules: Vec::new(),
            child_exit_code: None,
            patch: None,
        }
    }
}

/// Execution counters aggregated across inputs and worker threads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub exchanges_total: u64,
    pub exchanges_checked: u64,
    pub exchanges_skipped: u64,
    pub dropped: u64,
    pub truncated_bodies: u64,
}

impl Stats {
    /// Adds another [`Stats`] block into `self`.
    pub fn merge(&mut self, other: Self) {
        self.exchanges_total += other.exchanges_total;
        self.exchanges_checked += other.exchanges_checked;
        self.exchanges_skipped += other.exchanges_skipped;
        self.dropped += other.dropped;
        self.truncated_bodies += other.truncated_bodies;
    }
}

/// Commutative verification aggregator for single-threaded HAR checks and multi-worker proxy runs.
#[derive(Debug, Default)]
pub struct Aggregate {
    pub findings: Vec<Finding>,
    pub coverage: Coverage,
    pub observed_responses: Vec<ObservedResponseJson>,
    pub stats: Stats,
}

impl Aggregate {
    /// Creates an empty [`Aggregate`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Absorbs a single [`CheckOutcome`] produced by [`crate::check::Engine::check`].
    pub fn absorb(&mut self, outcome: CheckOutcome, collect_responses: bool) {
        self.stats.exchanges_total += 1;
        if outcome.skipped {
            self.stats.exchanges_skipped += 1;
            return;
        }
        self.stats.exchanges_checked += 1;
        self.stats.truncated_bodies += outcome.truncated_bodies;

        if let Some(op_id) = outcome.matched_operation {
            self.coverage.record(
                op_id,
                outcome.matched_status_key,
                outcome.undocumented_status,
            );
        }

        self.findings.extend(outcome.findings);

        if collect_responses && let Some(obs) = outcome.observed_response_json {
            self.observed_responses.push(obs);
        }
    }

    /// Records exchanges that were filtered out before [`crate::check::Engine::check`]
    /// (e.g. HAR `--base-url` filter or CORS preflight exclusion).
    pub fn record_pre_skipped(&mut self, skipped: u64) {
        self.stats.exchanges_total += skipped;
        self.stats.exchanges_skipped += skipped;
    }

    /// Records exchanges dropped under proxy backpressure (`--max-pending`).
    pub fn record_dropped(&mut self, dropped: u64) {
        self.stats.dropped += dropped;
    }

    /// Commutatively merges another worker's [`Aggregate`] into `self`.
    pub fn merge(&mut self, other: Self) {
        self.findings.extend(other.findings);
        self.coverage.merge(other.coverage);
        self.observed_responses.extend(other.observed_responses);
        self.stats.merge(other.stats);
    }

    /// Finalizes deterministic ordering, fingerprint grouping, coverage thresholds, and
    /// produces a schema-compliant [`Report`].
    #[must_use]
    pub fn finish(mut self, spec: &Spec, opts: &FinishOptions) -> Report {
        // Sort raw findings deterministically by `(seq, fingerprint, rule, message)` so
        // representative fields and exchange sample lists are invariant to worker scheduling.
        self.findings.sort_by(|a, b| {
            a.exchange
                .seq
                .cmp(&b.exchange.seq)
                .then_with(|| a.fingerprint.cmp(&b.fingerprint))
                .then_with(|| a.rule.cmp(&b.rule))
                .then_with(|| a.message.cmp(&b.message))
        });

        // Group exchange-scoped findings by `(fingerprint, severity)` so downgraded (Info) and
        // non-downgraded (Error) instances of the same rule/location remain distinguishable.
        let mut grouped: BTreeMap<(String, Severity), AggregatedFinding> = BTreeMap::new();

        for finding in self.findings {
            if is_rule_ignored(finding.rule, &opts.ignore_rules) {
                continue;
            }

            let key = (finding.fingerprint.clone(), finding.severity);
            let ex_ref = ReportExchangeRef {
                seq: finding.exchange.seq,
                method: finding.exchange.method,
                url: finding.exchange.url,
                status: finding.exchange.status,
                source: finding.exchange.origin.format_source(&opts.input_files),
            };

            if let Some(existing) = grouped.get_mut(&key) {
                existing.occurrences += 1;
                if existing.exchanges.len() < MAX_EXCHANGES_PER_FINDING {
                    existing.exchanges.push(ex_ref);
                }
                // The group is "accepted invalid request" if *any* member was (OR-aggregation),
                // independent of which exchange happened to be the representative.
                if finding.details.get(ACCEPTED_INVALID_REQUEST) == Some(&Value::Bool(true)) {
                    existing
                        .details
                        .insert(ACCEPTED_INVALID_REQUEST.to_owned(), Value::Bool(true));
                }
            } else {
                // Fall back to the matched operation's spec line/col when a finding has no
                // finer-grained `spec_line` (guarantees valid SARIF regions).
                let (spec_line, spec_column) =
                    match (finding.location.spec_line, finding.location.spec_column) {
                        (Some(l), Some(c)) => (Some(l), Some(c)),
                        _ => finding
                            .operation
                            .as_ref()
                            .and_then(|op_ref| spec.operations.get(op_ref.id.0 as usize))
                            .and_then(|op| spec.source.spans.resolve_span(&op.pointer))
                            .map(|span| spec.source.lines.line_col(&spec.source.text, span.start))
                            .map_or((None, None), |(l, c)| (Some(l), Some(c))),
                    };

                grouped.insert(
                    key,
                    AggregatedFinding {
                        rule: finding.rule.meta().code.to_owned(),
                        severity: finding.severity,
                        message: finding.message,
                        fingerprint: finding.fingerprint,
                        occurrences: 1,
                        exchanges: vec![ex_ref],
                        operation: finding.operation.map(|op| ReportOperationRef {
                            method: op.method,
                            path: op.path,
                            operation_id: op.operation_id,
                        }),
                        location: ReportLocation {
                            part: finding.location.part.as_serialized_string(),
                            instance_pointer: finding
                                .location
                                .instance_pointer
                                .map(|p| p.to_string()),
                            spec_pointer: finding.location.spec_pointer.map(|p| p.to_string()),
                            spec_line,
                            spec_column,
                        },
                        details: finding.details,
                    },
                );
            }
        }

        // Convert load-time `SpecWarning` entries into `SW-SPEC-UNSUPPORTED` findings.
        if !is_rule_ignored(RuleId::SpecUnsupported, &opts.ignore_rules) {
            for warning in &spec.warnings {
                let severity = if warning.is_warning_severity {
                    Severity::Warning
                } else {
                    Severity::Info
                };
                let (spec_line, spec_column) = warning
                    .span
                    .or_else(|| {
                        warning
                            .pointer
                            .as_ref()
                            .and_then(|ptr| spec.source.spans.resolve_span(ptr))
                    })
                    .map(|span| spec.source.lines.line_col(&spec.source.text, span.start))
                    .map_or((None, None), |(l, c)| (Some(l), Some(c)));

                let loc = FindingLocation {
                    part: MessagePart::Route,
                    instance_pointer: None,
                    spec_pointer: warning.pointer.clone(),
                    spec_line,
                    spec_column,
                };
                let fingerprint = compute_fingerprint(RuleId::SpecUnsupported, "", "", &loc);
                let key = (fingerprint.clone(), severity);
                if let Some(existing) = grouped.get_mut(&key) {
                    existing.occurrences += 1;
                } else {
                    grouped.insert(
                        key,
                        AggregatedFinding {
                            rule: RuleId::SpecUnsupported.meta().code.to_owned(),
                            severity,
                            message: warning.message.clone(),
                            fingerprint,
                            occurrences: 1,
                            exchanges: Vec::new(),
                            operation: None,
                            location: ReportLocation {
                                part: loc.part.as_serialized_string(),
                                instance_pointer: None,
                                spec_pointer: loc.spec_pointer.map(|p| p.to_string()),
                                spec_line,
                                spec_column,
                            },
                            details: Map::new(),
                        },
                    );
                }
            }
        }

        // Emit `SW-PROXY-DROPPED` summary finding if exchanges were dropped under backpressure.
        if self.stats.dropped > 0 && !is_rule_ignored(RuleId::ProxyDropped, &opts.ignore_rules) {
            let loc = FindingLocation {
                part: MessagePart::Route,
                instance_pointer: None,
                spec_pointer: None,
                spec_line: None,
                spec_column: None,
            };
            let fingerprint = compute_fingerprint(RuleId::ProxyDropped, "", "", &loc);
            let mut details = Map::new();
            details.insert("dropped_count".to_owned(), json!(self.stats.dropped));
            grouped.insert(
                (fingerprint.clone(), Severity::Warning),
                AggregatedFinding {
                    rule: RuleId::ProxyDropped.meta().code.to_owned(),
                    severity: Severity::Warning,
                    message: format!(
                        "{} exchange(s) were dropped under proxy backpressure (`--max-pending`)",
                        self.stats.dropped
                    ),
                    fingerprint,
                    occurrences: 1,
                    exchanges: Vec::new(),
                    operation: None,
                    location: ReportLocation {
                        part: loc.part.as_serialized_string(),
                        instance_pointer: None,
                        spec_pointer: None,
                        spec_line: None,
                        spec_column: None,
                    },
                    details,
                },
            );
        }

        // Evaluate coverage and thresholds (`SW-COV-BELOW-THRESHOLD`).
        let coverage = self.coverage.to_report(spec);
        let mut coverage_threshold_failed = false;

        if let Some(min_cov) = opts.min_coverage
            && coverage.operations.is_below(min_cov)
        {
            coverage_threshold_failed = true;
            if !is_rule_ignored(RuleId::CovBelowThreshold, &opts.ignore_rules) {
                let loc = FindingLocation {
                    part: MessagePart::Route,
                    instance_pointer: None,
                    spec_pointer: Some(crate::pointer::JsonPointer::root().push("paths")),
                    spec_line: None,
                    spec_column: None,
                };
                let fingerprint =
                    compute_fingerprint(RuleId::CovBelowThreshold, "OPERATIONS", "", &loc);
                let mut details = Map::new();
                details.insert("metric".to_owned(), Value::String("operations".to_owned()));
                details.insert(
                    "actual_percent".to_owned(),
                    json!(coverage.operations.percent),
                );
                details.insert("min_percent".to_owned(), json!(min_cov));
                grouped.insert(
                    (fingerprint.clone(), Severity::Error),
                    AggregatedFinding {
                        rule: RuleId::CovBelowThreshold.meta().code.to_owned(),
                        severity: Severity::Error,
                        message: format!(
                            "operation coverage {:.1}% ({}/{}) is below `--min-coverage {:.1}%`",
                            coverage.operations.percent,
                            coverage.operations.covered,
                            coverage.operations.total,
                            min_cov
                        ),
                        fingerprint,
                        occurrences: 1,
                        exchanges: Vec::new(),
                        operation: None,
                        location: ReportLocation {
                            part: loc.part.as_serialized_string(),
                            instance_pointer: None,
                            spec_pointer: loc.spec_pointer.map(|p| p.to_string()),
                            spec_line: None,
                            spec_column: None,
                        },
                        details,
                    },
                );
            }
        }

        if let Some(min_res_cov) = opts.min_response_coverage
            && coverage.responses.is_below(min_res_cov)
        {
            coverage_threshold_failed = true;
            if !is_rule_ignored(RuleId::CovBelowThreshold, &opts.ignore_rules) {
                let loc = FindingLocation {
                    part: MessagePart::Route,
                    instance_pointer: None,
                    spec_pointer: Some(crate::pointer::JsonPointer::root().push("paths")),
                    spec_line: None,
                    spec_column: None,
                };
                let fingerprint =
                    compute_fingerprint(RuleId::CovBelowThreshold, "RESPONSES", "", &loc);
                let mut details = Map::new();
                details.insert("metric".to_owned(), Value::String("responses".to_owned()));
                details.insert(
                    "actual_percent".to_owned(),
                    json!(coverage.responses.percent),
                );
                details.insert("min_percent".to_owned(), json!(min_res_cov));
                grouped.insert(
                    (fingerprint.clone(), Severity::Error),
                    AggregatedFinding {
                        rule: RuleId::CovBelowThreshold.meta().code.to_owned(),
                        severity: Severity::Error,
                        message: format!(
                            "response coverage {:.1}% ({}/{}) is below `--min-response-coverage {:.1}%`",
                            coverage.responses.percent,
                            coverage.responses.covered,
                            coverage.responses.total,
                            min_res_cov
                        ),
                        fingerprint,
                        occurrences: 1,
                        exchanges: Vec::new(),
                        operation: None,
                        location: ReportLocation {
                            part: loc.part.as_serialized_string(),
                            instance_pointer: None,
                            spec_pointer: loc.spec_pointer.map(|p| p.to_string()),
                            spec_line: None,
                            spec_column: None,
                        },
                        details,
                    },
                );
            }
        }

        // Order grouped findings deterministically: severity desc, rule asc, fingerprint asc.
        let mut findings: Vec<AggregatedFinding> = grouped.into_values().collect();
        findings.sort_by(|a, b| {
            Reverse(a.severity)
                .cmp(&Reverse(b.severity))
                .then_with(|| a.rule.cmp(&b.rule))
                .then_with(|| a.fingerprint.cmp(&b.fingerprint))
        });

        let mut errors = 0u64;
        let mut warnings = 0u64;
        let mut infos = 0u64;
        for f in &findings {
            match f.severity {
                Severity::Error => errors += f.occurrences,
                Severity::Warning => warnings += f.occurrences,
                Severity::Info => infos += f.occurrences,
            }
        }

        let fail_on_triggered = match opts.fail_on {
            FailOnLevel::Error => errors > 0,
            FailOnLevel::Warning => errors > 0 || warnings > 0,
            FailOnLevel::Info => errors > 0 || warnings > 0 || infos > 0,
            FailOnLevel::Never => false,
        };

        let result = if fail_on_triggered || coverage_threshold_failed {
            ReportResult::Fail
        } else {
            ReportResult::Pass
        };

        Report {
            schema_version: "1".to_owned(),
            tool: ToolReport {
                name: "specwatch".to_owned(),
                version: crate::VERSION.to_owned(),
            },
            spec: SpecReport {
                path: spec.source.path().display().to_string(),
                openapi: spec.version.to_string(),
                operations: spec.operations.len() as u64,
            },
            input: InputReport {
                kind: opts.input_kind,
                files: opts.input_files.clone(),
                exchanges_total: self.stats.exchanges_total,
                exchanges_checked: self.stats.exchanges_checked,
                exchanges_skipped: self.stats.exchanges_skipped,
                dropped: self.stats.dropped,
                truncated_bodies: self.stats.truncated_bodies,
                child_exit_code: opts.child_exit_code,
            },
            summary: SummaryReport {
                result,
                fail_on: opts.fail_on,
                errors,
                warnings,
                infos,
            },
            coverage,
            findings,
            patch: opts.patch.clone(),
        }
    }
}

/// Checks if `rule` matches any `--ignore-rule` exact or trailing-`*` prefix pattern.
#[must_use]
pub fn is_rule_ignored(rule: RuleId, patterns: &[String]) -> bool {
    let code = rule.meta().code;
    patterns.iter().any(|pat| {
        if let Some(prefix) = pat.strip_suffix('*') {
            code.len() >= prefix.len() && code[..prefix.len()].eq_ignore_ascii_case(prefix)
        } else {
            code.eq_ignore_ascii_case(pat)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_rule_supports_exact_and_prefix_wildcard() {
        let patterns = vec!["SW-RES-*".to_owned(), "sw-req-readonly-sent".to_owned()];
        assert!(is_rule_ignored(RuleId::ResBodySchema, &patterns));
        assert!(is_rule_ignored(RuleId::ResStatusUndocumented, &patterns));
        assert!(is_rule_ignored(RuleId::ReqReadonlySent, &patterns));
        assert!(!is_rule_ignored(RuleId::ReqBodySchema, &patterns));
    }
}
