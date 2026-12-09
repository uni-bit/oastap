//! OpenAPI path template parsing and route-shape conflict detection.

use miette::SourceSpan;

use super::trie::decode_path_segment;
use crate::spec::error::SpecError;

/// A single parsed segment of an OpenAPI path template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// Exact literal segment (percent-decoded), e.g. `mine` in `/pets/mine`.
    Literal(String),
    /// Partially parameterized segment, e.g. `v{version}.json` (`prefix = "v"`, `suffix = ".json"`).
    Partial {
        prefix: String,
        param_name: String,
        suffix: String,
        multi_param: bool,
    },
    /// Full-segment parameter, e.g. `{petId}`.
    Param(String),
}

/// Canonical routing shape used to detect ambiguous duplicate templates at load time
/// (e.g., `/pets/{id}` vs `/pets/{petId}`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RouteShapeKey {
    segments: Vec<SegmentShape>,
    trailing_slash: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum SegmentShape {
    Literal(String),
    Partial { prefix: String, suffix: String },
    Param,
}

/// Parsed OpenAPI path template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathTemplate {
    pub raw: String,
    pub segments: Vec<Segment>,
    pub trailing_slash: bool,
    pub shape_key: RouteShapeKey,
}

impl PathTemplate {
    /// Parses an OpenAPI path template string such as `"/pets/{petId}"`.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError::InvalidPathTemplate`] if the template does not start with `/`,
    /// contains empty `//` segments, or has malformed `{...}` braces.
    pub fn parse(raw: &str, span: Option<SourceSpan>) -> Result<Self, SpecError> {
        if !raw.starts_with('/') {
            return Err(SpecError::InvalidPathTemplate {
                template: raw.to_owned(),
                reason: "path template must start with `/`".to_owned(),
                span,
            });
        }

        if raw == "/" {
            return Ok(Self {
                raw: raw.to_owned(),
                segments: Vec::new(),
                trailing_slash: false,
                shape_key: RouteShapeKey {
                    segments: Vec::new(),
                    trailing_slash: false,
                },
            });
        }

        let trailing_slash = raw.ends_with('/');
        let trimmed = raw
            .strip_prefix('/')
            .unwrap_or(raw)
            .strip_suffix('/')
            .unwrap_or_else(|| raw.strip_prefix('/').unwrap_or(raw));

        let mut segments = Vec::new();
        let mut shapes = Vec::new();

        for raw_seg in trimmed.split('/') {
            if raw_seg.is_empty() {
                return Err(SpecError::InvalidPathTemplate {
                    template: raw.to_owned(),
                    reason: "path template must not contain empty `//` segments".to_owned(),
                    span,
                });
            }
            let seg = parse_segment(raw, raw_seg, span)?;
            let shape = match &seg {
                Segment::Literal(lit) => SegmentShape::Literal(lit.clone()),
                Segment::Partial { prefix, suffix, .. } => SegmentShape::Partial {
                    prefix: prefix.clone(),
                    suffix: suffix.clone(),
                },
                Segment::Param(_) => SegmentShape::Param,
            };
            segments.push(seg);
            shapes.push(shape);
        }

        Ok(Self {
            raw: raw.to_owned(),
            segments,
            trailing_slash,
            shape_key: RouteShapeKey {
                segments: shapes,
                trailing_slash,
            },
        })
    }

    /// Returns the names of all parameters that share a segment with another placeholder
    /// (e.g. `name` and `ext` in `/files/{name}.{ext}`). The router does not extract them.
    #[must_use]
    pub fn multi_param_names(&self) -> Vec<String> {
        let inner = self.raw.trim_matches('/');
        inner
            .split('/')
            .filter(|seg| seg.matches('{').count() > 1)
            .flat_map(|seg| {
                seg.split('{')
                    .skip(1)
                    .filter_map(|rest| rest.split_once('}').map(|(name, _)| name.to_owned()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Returns `true` if any segment contains more than one `{param}` placeholder.
    #[must_use]
    pub fn has_multi_param_segment(&self) -> bool {
        self.segments.iter().any(|s| {
            matches!(
                s,
                Segment::Partial {
                    multi_param: true,
                    ..
                }
            )
        })
    }
}

fn parse_segment(
    full_template: &str,
    raw_seg: &str,
    span: Option<SourceSpan>,
) -> Result<Segment, SpecError> {
    let decode_segment = |part: &str| {
        decode_path_segment(part).ok_or_else(|| SpecError::InvalidPathTemplate {
            template: full_template.to_owned(),
            reason: format!("percent-encoded bytes in segment `{raw_seg}` are not valid UTF-8"),
            span,
        })
    };

    if !raw_seg.contains(['{', '}']) {
        return Ok(Segment::Literal(decode_segment(raw_seg)?));
    }

    // Validate balanced `{...}` braces without nesting.
    let mut param_spans: Vec<(usize, usize)> = Vec::new();
    let mut open_pos: Option<usize> = None;

    for (idx, ch) in raw_seg.char_indices() {
        match ch {
            '{' => {
                if open_pos.is_some() {
                    return Err(SpecError::InvalidPathTemplate {
                        template: full_template.to_owned(),
                        reason: format!("nested `{{` in segment `{raw_seg}`"),
                        span,
                    });
                }
                open_pos = Some(idx);
            }
            '}' => {
                let Some(start) = open_pos.take() else {
                    return Err(SpecError::InvalidPathTemplate {
                        template: full_template.to_owned(),
                        reason: format!("unmatched `}}` in segment `{raw_seg}`"),
                        span,
                    });
                };
                if idx == start + 1 {
                    return Err(SpecError::InvalidPathTemplate {
                        template: full_template.to_owned(),
                        reason: format!("empty parameter `{{}}` in segment `{raw_seg}`"),
                        span,
                    });
                }
                param_spans.push((start, idx + 1));
            }
            _ => {}
        }
    }

    if open_pos.is_some() {
        return Err(SpecError::InvalidPathTemplate {
            template: full_template.to_owned(),
            reason: format!("unclosed `{{` in segment `{raw_seg}`"),
            span,
        });
    }

    let first = param_spans[0];
    let last = *param_spans.last().unwrap_or(&first);

    if param_spans.len() == 1 && first.0 == 0 && first.1 == raw_seg.len() {
        let param_name = raw_seg[1..raw_seg.len() - 1].to_owned();
        return Ok(Segment::Param(param_name));
    }

    let prefix = decode_segment(&raw_seg[..first.0])?;
    let suffix = decode_segment(&raw_seg[last.1..])?;
    let param_name = raw_seg[first.0 + 1..first.1 - 1].to_owned();

    Ok(Segment::Partial {
        prefix,
        param_name,
        suffix,
        multi_param: param_spans.len() > 1,
    })
}
