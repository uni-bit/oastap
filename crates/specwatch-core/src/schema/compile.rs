//! Pre-compiled Draft 2020-12 [`ValidatorSet`] backed by a shared `jsonschema::Registry`.
//!
//! Registers the entire `request_doc` (`specwatch:///request.json`) and `response_doc`
//! (`specwatch:///response.json`) once so partial schema wrappers resolve root-relative `$ref`s
//! without network access (`jsonschema` with `default-features = false`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use jsonschema::{Draft, Registry, Validator};
use serde_json::{Value, json};

use crate::pointer::JsonPointer;
use crate::source::SpanIndex;
use crate::spec::error::{SpecError, SpecWarning};

const REQUEST_DOC_URI: &str = "specwatch:///request.json";
const RESPONSE_DOC_URI: &str = "specwatch:///response.json";

/// Validation direction selecting either `request_doc` or `response_doc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SchemaView {
    Request,
    Response,
}

impl SchemaView {
    const fn doc_uri(self) -> &'static str {
        match self {
            Self::Request => REQUEST_DOC_URI,
            Self::Response => RESPONSE_DOC_URI,
        }
    }
}

/// Deduplication key `(view, resolved_pointer)` for pre-compiled validators.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ValidatorKey {
    pub view: SchemaView,
    pub pointer: JsonPointer,
}

/// Pre-compiled collection of `jsonschema::Validator` instances indexed by [`ValidatorKey`].
#[derive(Clone, Default)]
pub struct ValidatorSet {
    validators: BTreeMap<ValidatorKey, Arc<Validator>>,
}

impl fmt::Debug for ValidatorSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatorSet")
            .field("count", &self.validators.len())
            .finish()
    }
}

impl ValidatorSet {
    /// Pre-compiles every unique `(SchemaView, JsonPointer)` target against `request_doc` and
    /// `response_doc` under JSON Schema Draft 2020-12.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError::SchemaCompileError`] when registry preparation or schema compilation
    /// fails and `lenient == false`. When `lenient == true`, individual compilation failures are
    /// recorded as warnings (`is_warning_severity: true`) and skipped.
    pub fn compile(
        request_doc: &Value,
        response_doc: &Value,
        targets: &[ValidatorKey],
        validate_formats: bool,
        lenient: bool,
        spans: &SpanIndex,
        warnings: &mut Vec<SpecWarning>,
    ) -> Result<Self, SpecError> {
        Self::compile_with_branches(
            request_doc,
            response_doc,
            targets,
            &[],
            validate_formats,
            lenient,
            spans,
            warnings,
        )
    }

    /// Like [`ValidatorSet::compile`], and additionally compiles `branch_targets`
    /// (`oneOf` / `anyOf` branches used to decide which branch an instance actually matched)
    /// on a best-effort basis: a branch that fails to compile is left out without an error,
    /// since the enclosing usage point already reports compile failures.
    ///
    /// # Errors
    ///
    /// Same as [`ValidatorSet::compile`] for `targets`.
    #[allow(clippy::too_many_arguments)]
    pub fn compile_with_branches(
        request_doc: &Value,
        response_doc: &Value,
        targets: &[ValidatorKey],
        branch_targets: &[ValidatorKey],
        validate_formats: bool,
        lenient: bool,
        spans: &SpanIndex,
        warnings: &mut Vec<SpecWarning>,
    ) -> Result<Self, SpecError> {
        if targets.is_empty() {
            return Ok(Self::default());
        }

        let registry = Registry::new()
            .draft(Draft::Draft202012)
            .add(REQUEST_DOC_URI, request_doc)
            .map_err(|err| SpecError::SchemaCompileError {
                pointer: String::new(),
                message: format!("failed to register request schema document: {err}"),
                span: None,
            })?
            .add(RESPONSE_DOC_URI, response_doc)
            .map_err(|err| SpecError::SchemaCompileError {
                pointer: String::new(),
                message: format!("failed to register response schema document: {err}"),
                span: None,
            })?
            .prepare()
            .map_err(|err| SpecError::SchemaCompileError {
                pointer: String::new(),
                message: format!("failed to prepare schema registry: {err}"),
                span: None,
            })?;

        let build = |key: &ValidatorKey| {
            let ref_uri = format!("{}{}", key.view.doc_uri(), key.pointer.to_uri_fragment());
            let wrapper = json!({ "$ref": ref_uri });
            jsonschema::options()
                .with_draft(Draft::Draft202012)
                .with_registry(&registry)
                .should_validate_formats(validate_formats)
                .build(&wrapper)
        };

        // Deduplicate deterministically via BTreeSet.
        let unique_keys: BTreeSet<&ValidatorKey> = targets.iter().collect();
        let mut validators = BTreeMap::new();

        for key in &unique_keys {
            match build(key) {
                Ok(validator) => {
                    validators.insert((*key).clone(), Arc::new(validator));
                }
                Err(err) => {
                    if lenient {
                        warnings.push(SpecWarning {
                            message: format!(
                                "schema at `{}` failed to compile and was skipped (--lenient-spec): {err}",
                                key.pointer
                            ),
                            pointer: Some(key.pointer.clone()),
                            span: spans.resolve_span(&key.pointer),
                            is_warning_severity: true,
                        });
                    } else {
                        return Err(SpecError::SchemaCompileError {
                            pointer: key.pointer.to_string(),
                            message: err.to_string(),
                            span: spans.resolve_span(&key.pointer).map(Into::into),
                        });
                    }
                }
            }
        }

        for key in branch_targets.iter().collect::<BTreeSet<_>>() {
            if unique_keys.contains(key) {
                continue;
            }
            if let Ok(validator) = build(key) {
                validators.insert(key.clone(), Arc::new(validator));
            }
        }

        Ok(Self { validators })
    }

    /// Retrieves a pre-compiled validator for `(view, resolved_pointer)`.
    #[must_use]
    pub fn get(&self, view: SchemaView, pointer: &JsonPointer) -> Option<&Validator> {
        let key = ValidatorKey {
            view,
            pointer: pointer.clone(),
        };
        self.validators.get(&key).map(Arc::as_ref)
    }

    /// Returns the number of compiled validators.
    #[must_use]
    pub fn len(&self) -> usize {
        self.validators.len()
    }

    /// Returns `true` if no validators were compiled.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.validators.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::spec::normalize::build_directional_views;

    #[test]
    fn compiles_request_and_response_views_separately() {
        let base = json!({
            "components": {
                "schemas": {
                    "User": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["id", "name", "password"],
                        "properties": {
                            "id": { "type": "integer", "readOnly": true },
                            "name": { "type": "string" },
                            "password": { "type": "string", "writeOnly": true }
                        }
                    }
                }
            }
        });
        let (req_doc, res_doc) = build_directional_views(&base);
        let user_ptr: JsonPointer = "/components/schemas/User".parse().unwrap();
        let keys = vec![
            ValidatorKey {
                view: SchemaView::Request,
                pointer: user_ptr.clone(),
            },
            ValidatorKey {
                view: SchemaView::Response,
                pointer: user_ptr.clone(),
            },
        ];

        let mut warnings = Vec::new();
        let set = ValidatorSet::compile(
            &req_doc,
            &res_doc,
            &keys,
            false,
            false,
            &SpanIndex::new(),
            &mut warnings,
        )
        .expect("both views should compile");

        let req_v = set.get(SchemaView::Request, &user_ptr).unwrap();
        let res_v = set.get(SchemaView::Response, &user_ptr).unwrap();

        // Request omitting `readOnly` id is valid.
        assert!(req_v.is_valid(&json!({ "name": "alice", "password": "secret" })));
        // Response omitting `writeOnly` password is valid.
        assert!(res_v.is_valid(&json!({ "id": 1, "name": "alice" })));
        // Response returning `writeOnly` password still passes JSON Schema (preventing double error with additionalProperties: false);
        // `schema::annotate` will flag `SW-RES-WRITEONLY-RETURNED`.
        assert!(res_v.is_valid(&json!({ "id": 1, "name": "alice", "password": "leaked" })));
    }
}
