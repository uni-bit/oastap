//! Shared generators and helpers for patch property tests.
#![allow(dead_code)]

use std::sync::Arc;

use bytes::Bytes;
use proptest::prelude::*;
use serde_json::{Map, Value, json};
use specwatch_core::check::{CheckOptions, Engine, RuleId};
use specwatch_core::infer::{DriftOptions, DriftReport, ShapeStore, diff, raw_document};
use specwatch_core::patch::PatchOp;
use specwatch_core::pointer::JsonPointer;
use specwatch_core::spec::{ExternalRefPolicy, LoadOptions, Spec};
use specwatch_core::traffic::{
    CapturedBody, Exchange, ExchangeOrigin, RequestRecord, ResponseRecord,
};

#[derive(Debug, Clone)]
pub enum SimpleSchema {
    Str,
    Int,
    Num,
    Bool,
    Obj(Vec<(String, SimpleSchema, bool)>),
    Arr(Box<SimpleSchema>),
}

pub fn arb_simple_schema() -> impl Strategy<Value = SimpleSchema> {
    let leaf = prop_oneof![
        Just(SimpleSchema::Str),
        Just(SimpleSchema::Int),
        Just(SimpleSchema::Num),
        Just(SimpleSchema::Bool),
    ];
    leaf.prop_recursive(3, 16, 4, |inner| {
        prop_oneof![
            prop::collection::btree_map("[a-d]", (inner.clone(), any::<bool>()), 0..4).prop_map(
                |m| SimpleSchema::Obj(m.into_iter().map(|(k, (s, r))| (k, s, r)).collect())
            ),
            inner.prop_map(|s| SimpleSchema::Arr(Box::new(s))),
        ]
    })
}

pub fn schema_json(s: &SimpleSchema) -> Value {
    match s {
        SimpleSchema::Str => json!({"type": "string"}),
        SimpleSchema::Int => json!({"type": "integer"}),
        SimpleSchema::Num => json!({"type": "number"}),
        SimpleSchema::Bool => json!({"type": "boolean"}),
        SimpleSchema::Arr(items) => json!({"type": "array", "items": schema_json(items)}),
        SimpleSchema::Obj(props) => {
            let mut out = Map::new();
            out.insert("type".into(), json!("object"));
            if !props.is_empty() {
                let map: Map<String, Value> = props
                    .iter()
                    .map(|(k, s, _)| (k.clone(), schema_json(s)))
                    .collect();
                out.insert("properties".into(), Value::Object(map));
            }
            let required: Vec<&String> = props.iter().filter(|p| p.2).map(|p| &p.0).collect();
            if !required.is_empty() {
                out.insert("required".into(), json!(required));
            }
            Value::Object(out)
        }
    }
}

/// Deterministic xorshift RNG so instance generation is a pure function of a proptest seed.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

pub fn random_primitive(rng: &mut Rng) -> Value {
    match rng.below(6) {
        0 => json!("s"),
        1 => json!(rng.below(9)),
        2 => json!(rng.below(9) as f64 + 0.5),
        3 => json!(true),
        4 => json!({}),
        _ => json!([]),
    }
}

pub fn instance(s: &SimpleSchema, rng: &mut Rng) -> Value {
    if rng.chance(8) {
        return Value::Null;
    }
    if rng.chance(8) {
        return random_primitive(rng);
    }
    match s {
        SimpleSchema::Str => json!(format!("v{}", rng.below(3))),
        SimpleSchema::Int => json!(rng.below(100)),
        SimpleSchema::Num => json!(rng.below(100) as f64 + 0.25),
        SimpleSchema::Bool => json!(rng.chance(50)),
        SimpleSchema::Arr(items) => {
            let n = rng.below(4);
            Value::Array((0..n).map(|_| instance(items, rng)).collect())
        }
        SimpleSchema::Obj(props) => {
            let mut out = Map::new();
            for (name, sub, required) in props {
                let include = if *required {
                    !rng.chance(15)
                } else {
                    rng.chance(60)
                };
                if include {
                    out.insert(name.clone(), instance(sub, rng));
                }
            }
            if rng.chance(20) {
                let key = ["x", "y", "z"][rng.below(3) as usize];
                let value = if rng.chance(30) {
                    json!({"q": rng.below(5), "r": null})
                } else {
                    random_primitive(rng)
                };
                out.insert(key.to_owned(), value);
            }
            Value::Object(out)
        }
    }
}

pub fn spec_text(openapi: &str, schema: &Value) -> String {
    spec_value(openapi, schema).to_string()
}

pub fn spec_value(openapi: &str, schema: &Value) -> Value {
    json!({
        "openapi": openapi,
        "info": {"title": "pbt", "version": "1"},
        "paths": {
            "/r": {
                "get": {
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {"application/json": {"schema": schema}}
                        }
                    }
                }
            }
        }
    })
}

pub fn load(text: &str) -> Spec {
    load_named("pbt.json", text)
}

pub fn load_named(name: &str, text: &str) -> Spec {
    Spec::load_from_str(
        name,
        text,
        &LoadOptions {
            base_path: None,
            external_refs: ExternalRefPolicy::Error,
            lenient_spec: false,
            validate_formats: false,
        },
    )
    .expect("generated spec must load")
}

pub fn exchange(seq: u64, status: u16, body: &Value) -> Exchange {
    Exchange {
        seq,
        origin: ExchangeOrigin::Har {
            file: 0,
            entry: u32::try_from(seq).unwrap(),
        },
        request: RequestRecord {
            method: http::Method::GET,
            raw_url: "http://localhost/r".into(),
            path_and_query: "/r".into(),
            headers: Vec::new(),
            body: CapturedBody::Empty,
        },
        response: Some(ResponseRecord {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: CapturedBody::Complete(Bytes::from(serde_json::to_vec(body).unwrap())),
            content_decoded: false,
        }),
        har_issues: Vec::new(),
    }
}

/// Runs the engine and returns `(store, body-schema violations, undocumented-status findings)`.
pub fn observe(spec: Spec, exchanges: &[Exchange]) -> (ShapeStore, usize, usize) {
    let engine = Engine::new(Arc::new(spec), CheckOptions::default());
    let mut store = ShapeStore::new();
    let mut schema_violations = 0;
    let mut undocumented = 0;
    for ex in exchanges {
        let outcome = engine.check(ex);
        schema_violations += outcome
            .findings
            .iter()
            .filter(|f| f.rule == RuleId::ResBodySchema)
            .count();
        undocumented += outcome
            .findings
            .iter()
            .filter(|f| f.rule == RuleId::ResStatusUndocumented)
            .count();
        if let Some(obs) = outcome.observed_response_json {
            store.record(&obs);
        }
    }
    (store, schema_violations, undocumented)
}

/// Specification pointers of the `SW-RES-BODY-SCHEMA` findings the exchanges produce.
pub fn schema_violation_pointers(spec: Spec, exchanges: &[Exchange]) -> Vec<JsonPointer> {
    let engine = Engine::new(Arc::new(spec), CheckOptions::default());
    exchanges
        .iter()
        .flat_map(|ex| engine.check(ex).findings)
        .filter(|f| f.rule == RuleId::ResBodySchema)
        .map(|f| f.location.spec_pointer.unwrap_or_else(JsonPointer::root))
        .collect()
}

pub fn drift_report(text: &str, exchanges: &[Exchange]) -> (DriftReport, Value) {
    let spec = load(text);
    let raw = raw_document(&spec).unwrap();
    let (store, _, _) = observe(spec.clone(), exchanges);
    (diff(&spec, &raw, &store, &DriftOptions::default()), raw)
}

pub fn drift_ops(text: &str, exchanges: &[Exchange]) -> (Vec<PatchOp>, Value) {
    let (report, raw) = drift_report(text, exchanges);
    (report.ops, raw)
}

pub fn arb_case() -> impl Strategy<Value = (SimpleSchema, Vec<(u64, u16)>, u64)> {
    (
        arb_simple_schema(),
        prop::collection::vec(
            (
                any::<u64>(),
                prop_oneof![5 => Just(200u16), 1 => Just(201u16)],
            ),
            1..=8,
        ),
        any::<u64>(),
    )
}

pub fn build_exchanges(schema: &SimpleSchema, seeds: &[(u64, u16)]) -> Vec<Exchange> {
    seeds
        .iter()
        .enumerate()
        .map(|(i, (seed, status))| {
            let mut rng = Rng(seed | 1);
            exchange(i as u64, *status, &instance(schema, &mut rng))
        })
        .collect()
}

pub fn shuffled(exchanges: &[Exchange], seed: u64) -> Vec<Exchange> {
    let mut out = exchanges.to_vec();
    let mut rng = Rng(seed | 1);
    for i in (1..out.len()).rev() {
        let j = rng.below(i as u64 + 1) as usize;
        out.swap(i, j);
    }
    out
}
