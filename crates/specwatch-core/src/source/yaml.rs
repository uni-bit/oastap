//! YAML 1.2 Core Schema and JSON parser built on `saphyr-parser 0.3.4`.
//!
//! Enforces:
//! - Single-document input (0 or >=2 documents rejected with `SourceError`).
//! - YAML 1.2 Core Schema scalar resolution (`yes`/`no`/`on`/`off` stay strings;
//!   `.inf`/`-.inf`/`.nan` and out-of-range integers are rejected).
//! - Mapping keys always coerced from their scalar text representation (`200` -> `"200"`).
//! - Duplicate mapping keys rejected with first and second spans.
//! - Anchor/alias expansion limit (`max_alias_expansions`) and merge key (`<<`) resolution.
//! - Byte-offset [`SpanIndex`] tracking with `via_alias` propagation.

use std::collections::{BTreeMap, BTreeSet};

use saphyr_parser::{Event, Parser, ScalarStyle, ScanError, Span as ParserSpan, Tag};
use serde_json::{Map, Number, Value};

use super::SourceError;
use super::span::{LineIndex, NodeInfo, NodeKind, Span, SpanIndex};
use crate::pointer::JsonPointer;

/// Resource limits enforced while parsing YAML/JSON input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadLimits {
    /// Maximum input size in bytes (default: 32 MiB).
    pub max_bytes: usize,
    /// Maximum total alias expansions (default: 10,000).
    pub max_alias_expansions: usize,
    /// Maximum container nesting depth (default: 128).
    pub max_depth: usize,
}

impl Default for LoadLimits {
    fn default() -> Self {
        Self {
            max_bytes: 32 * 1024 * 1024,
            max_alias_expansions: 10_000,
            max_depth: 128,
        }
    }
}

/// Parses `src` as a single YAML 1.2 / JSON document and constructs its [`SpanIndex`].
///
/// # Errors
///
/// Returns [`SourceError`] on size/depth/alias limit violations, syntax errors, multi-document
/// streams, duplicate keys, or JSON-incompatible scalars.
pub fn parse_yaml_or_json(
    src: &str,
    lines: &LineIndex,
    limits: LoadLimits,
) -> Result<(Value, SpanIndex), SourceError> {
    if src.len() > limits.max_bytes {
        return Err(SourceError::InputTooLarge {
            actual: src.len(),
            max: limits.max_bytes,
        });
    }

    let mut parser = Parser::new_from_str(src);
    let mut builder = TreeBuilder::new(src, lines, limits);
    builder.parse_stream(&mut parser)
}

/// The scanner consumes trailing whitespace and comments before recording the end of a
/// quoted scalar. Narrow that span to the token so surgical edits leave its suffix intact.
fn quoted_scalar_span(src: &str, span: Span, style: ScalarStyle) -> Span {
    let quote = match style {
        ScalarStyle::SingleQuoted => b'\'',
        ScalarStyle::DoubleQuoted => b'"',
        _ => return span,
    };
    let raw = &src.as_bytes()[span.start..span.end];
    if raw.first() != Some(&quote) {
        return span;
    }
    let mut i = 1;
    while let Some(&b) = raw.get(i) {
        if quote == b'"' && b == b'\\' {
            i += 2;
        } else if b == quote {
            if quote == b'\'' && raw.get(i + 1) == Some(&quote) {
                i += 2;
            } else {
                return Span::new(span.start, span.start + i + 1);
            }
        } else {
            i += 1;
        }
    }
    span
}

#[derive(Debug, Clone)]
enum RawNode {
    Scalar {
        value: Value,
        raw_key: String,
        /// `true` only for a plain, untagged `<<` (YAML merge key). A quoted `"<<"` (including
        /// every JSON key) is an ordinary key.
        merge_key: bool,
        span: Span,
    },
    Sequence {
        items: Vec<RawNode>,
        span: Span,
        flow: bool,
    },
    Mapping {
        entries: Vec<RawEntry>,
        span: Span,
        flow: bool,
    },
    Alias {
        anchor_id: usize,
        span: Span,
    },
}

impl RawNode {
    fn span(&self) -> Span {
        match self {
            Self::Scalar { span, .. }
            | Self::Sequence { span, .. }
            | Self::Mapping { span, .. }
            | Self::Alias { span, .. } => *span,
        }
    }

    fn kind(&self) -> NodeKind {
        match self {
            Self::Scalar { .. } | Self::Alias { .. } => NodeKind::Scalar,
            Self::Sequence { flow: true, .. } => NodeKind::FlowSeq,
            Self::Sequence { flow: false, .. } => NodeKind::BlockSeq,
            Self::Mapping { flow: true, .. } => NodeKind::FlowMap,
            Self::Mapping { flow: false, .. } => NodeKind::BlockMap,
        }
    }
}

#[derive(Debug, Clone)]
struct RawEntry {
    key_text: String,
    key_span: Span,
    is_merge: bool,
    value: RawNode,
}

struct TreeBuilder<'a> {
    src: &'a str,
    lines: &'a LineIndex,
    limits: LoadLimits,
    anchors: BTreeMap<usize, RawNode>,
}

impl<'a> TreeBuilder<'a> {
    fn new(src: &'a str, lines: &'a LineIndex, limits: LoadLimits) -> Self {
        Self {
            src,
            lines,
            limits,
            anchors: BTreeMap::new(),
        }
    }

    fn convert_scan_error(&self, err: ScanError) -> SourceError {
        let byte_pos = self.lines.char_to_byte(err.marker().index());
        let span = Span::new(byte_pos, byte_pos).to_source_span();
        SourceError::ParseError {
            message: err.info().to_owned(),
            span: Some(span),
        }
    }

    fn next_event<'input, I>(
        &self,
        parser: &mut I,
    ) -> Result<Option<(Event<'input>, Span)>, SourceError>
    where
        I: Iterator<Item = Result<(Event<'input>, ParserSpan), ScanError>>,
    {
        loop {
            match parser.next() {
                None => return Ok(None),
                Some(Err(err)) => return Err(self.convert_scan_error(err)),
                Some(Ok((Event::Nothing, _))) => continue,
                Some(Ok((ev, raw_span))) => {
                    let span = self.lines.convert_parser_span(raw_span);
                    return Ok(Some((ev, span)));
                }
            }
        }
    }

    fn parse_stream<'input, I>(&mut self, parser: &mut I) -> Result<(Value, SpanIndex), SourceError>
    where
        I: Iterator<Item = Result<(Event<'input>, ParserSpan), ScanError>>,
    {
        let mut root_node: Option<RawNode> = None;

        while let Some((ev, span)) = self.next_event(parser)? {
            match ev {
                Event::StreamStart => {}
                Event::StreamEnd => break,
                Event::DocumentStart(_) => {
                    if root_node.is_some() {
                        return Err(SourceError::MultipleDocuments {
                            span: Some(span.to_source_span()),
                        });
                    }
                    let node = self.parse_document(parser, span)?;
                    root_node = Some(node);
                }
                Event::DocumentEnd => {}
                other => {
                    if root_node.is_some() {
                        return Err(SourceError::MultipleDocuments {
                            span: Some(span.to_source_span()),
                        });
                    }
                    let node = self.parse_node_from_event(parser, other, span, 0)?;
                    root_node = Some(node);
                }
            }
        }

        let Some(root) = root_node else {
            return Err(SourceError::EmptyDocument);
        };

        let mut spans = SpanIndex::new();
        let mut alias_expansions = 0usize;
        let value = self.materialize(
            &root,
            &JsonPointer::root(),
            None,
            false,
            0,
            &mut alias_expansions,
            &mut spans,
        )?;
        Ok((value, spans))
    }

    fn parse_document<'input, I>(
        &mut self,
        parser: &mut I,
        doc_start_span: Span,
    ) -> Result<RawNode, SourceError>
    where
        I: Iterator<Item = Result<(Event<'input>, ParserSpan), ScanError>>,
    {
        let Some((ev, span)) = self.next_event(parser)? else {
            return Err(SourceError::EmptyDocument);
        };
        let node = match ev {
            Event::DocumentEnd => RawNode::Scalar {
                value: Value::Null,
                raw_key: String::new(),
                merge_key: false,
                span: doc_start_span,
            },
            other => {
                let parsed = self.parse_node_from_event(parser, other, span, 0)?;
                if let Some((next_ev, next_span)) = self.next_event(parser)? {
                    match next_ev {
                        Event::DocumentEnd | Event::StreamEnd => {}
                        _ => {
                            return Err(SourceError::MultipleDocuments {
                                span: Some(next_span.to_source_span()),
                            });
                        }
                    }
                }
                parsed
            }
        };
        Ok(node)
    }

    fn parse_node_from_event<'input, I>(
        &mut self,
        parser: &mut I,
        ev: Event<'input>,
        span: Span,
        depth: usize,
    ) -> Result<RawNode, SourceError>
    where
        I: Iterator<Item = Result<(Event<'input>, ParserSpan), ScanError>>,
    {
        if depth > self.limits.max_depth {
            return Err(SourceError::DepthLimitExceeded {
                limit: self.limits.max_depth,
                span: Some(span.to_source_span()),
            });
        }

        match ev {
            Event::Scalar(raw, style, anchor_id, tag) => {
                let span = quoted_scalar_span(self.src, span, style);
                let merge_key = style == ScalarStyle::Plain && tag.is_none() && raw == "<<";
                let (value, raw_key) = resolve_scalar(&raw, style, tag.as_deref(), span)?;
                let node = RawNode::Scalar {
                    value,
                    raw_key,
                    merge_key,
                    span,
                };
                if anchor_id != 0 {
                    self.anchors.insert(anchor_id, node.clone());
                }
                Ok(node)
            }
            Event::SequenceStart(anchor_id, _tag) => {
                let flow = self.is_flow_start(span, b'[');
                let mut items = Vec::new();
                let mut total_span = span;
                loop {
                    let Some((next_ev, next_span)) = self.next_event(parser)? else {
                        return Err(SourceError::ParseError {
                            message: "unexpected EOF inside sequence".to_owned(),
                            span: Some(span.to_source_span()),
                        });
                    };
                    match next_ev {
                        Event::SequenceEnd => {
                            total_span = total_span.cover(next_span);
                            break;
                        }
                        other => {
                            let child =
                                self.parse_node_from_event(parser, other, next_span, depth + 1)?;
                            total_span = total_span.cover(child.span());
                            items.push(child);
                        }
                    }
                }
                let node = RawNode::Sequence {
                    items,
                    span: total_span,
                    flow,
                };
                if anchor_id != 0 {
                    self.anchors.insert(anchor_id, node.clone());
                }
                Ok(node)
            }
            Event::MappingStart(anchor_id, _tag) => {
                let flow = self.is_flow_start(span, b'{');
                let mut entries = Vec::new();
                let mut total_span = span;
                loop {
                    let Some((key_ev, key_ev_span)) = self.next_event(parser)? else {
                        return Err(SourceError::ParseError {
                            message: "unexpected EOF inside mapping".to_owned(),
                            span: Some(span.to_source_span()),
                        });
                    };
                    match key_ev {
                        Event::MappingEnd => {
                            total_span = total_span.cover(key_ev_span);
                            break;
                        }
                        other_key => {
                            let key_node = self.parse_node_from_event(
                                parser,
                                other_key,
                                key_ev_span,
                                depth + 1,
                            )?;
                            let (key_text, key_span, is_merge) =
                                self.extract_mapping_key(&key_node, &JsonPointer::root())?;

                            let Some((val_ev, val_ev_span)) = self.next_event(parser)? else {
                                return Err(SourceError::ParseError {
                                    message: "unexpected EOF expecting mapping value".to_owned(),
                                    span: Some(key_span.to_source_span()),
                                });
                            };
                            let val_node =
                                self.parse_node_from_event(parser, val_ev, val_ev_span, depth + 1)?;
                            total_span = total_span.cover(key_span).cover(val_node.span());
                            entries.push(RawEntry {
                                key_text,
                                key_span,
                                is_merge,
                                value: val_node,
                            });
                        }
                    }
                }
                let node = RawNode::Mapping {
                    entries,
                    span: total_span,
                    flow,
                };
                if anchor_id != 0 {
                    self.anchors.insert(anchor_id, node.clone());
                }
                Ok(node)
            }
            Event::Alias(anchor_id) => Ok(RawNode::Alias { anchor_id, span }),
            other => Err(SourceError::ParseError {
                message: format!("unexpected parser event: {other:?}"),
                span: Some(span.to_source_span()),
            }),
        }
    }

    /// Returns `true` if the collection starting at `span` opens with `expected_byte` (`{` / `[`).
    ///
    /// The parser span of an anchored or tagged collection (`&a { b: 1 }`, `!!map {}`) starts at
    /// the node properties, so anchors, tags, and comments are skipped before the indicator check.
    fn is_flow_start(&self, span: Span, expected_byte: u8) -> bool {
        let mut rest = self.src.get(span.start.min(self.src.len())..).unwrap_or("");
        loop {
            rest = rest.trim_start();
            match rest.as_bytes().first().copied() {
                Some(b'&' | b'!') => {
                    let end = if rest.starts_with("!<") {
                        rest.find('>').map_or(rest.len(), |idx| idx + 1)
                    } else {
                        // Anchor names and tag suffixes end at whitespace or a flow indicator.
                        rest.find(|c: char| {
                            c.is_whitespace() || matches!(c, '{' | '}' | '[' | ']' | ',')
                        })
                        .unwrap_or(rest.len())
                    };
                    rest = &rest[end..];
                }
                Some(b'#') => {
                    rest = rest.find('\n').map_or("", |idx| &rest[idx..]);
                }
                first => return first == Some(expected_byte),
            }
        }
    }

    fn extract_mapping_key(
        &self,
        key_node: &RawNode,
        pointer: &JsonPointer,
    ) -> Result<(String, Span, bool), SourceError> {
        match key_node {
            RawNode::Scalar {
                raw_key,
                merge_key,
                span,
                ..
            } => Ok((raw_key.clone(), *span, *merge_key)),
            RawNode::Alias { anchor_id, span } => {
                let target = self
                    .anchors
                    .get(anchor_id)
                    .ok_or(SourceError::UndefinedAlias {
                        anchor_id: *anchor_id,
                        span: Some(span.to_source_span()),
                    })?;
                match target {
                    RawNode::Scalar {
                        raw_key, merge_key, ..
                    } => Ok((raw_key.clone(), *span, *merge_key)),
                    _ => Err(SourceError::NonScalarKey {
                        pointer: pointer.to_string(),
                        span: Some(span.to_source_span()),
                    }),
                }
            }
            other => Err(SourceError::NonScalarKey {
                pointer: pointer.to_string(),
                span: Some(other.span().to_source_span()),
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn materialize(
        &self,
        node: &RawNode,
        pointer: &JsonPointer,
        key_span: Option<Span>,
        via_alias: bool,
        depth: usize,
        alias_expansions: &mut usize,
        spans: &mut SpanIndex,
    ) -> Result<Value, SourceError> {
        if depth > self.limits.max_depth {
            return Err(SourceError::DepthLimitExceeded {
                limit: self.limits.max_depth,
                span: Some(node.span().to_source_span()),
            });
        }

        match node {
            RawNode::Alias { anchor_id, span } => {
                *alias_expansions += 1;
                if *alias_expansions > self.limits.max_alias_expansions {
                    return Err(SourceError::AliasLimitExceeded {
                        limit: self.limits.max_alias_expansions,
                        span: Some(span.to_source_span()),
                    });
                }
                let target = self
                    .anchors
                    .get(anchor_id)
                    .ok_or(SourceError::UndefinedAlias {
                        anchor_id: *anchor_id,
                        span: Some(span.to_source_span()),
                    })?;
                let val = self.materialize(
                    target,
                    pointer,
                    key_span,
                    true,
                    depth + 1,
                    alias_expansions,
                    spans,
                )?;
                spans.insert(
                    pointer.clone(),
                    NodeInfo {
                        value_span: *span,
                        key_span,
                        kind: target.kind(),
                        via_alias: true,
                    },
                );
                Ok(val)
            }
            RawNode::Scalar { value, span, .. } => {
                spans.insert(
                    pointer.clone(),
                    NodeInfo {
                        value_span: *span,
                        key_span,
                        kind: NodeKind::Scalar,
                        via_alias,
                    },
                );
                Ok(value.clone())
            }
            RawNode::Sequence { items, span, flow } => {
                let kind = if *flow {
                    NodeKind::FlowSeq
                } else {
                    NodeKind::BlockSeq
                };
                spans.insert(
                    pointer.clone(),
                    NodeInfo {
                        value_span: *span,
                        key_span,
                        kind,
                        via_alias,
                    },
                );
                let mut out = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let child_ptr = pointer.push_index(idx);
                    let child_val = self.materialize(
                        item,
                        &child_ptr,
                        None,
                        via_alias,
                        depth + 1,
                        alias_expansions,
                        spans,
                    )?;
                    out.push(child_val);
                }
                Ok(Value::Array(out))
            }
            RawNode::Mapping {
                entries,
                span,
                flow,
            } => {
                let kind = if *flow {
                    NodeKind::FlowMap
                } else {
                    NodeKind::BlockMap
                };
                spans.insert(
                    pointer.clone(),
                    NodeInfo {
                        value_span: *span,
                        key_span,
                        kind,
                        via_alias,
                    },
                );

                let mut map = Map::new();
                let mut seen_explicit: BTreeMap<String, Span> = BTreeMap::new();
                let mut merge_key_span: Option<Span> = None;
                let mut merge_sources: Vec<&RawNode> = Vec::new();

                for entry in entries {
                    if entry.is_merge {
                        if let Some(prev_span) = merge_key_span {
                            return Err(SourceError::DuplicateKey {
                                key: "<<".to_owned(),
                                first: prev_span.to_source_span(),
                                second: entry.key_span.to_source_span(),
                            });
                        }
                        merge_key_span = Some(entry.key_span);
                        merge_sources.push(&entry.value);
                        continue;
                    }

                    if let Some(prev_span) = seen_explicit.get(&entry.key_text) {
                        return Err(SourceError::DuplicateKey {
                            key: entry.key_text.clone(),
                            first: prev_span.to_source_span(),
                            second: entry.key_span.to_source_span(),
                        });
                    }
                    seen_explicit.insert(entry.key_text.clone(), entry.key_span);

                    let child_ptr = pointer.push(&entry.key_text);
                    let child_val = self.materialize(
                        &entry.value,
                        &child_ptr,
                        Some(entry.key_span),
                        via_alias,
                        depth + 1,
                        alias_expansions,
                        spans,
                    )?;
                    map.insert(entry.key_text.clone(), child_val);
                }

                let mut merged_keys = BTreeSet::new();
                for merge_src in merge_sources {
                    self.apply_merge_node(
                        merge_src,
                        pointer,
                        depth + 1,
                        alias_expansions,
                        &seen_explicit,
                        &mut merged_keys,
                        &mut map,
                        spans,
                    )?;
                }

                Ok(Value::Object(map))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_merge_node(
        &self,
        merge_node: &RawNode,
        parent_pointer: &JsonPointer,
        depth: usize,
        alias_expansions: &mut usize,
        seen_explicit: &BTreeMap<String, Span>,
        merged_keys: &mut BTreeSet<String>,
        map: &mut Map<String, Value>,
        spans: &mut SpanIndex,
    ) -> Result<(), SourceError> {
        if depth > self.limits.max_depth {
            return Err(SourceError::DepthLimitExceeded {
                limit: self.limits.max_depth,
                span: Some(merge_node.span().to_source_span()),
            });
        }

        match merge_node {
            RawNode::Alias { anchor_id, span } => {
                *alias_expansions += 1;
                if *alias_expansions > self.limits.max_alias_expansions {
                    return Err(SourceError::AliasLimitExceeded {
                        limit: self.limits.max_alias_expansions,
                        span: Some(span.to_source_span()),
                    });
                }
                let target = self
                    .anchors
                    .get(anchor_id)
                    .ok_or(SourceError::UndefinedAlias {
                        anchor_id: *anchor_id,
                        span: Some(span.to_source_span()),
                    })?;
                self.apply_merge_node(
                    target,
                    parent_pointer,
                    depth + 1,
                    alias_expansions,
                    seen_explicit,
                    merged_keys,
                    map,
                    spans,
                )
            }
            RawNode::Mapping { entries, .. } => {
                // A merge source is itself a mapping with its own merge keys: its explicit keys
                // take precedence over what it merges, so apply them before its nested merges.
                let mut local_seen = BTreeMap::new();
                let mut local_merge_span: Option<Span> = None;
                let mut nested_merges = Vec::new();
                for entry in entries {
                    let previous = if entry.is_merge {
                        local_merge_span.replace(entry.key_span)
                    } else {
                        local_seen.insert(entry.key_text.clone(), entry.key_span)
                    };
                    if let Some(prev) = previous {
                        return Err(SourceError::DuplicateKey {
                            key: entry.key_text.clone(),
                            first: Span::to_source_span(prev),
                            second: entry.key_span.to_source_span(),
                        });
                    }

                    if entry.is_merge {
                        nested_merges.push(&entry.value);
                        continue;
                    }

                    if seen_explicit.contains_key(&entry.key_text)
                        || !merged_keys.insert(entry.key_text.clone())
                    {
                        continue;
                    }

                    let child_ptr = parent_pointer.push(&entry.key_text);
                    let child_val = self.materialize(
                        &entry.value,
                        &child_ptr,
                        Some(entry.key_span),
                        true,
                        depth + 1,
                        alias_expansions,
                        spans,
                    )?;
                    map.insert(entry.key_text.clone(), child_val);
                }
                for nested in nested_merges {
                    self.apply_merge_node(
                        nested,
                        parent_pointer,
                        depth + 1,
                        alias_expansions,
                        seen_explicit,
                        merged_keys,
                        map,
                        spans,
                    )?;
                }
                Ok(())
            }
            RawNode::Sequence { items, .. } => {
                for item in items {
                    self.apply_merge_node(
                        item,
                        parent_pointer,
                        depth + 1,
                        alias_expansions,
                        seen_explicit,
                        merged_keys,
                        map,
                        spans,
                    )?;
                }
                Ok(())
            }
            other => Err(SourceError::InvalidMergeKey {
                reason:
                    "merge key value must be a mapping, alias to mapping, or sequence of mappings"
                        .to_owned(),
                span: Some(other.span().to_source_span()),
            }),
        }
    }
}

fn resolve_scalar(
    raw: &str,
    style: ScalarStyle,
    tag: Option<&Tag>,
    span: Span,
) -> Result<(Value, String), SourceError> {
    let text = raw;

    if style != ScalarStyle::Plain {
        return Ok((Value::String(text.to_owned()), text.to_owned()));
    }

    if let Some(tag) = tag {
        if tag.is_yaml_core_schema() {
            return match tag.suffix.as_str() {
                "str" => Ok((Value::String(text.to_owned()), text.to_owned())),
                "null" => {
                    if is_core_null(text) {
                        Ok((Value::Null, text.to_owned()))
                    } else {
                        Err(SourceError::InvalidScalar {
                            raw: text.to_owned(),
                            reason: "invalid `!!null` scalar".to_owned(),
                            span: Some(span.to_source_span()),
                        })
                    }
                }
                "bool" => parse_core_bool(text)
                    .map(|b| (Value::Bool(b), text.to_owned()))
                    .ok_or_else(|| SourceError::InvalidScalar {
                        raw: text.to_owned(),
                        reason: "invalid `!!bool` scalar".to_owned(),
                        span: Some(span.to_source_span()),
                    }),
                "int" => parse_core_int(text, span).map(|n| (Value::Number(n), text.to_owned())),
                "float" => {
                    parse_core_float(text, span).map(|n| (Value::Number(n), text.to_owned()))
                }
                other => Err(SourceError::InvalidScalar {
                    raw: text.to_owned(),
                    reason: format!("unsupported YAML core tag `!!{other}`"),
                    span: Some(span.to_source_span()),
                }),
            };
        }
        return Err(SourceError::InvalidScalar {
            raw: text.to_owned(),
            reason: format!("unsupported custom YAML tag `{}{}`", tag.handle, tag.suffix),
            span: Some(span.to_source_span()),
        });
    }

    if is_core_null(text) {
        return Ok((Value::Null, text.to_owned()));
    }
    if let Some(b) = parse_core_bool(text) {
        return Ok((Value::Bool(b), text.to_owned()));
    }
    if let Some(int_res) = try_parse_core_int(text, span) {
        return int_res.map(|n| (Value::Number(n), text.to_owned()));
    }
    if let Some(float_res) = try_parse_core_float(text, span) {
        return float_res.map(|n| (Value::Number(n), text.to_owned()));
    }

    Ok((Value::String(text.to_owned()), text.to_owned()))
}

fn is_core_null(s: &str) -> bool {
    matches!(s, "" | "~" | "null" | "Null" | "NULL")
}

fn parse_core_bool(s: &str) -> Option<bool> {
    match s {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

fn parse_core_int(s: &str, span: Span) -> Result<Number, SourceError> {
    try_parse_core_int(s, span).unwrap_or_else(|| {
        Err(SourceError::InvalidScalar {
            raw: s.to_owned(),
            reason: "invalid integer literal".to_owned(),
            span: Some(span.to_source_span()),
        })
    })
}

fn try_parse_core_int(s: &str, span: Span) -> Option<Result<Number, SourceError>> {
    if let Some(hex) = s.strip_prefix("0x") {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return Some(u64::from_str_radix(hex, 16).map(Number::from).map_err(|_| {
            SourceError::InvalidScalar {
                raw: s.to_owned(),
                reason: "hexadecimal integer out of 64-bit range".to_owned(),
                span: Some(span.to_source_span()),
            }
        }));
    }

    if let Some(oct) = s.strip_prefix("0o") {
        if oct.is_empty() || !oct.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return None;
        }
        return Some(u64::from_str_radix(oct, 8).map(Number::from).map_err(|_| {
            SourceError::InvalidScalar {
                raw: s.to_owned(),
                reason: "octal integer out of 64-bit range".to_owned(),
                span: Some(span.to_source_span()),
            }
        }));
    }

    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    if s.starts_with('-') {
        Some(
            s.parse::<i64>()
                .map(Number::from)
                .map_err(|_| SourceError::InvalidScalar {
                    raw: s.to_owned(),
                    reason: "signed integer out of 64-bit range".to_owned(),
                    span: Some(span.to_source_span()),
                }),
        )
    } else {
        let unsigned_str = s.strip_prefix('+').unwrap_or(s);
        Some(unsigned_str.parse::<u64>().map(Number::from).map_err(|_| {
            SourceError::InvalidScalar {
                raw: s.to_owned(),
                reason: "unsigned integer out of 64-bit range".to_owned(),
                span: Some(span.to_source_span()),
            }
        }))
    }
}

fn parse_core_float(s: &str, span: Span) -> Result<Number, SourceError> {
    try_parse_core_float(s, span).unwrap_or_else(|| {
        Err(SourceError::InvalidScalar {
            raw: s.to_owned(),
            reason: "invalid floating-point literal".to_owned(),
            span: Some(span.to_source_span()),
        })
    })
}

fn try_parse_core_float(s: &str, span: Span) -> Option<Result<Number, SourceError>> {
    if matches!(
        s,
        ".inf"
            | ".Inf"
            | ".INF"
            | "+.inf"
            | "+.Inf"
            | "+.INF"
            | "-.inf"
            | "-.Inf"
            | "-.INF"
            | ".nan"
            | ".NaN"
            | ".NAN"
    ) {
        return Some(Err(SourceError::InvalidScalar {
            raw: s.to_owned(),
            reason: "non-finite YAML float (`.inf`/`.nan`) is not representable in JSON".to_owned(),
            span: Some(span.to_source_span()),
        }));
    }

    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    if unsigned.is_empty() || !unsigned.contains(['.', 'e', 'E']) {
        return None;
    }

    let (mantissa, exp_part) = match unsigned.find(['e', 'E']) {
        Some(idx) => {
            let exp = &unsigned[idx + 1..];
            let exp_digits = exp.strip_prefix(['+', '-']).unwrap_or(exp);
            if exp_digits.is_empty() || !exp_digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (&unsigned[..idx], Some(exp))
        }
        None => (unsigned, None),
    };

    let valid_mantissa = match mantissa.split_once('.') {
        Some((int_part, frac_part)) => {
            (!int_part.is_empty() || !frac_part.is_empty())
                && int_part.bytes().all(|b| b.is_ascii_digit())
                && frac_part.bytes().all(|b| b.is_ascii_digit())
        }
        None => {
            exp_part.is_some()
                && !mantissa.is_empty()
                && mantissa.bytes().all(|b| b.is_ascii_digit())
        }
    };

    if !valid_mantissa {
        return None;
    }

    let parsed = s.parse::<f64>().ok()?;
    if !parsed.is_finite() {
        return Some(Err(SourceError::InvalidScalar {
            raw: s.to_owned(),
            reason: "floating-point overflow to infinity".to_owned(),
            span: Some(span.to_source_span()),
        }));
    }
    Number::from_f64(parsed).map(Ok)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::source::SourceFile;

    #[test]
    fn yaml_1_2_core_schema_scalars_and_status_keys() {
        let yaml = r#"
openapi: 3.1.0
flags:
  yes_str: yes
  no_str: no
  on_str: on
  off_str: off
  bool_true: True
  bool_false: FALSE
  null_tilde: ~
  null_empty:
  quoted_num: "200"
  hex_num: 0x10
  oct_num: 0o10
  float_num: 1.5e2
responses:
  200:
    description: OK
"#;
        let (_src, val) = SourceFile::parse("spec.yaml", yaml).expect("valid YAML");
        assert_eq!(val["flags"]["yes_str"], json!("yes"));
        assert_eq!(val["flags"]["no_str"], json!("no"));
        assert_eq!(val["flags"]["on_str"], json!("on"));
        assert_eq!(val["flags"]["off_str"], json!("off"));
        assert_eq!(val["flags"]["bool_true"], json!(true));
        assert_eq!(val["flags"]["bool_false"], json!(false));
        assert_eq!(val["flags"]["null_tilde"], Value::Null);
        assert_eq!(val["flags"]["null_empty"], Value::Null);
        assert_eq!(val["flags"]["quoted_num"], json!("200"));
        assert_eq!(val["flags"]["hex_num"], json!(16));
        assert_eq!(val["flags"]["oct_num"], json!(8));
        assert_eq!(val["flags"]["float_num"], json!(150.0));
        assert_eq!(val["responses"]["200"]["description"], json!("OK"));
    }

    #[test]
    fn rejects_duplicate_keys_and_multiple_documents() {
        let dup_yaml = "a: 1\nb: 2\na: 3\n";
        let err = SourceFile::parse("dup.yaml", dup_yaml).unwrap_err();
        assert!(matches!(err, SourceError::DuplicateKey { ref key, .. } if key == "a"));

        let multi_yaml = "---\na: 1\n---\nb: 2\n";
        let err = SourceFile::parse("multi.yaml", multi_yaml).unwrap_err();
        assert!(matches!(err, SourceError::MultipleDocuments { .. }));

        let empty_yaml = "# only comment\n";
        let err = SourceFile::parse("empty.yaml", empty_yaml).unwrap_err();
        assert!(matches!(err, SourceError::EmptyDocument));
    }

    #[test]
    fn rejects_non_finite_floats() {
        for bad in ["val: .inf", "val: -.inf", "val: .nan"] {
            let err = SourceFile::parse("bad.yaml", bad).unwrap_err();
            assert!(matches!(err, SourceError::InvalidScalar { .. }));
        }
    }

    #[test]
    fn resolves_anchors_and_merge_keys_with_via_alias_flag() {
        let yaml = r#"
defaults: &base
  type: object
  required: [id]
override_base: &override
  type: string
  format: uuid
merged:
  <<: [*override, *base]
  description: custom
"#;
        let (src, val) = SourceFile::parse("anchors.yaml", yaml).expect("valid merge");
        assert_eq!(val["merged"]["type"], json!("string"));
        assert_eq!(val["merged"]["format"], json!("uuid"));
        assert_eq!(val["merged"]["required"], json!(["id"]));
        assert_eq!(val["merged"]["description"], json!("custom"));

        let type_ptr: JsonPointer = "/merged/type".parse().unwrap();
        let desc_ptr: JsonPointer = "/merged/description".parse().unwrap();
        assert!(src.spans.get(&type_ptr).unwrap().via_alias);
        assert!(!src.spans.get(&desc_ptr).unwrap().via_alias);
    }

    #[test]
    fn enforces_alias_expansion_limit() {
        let yaml = r#"
a: &a [1, 2]
b: &b [*a, *a]
c: &c [*b, *b]
d: [*c, *c]
"#;
        let limits = LoadLimits {
            max_alias_expansions: 5,
            ..LoadLimits::default()
        };
        let err = SourceFile::parse_with_limits("bomb.yaml", yaml, limits).unwrap_err();
        assert!(matches!(err, SourceError::AliasLimitExceeded { .. }));
    }

    #[test]
    fn tracks_multibyte_utf8_spans_accurately() {
        let yaml = "openapi: 3.1.0\ninfo:\n  title: 日本語タイトル\n  version: \"1.0.0\"\n";
        let (src, _) = SourceFile::parse("jp.yaml", yaml).expect("valid UTF-8 YAML");

        let ver_ptr: JsonPointer = "/info/version".parse().unwrap();
        let info = src.spans.get(&ver_ptr).expect("version node indexed");
        let key_slice = &src.text[info.key_span.unwrap().start..info.key_span.unwrap().end];
        let val_slice = &src.text[info.value_span.start..info.value_span.end];
        assert_eq!(key_slice, "version");
        assert_eq!(val_slice, "\"1.0.0\"");

        let (line, col) = src.lines.line_col(&src.text, info.key_span.unwrap().start);
        assert_eq!((line, col), (4, 3));
    }
}
