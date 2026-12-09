//! Source file representation, YAML/JSON parser, and byte-offset span indexing.

pub mod span;
pub mod yaml;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use miette::{Diagnostic, MietteSpanContents, SourceCode, SourceSpan, SpanContents};
use serde_json::Value;
use thiserror::Error;

pub use span::{LineIndex, NodeInfo, NodeKind, Span, SpanIndex};
pub use yaml::{LoadLimits, parse_yaml_or_json};

/// Loaded YAML or JSON specification file with byte-accurate span and line indices.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: PathBuf,
    pub text: Arc<str>,
    pub spans: SpanIndex,
    pub lines: LineIndex,
}

impl SourceFile {
    /// Parses `text` as a single YAML 1.2 / JSON document using default [`LoadLimits`].
    ///
    /// # Errors
    ///
    /// Returns [`SourceError`] if input limits, syntax rules, duplicate keys, or scalar
    /// constraints are violated.
    pub fn parse(
        path: impl Into<PathBuf>,
        text: impl Into<Arc<str>>,
    ) -> Result<(Self, Value), SourceError> {
        Self::parse_with_limits(path, text, LoadLimits::default())
    }

    /// Parses `text` as a single YAML 1.2 / JSON document with explicit [`LoadLimits`].
    ///
    /// # Errors
    ///
    /// Returns [`SourceError`] if input limits, syntax rules, duplicate keys, or scalar
    /// constraints are violated.
    pub fn parse_with_limits(
        path: impl Into<PathBuf>,
        text: impl Into<Arc<str>>,
        limits: LoadLimits,
    ) -> Result<(Self, Value), SourceError> {
        let path = path.into();
        let text: Arc<str> = text.into();
        // Check the size before allocating the per-character offset table.
        if text.len() > limits.max_bytes {
            return Err(SourceError::InputTooLarge {
                actual: text.len(),
                max: limits.max_bytes,
            });
        }
        let lines = LineIndex::new(&text);
        let (value, spans) = parse_yaml_or_json(&text, &lines, limits)?;
        Ok((
            Self {
                path,
                text,
                spans,
                lines,
            },
            value,
        ))
    }

    /// Returns the file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns a `miette::NamedSource` wrapping this file for rich diagnostic snippets.
    #[must_use]
    pub fn named_source(&self) -> NamedArcSource {
        NamedArcSource {
            name: self.path.display().to_string(),
            text: Arc::clone(&self.text),
        }
    }
}

/// Lightweight `miette::SourceCode` wrapper backed by `Arc<str>` without copying the input text.
#[derive(Debug, Clone)]
pub struct NamedArcSource {
    name: String,
    text: Arc<str>,
}

impl NamedArcSource {
    /// Creates a new `NamedArcSource`.
    #[must_use]
    pub fn new(name: impl Into<String>, text: Arc<str>) -> Self {
        Self {
            name: name.into(),
            text,
        }
    }
}

impl SourceCode for NamedArcSource {
    fn read_span<'a>(
        &'a self,
        span: &SourceSpan,
        context_lines_before: usize,
        context_lines_after: usize,
    ) -> Result<Box<dyn SpanContents<'a> + 'a>, miette::MietteError> {
        let inner =
            self.text
                .as_ref()
                .read_span(span, context_lines_before, context_lines_after)?;
        Ok(Box::new(MietteSpanContents::new_named(
            self.name.clone(),
            inner.data(),
            *inner.span(),
            inner.line(),
            inner.column(),
            inner.line_count(),
        )))
    }
}

/// Errors produced when loading or parsing a YAML/JSON source document.
#[derive(Debug, Error, Diagnostic)]
pub enum SourceError {
    #[error("input size {actual} bytes exceeds maximum allowed {max} bytes")]
    #[diagnostic(code(SW_SPEC_SIZE_LIMIT))]
    InputTooLarge { actual: usize, max: usize },

    #[error("YAML/JSON parse error: {message}")]
    #[diagnostic(code(SW_SPEC_SYNTAX))]
    ParseError {
        message: String,
        #[label("syntax error here")]
        span: Option<SourceSpan>,
    },

    #[error("input contains no YAML/JSON document")]
    #[diagnostic(code(SW_SPEC_EMPTY))]
    EmptyDocument,

    #[error("input contains multiple YAML documents; only a single document is supported")]
    #[diagnostic(code(SW_SPEC_MULTI_DOC))]
    MultipleDocuments {
        #[label("second document starts here")]
        span: Option<SourceSpan>,
    },

    #[error("duplicate mapping key `{key}`")]
    #[diagnostic(code(SW_SPEC_DUPLICATE_KEY))]
    DuplicateKey {
        key: String,
        #[label("first defined here")]
        first: SourceSpan,
        #[label("duplicate key defined here")]
        second: SourceSpan,
    },

    #[error("YAML alias expansion count exceeded limit of {limit}")]
    #[diagnostic(code(SW_SPEC_ALIAS_LIMIT))]
    AliasLimitExceeded {
        limit: usize,
        #[label("alias expanded here")]
        span: Option<SourceSpan>,
    },

    #[error("YAML nesting depth exceeded limit of {limit}")]
    #[diagnostic(code(SW_SPEC_DEPTH_LIMIT))]
    DepthLimitExceeded {
        limit: usize,
        #[label("maximum depth exceeded here")]
        span: Option<SourceSpan>,
    },

    #[error("invalid YAML alias referencing undefined anchor id {anchor_id}")]
    #[diagnostic(code(SW_SPEC_UNDEFINED_ALIAS))]
    UndefinedAlias {
        anchor_id: usize,
        #[label("undefined alias here")]
        span: Option<SourceSpan>,
    },

    #[error("invalid YAML merge key `<<`: {reason}")]
    #[diagnostic(code(SW_SPEC_INVALID_MERGE))]
    InvalidMergeKey {
        reason: String,
        #[label("invalid merge key here")]
        span: Option<SourceSpan>,
    },

    #[error("invalid scalar value `{raw}`: {reason}")]
    #[diagnostic(code(SW_SPEC_INVALID_SCALAR))]
    InvalidScalar {
        raw: String,
        reason: String,
        #[label("invalid scalar here")]
        span: Option<SourceSpan>,
    },

    #[error("invalid mapping key at {pointer}: YAML mapping keys must be scalar values")]
    #[diagnostic(code(SW_SPEC_NON_SCALAR_KEY))]
    NonScalarKey {
        pointer: String,
        #[label("non-scalar key here")]
        span: Option<SourceSpan>,
    },
}
