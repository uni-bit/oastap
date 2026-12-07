//! Serializable JSON report schema (`schema_version: "1"`) matching `docs/report.schema.json`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::check::Severity;

/// Traffic input kind recorded in `report.input.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputKind {
    Har,
    Proxy,
}

/// Overall verification verdict recorded in `report.summary.result`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReportResult {
    Pass,
    Fail,
}

/// Failure threshold recorded in `report.summary.fail_on`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FailOnLevel {
    Error,
    Warning,
    Info,
    Never,
}

impl FailOnLevel {
    /// Returns the lowercase CLI / schema string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
            Self::Never => "never",
        }
    }
}

/// Top-level `specwatch` JSON report conforming to `docs/report.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: String,
    pub tool: ToolReport,
    pub spec: SpecReport,
    pub input: InputReport,
    pub summary: SummaryReport,
    pub coverage: CoverageReport,
    pub findings: Vec<AggregatedFinding>,
    pub patch: Option<ReportPatch>,
}

/// Tool metadata section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolReport {
    pub name: String,
    pub version: String,
}

/// OpenAPI specification metadata section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecReport {
    pub path: String,
    pub openapi: String,
    pub operations: u64,
}

/// Traffic ingestion statistics section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputReport {
    pub kind: InputKind,
    pub files: Vec<String>,
    pub exchanges_total: u64,
    pub exchanges_checked: u64,
    pub exchanges_skipped: u64,
    pub dropped: u64,
    pub truncated_bodies: u64,
    pub child_exit_code: Option<i32>,
}

/// Pass/fail verdict and severity totals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryReport {
    pub result: ReportResult,
    pub fail_on: FailOnLevel,
    pub errors: u64,
    pub warnings: u64,
    pub infos: u64,
}

/// Ratio statistic for operation or response coverage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageStat {
    pub covered: u64,
    pub total: u64,
    pub percent: f64,
}

impl CoverageStat {
    /// Returns `true` if the exact (unrounded) ratio is below `min_percent`.
    ///
    /// `percent` is rounded for display only; thresholds such as `--min-coverage` are lower
    /// bounds and must not pass because of that rounding (2/3 = 66.666…% is below 66.67%).
    #[must_use]
    pub fn is_below(&self, min_percent: f64) -> bool {
        if self.total == 0 {
            return 100.0 < min_percent;
        }
        // `covered * 100` is exact in integers, leaving a single rounding step in the division.
        let exact = (u128::from(self.covered) * 100) as f64 / self.total as f64;
        exact < min_percent
    }

    /// Computes percentage rounded to 2 decimal places (`100.0` when `total == 0`).
    #[must_use]
    pub fn new(covered: u64, total: u64) -> Self {
        let percent = if total == 0 {
            100.0
        } else {
            let raw = (covered as f64 / total as f64) * 100.0;
            (raw * 100.0).round() / 100.0
        };
        Self {
            covered,
            total,
            percent,
        }
    }
}

/// Specification coverage summary and per-operation breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageReport {
    pub operations: CoverageStat,
    pub responses: CoverageStat,
    pub items: Vec<CoverageItemReport>,
}

/// Per-operation coverage breakdown entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageItemReport {
    pub method: String,
    pub path: String,
    pub operation_id: Option<String>,
    pub hits: u64,
    pub responses: Vec<ResponseCoverageEntry>,
    pub undocumented_statuses: Vec<UndocumentedStatusEntry>,
}

/// Documented response status hit counter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseCoverageEntry {
    pub status: String,
    pub hits: u64,
}

/// Undocumented response status hit counter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndocumentedStatusEntry {
    pub status: u16,
    pub hits: u64,
}

/// Deduplicated finding group (grouped by fingerprint and severity).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregatedFinding {
    pub rule: String,
    pub severity: Severity,
    pub message: String,
    pub fingerprint: String,
    pub occurrences: u64,
    pub exchanges: Vec<ReportExchangeRef>,
    pub operation: Option<ReportOperationRef>,
    pub location: ReportLocation,
    pub details: Map<String, Value>,
}

/// Sample exchange reference inside `findings[].exchanges` (capped at 20 items).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportExchangeRef {
    pub seq: u64,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub source: String,
}

/// Operation reference inside `findings[].operation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportOperationRef {
    pub method: String,
    pub path: String,
    pub operation_id: Option<String>,
}

/// Location metadata inside `findings[].location`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportLocation {
    pub part: String,
    pub instance_pointer: Option<String>,
    pub spec_pointer: Option<String>,
    pub spec_line: Option<usize>,
    pub spec_column: Option<usize>,
}

/// Optional drift patch summary embedded in `report.patch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportPatch {
    pub ops: Vec<Value>,
    pub skipped: Vec<SkippedPatchItem>,
}

/// Skipped drift inference item with machine-readable reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedPatchItem {
    pub pointer: String,
    pub reason: String,
}
