//! UTF-8 byte-offset spans, line/column lookup, and per-pointer YAML node metadata.

use std::collections::BTreeMap;

use miette::SourceSpan;

use crate::pointer::JsonPointer;

/// Half-open UTF-8 byte range `[start, end)` within a [`super::SourceFile`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    /// Creates a new byte-offset span `[start, end)`.
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// Returns the byte length `end - start`.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Returns `true` if `start == end`.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.start >= self.end
    }

    /// Merges two spans into the smallest enclosing span.
    #[must_use]
    pub const fn cover(self, other: Self) -> Self {
        let start = if self.start <= other.start {
            self.start
        } else {
            other.start
        };
        let end = if self.end >= other.end {
            self.end
        } else {
            other.end
        };
        Self { start, end }
    }

    /// Converts this span into a [`miette::SourceSpan`].
    #[must_use]
    pub fn to_source_span(self) -> SourceSpan {
        SourceSpan::new(self.start.into(), self.len())
    }
}

impl From<Span> for SourceSpan {
    fn from(span: Span) -> Self {
        span.to_source_span()
    }
}

/// Syntactic YAML/JSON node style recorded for surgical YAML patching (`patch::yaml_edit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    BlockMap,
    FlowMap,
    BlockSeq,
    FlowSeq,
    Scalar,
}

/// Source location and syntactic metadata for a single node addressed by a [`JsonPointer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeInfo {
    /// Span of the value itself (e.g., mapping, sequence, or scalar).
    pub value_span: Span,
    /// Span of the enclosing mapping key scalar if this node is a mapping value.
    pub key_span: Option<Span>,
    /// Syntactic style of the value node.
    pub kind: NodeKind,
    /// `true` if this node was materialized via a YAML alias (`*anchor`) or merge key (`<<`).
    pub via_alias: bool,
}

/// Deterministic index mapping RFC 6901 [`JsonPointer`]s to [`NodeInfo`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpanIndex {
    nodes: BTreeMap<JsonPointer, NodeInfo>,
}

impl SpanIndex {
    /// Creates an empty [`SpanIndex`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
        }
    }

    /// Inserts or replaces [`NodeInfo`] for `pointer`.
    pub fn insert(&mut self, pointer: JsonPointer, info: NodeInfo) {
        self.nodes.insert(pointer, info);
    }

    /// Looks up [`NodeInfo`] for `pointer`.
    #[must_use]
    pub fn get(&self, pointer: &JsonPointer) -> Option<&NodeInfo> {
        self.nodes.get(pointer)
    }

    /// Returns the most specific span (`value_span`) for `pointer`, walking up to parent
    /// pointers if the exact pointer was synthesized or normalized away.
    #[must_use]
    pub fn resolve_span(&self, pointer: &JsonPointer) -> Option<Span> {
        let mut current = pointer.clone();
        loop {
            if let Some(info) = self.nodes.get(&current) {
                return Some(info.value_span);
            }
            match current.parent() {
                Some((parent, _)) => current = parent,
                None => return None,
            }
        }
    }

    /// Returns an iterator over all `(JsonPointer, NodeInfo)` entries in deterministic order.
    pub fn iter(&self) -> impl Iterator<Item = (&JsonPointer, &NodeInfo)> {
        self.nodes.iter()
    }

    /// Returns the number of indexed nodes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if no nodes are indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Precomputed UTF-8 byte line-start table and `char_idx -> byte_offset` lookup table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineIndex {
    line_starts: Vec<usize>,
    char_to_byte: Vec<usize>,
}

impl LineIndex {
    /// Builds a [`LineIndex`] from `src` in a single linear pass.
    #[must_use]
    pub fn new(src: &str) -> Self {
        let mut line_starts = vec![0];
        let mut char_to_byte = Vec::with_capacity(src.chars().count() + 1);

        let bytes = src.as_bytes();

        // Line breaks follow YAML 1.2: LF, CR, and CRLF (one break, not two).
        for (byte_idx, ch) in src.char_indices() {
            char_to_byte.push(byte_idx);
            let is_break = match ch {
                '\n' => true,
                '\r' => bytes.get(byte_idx + 1) != Some(&b'\n'),
                _ => false,
            };
            if is_break {
                line_starts.push(byte_idx + 1);
            }
        }
        char_to_byte.push(src.len());

        Self {
            line_starts,
            char_to_byte,
        }
    }

    /// Converts a `saphyr-parser` character index into a UTF-8 byte offset, clamped to input length.
    #[must_use]
    pub fn char_to_byte(&self, char_idx: usize) -> usize {
        self.char_to_byte
            .get(char_idx)
            .copied()
            .unwrap_or_else(|| *self.char_to_byte.last().unwrap_or(&0))
    }

    /// Converts a `saphyr_parser::Span` (character offsets) into a UTF-8 byte [`Span`].
    #[must_use]
    pub fn convert_parser_span(&self, span: saphyr_parser::Span) -> Span {
        let start = self.char_to_byte(span.start.index());
        let end = self.char_to_byte(span.end.index()).max(start);
        Span { start, end }
    }

    /// Converts a UTF-8 byte offset into 1-origin `(line, column)` where `column` counts
    /// Unicode scalar values (`char`s) from the start of the line, matching SARIF 2.1.0 `region`.
    #[must_use]
    pub fn line_col(&self, src: &str, byte_offset: usize) -> (usize, usize) {
        let clamped = byte_offset.min(src.len());
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(idx) => idx,
            Err(idx) => idx.saturating_sub(1),
        };
        let line_start = self.line_starts[line_idx];
        let safe_end = floor_char_boundary(src, clamped);
        let col_chars = src[line_start..safe_end].chars().count();
        (line_idx + 1, col_chars + 1)
    }
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_col_counts_unicode_chars_on_line() {
        let src = "openapi: 3.1.0\ninfo:\n  title: 日本語テスト\n";
        let idx = LineIndex::new(src);

        assert_eq!(idx.line_col(src, 0), (1, 1));
        let title_pos = src.find("title").unwrap();
        assert_eq!(idx.line_col(src, title_pos), (3, 3));

        let test_pos = src.find("テスト").unwrap();
        // Line 3: "  title: 日本語テスト" -> 2 spaces + "title: " (7) + "日本語" (3) = 12 chars before -> 1-origin col 13
        assert_eq!(idx.line_col(src, test_pos), (3, 13));
    }
}
