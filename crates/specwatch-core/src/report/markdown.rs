//! Markdown reporter (`docs/cli-spec.md` §6.4) tailored for `$GITHUB_STEP_SUMMARY` and PR comments.

use std::io::Write;

use super::Reporter;
use super::model::{Report, ReportResult};

const MAX_FINDINGS_PER_SECTION: usize = 50;

/// Formats a [`Report`] as GitHub-flavored Markdown.
#[derive(Debug, Clone, Copy, Default)]
pub struct MarkdownReporter {
    pub show_uncovered: bool,
}

impl Reporter for MarkdownReporter {
    fn write_report(&self, report: &Report, writer: &mut dyn Write) -> std::io::Result<()> {
        let verdict = match report.summary.result {
            ReportResult::Pass => "PASS",
            ReportResult::Fail => "FAIL",
        };

        writeln!(writer, "## specwatch Contract Verification — {verdict}")?;
        writeln!(writer)?;
        writeln!(writer, "| Metric | Value |")?;
        writeln!(writer, "| --- | --- |")?;
        writeln!(
            writer,
            "| Spec | `{}` (OpenAPI {}) |",
            report.spec.path, report.spec.openapi
        )?;
        writeln!(
            writer,
            "| Exchanges | {} checked / {} total ({} skipped) |",
            report.input.exchanges_checked,
            report.input.exchanges_total,
            report.input.exchanges_skipped
        )?;
        writeln!(
            writer,
            "| Findings | {} errors, {} warnings, {} infos (fail-on: `{}`) |",
            report.summary.errors,
            report.summary.warnings,
            report.summary.infos,
            report.summary.fail_on.as_str()
        )?;
        writeln!(
            writer,
            "| Operation Coverage | {:.1}% ({}/{}) |",
            report.coverage.operations.percent,
            report.coverage.operations.covered,
            report.coverage.operations.total
        )?;
        writeln!(
            writer,
            "| Response Coverage | {:.1}% ({}/{}) |",
            report.coverage.responses.percent,
            report.coverage.responses.covered,
            report.coverage.responses.total
        )?;

        if !report.findings.is_empty() {
            writeln!(writer)?;
            writeln!(
                writer,
                "<details>\n<summary>Findings ({} groups)</summary>\n",
                report.findings.len()
            )?;
            writeln!(writer, "| Severity | Rule | Location | Count | Message |")?;
            writeln!(writer, "| --- | --- | --- | ---: | --- |")?;

            for finding in report.findings.iter().take(MAX_FINDINGS_PER_SECTION) {
                let loc = finding
                    .location
                    .instance_pointer
                    .as_deref()
                    .or(finding.location.spec_pointer.as_deref())
                    .unwrap_or(finding.location.part.as_str());
                let op_label = finding
                    .operation
                    .as_ref()
                    .map(|op| format!("`{} {}` ", op.method, op.path))
                    .unwrap_or_default();
                let clean_msg = finding.message.replace('|', "\\|").replace('\n', " ");
                writeln!(
                    writer,
                    "| `{}` | `{}` | {}`{}` | {} | {} |",
                    finding.severity.as_str(),
                    finding.rule,
                    op_label,
                    loc,
                    finding.occurrences,
                    clean_msg
                )?;
            }

            if report.findings.len() > MAX_FINDINGS_PER_SECTION {
                writeln!(
                    writer,
                    "\n_... {} additional finding group(s) omitted._",
                    report.findings.len() - MAX_FINDINGS_PER_SECTION
                )?;
            }
            writeln!(writer, "\n</details>")?;
        }

        let uncovered: Vec<_> = report
            .coverage
            .items
            .iter()
            .filter(|item| item.hits == 0)
            .collect();

        if (self.show_uncovered || !uncovered.is_empty()) && !uncovered.is_empty() {
            writeln!(writer)?;
            writeln!(
                writer,
                "<details>\n<summary>Uncovered Operations ({})</summary>\n",
                uncovered.len()
            )?;
            for item in uncovered.iter().take(MAX_FINDINGS_PER_SECTION) {
                writeln!(writer, "- `{} {}`", item.method, item.path)?;
            }
            if uncovered.len() > MAX_FINDINGS_PER_SECTION {
                writeln!(
                    writer,
                    "\n_... {} additional uncovered operation(s) omitted._",
                    uncovered.len() - MAX_FINDINGS_PER_SECTION
                )?;
            }
            writeln!(writer, "\n</details>")?;
        }

        Ok(())
    }
}
