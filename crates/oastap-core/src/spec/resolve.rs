//! Non-schema structural `$ref` resolution (`PathItem`, `Parameter`, `RequestBody`,
//! `Response`, `Header`).

use std::collections::BTreeSet;

use serde_json::Value;

use super::error::{ExternalRefPolicy, SpecError, SpecWarning};
use crate::pointer::JsonPointer;
use crate::source::SpanIndex;

const MAX_REF_DEPTH: usize = 32;

/// Resolves a `$ref` chain starting at `node` against `root`.
///
/// # Errors
///
/// Returns [`SpecError`] when a local reference is invalid/missing, cyclic, too deep, or an
/// external reference is disallowed.
pub fn resolve_ref_chain<'a>(
    root: &'a Value,
    node: &'a Value,
    current_ptr: &JsonPointer,
    external_refs: ExternalRefPolicy,
    spans: &SpanIndex,
    warnings: &mut Vec<SpecWarning>,
) -> Result<Option<(&'a Value, JsonPointer)>, SpecError> {
    let mut current = node;
    let mut active_ptr = current_ptr.clone();
    let mut visited = BTreeSet::new();
    let mut chain = vec![current_ptr.to_string()];
    let mut depth = 0usize;

    while let Some(ref_val) = current.get("$ref") {
        let ref_str = ref_str_of(ref_val, &active_ptr, spans)?;
        depth += 1;
        if depth > MAX_REF_DEPTH {
            return Err(SpecError::RefDepthExceeded {
                pointer: active_ptr.to_string(),
                max_depth: MAX_REF_DEPTH,
                span: spans.resolve_span(&active_ptr).map(Into::into),
            });
        }

        if !ref_str.starts_with('#') {
            return match external_refs {
                ExternalRefPolicy::Error => Err(SpecError::ExternalRef {
                    reference: ref_str.to_owned(),
                    pointer: active_ptr.to_string(),
                    span: spans.resolve_span(&active_ptr).map(Into::into),
                }),
                ExternalRefPolicy::Skip => {
                    warnings.push(SpecWarning {
                        message: format!(
                            "external `$ref` `{ref_str}` skipped per `--external-refs skip`"
                        ),
                        pointer: Some(active_ptr.clone()),
                        span: spans.resolve_span(&active_ptr),
                        is_warning_severity: true,
                    });
                    Ok(None)
                }
            };
        }

        let target_ptr = parse_local_ref(ref_str).ok_or_else(|| SpecError::UnresolvedRef {
            reference: ref_str.to_owned(),
            pointer: active_ptr.to_string(),
            span: spans.resolve_span(&active_ptr).map(Into::into),
        })?;

        chain.push(target_ptr.to_string());
        if !visited.insert(target_ptr.clone()) {
            return Err(SpecError::RefCycle {
                pointer: current_ptr.to_string(),
                cycle: chain,
                span: spans.resolve_span(current_ptr).map(Into::into),
            });
        }

        let resolved = target_ptr
            .resolve(root)
            .ok_or_else(|| SpecError::UnresolvedRef {
                reference: ref_str.to_owned(),
                pointer: active_ptr.to_string(),
                span: spans.resolve_span(&active_ptr).map(Into::into),
            })?;

        current = resolved;
        active_ptr = target_ptr;
    }

    Ok(Some((current, active_ptr)))
}

/// Returns the string value of a `$ref` keyword found at `node_ptr`.
///
/// # Errors
///
/// Returns [`SpecError::InvalidStructure`] if the `$ref` value is not a string.
pub fn ref_str_of<'a>(
    ref_val: &'a Value,
    node_ptr: &JsonPointer,
    spans: &SpanIndex,
) -> Result<&'a str, SpecError> {
    ref_val.as_str().ok_or_else(|| {
        let ref_ptr = node_ptr.push("$ref");
        SpecError::InvalidStructure {
            message: format!("`$ref` must be a string, found `{ref_val}`"),
            span: spans
                .resolve_span(&ref_ptr)
                .or_else(|| spans.resolve_span(node_ptr))
                .map(Into::into),
            pointer: ref_ptr.to_string(),
        }
    })
}

/// Parses a local JSON Pointer URI fragment (`"#"` or `"#/..."`).
///
/// The fragment is percent-decoded (as UTF-8) before RFC 6901 parsing, as RFC 6901 §6
/// requires for the URI fragment representation (e.g. `#%2Fcomponents%2Fschemas%2FA`).
#[must_use]
pub fn parse_local_ref(reference: &str) -> Option<JsonPointer> {
    let fragment = reference.strip_prefix('#')?;
    let decoded = percent_encoding::percent_decode_str(fragment)
        .decode_utf8()
        .ok()?;
    if decoded.is_empty() {
        return Some(JsonPointer::root());
    }
    decoded.parse().ok()
}

/// Inlines non-schema structural `$ref`s (`PathItem`, `Parameter`, `RequestBody`, `Response`,
/// `Header`) inside `doc["paths"]` so operation extraction operates on resolved objects.
///
/// # Errors
///
/// Returns [`SpecError`] if any structural `$ref` cannot be resolved or violates `$ref` rules.
pub fn resolve_structural_refs(
    doc: &mut Value,
    external_refs: ExternalRefPolicy,
    spans: &SpanIndex,
    warnings: &mut Vec<SpecWarning>,
) -> Result<(), SpecError> {
    let snapshot = doc.clone();
    let Some(paths_obj) = doc.get_mut("paths").and_then(Value::as_object_mut) else {
        return Ok(());
    };

    let paths_ptr = JsonPointer::root().push("paths");
    for (raw_path, path_item_val) in paths_obj.iter_mut() {
        if raw_path.starts_with("x-") {
            continue;
        }
        let path_ptr = paths_ptr.push(raw_path);
        if path_item_val.get("$ref").is_some() {
            match resolve_ref_chain(
                &snapshot,
                path_item_val,
                &path_ptr,
                external_refs,
                spans,
                warnings,
            )? {
                Some((resolved, _)) => *path_item_val = resolved.clone(),
                None => {
                    *path_item_val = Value::Bool(true);
                    continue;
                }
            }
        }

        let Some(path_item_obj) = path_item_val.as_object_mut() else {
            continue;
        };

        if let Some(params_val) = path_item_obj.get_mut("parameters") {
            resolve_parameter_array(
                &snapshot,
                params_val,
                &path_ptr.push("parameters"),
                external_refs,
                spans,
                warnings,
            )?;
        }

        for method_key in [
            "get", "put", "post", "delete", "options", "head", "patch", "trace",
        ] {
            let Some(op_obj) = path_item_obj
                .get_mut(method_key)
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            let op_ptr = path_ptr.push(method_key);

            if let Some(params_val) = op_obj.get_mut("parameters") {
                resolve_parameter_array(
                    &snapshot,
                    params_val,
                    &op_ptr.push("parameters"),
                    external_refs,
                    spans,
                    warnings,
                )?;
            }

            if let Some(rb_val) = op_obj.get_mut("requestBody")
                && rb_val.get("$ref").is_some()
            {
                let rb_ptr = op_ptr.push("requestBody");
                match resolve_ref_chain(&snapshot, rb_val, &rb_ptr, external_refs, spans, warnings)?
                {
                    Some((resolved, _)) => *rb_val = resolved.clone(),
                    None => *rb_val = Value::Bool(true),
                }
            }

            if let Some(responses_obj) = op_obj.get_mut("responses").and_then(Value::as_object_mut)
            {
                let responses_ptr = op_ptr.push("responses");
                for (status_key, resp_val) in responses_obj.iter_mut() {
                    if status_key.starts_with("x-") {
                        continue;
                    }
                    let resp_ptr = responses_ptr.push(status_key);
                    if resp_val.get("$ref").is_some() {
                        match resolve_ref_chain(
                            &snapshot,
                            resp_val,
                            &resp_ptr,
                            external_refs,
                            spans,
                            warnings,
                        )? {
                            Some((resolved, _)) => *resp_val = resolved.clone(),
                            None => {
                                *resp_val = Value::Bool(true);
                                continue;
                            }
                        }
                    }

                    if let Some(resp_obj) = resp_val.as_object_mut()
                        && let Some(headers_obj) =
                            resp_obj.get_mut("headers").and_then(Value::as_object_mut)
                    {
                        let headers_ptr = resp_ptr.push("headers");
                        for (header_name, header_val) in headers_obj.iter_mut() {
                            if header_val.get("$ref").is_some() {
                                let header_ptr = headers_ptr.push(header_name);
                                match resolve_ref_chain(
                                    &snapshot,
                                    header_val,
                                    &header_ptr,
                                    external_refs,
                                    spans,
                                    warnings,
                                )? {
                                    Some((resolved, _)) => *header_val = resolved.clone(),
                                    None => *header_val = Value::Bool(true),
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

/// Checks the `$ref`s of reusable structural components (`components.parameters`,
/// `requestBodies`, `responses` and their `headers`, `headers`, `pathItems`) even when no
/// operation uses them, so broken, mistyped, or cyclic local references are not accepted silently.
///
/// # Errors
///
/// Returns [`SpecError`] under the same conditions as [`resolve_ref_chain`].
pub fn check_component_refs(
    doc: &Value,
    external_refs: ExternalRefPolicy,
    spans: &SpanIndex,
    warnings: &mut Vec<SpecWarning>,
) -> Result<(), SpecError> {
    let Some(components) = doc.get("components").and_then(Value::as_object) else {
        return Ok(());
    };
    let comp_ptr = JsonPointer::root().push("components");
    // Components that operations use were already resolved (and any skip warning recorded)
    // by `resolve_structural_refs`; only keep warnings that are new.
    let mut found = Vec::new();
    for section in [
        "parameters",
        "requestBodies",
        "responses",
        "headers",
        "pathItems",
    ] {
        let Some(entries) = components.get(section).and_then(Value::as_object) else {
            continue;
        };
        let section_ptr = comp_ptr.push(section);
        for (name, entry) in entries {
            let entry_ptr = section_ptr.push(name);
            if entry.get("$ref").is_some() {
                resolve_ref_chain(doc, entry, &entry_ptr, external_refs, spans, &mut found)?;
                continue;
            }
            if section != "responses" {
                continue;
            }
            let Some(headers) = entry.get("headers").and_then(Value::as_object) else {
                continue;
            };
            let headers_ptr = entry_ptr.push("headers");
            for (header_name, header) in headers {
                if header.get("$ref").is_some() {
                    resolve_ref_chain(
                        doc,
                        header,
                        &headers_ptr.push(header_name),
                        external_refs,
                        spans,
                        &mut found,
                    )?;
                }
            }
        }
    }
    for warning in found {
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
    Ok(())
}

fn resolve_parameter_array(
    snapshot: &Value,
    params_val: &mut Value,
    params_ptr: &JsonPointer,
    external_refs: ExternalRefPolicy,
    spans: &SpanIndex,
    warnings: &mut Vec<SpecWarning>,
) -> Result<(), SpecError> {
    let Some(arr) = params_val.as_array_mut() else {
        return Ok(());
    };
    for (idx, item) in arr.iter_mut().enumerate() {
        if item.get("$ref").is_some() {
            let item_ptr = params_ptr.push_index(idx);
            match resolve_ref_chain(snapshot, item, &item_ptr, external_refs, spans, warnings)? {
                Some((resolved, _)) => *item = resolved.clone(),
                None => *item = Value::Bool(true),
            }
        }
    }
    Ok(())
}
