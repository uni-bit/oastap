//! RFC 6901 JSON Pointer implementation.

use std::fmt;
use std::str::FromStr;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use thiserror::Error;

/// Error returned when parsing a string that is not a valid RFC 6901 JSON Pointer.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PointerError {
    #[error("JSON Pointer must be empty or start with `/`, got `{0}`")]
    MissingLeadingSlash(String),
    #[error("invalid escape sequence `~{0}` in JSON Pointer (only `~0` and `~1` are valid)")]
    InvalidEscape(char),
    #[error("trailing `~` at end of JSON Pointer")]
    TrailingTilde,
}

/// An owned RFC 6901 JSON Pointer.
///
/// The root pointer is `""` (0 reference tokens). Non-root pointers start with `/`
/// followed by `/` -separated reference tokens where `~` is encoded as `~0` and `/`
/// is encoded as `~1`.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JsonPointer {
    tokens: Vec<String>,
}

impl JsonPointer {
    /// Creates the root JSON Pointer (`""`).
    #[must_use]
    pub const fn root() -> Self {
        Self { tokens: Vec::new() }
    }

    /// Creates a JSON Pointer from unescaped reference tokens.
    #[must_use]
    pub fn from_tokens(tokens: Vec<String>) -> Self {
        Self { tokens }
    }

    /// Returns `true` if this is the root pointer (`""`).
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Returns the number of reference tokens in this pointer.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    /// Returns `true` for the root pointer (`""`, 0 reference tokens). Equivalent to [`Self::is_root`].
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Returns the unescaped reference tokens.
    #[must_use]
    pub fn tokens(&self) -> &[String] {
        &self.tokens
    }

    /// Returns a new pointer with an unescaped reference token appended.
    #[must_use]
    pub fn push(&self, token: impl Into<String>) -> Self {
        let mut tokens = self.tokens.clone();
        tokens.push(token.into());
        Self { tokens }
    }

    /// Returns a new pointer with an array index token appended.
    #[must_use]
    pub fn push_index(&self, index: usize) -> Self {
        self.push(index.to_string())
    }

    /// Returns the parent pointer and the last unescaped token, or `None` if at root.
    #[must_use]
    pub fn parent(&self) -> Option<(Self, &str)> {
        let (last, rest) = self.tokens.split_last()?;
        Some((
            Self {
                tokens: rest.to_vec(),
            },
            last.as_str(),
        ))
    }

    /// Returns `true` if `self` starts with all tokens of `prefix`.
    #[must_use]
    pub fn starts_with(&self, prefix: &Self) -> bool {
        self.tokens.starts_with(&prefix.tokens)
    }

    /// Strips `prefix` from the beginning of `self` if it is a prefix.
    #[must_use]
    pub fn strip_prefix(&self, prefix: &Self) -> Option<Self> {
        self.tokens
            .strip_prefix(prefix.tokens.as_slice())
            .map(|rest| Self {
                tokens: rest.to_vec(),
            })
    }

    /// Resolves this pointer against a `serde_json::Value` per RFC 6901 §4.
    #[must_use]
    pub fn resolve<'a>(&self, doc: &'a Value) -> Option<&'a Value> {
        let mut current = doc;
        for token in &self.tokens {
            match current {
                Value::Object(map) => {
                    current = map.get(token)?;
                }
                Value::Array(arr) => {
                    let idx = parse_array_index(token)?;
                    current = arr.get(idx)?;
                }
                _ => return None,
            }
        }
        Some(current)
    }

    /// Mutably resolves this pointer against a `serde_json::Value`.
    #[must_use]
    pub fn resolve_mut<'a>(&self, doc: &'a mut Value) -> Option<&'a mut Value> {
        let mut current = doc;
        for token in &self.tokens {
            match current {
                Value::Object(map) => {
                    current = map.get_mut(token)?;
                }
                Value::Array(arr) => {
                    let idx = parse_array_index(token)?;
                    current = arr.get_mut(idx)?;
                }
                _ => return None,
            }
        }
        Some(current)
    }

    /// Encodes a single reference token using RFC 6901 (`~` -> `~0`, `/` -> `~1`).
    #[must_use]
    pub fn escape_token(token: &str) -> String {
        let mut out = String::with_capacity(token.len());
        for ch in token.chars() {
            match ch {
                '~' => out.push_str("~0"),
                '/' => out.push_str("~1"),
                other => out.push(other),
            }
        }
        out
    }

    /// Decodes a single RFC 6901 reference token (`~1` -> `/`, `~0` -> `~`).
    ///
    /// # Errors
    ///
    /// Returns [`PointerError`] if an invalid `~` escape sequence is encountered.
    pub fn unescape_token(encoded: &str) -> Result<String, PointerError> {
        let mut out = String::with_capacity(encoded.len());
        let mut chars = encoded.chars();
        while let Some(ch) = chars.next() {
            if ch == '~' {
                match chars.next() {
                    Some('0') => out.push('~'),
                    Some('1') => out.push('/'),
                    Some(other) => return Err(PointerError::InvalidEscape(other)),
                    None => return Err(PointerError::TrailingTilde),
                }
            } else {
                out.push(ch);
            }
        }
        Ok(out)
    }

    /// Returns a normalized pointer string where non-negative integer tokens are replaced
    /// with `*` (used for finding fingerprint stability across array elements).
    #[must_use]
    pub fn normalize_array_indices(&self) -> String {
        if self.tokens.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        for token in &self.tokens {
            out.push('/');
            if is_non_negative_integer_token(token) {
                out.push('*');
            } else {
                out.push_str(&Self::escape_token(token));
            }
        }
        out
    }

    /// Returns the RFC 6901 §6 URI fragment identifier representation (`#/a/b`), percent-encoding
    /// every byte that RFC 3986 does not allow in a `fragment` (e.g. `{`, `}`, `%`, space, non-ASCII).
    ///
    /// Required when building `$ref` URIs such as `specwatch:///request.json#/paths/~1pets~1{id}`,
    /// which are otherwise rejected as invalid URI references.
    #[must_use]
    pub fn to_uri_fragment(&self) -> String {
        let plain = self.to_string();
        format!("#{}", utf8_percent_encode(&plain, URI_FRAGMENT_ENCODE_SET))
    }
}

/// Bytes that must be percent-encoded inside a URI fragment (RFC 3986 §3.5:
/// `fragment = *( pchar / "/" / "?" )`, `pchar = unreserved / pct-encoded / sub-delims / ":" / "@"`).
const URI_FRAGMENT_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b';')
    .remove(b'=')
    .remove(b':')
    .remove(b'@')
    .remove(b'/')
    .remove(b'?');

/// Checks whether a token represents a canonical RFC 6901 non-negative integer (`0` or `[1-9][0-9]*`).
#[must_use]
pub fn is_non_negative_integer_token(token: &str) -> bool {
    if token == "0" {
        return true;
    }
    let bytes = token.as_bytes();
    !bytes.is_empty()
        && matches!(bytes[0], b'1'..=b'9')
        && bytes[1..].iter().all(u8::is_ascii_digit)
}

fn parse_array_index(token: &str) -> Option<usize> {
    if !is_non_negative_integer_token(token) {
        return None;
    }
    token.parse::<usize>().ok()
}

impl FromStr for JsonPointer {
    type Err = PointerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Ok(Self::root());
        }
        let Some(rest) = s.strip_prefix('/') else {
            return Err(PointerError::MissingLeadingSlash(s.to_owned()));
        };
        let mut tokens = Vec::new();
        for raw_token in rest.split('/') {
            tokens.push(Self::unescape_token(raw_token)?);
        }
        Ok(Self { tokens })
    }
}

impl fmt::Display for JsonPointer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for token in &self.tokens {
            f.write_str("/")?;
            for ch in token.chars() {
                match ch {
                    '~' => f.write_str("~0")?,
                    '/' => f.write_str("~1")?,
                    other => write!(f, "{other}")?,
                }
            }
        }
        Ok(())
    }
}

impl Serialize for JsonPointer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for JsonPointer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn rfc6901_examples_resolve_accurately() {
        let doc = json!({
            "foo": ["bar", "baz"],
            "": 0,
            "a/b": 1,
            "c%d": 2,
            "e^f": 3,
            "g|h": 4,
            "i\\j": 5,
            "k\"l": 6,
            " ": 7,
            "m~n": 8
        });

        let cases = [
            ("", doc.clone()),
            ("/foo", json!(["bar", "baz"])),
            ("/foo/0", json!("bar")),
            ("/", json!(0)),
            ("/a~1b", json!(1)),
            ("/c%d", json!(2)),
            ("/e^f", json!(3)),
            ("/g|h", json!(4)),
            ("/i\\j", json!(5)),
            ("/k\"l", json!(6)),
            ("/ ", json!(7)),
            ("/m~0n", json!(8)),
        ];

        for (ptr_str, expected) in cases {
            let ptr: JsonPointer = ptr_str.parse().expect("valid RFC 6901 pointer");
            assert_eq!(ptr.to_string(), ptr_str);
            assert_eq!(ptr.resolve(&doc), Some(&expected));
        }
    }

    #[test]
    fn reject_invalid_pointers() {
        assert!(matches!(
            "foo/bar".parse::<JsonPointer>(),
            Err(PointerError::MissingLeadingSlash(_))
        ));
        assert!(matches!(
            "/a~2b".parse::<JsonPointer>(),
            Err(PointerError::InvalidEscape('2'))
        ));
        assert!(matches!(
            "/abc~".parse::<JsonPointer>(),
            Err(PointerError::TrailingTilde)
        ));
    }

    #[test]
    fn array_index_leading_zeros_rejected() {
        let doc = json!(["zero", "one"]);
        let p0: JsonPointer = "/0".parse().unwrap();
        let p01: JsonPointer = "/01".parse().unwrap();
        assert_eq!(p0.resolve(&doc), Some(&json!("zero")));
        assert_eq!(p01.resolve(&doc), None);
    }

    #[test]
    fn uri_fragment_percent_encodes_characters_invalid_in_fragments() {
        let ptr = JsonPointer::root()
            .push("paths")
            .push("/pets/{petId}")
            .push("parameters")
            .push_index(0);
        assert_eq!(
            ptr.to_uri_fragment(),
            "#/paths/~1pets~1%7BpetId%7D/parameters/0"
        );
        // RFC 6901 §6 examples: `%` and space are encoded, `~` escapes and sub-delims are kept.
        let tricky = JsonPointer::root()
            .push("c%d")
            .push("k\"l")
            .push(" ")
            .push("a/b~c=d");
        assert_eq!(tricky.to_uri_fragment(), "#/c%25d/k%22l/%20/a~1b~0c=d");
        assert_eq!(
            JsonPointer::root().push("日本").to_uri_fragment(),
            "#/%E6%97%A5%E6%9C%AC"
        );
        assert_eq!(JsonPointer::root().to_uri_fragment(), "#");
    }

    #[test]
    fn normalize_array_indices_replaces_non_negative_integers() {
        let ptr: JsonPointer = "/items/3/tags/0/name".parse().unwrap();
        assert_eq!(ptr.normalize_array_indices(), "/items/*/tags/*/name");

        let leading_zero: JsonPointer = "/items/01/name".parse().unwrap();
        assert_eq!(leading_zero.normalize_array_indices(), "/items/01/name");
    }
}
