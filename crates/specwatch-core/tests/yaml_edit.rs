//! YAML Edit equivalence PBT (`docs/roadmap.md` §5-4), comment-retention snapshot, and
//! hand-written independent YAML fixture tests.
//!
//! Specs are rendered as block YAML decorated with trailing and full-line comments, drift
//! patches are inferred from drifting traffic, and the surgical text edit must:
//!
//! - succeed (block-style input never needs the RFC 6902 fallback),
//! - re-parse to exactly the value obtained by applying the same ops with `json_patch`,
//! - keep every comment that was not on a removed line.

mod common;

use common::{Rng, arb_case, build_exchanges, exchange, load_named, observe, spec_value};
use proptest::prelude::*;
use serde_json::{Value, json};
use specwatch_core::infer::{DriftOptions, diff, raw_document};
use specwatch_core::patch::emit::emit_block_map;
use specwatch_core::patch::{EditError, PatchOp, apply, edit_yaml, unified_diff};
use specwatch_core::source::SourceFile;
use specwatch_core::traffic::Exchange;

/// Renders `doc` as block YAML and sprinkles comments on lines that drift patches never delete
/// (sequence items and `required:` entries may be removed together with their comments).
fn decorated_yaml(doc: &Value, seed: u64) -> (String, Vec<String>) {
    let plain = emit_block_map(doc.as_object().unwrap(), 0, "\n");
    let mut rng = Rng(seed | 1);
    let mut out = String::new();
    let mut comments = Vec::new();
    for (idx, line) in plain.lines().enumerate() {
        let trimmed = line.trim_start();
        let removable = trimmed.starts_with("- ") || trimmed.starts_with("required:");
        if !removable && rng.chance(25) {
            let indent = " ".repeat(rng.below(8) as usize);
            let comment = format!("# note {idx}");
            out.push_str(&format!("{indent}{comment}\n"));
            comments.push(comment);
        }
        if !removable && rng.chance(25) {
            let comment = format!("# trailing {idx}");
            out.push_str(&format!("{line}   {comment}\n"));
            comments.push(comment);
        } else {
            out.push_str(line);
            out.push('\n');
        }
        if rng.chance(5) {
            out.push('\n');
        }
    }
    (out, comments)
}

fn yaml_ops(text: &str, exchanges: &[Exchange]) -> Vec<PatchOp> {
    let spec = load_named("pbt.yaml", text);
    let raw = raw_document(&spec).unwrap();
    let (store, _, _) = observe(spec.clone(), exchanges);
    diff(&spec, &raw, &store, &DriftOptions::default()).ops
}

fn check_equivalence(
    openapi: &str,
    schema: &common::SimpleSchema,
    seeds: &[(u64, u16)],
    deco: u64,
) {
    let doc = spec_value(openapi, &common::schema_json(schema));
    let (text, comments) = decorated_yaml(&doc, deco);
    let exchanges = build_exchanges(schema, seeds);
    let ops = yaml_ops(&text, &exchanges);

    let spec = load_named("pbt.yaml", &text);
    let original = raw_document(&spec).unwrap();
    assert_eq!(
        original, doc,
        "decorated YAML must parse to the source value"
    );

    let edited = edit_yaml(&spec.source, &original, &ops)
        .unwrap_or_else(|err| panic!("surgical edit failed: {err}\nops: {ops:#?}\n---\n{text}"));

    let mut expected = original.clone();
    apply(&mut expected, &ops).unwrap();
    let reparsed = raw_document(&load_named("pbt.yaml", &edited)).unwrap();
    assert_eq!(reparsed, expected, "edited:\n{edited}");

    for comment in &comments {
        assert!(
            edited.contains(comment.as_str()),
            "lost `{comment}`:\n{edited}"
        );
    }
}

proptest! {
    #[test]
    fn yaml_edit_matches_json_patch_openapi_31((schema, seeds, deco) in arb_case()) {
        check_equivalence("3.1.0", &schema, &seeds, deco);
    }

    #[test]
    fn yaml_edit_matches_json_patch_openapi_30((schema, seeds, deco) in arb_case()) {
        check_equivalence("3.0.3", &schema, &seeds, deco);
    }
}

const COMMENTED_SPEC: &str = "\
# Pet store (hand-written, comments must survive patching)
openapi: 3.1.0
info:
  title: Pets   # display name
  version: '1'
paths:
  /r:
    get:
      responses:
        '200':
          description: ok
          content:
            application/json:
              schema:
                # the pet object
                type: object
                properties:
                  id:
                    type: integer   # numeric id
                  name:
                    type: string
                    description: 日本語の説明
                required:
                  - id
                  - name   # sometimes missing
                # end of pet
";

#[test]
fn comments_survive_patch_snapshot() {
    let exchanges = vec![
        exchange(0, 200, &json!({"id": 1, "name": "a"})),
        exchange(1, 200, &json!({"id": 2.5, "tag": "x"})),
        exchange(2, 201, &json!({"id": 3})),
    ];
    let ops = yaml_ops(COMMENTED_SPEC, &exchanges);
    let spec = load_named("pets.yaml", COMMENTED_SPEC);
    let raw = raw_document(&spec).unwrap();
    let edited = edit_yaml(&spec.source, &raw, &ops).unwrap();
    for line in COMMENTED_SPEC.lines().filter(|l| l.contains('#')) {
        let comment = &line[line.find('#').unwrap()..];
        if !comment.contains("sometimes missing") {
            assert!(edited.contains(comment), "lost `{comment}`");
        }
    }
    insta::assert_snapshot!(unified_diff(COMMENTED_SPEC, &edited, "pets.yaml"));
}

#[test]
fn handwritten_yaml_crlf_and_no_trailing_newline() {
    let yaml = "# header\r\nschema:\r\n  type: 'integer' # inline\r\n  properties:\r\n    id:\r\n      type: integer";
    let (source, value) = SourceFile::parse("crlf.yaml", yaml).unwrap();
    let edited = edit_yaml(
        &source,
        &value,
        &[
            PatchOp::Replace {
                path: "/schema/type".parse().unwrap(),
                value: json!(["integer", "null"]),
            },
            PatchOp::Add {
                path: "/schema/properties/tag".parse().unwrap(),
                value: json!({"type": "string"}),
            },
        ],
    )
    .unwrap();
    assert_eq!(
        edited,
        "# header\r\nschema:\r\n  type: [integer, \"null\"] # inline\r\n  properties:\r\n    id:\r\n      type: integer\r\n    tag:\r\n      type: string"
    );
}

#[test]
fn handwritten_yaml_bom_doc_marker_quoted_scalar_and_multibyte() {
    let yaml = "\u{feff}---\n# 日本語コメント\nschema:\n  description: \"ペット情報\"\n  type: \"string\" # 引用符スカラー\n  properties:\n    name:\n      type: string # 名前\n";
    let (source, value) = SourceFile::parse("bom.yaml", yaml).unwrap();
    let edited = edit_yaml(
        &source,
        &value,
        &[
            PatchOp::Replace {
                path: "/schema/type".parse().unwrap(),
                value: json!(["string", "null"]),
            },
            PatchOp::Add {
                path: "/schema/properties/age".parse().unwrap(),
                value: json!({"type": "integer"}),
            },
        ],
    )
    .unwrap();
    assert_eq!(
        edited,
        "\u{feff}---\n# 日本語コメント\nschema:\n  description: \"ペット情報\"\n  type: [string, \"null\"] # 引用符スカラー\n  properties:\n    name:\n      type: string # 名前\n    age:\n      type: integer\n"
    );
}

#[test]
fn handwritten_yaml_anchor_and_merge_key_are_protected() {
    let yaml = "base: &defaults\n  type: string\nschema:\n  <<: *defaults\n  properties:\n    id:\n      type: integer\n";
    let (source, value) = SourceFile::parse("merge.yaml", yaml).unwrap();
    let err = edit_yaml(
        &source,
        &value,
        &[PatchOp::Add {
            path: "/schema/nullable".parse().unwrap(),
            value: json!(true),
        }],
    )
    .unwrap_err();
    assert!(matches!(err, EditError::Unsupported { .. }), "{err:?}");
}

#[test]
fn quoted_scalar_edits_keep_comments_after_escaped_quotes() {
    for scalar in [
        r#"'it''s # in the value'"#,
        r#""say \"hello\" # in the value""#,
    ] {
        let yaml = format!("name: {scalar}  # preserve this\r\n");
        let (source, value) = SourceFile::parse("quoted.yaml", yaml.as_str()).unwrap();
        let edited = edit_yaml(
            &source,
            &value,
            &[PatchOp::Replace {
                path: "/name".parse().unwrap(),
                value: json!("new"),
            }],
        )
        .unwrap();
        assert_eq!(edited, "name: new  # preserve this\r\n");
    }
}

#[test]
fn inserts_at_root_with_bom_and_cr_line_breaks() {
    let yaml = "\u{feff}first: value\r# comment\r";
    let (source, value) = SourceFile::parse("cr.yaml", yaml).unwrap();
    let edited = edit_yaml(
        &source,
        &value,
        &[PatchOp::Add {
            path: "/second".parse().unwrap(),
            value: json!(2),
        }],
    )
    .unwrap();
    assert_eq!(edited, "\u{feff}first: value\rsecond: 2\r# comment\r");
}
