//! Structured report data model and deterministic formatters (JSON, SARIF 2.1.0, Markdown).
//!
//! Terminal rendering with ANSI color and `miette` fancy snippets is isolated in the binary
//! crate (`crates/specwatch/src/term.rs`) per `AGENTS.md` §3.

pub mod json;
pub mod markdown;
pub mod model;
pub mod sarif;

use std::io::Write;

pub use json::JsonReporter;
pub use markdown::MarkdownReporter;
pub use model::{
    AggregatedFinding, CoverageItemReport, CoverageReport, CoverageStat, FailOnLevel, InputKind,
    InputReport, Report, ReportExchangeRef, ReportLocation, ReportOperationRef, ReportPatch,
    ReportResult, SkippedPatchItem, SpecReport, SummaryReport, ToolReport,
};
pub use sarif::{SarifReporter, render_spec_error_sarif};

/// Trait implemented by pure report formatters.
pub trait Reporter {
    /// Writes a formatted representation of `report` into `writer`.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if writing fails.
    fn write_report(&self, report: &Report, writer: &mut dyn Write) -> std::io::Result<()>;
}
