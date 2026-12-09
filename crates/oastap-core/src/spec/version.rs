//! OpenAPI version detection (`3.0.x` and `3.1.x`).

use std::fmt;

/// Supported OpenAPI Specification versions (`3.0.x` and `3.1.x`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OasVersion {
    V30 { patch: u8 },
    V31 { patch: u8 },
}

impl OasVersion {
    /// Parses an OpenAPI version string such as `"3.0.3"` or `"3.1.0"`.
    ///
    /// Rejects Swagger `"2.0"`, OpenAPI `"3.2.0"`, pre-release suffixes, or malformed strings.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.split('.');
        let major = parts.next()?;
        let minor = parts.next()?;
        let patch_str = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        if major != "3" {
            return None;
        }
        if !is_canonical_digits(patch_str) {
            return None;
        }
        let patch: u8 = patch_str.parse().ok()?;
        match minor {
            "0" => Some(Self::V30 { patch }),
            "1" => Some(Self::V31 { patch }),
            _ => None,
        }
    }

    /// Returns `true` if this is OpenAPI `3.0.x`.
    #[must_use]
    pub const fn is_v30(self) -> bool {
        matches!(self, Self::V30 { .. })
    }

    /// Returns `true` if this is OpenAPI `3.1.x`.
    #[must_use]
    pub const fn is_v31(self) -> bool {
        matches!(self, Self::V31 { .. })
    }
}

fn is_canonical_digits(s: &str) -> bool {
    if s == "0" {
        return true;
    }
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && matches!(bytes[0], b'1'..=b'9')
        && bytes[1..].iter().all(u8::is_ascii_digit)
}

impl fmt::Display for OasVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V30 { patch } => write!(f, "3.0.{patch}"),
            Self::V31 { patch } => write!(f, "3.1.{patch}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::OasVersion;

    #[test]
    fn parses_supported_versions() {
        assert_eq!(
            OasVersion::parse("3.0.0"),
            Some(OasVersion::V30 { patch: 0 })
        );
        assert_eq!(
            OasVersion::parse("3.0.4"),
            Some(OasVersion::V30 { patch: 4 })
        );
        assert_eq!(
            OasVersion::parse("3.1.0"),
            Some(OasVersion::V31 { patch: 0 })
        );
        assert_eq!(
            OasVersion::parse("3.1.1"),
            Some(OasVersion::V31 { patch: 1 })
        );
        assert_eq!(OasVersion::parse("3.1.0").unwrap().to_string(), "3.1.0");
    }

    #[test]
    fn rejects_unsupported_versions() {
        assert_eq!(OasVersion::parse("2.0"), None);
        assert_eq!(OasVersion::parse("3.2.0"), None);
        assert_eq!(OasVersion::parse("3.0"), None);
        assert_eq!(OasVersion::parse("3.1.0-rc1"), None);
        assert_eq!(OasVersion::parse("3.1.01"), None);
    }
}
