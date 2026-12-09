//! Reverse lookup from a JSON `instance_pointer` to the most specific OpenAPI `spec_pointer`.
//!
//! Strictly descends along the finite token list of `instance_pointer` so termination is
//! guaranteed even on recursive schemas (`docs/algorithms.md` §3.3).

use serde_json::Value;

use super::arena::{AdditionalProperties, SchemaArena, SchemaId};
use crate::pointer::{JsonPointer, is_non_negative_integer_token};

/// Resolves the most specific schema [`JsonPointer`] corresponding to `instance_pointer`
/// within `instance`, starting from `root_schema`.
#[must_use]
pub fn locate_spec_pointer(
    arena: &SchemaArena,
    root_schema: SchemaId,
    instance: &Value,
    instance_pointer: &JsonPointer,
) -> JsonPointer {
    let mut current_schema = arena.deref_pure(root_schema);
    let mut current_value = Some(instance);

    for token in instance_pointer.tokens() {
        let Some(next_schema) = step_schema(arena, current_schema, current_value, token) else {
            break;
        };
        current_schema = arena.deref_pure(next_schema);
        current_value = current_value.and_then(|v| step_value(v, token));
    }

    arena.get(current_schema).pointer.clone()
}

fn step_value<'a>(val: &'a Value, token: &str) -> Option<&'a Value> {
    match val {
        Value::Object(map) => map.get(token),
        Value::Array(arr) => {
            if !is_non_negative_integer_token(token) {
                return None;
            }
            let idx: usize = token.parse().ok()?;
            arr.get(idx)
        }
        _ => None,
    }
}

fn step_schema(
    arena: &SchemaArena,
    schema_id: SchemaId,
    current_value: Option<&Value>,
    token: &str,
) -> Option<SchemaId> {
    let node = arena.get(schema_id);

    // 1. Direct object property or array item lookup on the current node.
    if let Some(found) = step_single_node(node, current_value, token) {
        return Some(found);
    }

    // 2. If this node has a `$ref` alongside sibling keywords (OpenAPI 3.1), check the target.
    if let Some(target_id) = node.ref_target
        && let Some(found) = step_schema(arena, target_id, current_value, token)
    {
        return Some(found);
    }

    // 3. `allOf` branches.
    for &branch_id in &node.all_of {
        if let Some(found) = step_schema(arena, arena.deref_pure(branch_id), current_value, token) {
            return Some(found);
        }
    }

    // 4. `discriminator` fast-path for `oneOf` / `anyOf` (REQ-CHECK-06).
    if let Some(disc_target) = resolve_discriminator_variant(arena, node, current_value)
        && let Some(found) = step_schema(arena, arena.deref_pure(disc_target), current_value, token)
    {
        return Some(found);
    }

    // 5. Fallback scan across `oneOf` / `anyOf` variants.
    for &branch_id in node.one_of.iter().chain(node.any_of.iter()) {
        if let Some(found) = step_schema(arena, arena.deref_pure(branch_id), current_value, token) {
            return Some(found);
        }
    }

    None
}

fn step_single_node(
    node: &super::arena::SchemaNode,
    current_value: Option<&Value>,
    token: &str,
) -> Option<SchemaId> {
    let treat_as_array = matches!(current_value, Some(Value::Array(_)))
        || (current_value.is_none()
            && is_non_negative_integer_token(token)
            && (node.items.is_some() || !node.prefix_items.is_empty()));

    if treat_as_array {
        if is_non_negative_integer_token(token)
            && let Ok(idx) = token.parse::<usize>()
            && let Some(&prefix_id) = node.prefix_items.get(idx)
        {
            return Some(prefix_id);
        }
        return node.items;
    }

    if let Some(&prop_id) = node.properties.get(token) {
        return Some(prop_id);
    }

    if let AdditionalProperties::Schema(add_id) = node.additional_properties {
        return Some(add_id);
    }

    None
}

/// Resolves a `oneOf`/`anyOf` variant via OpenAPI `discriminator.propertyName` (and optional
/// explicit `discriminator.mapping`, falling back to matching component schema name).
pub(crate) fn resolve_discriminator_variant(
    arena: &SchemaArena,
    node: &super::arena::SchemaNode,
    current_value: Option<&Value>,
) -> Option<SchemaId> {
    let prop_name = node.discriminator_property.as_deref()?;
    let disc_val = current_value?.as_object()?.get(prop_name)?.as_str()?;

    if let Some(&mapped_id) = node.discriminator_mapping.get(disc_val) {
        return Some(mapped_id);
    }

    // Implicit mapping: match the trailing component name of any `oneOf`/`anyOf` branch.
    for &branch_id in node.one_of.iter().chain(node.any_of.iter()) {
        let resolved = arena.get(arena.deref_pure(branch_id));
        if resolved.pointer.tokens().last().map(String::as_str) == Some(disc_val) {
            return Some(resolved.id);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::source::SpanIndex;

    #[test]
    fn locates_nested_property_through_recursive_and_discriminator_schemas() {
        let doc = json!({
            "components": {
                "schemas": {
                    "Pet": {
                        "oneOf": [
                            { "$ref": "#/components/schemas/Cat" },
                            { "$ref": "#/components/schemas/Dog" }
                        ],
                        "discriminator": {
                            "propertyName": "petType"
                        }
                    },
                    "Cat": {
                        "type": "object",
                        "properties": {
                            "petType": { "type": "string" },
                            "meowVolume": { "type": "integer" }
                        }
                    },
                    "Dog": {
                        "type": "object",
                        "properties": {
                            "petType": { "type": "string" },
                            "barkVolume": { "type": "integer" }
                        }
                    }
                }
            }
        });

        let root_ptr: JsonPointer = "/components/schemas/Pet".parse().unwrap();
        let arena =
            SchemaArena::build(&doc, std::slice::from_ref(&root_ptr), &SpanIndex::new()).unwrap();
        let root_id = arena.id_for_pointer(&root_ptr).unwrap();

        let dog_instance = json!({ "petType": "Dog", "barkVolume": "loud" });
        let inst_ptr: JsonPointer = "/barkVolume".parse().unwrap();
        let spec_ptr = locate_spec_pointer(&arena, root_id, &dog_instance, &inst_ptr);
        assert_eq!(
            spec_ptr.to_string(),
            "/components/schemas/Dog/properties/barkVolume"
        );
    }
}
