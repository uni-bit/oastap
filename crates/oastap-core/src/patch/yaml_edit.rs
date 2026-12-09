//! Comment- and format-preserving YAML edits driven by [`SpanIndex`] (`docs/algorithms.md` §5.3).
//!
//! Every [`PatchOp`] is planned as a byte-range [`TextEdit`] against the **original** text:
//!
//! - `add` of a new key → insertion after the last line of the parent `BlockMap`;
//! - `replace` (or `add` of an existing key) → rewrite of a plain `Scalar` value;
//! - `remove` → deletion of the whole line(s) of a `BlockSeq` item or a `BlockMap` entry.
//!
//! Anything else (`FlowMap`, `FlowSeq` or anything nested in them, block scalars, nodes
//! materialized via an alias or merge key, ...) returns [`EditError::Unsupported`] so the caller
//! can fall back to RFC 6902 output.
//! Edits are checked for overlap, applied in descending byte order, and the result is re-parsed
//! and compared with the RFC 6902 application of the same ops before it is returned.

use serde_json::Value;

use super::emit::{emit_block_entry, emit_flow};
use super::ops::{PatchOp, apply};
use crate::pointer::JsonPointer;
use crate::source::{NodeInfo, NodeKind, SourceFile, SpanIndex};

/// Reason a set of operations cannot be applied as a surgical text edit.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EditError {
    #[error("cannot edit `{pointer}` in place: {reason}")]
    Unsupported { pointer: String, reason: String },
    #[error("planned YAML edits overlap")]
    Overlap,
    #[error("edit range {start}..{end} is not a valid range of character boundaries")]
    InvalidRange { start: usize, end: usize },
    #[error("surgical edit result diverges from JSON Patch application: {0}")]
    Verification(String),
}

/// One planned byte-range replacement in the original text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub start: usize,
    pub end: usize,
    pub text: String,
    /// Index of the originating op (keeps same-position insertions in op order).
    pub order: usize,
    /// Pointer depth of the edited container. Insertions sharing one offset (nested mappings
    /// that end on the same line) are laid out deepest first so each lands in its own mapping.
    pub depth: usize,
}

fn unsupported(pointer: &JsonPointer, reason: impl Into<String>) -> EditError {
    EditError::Unsupported {
        pointer: pointer.to_string(),
        reason: reason.into(),
    }
}

/// Applies `ops` to the YAML `source` text, preserving comments and formatting elsewhere.
///
/// `original` must be the value parsed from `source` (see [`crate::infer::raw_document`]).
///
/// # Errors
///
/// Returns [`EditError`] if an operation targets an unsupported node style, the planned edits
/// overlap, or the edited text does not re-parse to the RFC 6902 result.
pub fn edit_yaml(
    source: &SourceFile,
    original: &Value,
    ops: &[PatchOp],
) -> Result<String, EditError> {
    let text: &str = &source.text;
    let planner = Planner {
        text,
        spans: &source.spans,
        newline: match text.find(['\r', '\n']) {
            Some(i) if text[i..].starts_with("\r\n") => "\r\n",
            Some(i) if text.as_bytes()[i] == b'\r' => "\r",
            _ => "\n",
        },
    };
    let mut edits = Vec::with_capacity(ops.len());
    for (order, op) in ops.iter().enumerate() {
        edits.push(planner.plan(op, order)?);
    }
    let edited = apply_edits(text, edits)?;

    let mut expected = original.clone();
    apply(&mut expected, ops).map_err(|err| EditError::Verification(err.to_string()))?;
    let (_, reparsed) = SourceFile::parse(source.path.clone(), edited.as_str())
        .map_err(|err| EditError::Verification(err.to_string()))?;
    if reparsed != expected {
        return Err(EditError::Verification(
            "re-parsed document differs from the JSON Patch result".to_owned(),
        ));
    }
    Ok(edited)
}

/// Validates that `edits` do not overlap and applies them in descending byte order.
///
/// # Errors
///
/// Returns [`EditError::InvalidRange`] if an edit is reversed, out of bounds, or does not start
/// and end on UTF-8 character boundaries, and [`EditError::Overlap`] if two edits touch the
/// same bytes.
pub fn apply_edits(text: &str, mut edits: Vec<TextEdit>) -> Result<String, EditError> {
    if let Some(bad) = edits.iter().find(|e| {
        e.start > e.end || !text.is_char_boundary(e.start) || !text.is_char_boundary(e.end)
    }) {
        return Err(EditError::InvalidRange {
            start: bad.start,
            end: bad.end,
        });
    }
    edits.sort_by(|a, b| a.start.cmp(&b.start).then(a.end.cmp(&b.end)));
    // Sorted by `(start, end)`, two edits collide iff the later one starts before the earlier
    // one ends; insertions at the same offset (or at a deletion boundary) are allowed.
    if edits.windows(2).any(|pair| pair[1].start < pair[0].end) {
        return Err(EditError::Overlap);
    }
    // Descending start; at one position deletions/replacements before insertions. Text inserted
    // later at the same offset ends up in front, so apply shallow containers first and, within
    // one container, later ops first.
    edits.sort_by(|a, b| {
        b.start
            .cmp(&a.start)
            .then(b.end.cmp(&a.end))
            .then(a.depth.cmp(&b.depth))
            .then(b.order.cmp(&a.order))
    });
    let mut out = text.to_owned();
    for edit in edits {
        out.replace_range(edit.start..edit.end, &edit.text);
    }
    Ok(out)
}

struct Planner<'a> {
    text: &'a str,
    spans: &'a SpanIndex,
    newline: &'static str,
}

impl Planner<'_> {
    fn plan(&self, op: &PatchOp, order: usize) -> Result<TextEdit, EditError> {
        match op {
            PatchOp::Add { path, value } => {
                if self.spans.get(path).is_some() {
                    self.plan_replace(path, value, order)
                } else {
                    self.plan_insert(path, value, order)
                }
            }
            PatchOp::Replace { path, value } => self.plan_replace(path, value, order),
            PatchOp::Remove { path } => self.plan_remove(path, order),
        }
    }

    fn node(&self, ptr: &JsonPointer) -> Result<&NodeInfo, EditError> {
        let info = self
            .spans
            .get(ptr)
            .ok_or_else(|| unsupported(ptr, "node not found in source"))?;
        if info.via_alias {
            return Err(unsupported(
                ptr,
                "node is materialized via an alias or merge key",
            ));
        }
        Ok(info)
    }

    fn descendants<'s>(
        &'s self,
        ptr: &'s JsonPointer,
    ) -> impl Iterator<Item = (&'s JsonPointer, &'s NodeInfo)> + 's {
        self.spans
            .iter()
            .filter(move |(p, _)| p.starts_with(ptr) && *p != ptr)
    }

    fn children(&self, ptr: &JsonPointer) -> Vec<NodeInfo> {
        self.descendants(ptr)
            .filter(|(p, _)| p.len() == ptr.len() + 1)
            .map(|(_, info)| *info)
            .collect()
    }

    /// Rejects targets inside flow collections (`{...}` / `[...]`), which are not edited in place.
    fn ensure_block_context(&self, ptr: &JsonPointer) -> Result<(), EditError> {
        let tokens = ptr.tokens();
        for len in 0..tokens.len() {
            let ancestor = JsonPointer::from_tokens(tokens[..len].to_vec());
            if let Some(info) = self.spans.get(&ancestor)
                && matches!(info.kind, NodeKind::FlowMap | NodeKind::FlowSeq)
            {
                return Err(unsupported(
                    ptr,
                    format!("`{ancestor}` is a flow collection"),
                ));
            }
        }
        Ok(())
    }

    fn ensure_no_alias_below(&self, ptr: &JsonPointer) -> Result<(), EditError> {
        if self.descendants(ptr).any(|(_, info)| info.via_alias) {
            return Err(unsupported(
                ptr,
                "subtree contains alias or merge-key nodes",
            ));
        }
        Ok(())
    }

    /// End offset of the last syntactic token belonging to `ptr` (and its subtree).
    fn content_end(&self, ptr: &JsonPointer, include_self: bool) -> Option<usize> {
        self.spans
            .iter()
            .filter(|(p, _)| p.starts_with(ptr) && (include_self || *p != ptr))
            .flat_map(|(_, info)| {
                let value_end = matches!(
                    info.kind,
                    NodeKind::Scalar | NodeKind::FlowMap | NodeKind::FlowSeq
                )
                .then_some(info.value_span.end);
                [info.key_span.map(|k| k.end), value_end]
            })
            .flatten()
            .max()
    }

    fn line_start(&self, pos: usize) -> usize {
        self.text[..pos].rfind(['\n', '\r']).map_or(0, |i| i + 1)
    }

    /// Offset just past the newline that ends the line holding the last non-blank byte before
    /// `pos` (or the end of the text).
    fn line_end_after(&self, pos: usize) -> usize {
        let bytes = self.text.as_bytes();
        let mut p = pos.min(bytes.len());
        while p > 0 && matches!(bytes[p - 1], b' ' | b'\t' | b'\r' | b'\n') {
            p -= 1;
        }
        match self.text[p..].find(['\r', '\n']) {
            Some(i) => {
                let at = p + i;
                at + if self.text[at..].starts_with("\r\n") {
                    2
                } else {
                    1
                }
            }
            None => self.text.len(),
        }
    }

    fn plan_insert(
        &self,
        path: &JsonPointer,
        value: &Value,
        order: usize,
    ) -> Result<TextEdit, EditError> {
        let Some((parent, key)) = path.parent() else {
            return Err(unsupported(path, "cannot add the document root"));
        };
        let parent_info = self.node(&parent)?;
        if parent_info.kind != NodeKind::BlockMap {
            return Err(unsupported(
                path,
                format!("parent is {:?}, not a block mapping", parent_info.kind),
            ));
        }
        self.ensure_no_alias_below(&parent)?;
        let first_key = self
            .children(&parent)
            .iter()
            .filter_map(|c| c.key_span)
            .min_by_key(|k| k.start)
            .ok_or_else(|| unsupported(path, "parent mapping has no keys"))?;
        let indent = self.text[self.line_start(first_key.start)..first_key.start]
            .trim_start_matches('\u{feff}')
            .chars()
            .count();
        let end = self
            .content_end(&parent, false)
            .ok_or_else(|| unsupported(path, "cannot locate end of parent mapping"))?;
        let at = self.line_end_after(end);
        let mut text = emit_block_entry(key, value, indent, self.newline);
        if at == self.text.len() && !self.text.is_empty() && !self.text.ends_with(['\r', '\n']) {
            // The last line has no newline: start the entry on a new line and keep the file
            // without a final newline (several insertions at the end each do the same).
            text.insert_str(0, self.newline);
            let trimmed = text.trim_end_matches(['\r', '\n']).len();
            text.truncate(trimmed);
        }
        Ok(TextEdit {
            start: at,
            end: at,
            text,
            order,
            depth: parent.len(),
        })
    }

    fn plan_replace(
        &self,
        path: &JsonPointer,
        value: &Value,
        order: usize,
    ) -> Result<TextEdit, EditError> {
        let info = self.node(path)?;
        if info.kind != NodeKind::Scalar {
            return Err(unsupported(
                path,
                format!("target is {:?}, not a scalar", info.kind),
            ));
        }
        self.ensure_block_context(path)?;
        let raw = &self.text[info.value_span.start..info.value_span.end];
        if raw.starts_with(['|', '>', '!', '&', '*']) || raw.contains(['\r', '\n']) {
            return Err(unsupported(
                path,
                "block, tagged, anchored, or multi-line scalar",
            ));
        }
        Ok(TextEdit {
            start: info.value_span.start,
            end: info.value_span.end,
            text: emit_flow(value),
            order,
            depth: path.len(),
        })
    }

    fn plan_remove(&self, path: &JsonPointer, order: usize) -> Result<TextEdit, EditError> {
        let Some((parent, _)) = path.parent() else {
            return Err(unsupported(path, "cannot remove the document root"));
        };
        let parent_info = self.node(&parent)?;
        let info = self.node(path)?;
        self.ensure_no_alias_below(path)?;
        if self.children(&parent).len() < 2 {
            return Err(unsupported(
                path,
                "removing the only entry would empty the parent",
            ));
        }
        let start = match parent_info.kind {
            NodeKind::BlockSeq => {
                if info.kind != NodeKind::Scalar {
                    return Err(unsupported(
                        path,
                        "only scalar sequence items can be removed",
                    ));
                }
                let line = self.line_start(info.value_span.start);
                if self.text[line..info.value_span.start].trim() != "-" {
                    return Err(unsupported(
                        path,
                        "sequence item does not start its own line",
                    ));
                }
                line
            }
            NodeKind::BlockMap => {
                let key = info
                    .key_span
                    .ok_or_else(|| unsupported(path, "mapping entry without key span"))?;
                let line = self.line_start(key.start);
                if !self.text[line..key.start].trim().is_empty() {
                    return Err(unsupported(path, "mapping key does not start its own line"));
                }
                line
            }
            other => {
                return Err(unsupported(
                    path,
                    format!("parent is {other:?}, not a block collection"),
                ));
            }
        };
        let end = self
            .content_end(path, true)
            .ok_or_else(|| unsupported(path, "cannot locate end of entry"))?;
        let end = self.line_end_after(end);
        // Removing the last line of a file without a final newline: also remove the newline
        // before it, so the result still ends without one.
        let start = if end == self.text.len() && !self.text.ends_with(['\r', '\n']) && start > 0 {
            self.text[..start]
                .strip_suffix(self.newline)
                .or_else(|| self.text[..start].strip_suffix('\n'))
                .map_or(start, str::len)
        } else {
            start
        };
        Ok(TextEdit {
            start,
            end,
            text: String::new(),
            order,
            depth: path.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn run(yaml: &str, ops: &[PatchOp]) -> Result<String, EditError> {
        let (source, value) = SourceFile::parse("t.yaml", yaml).unwrap();
        edit_yaml(&source, &value, ops)
    }

    fn ptr(s: &str) -> JsonPointer {
        s.parse().unwrap()
    }

    #[test]
    fn edits_preserve_comments_and_layout() {
        let yaml = "\
# top comment
schema:
  type: integer # trailing comment
  required:
    - a   # keep a
    - b
  properties:
    a:
      type: string
    # dangling comment
other: 1
";
        let out = run(
            yaml,
            &[
                PatchOp::Replace {
                    path: ptr("/schema/type"),
                    value: json!(["integer", "null"]),
                },
                PatchOp::Remove {
                    path: ptr("/schema/required/1"),
                },
                PatchOp::Add {
                    path: ptr("/schema/properties/c"),
                    value: json!({"type": "boolean"}),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            out,
            "\
# top comment
schema:
  type: [integer, \"null\"] # trailing comment
  required:
    - a   # keep a
  properties:
    a:
      type: string
    c:
      type: boolean
    # dangling comment
other: 1
"
        );
    }

    #[test]
    fn nested_mappings_ending_on_one_line_get_their_own_insertions() {
        let yaml = "s:
  type: object
  properties:
    a:
      type: string
";
        let out = run(
            yaml,
            &[
                PatchOp::Add {
                    path: ptr("/s/nullable"),
                    value: json!(true),
                },
                PatchOp::Add {
                    path: ptr("/s/properties/b"),
                    value: json!({"type": "integer"}),
                },
                PatchOp::Add {
                    path: ptr("/s/properties/a/nullable"),
                    value: json!(true),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            out,
            "s:
  type: object
  properties:
    a:
      type: string
      nullable: true
    b:
      type: integer
  nullable: true
"
        );
    }

    #[test]
    fn removes_whole_mapping_entry() {
        let yaml = "s:\n  type: object\n  required:\n    - a\n  x: 1\n";
        let out = run(
            yaml,
            &[PatchOp::Remove {
                path: ptr("/s/required"),
            }],
        )
        .unwrap();
        assert_eq!(out, "s:\n  type: object\n  x: 1\n");
    }

    #[test]
    fn flow_and_alias_nodes_are_unsupported() {
        let flow = run(
            "s: {type: string}\n",
            &[PatchOp::Add {
                path: ptr("/s/nullable"),
                value: json!(true),
            }],
        );
        assert!(matches!(flow, Err(EditError::Unsupported { .. })));

        let alias = run(
            "base: &b\n  type: string\ns:\n  <<: *b\n  description: x\n",
            &[PatchOp::Replace {
                path: ptr("/s/type"),
                value: json!("integer"),
            }],
        );
        assert!(matches!(alias, Err(EditError::Unsupported { .. })));
    }

    #[test]
    fn keeps_crlf_line_endings_and_missing_final_newline() {
        let yaml = "a:\r\n  b: 1";
        let out = run(
            yaml,
            &[PatchOp::Add {
                path: ptr("/a/c"),
                value: json!("x"),
            }],
        )
        .unwrap();
        assert_eq!(out, "a:\r\n  b: 1\r\n  c: x");
    }

    #[test]
    fn several_insertions_at_the_end_keep_the_missing_final_newline() {
        let yaml = "a:\r\n  b:\r\n    t: string";
        let out = run(
            yaml,
            &[
                PatchOp::Add {
                    path: ptr("/a/b/nullable"),
                    value: json!(true),
                },
                PatchOp::Add {
                    path: ptr("/a/c"),
                    value: json!({"type": "integer"}),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            out,
            "a:\r\n  b:\r\n    t: string\r\n    nullable: true\r\n  c:\r\n    type: integer"
        );
    }

    #[test]
    fn removing_the_last_line_keeps_the_missing_final_newline() {
        let yaml = "s:\n  required:\n    - a\n    - b";
        let out = run(
            yaml,
            &[PatchOp::Remove {
                path: ptr("/s/required/1"),
            }],
        )
        .unwrap();
        assert_eq!(out, "s:\n  required:\n    - a");
    }

    #[test]
    fn scalars_nested_in_flow_collections_are_unsupported() {
        for (yaml, path) in [
            ("s:\n  schema: {type: integer}\n", "/s/schema/type"),
            ("s:\n  types: [integer, string]\n", "/s/types/0"),
            ("{s: {type: integer}}\n", "/s/type"),
        ] {
            let out = run(
                yaml,
                &[PatchOp::Replace {
                    path: ptr(path),
                    value: json!("number"),
                }],
            );
            assert!(
                matches!(out, Err(EditError::Unsupported { .. })),
                "{yaml}: {out:?}"
            );
        }
    }

    #[test]
    fn invalid_edit_ranges_are_rejected() {
        let edit = |start, end| TextEdit {
            start,
            end,
            text: "x".to_owned(),
            order: 0,
            depth: 0,
        };
        for (start, end) in [(1, 2), (0, 1), (4, 3), (0, 99), (99, 99)] {
            assert_eq!(
                apply_edits("日本", vec![edit(start, end)]),
                Err(EditError::InvalidRange { start, end }),
                "{start}..{end}"
            );
        }
        assert_eq!(apply_edits("日本", vec![edit(3, 6)]).unwrap(), "日x");
        assert_eq!(apply_edits("日本", vec![edit(6, 6)]).unwrap(), "日本x");
    }
}
