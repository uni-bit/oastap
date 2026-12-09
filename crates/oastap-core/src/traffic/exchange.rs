//! Normalized HTTP request/response exchange model shared by HAR and Proxy inputs.

use bytes::Bytes;
use http::Method;

/// Origin of a captured HTTP exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ExchangeOrigin {
    Har { file: u16, entry: u32 },
    Proxy { conn: u64 },
}

impl ExchangeOrigin {
    /// Formats a human- and machine-readable source label for reports (`findings[].exchanges[].source`).
    #[must_use]
    pub fn format_source(self, files: &[String]) -> String {
        match self {
            Self::Har { file, entry } => {
                let name = files
                    .get(usize::from(file))
                    .map(String::as_str)
                    .unwrap_or("<har>");
                format!("{name}#{entry}")
            }
            Self::Proxy { conn } => format!("proxy#conn-{conn}"),
        }
    }
}

/// Reason a captured HTTP message body was truncated before completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruncateReason {
    SizeLimit,
    BudgetExhausted,
}

impl TruncateReason {
    /// Returns a stable machine-readable string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SizeLimit => "size_limit",
            Self::BudgetExhausted => "budget_exhausted",
        }
    }
}

/// Captured HTTP request or response body state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapturedBody {
    Empty,
    Complete(Bytes),
    Truncated { reason: TruncateReason, seen: u64 },
    Aborted,
}

impl CapturedBody {
    /// Returns `true` if the body was truncated or aborted before completion.
    #[must_use]
    pub const fn is_truncated_or_aborted(&self) -> bool {
        matches!(self, Self::Truncated { .. } | Self::Aborted)
    }
}

/// Non-fatal HAR entry issues recorded during parsing and surfaced as `OT-HAR-ENTRY-INCOMPLETE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarIssue {
    ZeroStatus,
    ExternalFileReference(String),
    MissingResponseText,
    InvalidBase64Body(String),
    /// `response.content` is absent although the body size is non-zero or unknown, so the
    /// body was not captured (as opposed to an empty body).
    MissingResponseContent,
    /// `response.content.encoding` is neither absent nor `base64`.
    UnsupportedContentEncoding(String),
    /// `request.method` is not a valid HTTP method token; the entry cannot be routed.
    InvalidMethod(String),
    /// `response.status` is outside `100..=599` (and not the `0` used for failed requests).
    InvalidStatus(i64),
}

/// Normalized HTTP request metadata and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRecord {
    pub method: Method,
    /// Full request URL (from HAR) or path+query (from proxy).
    pub raw_url: String,
    /// Path and optional `?query` component extracted for routing and query parsing.
    pub path_and_query: String,
    /// Headers stored with ASCII-lowercased names in capture order.
    pub headers: Vec<(String, String)>,
    pub body: CapturedBody,
}

impl RequestRecord {
    /// Returns the first header value matching `lower_name`.
    #[must_use]
    pub fn first_header(&self, lower_name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == lower_name)
            .map(|(_, v)| v.as_str())
    }

    /// Returns all header values matching `lower_name`.
    #[must_use]
    pub fn header_values(&self, lower_name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k == lower_name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// Returns `true` if this request is a CORS preflight (`OPTIONS` + `Access-Control-Request-Method`).
    #[must_use]
    pub fn is_cors_preflight(&self) -> bool {
        self.method == Method::OPTIONS
            && self.first_header("access-control-request-method").is_some()
    }
}

/// Normalized HTTP response metadata and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseRecord {
    pub status: u16,
    /// Headers stored with ASCII-lowercased names in capture order.
    pub headers: Vec<(String, String)>,
    pub body: CapturedBody,
    /// `true` when `body` already has its `Content-Encoding` removed, as HAR 1.2 specifies for
    /// `content.text` without `encoding`. The engine then validates it without decoding again.
    /// Wire captures (proxy, base64 HAR bodies) set `false`.
    pub content_decoded: bool,
}

impl ResponseRecord {
    /// Returns the first header value matching `lower_name`.
    #[must_use]
    pub fn first_header(&self, lower_name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == lower_name)
            .map(|(_, v)| v.as_str())
    }

    /// Returns all header values matching `lower_name`.
    #[must_use]
    pub fn header_values(&self, lower_name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k == lower_name)
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

/// Single captured HTTP request/response exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    /// Zero-origin deterministic sequence number.
    pub seq: u64,
    pub origin: ExchangeOrigin,
    pub request: RequestRecord,
    pub response: Option<ResponseRecord>,
    /// HAR-specific incomplete entry diagnostics (empty for proxy exchanges).
    pub har_issues: Vec<HarIssue>,
}
