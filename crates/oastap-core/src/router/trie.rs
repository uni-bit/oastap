//! Prioritized segment-trie router matching OpenAPI path precedence rules.

use std::collections::BTreeMap;

use http::Method;
use miette::SourceSpan;
use percent_encoding::percent_decode_str;

use super::template::{PathTemplate, RouteShapeKey, Segment};
use crate::source::Span;
use crate::spec::error::SpecError;
use crate::spec::model::OperationId;

/// Successful route match produced by [`Router::match_request`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteMatch {
    pub operation_id: OperationId,
    pub path_params: BTreeMap<String, String>,
    /// `true` when `HEAD` was unmatched directly and fell back to `GET`.
    pub head_fallback: bool,
}

/// Outcome of routing an incoming HTTP `(method, uri_path)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteOutcome {
    Matched(RouteMatch),
    MethodNotAllowed {
        template: String,
        allowed_methods: Vec<Method>,
    },
    NotFound {
        trailing_slash_hint: Option<String>,
    },
    /// The path matches a template whose Path Item was skipped (external `$ref` under
    /// `--external-refs skip`); the exchange is excluded from verification.
    Skipped {
        template: String,
    },
    /// A path segment percent-decodes to bytes that are not valid UTF-8, so it cannot be
    /// compared with any template without losing information (`%FF` vs `%FE`).
    InvalidEncoding {
        raw_segment: String,
    },
}

/// Error returned by [`normalize_request_path`] when a segment's percent-encoded bytes are not
/// valid UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidPathEncoding {
    /// The offending segment exactly as it appeared on the wire (still percent-encoded).
    pub raw_segment: String,
}

#[derive(Debug, Clone)]
struct PartialEdge {
    prefix: String,
    suffix: String,
    node: TrieNode,
}

#[derive(Debug, Clone)]
struct TerminalEntry {
    template: String,
    segments: Vec<Segment>,
    methods: BTreeMap<Method, OperationId>,
    /// `true` for a Path Item whose definition was skipped; it has no operations.
    skipped: bool,
}

#[derive(Debug, Clone, Default)]
struct TrieNode {
    literals: BTreeMap<String, TrieNode>,
    partials: Vec<PartialEdge>,
    param: Option<Box<TrieNode>>,
    terminal_no_slash: Option<TerminalEntry>,
    terminal_trailing_slash: Option<TerminalEntry>,
}

/// Prioritized OpenAPI segment-trie router.
#[derive(Debug, Clone, Default)]
pub struct Router {
    root: TrieNode,
    registered_shapes: BTreeMap<RouteShapeKey, (String, Option<Span>)>,
}

impl Router {
    /// Creates an empty [`Router`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a path template without operations (used to detect duplicate empty path items).
    ///
    /// # Errors
    ///
    /// Returns [`SpecError::AmbiguousRoute`] if another template with the same routing shape was
    /// already registered.
    pub fn register_template_only(
        &mut self,
        template: &PathTemplate,
        span: Option<Span>,
    ) -> Result<(), SpecError> {
        self.check_shape_uniqueness(template, span)
    }

    /// Inserts an `(template, method) -> OperationId` mapping into the router.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError::AmbiguousRoute`] if a distinct template with the identical routing
    /// shape was already registered.
    pub fn insert(
        &mut self,
        template: &PathTemplate,
        method: Method,
        operation_id: OperationId,
        span: Option<Span>,
    ) -> Result<(), SpecError> {
        self.check_shape_uniqueness(template, span)?;
        self.terminal_for(template)
            .methods
            .insert(method, operation_id);
        Ok(())
    }

    /// Registers a path template whose Path Item definition was skipped, so requests matching
    /// it yield [`RouteOutcome::Skipped`] rather than [`RouteOutcome::NotFound`].
    ///
    /// # Errors
    ///
    /// Returns [`SpecError::AmbiguousRoute`] if a distinct template with the identical routing
    /// shape was already registered.
    pub fn insert_skipped(
        &mut self,
        template: &PathTemplate,
        span: Option<Span>,
    ) -> Result<(), SpecError> {
        self.check_shape_uniqueness(template, span)?;
        self.terminal_for(template).skipped = true;
        Ok(())
    }

    fn terminal_for(&mut self, template: &PathTemplate) -> &mut TerminalEntry {
        let mut current = &mut self.root;
        for seg in &template.segments {
            current = match seg {
                Segment::Literal(lit) => current.literals.entry(lit.clone()).or_default(),
                Segment::Partial { prefix, suffix, .. } => {
                    let pos = current
                        .partials
                        .iter()
                        .position(|e| e.prefix == *prefix && e.suffix == *suffix);
                    let idx = match pos {
                        Some(existing) => existing,
                        None => {
                            current.partials.push(PartialEdge {
                                prefix: prefix.clone(),
                                suffix: suffix.clone(),
                                node: TrieNode::default(),
                            });
                            current.partials.sort_by(|a, b| {
                                let len_a = a.prefix.len() + a.suffix.len();
                                let len_b = b.prefix.len() + b.suffix.len();
                                len_b
                                    .cmp(&len_a)
                                    .then_with(|| a.prefix.cmp(&b.prefix))
                                    .then_with(|| a.suffix.cmp(&b.suffix))
                            });
                            current
                                .partials
                                .iter()
                                .position(|e| e.prefix == *prefix && e.suffix == *suffix)
                                .unwrap_or(0)
                        }
                    };
                    &mut current.partials[idx].node
                }
                Segment::Param(_) => current.param.get_or_insert_with(Box::default),
            };
        }

        let terminal_slot = if template.trailing_slash {
            &mut current.terminal_trailing_slash
        } else {
            &mut current.terminal_no_slash
        };

        terminal_slot.get_or_insert_with(|| TerminalEntry {
            template: template.raw.clone(),
            segments: template.segments.clone(),
            methods: BTreeMap::new(),
            skipped: false,
        })
    }

    fn check_shape_uniqueness(
        &mut self,
        template: &PathTemplate,
        span: Option<Span>,
    ) -> Result<(), SpecError> {
        if let Some((existing_raw, existing_span)) = self.registered_shapes.get(&template.shape_key)
        {
            if existing_raw != &template.raw {
                return Err(SpecError::AmbiguousRoute {
                    template_a: existing_raw.clone(),
                    template_b: template.raw.clone(),
                    span_a: (*existing_span).map(SourceSpan::from),
                    span_b: span.map(SourceSpan::from),
                });
            }
        } else {
            self.registered_shapes
                .insert(template.shape_key.clone(), (template.raw.clone(), span));
        }
        Ok(())
    }

    /// Matches an incoming HTTP `(method, raw_uri_path)` against registered routes.
    #[must_use]
    pub fn match_request(
        &self,
        method: &Method,
        raw_uri_path: &str,
        base_paths: &[String],
    ) -> RouteOutcome {
        let (segments, trailing_slash) = match normalize_request_path(raw_uri_path, base_paths) {
            Ok(normalized) => normalized,
            Err(InvalidPathEncoding { raw_segment }) => {
                return RouteOutcome::InvalidEncoding { raw_segment };
            }
        };

        if let Some(terminal) = search_node(&self.root, &segments, trailing_slash) {
            return resolve_terminal(terminal, method, &segments);
        }

        let trailing_slash_hint = if !segments.is_empty() {
            search_node(&self.root, &segments, !trailing_slash).map(|t| t.template.clone())
        } else {
            None
        };

        RouteOutcome::NotFound {
            trailing_slash_hint,
        }
    }
}

fn resolve_terminal(
    terminal: &TerminalEntry,
    method: &Method,
    concrete_segments: &[String],
) -> RouteOutcome {
    if terminal.skipped {
        return RouteOutcome::Skipped {
            template: terminal.template.clone(),
        };
    }
    if let Some(&op_id) = terminal.methods.get(method) {
        let path_params = extract_path_params(&terminal.segments, concrete_segments);
        return RouteOutcome::Matched(RouteMatch {
            operation_id: op_id,
            path_params,
            head_fallback: false,
        });
    }

    if method == Method::HEAD
        && let Some(&get_op_id) = terminal.methods.get(&Method::GET)
    {
        let path_params = extract_path_params(&terminal.segments, concrete_segments);
        return RouteOutcome::Matched(RouteMatch {
            operation_id: get_op_id,
            path_params,
            head_fallback: true,
        });
    }

    RouteOutcome::MethodNotAllowed {
        template: terminal.template.clone(),
        allowed_methods: terminal.methods.keys().cloned().collect(),
    }
}

fn extract_path_params(
    template_segments: &[Segment],
    concrete_segments: &[String],
) -> BTreeMap<String, String> {
    let mut params = BTreeMap::new();
    for (tmpl_seg, actual_seg) in template_segments.iter().zip(concrete_segments.iter()) {
        match tmpl_seg {
            Segment::Literal(_) => {}
            Segment::Param(name) => {
                params.insert(name.clone(), actual_seg.clone());
            }
            Segment::Partial {
                prefix,
                param_name,
                suffix,
                multi_param: false,
            } => {
                let end = actual_seg.len().saturating_sub(suffix.len());
                if prefix.len() <= end {
                    params.insert(param_name.clone(), actual_seg[prefix.len()..end].to_owned());
                }
            }
            Segment::Partial {
                multi_param: true, ..
            } => {}
        }
    }
    params
}

fn search_node<'a>(
    node: &'a TrieNode,
    remaining: &[String],
    trailing_slash: bool,
) -> Option<&'a TerminalEntry> {
    let Some((head, tail)) = remaining.split_first() else {
        return if trailing_slash {
            node.terminal_trailing_slash.as_ref()
        } else {
            node.terminal_no_slash.as_ref()
        };
    };

    if let Some(child) = node.literals.get(head)
        && let Some(found) = search_node(child, tail, trailing_slash)
    {
        return Some(found);
    }

    for edge in &node.partials {
        if head.len() >= edge.prefix.len() + edge.suffix.len()
            && head.starts_with(&edge.prefix)
            && head.ends_with(&edge.suffix)
            && let Some(found) = search_node(&edge.node, tail, trailing_slash)
        {
            return Some(found);
        }
    }

    if let Some(param_node) = &node.param
        && let Some(found) = search_node(param_node, tail, trailing_slash)
    {
        return Some(found);
    }

    None
}

/// Strips query/fragment, removes the longest matching `base_path` on a segment boundary,
/// splits on `/`, and percent-decodes each segment individually.
///
/// Decoding is lossless: a segment whose decoded bytes are not valid UTF-8 is reported as
/// [`InvalidPathEncoding`] instead of being replaced with `U+FFFD`, which would make distinct
/// segments such as `%FF` and `%FE` compare equal.
///
/// # Errors
///
/// Returns [`InvalidPathEncoding`] if any segment does not percent-decode to valid UTF-8.
pub fn normalize_request_path(
    raw_uri_path: &str,
    base_paths: &[String],
) -> Result<(Vec<String>, bool), InvalidPathEncoding> {
    let (raw_segments, trailing_slash) = split_raw_request_path(raw_uri_path, base_paths);
    let segments = raw_segments
        .into_iter()
        .map(|seg| {
            decode_path_segment(seg).ok_or_else(|| InvalidPathEncoding {
                raw_segment: seg.to_owned(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok((segments, trailing_slash))
}

/// Strips query/fragment and the base path, then splits on `/` without decoding.
fn split_raw_request_path<'a>(
    raw_uri_path: &'a str,
    base_paths: &[String],
) -> (Vec<&'a str>, bool) {
    let without_frag = raw_uri_path.split('#').next().unwrap_or(raw_uri_path);
    let path_only = without_frag.split('?').next().unwrap_or(without_frag);
    let path = if path_only.is_empty() { "/" } else { path_only };

    let stripped = strip_base_path(path, base_paths);
    if stripped == "/" {
        return (Vec::new(), false);
    }

    let trailing_slash = stripped.ends_with('/');
    let inner = stripped
        .strip_prefix('/')
        .unwrap_or(stripped)
        .strip_suffix('/')
        .unwrap_or_else(|| stripped.strip_prefix('/').unwrap_or(stripped));

    if inner.is_empty() {
        return (Vec::new(), trailing_slash);
    }

    (inner.split('/').collect(), trailing_slash)
}

/// Returns the still percent-encoded value of path parameter `name` for a request already
/// matched against `template`.
///
/// Array parameters (`style: simple`) must be split on raw `,` before decoding so that an
/// escaped `%2C` stays inside its element. Parameters of multi-placeholder segments are not
/// extracted and yield `None`.
#[must_use]
pub fn raw_path_param_value(
    raw_uri_path: &str,
    base_paths: &[String],
    template: &PathTemplate,
    name: &str,
) -> Option<String> {
    let (raw_segments, _) = split_raw_request_path(raw_uri_path, base_paths);
    let (idx, segment) = template
        .segments
        .iter()
        .enumerate()
        .find(|(_, seg)| match seg {
            Segment::Param(param) => param == name,
            Segment::Partial {
                param_name,
                multi_param: false,
                ..
            } => param_name == name,
            _ => false,
        })?;
    let raw_seg = *raw_segments.get(idx)?;
    match segment {
        Segment::Partial { prefix, suffix, .. } => {
            strip_decoded_affixes(raw_seg, prefix.len(), suffix.len()).map(str::to_owned)
        }
        _ => Some(raw_seg.to_owned()),
    }
}

/// Removes a prefix and suffix measured in *decoded* bytes from a percent-encoded segment.
fn strip_decoded_affixes(raw: &str, prefix_len: usize, suffix_len: usize) -> Option<&str> {
    let bytes = raw.as_bytes();
    // Raw offsets where each decoded byte starts (`%XX` is one decoded byte), plus the end.
    let mut boundaries = Vec::with_capacity(bytes.len() + 1);
    let mut i = 0;
    while i < bytes.len() {
        boundaries.push(i);
        let escaped = bytes[i] == b'%'
            && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
        i += if escaped { 3 } else { 1 };
    }
    boundaries.push(bytes.len());
    let decoded_len = boundaries.len() - 1;
    if prefix_len + suffix_len > decoded_len {
        return None;
    }
    raw.get(boundaries[prefix_len]..boundaries[decoded_len - suffix_len])
}

/// Percent-decodes a single path segment, returning `None` when the decoded bytes are not
/// valid UTF-8.
#[must_use]
pub fn decode_path_segment(seg: &str) -> Option<String> {
    percent_decode_str(seg)
        .decode_utf8()
        .ok()
        .map(std::borrow::Cow::into_owned)
}

fn strip_base_path<'a>(path: &'a str, base_paths: &[String]) -> &'a str {
    for base in base_paths {
        if base.is_empty() {
            return path;
        }
        if let Some(rest) = path.strip_prefix(base.as_str()) {
            if rest.is_empty() {
                return "/";
            }
            if rest.starts_with('/') {
                return rest;
            }
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn literal_beats_partial_beats_param_and_backtracks() {
        let mut router = Router::new();
        let t_param = PathTemplate::parse("/pets/{petId}", None).unwrap();
        let t_partial_short = PathTemplate::parse("/pets/v{ver}", None).unwrap();
        let t_partial_long = PathTemplate::parse("/pets/v{ver}.json", None).unwrap();
        let t_literal = PathTemplate::parse("/pets/mine", None).unwrap();
        let t_deep_param = PathTemplate::parse("/pets/{petId}/toys", None).unwrap();

        router
            .insert(&t_param, Method::GET, OperationId(0), None)
            .unwrap();
        router
            .insert(&t_partial_short, Method::GET, OperationId(1), None)
            .unwrap();
        router
            .insert(&t_partial_long, Method::GET, OperationId(2), None)
            .unwrap();
        router
            .insert(&t_literal, Method::GET, OperationId(3), None)
            .unwrap();
        router
            .insert(&t_deep_param, Method::GET, OperationId(4), None)
            .unwrap();

        let empty_base = vec![String::new()];

        let m_lit = router.match_request(&Method::GET, "/pets/mine", &empty_base);
        assert_eq!(
            m_lit,
            RouteOutcome::Matched(RouteMatch {
                operation_id: OperationId(3),
                path_params: BTreeMap::new(),
                head_fallback: false,
            })
        );

        let m_long = router.match_request(&Method::GET, "/pets/v1.json", &empty_base);
        assert_eq!(
            m_long,
            RouteOutcome::Matched(RouteMatch {
                operation_id: OperationId(2),
                path_params: BTreeMap::from([("ver".to_owned(), "1".to_owned())]),
                head_fallback: false,
            })
        );

        let m_backtrack = router.match_request(&Method::GET, "/pets/mine/toys", &empty_base);
        assert_eq!(
            m_backtrack,
            RouteOutcome::Matched(RouteMatch {
                operation_id: OperationId(4),
                path_params: BTreeMap::from([("petId".to_owned(), "mine".to_owned())]),
                head_fallback: false,
            })
        );
    }

    #[test]
    fn percent_decodes_after_splitting_segments() {
        let mut router = Router::new();
        let t = PathTemplate::parse("/items/{id}", None).unwrap();
        router
            .insert(&t, Method::GET, OperationId(0), None)
            .unwrap();

        let res = router.match_request(&Method::GET, "/items/a%2Fb", &[String::new()]);
        assert_eq!(
            res,
            RouteOutcome::Matched(RouteMatch {
                operation_id: OperationId(0),
                path_params: BTreeMap::from([("id".to_owned(), "a/b".to_owned())]),
                head_fallback: false,
            })
        );
    }

    /// CR-018: lossy decoding mapped `%FF` and `%FE` to the same `U+FFFD`, so a template literal
    /// matched a different byte sequence. Invalid UTF-8 is now reported explicitly.
    #[test]
    fn invalid_utf8_percent_encoding_is_reported_not_replaced() {
        let mut router = Router::new();
        let t = PathTemplate::parse("/p/{id}", None).unwrap();
        router
            .insert(&t, Method::GET, OperationId(0), None)
            .unwrap();

        assert_eq!(
            router.match_request(&Method::GET, "/p/%FE", &[String::new()]),
            RouteOutcome::InvalidEncoding {
                raw_segment: "%FE".to_owned()
            }
        );
        assert_eq!(
            normalize_request_path("/p/%E3%81%82", &[String::new()]),
            Ok((vec!["p".to_owned(), "\u{3042}".to_owned()], false))
        );
        assert_eq!(
            normalize_request_path("/p/%FF", &[String::new()]),
            Err(InvalidPathEncoding {
                raw_segment: "%FF".to_owned()
            })
        );

        let err = PathTemplate::parse("/p/%FF", None).unwrap_err();
        assert!(
            matches!(err, SpecError::InvalidPathTemplate { ref reason, .. } if reason.contains("not valid UTF-8")),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn base_path_boundary_and_head_fallback_and_trailing_slash() {
        let mut router = Router::new();
        let t = PathTemplate::parse("/pets", None).unwrap();
        router
            .insert(&t, Method::GET, OperationId(7), None)
            .unwrap();

        let bases = vec!["/api/v1".to_owned()];

        assert!(matches!(
            router.match_request(&Method::GET, "/api/v10/pets", &bases),
            RouteOutcome::NotFound { .. }
        ));

        assert_eq!(
            router.match_request(&Method::HEAD, "/api/v1/pets?limit=10", &bases),
            RouteOutcome::Matched(RouteMatch {
                operation_id: OperationId(7),
                path_params: BTreeMap::new(),
                head_fallback: true,
            })
        );

        assert_eq!(
            router.match_request(&Method::GET, "/api/v1/pets/", &bases),
            RouteOutcome::NotFound {
                trailing_slash_hint: Some("/pets".to_owned()),
            }
        );
    }

    #[test]
    fn rejects_ambiguous_route_shapes() {
        let mut router = Router::new();
        let t1 = PathTemplate::parse("/pets/{id}", None).unwrap();
        let t2 = PathTemplate::parse("/pets/{petId}", None).unwrap();
        router
            .insert(&t1, Method::GET, OperationId(0), None)
            .unwrap();
        let err = router
            .insert(&t2, Method::POST, OperationId(1), None)
            .unwrap_err();
        assert!(matches!(err, SpecError::AmbiguousRoute { .. }));
    }

    fn arb_segment_spec() -> impl Strategy<Value = (String, String)> {
        prop_oneof![
            "[a-z]{1,6}".prop_map(|lit| (lit.clone(), lit)),
            ("[a-z]{1,3}", "[a-z]{1,3}", "[a-z0-9]{1,5}").prop_map(|(pre, suf, val)| {
                (format!("{pre}{{p}}{suf}"), format!("{pre}{val}{suf}"))
            }),
            "[a-z0-9_-]{1,6}".prop_map(|val| ("{p}".to_owned(), val)),
        ]
    }

    proptest! {
        #[test]
        fn pbt_router_always_matches_registered_concrete_paths(
            routes in prop::collection::vec(prop::collection::vec(arb_segment_spec(), 1..=4), 1..=12),
            target_idx in 0usize..12,
        ) {
            let mut router = Router::new();
            let mut inserted = Vec::new();

            for (idx, segs) in routes.into_iter().enumerate() {
                // Path parameter names must be unique within one template (`/a{p}a/a{p}a` would
                // collapse into a single `path_params` entry), so suffix each name with its position.
                let raw_tmpl = format!(
                    "/{}",
                    segs.iter()
                        .enumerate()
                        .map(|(pos, (t, _))| t.replace("{p}", &format!("{{p{pos}}}")))
                        .collect::<Vec<_>>()
                        .join("/")
                );
                let concrete = format!("/{}", segs.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>().join("/"));
                let tmpl = PathTemplate::parse(&raw_tmpl, None).unwrap();
                if router.insert(&tmpl, Method::GET, OperationId(idx as u32), None).is_ok() {
                    inserted.push((tmpl, concrete));
                }
            }

            prop_assume!(!inserted.is_empty());
            let (chosen_tmpl, chosen_concrete) = &inserted[target_idx % inserted.len()];
            let outcome = router.match_request(&Method::GET, chosen_concrete, &[String::new()]);
            match outcome {
                RouteOutcome::Matched(m) => {
                    prop_assert!(!m.head_fallback);
                    prop_assert_eq!(m.path_params.len(), chosen_tmpl.segments.iter().filter(|s| !matches!(s, Segment::Literal(_))).count());
                }
                other => prop_assert!(false, "expected Matched for {chosen_concrete}, got {other:?}"),
            }
        }
    }
}
