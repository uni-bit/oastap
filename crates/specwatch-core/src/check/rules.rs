//! Complete 24-rule catalog (`RuleId::ALL`) matching `docs/rules.md` 1-to-1.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Severity level for a runtime [`super::Finding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    /// Returns the lowercase string name (`"error"`, `"warning"`, `"info"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }

    /// Maps severity to SARIF 2.1.0 `level` (`"error"`, `"warning"`, `"note"`).
    #[must_use]
    pub const fn as_sarif_level(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "note",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Static metadata for a single [`RuleId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleMeta {
    pub code: &'static str,
    pub default_severity: Severity,
    pub short_description: &'static str,
    pub full_description: &'static str,
}

/// Exhaustive catalog of all 24 runtime verification rules (`docs/rules.md` §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuleId {
    RouteUndocumentedPath,
    RouteUndocumentedMethod,
    RouteHeadFallback,
    ReqParamMissing,
    ReqParamInvalid,
    ReqContentType,
    ReqBodyMissing,
    ReqBodyUnparseable,
    ReqBodySchema,
    ReqReadonlySent,
    ResStatusUndocumented,
    ResContentType,
    ResBodyUnparseable,
    ResBodySchema,
    ResWriteonlyReturned,
    ResHeaderMissing,
    BodyTruncated,
    BodyUndecodable,
    HarEntryIncomplete,
    SpecUnsupported,
    ProxyUpstreamError,
    ProxyDropped,
    CovBelowThreshold,
    Internal,
}

impl RuleId {
    /// Complete ordered list of all 24 rules (used for SARIF `driver.rules` and `specwatch explain`).
    pub const ALL: &'static [Self] = &[
        Self::RouteUndocumentedPath,
        Self::RouteUndocumentedMethod,
        Self::RouteHeadFallback,
        Self::ReqParamMissing,
        Self::ReqParamInvalid,
        Self::ReqContentType,
        Self::ReqBodyMissing,
        Self::ReqBodyUnparseable,
        Self::ReqBodySchema,
        Self::ReqReadonlySent,
        Self::ResStatusUndocumented,
        Self::ResContentType,
        Self::ResBodyUnparseable,
        Self::ResBodySchema,
        Self::ResWriteonlyReturned,
        Self::ResHeaderMissing,
        Self::BodyTruncated,
        Self::BodyUndecodable,
        Self::HarEntryIncomplete,
        Self::SpecUnsupported,
        Self::ProxyUpstreamError,
        Self::ProxyDropped,
        Self::CovBelowThreshold,
        Self::Internal,
    ];

    /// Looks up a [`RuleId`] by its code string (case-insensitive, e.g. `"SW-RES-BODY-SCHEMA"`).
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|rule| rule.meta().code.eq_ignore_ascii_case(code))
    }

    /// Returns `true` if this rule belongs to the `SW-REQ-*` family subject to negative-test
    /// downgrade on `4xx` responses (`docs/rules.md` §2).
    #[must_use]
    pub const fn is_request_rule(self) -> bool {
        matches!(
            self,
            Self::ReqParamMissing
                | Self::ReqParamInvalid
                | Self::ReqContentType
                | Self::ReqBodyMissing
                | Self::ReqBodyUnparseable
                | Self::ReqBodySchema
                | Self::ReqReadonlySent
        )
    }

    /// Returns static metadata for this rule.
    #[must_use]
    pub const fn meta(self) -> RuleMeta {
        match self {
            Self::RouteUndocumentedPath => RuleMeta {
                code: "SW-ROUTE-UNDOCUMENTED-PATH",
                default_severity: Severity::Error,
                short_description: "Request path is not documented in the OpenAPI specification",
                full_description: "The observed HTTP request path did not match any path template defined under `paths` after stripping configured base paths.",
            },
            Self::RouteUndocumentedMethod => RuleMeta {
                code: "SW-ROUTE-UNDOCUMENTED-METHOD",
                default_severity: Severity::Error,
                short_description: "HTTP method is not documented for the matched path",
                full_description: "The request path matched a documented path template, but the HTTP method is not defined on that path item.",
            },
            Self::RouteHeadFallback => RuleMeta {
                code: "SW-ROUTE-HEAD-FALLBACK",
                default_severity: Severity::Info,
                short_description: "HEAD request matched against documented GET operation",
                full_description: "No explicit HEAD operation was defined; the request was matched against GET and response body validation was skipped.",
            },
            Self::ReqParamMissing => RuleMeta {
                code: "SW-REQ-PARAM-MISSING",
                default_severity: Severity::Error,
                short_description: "Required request parameter is missing",
                full_description: "A path, query, or header parameter marked `required: true` was absent from the HTTP request.",
            },
            Self::ReqParamInvalid => RuleMeta {
                code: "SW-REQ-PARAM-INVALID",
                default_severity: Severity::Error,
                short_description: "Request parameter failed type coercion or schema validation",
                full_description: "A path, query, or header parameter value could not be parsed as its declared type or violated its JSON Schema.",
            },
            Self::ReqContentType => RuleMeta {
                code: "SW-REQ-CONTENT-TYPE",
                default_severity: Severity::Error,
                short_description: "Request Content-Type is missing or undocumented",
                full_description: "The operation defines `requestBody.content`, but the request Content-Type header was missing or matched no documented media range.",
            },
            Self::ReqBodyMissing => RuleMeta {
                code: "SW-REQ-BODY-MISSING",
                default_severity: Severity::Error,
                short_description: "Required request body is empty",
                full_description: "The operation declares `requestBody.required: true`, but the captured request body was empty.",
            },
            Self::ReqBodyUnparseable => RuleMeta {
                code: "SW-REQ-BODY-UNPARSEABLE",
                default_severity: Severity::Error,
                short_description: "JSON request body could not be parsed",
                full_description: "The request used a JSON media type, but the body bytes were not valid JSON.",
            },
            Self::ReqBodySchema => RuleMeta {
                code: "SW-REQ-BODY-SCHEMA",
                default_severity: Severity::Error,
                short_description: "Request JSON body violated OpenAPI schema",
                full_description: "The parsed request JSON body failed validation against the operation's Draft 2020-12 request schema view.",
            },
            Self::ReqReadonlySent => RuleMeta {
                code: "SW-REQ-READONLY-SENT",
                default_severity: Severity::Warning,
                short_description: "Request body included a readOnly property",
                full_description: "A property annotated with `readOnly: true` was sent by the client in the request payload.",
            },
            Self::ResStatusUndocumented => RuleMeta {
                code: "SW-RES-STATUS-UNDOCUMENTED",
                default_severity: Severity::Error,
                short_description: "Response HTTP status code is undocumented",
                full_description: "The observed HTTP status code matched neither an exact status entry, a range entry (e.g. `2XX`), nor `default`.",
            },
            Self::ResContentType => RuleMeta {
                code: "SW-RES-CONTENT-TYPE",
                default_severity: Severity::Error,
                short_description: "Response Content-Type is missing or undocumented",
                full_description: "The documented response defines `content`, but the response Content-Type header was missing or matched no documented media range.",
            },
            Self::ResBodyUnparseable => RuleMeta {
                code: "SW-RES-BODY-UNPARSEABLE",
                default_severity: Severity::Error,
                short_description: "JSON response body could not be parsed",
                full_description: "The response used a JSON media type, but the body bytes were not valid JSON.",
            },
            Self::ResBodySchema => RuleMeta {
                code: "SW-RES-BODY-SCHEMA",
                default_severity: Severity::Error,
                short_description: "Response JSON body violated OpenAPI schema",
                full_description: "The parsed response JSON body failed validation against the operation's Draft 2020-12 response schema view.",
            },
            Self::ResWriteonlyReturned => RuleMeta {
                code: "SW-RES-WRITEONLY-RETURNED",
                default_severity: Severity::Warning,
                short_description: "Response body returned a writeOnly property",
                full_description: "A property annotated with `writeOnly: true` (such as a secret or password) was returned in the response payload.",
            },
            Self::ResHeaderMissing => RuleMeta {
                code: "SW-RES-HEADER-MISSING",
                default_severity: Severity::Warning,
                short_description: "Required response header is missing",
                full_description: "A response header marked `required: true` under `responses[status].headers` was absent from the HTTP response.",
            },
            Self::BodyTruncated => RuleMeta {
                code: "SW-BODY-TRUNCATED",
                default_severity: Severity::Info,
                short_description: "HTTP body validation skipped due to truncation or abort",
                full_description: "The captured request or response body exceeded `--max-body-size` or `--capture-budget`, or the connection aborted mid-stream.",
            },
            Self::BodyUndecodable => RuleMeta {
                code: "SW-BODY-UNDECODABLE",
                default_severity: Severity::Info,
                short_description: "HTTP body Content-Encoding could not be decoded",
                full_description: "The body used an unsupported Content-Encoding (e.g. `br`, `zstd`) or decompression failed / exceeded the size limit.",
            },
            Self::HarEntryIncomplete => RuleMeta {
                code: "SW-HAR-ENTRY-INCOMPLETE",
                default_severity: Severity::Info,
                short_description: "HAR entry has incomplete response data",
                full_description: "The HAR entry had `status: 0`, missing response body text, or an external `_file` reference (use Playwright `recordHar: { content: 'embed' }`).",
            },
            Self::SpecUnsupported => RuleMeta {
                code: "SW-SPEC-UNSUPPORTED",
                default_severity: Severity::Info,
                short_description: "OpenAPI feature or payload format is unsupported in MVP",
                full_description: "Encountered an unsupported OpenAPI construct (such as non-JSON body, unsupported parameter style, external `$ref` with `--external-refs skip`, or Upgrade).",
            },
            Self::ProxyUpstreamError => RuleMeta {
                code: "SW-PROXY-UPSTREAM-ERROR",
                default_severity: Severity::Warning,
                short_description: "Reverse proxy failed to receive an upstream response",
                full_description: "Connecting to the upstream server failed (502 Bad Gateway) or timed out (504 Gateway Timeout).",
            },
            Self::ProxyDropped => RuleMeta {
                code: "SW-PROXY-DROPPED",
                default_severity: Severity::Warning,
                short_description: "Proxy dropped exchanges under backpressure",
                full_description: "One or more exchanges were dropped from asynchronous verification because `--max-pending` was exceeded.",
            },
            Self::CovBelowThreshold => RuleMeta {
                code: "SW-COV-BELOW-THRESHOLD",
                default_severity: Severity::Error,
                short_description: "Specification coverage fell below configured threshold",
                full_description: "Observed operation or response status coverage did not meet `--min-coverage` or `--min-response-coverage`.",
            },
            Self::Internal => RuleMeta {
                code: "SW-INTERNAL",
                default_severity: Severity::Error,
                short_description: "Unexpected internal error caught during verification",
                full_description: "A panic was caught inside a verification worker via `catch_unwind`.",
            },
        }
    }
}

impl fmt::Display for RuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.meta().code)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::RuleId;

    #[test]
    fn catalog_has_24_unique_rules() {
        assert_eq!(RuleId::ALL.len(), 24);
        let codes: BTreeSet<&str> = RuleId::ALL.iter().map(|r| r.meta().code).collect();
        assert_eq!(codes.len(), 24);
        for &rule in RuleId::ALL {
            assert_eq!(RuleId::from_code(rule.meta().code), Some(rule));
        }
    }
}
