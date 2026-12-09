//! RFC 6902 JSON Patch operations and application.

use serde::Serialize;
use serde_json::Value;

use crate::pointer::JsonPointer;

/// One RFC 6902 operation. Only the three operations produced by drift inference exist.
///
/// Serializes as `{"op": "...", "path": "...", "value": ...}` (member order is stable).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum PatchOp {
    Add { path: JsonPointer, value: Value },
    Remove { path: JsonPointer },
    Replace { path: JsonPointer, value: Value },
}

impl PatchOp {
    /// Target pointer of the operation.
    #[must_use]
    pub fn path(&self) -> &JsonPointer {
        match self {
            Self::Add { path, .. } | Self::Remove { path } | Self::Replace { path, .. } => path,
        }
    }

    /// Serializes the operation as a JSON object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Error raised when a patch cannot be applied to a document.
#[derive(Debug, thiserror::Error)]
#[error("failed to apply JSON Patch: {0}")]
pub struct ApplyError(String);

/// Serializes `ops` as an RFC 6902 JSON Patch document (a JSON array).
#[must_use]
pub fn to_json_patch(ops: &[PatchOp]) -> Value {
    Value::Array(ops.iter().map(PatchOp::to_value).collect())
}

/// Applies `ops` in order to `doc` with RFC 6902 semantics (all-or-nothing).
///
/// # Errors
///
/// Returns [`ApplyError`] if any operation targets a missing location.
pub fn apply(doc: &mut Value, ops: &[PatchOp]) -> Result<(), ApplyError> {
    let patch: json_patch::Patch =
        serde_json::from_value(to_json_patch(ops)).map_err(|err| ApplyError(err.to_string()))?;
    json_patch::patch(doc, &patch).map_err(|err| ApplyError(err.to_string()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn serializes_with_stable_member_order() {
        let op = PatchOp::Add {
            path: "/a/b".parse().unwrap(),
            value: json!(true),
        };
        assert_eq!(
            serde_json::to_string(&op).unwrap(),
            r#"{"op":"add","path":"/a/b","value":true}"#
        );
        let rm = PatchOp::Remove {
            path: "/a/0".parse().unwrap(),
        };
        assert_eq!(
            serde_json::to_string(&rm).unwrap(),
            r#"{"op":"remove","path":"/a/0"}"#
        );
    }

    #[test]
    fn applies_ops() {
        let mut doc = json!({"a": {"b": [1, 2]}});
        apply(
            &mut doc,
            &[
                PatchOp::Remove {
                    path: "/a/b/0".parse().unwrap(),
                },
                PatchOp::Add {
                    path: "/a/c".parse().unwrap(),
                    value: json!("x"),
                },
                PatchOp::Replace {
                    path: "/a/b".parse().unwrap(),
                    value: json!([3]),
                },
            ],
        )
        .unwrap();
        assert_eq!(doc, json!({"a": {"b": [3], "c": "x"}}));
    }
}
