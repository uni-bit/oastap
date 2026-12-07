//! Drift extraction: [`ShapeStore`] × specification → RFC 6902 [`PatchOp`]s
//! (`docs/algorithms.md` §5.2).
//!
//! Patches must apply to the file the user wrote, so the analysis walks the **raw** source
//! document (as parsed, before structural `$ref` inlining and 3.0 → 2020-12 normalization).
//! Pointers coming from the loaded [`Spec`] are mapped back onto the raw document by following
//! local `$ref`s wherever the normalized path passes through an inlined reference.
//!
//! The algorithm is split in two phases so that the result never depends on observation order:
//!
//! 1. **Assign**: every observed body (per operation, status, **and media type**) is pushed down
//!    the raw schema graph from the usage point the engine selected, and joined per raw schema
//!    node together with per-node observation counts. Bodies that share a raw node (shared
//!    components, shared Path Items or Responses) are merged there, so each write target gets
//!    exactly one proposal.
//! 2. **Emit**: each schema node is compared against its joined shape and local operations are
//!    generated in a fixed order. Undocumented statuses are emitted last, merged per raw
//!    operation.
//!
//! Response observations never change a request contract: a raw schema node that is also
//! reachable from a request body, a parameter, a header, a callback, or a webhook is skipped
//! with [`SkipReason::SharedWithRequest`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::observe::{SampleCounts, ShapeEntry, ShapeStore};
use super::shape::{Shape, TypeMask};
use crate::patch::PatchOp;
use crate::pointer::JsonPointer;
use crate::report::model::{ReportPatch, SkippedPatchItem};
use crate::source::{SourceError, SourceFile};
use crate::spec::resolve::parse_local_ref;
use crate::spec::{OasVersion, Spec};

/// Maximum number of consecutive `$ref` hops followed before giving up (defensive bound; pure
/// alias cycles are already rejected when the specification is loaded).
const MAX_REF_HOPS: usize = 64;

/// Description used for responses added for undocumented status codes.
pub const TODO_DESCRIPTION: &str = "TODO (specwatch)";

/// Kind of drift, selectable with `patch --only`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DriftKind {
    /// `UndocumentedProperty`.
    Property,
    /// `NullNotAllowed`.
    Nullable,
    /// `TypeWidened`.
    Type,
    /// `RequiredNotAlwaysPresent`.
    Required,
    /// `UndocumentedStatus`.
    Status,
}

impl DriftKind {
    /// All kinds in canonical order.
    pub const ALL: [Self; 5] = [
        Self::Property,
        Self::Nullable,
        Self::Type,
        Self::Required,
        Self::Status,
    ];

    /// CLI spelling (`property`, `nullable`, `type`, `required`, `status`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Property => "property",
            Self::Nullable => "nullable",
            Self::Type => "type",
            Self::Required => "required",
            Self::Status => "status",
        }
    }

    /// Parses a CLI spelling (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str().eq_ignore_ascii_case(raw.trim()))
    }
}

/// How `null` is added to an existing typed schema (`--nullable-style`).
///
/// `null` semantics always follow the document version (3.0: `nullable`, 3.1: `type` arrays);
/// the style only selects the spelling. A style the version cannot express (`TypeArray` for 3.0,
/// `Nullable` for 3.1) is rejected by [`NullableStyle::check`]; [`diff`] falls back to `Auto`
/// for it so that it never writes a document that is invalid for its version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NullableStyle {
    /// 3.0 → `nullable: true`, 3.1 → `type: [..., "null"]`.
    #[default]
    Auto,
    /// `type: [..., "null"]` (OpenAPI 3.1 only).
    TypeArray,
    /// `nullable: true` (OpenAPI 3.0 only).
    Nullable,
}

impl NullableStyle {
    /// Checks that the style can be expressed in a document of the given version.
    ///
    /// # Errors
    ///
    /// Returns a message when the style contradicts the version.
    pub fn check(self, version: OasVersion) -> Result<(), String> {
        match self {
            Self::TypeArray if version.is_v30() => Err(
                "`--nullable-style type-array` cannot be used with OpenAPI 3.0 documents \
                 (`type` must be a single string in 3.0); use `auto` or `nullable`"
                    .to_owned(),
            ),
            Self::Nullable if !version.is_v30() => Err(
                "`--nullable-style nullable` cannot be used with OpenAPI 3.1 documents \
                 (`nullable` has no effect in 3.1); use `auto` or `type-array`"
                    .to_owned(),
            ),
            _ => Ok(()),
        }
    }
}

/// Why a drift was detected but no operation was generated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SkipReason {
    /// The object schema declares `additionalProperties: false`.
    AdditionalPropertiesFalse,
    /// `additionalProperties` is a schema, more than `--max-new-properties` keys are new, or more
    /// distinct keys were observed than the inference tracks per object.
    DictionaryLike,
    /// `null` was observed at a `$ref` whose target has a `type` without `null`.
    RefNeedsWrapping,
    /// The schema node uses `allOf` / `oneOf` / `anyOf` (not analyzed in the MVP).
    Composite,
    /// Fewer than `--min-samples` observations at the location.
    TooFewSamples,
    /// The schema node is also used by a request body, a parameter, a header, a callback, or a
    /// webhook; response observations must not change those contracts.
    SharedWithRequest,
    /// A keyword at the pointer constrains the values in a way the inference does not analyze
    /// (`patternProperties`, `unevaluatedProperties`, `prefixItems`, or assertion keywords next
    /// to a 3.1 `$ref`).
    UnsupportedKeyword,
    /// `enum` / `const` at the pointer would still reject the observed type after a `type`
    /// change, so the change is not proposed (the enumeration is never widened).
    EnumConstraint,
    /// The schema is the boolean `false` (rejects everything); it is never relaxed.
    FalseSchema,
    /// OpenAPI 3.0 cannot express the observed type union without `anyOf`: the observation is
    /// recorded in `x-specwatch-observed-types`, but verification still fails there.
    TypeUnionUnsupported,
}

impl SkipReason {
    /// Stable machine-readable spelling used in reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AdditionalPropertiesFalse => "additional_properties_false",
            Self::DictionaryLike => "dictionary_like",
            Self::RefNeedsWrapping => "ref_needs_wrapping",
            Self::Composite => "composite",
            Self::TooFewSamples => "too_few_samples",
            Self::SharedWithRequest => "shared_with_request",
            Self::UnsupportedKeyword => "unsupported_keyword",
            Self::EnumConstraint => "enum_constraint",
            Self::FalseSchema => "false_schema",
            Self::TypeUnionUnsupported => "type_union_unsupported",
        }
    }

    /// Short human-readable explanation (stderr diagnostics).
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::AdditionalPropertiesFalse => {
                "the object is closed by `additionalProperties: false`"
            }
            Self::DictionaryLike => "the object looks like a dictionary",
            Self::RefNeedsWrapping => "`null` at a `$ref` needs a wrapping schema",
            Self::Composite => "`allOf` / `oneOf` / `anyOf` schemas are not analyzed",
            Self::TooFewSamples => "fewer observations than `--min-samples`",
            Self::SharedWithRequest => {
                "the schema is shared with a request, parameter, header, callback, or webhook"
            }
            Self::UnsupportedKeyword => "this keyword is not analyzed",
            Self::EnumConstraint => "`enum` / `const` would still reject the observed type",
            Self::FalseSchema => "the `false` schema rejects every value",
            Self::TypeUnionUnsupported => {
                "OpenAPI 3.0 cannot express the observed type union (recorded in \
                 `x-specwatch-observed-types`; verification still fails)"
            }
        }
    }
}

/// Extension recording the inferred schema of a new property at an open object position.
pub const OBSERVED_EXTENSION: &str = "x-specwatch-observed";

/// Extension recording an OpenAPI 3.0 type union that `type` cannot express.
pub const OBSERVED_TYPES_EXTENSION: &str = "x-specwatch-observed-types";

/// Schema Object keywords that never constrain values (siblings of a 3.1 `$ref` that are safe
/// to ignore when following the reference).
const ANNOTATION_KEYWORDS: [&str; 17] = [
    "$comment",
    "$anchor",
    "$dynamicAnchor",
    "$defs",
    "title",
    "summary",
    "description",
    "default",
    "example",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
    "externalDocs",
    "xml",
    "discriminator",
    "nullable",
];

/// A skipped drift location.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Skipped {
    pub pointer: JsonPointer,
    pub reason: SkipReason,
}

/// Options for [`diff`] (`specwatch patch` flags).
#[derive(Debug, Clone)]
pub struct DriftOptions {
    /// Restrict generated operations to these kinds (`--only`); empty means all kinds.
    pub only: BTreeSet<DriftKind>,
    pub nullable_style: NullableStyle,
    /// Minimum observations at a location before any change is proposed there
    /// (`--min-samples`): values at the schema node for `type` / `null`, objects at the node
    /// for `required`, occurrences of the key for a new property, responses for a new status.
    pub min_samples: u64,
    /// Maximum number of new properties per object (`--max-new-properties`).
    pub max_new_properties: usize,
    /// Generate `required` in newly added object schemas from always-present keys.
    pub infer_required: bool,
}

impl Default for DriftOptions {
    fn default() -> Self {
        Self {
            only: BTreeSet::new(),
            nullable_style: NullableStyle::Auto,
            min_samples: 1,
            max_new_properties: 50,
            infer_required: false,
        }
    }
}

impl DriftOptions {
    fn allows(&self, kind: DriftKind) -> bool {
        self.only.is_empty() || self.only.contains(&kind)
    }
}

/// Result of drift extraction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriftReport {
    /// RFC 6902 operations, valid when applied sequentially to the raw document.
    pub ops: Vec<PatchOp>,
    /// Detected but unpatched locations (sorted, deduplicated).
    pub skipped: Vec<Skipped>,
}

impl DriftReport {
    /// Converts into the `report.patch` section of the JSON report.
    #[must_use]
    pub fn to_report_patch(&self) -> ReportPatch {
        ReportPatch {
            ops: self.ops.iter().map(PatchOp::to_value).collect(),
            skipped: self
                .skipped
                .iter()
                .map(|s| SkippedPatchItem {
                    pointer: s.pointer.to_string(),
                    reason: s.reason.as_str().to_owned(),
                })
                .collect(),
        }
    }
}

/// Re-parses the specification source text into the raw (un-normalized) document.
///
/// # Errors
///
/// Returns [`SourceError`] if the source cannot be parsed (it already parsed once at load time,
/// so this only fails if the text was changed in between).
pub fn raw_document(spec: &Spec) -> Result<Value, SourceError> {
    SourceFile::parse(spec.source.path.clone(), Arc::clone(&spec.source.text)).map(|(_, v)| v)
}

/// Extracts drift between `store` and the specification and generates RFC 6902 operations
/// against `raw` (see [`raw_document`]).
#[must_use]
pub fn diff(spec: &Spec, raw: &Value, store: &ShapeStore, opts: &DriftOptions) -> DriftReport {
    let v30 = spec.version.is_v30();
    let mut ctx = Ctx {
        raw,
        opts,
        v30,
        foreign: foreign_roots(spec, raw),
        nodes: BTreeMap::new(),
        false_nodes: BTreeSet::new(),
        ops: Vec::new(),
        skipped: BTreeSet::new(),
    };

    // Undocumented statuses merged per raw operation: operations sharing one Path Item (or one
    // operation object) write to the same place and must produce a single proposal.
    let mut undocumented: BTreeMap<JsonPointer, BTreeMap<u16, ShapeEntry>> = BTreeMap::new();
    for (key, entry) in store.iter() {
        let Some(op) = spec.operations.get(key.operation.0 as usize) else {
            continue;
        };
        if op.responses.resolve(key.status).is_none() {
            if let Some(op_ptr) = locate_raw(raw, &op.pointer) {
                undocumented
                    .entry(op_ptr)
                    .or_default()
                    .entry(key.status)
                    .or_default()
                    .merge(entry);
            }
            continue;
        }
        for body in entry.bodies.values() {
            // Start from the unresolved usage point of the media type the engine selected (e.g.
            // `{$ref: ...}` under `content`) so `null` at a `$ref` is decided at the reference.
            let Some(usage) = &body.usage_pointer else {
                continue;
            };
            if let Some(raw_ptr) = locate_raw(raw, usage) {
                ctx.assign(&raw_ptr, &body.shape, &body.counts, body.violations > 0, 0);
            }
        }
    }

    ctx.emit_schema_nodes();

    if opts.allows(DriftKind::Status) {
        for (op_ptr, statuses) in &undocumented {
            ctx.emit_undocumented_statuses(op_ptr, statuses);
        }
    }

    DriftReport {
        ops: ctx.ops,
        skipped: ctx.skipped.into_iter().collect(),
    }
}

/// Maps a pointer of the normalized document onto the raw document, following local `$ref`s
/// wherever the normalized path continues through an inlined reference.
#[must_use]
pub fn locate_raw(raw: &Value, pointer: &JsonPointer) -> Option<JsonPointer> {
    let mut cur_ptr = JsonPointer::root();
    let mut cur = raw;
    for token in pointer.tokens() {
        let mut hops = 0usize;
        loop {
            if let Some(child) = child_of(cur, token) {
                cur_ptr = cur_ptr.push(token.clone());
                cur = child;
                break;
            }
            let target = local_ref_target(cur)?;
            hops += 1;
            if hops > MAX_REF_HOPS {
                return None;
            }
            cur = target.resolve(raw)?;
            cur_ptr = target;
        }
    }
    Some(cur_ptr)
}

/// Raw pointers whose subtrees belong to contracts that response observations must not change:
/// request bodies, parameters, headers, callbacks, and webhooks, closed under local `$ref`.
fn foreign_roots(spec: &Spec, raw: &Value) -> Vec<JsonPointer> {
    let mut seeds: Vec<JsonPointer> = Vec::new();
    for op in &spec.operations {
        let normalized = op
            .parameters
            .iter()
            .map(|p| &p.pointer)
            .chain(op.request_body.iter().map(|rb| &rb.pointer))
            .chain(
                op.responses
                    .entries
                    .values()
                    .flat_map(|r| r.headers.iter().map(|h| &h.pointer)),
            );
        seeds.extend(normalized.filter_map(|p| locate_raw(raw, p)));
        if let Some(op_ptr) = locate_raw(raw, &op.pointer) {
            seeds.push(op_ptr.push("callbacks"));
        }
    }
    let components = JsonPointer::root().push("components");
    for section in ["parameters", "requestBodies", "headers", "callbacks"] {
        seeds.push(components.push(section));
    }
    seeds.push(JsonPointer::root().push("webhooks"));

    let mut roots: Vec<JsonPointer> = Vec::new();
    let mut queue = seeds;
    while let Some(root) = queue.pop() {
        if roots.iter().any(|r| root.starts_with(r)) {
            continue;
        }
        let Some(value) = root.resolve(raw) else {
            continue;
        };
        let mut targets = Vec::new();
        collect_local_refs(value, &mut targets);
        roots.retain(|r| !r.starts_with(&root));
        roots.push(root);
        queue.extend(targets);
    }
    roots.sort();
    roots
}

fn collect_local_refs(value: &Value, out: &mut Vec<JsonPointer>) {
    match value {
        Value::Object(map) => {
            if let Some(target) = map_ref_target(map) {
                out.push(target);
            }
            for child in map.values() {
                collect_local_refs(child, out);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_local_refs(child, out);
            }
        }
        _ => {}
    }
}

fn child_of<'a>(value: &'a Value, token: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map.get(token),
        Value::Array(items) => token.parse::<usize>().ok().and_then(|i| items.get(i)),
        _ => None,
    }
}

fn local_ref_target(value: &Value) -> Option<JsonPointer> {
    value.as_object().and_then(map_ref_target)
}

fn map_ref_target(obj: &Map<String, Value>) -> Option<JsonPointer> {
    obj.get("$ref")
        .and_then(Value::as_str)
        .filter(|r| r.starts_with('#'))
        .and_then(parse_local_ref)
}

fn is_composite(obj: &Map<String, Value>) -> bool {
    ["allOf", "oneOf", "anyOf"]
        .iter()
        .any(|k| obj.get(*k).is_some_and(Value::is_array))
}

/// First assertion keyword next to a `$ref` (OpenAPI 3.1 applies `$ref` siblings; 3.0 ignores
/// them, except `nullable` which the normalizer turns into `anyOf: [ref, null]`).
fn ref_assertion_sibling(obj: &Map<String, Value>) -> Option<&str> {
    obj.keys()
        .map(String::as_str)
        .filter(|k| *k != "$ref" && !k.starts_with("x-") && !ANNOTATION_KEYWORDS.contains(k))
        .min()
}

/// Declared `type` names of a raw schema object, or `None` when unconstrained.
fn declared_types(obj: &Map<String, Value>) -> Option<Vec<String>> {
    match obj.get("type")? {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        _ => None,
    }
}

fn mask_of(names: &[String]) -> TypeMask {
    names
        .iter()
        .filter_map(|n| TypeMask::from_type_name(n))
        .fold(TypeMask::empty(), |acc, bit| acc | bit)
}

/// Types admitted by a raw schema object (`None` = any type). `nullable` only counts in 3.0.
fn admitted_mask(obj: &Map<String, Value>, v30: bool) -> Option<TypeMask> {
    let names = declared_types(obj)?;
    let mut mask = mask_of(&names);
    if v30 && obj.get("nullable").and_then(Value::as_bool) == Some(true) {
        mask |= TypeMask::NULL;
    }
    if mask.contains(TypeMask::NUMBER) {
        mask |= TypeMask::INTEGER;
    }
    Some(mask)
}

/// Value type of one JSON value (`integer` for integral numbers, like the validator).
fn value_type(value: &Value) -> TypeMask {
    Shape::of(value).types
}

/// `true` or `{}`: a schema that admits every value.
fn is_open_schema(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

/// Types of the values an `enum` / `const` keyword admits, with the keyword name, or `None`
/// when the node has neither. In 3.0, `nullable: true` adds `null` to `enum` (normalization).
fn enumerated_mask(obj: &Map<String, Value>, v30: bool) -> Option<(&'static str, TypeMask)> {
    let (keyword, mut mask) = if let Some(values) = obj.get("enum").and_then(Value::as_array) {
        let mask = values
            .iter()
            .fold(TypeMask::empty(), |acc, v| acc | value_type(v));
        ("enum", mask)
    } else {
        ("const", value_type(obj.get("const")?))
    };
    if v30 && obj.get("nullable").and_then(Value::as_bool) == Some(true) {
        mask |= TypeMask::NULL;
    }
    Some((keyword, mask))
}

/// Accumulated observations for one raw schema node.
#[derive(Debug, Default)]
struct NodeAcc {
    shape: Shape,
    counts: SampleCounts,
    /// At least one contributing body failed verification.
    violated: bool,
}

struct Ctx<'a> {
    raw: &'a Value,
    opts: &'a DriftOptions,
    /// OpenAPI 3.0 document (`nullable`, single-string `type`, `$ref` siblings ignored).
    v30: bool,
    /// Sorted raw pointers whose subtrees must not be changed (see [`foreign_roots`]).
    foreign: Vec<JsonPointer>,
    nodes: BTreeMap<JsonPointer, NodeAcc>,
    /// Boolean `false` schemas that received observations.
    false_nodes: BTreeSet<JsonPointer>,
    ops: Vec<PatchOp>,
    skipped: BTreeSet<Skipped>,
}

impl Ctx<'_> {
    fn skip(&mut self, pointer: JsonPointer, reason: SkipReason) {
        self.skipped.insert(Skipped { pointer, reason });
    }

    fn is_foreign(&self, ptr: &JsonPointer) -> bool {
        self.foreign.iter().any(|root| ptr.starts_with(root))
    }

    /// Whether any body drift kind (everything but `status`) is selected.
    fn body_kinds_allowed(&self) -> bool {
        [
            DriftKind::Property,
            DriftKind::Nullable,
            DriftKind::Type,
            DriftKind::Required,
        ]
        .into_iter()
        .any(|k| self.opts.allows(k))
    }

    /// Records a structure the inference cannot analyze. Reported only where the observed
    /// bodies actually failed verification, so conforming traffic produces no noise.
    fn skip_unanalyzed(&mut self, pointer: JsonPointer, reason: SkipReason, violated: bool) {
        if violated && self.body_kinds_allowed() {
            self.skip(pointer, reason);
        }
    }

    /// `true` when fewer than `--min-samples` observations support a change at `ptr`.
    fn too_few(&mut self, samples: u64, ptr: &JsonPointer) -> bool {
        if samples < self.opts.min_samples {
            self.skip(ptr.clone(), SkipReason::TooFewSamples);
            true
        } else {
            false
        }
    }

    /// Phase 1: push `shape` down the raw schema graph rooted at `ptr`.
    fn assign(
        &mut self,
        ptr: &JsonPointer,
        shape: &Shape,
        counts: &SampleCounts,
        violated: bool,
        hops: usize,
    ) {
        if shape.is_bottom() || hops > MAX_REF_HOPS {
            return;
        }
        let raw = self.raw;
        let node = match ptr.resolve(raw) {
            Some(Value::Object(node)) => node,
            Some(Value::Bool(false)) => {
                self.false_nodes.insert(ptr.clone());
                return;
            }
            _ => return,
        };
        let acc = self.nodes.entry(ptr.clone()).or_default();
        acc.shape.join_in_place(shape);
        acc.counts.merge(counts);
        acc.violated |= violated;

        if let Some(target) = map_ref_target(node) {
            if !self.v30 && (is_composite(node) || ref_assertion_sibling(node).is_some()) {
                // 3.1 siblings constrain values too: the target alone cannot be widened.
                return;
            }
            // `null` is decided at the `$ref` node itself (see `emit_ref_node`).
            let mut sub = shape.clone();
            sub.types -= TypeMask::NULL;
            self.assign(&target, &sub, counts, violated, hops + 1);
            return;
        }
        if is_composite(node) {
            return;
        }
        if let Some(obj_shape) = &shape.object
            && !obj_shape.is_overflowed()
            && let Some(Value::Object(props)) = node.get("properties")
        {
            for (name, sub) in &obj_shape.props {
                if props.contains_key(name) {
                    let child = ptr.push("properties").push(name.clone());
                    let child_counts = counts.props.get(name).cloned().unwrap_or_default();
                    self.assign(&child, sub, &child_counts, violated, 0);
                }
            }
        }
        if let Some(items_shape) = &shape.array_items
            && !node.contains_key("prefixItems")
            && node
                .get("items")
                .is_some_and(|v| v.is_object() || v.is_boolean())
        {
            let item_counts = counts.items.as_deref().cloned().unwrap_or_default();
            self.assign(&ptr.push("items"), items_shape, &item_counts, violated, 0);
        }
    }

    /// Phase 2: generate local operations for every assigned schema node.
    fn emit_schema_nodes(&mut self) {
        if self.body_kinds_allowed() {
            for ptr in std::mem::take(&mut self.false_nodes) {
                self.skip(ptr, SkipReason::FalseSchema);
            }
        }
        let nodes = std::mem::take(&mut self.nodes);
        let raw = self.raw;
        for (ptr, acc) in &nodes {
            let Some(Value::Object(node)) = ptr.resolve(raw) else {
                continue;
            };
            let mut ops = Vec::new();
            if node.contains_key("$ref") {
                self.emit_ref_node(ptr, node, acc);
            } else if is_composite(node) {
                self.skip_unanalyzed(ptr.clone(), SkipReason::Composite, acc.violated);
            } else {
                if acc.shape.array_items.is_some() && node.contains_key("prefixItems") {
                    self.skip_unanalyzed(
                        ptr.push("prefixItems"),
                        SkipReason::UnsupportedKeyword,
                        acc.violated,
                    );
                }
                self.emit_types(ptr, node, acc, &mut ops);
                if let Some(obj_shape) = &acc.shape.object {
                    let declared = declared_types(node);
                    let object_typed = declared
                        .as_ref()
                        .is_some_and(|t| t.iter().any(|n| n == "object"));
                    if object_typed || node.contains_key("properties") {
                        self.emit_properties(ptr, node, obj_shape, acc, &mut ops);
                    }
                    self.emit_required(ptr, node, &obj_shape.always, &acc.counts, &mut ops);
                }
            }
            if ops.is_empty() {
                continue;
            }
            if self.is_foreign(ptr) {
                self.skip(ptr.clone(), SkipReason::SharedWithRequest);
            } else {
                self.ops.extend(ops);
            }
        }
    }

    fn emit_ref_node(&mut self, ptr: &JsonPointer, node: &Map<String, Value>, acc: &NodeAcc) {
        if !self.v30 {
            if is_composite(node) {
                self.skip_unanalyzed(ptr.clone(), SkipReason::Composite, acc.violated);
                return;
            }
            if let Some(keyword) = ref_assertion_sibling(node) {
                self.skip_unanalyzed(
                    ptr.push(keyword),
                    SkipReason::UnsupportedKeyword,
                    acc.violated,
                );
                return;
            }
        }
        if !acc.shape.types.contains(TypeMask::NULL) || !self.opts.allows(DriftKind::Nullable) {
            return;
        }
        if self.v30 && node.get("nullable").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let raw = self.raw;
        let mut current = node;
        for _ in 0..MAX_REF_HOPS {
            let Some(target) = map_ref_target(current) else {
                break;
            };
            match target.resolve(raw) {
                Some(Value::Object(next)) => current = next,
                // `true` admits `null`; `false` is reported where the observations land.
                _ => return,
            }
        }
        let admits_null = admitted_mask(current, self.v30)
            .is_none_or(|m| m.contains(TypeMask::NULL))
            && enumerated_mask(current, self.v30).is_none_or(|(_, m)| m.contains(TypeMask::NULL));
        if !admits_null {
            self.skip(ptr.clone(), SkipReason::RefNeedsWrapping);
        }
    }

    fn emit_types(
        &mut self,
        ptr: &JsonPointer,
        node: &Map<String, Value>,
        acc: &NodeAcc,
        ops: &mut Vec<PatchOp>,
    ) {
        let (Some(existing), Some(admitted)) =
            (declared_types(node), admitted_mask(node, self.v30))
        else {
            return;
        };
        let observed = acc.shape.types;
        let mut add_null = observed.contains(TypeMask::NULL)
            && !admitted.contains(TypeMask::NULL)
            && self.opts.allows(DriftKind::Nullable);
        let mut extra = (observed - TypeMask::NULL) - admitted;
        if !self.opts.allows(DriftKind::Type) {
            extra = TypeMask::empty();
        }
        if !add_null && extra.is_empty() {
            return;
        }
        // `type` and `enum` / `const` are independent constraints: never claim a fix that the
        // enumeration would still reject (and never widen the enumeration itself).
        if let Some((keyword, allowed)) = enumerated_mask(node, self.v30) {
            // 3.0 normalization adds `null` to `enum` together with `nullable: true`.
            let blocked_null = add_null && !self.v30 && !allowed.contains(TypeMask::NULL);
            let blocked_extra = !(extra - allowed).is_empty();
            if blocked_null || blocked_extra {
                self.skip(ptr.push(keyword), SkipReason::EnumConstraint);
            }
            add_null &= !blocked_null;
            extra &= allowed;
            if !add_null && extra.is_empty() {
                return;
            }
        }
        let type_ptr = ptr.push("type");
        if self.too_few(acc.counts.samples, &type_ptr) {
            return;
        }

        if self.v30 {
            self.emit_types_v30(ptr, node, &existing, extra, add_null, ops);
            return;
        }
        // 3.1: `type` is the union of the declared and the observed types; an existing `null`
        // stays, a widened `integer` becomes `number` in place.
        let mut names = existing;
        for name in extra.type_names() {
            if names.iter().any(|n| n == name) {
                continue;
            }
            if name == "number"
                && let Some(slot) = names.iter_mut().find(|n| *n == "integer")
            {
                *slot = "number".to_owned();
                continue;
            }
            let at = names
                .iter()
                .position(|n| n == "null")
                .unwrap_or(names.len());
            names.insert(at, name.to_owned());
        }
        if add_null && !names.iter().any(|n| n == "null") {
            names.push("null".to_owned());
        }
        let value = if names.len() == 1 {
            Value::String(names.remove(0))
        } else {
            Value::Array(names.into_iter().map(Value::String).collect())
        };
        ops.push(PatchOp::Replace {
            path: type_ptr,
            value,
        });
    }

    /// 3.0: a single `type` string plus `nullable: true`; unions go to an extension.
    fn emit_types_v30(
        &mut self,
        ptr: &JsonPointer,
        node: &Map<String, Value>,
        existing: &[String],
        extra: TypeMask,
        add_null: bool,
        ops: &mut Vec<PatchOp>,
    ) {
        if !extra.is_empty() {
            let union = ((mask_of(existing) - TypeMask::NULL) | extra).normalized();
            let names = union.type_names();
            if let [single] = names.as_slice() {
                ops.push(PatchOp::Replace {
                    path: ptr.push("type"),
                    value: Value::String((*single).to_owned()),
                });
            } else {
                // OpenAPI 3.0 cannot express a type union without `anyOf` (out of MVP scope):
                // record the observation as an extension (merged with an existing one, and only
                // when it adds something) and report that verification still fails here.
                self.skip(ptr.push("type"), SkipReason::TypeUnionUnsupported);
                let recorded = node
                    .get(OBSERVED_TYPES_EXTENSION)
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .filter_map(TypeMask::from_type_name)
                            .fold(TypeMask::empty(), |acc, bit| acc | bit)
                    });
                let merged = (union | recorded.unwrap_or_default()).normalized();
                if recorded.is_none_or(|r| r.normalized() != merged) {
                    ops.push(PatchOp::Add {
                        path: ptr.push(OBSERVED_TYPES_EXTENSION),
                        value: json!(merged.type_names()),
                    });
                }
            }
        }
        if add_null {
            ops.push(PatchOp::Add {
                path: ptr.push("nullable"),
                value: Value::Bool(true),
            });
        }
    }

    fn emit_properties(
        &mut self,
        ptr: &JsonPointer,
        node: &Map<String, Value>,
        obj_shape: &super::shape::ObjectShape,
        acc: &NodeAcc,
        ops: &mut Vec<PatchOp>,
    ) {
        if !self.opts.allows(DriftKind::Property) {
            return;
        }
        if obj_shape.is_overflowed() {
            self.skip(ptr.clone(), SkipReason::DictionaryLike);
            return;
        }
        let declared = node.get("properties").and_then(Value::as_object);
        let unknown: Vec<(&String, &Shape)> = obj_shape
            .props
            .iter()
            .filter(|(name, _)| declared.is_none_or(|d| !d.contains_key(*name)))
            .collect();
        if unknown.is_empty() {
            return;
        }
        match node.get("additionalProperties") {
            Some(Value::Bool(false)) => {
                for (name, _) in unknown {
                    self.skip(
                        ptr.push("properties").push(name.clone()),
                        SkipReason::AdditionalPropertiesFalse,
                    );
                }
                return;
            }
            None => {}
            Some(v) if is_open_schema(v) => {}
            Some(_) => {
                self.skip_unanalyzed(ptr.clone(), SkipReason::DictionaryLike, acc.violated);
                return;
            }
        }
        // Keywords whose effect on unknown names is not analyzed: the names may already be
        // documented (`patternProperties`) or deliberately closed (`unevaluatedProperties`).
        if node
            .get("patternProperties")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty())
        {
            self.skip_unanalyzed(
                ptr.push("patternProperties"),
                SkipReason::UnsupportedKeyword,
                acc.violated,
            );
            return;
        }
        if node
            .get("unevaluatedProperties")
            .is_some_and(|v| !is_open_schema(v))
        {
            self.skip_unanalyzed(
                ptr.push("unevaluatedProperties"),
                SkipReason::UnsupportedKeyword,
                acc.violated,
            );
            return;
        }
        if unknown.len() > self.opts.max_new_properties {
            self.skip(ptr.clone(), SkipReason::DictionaryLike);
            return;
        }

        // The position is open (`additionalProperties` absent or `true`): every value is
        // already admitted there. Documenting the key with a typed schema would narrow that
        // contract, so the inferred schema is recorded as an annotation only.
        let props_ptr = ptr.push("properties");
        let mut new_props = Vec::new();
        for (name, shape) in unknown {
            let path = props_ptr.push(name.clone());
            if !self.too_few(acc.counts.prop_samples(name), &path) {
                new_props.push((name, shape, path));
            }
        }
        if new_props.is_empty() {
            return;
        }
        if declared.is_some() {
            for (_, shape, path) in new_props {
                let value = self.observed_annotation(shape, &path);
                ops.push(PatchOp::Add { path, value });
            }
        } else {
            let mut map = Map::new();
            for (name, shape, path) in new_props {
                let value = self.observed_annotation(shape, &path);
                map.insert(name.clone(), value);
            }
            ops.push(PatchOp::Add {
                path: props_ptr,
                value: Value::Object(map),
            });
        }
    }

    /// `{x-specwatch-observed: <inferred schema>}`: documents a key without constraining it.
    fn observed_annotation(&mut self, shape: &Shape, path: &JsonPointer) -> Value {
        let inferred = self.emit_schema(shape, &path.push(OBSERVED_EXTENSION));
        let mut schema = Map::new();
        schema.insert(OBSERVED_EXTENSION.to_owned(), inferred);
        Value::Object(schema)
    }

    fn emit_required(
        &mut self,
        ptr: &JsonPointer,
        node: &Map<String, Value>,
        always: &BTreeSet<String>,
        counts: &SampleCounts,
        ops: &mut Vec<PatchOp>,
    ) {
        if !self.opts.allows(DriftKind::Required) {
            return;
        }
        let Some(required) = node.get("required").and_then(Value::as_array) else {
            return;
        };
        let props = node.get("properties").and_then(Value::as_object);
        let removable: Vec<usize> = required
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let name = item.as_str()?;
                let write_only = props
                    .and_then(|p| p.get(name))
                    .is_some_and(|p| self.is_write_only(p));
                (!always.contains(name) && !write_only).then_some(idx)
            })
            .collect();
        if removable.is_empty() {
            return;
        }
        let required_ptr = ptr.push("required");
        if self.too_few(counts.samples, &required_ptr) {
            return;
        }
        if removable.len() == required.len() {
            // An empty `required` array is invalid in OpenAPI 3.0 (draft-04 `minItems: 1`).
            ops.push(PatchOp::Remove { path: required_ptr });
            return;
        }
        for idx in removable.into_iter().rev() {
            ops.push(PatchOp::Remove {
                path: required_ptr.push_index(idx),
            });
        }
    }

    fn is_write_only(&self, schema: &Value) -> bool {
        let mut current = schema;
        for _ in 0..MAX_REF_HOPS {
            if current.get("writeOnly").and_then(Value::as_bool) == Some(true) {
                return true;
            }
            match local_ref_target(current).and_then(|t| t.resolve(self.raw)) {
                Some(next) => current = next,
                None => return false,
            }
        }
        false
    }

    fn emit_undocumented_statuses(
        &mut self,
        op_ptr: &JsonPointer,
        statuses: &BTreeMap<u16, ShapeEntry>,
    ) {
        let responses_ptr = op_ptr.push("responses");
        let has_responses = responses_ptr
            .resolve(self.raw)
            .is_some_and(Value::is_object);
        let mut batch = Map::new();
        for (status, entry) in statuses {
            let code_ptr = responses_ptr.push(status.to_string());
            if self.too_few(entry.samples, &code_ptr) {
                continue;
            }
            let mut response = Map::new();
            response.insert(
                "description".to_owned(),
                Value::String(TODO_DESCRIPTION.to_owned()),
            );
            // One `content` entry per observed JSON media type; a status observed without a
            // JSON body is documented by its description alone.
            if !entry.bodies.is_empty() {
                let mut content = Map::new();
                for (media, body) in &entry.bodies {
                    let schema_ptr = code_ptr.push("content").push(media.clone()).push("schema");
                    let schema = self.emit_schema(&body.shape, &schema_ptr);
                    let mut media_obj = Map::new();
                    media_obj.insert("schema".to_owned(), schema);
                    content.insert(media.clone(), Value::Object(media_obj));
                }
                response.insert("content".to_owned(), Value::Object(content));
            }
            if has_responses {
                self.ops.push(PatchOp::Add {
                    path: code_ptr,
                    value: Value::Object(response),
                });
            } else {
                batch.insert(status.to_string(), Value::Object(response));
            }
        }
        if !batch.is_empty() {
            self.ops.push(PatchOp::Add {
                path: responses_ptr,
                value: Value::Object(batch),
            });
        }
    }

    /// Builds a minimal schema admitting every value abstracted by `shape`, valid for the
    /// document version (3.0: single `type` + `nullable`, `items` required for arrays).
    fn emit_schema(&mut self, shape: &Shape, at: &JsonPointer) -> Value {
        let mut out = Map::new();
        let names = (shape.types - TypeMask::NULL).type_names();
        let nullable = shape.types.contains(TypeMask::NULL);
        if self.v30 {
            match names.as_slice() {
                [] => {}
                [single] => {
                    out.insert("type".to_owned(), json!(single));
                }
                many => {
                    out.insert(OBSERVED_TYPES_EXTENSION.to_owned(), json!(many));
                }
            }
            if nullable {
                out.insert("nullable".to_owned(), Value::Bool(true));
            }
        } else {
            let mut all: Vec<Value> = names.iter().map(|n| json!(n)).collect();
            if nullable {
                all.push(json!("null"));
            }
            match all.len() {
                0 => {}
                1 => {
                    out.insert("type".to_owned(), all.remove(0));
                }
                _ => {
                    out.insert("type".to_owned(), Value::Array(all));
                }
            }
        }
        if let Some(obj) = &shape.object {
            if obj.is_overflowed() || obj.props.len() > self.opts.max_new_properties {
                self.skip(at.clone(), SkipReason::DictionaryLike);
            } else {
                let mut props = Map::new();
                for (name, sub) in &obj.props {
                    let child = at.push("properties").push(name.clone());
                    props.insert(name.clone(), self.emit_schema(sub, &child));
                }
                out.insert("properties".to_owned(), Value::Object(props));
                if self.opts.infer_required && !obj.always.is_empty() {
                    out.insert("required".to_owned(), json!(obj.always));
                }
            }
        }
        if let Some(items) = &shape.array_items {
            let value = self.emit_schema(items, &at.push("items"));
            out.insert("items".to_owned(), value);
        } else if self.v30 && out.get("type").and_then(Value::as_str) == Some("array") {
            // OpenAPI 3.0 requires `items` next to `type: array`; only empty arrays were seen.
            out.insert("items".to_owned(), Value::Object(Map::new()));
        }
        Value::Object(out)
    }
}
