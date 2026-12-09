//! Specification loading errors, options, and non-fatal spec warnings.

use miette::{Diagnostic, SourceSpan};
use thiserror::Error;

use crate::pointer::JsonPointer;
use crate::source::{SourceError, Span};

/// Policy for handling external `$ref` values (those not starting with `#`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExternalRefPolicy {
    /// Reject external `$ref`s at startup with `SpecError::ExternalRef` (`exit 3`).
    #[default]
    Error,
    /// Treat external `$ref` targets as Any (`true`) and emit an `OT-SPEC-UNSUPPORTED` warning.
    Skip,
}

/// Options controlling how an OpenAPI specification is loaded and compiled.
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// Optional `--base-path` override; when set, `servers[*].url` paths are ignored.
    pub base_path: Option<String>,
    /// Policy for external `$ref`s (default: `Error`).
    pub external_refs: ExternalRefPolicy,
    /// When `true`, schema compilation failures downgrade to warnings instead of `exit 3`.
    pub lenient_spec: bool,
    /// When `true`, JSON Schema `format` keywords are enforced as assertions (`--validate-formats`).
    pub validate_formats: bool,
}

/// Non-fatal specification warning collected during spec loading or schema compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecWarning {
    pub message: String,
    pub pointer: Option<JsonPointer>,
    pub span: Option<Span>,
    /// `true` emits `Severity::Warning` (e.g., `--external-refs skip`, non-2020-12 dialect,
    /// `--lenient-spec`), while `false` emits `Severity::Info` (e.g., unsupported parameter style).
    pub is_warning_severity: bool,
}

/// Errors produced while loading, resolving, normalizing, or compiling an OpenAPI specification.
#[derive(Debug, Error, Diagnostic)]
pub enum SpecError {
    #[error(transparent)]
    #[diagnostic(transparent)]
    Source(#[from] SourceError),

    #[error("failed to read specification file `{path}`: {message}")]
    #[diagnostic(code(SW_SPEC_IO))]
    IoError { path: String, message: String },

    #[error("specification root must be a YAML/JSON object")]
    #[diagnostic(code(SW_SPEC_INVALID_ROOT))]
    InvalidRootType {
        #[label("expected an object here")]
        span: Option<SourceSpan>,
    },

    #[error("missing required top-level `openapi` version field")]
    #[diagnostic(code(SW_SPEC_UNSUPPORTED_VERSION))]
    MissingOpenApiVersion,

    #[error("unsupported OpenAPI version `{found}`; only OpenAPI 3.0.x and 3.1.x are supported")]
    #[diagnostic(code(SW_SPEC_UNSUPPORTED_VERSION))]
    UnsupportedVersion {
        found: String,
        #[label("unsupported version here")]
        span: Option<SourceSpan>,
    },

    #[error("invalid OpenAPI structure at `{pointer}`: {message}")]
    #[diagnostic(code(SW_SPEC_INVALID_STRUCTURE))]
    InvalidStructure {
        pointer: String,
        message: String,
        #[label("invalid structure here")]
        span: Option<SourceSpan>,
    },

    #[error("unresolved `$ref` `{reference}` at `{pointer}`")]
    #[diagnostic(code(SW_SPEC_UNRESOLVED_REF))]
    UnresolvedRef {
        reference: String,
        pointer: String,
        #[label("unresolved `$ref` here")]
        span: Option<SourceSpan>,
    },

    #[error(
        "external `$ref` `{reference}` at `{pointer}` is not allowed (pass `--external-refs skip` to ignore)"
    )]
    #[diagnostic(code(SW_SPEC_EXTERNAL_REF))]
    ExternalRef {
        reference: String,
        pointer: String,
        #[label("external `$ref` here")]
        span: Option<SourceSpan>,
    },

    #[error("circular `$ref` detected at `{pointer}`: {}", cycle.join(" -> "))]
    #[diagnostic(code(SW_SPEC_REF_CYCLE))]
    RefCycle {
        pointer: String,
        cycle: Vec<String>,
        #[label("reference cycle starts here")]
        span: Option<SourceSpan>,
    },

    #[error("`$ref` chain at `{pointer}` exceeded maximum depth of {max_depth}")]
    #[diagnostic(code(SW_SPEC_REF_DEPTH))]
    RefDepthExceeded {
        pointer: String,
        max_depth: usize,
        #[label("maximum `$ref` depth exceeded here")]
        span: Option<SourceSpan>,
    },

    #[error("pure schema alias cycle detected at `{pointer}`: {}", cycle.join(" -> "))]
    #[diagnostic(code(SW_SPEC_PURE_ALIAS_CYCLE))]
    PureAliasCycle {
        pointer: String,
        cycle: Vec<String>,
        #[label("pure alias cycle here")]
        span: Option<SourceSpan>,
    },

    #[error("invalid path template `{template}`: {reason}")]
    #[diagnostic(code(SW_SPEC_INVALID_PATH))]
    InvalidPathTemplate {
        template: String,
        reason: String,
        #[label("invalid path template here")]
        span: Option<SourceSpan>,
    },

    #[error(
        "ambiguous path templates `{template_a}` and `{template_b}` have identical routing shape"
    )]
    #[diagnostic(code(SW_SPEC_ROUTE_AMBIGUOUS))]
    AmbiguousRoute {
        template_a: String,
        template_b: String,
        #[label("first path template defined here")]
        span_a: Option<SourceSpan>,
        #[label("conflicts with path template defined here")]
        span_b: Option<SourceSpan>,
    },

    #[error("failed to compile JSON Schema at `{pointer}`: {message}")]
    #[diagnostic(code(SW_SPEC_SCHEMA_COMPILE))]
    SchemaCompileError {
        pointer: String,
        message: String,
        #[label("schema failed to compile")]
        span: Option<SourceSpan>,
    },
}
