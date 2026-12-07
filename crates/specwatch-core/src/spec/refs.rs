//! Canonicalization of schema `$ref`s to document-root JSON Pointer fragments.
//!
//! JSON Schema 2020-12 resolves a `$ref` against the base URI of the schema resource it
//! appears in (`$id`), and a fragment is either a percent-encoded JSON Pointer or a plain-name
//! `$anchor`. The `SchemaArena`, the directional views, and the `jsonschema` registry must all
//! reach the same target, so every schema `$ref` that resolves inside this document is rewritten
//! to a root-relative fragment (`#/components/...`) once, before normalization. Embedded `$id`
//! and `$anchor` keywords are then removed so the document stays a single resource and the
//! rewritten fragments keep their meaning. Nothing is fetched: references that do not resolve
//! inside the document are left untouched for the external-reference policy to handle.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::error::SpecWarning;
use crate::pointer::JsonPointer;

/// Synthetic base URI of the OpenAPI document, used to resolve relative `$id`s and `$ref`s.
const DOCUMENT_BASE_URI: &str = "specwatch:///openapi.json";

/// Keywords whose value is a single subschema.
const SINGLE_SUBSCHEMA_KEYWORDS: [&str; 12] = [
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
    "additionalItems",
    "contentSchema",
];

/// Keywords whose value maps names to subschemas.
const MAP_SUBSCHEMA_KEYWORDS: [&str; 5] = [
    "properties",
    "patternProperties",
    "dependentSchemas",
    "$defs",
    "definitions",
];

/// Keywords whose value is an array of subschemas.
const ARRAY_SUBSCHEMA_KEYWORDS: [&str; 4] = ["allOf", "oneOf", "anyOf", "prefixItems"];

/// Schema resources (`$id`) and plain-name anchors (`$anchor`, `$dynamicAnchor`) found in the
/// document, keyed by absolute URI without fragment.
#[derive(Debug, Default)]
struct ResourceIndex {
    resources: BTreeMap<String, JsonPointer>,
    anchors: BTreeMap<(String, String), JsonPointer>,
}

#[derive(Debug, Default)]
struct RewriteStats {
    stripped_ids: usize,
    dynamic_refs: usize,
}

/// Rewrites every schema `$ref` that resolves inside `doc` to a document-root JSON Pointer
/// fragment and removes embedded `$id` / `$anchor` keywords.
pub fn canonicalize_schema_refs(doc: &mut Value, warnings: &mut Vec<SpecWarning>) {
    let roots = schema_root_pointers(doc);

    let mut index = ResourceIndex::default();
    index
        .resources
        .insert(DOCUMENT_BASE_URI.to_owned(), JsonPointer::root());
    for root in &roots {
        if let Some(schema) = root.resolve(doc) {
            index_schema(schema, root, DOCUMENT_BASE_URI, &mut index);
        }
    }

    let mut stats = RewriteStats::default();
    for root in &roots {
        if let Some(schema) = root.resolve_mut(doc) {
            rewrite_schema(schema, DOCUMENT_BASE_URI, &index, &mut stats);
        }
    }

    if stats.stripped_ids > 0 && stats.dynamic_refs > 0 {
        warnings.push(SpecWarning {
            message: "`$dynamicRef` is evaluated after embedded `$id` resources are merged into \
                      the document; dynamic scope across those resources is not modeled"
                .to_owned(),
            pointer: None,
            span: None,
            is_warning_severity: true,
        });
    }
}

/// Returns the pointers of every schema location the loader understands (component schemas and
/// the schemas of parameters, headers, media types, request bodies and responses).
fn schema_root_pointers(doc: &Value) -> Vec<JsonPointer> {
    fn push_content(container: &Value, ptr: &JsonPointer, out: &mut Vec<JsonPointer>) {
        if let Some(content) = container.get("content").and_then(Value::as_object) {
            for (media, media_val) in content {
                if media_val.get("schema").is_some() {
                    out.push(ptr.push("content").push(media).push("schema"));
                }
            }
        }
    }
    fn push_schema_holder(holder: &Value, ptr: &JsonPointer, out: &mut Vec<JsonPointer>) {
        if holder.get("schema").is_some() {
            out.push(ptr.push("schema"));
        }
        push_content(holder, ptr, out);
    }
    fn push_response(resp: &Value, ptr: &JsonPointer, out: &mut Vec<JsonPointer>) {
        push_content(resp, ptr, out);
        if let Some(headers) = resp.get("headers").and_then(Value::as_object) {
            let headers_ptr = ptr.push("headers");
            for (name, header) in headers {
                push_schema_holder(header, &headers_ptr.push(name), out);
            }
        }
    }
    fn push_parameters(params: Option<&Value>, ptr: &JsonPointer, out: &mut Vec<JsonPointer>) {
        if let Some(params) = params.and_then(Value::as_array) {
            for (idx, param) in params.iter().enumerate() {
                push_schema_holder(param, &ptr.push_index(idx), out);
            }
        }
    }

    let mut out = Vec::new();
    if let Some(components) = doc.get("components").and_then(Value::as_object) {
        let comp_ptr = JsonPointer::root().push("components");
        if let Some(schemas) = components.get("schemas").and_then(Value::as_object) {
            let schemas_ptr = comp_ptr.push("schemas");
            out.extend(schemas.keys().map(|name| schemas_ptr.push(name)));
        }
        for section in ["parameters", "headers", "requestBodies", "responses"] {
            let Some(entries) = components.get(section).and_then(Value::as_object) else {
                continue;
            };
            let section_ptr = comp_ptr.push(section);
            for (name, entry) in entries {
                let entry_ptr = section_ptr.push(name);
                match section {
                    "responses" => push_response(entry, &entry_ptr, &mut out),
                    "requestBodies" => push_content(entry, &entry_ptr, &mut out),
                    _ => push_schema_holder(entry, &entry_ptr, &mut out),
                }
            }
        }
    }
    if let Some(paths) = doc.get("paths").and_then(Value::as_object) {
        let paths_ptr = JsonPointer::root().push("paths");
        for (raw_path, path_item) in paths {
            if raw_path.starts_with("x-") || !path_item.is_object() {
                continue;
            }
            let path_ptr = paths_ptr.push(raw_path);
            push_parameters(
                path_item.get("parameters"),
                &path_ptr.push("parameters"),
                &mut out,
            );
            for method in [
                "get", "put", "post", "delete", "options", "head", "patch", "trace",
            ] {
                let Some(op) = path_item.get(method).filter(|op| op.is_object()) else {
                    continue;
                };
                let op_ptr = path_ptr.push(method);
                push_parameters(op.get("parameters"), &op_ptr.push("parameters"), &mut out);
                if let Some(rb) = op.get("requestBody") {
                    push_content(rb, &op_ptr.push("requestBody"), &mut out);
                }
                if let Some(responses) = op.get("responses").and_then(Value::as_object) {
                    let responses_ptr = op_ptr.push("responses");
                    for (status, resp) in responses {
                        if !status.starts_with("x-") {
                            push_response(resp, &responses_ptr.push(status), &mut out);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Calls `visit` with each direct subschema of `obj` and its pointer token path.
fn for_each_subschema<'a>(
    obj: &'a Map<String, Value>,
    mut visit: impl FnMut(Vec<String>, &'a Value),
) {
    for keyword in SINGLE_SUBSCHEMA_KEYWORDS {
        if let Some(sub) = obj.get(keyword) {
            visit(vec![keyword.to_owned()], sub);
        }
    }
    for keyword in MAP_SUBSCHEMA_KEYWORDS {
        if let Some(map) = obj.get(keyword).and_then(Value::as_object) {
            for (name, sub) in map {
                visit(vec![keyword.to_owned(), name.clone()], sub);
            }
        }
    }
    for keyword in ARRAY_SUBSCHEMA_KEYWORDS {
        if let Some(arr) = obj.get(keyword).and_then(Value::as_array) {
            for (idx, sub) in arr.iter().enumerate() {
                visit(vec![keyword.to_owned(), idx.to_string()], sub);
            }
        }
    }
}

fn subschema_mut<'a>(obj: &'a mut Map<String, Value>, path: &[String]) -> Option<&'a mut Value> {
    let (first, rest) = path.split_first()?;
    let mut current = obj.get_mut(first)?;
    for token in rest {
        current = match current {
            Value::Object(map) => map.get_mut(token)?,
            Value::Array(arr) => arr.get_mut(token.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

/// Returns the base URI in effect inside `obj`, honoring its own `$id`.
fn scoped_base(obj: &Map<String, Value>, base: &str) -> String {
    obj.get("$id")
        .and_then(Value::as_str)
        .and_then(|id| resolve_uri(base, id))
        .map_or_else(|| base.to_owned(), |uri| split_fragment(&uri).0.to_owned())
}

fn index_schema(schema: &Value, ptr: &JsonPointer, base: &str, index: &mut ResourceIndex) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    let base = scoped_base(obj, base);
    if obj.get("$id").and_then(Value::as_str).is_some() {
        index
            .resources
            .entry(base.clone())
            .or_insert_with(|| ptr.clone());
    }
    for keyword in ["$anchor", "$dynamicAnchor"] {
        if let Some(name) = obj.get(keyword).and_then(Value::as_str) {
            index
                .anchors
                .entry((base.clone(), name.to_owned()))
                .or_insert_with(|| ptr.clone());
        }
    }
    for_each_subschema(obj, |tokens, sub| {
        let mut child = ptr.clone();
        for token in tokens {
            child = child.push(token);
        }
        index_schema(sub, &child, &base, index);
    });
}

fn rewrite_schema(schema: &mut Value, base: &str, index: &ResourceIndex, stats: &mut RewriteStats) {
    let Some(obj) = schema.as_object_mut() else {
        return;
    };
    let base = scoped_base(obj, base);

    if let Some(target) = obj
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| resolve_schema_ref(&base, reference, index))
    {
        obj.insert("$ref".to_owned(), Value::String(target.to_uri_fragment()));
    }
    if obj.contains_key("$dynamicRef") {
        stats.dynamic_refs += 1;
    }

    let mut child_paths = Vec::new();
    for_each_subschema(obj, |tokens, _| child_paths.push(tokens));
    for path in child_paths {
        if let Some(sub) = subschema_mut(obj, &path) {
            rewrite_schema(sub, &base, index, stats);
        }
    }

    // Every reference into this resource or anchor is now a root-relative pointer.
    if obj.remove("$id").is_some() {
        stats.stripped_ids += 1;
    }
    obj.remove("$anchor");
}

/// Resolves `reference` (found where `base` is in effect) to a document-root pointer, or `None`
/// when it does not identify a location inside this document.
fn resolve_schema_ref(base: &str, reference: &str, index: &ResourceIndex) -> Option<JsonPointer> {
    let absolute = resolve_uri(base, reference)?;
    let (resource_uri, fragment) = split_fragment(&absolute);
    let resource = index.resources.get(resource_uri)?;
    let fragment = percent_encoding::percent_decode_str(fragment.unwrap_or(""))
        .decode_utf8()
        .ok()?;
    if fragment.is_empty() {
        return Some(resource.clone());
    }
    if fragment.starts_with('/') {
        let relative: JsonPointer = fragment.parse().ok()?;
        let mut target = resource.clone();
        for token in relative.tokens() {
            target = target.push(token.clone());
        }
        return Some(target);
    }
    index
        .anchors
        .get(&(resource_uri.to_owned(), fragment.into_owned()))
        .cloned()
}

fn split_fragment(uri: &str) -> (&str, Option<&str>) {
    match uri.split_once('#') {
        Some((head, fragment)) => (head, Some(fragment)),
        None => (uri, None),
    }
}

fn scheme_len(reference: &str) -> Option<usize> {
    let colon = reference.find(':')?;
    let scheme = &reference[..colon];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then_some(colon)
}

/// Resolves a URI reference against an absolute base URI (RFC 3986 §5.2, without query
/// handling subtleties). Returns `None` when a relative reference cannot be resolved against a
/// non-hierarchical base such as `urn:...`.
fn resolve_uri(base: &str, reference: &str) -> Option<String> {
    if scheme_len(reference).is_some() {
        return Some(reference.to_owned());
    }
    let (base_no_fragment, _) = split_fragment(base);
    if reference.is_empty() || reference.starts_with('#') {
        return Some(format!("{base_no_fragment}{reference}"));
    }

    let scheme_end = scheme_len(base_no_fragment)?;
    let scheme = &base_no_fragment[..scheme_end];
    let rest = &base_no_fragment[scheme_end + 1..];
    let (authority, base_path) = match rest.strip_prefix("//") {
        Some(after) => {
            let end = after.find('/').unwrap_or(after.len());
            (Some(&after[..end]), &after[end..])
        }
        None if rest.starts_with('/') => (None, rest),
        // Opaque bases (e.g. `urn:...`) cannot anchor relative references.
        None => return None,
    };
    let base_path = base_path.split('?').next().unwrap_or(base_path);
    let prefix =
        authority.map_or_else(|| format!("{scheme}:"), |auth| format!("{scheme}://{auth}"));

    if let Some(network) = reference.strip_prefix("//") {
        return Some(format!("{scheme}://{network}"));
    }
    let (ref_path, suffix) = match reference.find(['?', '#']) {
        Some(pos) => (&reference[..pos], &reference[pos..]),
        None => (reference, ""),
    };
    let merged = if ref_path.starts_with('/') {
        ref_path.to_owned()
    } else if ref_path.is_empty() {
        base_path.to_owned()
    } else {
        let dir = base_path.rfind('/').map_or("/", |pos| &base_path[..=pos]);
        format!("{dir}{ref_path}")
    };
    Some(format!("{prefix}{}{suffix}", remove_dot_segments(&merged)))
}

/// RFC 3986 §5.2.4.
fn remove_dot_segments(path: &str) -> String {
    let mut output: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    let last = segments.len().saturating_sub(1);
    for (idx, segment) in segments.iter().enumerate() {
        match *segment {
            "." => {
                if idx == last {
                    output.push("");
                }
            }
            ".." => {
                if output.len() > 1 {
                    output.pop();
                }
                if idx == last {
                    output.push("");
                }
            }
            other => output.push(other),
        }
    }
    output.join("/")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn canonicalize(mut doc: Value) -> Value {
        let mut warnings = Vec::new();
        canonicalize_schema_refs(&mut doc, &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        doc
    }

    #[test]
    fn resolves_uri_references() {
        assert_eq!(
            resolve_uri(DOCUMENT_BASE_URI, "#/a").as_deref(),
            Some("specwatch:///openapi.json#/a")
        );
        assert_eq!(
            resolve_uri(DOCUMENT_BASE_URI, "schemas/pet.json").as_deref(),
            Some("specwatch:///schemas/pet.json")
        );
        assert_eq!(
            resolve_uri("https://example.com/a/b/c.json", "../d.json#x").as_deref(),
            Some("https://example.com/a/d.json#x")
        );
        assert_eq!(
            resolve_uri("https://example.com/a/b", "/root#/p").as_deref(),
            Some("https://example.com/root#/p")
        );
        assert_eq!(
            resolve_uri("urn:test:sub", "#/$defs/A").as_deref(),
            Some("urn:test:sub#/$defs/A")
        );
        assert_eq!(resolve_uri("urn:test:sub", "other.json"), None);
    }

    #[test]
    fn rewrites_percent_encoded_anchor_and_embedded_resource_refs() {
        let doc = canonicalize(json!({
            "components": {
                "schemas": {
                    "A": { "$anchor": "a", "type": "integer" },
                    "Encoded": { "$ref": "#%2Fcomponents%2Fschemas%2FA" },
                    "Anchored": { "$ref": "#a" },
                    "Sub": {
                        "$id": "urn:test:sub",
                        "$ref": "#/$defs/B",
                        "$defs": {
                            "B": { "$anchor": "b", "type": "string" },
                            "C": { "$ref": "#b" }
                        }
                    },
                    "ById": { "$ref": "urn:test:sub#/$defs/B" },
                    "External": { "$ref": "./other.yaml#/X" },
                    "Missing": { "$ref": "#/components/schemas/Nope" },
                    "Prop": { "properties": { "$id": { "$ref": "#a" } } }
                }
            }
        }));
        let schemas = &doc["components"]["schemas"];
        assert_eq!(schemas["Encoded"]["$ref"], json!("#/components/schemas/A"));
        assert_eq!(schemas["Anchored"]["$ref"], json!("#/components/schemas/A"));
        assert_eq!(
            schemas["Sub"]["$ref"],
            json!("#/components/schemas/Sub/$defs/B")
        );
        assert_eq!(
            schemas["Sub"]["$defs"]["C"]["$ref"],
            json!("#/components/schemas/Sub/$defs/B")
        );
        assert_eq!(
            schemas["ById"]["$ref"],
            json!("#/components/schemas/Sub/$defs/B")
        );
        assert!(schemas["Sub"].get("$id").is_none());
        assert!(schemas["A"].get("$anchor").is_none());
        // Unresolvable references are left for the later stages to report.
        assert_eq!(schemas["External"]["$ref"], json!("./other.yaml#/X"));
        assert_eq!(
            schemas["Missing"]["$ref"],
            json!("#/components/schemas/Nope")
        );
        // A property *named* `$id` is not a keyword.
        assert_eq!(
            schemas["Prop"]["properties"]["$id"]["$ref"],
            json!("#/components/schemas/A")
        );
    }
}
