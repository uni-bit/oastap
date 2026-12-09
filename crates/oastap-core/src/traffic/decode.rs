//! Pure-Rust `Content-Encoding` body decoding (`gzip`, `deflate`) with decompression-bomb protection.

use std::borrow::Cow;
use std::io::Read;

use flate2::read::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};
use thiserror::Error;

/// Errors produced when decoding a compressed HTTP body.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DecodeError {
    #[error("unsupported Content-Encoding `{0}`")]
    UnsupportedEncoding(String),
    #[error("failed to decode `{encoding}` body: {message}")]
    CorruptStream { encoding: String, message: String },
    #[error("decoded `{encoding}` body exceeded maximum allowed size of {limit} bytes")]
    DecodedSizeLimit { encoding: String, limit: u64 },
}

/// Decodes `raw` according to an optional HTTP `Content-Encoding` header value.
///
/// Supports `identity`, `gzip`, `x-gzip`, and `deflate` (both zlib-wrapped per RFC 9110 and raw
/// deflate fallback). Enforces `max_decoded_bytes` to prevent gzip bombs.
///
/// # Errors
///
/// Returns [`DecodeError`] for unsupported encodings (`br`, `zstd`, etc.), corrupt compressed
/// streams, or when the decompressed payload exceeds `max_decoded_bytes`.
pub fn decode_body<'a>(
    raw: &'a [u8],
    content_encoding: Option<&str>,
    max_decoded_bytes: u64,
) -> Result<Cow<'a, [u8]>, DecodeError> {
    let Some(header) = content_encoding else {
        return Ok(Cow::Borrowed(raw));
    };

    let codings: Vec<String> = header
        .split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty() && part != "identity")
        .collect();

    if codings.is_empty() {
        return Ok(Cow::Borrowed(raw));
    }

    // Multiple encodings are applied in header order, so decode in reverse order.
    let mut current: Cow<'a, [u8]> = Cow::Borrowed(raw);
    for coding in codings.iter().rev() {
        let decoded = match coding.as_str() {
            // A gzip body may consist of several concatenated members (RFC 1952 §2.2); read
            // all of them within the same size limit.
            "gzip" | "x-gzip" => read_bounded(
                MultiGzDecoder::new(current.as_ref()),
                coding,
                max_decoded_bytes,
            )?,
            "deflate" => match read_bounded(
                ZlibDecoder::new(current.as_ref()),
                coding,
                max_decoded_bytes,
            ) {
                Ok(buf) => buf,
                Err(DecodeError::DecodedSizeLimit { encoding, limit }) => {
                    return Err(DecodeError::DecodedSizeLimit { encoding, limit });
                }
                Err(_) => read_bounded(
                    DeflateDecoder::new(current.as_ref()),
                    coding,
                    max_decoded_bytes,
                )?,
            },
            other => return Err(DecodeError::UnsupportedEncoding(other.to_owned())),
        };
        current = Cow::Owned(decoded);
    }

    Ok(current)
}

fn read_bounded<R: Read>(
    reader: R,
    encoding: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    let take_limit = max_bytes.saturating_add(1);
    reader
        .take(take_limit)
        .read_to_end(&mut out)
        .map_err(|err| DecodeError::CorruptStream {
            encoding: encoding.to_owned(),
            message: err.to_string(),
        })?;

    if out.len() as u64 > max_bytes {
        return Err(DecodeError::DecodedSizeLimit {
            encoding: encoding.to_owned(),
            limit: max_bytes,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    #[test]
    fn decodes_gzip_and_rejects_unsupported_and_oversized() {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(br#"{"ok":true}"#).unwrap();
        let compressed = enc.finish().unwrap();

        let decoded = decode_body(&compressed, Some("gzip"), 1024).unwrap();
        assert_eq!(decoded.as_ref(), br#"{"ok":true}"#);

        let err = decode_body(&compressed, Some("gzip"), 5).unwrap_err();
        assert!(matches!(err, DecodeError::DecodedSizeLimit { .. }));

        let br_err = decode_body(b"abc", Some("br"), 1024).unwrap_err();
        assert!(matches!(br_err, DecodeError::UnsupportedEncoding(ref s) if s == "br"));
    }

    /// CR-015: concatenated gzip members must all be decoded, not just the first one.
    #[test]
    fn decodes_every_gzip_member() {
        let mut concatenated = Vec::new();
        for part in [&b"{}"[..], &b"{}"[..]] {
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(part).unwrap();
            concatenated.extend(enc.finish().unwrap());
        }
        let decoded = decode_body(&concatenated, Some("gzip"), 1024).unwrap();
        assert_eq!(decoded.as_ref(), b"{}{}");

        let err = decode_body(&concatenated, Some("gzip"), 3).unwrap_err();
        assert!(matches!(err, DecodeError::DecodedSizeLimit { .. }));
    }
}
