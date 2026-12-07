//! Request/response rewriting for transparent forwarding (`docs/architecture.md` §5.1).

use bytes::Bytes;
use http::header::{CONNECTION, CONTENT_TYPE, HOST, HeaderName, HeaderValue, UPGRADE};
use http::uri::{Authority, Uri};
use http::{HeaderMap, Response, StatusCode, Version, request};
use http_body_util::Full;

/// Hop-by-hop headers removed in both directions (RFC 9110 §7.6.1).
const HOP_BY_HOP: [&str; 7] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Removes hop-by-hop headers, including every header named by `Connection`.
pub fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let listed: Vec<HeaderName> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in listed {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(name);
    }
}

/// Returns `true` for protocol upgrade requests (WebSocket, h2c), which are not supported.
pub fn is_upgrade_request(headers: &HeaderMap) -> bool {
    headers.contains_key(UPGRADE)
}

/// Rewrites a client request for the upstream: absolute `http://<upstream>` URI, hop-by-hop
/// headers removed, and `Host` set to the upstream authority unless `preserve_host`.
///
/// # Errors
///
/// Returns an error string if the resulting URI cannot be constructed.
pub fn rewrite_request(
    parts: &mut request::Parts,
    upstream: &Authority,
    preserve_host: bool,
) -> Result<(), String> {
    let path_and_query = parts
        .uri
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str);
    parts.uri = Uri::builder()
        .scheme("http")
        .authority(upstream.clone())
        .path_and_query(path_and_query)
        .build()
        .map_err(|err| format!("invalid upstream URI: {err}"))?;
    parts.version = Version::HTTP_11;
    strip_hop_by_hop(&mut parts.headers);
    if !preserve_host {
        let host = HeaderValue::from_str(upstream.as_str())
            .map_err(|err| format!("invalid upstream authority: {err}"))?;
        parts.headers.insert(HOST, host);
    }
    Ok(())
}

/// Builds a proxy-generated plain-text response (502/504/501).
pub fn plain_response(status: StatusCode, message: String) -> Response<Full<Bytes>> {
    let mut res = Response::new(Full::new(Bytes::from(message)));
    *res.status_mut() = status;
    res.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res
}

/// Converts a `HeaderMap` into the lowercase `(name, value)` list used by [`specwatch_core`].
pub fn header_list(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect()
}

/// Formats an error together with its `source()` chain.
pub fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(inner) = source {
        out.push_str(": ");
        out.push_str(&inner.to_string());
        source = inner.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use http::Request;

    use super::*;

    #[test]
    fn strips_hop_by_hop_and_connection_listed_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "connection",
            HeaderValue::from_static("keep-alive, x-trace"),
        );
        headers.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        headers.insert("transfer-encoding", HeaderValue::from_static("chunked"));
        headers.insert("x-trace", HeaderValue::from_static("1"));
        headers.insert("te", HeaderValue::from_static("trailers"));
        headers.insert("content-length", HeaderValue::from_static("10"));
        headers.insert("x-keep", HeaderValue::from_static("yes"));
        strip_hop_by_hop(&mut headers);
        let names: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        assert_eq!(names, vec!["content-length", "x-keep"]);
    }

    #[test]
    fn rewrites_uri_and_host_unless_preserved() {
        let upstream: Authority = "127.0.0.1:3000".parse().unwrap();
        let (mut parts, ()) = Request::builder()
            .uri("/v1/pets?limit=2")
            .header("host", "proxy.local:8787")
            .header("connection", "close")
            .body(())
            .unwrap()
            .into_parts();
        let mut preserved = parts.clone();

        rewrite_request(&mut parts, &upstream, false).unwrap();
        assert_eq!(parts.uri, "http://127.0.0.1:3000/v1/pets?limit=2");
        assert_eq!(parts.headers[HOST], "127.0.0.1:3000");
        assert!(!parts.headers.contains_key(CONNECTION));

        rewrite_request(&mut preserved, &upstream, true).unwrap();
        assert_eq!(preserved.headers[HOST], "proxy.local:8787");
    }
}
