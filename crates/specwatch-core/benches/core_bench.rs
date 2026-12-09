//! Criterion micro-benchmarks for `specwatch-core` hot paths:
//! - `router_match`: 1,000-template segment trie lookup
//! - `validate_small_json`: full `Engine::check` on a small JSON response
//! - `infer_join`: `Shape` join-semilattice merge of nested objects
//! - `decode_body`: pure-Rust `flate2` gzip body decoding

use std::fmt::Write as _;
use std::hint::black_box;
use std::io::Write as _;
use std::sync::Arc;

use bytes::Bytes;
use criterion::{Criterion, criterion_group, criterion_main};
use flate2::Compression;
use flate2::write::GzEncoder;
use http::Method;
use serde_json::json;
use specwatch_core::check::{CheckOptions, Engine};
use specwatch_core::infer::Shape;
use specwatch_core::spec::{LoadOptions, Spec};
use specwatch_core::traffic::{
    CapturedBody, Exchange, ExchangeOrigin, RequestRecord, ResponseRecord, decode_body,
};

fn build_large_router_spec(count: usize) -> Spec {
    let mut yaml = String::from(
        "openapi: 3.1.0\ninfo:\n  title: Bench\n  version: '1'\nservers:\n  - url: http://localhost/v1\npaths:\n",
    );
    for idx in 0..count {
        let _ = writeln!(
            yaml,
            "  /res{idx}/{{id}}/detail:\n    get:\n      parameters:\n        - name: id\n          in: path\n          required: true\n          schema:\n            type: string\n      responses:\n        '200':\n          description: ok"
        );
    }
    Spec::load_from_str("bench-router.yaml", yaml.as_str(), &LoadOptions::default())
        .expect("large router spec loads")
}

fn bench_router_match(c: &mut Criterion) {
    let spec = build_large_router_spec(1_000);
    c.bench_function("router_match_1000", |b| {
        b.iter(|| {
            spec.router.match_request(
                black_box(&Method::GET),
                black_box("/v1/res742/abc-123/detail"),
                black_box(&spec.base_paths),
            )
        });
    });
}

fn bench_validate_small_json(c: &mut Criterion) {
    let yaml = r#"
openapi: 3.1.0
info:
  title: Petstore
  version: '1.0'
servers:
  - url: http://localhost/v1
paths:
  /pets/{petId}:
    get:
      parameters:
        - name: petId
          in: path
          required: true
          schema:
            type: integer
      responses:
        '200':
          description: ok
          content:
            application/json:
              schema:
                type: object
                required: [id, name]
                properties:
                  id:
                    type: integer
                  name:
                    type: string
                  tags:
                    type: array
                    items:
                      type: string
"#;
    let spec = Arc::new(
        Spec::load_from_str("pet.yaml", yaml, &LoadOptions::default()).expect("spec loads"),
    );
    let engine = Engine::new(spec, CheckOptions::default());
    let exchange = Exchange {
        seq: 0,
        origin: ExchangeOrigin::Proxy { conn: 1 },
        request: RequestRecord {
            method: Method::GET,
            raw_url: "/v1/pets/42".to_owned(),
            path_and_query: "/v1/pets/42".to_owned(),
            headers: Vec::new(),
            body: CapturedBody::Empty,
        },
        response: Some(ResponseRecord {
            status: 200,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: CapturedBody::Complete(Bytes::from_static(
                br#"{"id":42,"name":"Milo","tags":["dog","friendly"]}"#,
            )),
            content_decoded: false,
        }),
        har_issues: Vec::new(),
    };

    c.bench_function("validate_small_json", |b| {
        b.iter(|| engine.check(black_box(&exchange)));
    });
}

fn bench_infer_join(c: &mut Criterion) {
    let left = Shape::of(&json!({
        "id": 1,
        "name": "Milo",
        "meta": { "active": true, "score": 10 },
        "tags": ["a", "b"]
    }));
    let right = Shape::of(&json!({
        "id": 2,
        "name": null,
        "meta": { "active": true, "score": 9.5, "region": "jp" },
        "tags": ["c"],
        "extra": "drift"
    }));

    c.bench_function("infer_join", |b| {
        b.iter(|| black_box(&left).join(black_box(&right)));
    });
}

fn bench_decode_body(c: &mut Criterion) {
    let payload = br#"{"id":42,"name":"Milo","tags":["dog","friendly"],"active":true}"#;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(payload).unwrap();
    let compressed = encoder.finish().unwrap();

    c.bench_function("decode_body_gzip", |b| {
        b.iter(|| {
            decode_body(
                black_box(&compressed),
                black_box(Some("gzip")),
                black_box(1024 * 1024),
            )
            .expect("gzip decode succeeds")
        });
    });
}

criterion_group!(
    benches,
    bench_router_match,
    bench_validate_small_json,
    bench_infer_join,
    bench_decode_body
);
criterion_main!(benches);
