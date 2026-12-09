//! Cycle-tolerant schema graph (`SchemaArena`) built via reservation-first interning.
//!
//! Structural recursion (e.g. `Node.properties.children.items.$ref -> Node`) is represented as
//! cyclic edges between [`SchemaId`]s without stack overflow. Direct `$ref` alias cycles
//! (`A -> B -> A`) are rejected deterministically with [`SpecError::PureAliasCycle`].

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::pointer::JsonPointer;
use crate::source::SpanIndex;
use crate::spec::error::SpecError;
use crate::spec::resolve::{parse_local_ref, ref_str_of};

/// Subschema keywords the arena does not model but still traverses, so local `$ref`s inside
/// them are checked for integrity.
const UNMODELED_SUBSCHEMA_KEYWORDS: [&str; 8] = [
    "not",
    "if",
    "then",
    "else",
    "contains",
    "propertyNames",
    "unevaluatedProperties",
    "unevaluatedItems",
];

/// Keywords whose values map names to subschemas that the arena does not model.
const UNMODELED_SUBSCHEMA_MAPS: [&str; 4] = [
    "patternProperties",
    "dependentSchemas",
    "$defs",
    "definitions",
];

/// Dense identifier for a [`SchemaNode`] inside [`SchemaArena`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SchemaId(pub u32);

/// Representation of the JSON Schema `additionalProperties` keyword.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AdditionalProperties {
    #[default]
    Unspecified,
    Bool(bool),
    Schema(SchemaId),
}

/// Normalized node in the cycle-tolerant schema graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaNode {
    pub id: SchemaId,
    pub pointer: JsonPointer,
    pub bool_schema: Option<bool>,
    pub ref_target: Option<SchemaId>,
    pub has_other_keywords: bool,
    pub types: Vec<String>,
    pub read_only: bool,
    pub write_only: bool,
    pub required: BTreeSet<String>,
    pub properties: BTreeMap<String, SchemaId>,
    pub additional_properties: AdditionalProperties,
    pub items: Option<SchemaId>,
    pub prefix_items: Vec<SchemaId>,
    pub all_of: Vec<SchemaId>,
    pub one_of: Vec<SchemaId>,
    pub any_of: Vec<SchemaId>,
    pub discriminator_property: Option<String>,
    pub discriminator_mapping: BTreeMap<String, SchemaId>,
}

impl SchemaNode {
    fn empty(id: SchemaId, pointer: JsonPointer) -> Self {
        Self {
            id,
            pointer,
            bool_schema: None,
            ref_target: None,
            has_other_keywords: false,
            types: Vec::new(),
            read_only: false,
            write_only: false,
            required: BTreeSet::new(),
            properties: BTreeMap::new(),
            additional_properties: AdditionalProperties::Unspecified,
            items: None,
            prefix_items: Vec::new(),
            all_of: Vec::new(),
            one_of: Vec::new(),
            any_of: Vec::new(),
            discriminator_property: None,
            discriminator_mapping: BTreeMap::new(),
        }
    }
}

/// Cycle-tolerant interned graph of all reachable schemas in an OpenAPI specification.
#[derive(Debug, Clone, Default)]
pub struct SchemaArena {
    nodes: Vec<SchemaNode>,
    by_pointer: BTreeMap<JsonPointer, SchemaId>,
}

impl SchemaArena {
    /// Builds a [`SchemaArena`] starting from `roots` (usage-point schema pointers in `doc`).
    ///
    /// Uses reservation-first interning with an explicit worklist so recursive schemas complete
    /// in finite time without recursion depth limits.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError::UnresolvedRef`] if a local schema `$ref` does not exist in `doc`, or
    /// [`SpecError::PureAliasCycle`] if direct `$ref` edges form a cycle.
    pub fn build(doc: &Value, roots: &[JsonPointer], spans: &SpanIndex) -> Result<Self, SpecError> {
        let mut arena = Self::default();
        let mut worklist: Vec<(JsonPointer, SchemaId)> = Vec::new();

        for root_ptr in roots {
            arena.intern(root_ptr.clone(), &mut worklist);
        }

        while let Some((ptr, id)) = worklist.pop() {
            let Some(raw_val) = ptr.resolve(doc) else {
                return Err(SpecError::UnresolvedRef {
                    reference: format!("#{ptr}"),
                    pointer: ptr.to_string(),
                    span: spans.resolve_span(&ptr).map(Into::into),
                });
            };
            let populated = arena.populate_node(doc, id, &ptr, raw_val, spans, &mut worklist)?;
            arena.nodes[id.0 as usize] = populated;
        }

        arena.detect_ref_cycles(spans)?;
        Ok(arena)
    }

    fn intern(
        &mut self,
        pointer: JsonPointer,
        worklist: &mut Vec<(JsonPointer, SchemaId)>,
    ) -> SchemaId {
        if let Some(&existing) = self.by_pointer.get(&pointer) {
            return existing;
        }
        let id = SchemaId(u32::try_from(self.nodes.len()).unwrap_or(u32::MAX));
        self.nodes.push(SchemaNode::empty(id, pointer.clone()));
        self.by_pointer.insert(pointer.clone(), id);
        worklist.push((pointer, id));
        id
    }

    fn populate_node(
        &mut self,
        doc: &Value,
        id: SchemaId,
        ptr: &JsonPointer,
        raw_val: &Value,
        spans: &SpanIndex,
        worklist: &mut Vec<(JsonPointer, SchemaId)>,
    ) -> Result<SchemaNode, SpecError> {
        let mut node = SchemaNode::empty(id, ptr.clone());

        if let Some(b) = raw_val.as_bool() {
            node.bool_schema = Some(b);
            node.has_other_keywords = true;
            return Ok(node);
        }

        let Some(obj) = raw_val.as_object() else {
            return Ok(node);
        };

        node.has_other_keywords = obj.keys().any(|k| k != "$ref");

        let ref_str = match obj.get("$ref") {
            Some(ref_val) => Some(ref_str_of(ref_val, ptr, spans)?),
            None => None,
        };
        if let Some(ref_str) = ref_str
            && ref_str.starts_with('#')
        {
            let target_ptr = parse_local_ref(ref_str).ok_or_else(|| SpecError::UnresolvedRef {
                reference: ref_str.to_owned(),
                pointer: ptr.to_string(),
                span: spans.resolve_span(ptr).map(Into::into),
            })?;
            if target_ptr.resolve(doc).is_none() {
                return Err(SpecError::UnresolvedRef {
                    reference: ref_str.to_owned(),
                    pointer: ptr.to_string(),
                    span: spans.resolve_span(ptr).map(Into::into),
                });
            }
            node.ref_target = Some(self.intern(target_ptr, worklist));
        }

        if let Some(type_val) = obj.get("type") {
            match type_val {
                Value::String(s) => node.types.push(s.clone()),
                Value::Array(arr) => {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            node.types.push(s.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }

        node.read_only = obj
            .get("readOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        node.write_only = obj
            .get("writeOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if let Some(req_arr) = obj.get("required").and_then(Value::as_array) {
            for item in req_arr {
                if let Some(name) = item.as_str() {
                    node.required.insert(name.to_owned());
                }
            }
        }

        if let Some(props) = obj.get("properties").and_then(Value::as_object) {
            let props_ptr = ptr.push("properties");
            for prop_name in props.keys() {
                let child_id = self.intern(props_ptr.push(prop_name), worklist);
                node.properties.insert(prop_name.clone(), child_id);
            }
        }

        if let Some(add_props) = obj.get("additionalProperties") {
            node.additional_properties = match add_props {
                Value::Bool(b) => AdditionalProperties::Bool(*b),
                Value::Object(_) => {
                    let child_id = self.intern(ptr.push("additionalProperties"), worklist);
                    AdditionalProperties::Schema(child_id)
                }
                _ => AdditionalProperties::Unspecified,
            };
        }

        if let Some(items_val) = obj.get("items")
            && (items_val.is_object() || items_val.is_boolean())
        {
            node.items = Some(self.intern(ptr.push("items"), worklist));
        }

        if let Some(prefix_arr) = obj.get("prefixItems").and_then(Value::as_array) {
            let prefix_ptr = ptr.push("prefixItems");
            for idx in 0..prefix_arr.len() {
                node.prefix_items
                    .push(self.intern(prefix_ptr.push_index(idx), worklist));
            }
        }

        for (keyword, target_vec) in [
            ("allOf", &mut node.all_of),
            ("oneOf", &mut node.one_of),
            ("anyOf", &mut node.any_of),
        ] {
            if let Some(arr) = obj.get(keyword).and_then(Value::as_array) {
                let arr_ptr = ptr.push(keyword);
                for idx in 0..arr.len() {
                    target_vec.push(self.intern(arr_ptr.push_index(idx), worklist));
                }
            }
        }

        for keyword in UNMODELED_SUBSCHEMA_KEYWORDS {
            if obj
                .get(keyword)
                .is_some_and(|v| v.is_object() || v.is_boolean())
            {
                self.intern(ptr.push(keyword), worklist);
            }
        }
        for keyword in UNMODELED_SUBSCHEMA_MAPS {
            if let Some(map) = obj.get(keyword).and_then(Value::as_object) {
                let map_ptr = ptr.push(keyword);
                for name in map.keys() {
                    self.intern(map_ptr.push(name), worklist);
                }
            }
        }

        if let Some(disc) = obj.get("discriminator").and_then(Value::as_object) {
            node.discriminator_property = disc
                .get("propertyName")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);

            if let Some(mapping) = disc.get("mapping").and_then(Value::as_object) {
                for (disc_val, target_val) in mapping {
                    let Some(target_str) = target_val.as_str() else {
                        continue;
                    };
                    let mapped_ptr = if target_str.starts_with('#') {
                        parse_local_ref(target_str)
                    } else {
                        // OpenAPI allows short component schema names in discriminator.mapping.
                        Some(
                            JsonPointer::root()
                                .push("components")
                                .push("schemas")
                                .push(target_str),
                        )
                    };
                    if let Some(mapped_ptr) = mapped_ptr
                        && mapped_ptr.resolve(doc).is_some()
                    {
                        let mapped_id = self.intern(mapped_ptr, worklist);
                        node.discriminator_mapping
                            .insert(disc_val.clone(), mapped_id);
                    }
                }
            }
        }

        Ok(node)
    }

    fn detect_ref_cycles(&self, spans: &SpanIndex) -> Result<(), SpecError> {
        for start_node in &self.nodes {
            if start_node.ref_target.is_none() {
                continue;
            }
            let mut visited = BTreeSet::new();
            let mut chain = Vec::new();
            let mut current_id = start_node.id;

            while let Some(next_id) = self.get(current_id).ref_target {
                let current_ptr = &self.get(current_id).pointer;
                chain.push(current_ptr.to_string());
                if !visited.insert(current_id) {
                    return Err(SpecError::PureAliasCycle {
                        pointer: start_node.pointer.to_string(),
                        cycle: chain,
                        span: spans.resolve_span(&start_node.pointer).map(Into::into),
                    });
                }
                current_id = next_id;
            }
        }
        Ok(())
    }

    /// Returns the [`SchemaNode`] for `id`.
    #[must_use]
    pub fn get(&self, id: SchemaId) -> &SchemaNode {
        &self.nodes[id.0 as usize]
    }

    /// Looks up a [`SchemaId`] by its [`JsonPointer`].
    #[must_use]
    pub fn id_for_pointer(&self, pointer: &JsonPointer) -> Option<SchemaId> {
        self.by_pointer.get(pointer).copied()
    }

    /// Follows pure-alias `$ref` chains (where `!has_other_keywords`) and returns the resolved
    /// [`SchemaId`]. Guaranteed to terminate because direct `$ref` cycles are rejected at build.
    #[must_use]
    pub fn deref_pure(&self, mut id: SchemaId) -> SchemaId {
        let mut steps = 0usize;
        while steps <= self.nodes.len() {
            let node = self.get(id);
            match (node.ref_target, node.has_other_keywords) {
                (Some(target), false) => {
                    id = target;
                    steps += 1;
                }
                _ => break,
            }
        }
        id
    }

    /// Follows all direct `$ref` edges (including 3.1 schemas with sibling keywords) to reach
    /// the ultimate target [`SchemaId`].
    #[must_use]
    pub fn deref_all(&self, mut id: SchemaId) -> SchemaId {
        let mut steps = 0usize;
        while steps <= self.nodes.len() {
            match self.get(id).ref_target {
                Some(target) => {
                    id = target;
                    steps += 1;
                }
                None => break,
            }
        }
        id
    }

    /// Returns the `oneOf` / `anyOf` branch schemas reachable from `roots` along the edges the
    /// annotation walker follows (`$ref`, properties, items, and composition keywords).
    #[must_use]
    pub fn reachable_union_branches(
        &self,
        roots: impl IntoIterator<Item = SchemaId>,
    ) -> BTreeSet<SchemaId> {
        let mut visited = BTreeSet::new();
        let mut branches = BTreeSet::new();
        let mut stack: Vec<SchemaId> = roots.into_iter().collect();
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            let node = self.get(id);
            branches.extend(node.one_of.iter().chain(&node.any_of).copied());
            stack.extend(node.ref_target);
            stack.extend(node.properties.values().copied());
            if let AdditionalProperties::Schema(add_id) = node.additional_properties {
                stack.push(add_id);
            }
            stack.extend(node.items);
            stack.extend(node.prefix_items.iter().copied());
            stack.extend(node.all_of.iter().copied());
            stack.extend(node.one_of.iter().copied());
            stack.extend(node.any_of.iter().copied());
            stack.extend(node.discriminator_mapping.values().copied());
        }
        branches
    }

    /// Resolves a schema usage-point pointer through pure-alias `$ref`s for validator deduplication.
    #[must_use]
    pub fn resolved_pointer(&self, pointer: &JsonPointer) -> Option<&JsonPointer> {
        let id = self.id_for_pointer(pointer)?;
        Some(&self.get(self.deref_pure(id)).pointer)
    }

    /// Returns the number of interned schema nodes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if no schemas are interned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn handles_structural_recursion_without_stack_overflow() {
        let doc = json!({
            "paths": {
                "/nodes": {
                    "get": {
                        "responses": {
                            "200": {
                                "content": {
                                    "application/json": {
                                        "schema": { "$ref": "#/components/schemas/Node" }
                                    }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Node": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "integer" },
                            "children": {
                                "type": "array",
                                "items": { "$ref": "#/components/schemas/Node" }
                            }
                        }
                    }
                }
            }
        });

        let root_ptr: JsonPointer =
            "/paths/~1nodes/get/responses/200/content/application~1json/schema"
                .parse()
                .unwrap();
        let arena = SchemaArena::build(&doc, std::slice::from_ref(&root_ptr), &SpanIndex::new())
            .expect("structural recursion should load cleanly");

        let resolved = arena.resolved_pointer(&root_ptr).unwrap();
        assert_eq!(resolved.to_string(), "/components/schemas/Node");

        let node_id = arena.id_for_pointer(resolved).unwrap();
        let children_id = arena.get(node_id).properties["children"];
        let items_id = arena.get(children_id).items.unwrap();
        assert_eq!(arena.deref_pure(items_id), node_id);
    }

    #[test]
    fn rejects_pure_alias_cycle() {
        let doc = json!({
            "components": {
                "schemas": {
                    "A": { "$ref": "#/components/schemas/B" },
                    "B": { "$ref": "#/components/schemas/A" }
                }
            }
        });

        let a_ptr: JsonPointer = "/components/schemas/A".parse().unwrap();
        let err = SchemaArena::build(&doc, &[a_ptr], &SpanIndex::new()).unwrap_err();
        assert!(matches!(err, SpecError::PureAliasCycle { .. }));
    }

    #[test]
    fn rejects_unresolved_local_schema_ref() {
        let doc = json!({
            "components": {
                "schemas": {
                    "Broken": { "$ref": "#/components/schemas/DoesNotExist" }
                }
            }
        });

        let ptr: JsonPointer = "/components/schemas/Broken".parse().unwrap();
        let err = SchemaArena::build(&doc, &[ptr], &SpanIndex::new()).unwrap_err();
        assert!(matches!(err, SpecError::UnresolvedRef { .. }));
    }
}
