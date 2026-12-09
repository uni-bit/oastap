//! Clap CLI argument definitions and strict size/duration value parsers (`docs/cli-spec.md`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use specwatch_core::infer::{DriftKind, NullableStyle};
use specwatch_core::report::FailOnLevel;
use specwatch_core::spec::ExternalRefPolicy;

const MAX_WORKERS: usize = 256;
const MAX_QUEUE_CAPACITY: usize = 1_048_576;
const MAX_PENDING_EXCHANGES: usize = 16_777_216;

/// Root CLI command structure.
#[derive(Debug, Parser)]
#[command(
    name = "specwatch",
    version = specwatch_core::VERSION,
    about = "OpenAPI 3.1 native contract verification proxy and traffic-driven spec patch CLI",
    propagate_version = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    pub fn quiet_level(&self) -> bool {
        match &self.command {
            Command::Verify(a) => a.common.quiet,
            Command::Proxy(a) => a.common.quiet,
            Command::Coverage(a) => a.common.quiet,
            Command::Patch(a) => a.quiet,
            Command::Explain(_) | Command::Completions(_) => false,
        }
    }

    pub fn verbose_level(&self) -> u8 {
        match &self.command {
            Command::Verify(a) => a.common.verbose,
            Command::Proxy(a) => a.common.verbose,
            Command::Coverage(a) => a.common.verbose,
            Command::Patch(a) => a.verbose,
            Command::Explain(_) | Command::Completions(_) => 0,
        }
    }

    pub fn color_when(&self) -> ColorWhen {
        match &self.command {
            Command::Verify(a) => a.common.color,
            Command::Proxy(a) => a.common.color,
            Command::Coverage(a) => a.common.color,
            Command::Patch(a) => a.color,
            Command::Explain(_) | Command::Completions(_) => ColorWhen::Auto,
        }
    }
}

/// Top-level subcommands (`docs/cli-spec.md` §1).
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Verify HAR 1.2 traffic files against an OpenAPI 3.0/3.1 specification.
    Verify(VerifyArgs),
    /// Run a transparent HTTP/1.1 reverse proxy to verify live traffic.
    Proxy(Box<ProxyArgs>),
    /// Infer spec drift from HAR 1.2 traffic and emit minimal patches.
    Patch(PatchArgs),
    /// Compute specification coverage from HAR 1.2 traffic (verify preset).
    Coverage(CoverageArgs),
    /// Show detailed documentation for a specwatch rule ID.
    Explain(ExplainArgs),
    /// Generate shell completion scripts to stdout.
    Completions(CompletionsArgs),
}

/// Output format for stdout or `--report FMT=PATH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Terminal,
    Json,
    Sarif,
    Markdown,
}

/// Failure threshold CLI enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliFailOn {
    Error,
    Warning,
    Info,
    Never,
}

impl From<CliFailOn> for FailOnLevel {
    fn from(value: CliFailOn) -> Self {
        match value {
            CliFailOn::Error => Self::Error,
            CliFailOn::Warning => Self::Warning,
            CliFailOn::Info => Self::Info,
            CliFailOn::Never => Self::Never,
        }
    }
}

/// External `$ref` handling policy CLI enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliExternalRefs {
    Error,
    Skip,
}

impl From<CliExternalRefs> for ExternalRefPolicy {
    fn from(value: CliExternalRefs) -> Self {
        match value {
            CliExternalRefs::Error => Self::Error,
            CliExternalRefs::Skip => Self::Skip,
        }
    }
}

/// Terminal color preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorWhen {
    Auto,
    Always,
    Never,
}

/// Parsed `--report <FMT>=<PATH>` target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportTarget {
    pub format: OutputFormat,
    pub path: PathBuf,
}

/// Common arguments shared by `verify`, `proxy`, and `coverage` (`docs/cli-spec.md` §3).
#[derive(Debug, Args)]
pub struct CommonArgs {
    /// Path to OpenAPI 3.0/3.1 specification (`.yaml`, `.yml`, or `.json`).
    #[arg(short = 's', long = "spec", env = "SPECWATCH_SPEC")]
    pub spec: PathBuf,

    /// Base path prefix stripped before routing (overrides `servers[*].url`).
    #[arg(long = "base-path", env = "SPECWATCH_BASE_PATH")]
    pub base_path: Option<String>,

    /// Report format printed to stdout.
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Terminal)]
    pub format: OutputFormat,

    /// Write additional report files (`FMT=PATH`, e.g. `sarif=specwatch.sarif`).
    #[arg(long = "report", value_parser = parse_report_target)]
    pub reports: Vec<ReportTarget>,

    /// Minimum severity that causes exit code 1 (command-specific default when omitted).
    #[arg(long = "fail-on", env = "SPECWATCH_FAIL_ON", value_enum)]
    pub fail_on: Option<CliFailOn>,

    /// Minimum operation coverage percentage (0.0..=100.0).
    #[arg(long = "min-coverage", value_parser = parse_percentage)]
    pub min_coverage: Option<f64>,

    /// Minimum response status coverage percentage (0.0..=100.0).
    #[arg(long = "min-response-coverage", value_parser = parse_percentage)]
    pub min_response_coverage: Option<f64>,

    /// Ignore rules matching exact code or trailing `*` prefix (e.g. `SW-RES-*`).
    #[arg(long = "ignore-rule")]
    pub ignore_rules: Vec<String>,

    /// Skip requests whose path starts with this prefix (repeatable, e.g. `/health`).
    #[arg(long = "skip-path")]
    pub skip_paths: Vec<String>,

    /// Enforce JSON Schema `format` keywords as assertions.
    #[arg(long = "validate-formats")]
    pub validate_formats: bool,

    /// Maximum captured body size per HTTP message (default: 1MiB).
    #[arg(long = "max-body-size", default_value = "1MiB", value_parser = parse_byte_size)]
    pub max_body_size: u64,

    /// Maximum schema validation errors reported per message body (1..=1000).
    #[arg(long = "max-errors-per-body", default_value_t = 20, value_parser = parse_max_errors)]
    pub max_errors_per_body: usize,

    /// External `$ref` policy (`error` or `skip`).
    #[arg(long = "external-refs", value_enum, default_value_t = CliExternalRefs::Error)]
    pub external_refs: CliExternalRefs,

    /// Downgrade schema compile failures to warnings instead of exit 3.
    #[arg(long = "lenient-spec")]
    pub lenient_spec: bool,

    /// Colorize terminal output (`auto`, `always`, `never`).
    #[arg(long = "color", value_enum, default_value_t = ColorWhen::Auto)]
    pub color: ColorWhen,

    /// Suppress non-error log messages.
    #[arg(short = 'q', long = "quiet")]
    pub quiet: bool,

    /// Increase verbosity (`-v` expands all finding occurrences and enables info logs).
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count)]
    pub verbose: u8,
}

/// Arguments for `specwatch verify`.
#[derive(Debug, Args)]
pub struct VerifyArgs {
    #[command(flatten)]
    pub common: CommonArgs,

    /// Filter HAR entries by URL prefix (repeatable, OR match).
    #[arg(long = "base-url")]
    pub base_urls: Vec<String>,

    /// Fail if no selected HAR exchanges were checked, or selected traffic was incompletely captured.
    #[arg(long)]
    pub require_complete: bool,

    /// Include CORS preflight (`OPTIONS` + `Access-Control-Request-Method`) requests.
    #[arg(long = "include-preflight")]
    pub include_preflight: bool,

    /// Maximum HAR file size (default: 512MiB).
    #[arg(long = "max-har-size", default_value = "512MiB", value_parser = parse_byte_size)]
    pub max_har_size: u64,

    /// One or more HAR 1.2 files (or `-` to read from stdin).
    #[arg(required = true)]
    pub har_files: Vec<String>,
}

/// Arguments for `specwatch coverage`.
#[derive(Debug, Args)]
pub struct CoverageArgs {
    #[command(flatten)]
    pub common: CommonArgs,

    /// List uncovered operations in terminal and markdown output.
    #[arg(long = "show-uncovered")]
    pub show_uncovered: bool,

    /// Filter HAR entries by URL prefix (repeatable, OR match).
    #[arg(long = "base-url")]
    pub base_urls: Vec<String>,

    /// Fail if no selected HAR exchanges were checked, or selected traffic was incompletely captured.
    #[arg(long)]
    pub require_complete: bool,

    /// Include CORS preflight requests.
    #[arg(long = "include-preflight")]
    pub include_preflight: bool,

    /// Maximum HAR file size (default: 512MiB).
    #[arg(long = "max-har-size", default_value = "512MiB", value_parser = parse_byte_size)]
    pub max_har_size: u64,

    /// One or more HAR 1.2 files (or `-` to read from stdin).
    #[arg(required = true)]
    pub har_files: Vec<String>,
}

/// `--live` stderr output mode for `proxy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LiveArg {
    /// Print error/warning findings as they are detected.
    Violations,
    /// Print every exchange and every finding.
    All,
    /// Print nothing while running.
    Off,
}

/// Arguments for `specwatch proxy`.
#[derive(Debug, Args)]
pub struct ProxyArgs {
    #[command(flatten)]
    pub common: CommonArgs,

    /// Upstream HTTP server URL (`http://host[:port]` only; no path/query/https).
    #[arg(long = "upstream")]
    pub upstream: String,

    /// Local address to bind (default: `127.0.0.1:8787`, use `:0` for ephemeral port).
    #[arg(long = "listen", default_value = "127.0.0.1:8787")]
    pub listen: String,

    /// Atomically write the bound proxy URL to this path once listening.
    #[arg(long = "ready-file")]
    pub ready_file: Option<PathBuf>,

    /// Preserve incoming `Host` header instead of rewriting to upstream authority.
    #[arg(long = "preserve-host")]
    pub preserve_host: bool,

    /// Upstream request timeout (default: 60s).
    #[arg(long = "upstream-timeout", default_value = "60s", value_parser = parse_duration)]
    pub upstream_timeout: Duration,

    /// Verification worker threads (1..=256; default: min(available_parallelism, 4)).
    #[arg(long = "workers", value_parser = parse_workers)]
    pub workers: Option<usize>,

    /// Verification queue capacity (1..=1048576; default: 1024).
    #[arg(long = "queue-capacity", default_value_t = 1024, value_parser = parse_queue_capacity)]
    pub queue_capacity: usize,

    /// Total body capture memory budget (default: 256MiB).
    #[arg(long = "capture-budget", default_value = "256MiB", value_parser = parse_byte_size)]
    pub capture_budget: u64,

    /// Maximum pending exchanges before dropping (1..=16777216; default: 65536).
    #[arg(long = "max-pending", default_value_t = 65536, value_parser = parse_max_pending)]
    pub max_pending: usize,

    /// Graceful shutdown drain timeout (default: 10s).
    #[arg(long = "drain-timeout", default_value = "10s", value_parser = parse_duration)]
    pub drain_timeout: Duration,

    /// Shut down automatically after this duration.
    #[arg(long = "max-duration", value_parser = parse_duration)]
    pub max_duration: Option<Duration>,

    /// Live stderr output while proxying (`violations`, `all`, `off`).
    #[arg(long = "live", value_enum, default_value_t = LiveArg::Violations)]
    pub live: LiveArg,

    /// Save observed traffic as a HAR 1.2 file (sensitive headers redacted).
    #[arg(long = "har-out")]
    pub har_out: Option<PathBuf>,

    /// Additional header to redact in `--har-out` (case-insensitive, repeatable).
    #[arg(long = "redact-header")]
    pub redact_headers: Vec<String>,

    /// Clear the default redaction list (`authorization`, `cookie`, `set-cookie`, `proxy-authorization`).
    #[arg(long = "no-default-redactions")]
    pub no_default_redactions: bool,

    /// Write the inferred spec patch here on shutdown.
    #[arg(long = "patch-out")]
    pub patch_out: Option<PathBuf>,

    /// Format of `--patch-out` (default: `json-patch` for `.json` paths, otherwise `diff`).
    #[arg(long = "patch-format", value_enum, requires = "patch_out")]
    pub patch_format: Option<ProxyPatchFormat>,

    /// Environment variable receiving the proxy URL for `-- <CMD>` (repeatable; default `SPECWATCH_PROXY_URL`).
    #[arg(long = "export-env")]
    pub export_env: Vec<String>,

    /// Optional child command to run against the proxy (`-- <CMD> [ARGS]...`).
    #[arg(last = true)]
    pub child_cmd: Vec<String>,
}

impl ProxyArgs {
    /// Parses `--upstream` into its `host[:port]` authority, enforcing the MVP constraint
    /// `http://host[:port]` without path, query, or fragment (case-insensitive scheme and an
    /// optional single trailing `/` are accepted).
    pub fn upstream_authority(&self) -> Result<http::uri::Authority, String> {
        let trimmed = self.upstream.trim();
        if trimmed.len() < 7 || !trimmed[..7].eq_ignore_ascii_case("http://") {
            return Err(format!(
                "`--upstream` must use `http://` scheme (TLS upstream is not supported in MVP): `{}`",
                self.upstream
            ));
        }
        let rest = &trimmed[7..];
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        if rest.is_empty() || rest.contains('/') || rest.contains('?') || rest.contains('#') {
            return Err(format!(
                "`--upstream` must be `http://host[:port]` with no path, query, or fragment: `{}`",
                self.upstream
            ));
        }
        if rest.contains('@') {
            return Err(format!(
                "`--upstream` must not contain user information: `{}`",
                self.upstream
            ));
        }
        let authority: http::uri::Authority = rest
            .parse()
            .map_err(|err| format!("invalid `--upstream` authority `{rest}`: {err}"))?;
        if let Some(port_part) = extract_port_str(rest)
            && (port_part.is_empty() || port_part.parse::<u16>().is_err())
        {
            return Err(format!(
                "invalid `--upstream` port `{port_part}` (expected 0..=65535): `{}`",
                self.upstream
            ));
        }
        Ok(authority)
    }

    /// Parses `--listen` as a socket address (e.g. `127.0.0.1:0` or `localhost:8787`).
    pub fn listen_addr(&self) -> Result<SocketAddr, String> {
        let trimmed = self.listen.trim();
        if let Ok(addr) = trimmed.parse::<SocketAddr>() {
            return Ok(addr);
        }
        if let Some((host, port_str)) = trimmed.rsplit_once(':')
            && host.eq_ignore_ascii_case("localhost")
            && let Ok(port) = port_str.parse::<u16>()
        {
            return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
        }
        Err(format!(
            "invalid `--listen` address `{}` (expected IP:PORT or localhost:PORT)",
            self.listen
        ))
    }
}

/// Extracts the raw port substring after the host delimiter (handling bracketed IPv6 literals).
fn extract_port_str(authority: &str) -> Option<&str> {
    if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        rest[close + 1..].strip_prefix(':')
    } else {
        authority.split_once(':').map(|(_, port)| port)
    }
}

/// `--patch-format` for `specwatch patch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PatchFormat {
    /// Unified Diff of the surgically edited specification.
    Diff,
    /// RFC 6902 JSON Patch document.
    JsonPatch,
    /// The full patched specification text.
    Patched,
}

/// `--patch-format` for `specwatch proxy --patch-out`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProxyPatchFormat {
    /// Unified Diff of the surgically edited specification.
    Diff,
    /// RFC 6902 JSON Patch document.
    JsonPatch,
}

/// `--nullable-style` CLI enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliNullableStyle {
    /// OpenAPI 3.0: `nullable: true`; 3.1: `type: [..., "null"]`.
    Auto,
    /// Always `type: [..., "null"]`.
    TypeArray,
    /// Always `nullable: true`.
    Nullable,
}

impl From<CliNullableStyle> for NullableStyle {
    fn from(value: CliNullableStyle) -> Self {
        match value {
            CliNullableStyle::Auto => Self::Auto,
            CliNullableStyle::TypeArray => Self::TypeArray,
            CliNullableStyle::Nullable => Self::Nullable,
        }
    }
}

/// Arguments for `specwatch patch`.
#[derive(Debug, Args)]
pub struct PatchArgs {
    /// Path to OpenAPI 3.0/3.1 specification.
    #[arg(short = 's', long = "spec", env = "SPECWATCH_SPEC")]
    pub spec: PathBuf,

    /// Base path prefix stripped before routing (overrides `servers[*].url`).
    #[arg(long = "base-path", env = "SPECWATCH_BASE_PATH")]
    pub base_path: Option<String>,

    /// Report format accepted for common-option parity (stdout remains the patch body).
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Terminal)]
    pub format: OutputFormat,

    /// Write additional report files (`FMT=PATH`, e.g. `json=report.json`).
    #[arg(long = "report", value_parser = parse_report_target)]
    pub reports: Vec<ReportTarget>,

    /// Patch output format.
    #[arg(long = "patch-format", value_enum, default_value_t = PatchFormat::Diff)]
    pub patch_format: PatchFormat,

    /// Write patched specification back to disk atomically (conflicts with `--check`).
    #[arg(long = "write", conflicts_with = "check")]
    pub write: bool,

    /// Exit with code 1 if any applicable drift patch is generated.
    #[arg(long = "check", conflicts_with = "write")]
    pub check: bool,

    /// Comma-separated drift kinds to patch (`property`, `nullable`, `type`, `required`, `status`).
    #[arg(long = "only", value_delimiter = ',', value_parser = parse_drift_kind)]
    pub only: Vec<DriftKind>,

    /// How `null` is added to typed schemas.
    #[arg(long = "nullable-style", value_enum, default_value_t = CliNullableStyle::Auto)]
    pub nullable_style: CliNullableStyle,

    /// Minimum observations required to remove `required` keys or add a status.
    #[arg(long = "min-samples", default_value_t = 1, value_parser = parse_positive_u64)]
    pub min_samples: u64,

    /// Maximum new properties per object before it is treated as a dictionary.
    #[arg(long = "max-new-properties", default_value_t = 50, value_parser = parse_positive_usize)]
    pub max_new_properties: usize,

    /// Generate `required` for newly added objects from always-present keys.
    #[arg(long = "infer-required")]
    pub infer_required: bool,

    /// Ignore rules matching exact code or trailing `*` prefix (e.g. `SW-RES-*`).
    #[arg(long = "ignore-rule")]
    pub ignore_rules: Vec<String>,

    /// Skip requests whose path starts with this prefix (repeatable).
    #[arg(long = "skip-path")]
    pub skip_paths: Vec<String>,

    /// Enforce JSON Schema `format` keywords as assertions.
    #[arg(long = "validate-formats")]
    pub validate_formats: bool,

    /// Maximum captured body size per HTTP message (default: 1MiB).
    #[arg(long = "max-body-size", default_value = "1MiB", value_parser = parse_byte_size)]
    pub max_body_size: u64,

    /// Maximum schema validation errors reported per message body (1..=1000).
    #[arg(long = "max-errors-per-body", default_value_t = 20, value_parser = parse_max_errors)]
    pub max_errors_per_body: usize,

    /// External `$ref` policy (`error` or `skip`).
    #[arg(long = "external-refs", value_enum, default_value_t = CliExternalRefs::Error)]
    pub external_refs: CliExternalRefs,

    /// Downgrade schema compile failures to warnings instead of exit 3.
    #[arg(long = "lenient-spec")]
    pub lenient_spec: bool,

    /// Filter HAR entries by URL prefix (repeatable, OR match).
    #[arg(long = "base-url")]
    pub base_urls: Vec<String>,

    /// Include CORS preflight requests.
    #[arg(long = "include-preflight")]
    pub include_preflight: bool,

    /// Maximum HAR file size (default: 512MiB).
    #[arg(long = "max-har-size", default_value = "512MiB", value_parser = parse_byte_size)]
    pub max_har_size: u64,

    /// Colorize terminal output (`auto`, `always`, `never`).
    #[arg(long = "color", value_enum, default_value_t = ColorWhen::Auto)]
    pub color: ColorWhen,

    /// Suppress non-error log messages.
    #[arg(short = 'q', long = "quiet")]
    pub quiet: bool,

    /// Increase verbosity.
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count)]
    pub verbose: u8,

    /// One or more HAR 1.2 files (or `-` to read from stdin).
    #[arg(required = true)]
    pub har_files: Vec<String>,
}

/// Arguments for `specwatch explain`.
#[derive(Debug, Args)]
pub struct ExplainArgs {
    /// Rule code to explain (e.g. `SW-RES-BODY-SCHEMA`), or `--list` to list all 24 rules.
    pub rule_id: Option<String>,

    /// List all supported rule IDs.
    #[arg(long = "list")]
    pub list: bool,
}

/// Arguments for `specwatch completions`.
#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// Target shell for completion script generation.
    #[arg(value_enum)]
    pub shell: Shell,
}

/// Parses byte size strings per `docs/cli-spec.md` §2.1 (case-insensitive, positive integer).
pub fn parse_byte_size(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("byte size cannot be empty".to_owned());
    }

    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (num_part, unit_part) = trimmed.split_at(split_idx);
    if num_part.is_empty() {
        return Err(format!(
            "invalid byte size `{raw}`: expected positive integer"
        ));
    }

    let num: u64 = num_part
        .parse()
        .map_err(|_| format!("byte size `{raw}` overflows 64-bit unsigned integer"))?;
    if num == 0 {
        return Err(format!("byte size `{raw}` must be greater than 0"));
    }

    let multiplier: u64 = match unit_part.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" => 1_000,
        "kib" => 1_024,
        "m" | "mb" => 1_000_000,
        "mib" => 1_048_576,
        "g" | "gb" => 1_000_000_000,
        "gib" => 1_073_741_824,
        other => return Err(format!("unknown byte size unit `{other}` in `{raw}`")),
    };

    num.checked_mul(multiplier)
        .ok_or_else(|| format!("byte size `{raw}` overflows 64-bit unsigned integer"))
}

/// Parses duration strings per `docs/cli-spec.md` §2.2 (`ms`, `s`, `m`, `h`; non-zero).
pub fn parse_duration(raw: &str) -> Result<Duration, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("duration cannot be empty".to_owned());
    }

    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (num_part, unit_part) = trimmed.split_at(split_idx);
    if num_part.is_empty() {
        return Err(format!(
            "invalid duration `{raw}`: expected positive integer"
        ));
    }

    let num: u64 = num_part
        .parse()
        .map_err(|_| format!("duration `{raw}` overflows 64-bit unsigned integer"))?;
    if num == 0 {
        return Err(format!("duration `{raw}` must be greater than 0"));
    }

    match unit_part.trim() {
        "ms" => Ok(Duration::from_millis(num)),
        "s" => Ok(Duration::from_secs(num)),
        "m" => num
            .checked_mul(60)
            .map(Duration::from_secs)
            .ok_or_else(|| format!("duration `{raw}` overflows")),
        "h" => num
            .checked_mul(3600)
            .map(Duration::from_secs)
            .ok_or_else(|| format!("duration `{raw}` overflows")),
        "" => Err(format!(
            "duration `{raw}` requires a unit (`ms`, `s`, `m`, or `h`)"
        )),
        other => Err(format!("unknown duration unit `{other}` in `{raw}`")),
    }
}

fn parse_percentage(raw: &str) -> Result<f64, String> {
    let val: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid percentage `{raw}`"))?;
    if !val.is_finite() || !(0.0..=100.0).contains(&val) {
        return Err(format!("percentage `{raw}` must be between 0.0 and 100.0"));
    }
    Ok(val)
}

fn parse_drift_kind(raw: &str) -> Result<DriftKind, String> {
    DriftKind::parse(raw).ok_or_else(|| {
        format!("unknown drift kind `{raw}` (expected property, nullable, type, required, status)")
    })
}

fn parse_positive_u64(raw: &str) -> Result<u64, String> {
    let val: u64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid positive integer `{raw}`"))?;
    if val == 0 {
        return Err(format!("value must be greater than 0, got `{raw}`"));
    }
    Ok(val)
}

fn parse_positive_usize(raw: &str) -> Result<usize, String> {
    let val: usize = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid positive integer `{raw}`"))?;
    if val == 0 {
        return Err(format!("value must be greater than 0, got `{raw}`"));
    }
    Ok(val)
}

fn parse_bounded_usize(raw: &str, flag: &str, max: usize) -> Result<usize, String> {
    let val = parse_positive_usize(raw)?;
    if val > max {
        return Err(format!("`{flag}` must be in 1..={max}, got {val}"));
    }
    Ok(val)
}

fn parse_workers(raw: &str) -> Result<usize, String> {
    parse_bounded_usize(raw, "--workers", MAX_WORKERS)
}

fn parse_queue_capacity(raw: &str) -> Result<usize, String> {
    parse_bounded_usize(raw, "--queue-capacity", MAX_QUEUE_CAPACITY)
}

fn parse_max_pending(raw: &str) -> Result<usize, String> {
    parse_bounded_usize(raw, "--max-pending", MAX_PENDING_EXCHANGES)
}

fn parse_max_errors(raw: &str) -> Result<usize, String> {
    let val: usize = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid integer `{raw}`"))?;
    if !(1..=1000).contains(&val) {
        return Err(format!(
            "`--max-errors-per-body` must be in 1..=1000, got {val}"
        ));
    }
    Ok(val)
}

fn parse_report_target(raw: &str) -> Result<ReportTarget, String> {
    let Some((fmt_str, path_str)) = raw.split_once('=') else {
        return Err(format!(
            "invalid `--report` value `{raw}`: expected `<FMT>=<PATH>` (e.g. `sarif=out.sarif`)"
        ));
    };
    if path_str.trim().is_empty() {
        return Err(format!("`--report` path cannot be empty in `{raw}`"));
    }
    let format = OutputFormat::from_str(fmt_str.trim(), true)
        .map_err(|_| format!("unknown report format `{fmt_str}` in `{raw}`"))?;
    Ok(ReportTarget {
        format,
        path: PathBuf::from(path_str),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_byte_sizes_and_rejects_invalid() {
        assert_eq!(parse_byte_size("512").unwrap(), 512);
        assert_eq!(parse_byte_size("1KiB").unwrap(), 1024);
        assert_eq!(parse_byte_size("1kb").unwrap(), 1000);
        assert_eq!(parse_byte_size("2MiB").unwrap(), 2 * 1024 * 1024);
        assert_eq!(parse_byte_size("1gb").unwrap(), 1_000_000_000);
        assert!(parse_byte_size("0").is_err());
        assert!(parse_byte_size("-10").is_err());
        assert!(parse_byte_size("10tb").is_err());
    }

    #[test]
    fn parses_durations_and_rejects_invalid() {
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3600));
        assert!(parse_duration("0s").is_err());
        assert!(parse_duration("10").is_err());
        assert!(parse_duration("5d").is_err());
    }

    #[test]
    fn validates_upstream_authority_and_listen_addr() {
        let parse_proxy = |upstream: &str, listen: &str| {
            let cli = Cli::try_parse_from([
                "specwatch",
                "proxy",
                "--spec",
                "openapi.yaml",
                "--upstream",
                upstream,
                "--listen",
                listen,
            ])
            .unwrap();
            let Command::Proxy(args) = cli.command else {
                unreachable!();
            };
            args
        };

        let ok = parse_proxy("HTTP://localhost:3000/", "localhost:8787");
        assert_eq!(ok.upstream_authority().unwrap().as_str(), "localhost:3000");
        assert_eq!(
            ok.listen_addr().unwrap(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8787)
        );

        let bad_port = parse_proxy("http://localhost:65536", "127.0.0.1:0");
        assert!(bad_port.upstream_authority().is_err());

        let with_path = parse_proxy("http://localhost:3000/api", "127.0.0.1:0");
        assert!(with_path.upstream_authority().is_err());

        assert!(parse_workers("0").is_err());
        assert!(parse_workers("257").is_err());
        assert_eq!(parse_workers("4").unwrap(), 4);
        assert!(parse_queue_capacity("2000000").is_err());
    }
}
