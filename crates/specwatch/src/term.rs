//! Terminal report renderer using `miette` fancy snippets and `anstream` color control.

use std::fmt;
use std::io::Write;

use anstream::ColorChoice;
use miette::{
    Diagnostic, GraphicalReportHandler, GraphicalTheme, LabeledSpan, Severity as MietteSeverity,
};
use specwatch_core::check::Severity;
use specwatch_core::pointer::JsonPointer;
use specwatch_core::report::{AggregatedFinding, Report, ReportResult};
use specwatch_core::source::NamedArcSource;
use specwatch_core::spec::{Spec, SpecError};

use crate::cli::ColorWhen;

/// Resolves effective color choice honoring `--color` and the `NO_COLOR` environment variable.
#[must_use]
pub fn resolve_color_choice(when: ColorWhen) -> ColorChoice {
    if let Ok(no_color) = std::env::var("NO_COLOR")
        && !no_color.is_empty()
    {
        return ColorChoice::Never;
    }
    match when {
        ColorWhen::Auto => ColorChoice::Auto,
        ColorWhen::Always => ColorChoice::Always,
        ColorWhen::Never => ColorChoice::Never,
    }
}

/// Renders a startup [`SpecError`] to stderr, with a source snippet of the specification when
/// its text was loaded (`docs/cli-spec.md` §6.1).
pub fn render_spec_error(err: &SpecError, source: Option<&NamedArcSource>, color: ColorChoice) {
    let handler = graphical_handler(color);
    let mut rendered = String::new();
    let result = match source {
        Some(source) => handler.render_report(&mut rendered, &SpecErrorWithSource { err, source }),
        None => handler.render_report(&mut rendered, err),
    };
    if result.is_ok() {
        eprintln!("{rendered}");
    } else {
        eprintln!("spec error: {err}");
    }
}

/// Attaches the loaded specification text to a [`SpecError`] so its labels render as snippets.
struct SpecErrorWithSource<'a> {
    err: &'a SpecError,
    source: &'a NamedArcSource,
}

impl fmt::Debug for SpecErrorWithSource<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.err, f)
    }
}

impl fmt::Display for SpecErrorWithSource<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.err, f)
    }
}

impl std::error::Error for SpecErrorWithSource<'_> {}

impl Diagnostic for SpecErrorWithSource<'_> {
    fn code<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        self.err.code()
    }

    fn severity(&self) -> Option<MietteSeverity> {
        self.err.severity()
    }

    fn help<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        self.err.help()
    }

    fn url<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        self.err.url()
    }

    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        Some(self.source)
    }

    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        self.err.labels()
    }
}

/// Renders a [`Report`] in terminal format (`docs/cli-spec.md` §6.1).
pub fn write_terminal_report(
    report: &Report,
    spec: &Spec,
    writer: &mut dyn Write,
    color: ColorChoice,
    verbose: bool,
    show_uncovered: bool,
) -> std::io::Result<()> {
    let handler = graphical_handler(color);
    let named_source = spec.source.named_source();

    if !report.findings.is_empty() {
        for finding in &report.findings {
            let diag = FindingDiagnostic::new(finding, spec, named_source.clone());
            let mut rendered = String::new();
            if handler.render_report(&mut rendered, &diag).is_ok() {
                writeln!(writer, "{rendered}")?;
            } else {
                writeln!(
                    writer,
                    "[{}] {} (×{}): {}",
                    finding.severity.as_str(),
                    finding.rule,
                    finding.occurrences,
                    finding.message
                )?;
            }

            if verbose && finding.exchanges.len() > 1 {
                for ex in &finding.exchanges {
                    let status_str = ex.status.map_or_else(|| "-".to_owned(), |s| s.to_string());
                    writeln!(
                        writer,
                        "  exchange #{}: {} {} -> {} ({})",
                        ex.seq, ex.method, ex.url, status_str, ex.source
                    )?;
                }
            }
        }
    }

    if show_uncovered {
        let uncovered: Vec<_> = report
            .coverage
            .items
            .iter()
            .filter(|item| item.hits == 0)
            .collect();
        if !uncovered.is_empty() {
            writeln!(writer, "Uncovered operations ({}):", uncovered.len())?;
            for item in uncovered {
                writeln!(writer, "  - {} {}", item.method, item.path)?;
            }
            writeln!(writer)?;
        }
    }

    writeln!(
        writer,
        "Coverage: operations {}/{} ({:.1}%), responses {}/{} ({:.1}%)",
        report.coverage.operations.covered,
        report.coverage.operations.total,
        report.coverage.operations.percent,
        report.coverage.responses.covered,
        report.coverage.responses.total,
        report.coverage.responses.percent
    )?;

    let verdict = match report.summary.result {
        ReportResult::Pass => "PASS",
        ReportResult::Fail => "FAIL",
    };
    writeln!(
        writer,
        "Result: {verdict} ({} errors, {} warnings, {} infos; checked {} / {} exchanges)",
        report.summary.errors,
        report.summary.warnings,
        report.summary.infos,
        report.input.exchanges_checked,
        report.input.exchanges_total
    )?;

    Ok(())
}

fn graphical_handler(color: ColorChoice) -> GraphicalReportHandler {
    match color {
        ColorChoice::Never => GraphicalReportHandler::new_themed(GraphicalTheme::unicode_nocolor()),
        ColorChoice::Always | ColorChoice::AlwaysAnsi => {
            GraphicalReportHandler::new_themed(GraphicalTheme::unicode())
        }
        ColorChoice::Auto => {
            if anstream::AutoStream::choice(&std::io::stdout()) == ColorChoice::Never {
                GraphicalReportHandler::new_themed(GraphicalTheme::unicode_nocolor())
            } else {
                GraphicalReportHandler::new_themed(GraphicalTheme::unicode())
            }
        }
    }
}

#[derive(Debug)]
struct FindingDiagnostic {
    code: String,
    severity: MietteSeverity,
    headline: String,
    help: Option<String>,
    source: NamedArcSource,
    label: Option<LabeledSpan>,
}

impl FindingDiagnostic {
    fn new(finding: &AggregatedFinding, spec: &Spec, source: NamedArcSource) -> Self {
        let first_seq = finding
            .exchanges
            .first()
            .map_or_else(|| "spec".to_owned(), |ex| format!("#{}", ex.seq));
        let op_prefix = finding
            .operation
            .as_ref()
            .map(|op| format!("{} {} — ", op.method, op.path))
            .unwrap_or_default();
        let headline = format!(
            "{op_prefix}{} [×{}, first: {first_seq}]",
            finding.message, finding.occurrences
        );

        let help = finding
            .location
            .instance_pointer
            .as_ref()
            .map(|ptr| format!("instance pointer: {ptr} (part: {})", finding.location.part));

        let span = finding
            .location
            .spec_pointer
            .as_deref()
            .and_then(|s| s.parse::<JsonPointer>().ok())
            .and_then(|ptr| spec.source.spans.resolve_span(&ptr))
            .map(|s| trim_display_span(&spec.source.text, s));

        let label = span.map(|s| {
            let label_text = finding
                .location
                .spec_pointer
                .as_deref()
                .unwrap_or("spec location");
            LabeledSpan::at(s.to_source_span(), label_text)
        });

        let severity = match finding.severity {
            Severity::Error => MietteSeverity::Error,
            Severity::Warning => MietteSeverity::Warning,
            Severity::Info => MietteSeverity::Advice,
        };

        Self {
            code: finding.rule.clone(),
            severity,
            headline,
            help,
            source,
            label,
        }
    }
}

impl fmt::Display for FindingDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.headline)
    }
}

impl std::error::Error for FindingDiagnostic {}

impl Diagnostic for FindingDiagnostic {
    fn code<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        Some(Box::new(&self.code))
    }

    fn severity(&self) -> Option<MietteSeverity> {
        Some(self.severity)
    }

    fn help<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        self.help
            .as_deref()
            .map(|h| Box::new(h) as Box<dyn fmt::Display + 'a>)
    }

    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        self.label
            .as_ref()
            .map(|_| &self.source as &dyn miette::SourceCode)
    }

    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        self.label
            .clone()
            .map(|l| Box::new(std::iter::once(l)) as Box<dyn Iterator<Item = LabeledSpan> + '_>)
    }
}

/// Trims trailing whitespace and line breaks from a display span so `miette` does not
/// highlight the start of the next sibling YAML key when `saphyr-parser`'s block-end
/// marker sits after the trailing indentation.
fn trim_display_span(
    src: &str,
    span: specwatch_core::source::Span,
) -> specwatch_core::source::Span {
    let start = span.start.min(src.len());
    let end = span.end.min(src.len());
    if start >= end {
        return specwatch_core::source::Span::new(start, end);
    }
    let trimmed_len = src[start..end].trim_end().len();
    specwatch_core::source::Span::new(start, start + trimmed_len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use specwatch_core::source::Span;

    #[test]
    fn trim_display_span_excludes_trailing_newline_and_next_line_indent() {
        let src = "        id:\n          type: integer   # numeric identifier\n        name:\n";
        let start = src.find("type: integer").unwrap();
        let end = src.find("name:").unwrap();
        let trimmed = trim_display_span(src, Span::new(start, end));
        assert_eq!(
            &src[trimmed.start..trimmed.end],
            "type: integer   # numeric identifier"
        );
    }
}
