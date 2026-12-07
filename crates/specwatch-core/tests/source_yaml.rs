use serde_json::{Value, json};
use specwatch_core::pointer::JsonPointer;
use specwatch_core::source::{LoadLimits, NodeKind, SourceError, SourceFile, Span};

fn load_str(name: &str, doc: &str, limits: LoadLimits) -> Result<(SourceFile, Value), SourceError> {
    SourceFile::parse_with_limits(name, doc, limits)
}

fn ptr(s: &str) -> JsonPointer {
    s.parse().expect("valid JSON Pointer")
}

fn span_of(source: &SourceFile, pointer: &JsonPointer) -> Option<Span> {
    source.spans.get(pointer).map(|info| info.value_span)
}

fn slice(source: &SourceFile, span: Span) -> Option<&str> {
    source.text.get(span.start..span.end)
}

#[test]
fn yaml_1_2_core_schema_scalars_and_stringified_keys() {
    let doc = r#"
openapi: 3.1.0
flags:
  t1: true
  t2: True
  t3: TRUE
  f1: false
  f2: False
  f3: FALSE
  yes_str: yes
  no_str: no
  on_str: on
  off_str: off
nulls:
  n1: null
  n2: Null
  n3: NULL
  n4: ~
  n5:
numbers:
  dec: 42
  neg: -7
  oct: 0o755
  hex: 0x1a
  flt: 3.5
  sci: 1.5e2
quoted:
  q_true: "true"
  q_num: '123'
  tag_str: !!str 456
  lit: |
    true
responses:
  200:
    description: ok
"#;

    let (source, value) = load_str("spec.yaml", doc, LoadLimits::default()).unwrap();

    assert_eq!(value["openapi"], json!("3.1.0"));

    assert_eq!(value["flags"]["t1"], json!(true));
    assert_eq!(value["flags"]["t2"], json!(true));
    assert_eq!(value["flags"]["t3"], json!(true));
    assert_eq!(value["flags"]["f1"], json!(false));
    assert_eq!(value["flags"]["f2"], json!(false));
    assert_eq!(value["flags"]["f3"], json!(false));
    assert_eq!(value["flags"]["yes_str"], json!("yes"));
    assert_eq!(value["flags"]["no_str"], json!("no"));
    assert_eq!(value["flags"]["on_str"], json!("on"));
    assert_eq!(value["flags"]["off_str"], json!("off"));

    assert_eq!(value["nulls"]["n1"], Value::Null);
    assert_eq!(value["nulls"]["n2"], Value::Null);
    assert_eq!(value["nulls"]["n3"], Value::Null);
    assert_eq!(value["nulls"]["n4"], Value::Null);
    assert_eq!(value["nulls"]["n5"], Value::Null);

    assert_eq!(value["numbers"]["dec"], json!(42));
    assert_eq!(value["numbers"]["neg"], json!(-7));
    assert_eq!(value["numbers"]["oct"], json!(493));
    assert_eq!(value["numbers"]["hex"], json!(26));
    assert_eq!(value["numbers"]["flt"], json!(3.5));
    assert_eq!(value["numbers"]["sci"], json!(150.0));

    assert_eq!(value["quoted"]["q_true"], json!("true"));
    assert_eq!(value["quoted"]["q_num"], json!("123"));
    assert_eq!(value["quoted"]["tag_str"], json!("456"));
    assert_eq!(value["quoted"]["lit"], json!("true\n"));

    assert_eq!(value["responses"]["200"]["description"], json!("ok"));
    let ptr = ptr("/responses/200/description");
    let span = span_of(&source, &ptr).expect("span recorded");
    assert_eq!(slice(&source, span), Some("ok"));
}

#[test]
fn multibyte_utf8_spans_and_line_col_are_exact() {
    let doc = "openapi: 3.1.0\ninfo:\n  title: 日本語API\n  description: ペット管理\n";
    let (source, value) = load_str("ja.yaml", doc, LoadLimits::default()).unwrap();

    assert_eq!(value["info"]["title"], json!("日本語API"));
    assert_eq!(value["info"]["description"], json!("ペット管理"));

    let desc_ptr = ptr("/info/description");
    let info = source.spans.get(&desc_ptr).expect("description info");
    assert_eq!(slice(&source, info.value_span), Some("ペット管理"));
    assert_eq!(slice(&source, info.key_span.unwrap()), Some("description"));
    assert_eq!(
        source.lines.line_col(&source.text, info.value_span.start),
        (4, 16)
    );
    assert_eq!(
        source
            .lines
            .line_col(&source.text, info.key_span.unwrap().start),
        (4, 3)
    );
}

#[test]
fn node_styles_distinguish_block_and_flow_collections() {
    let doc = r#"
block_map:
  a: 1
flow_map: { a: 1 }
anchored_flow_map: &afm { b: 2 }
block_seq:
  - 1
  - 2
flow_seq: [1, 2]
"#;

    let (source, _) = load_str("styles.yaml", doc, LoadLimits::default()).unwrap();

    assert_eq!(
        source.spans.get(&JsonPointer::root()).unwrap().kind,
        NodeKind::BlockMap
    );
    assert_eq!(
        source.spans.get(&ptr("/block_map")).unwrap().kind,
        NodeKind::BlockMap
    );
    assert_eq!(
        source.spans.get(&ptr("/flow_map")).unwrap().kind,
        NodeKind::FlowMap
    );
    assert_eq!(
        source.spans.get(&ptr("/anchored_flow_map")).unwrap().kind,
        NodeKind::FlowMap
    );
    assert_eq!(
        source.spans.get(&ptr("/block_seq")).unwrap().kind,
        NodeKind::BlockSeq
    );
    assert_eq!(
        source.spans.get(&ptr("/flow_seq")).unwrap().kind,
        NodeKind::FlowSeq
    );
    assert_eq!(
        source.spans.get(&ptr("/block_map/a")).unwrap().kind,
        NodeKind::Scalar
    );
}

#[test]
fn json_input_preserves_key_order_and_records_spans() {
    let json_doc = r#"{"z": 1, "a": [10, 20], "m": {"nested": true}}"#;
    let (source, value) = load_str("spec.json", json_doc, LoadLimits::default()).unwrap();

    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, vec!["z", "a", "m"]);
    assert_eq!(
        source.spans.get(&JsonPointer::root()).unwrap().kind,
        NodeKind::FlowMap
    );
    let nested_ptr = ptr("/m/nested");
    assert_eq!(
        slice(&source, span_of(&source, &nested_ptr).unwrap()),
        Some("true")
    );
}

#[test]
fn duplicate_keys_return_both_spans() {
    let doc = "a: 1\nb: 2\na: 3\n";
    let err = load_str("dup.yaml", doc, LoadLimits::default()).unwrap_err();
    match err {
        SourceError::DuplicateKey { key, first, second } => {
            assert_eq!(key, "a");
            assert_eq!(&doc[first.offset()..first.offset() + first.len()], "a");
            assert_eq!(&doc[second.offset()..second.offset() + second.len()], "a");
            assert!(first.offset() < second.offset());
        }
        other => panic!("expected DuplicateKey, got {other:?}"),
    }
}

#[test]
fn aliases_and_merge_keys_respect_precedence_and_set_via_alias() {
    let doc = r#"
first: &first
  a: 1
  b: from_first
second: &second
  b: from_second
  c: 3
merged:
  <<: [*first, *second]
  a: 99
  d: 4
aliased: *first
"#;

    let (source, value) = load_str("merge.yaml", doc, LoadLimits::default()).unwrap();

    assert_eq!(value["merged"]["a"], json!(99));
    assert_eq!(value["merged"]["b"], json!("from_first"));
    assert_eq!(value["merged"]["c"], json!(3));
    assert_eq!(value["merged"]["d"], json!(4));

    assert!(!source.spans.get(&ptr("/merged/a")).unwrap().via_alias);
    assert!(!source.spans.get(&ptr("/merged/d")).unwrap().via_alias);
    assert!(source.spans.get(&ptr("/merged/b")).unwrap().via_alias);
    assert!(source.spans.get(&ptr("/merged/c")).unwrap().via_alias);
    assert!(source.spans.get(&ptr("/aliased")).unwrap().via_alias);
    assert!(source.spans.get(&ptr("/aliased/a")).unwrap().via_alias);
}

#[test]
fn alias_bomb_hits_expansion_limit() {
    let doc = r#"
a: &a [1, 1, 1, 1]
b: &b [*a, *a, *a, *a]
c: &c [*b, *b, *b, *b]
d: &d [*c, *c, *c, *c]
e: [*d, *d, *d, *d]
"#;

    let limits = LoadLimits {
        max_alias_expansions: 50,
        ..LoadLimits::default()
    };
    let err = load_str("bomb.yaml", doc, limits).unwrap_err();
    assert!(matches!(
        err,
        SourceError::AliasLimitExceeded { limit: 50, .. }
    ));
}

/// CR-017: only a plain `<<` is a merge key; JSON keys and quoted YAML keys are ordinary keys.
#[test]
fn quoted_merge_key_is_an_ordinary_key() {
    let json = r#"{"properties": {"<<": {"type": "integer"}, "name": {"type": "string"}}}"#;
    let (_, value) = load_str("spec.json", json, LoadLimits::default()).unwrap();
    assert_eq!(
        value["properties"],
        json!({"<<": {"type": "integer"}, "name": {"type": "string"}})
    );

    let yaml = "base: &b {type: integer}\nquoted:\n  \"<<\": *b\n  '<<x': 1\nmerged:\n  <<: *b\n";
    let (_, value) = load_str("spec.yaml", yaml, LoadLimits::default()).unwrap();
    assert_eq!(
        value["quoted"],
        json!({"<<": {"type": "integer"}, "<<x": 1})
    );
    assert_eq!(value["merged"], json!({"type": "integer"}));

    // A quoted `<<` next to a real merge key is not a duplicate key.
    let yaml = "base: &b {a: 1}\nboth:\n  \"<<\": literal\n  <<: *b\n";
    let (_, value) = load_str("spec.yaml", yaml, LoadLimits::default()).unwrap();
    assert_eq!(value["both"], json!({"<<": "literal", "a": 1}));
}

/// CR-017: a merged mapping's own keys win over what it merges in turn.
#[test]
fn nested_merge_respects_inner_explicit_keys() {
    let yaml = "schema:\n  <<:\n    <<: {type: integer, format: int32}\n    type: string\n";
    let (_, value) = load_str("spec.yaml", yaml, LoadLimits::default()).unwrap();
    assert_eq!(
        value["schema"],
        json!({"type": "string", "format": "int32"})
    );

    // Outer explicit keys still win over every merged level.
    let yaml = "schema:\n  <<:\n    <<: {type: integer}\n    type: string\n  type: boolean\n";
    let (_, value) = load_str("spec.yaml", yaml, LoadLimits::default()).unwrap();
    assert_eq!(value["schema"]["type"], json!("boolean"));
}

/// CR-025: CR-only and CRLF line breaks must advance the line number like LF does.
#[test]
fn cr_and_crlf_line_breaks_produce_correct_line_col() {
    let doc = "description: 日本語\rsecond: value\r";
    let (source, value) = load_str("cr.yaml", doc, LoadLimits::default()).unwrap();
    assert_eq!(value["second"], json!("value"));
    let span = span_of(&source, &ptr("/second")).unwrap();
    assert_eq!(slice(&source, span), Some("value"));
    assert_eq!(source.lines.line_col(&source.text, span.start), (2, 9));

    let doc = "a: 1\r\nb: two\r\n\r\nc: 3\r\n";
    let (source, _) = load_str("crlf.yaml", doc, LoadLimits::default()).unwrap();
    let span = span_of(&source, &ptr("/b")).unwrap();
    assert_eq!(source.lines.line_col(&source.text, span.start), (2, 4));
    let span = span_of(&source, &ptr("/c")).unwrap();
    assert_eq!(source.lines.line_col(&source.text, span.start), (4, 4));
}

/// CR-028: the size limit is enforced before any per-character table is built.
#[test]
fn oversized_input_is_rejected_before_indexing() {
    let limits = LoadLimits {
        max_bytes: 8,
        ..LoadLimits::default()
    };
    assert!(matches!(
        load_str("big.yaml", "key: 123456789\n", limits),
        Err(SourceError::InputTooLarge { actual: 15, max: 8 })
    ));
}

#[test]
fn rejects_empty_multiple_docs_non_finite_float_and_excess_depth() {
    assert!(matches!(
        load_str("empty.yaml", "   # only comment\n", LoadLimits::default()),
        Err(SourceError::EmptyDocument)
    ));

    assert!(matches!(
        load_str(
            "multi.yaml",
            "---\na: 1\n---\nb: 2\n",
            LoadLimits::default()
        ),
        Err(SourceError::MultipleDocuments { .. })
    ));

    assert!(matches!(
        load_str("inf.yaml", "x: .inf\n", LoadLimits::default()),
        Err(SourceError::InvalidScalar { .. })
    ));
    assert!(matches!(
        load_str("nan.yaml", "x: .nan\n", LoadLimits::default()),
        Err(SourceError::InvalidScalar { .. })
    ));

    let limits = LoadLimits {
        max_depth: 3,
        ..LoadLimits::default()
    };
    assert!(matches!(
        load_str("deep.yaml", "a: { b: { c: { d: 1 } } }\n", limits),
        Err(SourceError::DepthLimitExceeded { limit: 3, .. })
    ));
}
