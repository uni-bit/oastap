//! Regression tests for drift extraction (review findings CR3-001, -004, -005, -006, -007, -008,
//! -009, -010, -011, -014, -015, -019).
//!
//! Every test checks the proposed operations **and** their effect: the patch is applied, the
//! specification reloaded, and the same exchanges (plus control exchanges that were valid
//! before) are verified again.

use std::sync::Arc;

use bytes::Bytes;
use serde_json::{Value, json};
use specwatch_core::check::{CheckOptions, Engine, RuleId};
use specwatch_core::infer::{
    DriftOptions, DriftReport, NullableStyle, ShapeStore, SkipReason, Skipped, diff, raw_document,
};
use specwatch_core::patch::{PatchOp, apply};
use specwatch_core::spec::{ExternalRefPolicy, LoadOptions, OasVersion, Spec};
use specwatch_core::traffic::{
    CapturedBody, Exchange, ExchangeOrigin, RequestRecord, ResponseRecord,
};

const JSON: &str = "application/json";
const VENDOR: &str = "application/vnd.review+json";

fn load(doc: &Value) -> Spec {
    Spec::load_from_str(
        "spec.json",
        doc.to_string(),
        &LoadOptions {
            base_path: None,
            external_refs: ExternalRefPolicy::Error,
            lenient_spec: false,
            validate_formats: false,
        },
    )
    .expect("spec must load")
}

/// One exchange: `method path` answered with `status`, optional response body (raw JSON text)
/// under `media`, optional JSON request body.
struct Ex<'a> {
    method: &'a str,
    path: &'a str,
    status: u16,
    media: &'a str,
    body: Option<&'a str>,
    request: Option<Value>,
}

impl<'a> Ex<'a> {
    fn get(status: u16, body: &'a str) -> Self {
        Self {
            method: "GET",
            path: "/r",
            status,
            media: JSON,
            body: Some(body),
            request: None,
        }
    }

    fn at(mut self, path: &'a str) -> Self {
        self.path = path;
        self
    }

    fn media(mut self, media: &'a str) -> Self {
        self.media = media;
        self
    }

    fn empty(status: u16) -> Self {
        Self {
            body: None,
            ..Self::get(status, "")
        }
    }

    fn post(path: &'a str, request: Value) -> Self {
        Self {
            method: "POST",
            path,
            status: 201,
            media: JSON,
            body: None,
            request: Some(request),
        }
    }

    fn build(&self, seq: u64) -> Exchange {
        let (req_headers, req_body) = match &self.request {
            Some(v) => (
                vec![("content-type".to_owned(), JSON.to_owned())],
                CapturedBody::Complete(Bytes::from(v.to_string())),
            ),
            None => (Vec::new(), CapturedBody::Empty),
        };
        let (headers, body) = match self.body {
            Some(text) => (
                vec![("content-type".to_owned(), self.media.to_owned())],
                CapturedBody::Complete(Bytes::from(text.to_owned())),
            ),
            None => (Vec::new(), CapturedBody::Empty),
        };
        Exchange {
            seq,
            origin: ExchangeOrigin::Har {
                file: 0,
                entry: u32::try_from(seq).unwrap(),
            },
            request: RequestRecord {
                method: self.method.parse().unwrap(),
                raw_url: format!("http://localhost{}", self.path),
                path_and_query: self.path.to_owned(),
                headers: req_headers,
                body: req_body,
            },
            response: Some(ResponseRecord {
                status: self.status,
                headers,
                body,
                content_decoded: false,
            }),
            har_issues: Vec::new(),
        }
    }
}

fn exchanges(list: &[Ex<'_>]) -> Vec<Exchange> {
    list.iter()
        .enumerate()
        .map(|(i, e)| e.build(i as u64))
        .collect()
}

fn infer(doc: &Value, list: &[Ex<'_>], opts: &DriftOptions) -> DriftReport {
    let spec = load(doc);
    let raw = raw_document(&spec).unwrap();
    let engine = Engine::new(Arc::new(spec.clone()), CheckOptions::default());
    let mut store = ShapeStore::new();
    for ex in exchanges(list) {
        if let Some(obs) = engine.check(&ex).observed_response_json {
            store.record(&obs);
        }
    }
    diff(&spec, &raw, &store, opts)
}

/// Rules reported for `list` against `doc`.
fn rules(doc: &Value, list: &[Ex<'_>]) -> Vec<RuleId> {
    let engine = Engine::new(Arc::new(load(doc)), CheckOptions::default());
    let mut out: Vec<RuleId> = exchanges(list)
        .iter()
        .flat_map(|ex| engine.check(ex).findings)
        .map(|f| f.rule)
        .collect();
    out.sort_by_key(|r| r.meta().code);
    out
}

fn patched(doc: &Value, ops: &[PatchOp]) -> Value {
    let mut out = doc.clone();
    apply(&mut out, ops).expect("ops must apply");
    out
}

fn paths(ops: &[PatchOp]) -> Vec<String> {
    ops.iter().map(|op| op.path().to_string()).collect()
}

fn skipped(report: &DriftReport, pointer: &str, reason: SkipReason) -> bool {
    report.skipped.contains(&Skipped {
        pointer: pointer.parse().unwrap(),
        reason,
    })
}

fn doc_with(schema: Value, openapi: &str) -> Value {
    json!({
        "openapi": openapi,
        "info": {"title": "t", "version": "1"},
        "paths": {"/r": {"get": {"responses": {"200": {
            "description": "ok",
            "content": {JSON: {"schema": schema}}
        }}}}}
    })
}

const SCHEMA: &str = "/paths/~1r/get/responses/200/content/application~1json/schema";

/// CR3-001: a component shared with a request body is never changed from response observations,
/// and the request contract (verification of an unobserved request) stays identical.
#[test]
fn shared_request_schema_is_left_untouched() {
    let shared = json!({"$ref": "#/components/schemas/Shared"});
    let mut doc = doc_with(shared.clone(), "3.1.0");
    doc["paths"]["/create"] = json!({"post": {
        "requestBody": {"required": true, "content": {JSON: {"schema": shared}}},
        "responses": {"201": {"description": "created"}}
    }});
    doc["components"] = json!({"schemas": {"Shared": {
        "type": "object",
        "properties": {"id": {"type": "integer"}},
        "required": ["id"]
    }}});

    let report = infer(&doc, &[Ex::get(200, "{}")], &DriftOptions::default());
    assert!(report.ops.is_empty(), "{:#?}", report.ops);
    assert!(skipped(
        &report,
        "/components/schemas/Shared",
        SkipReason::SharedWithRequest
    ));

    let control = [Ex::post("/create", json!({}))];
    let before = rules(&doc, &control);
    assert_eq!(before, vec![RuleId::ReqBodySchema]);
    assert_eq!(rules(&patched(&doc, &report.ops), &control), before);
}

/// CR3-001: response-only schemas reached through a shared component stay patchable, while a
/// nested component used by a parameter is protected (reachability follows `$ref`s).
#[test]
fn only_nodes_reachable_from_requests_are_protected() {
    let mut doc = doc_with(json!({"$ref": "#/components/schemas/Pet"}), "3.1.0");
    doc["paths"]["/r"]["get"]["parameters"] = json!([{
        "name": "owner", "in": "query", "schema": {"$ref": "#/components/schemas/Owner"}
    }]);
    doc["components"] = json!({"schemas": {
        "Pet": {"type": "object", "properties": {
            "id": {"type": "integer"},
            "owner": {"$ref": "#/components/schemas/Owner"}
        }},
        "Owner": {"type": "object", "properties": {"name": {"type": "string"}}}
    }});
    let report = infer(
        &doc,
        &[Ex::get(200, r#"{"id": 1.5, "owner": {"name": 7}}"#)],
        &DriftOptions::default(),
    );
    assert_eq!(
        paths(&report.ops),
        ["/components/schemas/Pet/properties/id/type"]
    );
    assert!(skipped(
        &report,
        "/components/schemas/Owner/properties/name",
        SkipReason::SharedWithRequest
    ));
}

/// CR3-004: bodies of one status but different media types are analyzed against their own
/// schema, independent of observation order.
#[test]
fn media_types_are_patched_separately() {
    let mut doc = doc_with(json!({"type": "string"}), "3.1.0");
    doc["paths"]["/r"]["get"]["responses"]["200"]["content"][VENDOR] =
        json!({"schema": {"type": "integer"}});

    // Both bodies conform: nothing to propose.
    let conforming = [Ex::get(200, "\"ok\""), Ex::get(200, "2").media(VENDOR)];
    assert!(
        infer(&doc, &conforming, &DriftOptions::default())
            .ops
            .is_empty()
    );

    let drift = [
        Ex::get(200, "\"ok\""),
        Ex::get(200, r#"{"value": 1}"#).media(VENDOR),
    ];
    let report = infer(&doc, &drift, &DriftOptions::default());
    let vendor = "/paths/~1r/get/responses/200/content/application~1vnd.review+json/schema/type";
    assert_eq!(paths(&report.ops), [vendor]);
    let reversed = [
        Ex::get(200, r#"{"value": 1}"#).media(VENDOR),
        Ex::get(200, "\"ok\""),
    ];
    assert_eq!(infer(&doc, &reversed, &DriftOptions::default()), report);
    assert!(rules(&doc, &drift).contains(&RuleId::ResBodySchema));
    assert!(rules(&patched(&doc, &report.ops), &drift).is_empty());
}

/// CR3-005: operations sharing one Path Item produce a single proposal per write target.
#[test]
fn shared_path_item_statuses_are_merged() {
    let mut doc = doc_with(json!({"type": "string"}), "3.1.0");
    let item = doc["paths"]["/r"].clone();
    doc["components"] = json!({"pathItems": {"Shared": item}});
    doc["paths"] = json!({
        "/a": {"$ref": "#/components/pathItems/Shared"},
        "/b": {"$ref": "#/components/pathItems/Shared"}
    });
    let list = [Ex::get(201, "1").at("/a"), Ex::get(201, "\"ok\"").at("/b")];
    let report = infer(&doc, &list, &DriftOptions::default());
    assert_eq!(
        report.ops,
        vec![PatchOp::Add {
            path: "/components/pathItems/Shared/get/responses/201"
                .parse()
                .unwrap(),
            value: json!({
                "description": "TODO (specwatch)",
                "content": {JSON: {"schema": {"type": ["string", "integer"]}}}
            }),
        }]
    );
    assert!(rules(&patched(&doc, &report.ops), &list).is_empty());
}

/// CR3-010: undocumented statuses are recorded without a body and for every status class; the
/// observed media type is kept.
#[test]
fn undocumented_statuses_do_not_depend_on_json_bodies() {
    let doc = doc_with(json!({"type": "string"}), "3.1.0");
    let list = [
        Ex::empty(204),
        Ex::get(404, r#"{"error": "x"}"#),
        Ex::get(201, r#"{"ok": true}"#).media(VENDOR),
    ];
    assert_eq!(
        rules(&doc, &list),
        vec![RuleId::ResStatusUndocumented; 3],
        "precondition"
    );
    let report = infer(&doc, &list, &DriftOptions::default());
    let responses = "/paths/~1r/get/responses";
    assert_eq!(
        report.ops,
        vec![
            PatchOp::Add {
                path: format!("{responses}/201").parse().unwrap(),
                value: json!({"description": "TODO (specwatch)", "content": {VENDOR: {"schema": {
                    "type": "object", "properties": {"ok": {"type": "boolean"}}
                }}}}),
            },
            PatchOp::Add {
                path: format!("{responses}/204").parse().unwrap(),
                value: json!({"description": "TODO (specwatch)"}),
            },
            PatchOp::Add {
                path: format!("{responses}/404").parse().unwrap(),
                value: json!({"description": "TODO (specwatch)"}),
            },
        ]
    );
    assert!(rules(&patched(&doc, &report.ops), &list).is_empty());
}

/// CR3-011: `--min-samples` counts the observations at each location, not the parent's.
#[test]
fn min_samples_uses_per_location_counts() {
    let doc = doc_with(
        json!({"type": "object", "properties": {"n": {
            "type": "object", "properties": {"a": {"type": "integer"}}, "required": ["a"]
        }}}),
        "3.1.0",
    );
    let opts = DriftOptions {
        min_samples: 3,
        ..DriftOptions::default()
    };
    let list = [
        Ex::get(200, r#"{"n": {}}"#),
        Ex::get(200, "{}"),
        Ex::get(200, "{}"),
    ];
    let report = infer(&doc, &list, &opts);
    assert!(report.ops.is_empty(), "{:#?}", report.ops);
    assert!(skipped(
        &report,
        &format!("{SCHEMA}/properties/n/required"),
        SkipReason::TooFewSamples
    ));
    // Three observations of `n` are enough.
    let enough = [
        Ex::get(200, r#"{"n": {}}"#),
        Ex::get(200, r#"{"n": {}}"#),
        Ex::get(200, r#"{"n": {"a": 1}}"#),
    ];
    assert_eq!(
        paths(&infer(&doc, &enough, &opts).ops),
        [format!("{SCHEMA}/properties/n/required")]
    );

    // The threshold also applies to type changes.
    let int = doc_with(json!({"type": "integer"}), "3.1.0");
    let report = infer(&int, &[Ex::get(200, "1.5")], &opts);
    assert!(report.ops.is_empty());
    assert!(skipped(
        &report,
        &format!("{SCHEMA}/type"),
        SkipReason::TooFewSamples
    ));
}

fn defaults() -> DriftOptions {
    DriftOptions::default()
}

fn op(kind: &str, path: &str, value: Option<Value>) -> PatchOp {
    let path = path.parse().unwrap();
    match (kind, value) {
        ("add", Some(value)) => PatchOp::Add { path, value },
        ("replace", Some(value)) => PatchOp::Replace { path, value },
        ("remove", None) => PatchOp::Remove { path },
        _ => unreachable!(),
    }
}

/// CR3-006: a new property at an open object position is documented as an annotation only, so
/// values that were valid there before stay valid (no narrowing).
#[test]
fn new_properties_at_open_positions_do_not_narrow() {
    for openapi in ["3.0.3", "3.1.0"] {
        let doc = doc_with(
            json!({"type": "object", "properties": {"id": {"type": "integer"}}}),
            openapi,
        );
        let report = infer(&doc, &[Ex::get(200, r#"{"id": 1, "x": "s"}"#)], &defaults());
        assert_eq!(
            report.ops,
            vec![op(
                "add",
                &format!("{SCHEMA}/properties/x"),
                Some(json!({"x-specwatch-observed": {"type": "string"}}))
            )],
            "{openapi}"
        );
        let after = patched(&doc, &report.ops);
        let control = [
            Ex::get(200, r#"{"id": 1, "x": 5}"#),
            Ex::get(200, r#"{"id": 1, "x": null}"#),
            Ex::get(200, r#"{"id": 1, "x": {"deep": [1]}}"#),
        ];
        assert!(rules(&doc, &control).is_empty(), "precondition {openapi}");
        assert!(rules(&after, &control).is_empty(), "narrowed {openapi}");
        // Converged: the annotated property is not proposed again.
        let again = infer(
            &after,
            &[Ex::get(200, r#"{"id": 1, "x": "s"}"#)],
            &defaults(),
        );
        assert!(again.ops.is_empty(), "{:#?}", again.ops);
    }
}

/// CR3-006: positions whose unknown names are constrained by other keywords are not changed;
/// they are reported only when the observed bodies actually failed verification.
#[test]
fn constrained_unknown_names_are_reported_not_patched() {
    let cases = [
        (
            json!({"type": "object", "additionalProperties": {"type": "integer"}}),
            r#"{"a": 1}"#,
            r#"{"a": "s"}"#,
            SCHEMA.to_owned(),
            SkipReason::DictionaryLike,
        ),
        (
            json!({"type": "object", "patternProperties": {"^a": {"type": "integer"}}}),
            r#"{"ab": 1}"#,
            r#"{"ab": "s"}"#,
            format!("{SCHEMA}/patternProperties"),
            SkipReason::UnsupportedKeyword,
        ),
        (
            json!({"type": "object", "properties": {"id": {"type": "integer"}},
                   "unevaluatedProperties": false}),
            r#"{"id": 1}"#,
            r#"{"id": 1, "x": 1}"#,
            format!("{SCHEMA}/unevaluatedProperties"),
            SkipReason::UnsupportedKeyword,
        ),
    ];
    for (schema, ok, bad, pointer, reason) in cases {
        let doc = doc_with(schema.clone(), "3.1.0");
        let quiet = infer(&doc, &[Ex::get(200, ok)], &defaults());
        assert_eq!(quiet, DriftReport::default(), "{schema}");
        let report = infer(&doc, &[Ex::get(200, ok), Ex::get(200, bad)], &defaults());
        assert!(report.ops.is_empty(), "{schema}: {:#?}", report.ops);
        assert!(skipped(&report, &pointer, reason), "{schema}: {report:#?}");
    }
    // `additionalProperties: false` keeps its own reason.
    let closed = doc_with(
        json!({"type": "object", "properties": {}, "additionalProperties": false}),
        "3.1.0",
    );
    let report = infer(&closed, &[Ex::get(200, r#"{"x": 1}"#)], &defaults());
    assert!(report.ops.is_empty());
    assert!(skipped(
        &report,
        &format!("{SCHEMA}/properties/x"),
        SkipReason::AdditionalPropertiesFalse
    ));
}

/// CR3-007: `null` follows the document version; `nullable` next to a 3.1 schema or `$ref` has
/// no effect and is not mistaken for an existing `null`.
#[test]
fn null_semantics_follow_the_document_version() {
    // 3.1: `nullable: true` is ignored by validation, so `null` goes into `type`.
    let doc = doc_with(json!({"type": "string", "nullable": true}), "3.1.0");
    let list = [Ex::get(200, "null")];
    assert_eq!(
        rules(&doc, &list),
        vec![RuleId::ResBodySchema],
        "precondition"
    );
    let report = infer(&doc, &list, &defaults());
    assert_eq!(
        report.ops,
        vec![op(
            "replace",
            &format!("{SCHEMA}/type"),
            Some(json!(["string", "null"]))
        )]
    );
    assert!(rules(&patched(&doc, &report.ops), &list).is_empty());

    // 3.1: a `nullable` sibling of `$ref` does not admit `null` either.
    let mut doc = doc_with(
        json!({"$ref": "#/components/schemas/S", "nullable": true}),
        "3.1.0",
    );
    doc["components"] = json!({"schemas": {"S": {"type": "string"}}});
    let report = infer(&doc, &list, &defaults());
    assert!(report.ops.is_empty());
    assert!(skipped(&report, SCHEMA, SkipReason::RefNeedsWrapping));

    // 3.0: an incompatible style never produces a 3.1-only `type` array.
    let doc30 = doc_with(json!({"type": "string"}), "3.0.3");
    let opts = DriftOptions {
        nullable_style: NullableStyle::TypeArray,
        ..defaults()
    };
    let report = infer(&doc30, &list, &opts);
    assert_eq!(
        report.ops,
        vec![op("add", &format!("{SCHEMA}/nullable"), Some(json!(true)))]
    );
    assert!(rules(&patched(&doc30, &report.ops), &list).is_empty());

    assert!(
        NullableStyle::TypeArray
            .check(OasVersion::V30 { patch: 3 })
            .is_err()
    );
    assert!(
        NullableStyle::Nullable
            .check(OasVersion::V31 { patch: 0 })
            .is_err()
    );
    assert!(
        NullableStyle::Auto
            .check(OasVersion::V30 { patch: 3 })
            .is_ok()
    );
    assert!(
        NullableStyle::Nullable
            .check(OasVersion::V30 { patch: 3 })
            .is_ok()
    );
    assert!(
        NullableStyle::TypeArray
            .check(OasVersion::V31 { patch: 0 })
            .is_ok()
    );
}

/// CR3-007: widening `integer` keeps the position of the other declared types.
#[test]
fn widened_integer_is_replaced_in_place() {
    let doc = doc_with(json!({"type": ["integer", "null"]}), "3.1.0");
    let report = infer(&doc, &[Ex::get(200, "1.5")], &defaults());
    assert_eq!(
        report.ops,
        vec![op(
            "replace",
            &format!("{SCHEMA}/type"),
            Some(json!(["number", "null"]))
        )]
    );
}

/// CR3-008: `enum` / `const` that would still reject the observed type block the change, which
/// is reported instead of being proposed as a fix.
#[test]
fn enumerations_block_type_changes() {
    let cases = [
        (
            json!({"type": "string", "enum": ["a", "b"]}),
            "null",
            "enum",
        ),
        (json!({"type": "integer", "enum": [1, 2]}), "1.5", "enum"),
        (json!({"type": "string", "const": "a"}), "1", "const"),
    ];
    for (schema, body, keyword) in cases {
        let doc = doc_with(schema.clone(), "3.1.0");
        let report = infer(&doc, &[Ex::get(200, body)], &defaults());
        assert!(report.ops.is_empty(), "{schema}: {:#?}", report.ops);
        assert!(
            skipped(
                &report,
                &format!("{SCHEMA}/{keyword}"),
                SkipReason::EnumConstraint
            ),
            "{schema}: {report:#?}"
        );
    }
    // An enumeration that already lists `null` does not block it.
    let doc = doc_with(json!({"type": "string", "enum": ["a", null]}), "3.1.0");
    let list = [Ex::get(200, "null")];
    let report = infer(&doc, &list, &defaults());
    assert_eq!(paths(&report.ops), [format!("{SCHEMA}/type")]);
    assert!(rules(&patched(&doc, &report.ops), &list).is_empty());
    // 3.0: `nullable: true` also admits `null` in `enum`, so the change is a real fix.
    let doc = doc_with(json!({"type": "string", "enum": ["a"]}), "3.0.3");
    let report = infer(&doc, &list, &defaults());
    assert_eq!(paths(&report.ops), [format!("{SCHEMA}/nullable")]);
    assert!(rules(&patched(&doc, &report.ops), &list).is_empty());
}

/// CR3-008: the `false` schema is never relaxed, and `prefixItems` is not analyzed.
#[test]
fn false_schemas_and_prefix_items_are_reported() {
    let doc = doc_with(
        json!({"type": "object", "properties": {"gone": false, "list": {"type": "array", "items": false}}}),
        "3.1.0",
    );
    let report = infer(
        &doc,
        &[Ex::get(200, r#"{"gone": 1, "list": [1]}"#)],
        &defaults(),
    );
    assert!(report.ops.is_empty(), "{:#?}", report.ops);
    for pointer in [
        format!("{SCHEMA}/properties/gone"),
        format!("{SCHEMA}/properties/list/items"),
    ] {
        assert!(
            skipped(&report, &pointer, SkipReason::FalseSchema),
            "{pointer}"
        );
    }

    let tuple = doc_with(
        json!({"type": "array", "prefixItems": [{"type": "integer"}], "items": {"type": "string"}}),
        "3.1.0",
    );
    let quiet = infer(&tuple, &[Ex::get(200, r#"[1, "a"]"#)], &defaults());
    assert_eq!(quiet, DriftReport::default());
    let report = infer(&tuple, &[Ex::get(200, r#"["a", 1]"#)], &defaults());
    assert!(report.ops.is_empty(), "{:#?}", report.ops);
    assert!(skipped(
        &report,
        &format!("{SCHEMA}/prefixItems"),
        SkipReason::UnsupportedKeyword
    ));
}

/// CR3-009: in 3.1, assertions next to `$ref` also apply, so the target alone is not widened;
/// annotations next to `$ref` (and every sibling in 3.0) are ignored.
#[test]
fn ref_siblings_follow_the_document_version() {
    let make = |openapi: &str, usage: Value| {
        let mut doc = doc_with(usage, openapi);
        doc["components"] = json!({"schemas": {"S": {"type": "integer"}}});
        doc
    };
    let list = [Ex::get(200, "1.5")];
    let target = "/components/schemas/S/type";

    let doc = make(
        "3.1.0",
        json!({"$ref": "#/components/schemas/S", "maximum": 3}),
    );
    let report = infer(&doc, &list, &defaults());
    assert!(report.ops.is_empty(), "{:#?}", report.ops);
    assert!(skipped(
        &report,
        &format!("{SCHEMA}/maximum"),
        SkipReason::UnsupportedKeyword
    ));

    let doc = make(
        "3.1.0",
        json!({"$ref": "#/components/schemas/S", "allOf": [{"minimum": 0}]}),
    );
    let report = infer(&doc, &list, &defaults());
    assert!(report.ops.is_empty());
    assert!(skipped(&report, SCHEMA, SkipReason::Composite));

    for (openapi, usage) in [
        (
            "3.1.0",
            json!({"$ref": "#/components/schemas/S", "description": "annotated"}),
        ),
        (
            "3.0.3",
            json!({"$ref": "#/components/schemas/S", "maximum": 0}),
        ),
    ] {
        let doc = make(openapi, usage);
        let report = infer(&doc, &list, &defaults());
        assert_eq!(paths(&report.ops), [target], "{openapi}");
        assert!(
            rules(&patched(&doc, &report.ops), &list).is_empty(),
            "{openapi}"
        );
    }
}

/// CR3-014: an OpenAPI 3.0 type union is recorded once, merged with an existing record, and
/// always reported as unresolved; a second inference proposes nothing.
#[test]
fn type_unions_in_30_converge_and_stay_visible() {
    let doc = doc_with(json!({"type": "string"}), "3.0.3");
    let list = [Ex::get(200, "\"a\""), Ex::get(200, "1")];
    let report = infer(&doc, &list, &defaults());
    let ext = format!("{SCHEMA}/x-specwatch-observed-types");
    assert_eq!(
        report.ops,
        vec![op("add", &ext, Some(json!(["string", "integer"])))]
    );
    assert!(skipped(
        &report,
        &format!("{SCHEMA}/type"),
        SkipReason::TypeUnionUnsupported
    ));

    let after = patched(&doc, &report.ops);
    let again = infer(&after, &list, &defaults());
    assert!(again.ops.is_empty(), "{:#?}", again.ops);
    assert!(skipped(
        &again,
        &format!("{SCHEMA}/type"),
        SkipReason::TypeUnionUnsupported
    ));

    let more = infer(&after, &[Ex::get(200, "true")], &defaults());
    assert_eq!(
        more.ops,
        vec![op(
            "add",
            &ext,
            Some(json!(["string", "integer", "boolean"]))
        )]
    );
}

/// CR3-015: a new 3.0 response that only saw empty arrays still gets the required `items`.
#[test]
fn empty_arrays_in_30_get_items() {
    let doc = doc_with(json!({"type": "string"}), "3.0.3");
    let list = [Ex::get(201, "[]")];
    let report = infer(&doc, &list, &defaults());
    assert_eq!(
        report.ops,
        vec![op(
            "add",
            "/paths/~1r/get/responses/201",
            Some(
                json!({"description": "TODO (specwatch)", "content": {JSON: {"schema": {
                    "type": "array", "items": {}
                }}}})
            )
        )]
    );
    assert!(rules(&patched(&doc, &report.ops), &list).is_empty());
    // 3.1 has no such requirement.
    let report = infer(
        &doc_with(json!({"type": "string"}), "3.1.0"),
        &list,
        &defaults(),
    );
    assert_eq!(
        report.ops[0],
        op(
            "add",
            "/paths/~1r/get/responses/201",
            Some(
                json!({"description": "TODO (specwatch)", "content": {JSON: {"schema": {
                    "type": "array"
                }}}})
            )
        )
    );
}

/// CR3-019: structures that are not analyzed are reported only when the bodies observed there
/// failed verification, and never when body drift kinds are excluded with `--only`.
#[test]
fn unanalyzed_structures_are_reported_only_on_violations() {
    let doc = doc_with(
        json!({"oneOf": [{"type": "string"}, {"type": "integer"}]}),
        "3.1.0",
    );
    assert_eq!(
        infer(&doc, &[Ex::get(200, "\"a\"")], &defaults()),
        DriftReport::default()
    );
    let report = infer(&doc, &[Ex::get(200, "true")], &defaults());
    assert!(report.ops.is_empty());
    assert!(skipped(&report, SCHEMA, SkipReason::Composite));

    let status_only = DriftOptions {
        only: [specwatch_core::infer::DriftKind::Status].into(),
        ..defaults()
    };
    assert_eq!(
        infer(&doc, &[Ex::get(200, "true")], &status_only),
        DriftReport::default()
    );
}
