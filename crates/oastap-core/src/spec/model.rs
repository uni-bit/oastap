//! OpenAPI intermediate representation data types and `servers` base-path derivation.

use std::collections::{BTreeMap, BTreeSet};

use http::Method;
use serde_json::Value;

use super::media::MediaRange;
use crate::pointer::JsonPointer;
use crate::router::PathTemplate;

/// Zero-based dense index identifying an [`Operation`] in [`super::Spec::operations`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OperationId(pub u32);

/// OpenAPI parameter location (`in`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ParamLocation {
    Path,
    Query,
    Header,
    Cookie,
}

impl ParamLocation {
    /// Returns the OpenAPI `in` keyword string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Query => "query",
            Self::Header => "header",
            Self::Cookie => "cookie",
        }
    }
}

/// OpenAPI parameter serialization style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamStyle {
    Simple,
    Form,
    Unsupported(String),
}

/// Resolved OpenAPI parameter definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameter {
    /// Normalized parameter name (ASCII lowercase when `location == Header`).
    pub name: String,
    /// Original parameter name from the specification.
    pub raw_name: String,
    pub location: ParamLocation,
    pub required: bool,
    pub style: ParamStyle,
    pub explode: bool,
    pub schema_pointer: Option<JsonPointer>,
    pub pointer: JsonPointer,
}

/// Media type entry under `content`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaContent {
    pub media_range: MediaRange,
    pub schema_pointer: Option<JsonPointer>,
    pub pointer: JsonPointer,
}

/// Resolved OpenAPI `requestBody` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestBody {
    pub required: bool,
    pub content: Vec<MediaContent>,
    pub pointer: JsonPointer,
}

/// Resolved OpenAPI response `headers` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderSpec {
    /// ASCII lowercase header name.
    pub name: String,
    pub required: bool,
    pub schema_pointer: Option<JsonPointer>,
    pub pointer: JsonPointer,
}

/// Resolved OpenAPI response definition for a status key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseSpec {
    pub status: StatusKey,
    pub content: Vec<MediaContent>,
    pub headers: Vec<HeaderSpec>,
    pub pointer: JsonPointer,
}

/// Response status key (`200`, `2XX`, or `default`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StatusKey {
    Exact(u16),
    Range(u8),
    Default,
}

impl StatusKey {
    /// Parses an OpenAPI response key (`"200"`, `"2XX"`, `"default"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        if raw == "default" {
            return Some(Self::Default);
        }
        if raw.len() == 3 {
            let bytes = raw.as_bytes();
            if matches!(bytes[0], b'1'..=b'5')
                && matches!(bytes[1], b'X' | b'x')
                && matches!(bytes[2], b'X' | b'x')
            {
                return Some(Self::Range(bytes[0] - b'0'));
            }
            if bytes.iter().all(u8::is_ascii_digit) {
                let code: u16 = raw.parse().ok()?;
                if (100..=599).contains(&code) {
                    return Some(Self::Exact(code));
                }
            }
        }
        None
    }

    /// Formats the canonical OpenAPI status key string.
    #[must_use]
    pub fn as_canonical_string(self) -> String {
        match self {
            Self::Exact(code) => code.to_string(),
            Self::Range(digit) => format!("{digit}XX"),
            Self::Default => "default".to_owned(),
        }
    }
}

/// Collection of response definitions for an [`Operation`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Responses {
    pub entries: BTreeMap<StatusKey, ResponseSpec>,
}

impl Responses {
    /// Resolves an observed HTTP status code using OpenAPI precedence:
    /// `Exact(status)` -> `Range(status / 100)` -> `Default`.
    #[must_use]
    pub fn resolve(&self, status: u16) -> Option<&ResponseSpec> {
        if let Some(exact) = self.entries.get(&StatusKey::Exact(status)) {
            return Some(exact);
        }
        let class = u8::try_from(status / 100).ok()?;
        if let Some(range) = self.entries.get(&StatusKey::Range(class)) {
            return Some(range);
        }
        self.entries.get(&StatusKey::Default)
    }
}

/// Single HTTP operation (method + path template) in an OpenAPI specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    pub id: OperationId,
    pub method: Method,
    pub template: PathTemplate,
    pub operation_id: Option<String>,
    pub pointer: JsonPointer,
    pub parameters: Vec<Parameter>,
    pub request_body: Option<RequestBody>,
    pub responses: Responses,
    pub deprecated: bool,
}

/// Derives normalized base paths sorted by descending byte length (with lexicographical tie-break).
///
/// Follows `docs/algorithms.md` §2.1:
/// 1. When `cli_base_path` is provided, `servers` are ignored and only `normalize_base_path` is used.
/// 2. Otherwise, expands `{var}` placeholders in `servers[*].url` using `variables[var].default`,
///    extracts the path component, strips trailing `/`, deduplicates, and sorts by descending length.
/// 3. Defaults to `vec!["".to_owned()]` when `servers` is absent or empty.
#[must_use]
pub fn derive_base_paths(doc: &Value, cli_base_path: Option<&str>) -> Vec<String> {
    if let Some(override_path) = cli_base_path {
        return vec![normalize_base_path(override_path)];
    }

    let Some(servers) = doc.get("servers").and_then(Value::as_array) else {
        return vec![String::new()];
    };
    if servers.is_empty() {
        return vec![String::new()];
    }

    let mut unique = BTreeSet::new();
    for server in servers {
        let Some(raw_url) = server.get("url").and_then(Value::as_str) else {
            continue;
        };
        let expanded = expand_server_variables(raw_url, server.get("variables"));
        let path_part = extract_url_path(&expanded);
        unique.insert(normalize_base_path(&path_part));
    }

    if unique.is_empty() {
        return vec![String::new()];
    }

    let mut paths: Vec<String> = unique.into_iter().collect();
    paths.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    paths
}

fn expand_server_variables(raw_url: &str, variables: Option<&Value>) -> String {
    let Some(vars_obj) = variables.and_then(Value::as_object) else {
        return raw_url.to_owned();
    };
    let mut out = String::with_capacity(raw_url.len());
    let mut rest = raw_url;
    while let Some(open_idx) = rest.find('{') {
        out.push_str(&rest[..open_idx]);
        let after_open = &rest[open_idx + 1..];
        let Some(close_idx) = after_open.find('}') else {
            out.push_str(&rest[open_idx..]);
            return out;
        };
        let var_name = &after_open[..close_idx];
        if let Some(default_val) = vars_obj
            .get(var_name)
            .and_then(|v| v.get("default"))
            .and_then(Value::as_str)
        {
            out.push_str(default_val);
        } else {
            out.push('{');
            out.push_str(var_name);
            out.push('}');
        }
        rest = &after_open[close_idx + 1..];
    }
    out.push_str(rest);
    out
}

fn extract_url_path(url: &str) -> String {
    let without_frag = url.split('#').next().unwrap_or(url);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);

    if let Some(scheme_pos) = without_query.find("://") {
        let after_scheme = &without_query[scheme_pos + 3..];
        match after_scheme.find('/') {
            Some(slash_pos) => after_scheme[slash_pos..].to_owned(),
            None => String::new(),
        }
    } else if let Some(after_schemeless) = without_query.strip_prefix("//") {
        match after_schemeless.find('/') {
            Some(slash_pos) => after_schemeless[slash_pos..].to_owned(),
            None => String::new(),
        }
    } else {
        without_query.to_owned()
    }
}

/// Normalizes a base path prefix: ensures leading `/` when non-empty and trims trailing `/`.
/// Root `"/"` or `""` normalizes to `""`.
#[must_use]
pub fn normalize_base_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return String::new();
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    };
    let stripped = with_slash.trim_end_matches('/');
    if stripped.is_empty() {
        String::new()
    } else {
        stripped.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn derives_and_sorts_server_base_paths() {
        let doc = json!({
            "servers": [
                { "url": "https://api.example.com/v1/" },
                {
                    "url": "https://{env}.example.com/{base}/v2",
                    "variables": {
                        "env": { "default": "staging" },
                        "base": { "default": "api" }
                    }
                },
                { "url": "/" }
            ]
        });

        let derived = derive_base_paths(&doc, None);
        assert_eq!(derived, vec!["/api/v2", "/v1", ""]);

        let overridden = derive_base_paths(&doc, Some("/custom/prefix/"));
        assert_eq!(overridden, vec!["/custom/prefix"]);
    }

    #[test]
    fn response_status_resolution_precedence() {
        let mut entries = BTreeMap::new();
        for key in [
            StatusKey::Exact(200),
            StatusKey::Range(2),
            StatusKey::Default,
        ] {
            entries.insert(
                key,
                ResponseSpec {
                    status: key,
                    content: Vec::new(),
                    headers: Vec::new(),
                    pointer: JsonPointer::root(),
                },
            );
        }
        let responses = Responses { entries };
        assert_eq!(
            responses.resolve(200).unwrap().status,
            StatusKey::Exact(200)
        );
        assert_eq!(responses.resolve(201).unwrap().status, StatusKey::Range(2));
        assert_eq!(responses.resolve(404).unwrap().status, StatusKey::Default);
    }
}
