//! HAR 1.2 reader converting HTTP Archive files into deterministic [`Exchange`] streams.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use base64::Engine as _;
use bytes::Bytes;
use http::Method;
use serde::Deserialize;
use thiserror::Error;

use super::exchange::{
    CapturedBody, Exchange, ExchangeOrigin, HarIssue, RequestRecord, ResponseRecord, TruncateReason,
};

/// Default `--max-har-size` limit (512 MiB).
pub const DEFAULT_MAX_HAR_SIZE: u64 = 512 * 1024 * 1024;
/// Default `--max-body-size` limit (1 MiB).
pub const DEFAULT_MAX_BODY_SIZE: u64 = 1024 * 1024;

/// Options controlling HAR 1.2 ingestion and filtering.
#[derive(Debug, Clone)]
pub struct HarReadOptions {
    /// Optional URL prefix filters (OR match); non-matching entries are skipped.
    pub base_urls: Vec<String>,
    /// When `false` (default), CORS preflight requests are skipped.
    pub include_preflight: bool,
    /// Maximum HAR file size in bytes (default: 512 MiB).
    pub max_har_size: u64,
    /// Maximum captured message body size in bytes (default: 1 MiB).
    pub max_body_size: u64,
}

impl Default for HarReadOptions {
    fn default() -> Self {
        Self {
            base_urls: Vec::new(),
            include_preflight: false,
            max_har_size: DEFAULT_MAX_HAR_SIZE,
            max_body_size: DEFAULT_MAX_BODY_SIZE,
        }
    }
}

/// Errors produced when reading or parsing a HAR 1.2 input (`exit 4`).
#[derive(Debug, Error)]
pub enum HarError {
    #[error("failed to read HAR input `{source_name}`: {message}")]
    Io {
        source_name: String,
        message: String,
    },
    #[error("HAR input `{source_name}` exceeds `--max-har-size` limit of {limit} bytes")]
    SizeLimitExceeded { source_name: String, limit: u64 },
    #[error("failed to parse HAR 1.2 JSON `{source_name}`: {message}")]
    InvalidJson {
        source_name: String,
        message: String,
    },
}

/// Result of reading a single HAR file or stdin stream.
#[derive(Debug, Clone, Default)]
pub struct HarReadResult {
    pub exchanges: Vec<Exchange>,
    pub total_entries: u64,
    pub skipped_entries: u64,
}

#[derive(Debug, Deserialize)]
struct HarDocument {
    log: HarLog,
}

#[derive(Debug, Deserialize)]
struct HarLog {
    /// Required by HAR 1.2; a missing `entries` array is a malformed HAR, not an empty one.
    entries: Vec<HarEntry>,
}

#[derive(Debug, Deserialize)]
struct HarEntry {
    request: HarRequest,
    response: Option<HarResponse>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarRequest {
    method: String,
    url: String,
    #[serde(default)]
    headers: Vec<HarHeader>,
    post_data: Option<HarPostData>,
}

#[derive(Debug, Deserialize)]
struct HarHeader {
    name: String,
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarPostData {
    mime_type: Option<String>,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarResponse {
    #[serde(default)]
    status: i64,
    #[serde(default)]
    headers: Vec<HarHeader>,
    content: Option<HarContent>,
    body_size: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarContent {
    #[serde(default)]
    size: i64,
    mime_type: Option<String>,
    text: Option<String>,
    encoding: Option<String>,
    /// Playwright `recordHar` external body file reference when `content: 'attach'`.
    #[serde(rename = "_file")]
    external_file: Option<String>,
    /// Set by `specwatch proxy --har-out` when `text` contains raw wire bytes that still need
    /// `Content-Encoding` decompression.
    #[serde(rename = "_specwatchWireBody")]
    wire_body: Option<bool>,
}

/// Reads and parses a HAR 1.2 file from disk.
///
/// # Errors
///
/// Returns [`HarError`] if reading, size-limit validation, or JSON deserialization fails.
pub fn read_har_file(
    path: impl AsRef<Path>,
    file_index: u16,
    next_seq: &mut u64,
    opts: &HarReadOptions,
) -> Result<HarReadResult, HarError> {
    let path_ref = path.as_ref();
    let source_name = path_ref.display().to_string();
    let file = File::open(path_ref).map_err(|err| HarError::Io {
        source_name: source_name.clone(),
        message: err.to_string(),
    })?;
    if let Ok(meta) = file.metadata()
        && meta.len() > opts.max_har_size
    {
        return Err(HarError::SizeLimitExceeded {
            source_name,
            limit: opts.max_har_size,
        });
    }
    read_har_reader(
        BufReader::new(file),
        &source_name,
        file_index,
        next_seq,
        opts,
    )
}

/// Reads and parses a HAR 1.2 JSON stream from any [`Read`] (file or stdin).
///
/// # Errors
///
/// Returns [`HarError`] if reading, size-limit validation, or JSON deserialization fails.
pub fn read_har_reader<R: Read>(
    reader: R,
    source_name: &str,
    file_index: u16,
    next_seq: &mut u64,
    opts: &HarReadOptions,
) -> Result<HarReadResult, HarError> {
    let mut buf = Vec::new();
    let limit_plus_one = opts.max_har_size.saturating_add(1);
    reader
        .take(limit_plus_one)
        .read_to_end(&mut buf)
        .map_err(|err| HarError::Io {
            source_name: source_name.to_owned(),
            message: err.to_string(),
        })?;

    if buf.len() as u64 > opts.max_har_size {
        return Err(HarError::SizeLimitExceeded {
            source_name: source_name.to_owned(),
            limit: opts.max_har_size,
        });
    }

    // A UTF-8 byte order mark is not JSON whitespace; tolerate it like other HAR consumers do.
    let json = buf.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&buf);
    let doc: HarDocument = serde_json::from_slice(json).map_err(|err| HarError::InvalidJson {
        source_name: source_name.to_owned(),
        message: err.to_string(),
    })?;

    let mut result = HarReadResult {
        exchanges: Vec::with_capacity(doc.log.entries.len()),
        total_entries: doc.log.entries.len() as u64,
        skipped_entries: 0,
    };

    for (entry_idx, entry) in doc.log.entries.into_iter().enumerate() {
        if !opts.base_urls.is_empty()
            && !opts
                .base_urls
                .iter()
                .any(|prefix| entry.request.url.starts_with(prefix))
        {
            result.skipped_entries += 1;
            continue;
        }

        let mut har_issues = Vec::new();
        let request = build_request_record(entry.request, opts.max_body_size, &mut har_issues);
        if !opts.include_preflight && request.is_cors_preflight() {
            result.skipped_entries += 1;
            continue;
        }

        let response = match entry.response {
            None => {
                har_issues.push(HarIssue::ZeroStatus);
                None
            }
            Some(har_res) => build_response_record(har_res, opts.max_body_size, &mut har_issues),
        };

        let seq = *next_seq;
        *next_seq += 1;

        result.exchanges.push(Exchange {
            seq,
            origin: ExchangeOrigin::Har {
                file: file_index,
                entry: u32::try_from(entry_idx).unwrap_or(u32::MAX),
            },
            request,
            response,
            har_issues,
        });
    }

    Ok(result)
}

/// Placeholder for an entry whose `request.method` is not a valid token. It is never routed:
/// the engine reports [`HarIssue::InvalidMethod`] with the original text instead.
const INVALID_METHOD_PLACEHOLDER: &[u8] = b"INVALID-HAR-METHOD";

fn build_request_record(
    req: HarRequest,
    max_body_size: u64,
    issues: &mut Vec<HarIssue>,
) -> RequestRecord {
    let method = match Method::from_bytes(req.method.to_ascii_uppercase().as_bytes()) {
        Ok(method) => method,
        Err(_) => {
            issues.push(HarIssue::InvalidMethod(req.method.clone()));
            Method::from_bytes(INVALID_METHOD_PLACEHOLDER).unwrap_or(Method::OPTIONS)
        }
    };
    let path_and_query = extract_path_and_query(&req.url);

    let mut headers: Vec<(String, String)> = req
        .headers
        .into_iter()
        .map(|h| (h.name.to_ascii_lowercase(), h.value))
        .collect();

    let body = match req.post_data {
        Some(pd) => {
            if let Some(mime) = pd.mime_type
                && !headers.iter().any(|(k, _)| k == "content-type")
                && !mime.trim().is_empty()
            {
                headers.push(("content-type".to_owned(), mime));
            }
            match pd.text {
                Some(text) if !text.is_empty() => capture_bytes(text.into_bytes(), max_body_size),
                _ => CapturedBody::Empty,
            }
        }
        None => CapturedBody::Empty,
    };

    RequestRecord {
        method,
        raw_url: req.url,
        path_and_query,
        headers,
        body,
    }
}

fn build_response_record(
    res: HarResponse,
    max_body_size: u64,
    issues: &mut Vec<HarIssue>,
) -> Option<ResponseRecord> {
    // `0` is what browsers record for blocked or failed requests; any other value outside the
    // HTTP status range is malformed and must not be counted as a real (undocumented) status.
    if res.status == 0 {
        issues.push(HarIssue::ZeroStatus);
        return None;
    }
    let Some(status) = u16::try_from(res.status)
        .ok()
        .filter(|status| (100..=599).contains(status))
    else {
        issues.push(HarIssue::InvalidStatus(res.status));
        return None;
    };

    let mut headers: Vec<(String, String)> = res
        .headers
        .into_iter()
        .map(|h| (h.name.to_ascii_lowercase(), h.value))
        .collect();

    // Per HAR 1.2, `content.text` (even when base64-encoded for JSON transport) is already
    // HTTP-decoded unless marked as raw wire bytes (`_specwatchWireBody`) or visibly carrying
    // compressed wire bytes matching the `Content-Encoding` header.
    let mut content_decoded = true;
    let body = match res.content {
        None if res.body_size == Some(0) => CapturedBody::Empty,
        None => {
            issues.push(HarIssue::MissingResponseContent);
            CapturedBody::Empty
        }
        Some(content) => {
            if let Some(mime) = content.mime_type
                && !headers.iter().any(|(k, _)| k == "content-type")
                && !mime.trim().is_empty()
            {
                headers.push(("content-type".to_owned(), mime));
            }

            if let Some(ext_file) = content.external_file {
                issues.push(HarIssue::ExternalFileReference(ext_file));
                CapturedBody::Empty
            } else if let Some(text) = content.text {
                match content.encoding.as_deref() {
                    None => {}
                    Some(enc) if enc.eq_ignore_ascii_case("base64") => {}
                    Some(other) => {
                        issues.push(HarIssue::UnsupportedContentEncoding(other.to_owned()));
                        return Some(ResponseRecord {
                            status,
                            headers,
                            body: CapturedBody::Empty,
                            content_decoded,
                        });
                    }
                }
                if content
                    .encoding
                    .as_deref()
                    .is_some_and(|enc| enc.eq_ignore_ascii_case("base64"))
                {
                    match base64::engine::general_purpose::STANDARD.decode(text.trim()) {
                        Ok(decoded) => {
                            if content.wire_body == Some(true)
                                || (has_gzip_encoding(&headers)
                                    && decoded.starts_with(&[0x1f, 0x8b]))
                            {
                                content_decoded = false;
                            }
                            capture_bytes(decoded, max_body_size)
                        }
                        Err(err) => {
                            issues.push(HarIssue::InvalidBase64Body(err.to_string()));
                            CapturedBody::Empty
                        }
                    }
                } else if text.is_empty() {
                    CapturedBody::Empty
                } else {
                    capture_bytes(text.into_bytes(), max_body_size)
                }
            } else if content.size > 0 {
                issues.push(HarIssue::MissingResponseText);
                CapturedBody::Empty
            } else {
                CapturedBody::Empty
            }
        }
    };

    Some(ResponseRecord {
        status,
        headers,
        body,
        content_decoded,
    })
}

fn has_gzip_encoding(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .filter(|(k, _)| k == "content-encoding")
        .flat_map(|(_, v)| v.split(','))
        .any(|c| {
            let trimmed = c.trim();
            trimmed.eq_ignore_ascii_case("gzip") || trimmed.eq_ignore_ascii_case("x-gzip")
        })
}

fn capture_bytes(bytes: Vec<u8>, max_body_size: u64) -> CapturedBody {
    if bytes.is_empty() {
        return CapturedBody::Empty;
    }
    let seen = bytes.len() as u64;
    if seen > max_body_size {
        CapturedBody::Truncated {
            reason: TruncateReason::SizeLimit,
            seen,
        }
    } else {
        CapturedBody::Complete(Bytes::from(bytes))
    }
}

fn extract_path_and_query(raw_url: &str) -> String {
    let without_frag = raw_url.split('#').next().unwrap_or(raw_url);
    if let Some(scheme_pos) = without_frag.find("://") {
        let after_scheme = &without_frag[scheme_pos + 3..];
        match after_scheme.find('/') {
            Some(slash) => after_scheme[slash..].to_owned(),
            None => match after_scheme.find('?') {
                Some(q) => format!("/{}", &after_scheme[q..]),
                None => "/".to_owned(),
            },
        }
    } else if without_frag.starts_with('/') {
        without_frag.to_owned()
    } else {
        format!("/{without_frag}")
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    #[test]
    fn handles_playwright_external_file_zero_status_and_preflight() {
        let har = r#"{
            "log": {
                "version": "1.2",
                "entries": [
                    {
                        "request": {
                            "method": "OPTIONS",
                            "url": "http://localhost:3000/v1/pets",
                            "headers": [{"name": "Access-Control-Request-Method", "value": "POST"}]
                        },
                        "response": { "status": 204, "headers": [], "content": { "size": 0 } }
                    },
                    {
                        "request": { "method": "GET", "url": "http://localhost:3000/v1/pets", "headers": [] },
                        "response": { "status": 0, "headers": [], "content": { "size": 0 } }
                    },
                    {
                        "request": { "method": "GET", "url": "http://localhost:3000/v1/pets/1", "headers": [] },
                        "response": {
                            "status": 200,
                            "headers": [{"name": "Content-Type", "value": "application/json"}],
                            "content": { "size": 42, "mimeType": "application/json", "_file": "abc.json" }
                        }
                    }
                ]
            }
        }"#;

        let mut seq = 0;
        let res = read_har_reader(
            har.as_bytes(),
            "test.har",
            0,
            &mut seq,
            &HarReadOptions::default(),
        )
        .unwrap();

        assert_eq!(res.total_entries, 3);
        assert_eq!(res.skipped_entries, 1);
        assert_eq!(res.exchanges.len(), 2);
        assert_eq!(res.exchanges[0].har_issues, vec![HarIssue::ZeroStatus]);
        assert_eq!(
            res.exchanges[1].har_issues,
            vec![HarIssue::ExternalFileReference("abc.json".to_owned())]
        );
    }

    #[test]
    fn base64_decoded_text_is_not_re_decompressed_while_gzip_wire_bytes_are() {
        let plain_b64 = base64::engine::general_purpose::STANDARD.encode(br#"{"id":1}"#);
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(br#"{"id":2}"#).unwrap();
        let gz_bytes = gz.finish().unwrap();
        let gz_b64 = base64::engine::general_purpose::STANDARD.encode(&gz_bytes);

        let har = format!(
            r#"{{
                "log": {{
                    "version": "1.2",
                    "entries": [
                        {{
                            "request": {{ "method": "GET", "url": "http://localhost/plain", "headers": [] }},
                            "response": {{
                                "status": 200,
                                "headers": [
                                    {{ "name": "Content-Type", "value": "application/json" }},
                                    {{ "name": "Content-Encoding", "value": "gzip" }}
                                ],
                                "content": {{
                                    "size": 8,
                                    "mimeType": "application/json",
                                    "text": "{plain_b64}",
                                    "encoding": "base64"
                                }}
                            }}
                        }},
                        {{
                            "request": {{ "method": "GET", "url": "http://localhost/wire", "headers": [] }},
                            "response": {{
                                "status": 200,
                                "headers": [
                                    {{ "name": "Content-Type", "value": "application/json" }},
                                    {{ "name": "Content-Encoding", "value": "gzip" }}
                                ],
                                "content": {{
                                    "size": {gz_len},
                                    "mimeType": "application/json",
                                    "text": "{gz_b64}",
                                    "encoding": "base64"
                                }}
                            }}
                        }}
                    ]
                }}
            }}"#,
            gz_len = gz_bytes.len()
        );

        let mut seq = 0;
        let parsed = read_har_reader(
            har.as_bytes(),
            "b64.har",
            0,
            &mut seq,
            &HarReadOptions::default(),
        )
        .unwrap();
        assert_eq!(parsed.exchanges.len(), 2);
        let plain_res = parsed.exchanges[0].response.as_ref().unwrap();
        assert!(plain_res.content_decoded);
        assert_eq!(
            plain_res.body,
            CapturedBody::Complete(Bytes::from_static(br#"{"id":1}"#))
        );
        let wire_res = parsed.exchanges[1].response.as_ref().unwrap();
        assert!(!wire_res.content_decoded);
        assert_eq!(wire_res.body, CapturedBody::Complete(Bytes::from(gz_bytes)));
    }
}
