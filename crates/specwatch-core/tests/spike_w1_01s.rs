//! Day 1 spike tests (W1-01s):
//! 1. Verify `saphyr-parser` `Marker::index()` unit (character index vs UTF-8 byte offset).
//! 2. Verify `jsonschema` (`default-features = false`) `Registry` API for OpenAPI document refs,
//!    recursive schemas, and blocking of external HTTP `$ref`s.
//! 3. Measure pre-compilation time for a 500-operation OpenAPI document.
//! 4. Inspect `ValidationError` path accessors (`instance_path`, `evaluation_path`).

use std::time::Instant;

use jsonschema::{Draft, Registry};
use saphyr_parser::{Event, Parser};
use serde_json::{Map, Value, json};

fn build_char_to_byte(src: &str) -> Vec<usize> {
    let mut map: Vec<usize> = src.char_indices().map(|(byte_idx, _)| byte_idx).collect();
    map.push(src.len());
    map
}

#[test]
fn spike_saphyr_marker_index_is_char_based() {
    let yaml = "openapi: 3.1.0\ninfo:\n  title: 日本語API\n  description: ペット管理\n";
    let char_to_byte = build_char_to_byte(yaml);

    let mut found_desc_key = None;
    let mut found_desc_val = None;

    for item in Parser::new_from_str(yaml) {
        let (event, span) = item.expect("valid YAML should parse");
        if let Event::Scalar(val, _, _, _) = event {
            if val == "description" {
                found_desc_key = Some(span);
            } else if val == "ペット管理" {
                found_desc_val = Some(span);
            }
        }
    }

    let key_span = found_desc_key.expect("description key should exist");
    let val_span = found_desc_val.expect("description value should exist");

    let key_byte_start = yaml
        .find("description")
        .expect("description substring exists");
    assert_ne!(
        key_span.start.index(),
        key_byte_start,
        "Marker::index() after multibyte UTF-8 differs from UTF-8 byte offset"
    );

    let sliced_key =
        &yaml[char_to_byte[key_span.start.index()]..char_to_byte[key_span.end.index()]];
    let sliced_val =
        &yaml[char_to_byte[val_span.start.index()]..char_to_byte[val_span.end.index()]];
    assert_eq!(sliced_key, "description");
    assert_eq!(sliced_val, "ペット管理");
}

#[test]
fn spike_jsonschema_registry_partial_ref_recursive_and_no_network() {
    let openapi_doc = json!({
        "openapi": "3.1.0",
        "info": { "title": "Spike", "version": "1.0.0" },
        "paths": {
            "/nodes": {
                "post": {
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/Node" }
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
                    "required": ["id", "name"],
                    "properties": {
                        "id": { "type": "integer" },
                        "name": { "type": "string" },
                        "children": {
                            "type": "array",
                            "items": { "$ref": "#/components/schemas/Node" }
                        }
                    }
                }
            }
        }
    });

    let registry = Registry::new()
        .draft(Draft::Draft202012)
        .add("specwatch:///request.json", &openapi_doc)
        .expect("OpenAPI document should be added to registry")
        .prepare()
        .expect("registry should prepare");

    let wrapper = json!({
        "$ref": "specwatch:///request.json#/paths/~1nodes/post/requestBody/content/application~1json/schema"
    });
    let validator = jsonschema::options()
        .with_draft(Draft::Draft202012)
        .with_registry(&registry)
        .build(&wrapper)
        .expect("partial schema wrapper should compile");

    let valid = json!({
        "id": 1,
        "name": "root",
        "children": [
            { "id": 2, "name": "leaf", "children": [] }
        ]
    });
    assert!(validator.is_valid(&valid));

    let invalid = json!({
        "id": 1,
        "name": "root",
        "children": [
            { "id": "not-an-int", "name": "broken" }
        ]
    });
    let errors: Vec<_> = validator.iter_errors(&invalid).collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].instance_path().to_string(), "/children/0/id");
    assert!(!errors[0].evaluation_path().to_string().is_empty());
    assert!(!errors[0].to_string().is_empty());

    // Principle P3: external HTTP $ref must fail without making network requests.
    let external_ref = json!({
        "$ref": "https://example.invalid/external.json"
    });
    let external_result = jsonschema::options()
        .with_draft(Draft::Draft202012)
        .build(&external_ref);
    assert!(
        external_result.is_err(),
        "external HTTP $ref must be rejected with default-features = false"
    );
}

#[test]
fn spike_jsonschema_compile_500_operations() {
    let mut paths = Map::new();
    for i in 0..500 {
        paths.insert(
            format!("/resources/op_{i}"),
            json!({
                "get": {
                    "responses": {
                        "200": {
                            "description": "ok",
                            "content": {
                                "application/json": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["id", "item"],
                                        "properties": {
                                            "id": { "type": "integer" },
                                            "item": { "$ref": "#/components/schemas/Item" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }),
        );
    }

    let doc = json!({
        "openapi": "3.1.0",
        "info": { "title": "Large", "version": "1.0.0" },
        "paths": Value::Object(paths),
        "components": {
            "schemas": {
                "Item": {
                    "type": "object",
                    "required": ["name", "tags"],
                    "properties": {
                        "name": { "type": "string" },
                        "tags": {
                            "type": "array",
                            "items": { "type": "string" }
                        }
                    }
                }
            }
        }
    });

    let start = Instant::now();
    let registry = Registry::new()
        .draft(Draft::Draft202012)
        .add("specwatch:///response.json", &doc)
        .expect("large doc should register")
        .prepare()
        .expect("large registry should prepare");

    let mut validators = Vec::with_capacity(500);
    for i in 0..500 {
        let ptr = format!(
            "specwatch:///response.json#/paths/~1resources~1op_{i}/get/responses/200/content/application~1json/schema"
        );
        let wrapper = json!({ "$ref": ptr });
        let validator = jsonschema::options()
            .with_draft(Draft::Draft202012)
            .with_registry(&registry)
            .build(&wrapper)
            .expect("operation schema should compile");
        validators.push(validator);
    }
    let elapsed = start.elapsed();

    eprintln!(
        "[W1-01s] compiled {} validators in {:?}",
        validators.len(),
        elapsed
    );
    assert_eq!(validators.len(), 500);
    assert!(validators[0].is_valid(&json!({
        "id": 42,
        "item": { "name": "widget", "tags": ["a", "b"] }
    })));
}
