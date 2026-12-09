//! Runtime diagnostic findings and deterministic 64-bit FNV-1a fingerprinting.

use serde_json::{Map, Value};

use super::rules::{RuleId, Severity};
use crate::pointer::JsonPointer;
use crate::spec::model::OperationId;
use crate::traffic::ExchangeOrigin;

/// Fixed message part identifier (`docs/rules.md` §3).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MessagePart {
    Route,
    RequestPath,
    RequestQuery,
    RequestHeader(String),
    RequestBody,
    ResponseStatus,
    ResponseHeader(String),
    ResponseBody,
}

impl MessagePart {
    /// Serializes this message part using the exact strings defined in `docs/rules.md` §3.
    #[must_use]
    pub fn as_serialized_string(&self) -> String {
        match self {
            Self::Route => "route".to_owned(),
            Self::RequestPath => "request.path".to_owned(),
            Self::RequestQuery => "request.query".to_owned(),
            Self::RequestHeader(name) => format!("request.header.{}", name.to_ascii_lowercase()),
            Self::RequestBody => "request.body".to_owned(),
            Self::ResponseStatus => "response.status".to_owned(),
            Self::ResponseHeader(name) => format!("response.header.{}", name.to_ascii_lowercase()),
            Self::ResponseBody => "response.body".to_owned(),
        }
    }
}

/// Source and payload location metadata attached to a [`Finding`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingLocation {
    pub part: MessagePart,
    pub instance_pointer: Option<JsonPointer>,
    pub spec_pointer: Option<JsonPointer>,
    pub spec_line: Option<usize>,
    pub spec_column: Option<usize>,
}

/// Summary reference to the HTTP exchange that triggered a [`Finding`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeRef {
    pub seq: u64,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub origin: ExchangeOrigin,
}

/// Summary reference to the matched OpenAPI operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationRef {
    pub id: OperationId,
    pub method: String,
    pub path: String,
    pub operation_id: Option<String>,
}

/// Single contract violation or informational finding emitted by [`super::Engine::check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub rule: RuleId,
    pub severity: Severity,
    pub message: String,
    pub fingerprint: String,
    pub exchange: ExchangeRef,
    pub operation: Option<OperationRef>,
    pub location: FindingLocation,
    pub details: Map<String, Value>,
}

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Computes the stable 16-char lowercase hex FNV-1a 64-bit fingerprint (`docs/algorithms.md` §6).
#[must_use]
pub fn compute_fingerprint(
    rule: RuleId,
    method: &str,
    path_template: &str,
    location: &FindingLocation,
) -> String {
    let mut hash = FNV1A_OFFSET_BASIS;

    let part_str = location.part.as_serialized_string();
    let spec_str = location
        .spec_pointer
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    let inst_str = location
        .instance_pointer
        .as_ref()
        .map(JsonPointer::normalize_array_indices)
        .unwrap_or_default();

    let fields = [
        rule.meta().code,
        method,
        path_template,
        part_str.as_str(),
        spec_str.as_str(),
        inst_str.as_str(),
    ];

    for (idx, field) in fields.iter().enumerate() {
        if idx > 0 {
            fnv1a_update(&mut hash, &[0x00]);
        }
        fnv1a_update(&mut hash, field.as_bytes());
    }

    format!("{hash:016x}")
}

fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV1A_PRIME);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_and_normalizes_array_indices() {
        let loc_a = FindingLocation {
            part: MessagePart::ResponseBody,
            instance_pointer: Some("/items/0/tag".parse().unwrap()),
            spec_pointer: Some("/components/schemas/Pet/properties/tag".parse().unwrap()),
            spec_line: Some(12),
            spec_column: Some(9),
        };
        let loc_b = FindingLocation {
            part: MessagePart::ResponseBody,
            instance_pointer: Some("/items/42/tag".parse().unwrap()),
            spec_pointer: Some("/components/schemas/Pet/properties/tag".parse().unwrap()),
            spec_line: Some(12),
            spec_column: Some(9),
        };

        let fp_a = compute_fingerprint(RuleId::ResBodySchema, "GET", "/pets/{petId}", &loc_a);
        let fp_b = compute_fingerprint(RuleId::ResBodySchema, "GET", "/pets/{petId}", &loc_b);
        assert_eq!(fp_a, fp_b);
        assert_eq!(fp_a.len(), 16);
        assert!(fp_a.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    }
}
