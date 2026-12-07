//! HTTP media type / media range parsing and RFC 9110 specificity matching.

use std::cmp::Ordering;
use std::fmt;

/// Parsed media type range such as `application/json`, `application/*`, or `*/*`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaRange {
    pub r#type: String,
    pub subtype: String,
}

impl MediaRange {
    /// Parses a `Content-Type` header or OpenAPI `content` key, stripping `;` parameters.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let essence = raw.split(';').next()?.trim();
        let (raw_type, raw_subtype) = essence.split_once('/')?;
        let r#type = raw_type.trim().to_ascii_lowercase();
        let subtype = raw_subtype.trim().to_ascii_lowercase();
        if r#type.is_empty() || subtype.is_empty() {
            return None;
        }
        if r#type == "*" && subtype != "*" {
            return None;
        }
        Some(Self { r#type, subtype })
    }

    /// Returns `true` if this media type represents JSON: `application/json` or any
    /// `<type>/<subtype>+json` structured-syntax suffix (RFC 6839), e.g. `model/example+json`.
    #[must_use]
    pub fn is_json(&self) -> bool {
        (self.r#type == "application" && self.subtype == "json") || self.subtype.ends_with("+json")
    }

    /// Returns `true` if either `type` or `subtype` is `*`.
    #[must_use]
    pub fn is_wildcard(&self) -> bool {
        self.r#type == "*" || self.subtype == "*"
    }

    /// Returns specificity rank if `self` (spec pattern) matches `concrete` (observed Content-Type):
    /// - `3`: exact `type/subtype` match
    /// - `2`: `type/*` match
    /// - `1`: `*/*` match
    #[must_use]
    pub fn match_specificity(&self, concrete: &Self) -> Option<u8> {
        if self.r#type == "*" && self.subtype == "*" {
            return Some(1);
        }
        if self.r#type == concrete.r#type {
            if self.subtype == "*" {
                return Some(2);
            }
            if self.subtype == concrete.subtype {
                return Some(3);
            }
        }
        None
    }

    /// Selects the most specific matching entry from `candidates` for `concrete`.
    /// Ties are broken deterministically by `(type, subtype)` lexical order.
    #[must_use]
    pub fn select_best<'a, T>(
        candidates: &'a [T],
        concrete: &Self,
        extract: impl Fn(&'a T) -> &'a Self,
    ) -> Option<&'a T> {
        let mut best: Option<(&'a T, u8, &'a Self)> = None;
        for item in candidates {
            let range = extract(item);
            let Some(score) = range.match_specificity(concrete) else {
                continue;
            };
            let replace = match best {
                None => true,
                Some((_, best_score, best_range)) => match score.cmp(&best_score) {
                    Ordering::Greater => true,
                    Ordering::Less => false,
                    Ordering::Equal => range < best_range,
                },
            };
            if replace {
                best = Some((item, score, range));
            }
        }
        best.map(|(item, _, _)| item)
    }
}

impl fmt::Display for MediaRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.r#type, self.subtype)
    }
}

#[cfg(test)]
mod tests {
    use super::MediaRange;

    #[test]
    fn specificity_prefers_exact_over_subtype_wildcard_over_global_wildcard() {
        let concrete = MediaRange::parse("application/problem+json; charset=utf-8").unwrap();
        assert!(concrete.is_json());

        let exact = MediaRange::parse("application/problem+json").unwrap();
        let sub_wild = MediaRange::parse("application/*").unwrap();
        let all_wild = MediaRange::parse("*/*").unwrap();
        let other = MediaRange::parse("text/plain").unwrap();

        assert_eq!(exact.match_specificity(&concrete), Some(3));
        assert_eq!(sub_wild.match_specificity(&concrete), Some(2));
        assert_eq!(all_wild.match_specificity(&concrete), Some(1));
        assert_eq!(other.match_specificity(&concrete), None);

        let list = [all_wild, sub_wild, exact.clone()];
        let picked = MediaRange::select_best(&list, &concrete, |r| r).unwrap();
        assert_eq!(picked, &exact);
    }

    /// CR-024: the `+json` suffix makes a media type JSON regardless of its top-level type.
    #[test]
    fn structured_json_suffix_is_json_for_any_top_level_type() {
        for json in [
            "application/json",
            "application/problem+json",
            "model/example+json",
            "text/vnd.custom+json; charset=utf-8",
        ] {
            assert!(MediaRange::parse(json).unwrap().is_json(), "{json}");
        }
        for not_json in ["text/json", "application/jsonl", "text/plain", "*/*"] {
            assert!(
                !MediaRange::parse(not_json).unwrap().is_json(),
                "{not_json}"
            );
        }
    }
}
