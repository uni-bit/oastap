//! Streaming HAR 1.2 writer with header redaction (`proxy --har-out`).
//!
//! The writer is synchronous and I/O-agnostic (`W: Write`) so the proxy can drive it from a
//! dedicated thread outside the response path. Entries are emitted one at a time; the closing
//! `]}}` is written by [`HarWriter::finish`].

use std::io::{self, Write};

use base64::Engine as _;
use serde_json::{Map, Value, json};

use super::exchange::{CapturedBody, Exchange, ResponseRecord};

/// Replacement value written for redacted header values.
pub const REDACTED: &str = "[REDACTED]";

/// Header names redacted by default (`--redact-header` defaults, `docs/cli-spec.md` §4.2).
pub const DEFAULT_REDACTED_HEADERS: [&str; 4] = [
    "authorization",
    "cookie",
    "set-cookie",
    "proxy-authorization",
];

/// Timing metadata recorded alongside an [`Exchange`] for a HAR entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HarEntryTiming {
    /// Request start time as milliseconds since the Unix epoch (UTC).
    pub started_unix_ms: u64,
    /// Total elapsed time in milliseconds.
    pub time_ms: f64,
}

/// Streaming HAR 1.2 document writer.
#[derive(Debug)]
pub struct HarWriter<W: Write> {
    out: W,
    base_url: String,
    redact: Vec<String>,
    entries: u64,
}

impl<W: Write> HarWriter<W> {
    /// Starts a new HAR document, writing the `log` preamble.
    ///
    /// `base_url` (e.g. `http://localhost:3000`) is prepended to each exchange's
    /// `path_and_query` to form the absolute `request.url`. `redact_headers` are matched
    /// case-insensitively.
    ///
    /// # Errors
    ///
    /// Returns any I/O error raised while writing the preamble.
    pub fn new(mut out: W, base_url: &str, redact_headers: &[String]) -> io::Result<Self> {
        let creator = json!({ "name": "specwatch", "version": crate::VERSION });
        write!(
            out,
            "{{\"log\":{{\"version\":\"1.2\",\"creator\":{creator},\"entries\":["
        )?;
        out.flush()?;
        Ok(Self {
            out,
            base_url: base_url.trim_end_matches('/').to_owned(),
            redact: redact_headers
                .iter()
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect(),
            entries: 0,
        })
    }

    /// Number of entries written so far.
    #[must_use]
    pub const fn entries(&self) -> u64 {
        self.entries
    }

    /// Appends one exchange as a HAR entry.
    ///
    /// # Errors
    ///
    /// Returns any I/O or serialization error.
    pub fn write_entry(&mut self, ex: &Exchange, timing: HarEntryTiming) -> io::Result<()> {
        let entry = self.entry_value(ex, timing);
        if self.entries > 0 {
            self.out.write_all(b",")?;
        }
        self.out.write_all(b"\n")?;
        serde_json::to_writer(&mut self.out, &entry).map_err(io::Error::other)?;
        self.entries += 1;
        Ok(())
    }

    /// Flushes the underlying writer so committed entries survive abnormal process termination.
    ///
    /// # Errors
    ///
    /// Returns any I/O error raised while flushing.
    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    /// Closes the `entries` array and the document, flushes, and returns the inner writer.
    ///
    /// # Errors
    ///
    /// Returns any I/O error raised while writing or flushing.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.write_all(b"\n]}}\n")?;
        self.out.flush()?;
        Ok(self.out)
    }

    fn is_redacted(&self, name: &str) -> bool {
        self.redact.iter().any(|r| r.eq_ignore_ascii_case(name))
    }

    fn derived_header<'a>(&self, name: &str, value: Option<&'a str>) -> &'a str {
        match value {
            Some(v) if !v.is_empty() && self.is_redacted(name) => REDACTED,
            Some(v) => v,
            None => "",
        }
    }

    fn entry_value(&self, ex: &Exchange, timing: HarEntryTiming) -> Value {
        let req = &ex.request;
        let url = if req.raw_url.starts_with("http://") || req.raw_url.starts_with("https://") {
            req.raw_url.clone()
        } else {
            format!("{}{}", self.base_url, req.path_and_query)
        };

        let query: Vec<Value> = req
            .path_and_query
            .split_once('?')
            .map(|(_, q)| {
                form_urlencoded::parse(q.as_bytes())
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect()
            })
            .unwrap_or_default();

        let mut request = Map::new();
        request.insert("method".to_owned(), json!(req.method.as_str()));
        request.insert("url".to_owned(), json!(url));
        request.insert("httpVersion".to_owned(), json!("HTTP/1.1"));
        request.insert("cookies".to_owned(), json!([]));
        request.insert("headers".to_owned(), self.headers_value(&req.headers));
        request.insert("queryString".to_owned(), Value::Array(query));
        if !matches!(req.body, CapturedBody::Empty) {
            let mime = self.derived_header("content-type", req.first_header("content-type"));
            let mut post = Map::new();
            post.insert("mimeType".to_owned(), json!(mime));
            match &req.body {
                CapturedBody::Complete(bytes) => {
                    // HAR 1.2 `postData` has no `encoding` field: only UTF-8 bodies are embedded.
                    if let Ok(text) = std::str::from_utf8(bytes) {
                        post.insert("text".to_owned(), json!(text));
                    } else {
                        post.insert("text".to_owned(), json!(""));
                        post.insert(
                            "comment".to_owned(),
                            json!("non-UTF-8 request body omitted"),
                        );
                    }
                }
                other => {
                    post.insert("text".to_owned(), json!(""));
                    post.insert("comment".to_owned(), json!(body_comment(other)));
                }
            }
            request.insert("postData".to_owned(), Value::Object(post));
        }
        request.insert("headersSize".to_owned(), json!(-1));
        request.insert("bodySize".to_owned(), json!(body_size(&req.body)));

        let response = match &ex.response {
            Some(res) => {
                let mime = self.derived_header("content-type", res.first_header("content-type"));
                let redirect_url = self.derived_header("location", res.first_header("location"));
                let mut content = Map::new();
                content.insert("size".to_owned(), json!(body_size(&res.body).max(0)));
                content.insert("mimeType".to_owned(), json!(mime));
                match &res.body {
                    CapturedBody::Empty => {}
                    CapturedBody::Complete(bytes) => {
                        // HAR readers treat plain `text` as already HTTP-decoded, so bytes that
                        // still carry a `Content-Encoding` are always written as base64 (the
                        // bytes on the wire) to keep the round trip lossless.
                        let wire_encoded = !res.content_decoded && has_content_coding(res);
                        let plain_text = if !wire_encoded {
                            std::str::from_utf8(bytes).ok()
                        } else {
                            None
                        };
                        if let Some(text) = plain_text {
                            content.insert("text".to_owned(), json!(text));
                        } else {
                            content.insert(
                                "text".to_owned(),
                                json!(base64::engine::general_purpose::STANDARD.encode(bytes)),
                            );
                            content.insert("encoding".to_owned(), json!("base64"));
                            if wire_encoded {
                                content.insert("_specwatchWireBody".to_owned(), json!(true));
                            }
                        }
                    }
                    other => {
                        content.insert("comment".to_owned(), json!(body_comment(other)));
                    }
                }
                json!({
                    "status": res.status,
                    "statusText": "",
                    "httpVersion": "HTTP/1.1",
                    "cookies": [],
                    "headers": self.headers_value(&res.headers),
                    "content": Value::Object(content),
                    "redirectURL": redirect_url,
                    "headersSize": -1,
                    "bodySize": body_size(&res.body),
                })
            }
            // Upstream failure (502/504 synthesized by the proxy): HAR `status: 0`.
            None => json!({
                "status": 0,
                "statusText": "",
                "httpVersion": "HTTP/1.1",
                "cookies": [],
                "headers": [],
                "content": { "size": 0, "mimeType": "" },
                "redirectURL": "",
                "headersSize": -1,
                "bodySize": -1,
                "_error": "upstream error",
            }),
        };

        json!({
            "startedDateTime": format_rfc3339_millis(timing.started_unix_ms),
            "time": timing.time_ms,
            "request": Value::Object(request),
            "response": response,
            "cache": {},
            "timings": { "send": 0, "wait": timing.time_ms, "receive": 0 },
        })
    }

    fn headers_value(&self, headers: &[(String, String)]) -> Value {
        Value::Array(
            headers
                .iter()
                .map(|(name, value)| {
                    let value = if self.is_redacted(name) {
                        REDACTED
                    } else {
                        value.as_str()
                    };
                    json!({ "name": name, "value": value })
                })
                .collect(),
        )
    }
}

/// `true` when the response declares a `Content-Encoding` other than `identity`.
fn has_content_coding(res: &ResponseRecord) -> bool {
    res.headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .flat_map(|(_, value)| value.split(','))
        .any(|coding| {
            let coding = coding.trim();
            !coding.is_empty() && !coding.eq_ignore_ascii_case("identity")
        })
}

fn body_size(body: &CapturedBody) -> i64 {
    match body {
        CapturedBody::Empty => 0,
        CapturedBody::Complete(bytes) => i64::try_from(bytes.len()).unwrap_or(i64::MAX),
        CapturedBody::Truncated { seen, .. } => i64::try_from(*seen).unwrap_or(i64::MAX),
        CapturedBody::Aborted => -1,
    }
}

fn body_comment(body: &CapturedBody) -> String {
    match body {
        CapturedBody::Truncated { reason, seen } => {
            format!(
                "body not recorded: truncated ({}, {seen} bytes seen)",
                reason.as_str()
            )
        }
        CapturedBody::Aborted => "body not recorded: stream aborted".to_owned(),
        CapturedBody::Empty | CapturedBody::Complete(_) => String::new(),
    }
}

/// Formats Unix epoch milliseconds as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
#[must_use]
pub fn format_rfc3339_millis(unix_ms: u64) -> String {
    let secs = unix_ms / 1000;
    let millis = unix_ms % 1000;
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX);
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Converts days since 1970-01-01 into a proleptic Gregorian `(year, month, day)`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (
        year,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::Method;

    use super::*;
    use crate::traffic::exchange::{ExchangeOrigin, RequestRecord};
    use crate::traffic::har::{HarReadOptions, read_har_reader};

    fn sample_exchange() -> Exchange {
        Exchange {
            seq: 0,
            origin: ExchangeOrigin::Proxy { conn: 1 },
            request: RequestRecord {
                method: Method::POST,
                raw_url: "/v1/pets?limit=2".to_owned(),
                path_and_query: "/v1/pets?limit=2".to_owned(),
                headers: vec![
                    ("authorization".to_owned(), "Bearer secret".to_owned()),
                    ("content-type".to_owned(), "application/json".to_owned()),
                    ("x-api-key".to_owned(), "k".to_owned()),
                ],
                body: CapturedBody::Complete(Bytes::from_static(br#"{"name":"a"}"#)),
            },
            response: Some(ResponseRecord {
                status: 201,
                headers: vec![
                    ("content-type".to_owned(), "application/json".to_owned()),
                    ("Set-Cookie".to_owned(), "sid=1".to_owned()),
                ],
                body: CapturedBody::Complete(Bytes::from_static(br#"{"id":1,"name":"a"}"#)),
                content_decoded: false,
            }),
            har_issues: Vec::new(),
        }
    }

    #[test]
    fn formats_rfc3339_timestamps() {
        assert_eq!(format_rfc3339_millis(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_rfc3339_millis(1_709_251_199_123),
            "2024-02-29T23:59:59.123Z"
        );
    }

    #[test]
    fn writes_redacted_har_that_round_trips_through_reader() {
        let redact: Vec<String> = DEFAULT_REDACTED_HEADERS
            .iter()
            .map(|s| (*s).to_owned())
            .chain(std::iter::once("X-API-KEY".to_owned()))
            .collect();
        let mut writer = HarWriter::new(Vec::new(), "http://localhost:3000/", &redact).unwrap();
        writer
            .write_entry(
                &sample_exchange(),
                HarEntryTiming {
                    started_unix_ms: 0,
                    time_ms: 1.5,
                },
            )
            .unwrap();
        let mut failed = sample_exchange();
        failed.response = None;
        writer
            .write_entry(
                &failed,
                HarEntryTiming {
                    started_unix_ms: 0,
                    time_ms: 2.0,
                },
            )
            .unwrap();
        assert_eq!(writer.entries(), 2);
        let out = writer.finish().unwrap();

        let doc: Value = serde_json::from_slice(&out).unwrap();
        let entry = &doc["log"]["entries"][0];
        assert_eq!(
            entry["request"]["url"],
            "http://localhost:3000/v1/pets?limit=2"
        );
        let req_headers = entry["request"]["headers"].as_array().unwrap();
        assert!(
            req_headers
                .iter()
                .any(|h| h["name"] == "authorization" && h["value"] == REDACTED)
        );
        assert!(
            req_headers
                .iter()
                .any(|h| h["name"] == "x-api-key" && h["value"] == REDACTED)
        );
        assert!(
            req_headers
                .iter()
                .any(|h| h["name"] == "content-type" && h["value"] == "application/json")
        );
        let res_headers = entry["response"]["headers"].as_array().unwrap();
        assert!(res_headers.iter().any(|h| h["value"] == REDACTED));
        assert!(!String::from_utf8_lossy(&out).contains("Bearer secret"));

        let mut seq = 0;
        let parsed = read_har_reader(
            out.as_slice(),
            "<mem>",
            0,
            &mut seq,
            &HarReadOptions::default(),
        )
        .unwrap();
        assert_eq!(parsed.exchanges.len(), 2);
        assert_eq!(
            parsed.exchanges[0].request.path_and_query,
            "/v1/pets?limit=2"
        );
        assert_eq!(
            parsed.exchanges[0].response.as_ref().unwrap().body,
            CapturedBody::Complete(Bytes::from_static(br#"{"id":1,"name":"a"}"#))
        );
        assert!(parsed.exchanges[1].response.is_none());
    }

    #[test]
    fn encoded_wire_bodies_are_written_as_base64_even_when_utf8() {
        let mut ex = sample_exchange();
        let res = ex.response.as_mut().unwrap();
        res.headers
            .push(("content-encoding".to_owned(), "gzip".to_owned()));
        // Not real gzip, but valid UTF-8: plain `text` would be read back as already decoded.
        res.body = CapturedBody::Complete(Bytes::from_static(b"not-really-gzip"));
        let mut writer = HarWriter::new(Vec::new(), "http://h", &[]).unwrap();
        writer
            .write_entry(
                &ex,
                HarEntryTiming {
                    started_unix_ms: 0,
                    time_ms: 0.0,
                },
            )
            .unwrap();
        let out = writer.finish().unwrap();
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            doc["log"]["entries"][0]["response"]["content"]["encoding"],
            "base64"
        );
        let mut seq = 0;
        let parsed = read_har_reader(
            out.as_slice(),
            "<mem>",
            0,
            &mut seq,
            &HarReadOptions::default(),
        )
        .unwrap();
        let res = parsed.exchanges[0].response.as_ref().unwrap();
        assert!(!res.content_decoded);
        assert_eq!(
            res.body,
            CapturedBody::Complete(Bytes::from_static(b"not-really-gzip"))
        );
    }

    #[test]
    fn redacts_derived_redirect_url_and_mime_types() {
        let mut ex = sample_exchange();
        ex.response.as_mut().unwrap().headers.push((
            "location".to_owned(),
            "https://auth.example/cb?token=secret".to_owned(),
        ));
        let redact = vec!["Location".to_owned(), "Content-Type".to_owned()];
        let mut writer = HarWriter::new(Vec::new(), "http://localhost:3000", &redact).unwrap();
        writer
            .write_entry(
                &ex,
                HarEntryTiming {
                    started_unix_ms: 0,
                    time_ms: 1.0,
                },
            )
            .unwrap();
        let out = writer.finish().unwrap();
        let raw = String::from_utf8_lossy(&out);
        assert!(!raw.contains("token=secret"));
        assert!(!raw.contains("application/json"));

        let doc: Value = serde_json::from_slice(&out).unwrap();
        let entry = &doc["log"]["entries"][0];
        assert_eq!(entry["request"]["postData"]["mimeType"], REDACTED);
        assert_eq!(entry["response"]["content"]["mimeType"], REDACTED);
        assert_eq!(entry["response"]["redirectURL"], REDACTED);
    }
}
