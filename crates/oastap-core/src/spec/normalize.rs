//! OpenAPI 3.0 -> JSON Schema Draft 2020-12 normalization and directional
//! (`request_doc` / `response_doc`) view construction for `readOnly` / `writeOnly`.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::error::{ExternalRefPolicy, SpecError, SpecWarning};
use super::resolve::parse_local_ref;
use super::version::OasVersion;
use crate::pointer::JsonPointer;

const DRAFT_2020_12_DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";

/// Keywords whose values are literal JSON instances rather than subschemas and therefore must not
/// be rewritten when constructing directional (`readOnly` / `writeOnly`) views.
const LITERAL_DATA_KEYWORDS: [&str; 5] = ["const", "enum", "default", "example", "examples"];

/// Normalizes all schemas inside `doc` to JSON Schema Draft 2020-12 and validates external `$ref`s.
///
/// # Errors
///
/// Returns [`SpecError::ExternalRef`] when an external schema `$ref` is encountered and
/// `external_refs == ExternalRefPolicy::Error`.
pub fn normalize_openapi_document(
    doc: &mut Value,
    version: OasVersion,
    external_refs: ExternalRefPolicy,
    warnings: &mut Vec<SpecWarning>,
) -> Result<(), SpecError> {
    if version.is_v31()
        && let Some(dialect) = doc.get("jsonSchemaDialect").and_then(Value::as_str)
    {
        let normalized_dialect = dialect.trim_end_matches('#');
        if normalized_dialect != DRAFT_2020_12_DIALECT {
            warnings.push(SpecWarning {
                    message: format!(
                        "unsupported `jsonSchemaDialect` `{dialect}`; compiling schemas as Draft 2020-12"
                    ),
                    pointer: Some(JsonPointer::root().push("jsonSchemaDialect")),
                    span: None,
                    is_warning_severity: true,
                });
        }
    }

    let is_v30 = version.is_v30();
    let root_ptr = JsonPointer::root();
    let mut wrapped_nullable_ptrs = BTreeSet::new();

    if let Some(components) = doc.get_mut("components").and_then(Value::as_object_mut) {
        let comp_ptr = root_ptr.push("components");
        if let Some(schemas) = components.get_mut("schemas").and_then(Value::as_object_mut) {
            let schemas_ptr = comp_ptr.push("schemas");
            for (name, schema_val) in schemas.iter_mut() {
                normalize_schema_node(
                    schema_val,
                    &schemas_ptr.push(name),
                    is_v30,
                    external_refs,
                    warnings,
                    &mut wrapped_nullable_ptrs,
                )?;
            }
        }
        for section in ["parameters", "headers"] {
            if let Some(map) = components.get_mut(section).and_then(Value::as_object_mut) {
                let sec_ptr = comp_ptr.push(section);
                for (name, item_val) in map.iter_mut() {
                    let item_ptr = sec_ptr.push(name);
                    if let Some(schema_val) = item_val.get_mut("schema") {
                        normalize_schema_node(
                            schema_val,
                            &item_ptr.push("schema"),
                            is_v30,
                            external_refs,
                            warnings,
                            &mut wrapped_nullable_ptrs,
                        )?;
                    }
                }
            }
        }
        if let Some(rbs) = components
            .get_mut("requestBodies")
            .and_then(Value::as_object_mut)
        {
            let rbs_ptr = comp_ptr.push("requestBodies");
            for (name, rb_val) in rbs.iter_mut() {
                normalize_content_container(
                    rb_val,
                    &rbs_ptr.push(name),
                    is_v30,
                    external_refs,
                    warnings,
                    &mut wrapped_nullable_ptrs,
                )?;
            }
        }
        if let Some(resps) = components
            .get_mut("responses")
            .and_then(Value::as_object_mut)
        {
            let resps_ptr = comp_ptr.push("responses");
            for (name, resp_val) in resps.iter_mut() {
                normalize_response_schemas(
                    resp_val,
                    &resps_ptr.push(name),
                    is_v30,
                    external_refs,
                    warnings,
                    &mut wrapped_nullable_ptrs,
                )?;
            }
        }
    }

    if let Some(paths) = doc.get_mut("paths").and_then(Value::as_object_mut) {
        let paths_ptr = root_ptr.push("paths");
        for (raw_path, path_item) in paths.iter_mut() {
            if raw_path.starts_with("x-") {
                continue;
            }
            let path_ptr = paths_ptr.push(raw_path);
            let Some(path_obj) = path_item.as_object_mut() else {
                continue;
            };
            normalize_parameter_list(
                path_obj.get_mut("parameters"),
                &path_ptr.push("parameters"),
                is_v30,
                external_refs,
                warnings,
                &mut wrapped_nullable_ptrs,
            )?;

            for method in [
                "get", "put", "post", "delete", "options", "head", "patch", "trace",
            ] {
                let Some(op_obj) = path_obj.get_mut(method).and_then(Value::as_object_mut) else {
                    continue;
                };
                let op_ptr = path_ptr.push(method);
                normalize_parameter_list(
                    op_obj.get_mut("parameters"),
                    &op_ptr.push("parameters"),
                    is_v30,
                    external_refs,
                    warnings,
                    &mut wrapped_nullable_ptrs,
                )?;
                if let Some(rb_val) = op_obj.get_mut("requestBody") {
                    normalize_content_container(
                        rb_val,
                        &op_ptr.push("requestBody"),
                        is_v30,
                        external_refs,
                        warnings,
                        &mut wrapped_nullable_ptrs,
                    )?;
                }
                if let Some(resps) = op_obj.get_mut("responses").and_then(Value::as_object_mut) {
                    let resps_ptr = op_ptr.push("responses");
                    for (status, resp_val) in resps.iter_mut() {
                        if status.starts_with("x-") {
                            continue;
                        }
                        normalize_response_schemas(
                            resp_val,
                            &resps_ptr.push(status),
                            is_v30,
                            external_refs,
                            warnings,
                            &mut wrapped_nullable_ptrs,
                        )?;
                    }
                }
            }
        }
    }

    if !wrapped_nullable_ptrs.is_empty() {
        rewrite_refs_into_wrapped(doc, &wrapped_nullable_ptrs);
    }

    Ok(())
}

/// Rewrites local `$ref`s whose targets sit strictly inside a schema wrapped by OpenAPI 3.0
/// `nullable: true` (`{anyOf: [original, {type: "null"}]}`), inserting `/anyOf/0` after every
/// wrapped ancestor so deep pointers remain resolvable.
fn rewrite_refs_into_wrapped(node: &mut Value, wrapped: &BTreeSet<JsonPointer>) {
    match node {
        Value::Array(arr) => {
            for item in arr {
                rewrite_refs_into_wrapped(item, wrapped);
            }
        }
        Value::Object(obj) => {
            if let Some(ref_val) = obj.get_mut("$ref")
                && let Some(ref_str) = ref_val.as_str()
                && let Some(target_ptr) = parse_local_ref(ref_str)
                && let Some(rewritten) = remap_wrapped_pointer(&target_ptr, wrapped)
            {
                *ref_val = Value::String(format!("#{rewritten}"));
            }
            for (key, val) in obj.iter_mut() {
                if !LITERAL_DATA_KEYWORDS.contains(&key.as_str()) {
                    rewrite_refs_into_wrapped(val, wrapped);
                }
            }
        }
        _ => {}
    }
}

fn remap_wrapped_pointer(
    target: &JsonPointer,
    wrapped: &BTreeSet<JsonPointer>,
) -> Option<JsonPointer> {
    let tokens = target.tokens();
    let mut prefix = JsonPointer::root();
    let mut out_tokens = Vec::with_capacity(tokens.len());
    let mut changed = false;

    for (idx, token) in tokens.iter().enumerate() {
        prefix = prefix.push(token);
        out_tokens.push(token.clone());
        if idx + 1 < tokens.len() && wrapped.contains(&prefix) {
            out_tokens.push("anyOf".to_owned());
            out_tokens.push("0".to_owned());
            changed = true;
        }
    }

    changed.then(|| JsonPointer::from_tokens(out_tokens))
}

fn normalize_parameter_list(
    params_val: Option<&mut Value>,
    ptr: &JsonPointer,
    is_v30: bool,
    external_refs: ExternalRefPolicy,
    warnings: &mut Vec<SpecWarning>,
    wrapped_nullable_ptrs: &mut BTreeSet<JsonPointer>,
) -> Result<(), SpecError> {
    let Some(arr) = params_val.and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for (idx, param) in arr.iter_mut().enumerate() {
        let item_ptr = ptr.push_index(idx);
        if let Some(schema) = param.get_mut("schema") {
            normalize_schema_node(
                schema,
                &item_ptr.push("schema"),
                is_v30,
                external_refs,
                warnings,
                wrapped_nullable_ptrs,
            )?;
        }
        normalize_content_container(
            param,
            &item_ptr,
            is_v30,
            external_refs,
            warnings,
            wrapped_nullable_ptrs,
        )?;
    }
    Ok(())
}

fn normalize_response_schemas(
    resp_val: &mut Value,
    ptr: &JsonPointer,
    is_v30: bool,
    external_refs: ExternalRefPolicy,
    warnings: &mut Vec<SpecWarning>,
    wrapped_nullable_ptrs: &mut BTreeSet<JsonPointer>,
) -> Result<(), SpecError> {
    normalize_content_container(
        resp_val,
        ptr,
        is_v30,
        external_refs,
        warnings,
        wrapped_nullable_ptrs,
    )?;
    if let Some(headers) = resp_val.get_mut("headers").and_then(Value::as_object_mut) {
        let headers_ptr = ptr.push("headers");
        for (name, header_val) in headers.iter_mut() {
            if let Some(schema) = header_val.get_mut("schema") {
                normalize_schema_node(
                    schema,
                    &headers_ptr.push(name).push("schema"),
                    is_v30,
                    external_refs,
                    warnings,
                    wrapped_nullable_ptrs,
                )?;
            }
        }
    }
    Ok(())
}

fn normalize_content_container(
    container: &mut Value,
    ptr: &JsonPointer,
    is_v30: bool,
    external_refs: ExternalRefPolicy,
    warnings: &mut Vec<SpecWarning>,
    wrapped_nullable_ptrs: &mut BTreeSet<JsonPointer>,
) -> Result<(), SpecError> {
    let Some(content) = container.get_mut("content").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let content_ptr = ptr.push("content");
    for (media, media_val) in content.iter_mut() {
        if let Some(schema) = media_val.get_mut("schema") {
            normalize_schema_node(
                schema,
                &content_ptr.push(media).push("schema"),
                is_v30,
                external_refs,
                warnings,
                wrapped_nullable_ptrs,
            )?;
        }
    }
    Ok(())
}

fn normalize_schema_node(
    node: &mut Value,
    ptr: &JsonPointer,
    is_v30: bool,
    external_refs: ExternalRefPolicy,
    warnings: &mut Vec<SpecWarning>,
    wrapped_nullable_ptrs: &mut BTreeSet<JsonPointer>,
) -> Result<(), SpecError> {
    let Some(obj) = node.as_object_mut() else {
        return Ok(());
    };

    if let Some(ref_str) = obj
        .get("$ref")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        && !ref_str.starts_with('#')
    {
        return match external_refs {
            ExternalRefPolicy::Error => Err(SpecError::ExternalRef {
                reference: ref_str,
                pointer: ptr.to_string(),
                span: None,
            }),
            ExternalRefPolicy::Skip => {
                warnings.push(SpecWarning {
                        message: format!(
                            "external schema `$ref` `{ref_str}` replaced with Any schema per `--external-refs skip`"
                        ),
                        pointer: Some(ptr.clone()),
                        span: None,
                        is_warning_severity: true,
                    });
                *node = Value::Bool(true);
                Ok(())
            }
        };
    }

    if is_v30 && obj.contains_key("$ref") {
        let ref_val = obj.remove("$ref").unwrap_or(Value::Null);
        let nullable_true = obj.get("nullable").and_then(Value::as_bool) == Some(true);
        obj.clear();
        obj.insert("$ref".to_owned(), ref_val);
        if nullable_true {
            let original = std::mem::replace(node, Value::Null);
            *node = json!({
                "anyOf": [
                    original,
                    { "type": "null" }
                ]
            });
        }
        return Ok(());
    }

    if let Some(props) = obj.get_mut("properties").and_then(Value::as_object_mut) {
        let props_ptr = ptr.push("properties");
        for (prop_name, prop_schema) in props.iter_mut() {
            normalize_schema_node(
                prop_schema,
                &props_ptr.push(prop_name),
                is_v30,
                external_refs,
                warnings,
                wrapped_nullable_ptrs,
            )?;
        }
    }
    if let Some(pattern_props) = obj
        .get_mut("patternProperties")
        .and_then(Value::as_object_mut)
    {
        let pp_ptr = ptr.push("patternProperties");
        for (pat, pat_schema) in pattern_props.iter_mut() {
            normalize_schema_node(
                pat_schema,
                &pp_ptr.push(pat),
                is_v30,
                external_refs,
                warnings,
                wrapped_nullable_ptrs,
            )?;
        }
    }
    if let Some(dep_schemas) = obj
        .get_mut("dependentSchemas")
        .and_then(Value::as_object_mut)
    {
        let ds_ptr = ptr.push("dependentSchemas");
        for (name, dep_schema) in dep_schemas.iter_mut() {
            normalize_schema_node(
                dep_schema,
                &ds_ptr.push(name),
                is_v30,
                external_refs,
                warnings,
                wrapped_nullable_ptrs,
            )?;
        }
    }
    for defs_key in ["$defs", "definitions"] {
        if let Some(defs) = obj.get_mut(defs_key).and_then(Value::as_object_mut) {
            let defs_ptr = ptr.push(defs_key);
            for (name, def_schema) in defs.iter_mut() {
                normalize_schema_node(
                    def_schema,
                    &defs_ptr.push(name),
                    is_v30,
                    external_refs,
                    warnings,
                    wrapped_nullable_ptrs,
                )?;
            }
        }
    }

    for sub_key in [
        "items",
        "additionalProperties",
        "not",
        "if",
        "then",
        "else",
        "contains",
        "propertyNames",
        "unevaluatedProperties",
        "unevaluatedItems",
    ] {
        if let Some(sub_val) = obj.get_mut(sub_key) {
            normalize_schema_node(
                sub_val,
                &ptr.push(sub_key),
                is_v30,
                external_refs,
                warnings,
                wrapped_nullable_ptrs,
            )?;
        }
    }

    for arr_key in ["allOf", "oneOf", "anyOf", "prefixItems"] {
        if let Some(arr) = obj.get_mut(arr_key).and_then(Value::as_array_mut) {
            let arr_ptr = ptr.push(arr_key);
            for (idx, item) in arr.iter_mut().enumerate() {
                normalize_schema_node(
                    item,
                    &arr_ptr.push_index(idx),
                    is_v30,
                    external_refs,
                    warnings,
                    wrapped_nullable_ptrs,
                )?;
            }
        }
    }

    if !is_v30 {
        return Ok(());
    }

    // OpenAPI 3.0 defines these keywords as booleans; any other value is an invalid schema and
    // must not be dropped silently (P5).
    for keyword in ["exclusiveMaximum", "exclusiveMinimum", "nullable"] {
        if let Some(value) = obj.get(keyword)
            && !value.is_boolean()
        {
            return Err(SpecError::InvalidStructure {
                pointer: ptr.push(keyword).to_string(),
                message: format!("OpenAPI 3.0 `{keyword}` must be a boolean, found `{value}`"),
                span: None,
            });
        }
    }

    for (exclusive_key, bound_key) in [
        ("exclusiveMaximum", "maximum"),
        ("exclusiveMinimum", "minimum"),
    ] {
        if obj.remove(exclusive_key) == Some(Value::Bool(true))
            && let Some(bound) = obj.remove(bound_key)
        {
            obj.insert(exclusive_key.to_owned(), bound);
        }
    }

    if obj.remove("nullable") == Some(Value::Bool(true)) && apply_v30_nullable(node) {
        wrapped_nullable_ptrs.insert(ptr.clone());
    }

    Ok(())
}

/// Applies OpenAPI 3.0 `nullable: true` normalization, returning `true` when `node` was wrapped
/// inside `{"anyOf": [original, {"type": "null"}]}`.
fn apply_v30_nullable(node: &mut Value) -> bool {
    let Some(obj) = node.as_object_mut() else {
        return false;
    };

    // `type` and `enum` are independent constraints: when both exist, *both* must admit `null`,
    // otherwise `{type: string, enum: [a, b], nullable: true}` would still reject `null`.
    let mut handled = false;

    if let Some(enum_arr) = obj.get_mut("enum").and_then(Value::as_array_mut) {
        if !enum_arr.iter().any(Value::is_null) {
            enum_arr.push(Value::Null);
        }
        handled = true;
    }

    if let Some(type_val) = obj.get_mut("type") {
        match type_val {
            Value::String(t) if t != "null" => {
                let existing = t.clone();
                *type_val = Value::Array(vec![
                    Value::String(existing),
                    Value::String("null".to_owned()),
                ]);
            }
            Value::Array(arr) if !arr.iter().any(|v| v.as_str() == Some("null")) => {
                arr.push(Value::String("null".to_owned()));
            }
            _ => {}
        }
        handled = true;
    }

    if handled {
        return false;
    }

    let original = std::mem::replace(node, Value::Null);
    *node = json!({
        "anyOf": [
            original,
            { "type": "null" }
        ]
    });
    true
}

/// Builds `(request_doc, response_doc)` views from the normalized base document.
#[must_use]
pub fn build_directional_views(base: &Value) -> (Value, Value) {
    let mut request_doc = base.clone();
    let mut response_doc = base.clone();
    strip_directional_required(base, &mut request_doc, "readOnly");
    strip_directional_required(base, &mut response_doc, "writeOnly");
    (request_doc, response_doc)
}

fn strip_directional_required(root: &Value, node: &mut Value, flag_keyword: &str) {
    match node {
        Value::Array(arr) => {
            for item in arr {
                strip_directional_required(root, item, flag_keyword);
            }
        }
        Value::Object(_) => {
            let mut flagged = BTreeSet::new();
            collect_flagged_properties(
                root,
                node,
                flag_keyword,
                &mut flagged,
                &mut BTreeSet::new(),
            );
            if !flagged.is_empty()
                && let Some(rewritten) =
                    without_required(root, node, &flagged, &mut BTreeSet::new())
            {
                *node = rewritten;
            }

            if let Value::Object(obj) = node {
                for (key, val) in obj.iter_mut() {
                    if !LITERAL_DATA_KEYWORDS.contains(&key.as_str()) {
                        strip_directional_required(root, val, flag_keyword);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Collects the names of properties that the instance-level schema `schema` declares with
/// `flag_keyword: true`, through its own `properties`, its `$ref` target, and its `allOf`
/// branches (recursively), since all of them apply to the same instance.
fn collect_flagged_properties(
    root: &Value,
    schema: &Value,
    flag_keyword: &str,
    out: &mut BTreeSet<String>,
    seen: &mut BTreeSet<JsonPointer>,
) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (prop_name, prop_schema) in props {
            if is_flagged(root, prop_schema, flag_keyword) {
                out.insert(prop_name.clone());
            }
        }
    }
    if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
        for branch in all_of {
            collect_flagged_properties(root, branch, flag_keyword, out, seen);
        }
    }
    if let Some(ptr) = obj
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(parse_local_ref)
        && seen.insert(ptr.clone())
    {
        if let Some(target) = ptr.resolve(root) {
            collect_flagged_properties(root, target, flag_keyword, out, seen);
        }
        seen.remove(&ptr);
    }
}

/// Returns `true` if `flag_keyword: true` appears on `schema` itself or anywhere along its
/// `$ref` chain (e.g. the 3.1 form `{$ref: S, writeOnly: true}`).
fn is_flagged<'a>(root: &'a Value, mut schema: &'a Value, flag_keyword: &str) -> bool {
    let mut seen = BTreeSet::new();
    loop {
        if schema.get(flag_keyword).and_then(Value::as_bool) == Some(true) {
            return true;
        }
        let Some(ptr) = schema
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(parse_local_ref)
        else {
            return false;
        };
        if !seen.insert(ptr.clone()) {
            return false;
        }
        let Some(target) = ptr.resolve(root) else {
            return false;
        };
        schema = target;
    }
}

/// Returns a copy of `schema` in which `required` no longer lists any of `flagged`, following
/// `allOf` branches and `$ref` targets that apply to the same instance, or `None` when nothing
/// needs to change.
///
/// A referenced target that needs changes is inlined into this view only (`{$ref: X, ...}` is
/// equivalent to `{allOf: [X], ...}` in Draft 2020-12), so the shared definition keeps its
/// contract at every other usage point.
fn without_required(
    root: &Value,
    schema: &Value,
    flagged: &BTreeSet<String>,
    seen: &mut BTreeSet<JsonPointer>,
) -> Option<Value> {
    let obj = schema.as_object()?;
    let mut out = obj.clone();
    let mut changed = false;

    if let Some(required) = out.get_mut("required").and_then(Value::as_array_mut) {
        let before = required.len();
        required.retain(|v| v.as_str().is_none_or(|name| !flagged.contains(name)));
        changed |= required.len() != before;
    }

    if let Some(all_of) = out.get_mut("allOf").and_then(Value::as_array_mut) {
        for branch in all_of.iter_mut() {
            if let Some(rewritten) = without_required(root, branch, flagged, seen) {
                *branch = rewritten;
                changed = true;
            }
        }
    }

    let all_of_is_array_or_absent = out.get("allOf").is_none_or(Value::is_array);
    if all_of_is_array_or_absent
        && let Some(ptr) = obj
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(parse_local_ref)
        && seen.insert(ptr.clone())
    {
        let rewritten_target = ptr
            .resolve(root)
            .and_then(|target| without_required(root, target, flagged, seen));
        seen.remove(&ptr);
        if let Some(target) = rewritten_target {
            out.remove("$ref");
            if out.is_empty() {
                // A pure alias is replaced by the filtered copy itself.
                return Some(target);
            }
            if let Some(all_of) = out
                .entry("allOf")
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
            {
                all_of.push(target);
            }
            changed = true;
        }
    }

    changed.then_some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn normalizes_openapi_3_0_nullable_and_exclusive_bounds() {
        let mut doc = json!({
            "openapi": "3.0.3",
            "info": { "title": "Test", "version": "1.0" },
            "components": {
                "schemas": {
                    "Pet": {
                        "type": "object",
                        "properties": {
                            "nickname": { "type": "string", "nullable": true },
                            "status": { "type": "string", "enum": ["active", "inactive"], "nullable": true },
                            "age": { "type": "integer", "minimum": 0, "exclusiveMinimum": true },
                            "owner": { "$ref": "#/components/schemas/Owner", "nullable": true, "description": "ignored sibling" }
                        }
                    },
                    "Owner": { "type": "object" }
                }
            }
        });

        let mut warnings = Vec::new();
        normalize_openapi_document(
            &mut doc,
            OasVersion::V30 { patch: 3 },
            ExternalRefPolicy::Error,
            &mut warnings,
        )
        .expect("normalization succeeds");

        let pet_props = &doc["components"]["schemas"]["Pet"]["properties"];
        assert_eq!(pet_props["nickname"], json!({ "type": ["string", "null"] }));
        assert_eq!(
            pet_props["status"],
            json!({ "type": ["string", "null"], "enum": ["active", "inactive", null] })
        );
        assert_eq!(
            pet_props["age"],
            json!({ "type": "integer", "exclusiveMinimum": 0 })
        );
        assert_eq!(
            pet_props["owner"],
            json!({
                "anyOf": [
                    { "$ref": "#/components/schemas/Owner" },
                    { "type": "null" }
                ]
            })
        );
    }

    #[test]
    fn rejects_non_boolean_v30_keywords() {
        for (keyword, value) in [
            ("exclusiveMinimum", json!("oops")),
            ("exclusiveMaximum", json!(5)),
            ("nullable", json!("yes")),
        ] {
            let mut doc = json!({
                "openapi": "3.0.3",
                "components": {
                    "schemas": {
                        "N": { "type": "number", "minimum": 0, "maximum": 9, keyword: value }
                    }
                }
            });
            let err = normalize_openapi_document(
                &mut doc,
                OasVersion::V30 { patch: 3 },
                ExternalRefPolicy::Error,
                &mut Vec::new(),
            )
            .unwrap_err();
            assert!(
                matches!(
                    &err,
                    SpecError::InvalidStructure { pointer, .. }
                        if *pointer == format!("/components/schemas/N/{keyword}")
                ),
                "{keyword}: {err:?}"
            );
        }

        // `false` is valid and simply removed.
        let mut doc = json!({
            "openapi": "3.0.3",
            "components": {
                "schemas": {
                    "N": { "type": "number", "minimum": 0, "exclusiveMinimum": false, "nullable": false }
                }
            }
        });
        normalize_openapi_document(
            &mut doc,
            OasVersion::V30 { patch: 3 },
            ExternalRefPolicy::Error,
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(
            doc["components"]["schemas"]["N"],
            json!({ "type": "number", "minimum": 0 })
        );
    }

    #[test]
    fn v30_nullable_wrap_preserves_deep_refs() {
        let mut doc = json!({
            "openapi": "3.0.3",
            "info": { "title": "Test", "version": "1.0" },
            "components": {
                "schemas": {
                    "Container": {
                        "nullable": true,
                        "properties": {
                            "child": { "type": "string" }
                        }
                    },
                    "DirectRef": {
                        "$ref": "#/components/schemas/Container"
                    },
                    "DeepRef": {
                        "$ref": "#/components/schemas/Container/properties/child"
                    }
                }
            }
        });

        let mut warnings = Vec::new();
        normalize_openapi_document(
            &mut doc,
            OasVersion::V30 { patch: 3 },
            ExternalRefPolicy::Error,
            &mut warnings,
        )
        .expect("normalization succeeds");

        assert_eq!(
            doc["components"]["schemas"]["DirectRef"]["$ref"],
            json!("#/components/schemas/Container")
        );
        let rewritten = doc["components"]["schemas"]["DeepRef"]["$ref"]
            .as_str()
            .expect("deep ref string");
        assert_eq!(
            rewritten,
            "#/components/schemas/Container/anyOf/0/properties/child"
        );
        let target_ptr = parse_local_ref(rewritten).expect("valid local ref");
        assert_eq!(target_ptr.resolve(&doc), Some(&json!({ "type": "string" })));
    }

    #[test]
    fn builds_directional_views_for_readonly_and_writeonly() {
        let doc = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "User": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["id", "email", "password"],
                        "properties": {
                            "id": { "type": "integer", "readOnly": true },
                            "email": { "type": "string" },
                            "password": { "type": "string", "writeOnly": true }
                        }
                    }
                }
            }
        });

        let (req_doc, res_doc) = build_directional_views(&doc);
        let req_user = &req_doc["components"]["schemas"]["User"];
        let res_user = &res_doc["components"]["schemas"]["User"];

        assert_eq!(req_user["required"], json!(["email", "password"]));
        assert!(req_user["properties"].get("id").is_some());

        assert_eq!(res_user["required"], json!(["id", "email"]));
        assert!(res_user["properties"].get("password").is_some());
    }

    #[test]
    fn directional_views_do_not_mutate_const_values() {
        let literal = json!({
            "required": ["id", "secret"],
            "properties": {
                "id": { "type": "integer", "readOnly": true },
                "secret": { "type": "string", "writeOnly": true }
            }
        });
        let doc = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "Meta": {
                        "type": "object",
                        "const": literal.clone()
                    }
                }
            }
        });

        let (req_doc, res_doc) = build_directional_views(&doc);
        assert_eq!(req_doc["components"]["schemas"]["Meta"]["const"], literal);
        assert_eq!(res_doc["components"]["schemas"]["Meta"]["const"], literal);
    }

    #[test]
    fn directional_views_inline_referenced_required_per_usage_point() {
        let doc = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "R": { "required": ["secret", "name"] },
                    "Out": {
                        "type": "object",
                        "properties": { "secret": { "type": "string", "writeOnly": true } },
                        "allOf": [ { "$ref": "#/components/schemas/R" } ]
                    }
                }
            }
        });

        let (req_doc, res_doc) = build_directional_views(&doc);
        let res_out = &res_doc["components"]["schemas"]["Out"];
        assert_eq!(res_out["allOf"], json!([{ "required": ["name"] }]));
        assert!(res_out["properties"].get("secret").is_some());
        // The shared definition and the request view are untouched.
        assert_eq!(
            res_doc["components"]["schemas"]["R"]["required"],
            json!(["secret", "name"])
        );
        assert_eq!(
            req_doc["components"]["schemas"]["Out"]["allOf"],
            json!([{ "$ref": "#/components/schemas/R" }])
        );
    }

    #[test]
    fn directional_views_honor_annotations_beside_refs() {
        let doc = json!({
            "openapi": "3.1.0",
            "components": {
                "schemas": {
                    "S": { "type": "string" },
                    "Base": { "required": ["secret"] },
                    "Out": {
                        "type": "object",
                        "required": ["secret"],
                        "properties": {
                            "secret": { "$ref": "#/components/schemas/S", "writeOnly": true }
                        }
                    },
                    "Sibling": {
                        "$ref": "#/components/schemas/Base",
                        "properties": {
                            "secret": { "$ref": "#/components/schemas/S", "writeOnly": true }
                        }
                    }
                }
            }
        });

        let (_, res_doc) = build_directional_views(&doc);
        let schemas = &res_doc["components"]["schemas"];
        assert_eq!(schemas["Out"]["required"], json!([]));
        assert!(schemas["Sibling"].get("$ref").is_none());
        assert_eq!(schemas["Sibling"]["allOf"], json!([{ "required": [] }]));
        assert_eq!(schemas["Base"]["required"], json!(["secret"]));
    }
}
