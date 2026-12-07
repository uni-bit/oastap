//! Instance-driven `readOnly` / `writeOnly` annotation walker (`docs/algorithms.md` §3.3).
//!
//! Descends strictly along the finite tree of `instance: &Value` so recursive schemas
//! (`Node -> children -> Node`) are guaranteed to terminate.

use std::collections::BTreeSet;

use serde_json::Value;

use super::arena::{AdditionalProperties, SchemaArena, SchemaId};
use super::locate::resolve_discriminator_variant;
use crate::pointer::JsonPointer;

/// Annotation direction checked against an observed payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationKind {
    /// Flag `readOnly: true` properties sent in a request body (`SW-REQ-READONLY-SENT`).
    ReadOnly,
    /// Flag `writeOnly: true` properties returned in a response body (`SW-RES-WRITEONLY-RETURNED`).
    WriteOnly,
}

/// Detected occurrence of a `readOnly` or `writeOnly` property in an HTTP payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationHit {
    pub instance_pointer: JsonPointer,
    pub spec_pointer: JsonPointer,
    pub property_name: String,
}

/// Decides whether the `oneOf` / `anyOf` branch schema validates the given instance node.
pub type BranchMatcher<'a> = dyn Fn(SchemaId, &Value) -> bool + 'a;

/// Walks `instance` alongside `arena` starting from `root_schema` and returns all occurrences of
/// properties annotated with `kind` in deterministic order.
///
/// Without a discriminator, a `oneOf` / `anyOf` branch contributes annotations only when
/// `branch_matches` reports that the branch validates the instance node; a branch that merely
/// accepts the instance's JSON type is not enough.
#[must_use]
pub fn find_annotated_properties(
    arena: &SchemaArena,
    root_schema: SchemaId,
    instance: &Value,
    kind: AnnotationKind,
    branch_matches: &BranchMatcher<'_>,
) -> Vec<AnnotationHit> {
    let mut hits = Vec::new();
    let mut seen_instance_ptrs = BTreeSet::new();
    let ctx = WalkContext {
        arena,
        kind,
        branch_matches,
    };
    walk_instance(
        &ctx,
        root_schema,
        instance,
        &JsonPointer::root(),
        &mut seen_instance_ptrs,
        &mut hits,
    );
    hits
}

struct WalkContext<'a, 'b> {
    arena: &'a SchemaArena,
    kind: AnnotationKind,
    branch_matches: &'a BranchMatcher<'b>,
}

fn walk_instance(
    ctx: &WalkContext<'_, '_>,
    schema_id: SchemaId,
    instance: &Value,
    instance_ptr: &JsonPointer,
    seen_instance_ptrs: &mut BTreeSet<JsonPointer>,
    hits: &mut Vec<AnnotationHit>,
) {
    let (arena, kind) = (ctx.arena, ctx.kind);
    let active_schemas = expand_active_schemas(arena, schema_id, instance, ctx.branch_matches);

    match instance {
        Value::Object(map) => {
            for (prop_name, prop_val) in map {
                let child_inst_ptr = instance_ptr.push(prop_name);
                let mut matched_prop_schemas = Vec::new();

                for &active_id in &active_schemas {
                    let active_node = arena.get(active_id);
                    if let Some(&prop_schema_id) = active_node.properties.get(prop_name) {
                        if is_flagged(arena, prop_schema_id, kind)
                            && seen_instance_ptrs.insert(child_inst_ptr.clone())
                        {
                            hits.push(AnnotationHit {
                                instance_pointer: child_inst_ptr.clone(),
                                spec_pointer: arena.get(prop_schema_id).pointer.clone(),
                                property_name: prop_name.clone(),
                            });
                        }
                        matched_prop_schemas.push(prop_schema_id);
                    } else if let AdditionalProperties::Schema(add_id) =
                        active_node.additional_properties
                    {
                        matched_prop_schemas.push(add_id);
                    }
                }

                for prop_schema_id in matched_prop_schemas {
                    walk_instance(
                        ctx,
                        prop_schema_id,
                        prop_val,
                        &child_inst_ptr,
                        seen_instance_ptrs,
                        hits,
                    );
                }
            }
        }
        Value::Array(arr) => {
            for (idx, elem) in arr.iter().enumerate() {
                let child_inst_ptr = instance_ptr.push_index(idx);
                let mut item_schemas = Vec::new();
                for &active_id in &active_schemas {
                    let active_node = arena.get(active_id);
                    if let Some(&prefix_id) = active_node.prefix_items.get(idx) {
                        item_schemas.push(prefix_id);
                    } else if let Some(items_id) = active_node.items {
                        item_schemas.push(items_id);
                    }
                }
                for item_schema_id in item_schemas {
                    walk_instance(
                        ctx,
                        item_schema_id,
                        elem,
                        &child_inst_ptr,
                        seen_instance_ptrs,
                        hits,
                    );
                }
            }
        }
        _ => {}
    }
}

/// Returns `true` if the annotation appears on the property schema itself or on any schema
/// along its `$ref` chain (matching the directional views in `spec::normalize`).
fn is_flagged(arena: &SchemaArena, schema_id: SchemaId, kind: AnnotationKind) -> bool {
    let mut id = schema_id;
    for _ in 0..=arena.len() {
        let node = arena.get(id);
        let flagged = match kind {
            AnnotationKind::ReadOnly => node.read_only,
            AnnotationKind::WriteOnly => node.write_only,
        };
        if flagged {
            return true;
        }
        match node.ref_target {
            Some(target) => id = target,
            None => return false,
        }
    }
    false
}

/// Expands `$ref`, `allOf`, and discriminator-selected `oneOf`/`anyOf` branches at the current
/// instance node without ever revisiting the same `SchemaId` at the same instance depth.
fn expand_active_schemas(
    arena: &SchemaArena,
    root_id: SchemaId,
    instance: &Value,
    branch_matches: &BranchMatcher<'_>,
) -> Vec<SchemaId> {
    let mut visited = BTreeSet::new();
    let mut ordered = Vec::new();
    let mut stack = vec![root_id];

    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        ordered.push(id);
        let node = arena.get(id);

        if let Some(ref_id) = node.ref_target {
            stack.push(ref_id);
        }
        for &branch_id in node.all_of.iter().rev() {
            stack.push(branch_id);
        }

        if let Some(disc_id) = resolve_discriminator_variant(arena, node, Some(instance)) {
            stack.push(disc_id);
        } else {
            for &branch_id in node.one_of.iter().chain(node.any_of.iter()).rev() {
                // The JSON type check is only a cheap pre-filter; the branch must validate.
                let target = arena.get(arena.deref_pure(branch_id));
                if branch_plausibly_matches(target, instance) && branch_matches(branch_id, instance)
                {
                    stack.push(branch_id);
                }
            }
        }
    }

    ordered
}

fn branch_plausibly_matches(node: &super::arena::SchemaNode, instance: &Value) -> bool {
    if node.types.is_empty() {
        return true;
    }
    let inst_type = match instance {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                return node.types.iter().any(|t| t == "integer" || t == "number");
            }
            "number"
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    node.types.iter().any(|t| t == inst_type)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::source::SpanIndex;

    #[test]
    fn detects_readonly_and_writeonly_in_recursive_schemas() {
        let doc = json!({
            "components": {
                "schemas": {
                    "Node": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "integer", "readOnly": true },
                            "secret": { "type": "string", "writeOnly": true },
                            "children": {
                                "type": "array",
                                "items": { "$ref": "#/components/schemas/Node" }
                            }
                        }
                    }
                }
            }
        });

        let root_ptr: JsonPointer = "/components/schemas/Node".parse().unwrap();
        let arena =
            SchemaArena::build(&doc, std::slice::from_ref(&root_ptr), &SpanIndex::new()).unwrap();
        let root_id = arena.id_for_pointer(&root_ptr).unwrap();

        let payload = json!({
            "id": 1,
            "children": [
                { "id": 2, "secret": "leaked" }
            ]
        });

        let ro_hits = find_annotated_properties(
            &arena,
            root_id,
            &payload,
            AnnotationKind::ReadOnly,
            &|_, _| true,
        );
        assert_eq!(ro_hits.len(), 2);
        assert_eq!(ro_hits[0].instance_pointer.to_string(), "/id");
        assert_eq!(ro_hits[1].instance_pointer.to_string(), "/children/0/id");

        let wo_hits = find_annotated_properties(
            &arena,
            root_id,
            &payload,
            AnnotationKind::WriteOnly,
            &|_, _| true,
        );
        assert_eq!(wo_hits.len(), 1);
        assert_eq!(
            wo_hits[0].instance_pointer.to_string(),
            "/children/0/secret"
        );
        assert_eq!(
            wo_hits[0].spec_pointer.to_string(),
            "/components/schemas/Node/properties/secret"
        );
    }
}
