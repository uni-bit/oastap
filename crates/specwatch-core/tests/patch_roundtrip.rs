//! Patch Round-trip PBT (`docs/roadmap.md` §5-3).
//!
//! Random simple schemas (`object` / `array` / primitives, depth <= 3) are paired with 1..=8
//! response bodies containing deliberate drift (unknown properties, `null`, widened types,
//! missing required properties, undocumented `201`). Properties checked:
//!
//! - **Order independence**: any permutation of the observations yields identical `PatchOp`s.
//! - **Convergence**: after applying the patch, re-verifying the same exchanges reports zero
//!   `SW-RES-BODY-SCHEMA` findings outside the nodes reported as `type_union_unsupported`
//!   (OpenAPI 3.0 cannot express a type union), and zero `SW-RES-STATUS-UNDOCUMENTED`.
//! - **Idempotence**: a second inference over the patched specification proposes nothing.
//! - **Contract preservation**: every response that was valid before the patch is still valid
//!   after it (patches only widen; see review finding CR3-006).

mod common;

use std::sync::Arc;

use common::{
    Rng, SimpleSchema, arb_case, build_exchanges, drift_ops, drift_report, exchange, instance,
    load, observe, schema_json, schema_violation_pointers, shuffled, spec_text,
};
use proptest::prelude::*;
use serde_json::{Value, json};
use specwatch_core::check::{CheckOptions, Engine, RuleId};
use specwatch_core::infer::SkipReason;
use specwatch_core::patch::{PatchOp, apply};
use specwatch_core::pointer::JsonPointer;
use specwatch_core::traffic::Exchange;

fn check_roundtrip(openapi: &str, schema: &SimpleSchema, seeds: &[(u64, u16)], perm: u64) {
    let text = spec_text(openapi, &schema_json(schema));
    let exchanges = build_exchanges(schema, seeds);

    // Order independence.
    let (report, raw) = drift_report(&text, &exchanges);
    let (ops_shuffled, _) = drift_ops(&text, &shuffled(&exchanges, perm));
    assert_eq!(
        report.ops, ops_shuffled,
        "PatchOps depend on observation order"
    );
    let ops = report.ops;

    // Convergence: only nodes whose type union cannot be written may still fail.
    let unexpressible: Vec<JsonPointer> = report
        .skipped
        .iter()
        .filter(|s| s.reason == SkipReason::TypeUnionUnsupported)
        .filter_map(|s| s.pointer.parent().map(|(node, _)| node))
        .collect();
    let mut patched = raw;
    apply(&mut patched, &ops).expect("generated patch must apply");
    let (_, _, undocumented) = observe(load(&patched.to_string()), &exchanges);
    for residual in schema_violation_pointers(load(&patched.to_string()), &exchanges) {
        assert!(
            unexpressible.iter().any(|node| residual.starts_with(node)),
            "SW-RES-BODY-SCHEMA remains at {residual}\nops: {ops:#?}\npatched: {patched:#}"
        );
    }
    assert_eq!(undocumented, 0, "undocumented status remains after patch");

    // Idempotence: a second inference over the patched spec proposes nothing new.
    let (ops_again, _) = drift_ops(&patched.to_string(), &exchanges);
    assert!(
        ops_again.is_empty(),
        "patch did not converge: {ops_again:#?}"
    );
}

fn check_contract_preserved(
    openapi: &str,
    schema: &SimpleSchema,
    seeds: &[(u64, u16)],
    controls: &[u64],
) {
    let text = spec_text(openapi, &schema_json(schema));
    let (ops, raw) = drift_ops(&text, &build_exchanges(schema, seeds));
    let mut patched = raw;
    apply(&mut patched, &ops).expect("generated patch must apply");
    let before = Engine::new(Arc::new(load(&text)), CheckOptions::default());
    let after = Engine::new(
        Arc::new(load(&patched.to_string())),
        CheckOptions::default(),
    );
    let schema_ok = |engine: &Engine, ex: &Exchange| {
        !engine
            .check(ex)
            .findings
            .iter()
            .any(|f| f.rule == RuleId::ResBodySchema)
    };
    for (i, seed) in controls.iter().enumerate() {
        let body = instance(schema, &mut Rng(seed | 1));
        let ex = exchange(1000 + i as u64, 200, &body);
        if schema_ok(&before, &ex) {
            assert!(
                schema_ok(&after, &ex),
                "valid response rejected after patch: {body}\nops: {ops:#?}"
            );
        }
    }
}

proptest! {
    #[test]
    fn patch_preserves_existing_contract_openapi_31(
        (schema, seeds, _) in arb_case(),
        controls in prop::collection::vec(any::<u64>(), 1..=16),
    ) {
        check_contract_preserved("3.1.0", &schema, &seeds, &controls);
    }

    #[test]
    fn patch_preserves_existing_contract_openapi_30(
        (schema, seeds, _) in arb_case(),
        controls in prop::collection::vec(any::<u64>(), 1..=16),
    ) {
        check_contract_preserved("3.0.3", &schema, &seeds, &controls);
    }

    #[test]
    fn patch_roundtrip_converges_openapi_31((schema, seeds, perm) in arb_case()) {
        check_roundtrip("3.1.0", &schema, &seeds, perm);
    }

    #[test]
    fn patch_roundtrip_converges_openapi_30((schema, seeds, perm) in arb_case()) {
        check_roundtrip("3.0.3", &schema, &seeds, perm);
    }
}

#[test]
fn drift_fixture_produces_expected_ops() {
    let schema = SimpleSchema::Obj(vec![
        ("a".into(), SimpleSchema::Int, true),
        ("b".into(), SimpleSchema::Str, true),
    ]);
    let text = spec_text("3.1.0", &schema_json(&schema));
    let exchanges = vec![
        exchange(0, 200, &json!({"a": 1, "b": "x"})),
        exchange(1, 200, &json!({"a": 1.5, "b": null, "extra": true})),
        exchange(2, 200, &json!({"a": 2})),
        exchange(3, 201, &json!({"id": 7})),
    ];
    let (ops, _) = drift_ops(&text, &exchanges);
    let rendered: Vec<Value> = ops.iter().map(PatchOp::to_value).collect();
    let base = "/paths/~1r/get/responses";
    let schema_ptr = format!("{base}/200/content/application~1json/schema");
    assert_eq!(
        rendered,
        vec![
            json!({"op": "add", "path": format!("{schema_ptr}/properties/extra"), "value": {"x-specwatch-observed": {"type": "boolean"}}}),
            json!({"op": "remove", "path": format!("{schema_ptr}/required/1")}),
            json!({"op": "replace", "path": format!("{schema_ptr}/properties/a/type"), "value": "number"}),
            json!({"op": "replace", "path": format!("{schema_ptr}/properties/b/type"), "value": ["string", "null"]}),
            json!({"op": "add", "path": format!("{base}/201"), "value": {
                "description": "TODO (specwatch)",
                "content": {"application/json": {"schema": {"type": "object", "properties": {"id": {"type": "integer"}}}}}
            }}),
        ]
    );
}
