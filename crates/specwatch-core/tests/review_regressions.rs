//! Regression tests for the Week 1 adversarial review findings that need the public pipeline
//! (spec loading -> engine -> aggregate -> report).

use std::sync::Arc;

use bytes::Bytes;
use http::Method;
use serde_json::Value;
use specwatch_core::aggregate::{Aggregate, FinishOptions};
use specwatch_core::check::{CheckOptions, CheckOutcome, Engine, RuleId};
use specwatch_core::report::model::{Report, ReportResult};
use specwatch_core::spec::{LoadOptions, Spec};
use specwatch_core::traffic::{
    CapturedBody, Exchange, ExchangeOrigin, RequestRecord, ResponseRecord,
};

fn load(yaml: &str) -> Arc<Spec> {
    Arc::new(
        Spec::load_from_str("spec.yaml", yaml, &LoadOptions::default())
            .unwrap_or_else(|err| panic!("spec failed to load: {err:?}")),
    )
}

fn exchange(
    seq: u64,
    method: Method,
    path_and_query: &str,
    status: u16,
    response_headers: &[(&str, &str)],
    response_body: CapturedBody,
) -> Exchange {
    Exchange {
        seq,
        origin: ExchangeOrigin::Har {
            file: 0,
            entry: u32::try_from(seq).unwrap(),
        },
        request: RequestRecord {
            method,
            raw_url: format!("http://localhost{path_and_query}"),
            path_and_query: path_and_query.to_owned(),
            headers: Vec::new(),
            body: CapturedBody::Empty,
        },
        response: Some(ResponseRecord {
            content_decoded: false,
            status,
            headers: response_headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            body: response_body,
        }),
        har_issues: Vec::new(),
    }
}

fn report_for(spec: &Arc<Spec>, outcomes: Vec<CheckOutcome>, opts: &FinishOptions) -> Report {
    let mut agg = Aggregate::new();
    for outcome in outcomes {
        agg.absorb(outcome, false);
    }
    agg.finish(spec, opts)
}

const NEGATIVE_SPEC: &str = r#"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /p:
    get:
      parameters:
        - {name: q, in: query, required: true, schema: {type: string}}
      responses:
        "200": {description: ok}
        "500": {description: boom}
"#;

/// CR-020: the group's `accepted_invalid_request` flag must be the OR of its members, whatever
/// the order in which the exchanges were absorbed.
#[test]
fn accepted_invalid_request_is_or_aggregated() {
    let spec = load(NEGATIVE_SPEC);
    let engine = Engine::new(Arc::clone(&spec), CheckOptions::default());

    let rejected = engine.check(&exchange(
        0,
        Method::GET,
        "/p",
        500,
        &[],
        CapturedBody::Empty,
    ));
    let accepted = engine.check(&exchange(
        1,
        Method::GET,
        "/p",
        200,
        &[],
        CapturedBody::Empty,
    ));

    for outcomes in [
        vec![rejected.clone(), accepted.clone()],
        vec![accepted.clone(), rejected.clone()],
    ] {
        let report = report_for(&spec, outcomes, &FinishOptions::default());
        let missing: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.rule == RuleId::ReqParamMissing.meta().code)
            .collect();
        assert_eq!(missing.len(), 1, "{:?}", report.findings);
        assert_eq!(missing[0].occurrences, 2);
        assert_eq!(
            missing[0].details.get("accepted_invalid_request"),
            Some(&Value::Bool(true)),
            "{:?}",
            missing[0]
        );
    }

    // A group where no exchange was accepted keeps no flag.
    let report = report_for(&spec, vec![rejected], &FinishOptions::default());
    assert!(
        report
            .findings
            .iter()
            .all(|f| !f.details.contains_key("accepted_invalid_request"))
    );
}

const THREE_OPS: &str = r#"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /a: {get: {responses: {"200": {description: ok}}}}
  /b: {get: {responses: {"200": {description: ok}}}}
  /c: {get: {responses: {"200": {description: ok}}}}
"#;

/// CR-027: 2 of 3 operations is 66.666…%, which is below `--min-coverage 66.67` even though the
/// report rounds it to 66.67 for display.
#[test]
fn coverage_threshold_uses_unrounded_ratio() {
    let spec = load(THREE_OPS);
    let engine = Engine::new(Arc::clone(&spec), CheckOptions::default());
    let outcomes = vec![
        engine.check(&exchange(
            0,
            Method::GET,
            "/a",
            200,
            &[],
            CapturedBody::Empty,
        )),
        engine.check(&exchange(
            1,
            Method::GET,
            "/b",
            200,
            &[],
            CapturedBody::Empty,
        )),
    ];

    let finish = |min: f64| {
        report_for(
            &spec,
            outcomes.clone(),
            &FinishOptions {
                min_coverage: Some(min),
                min_response_coverage: Some(min),
                ..FinishOptions::default()
            },
        )
    };

    let report = finish(66.67);
    assert!((report.coverage.operations.percent - 66.67).abs() < 1e-9);
    assert_eq!(report.summary.result, ReportResult::Fail);
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|f| f.rule == RuleId::CovBelowThreshold.meta().code)
            .count(),
        2
    );

    let report = finish(66.66);
    assert_eq!(
        report.summary.result,
        ReportResult::Pass,
        "{:?}",
        report.findings
    );
}

/// CR-024: `model/example+json` is JSON, so its body is schema-validated rather than skipped as
/// an unsupported media type.
#[test]
fn non_application_json_suffix_body_is_validated() {
    let spec = load(
        r#"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /m:
    get:
      responses:
        "200":
          description: ok
          content:
            model/example+json:
              schema: {type: object}
"#,
    );
    assert!(spec.warnings.is_empty(), "{:?}", spec.warnings);
    let engine = Engine::new(Arc::clone(&spec), CheckOptions::default());
    let out = engine.check(&exchange(
        0,
        Method::GET,
        "/m",
        200,
        &[("content-type", "model/example+json")],
        CapturedBody::Complete(Bytes::from_static(b"[]")),
    ));
    let rules: Vec<_> = out.findings.iter().map(|f| f.rule).collect();
    assert_eq!(rules, vec![RuleId::ResBodySchema]);
}

/// CR-028: an oversized spec file is rejected after reading at most `max_bytes + 1` bytes.
#[test]
fn spec_file_read_is_bounded() {
    let path = std::env::temp_dir().join(format!(
        "specwatch-cr028-{}-{:?}.yaml",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&path, "openapi: 3.1.0\ninfo: {title: t, version: '1'}\n").unwrap();

    let err = specwatch_core::spec::read_spec_file(&path, 8).unwrap_err();
    assert!(
        matches!(
            err,
            specwatch_core::spec::SpecError::Source(
                specwatch_core::source::SourceError::InputTooLarge { max: 8, .. }
            )
        ),
        "{err:?}"
    );
    let text = specwatch_core::spec::read_spec_file(&path, 1024).unwrap();
    assert!(text.starts_with("openapi"));
    std::fs::remove_file(&path).unwrap();
}

const INTEGER_BODY_SPEC: &str = r#"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /n:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: {type: integer}
"#;

fn read_har(json: &str) -> Result<Vec<Exchange>, specwatch_core::traffic::HarError> {
    let mut seq = 0;
    specwatch_core::traffic::read_har_reader(
        json.as_bytes(),
        "test.har",
        0,
        &mut seq,
        &specwatch_core::traffic::HarReadOptions::default(),
    )
    .map(|res| res.exchanges)
}

fn har_with_entry(entry: &str) -> String {
    format!(r#"{{"log": {{"version": "1.2", "entries": [{entry}]}}}}"#)
}

fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn check_har(spec: &Arc<Spec>, json: &str) -> Vec<CheckOutcome> {
    let engine = Engine::new(Arc::clone(spec), CheckOptions::default());
    read_har(json)
        .unwrap()
        .iter()
        .map(|ex| engine.check(ex))
        .collect()
}

fn rules(outcome: &CheckOutcome) -> Vec<RuleId> {
    outcome.findings.iter().map(|f| f.rule).collect()
}

/// CR-015: HAR `content.text` without `encoding` is already decoded; it must be validated as is
/// instead of being gunzipped again (which hid the broken JSON behind an info finding).
#[test]
fn har_decoded_text_is_not_decoded_again() {
    let spec = load(INTEGER_BODY_SPEC);
    let har = har_with_entry(
        r#"{"request": {"method": "GET", "url": "http://x/n", "headers": []},
            "response": {"status": 200, "bodySize": 7,
              "headers": [{"name": "Content-Type", "value": "application/json"},
                          {"name": "Content-Encoding", "value": "gzip"}],
              "content": {"size": 7, "mimeType": "application/json", "text": "invalid"}}}"#,
    );
    let out = check_har(&spec, &har);
    assert_eq!(rules(&out[0]), vec![RuleId::ResBodyUnparseable]);

    let har = har.replace("invalid", "42");
    assert!(check_har(&spec, &har)[0].findings.is_empty());
}

/// CR-015: base64 HAR bodies are wire bytes; every concatenated gzip member must be read.
#[test]
fn har_base64_gzip_reads_all_members() {
    use base64::Engine as _;
    let spec = load(INTEGER_BODY_SPEC);
    let mut body = gzip(b"{}");
    body.extend(gzip(b"{}"));
    let encoded = base64::engine::general_purpose::STANDARD.encode(body);
    let har = har_with_entry(&format!(
        r#"{{"request": {{"method": "GET", "url": "http://x/n", "headers": []}},
            "response": {{"status": 200, "bodySize": 10,
              "headers": [{{"name": "Content-Type", "value": "application/json"}},
                          {{"name": "Content-Encoding", "value": "gzip"}}],
              "content": {{"size": 4, "mimeType": "application/json", "text": "{encoded}", "encoding": "base64"}}}}}}"#
    ));
    assert_eq!(
        rules(&check_har(&spec, &har)[0]),
        vec![RuleId::ResBodyUnparseable]
    );
}

/// CR-015: an unknown `content.encoding` is reported instead of being read as plain text.
#[test]
fn har_unknown_content_encoding_is_reported() {
    let spec = load(INTEGER_BODY_SPEC);
    let har = har_with_entry(
        r#"{"request": {"method": "GET", "url": "http://x/n", "headers": []},
            "response": {"status": 200, "bodySize": 2,
              "headers": [{"name": "Content-Type", "value": "application/json"}],
              "content": {"size": 2, "mimeType": "application/json", "text": "42", "encoding": "bogus"}}}"#,
    );
    let out = check_har(&spec, &har);
    assert_eq!(rules(&out[0]), vec![RuleId::HarEntryIncomplete]);
    assert!(out[0].findings[0].message.contains("bogus"));
}

/// CR-016: required HAR structure and HTTP values are validated, and a BOM is tolerated.
#[test]
fn har_structure_and_values_are_validated() {
    assert!(read_har(r#"{"log": {"version": "1.2"}}"#).is_err());

    let spec = load(INTEGER_BODY_SPEC);
    let bad_method = har_with_entry(
        r#"{"request": {"method": "G ET", "url": "http://x/n", "headers": []},
            "response": {"status": 200, "bodySize": 0, "headers": [], "content": {"size": 0}}}"#,
    );
    let out = check_har(&spec, &bad_method);
    assert_eq!(rules(&out[0]), vec![RuleId::HarEntryIncomplete]);
    assert_eq!(out[0].findings[0].exchange.method, "G ET");
    assert!(out[0].matched_operation.is_none());

    let bad_status = har_with_entry(
        r#"{"request": {"method": "GET", "url": "http://x/n", "headers": []},
            "response": {"status": 99, "bodySize": 0, "headers": [], "content": {"size": 0}}}"#,
    );
    let outcomes = check_har(&spec, &bad_status);
    assert_eq!(rules(&outcomes[0]), vec![RuleId::HarEntryIncomplete]);
    assert_eq!(outcomes[0].undocumented_status, None);
    let report = report_for(&spec, outcomes, &FinishOptions::default());
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(
        json["coverage"]["items"][0]["undocumented_statuses"],
        serde_json::json!([])
    );

    let with_bom = format!(
        "\u{FEFF}{}",
        har_with_entry(
            r#"{"request": {"method": "GET", "url": "http://x/n", "headers": []},
                "response": {"status": 200, "bodySize": 2, "headers": [],
                  "content": {"size": 2, "mimeType": "application/json", "text": "42"}}}"#
        )
    );
    let out = check_har(&spec, &with_bom);
    assert!(out[0].findings.is_empty(), "{:?}", out[0].findings);
}

/// CR-019: capture problems are reported even when the route does not match, and a body that
/// was not captured is not reported as an unparseable body.
#[test]
fn har_incomplete_findings_do_not_depend_on_routing() {
    let spec = load(INTEGER_BODY_SPEC);
    let unmatched = har_with_entry(
        r#"{"request": {"method": "GET", "url": "http://x/elsewhere", "headers": []},
            "response": {"status": 0, "bodySize": 0, "headers": [], "content": {"size": 0}}}"#,
    );
    let out = check_har(&spec, &unmatched);
    assert_eq!(
        rules(&out[0]),
        vec![RuleId::RouteUndocumentedPath, RuleId::HarEntryIncomplete]
    );

    let not_captured = har_with_entry(
        r#"{"request": {"method": "GET", "url": "http://x/n", "headers": []},
            "response": {"status": 200, "bodySize": 10,
              "headers": [{"name": "Content-Type", "value": "application/json"}]}}"#,
    );
    let out = check_har(&spec, &not_captured);
    assert_eq!(rules(&out[0]), vec![RuleId::HarEntryIncomplete]);
    assert!(out[0].findings[0].message.contains("not captured"));

    let empty = har_with_entry(
        r#"{"request": {"method": "GET", "url": "http://x/n", "headers": []},
            "response": {"status": 200, "bodySize": 0,
              "headers": [{"name": "Content-Type", "value": "application/json"}]}}"#,
    );
    let out = check_har(&spec, &empty);
    assert_eq!(rules(&out[0]), vec![RuleId::ResBodyUnparseable]);
}

/// CR-010: an invalid 3.0 exclusive bound is a spec error (exit 3) with a source span.
#[test]
fn invalid_v30_exclusive_bound_is_a_spec_error() {
    let yaml = r#"
openapi: 3.0.3
info: {title: t, version: "1"}
paths:
  /n:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: {type: number, minimum: 1, exclusiveMinimum: "oops"}
"#;
    let err = Spec::load_from_str("spec.yaml", yaml, &LoadOptions::default()).unwrap_err();
    match err {
        specwatch_core::spec::SpecError::InvalidStructure { pointer, span, .. } => {
            assert!(pointer.ends_with("/schema/exclusiveMinimum"), "{pointer}");
            assert!(span.is_some());
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

fn load_error(yaml: &str) -> specwatch_core::spec::SpecError {
    match Spec::load_from_str("spec.yaml", yaml, &LoadOptions::default()) {
        Ok(_) => panic!("spec unexpectedly loaded:\n{yaml}"),
        Err(err) => err,
    }
}

fn spec_with(paths: &str, components: &str) -> String {
    format!(
        "openapi: 3.1.0\ninfo: {{title: t, version: \"1\"}}\npaths:\n{paths}\ncomponents:\n{components}\n"
    )
}

const PLAIN_PATHS: &str = r#"  /p:
    get:
      responses:
        "200": {description: ok}"#;

/// CR-008: a `$ref` whose value is not a string is a spec error, in structural and schema
/// positions alike.
#[test]
fn non_string_refs_are_spec_errors() {
    use specwatch_core::spec::SpecError;

    let structural = spec_with(
        r#"  /p:
    get:
      responses:
        "200": {$ref: 42, description: OK}"#,
        "  schemas: {}",
    );
    match load_error(&structural) {
        SpecError::InvalidStructure { pointer, span, .. } => {
            assert_eq!(pointer, "/paths/~1p/get/responses/200/$ref");
            assert!(span.is_some());
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let schema = spec_with(
        r#"  /p:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: {$ref: [a]}"#,
        "  schemas: {}",
    );
    match load_error(&schema) {
        SpecError::InvalidStructure { pointer, .. } => {
            assert!(pointer.ends_with("/schema/$ref"), "{pointer}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

/// CR-008: declared components are checked for local reference integrity even when no
/// operation uses them.
#[test]
fn unused_components_are_checked_for_reference_integrity() {
    use specwatch_core::spec::SpecError;

    let unresolved_schema = spec_with(
        PLAIN_PATHS,
        r##"  schemas:
    A: {$ref: "#/components/schemas/Missing"}"##,
    );
    assert!(
        matches!(
            load_error(&unresolved_schema),
            SpecError::UnresolvedRef { .. }
        ),
        "unused unresolved schema ref must fail"
    );

    let alias_cycle = spec_with(
        PLAIN_PATHS,
        r##"  schemas:
    A: {$ref: "#/components/schemas/B"}
    B: {$ref: "#/components/schemas/A"}"##,
    );
    assert!(
        matches!(load_error(&alias_cycle), SpecError::PureAliasCycle { .. }),
        "unused pure alias cycle must fail"
    );

    let nested = spec_with(
        PLAIN_PATHS,
        r##"  schemas:
    A:
      not: {$ref: "#/components/schemas/Missing"}"##,
    );
    assert!(
        matches!(load_error(&nested), SpecError::UnresolvedRef { .. }),
        "refs inside `not` must be checked"
    );

    let structural = spec_with(
        PLAIN_PATHS,
        r##"  responses:
    R: {$ref: "#/components/responses/Missing"}"##,
    );
    assert!(
        matches!(load_error(&structural), SpecError::UnresolvedRef { .. }),
        "unused unresolved component response ref must fail"
    );

    let header_schema = spec_with(
        PLAIN_PATHS,
        r##"  headers:
    H:
      schema: {$ref: "#/components/schemas/Missing"}"##,
    );
    assert!(
        matches!(load_error(&header_schema), SpecError::UnresolvedRef { .. }),
        "unused component header schema ref must fail"
    );

    // Valid unused components still load.
    let valid = spec_with(
        PLAIN_PATHS,
        r##"  schemas:
    A: {$ref: "#/components/schemas/B"}
    B:
      type: object
      properties:
        next: {$ref: "#/components/schemas/A"}
  responses:
    R: {$ref: "#/components/responses/S"}
    S: {description: ok}"##,
    );
    load(&valid);
}

fn json_response(seq: u64, path: &str, body: &'static [u8]) -> Exchange {
    exchange(
        seq,
        Method::GET,
        path,
        200,
        &[("content-type", "application/json")],
        CapturedBody::Complete(Bytes::from_static(body)),
    )
}

/// CR-007: percent-encoded pointer fragments, 3.1 `$anchor`s, embedded `$id` resources, and
/// references to an embedded `$id` resolve to the same target in the arena, the directional
/// views, and the validator registry, without fetching anything.
#[test]
fn local_refs_are_uri_decoded_and_resolved_per_resource() {
    let spec = load(
        r##"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /encoded:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: {$ref: "#%2Fcomponents%2Fschemas%2FA"}
  /anchor:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: {$ref: "#a"}
  /embedded:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                $id: "urn:test:sub"
                $ref: "#/$defs/A"
                $defs:
                  A: {type: integer}
  /by-id:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: {$ref: "https://example.test/schemas/int"}
  /structural:
    get:
      responses:
        "200": {$ref: "#%2Fcomponents%2Fresponses%2FInt%20Response"}
  /secret:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                required: [secret]
                properties:
                  secret: {$ref: "#secret"}
components:
  schemas:
    A: {$anchor: a, type: integer}
    ById: {$id: "https://example.test/schemas/int", type: integer}
    Secret: {$anchor: secret, type: string, writeOnly: true}
  responses:
    Int Response:
      description: ok
      content:
        application/json:
          schema: {type: integer}
"##,
    );
    let engine = Engine::new(Arc::clone(&spec), CheckOptions::default());
    for path in ["/encoded", "/anchor", "/embedded", "/by-id", "/structural"] {
        let ok = engine.check(&json_response(0, path, b"1"));
        assert!(ok.matched_operation.is_some(), "{path}");
        assert!(ok.findings.is_empty(), "{path}: {:?}", ok.findings);
        let bad = engine.check(&json_response(1, path, br#""a""#));
        assert_eq!(rules(&bad), vec![RuleId::ResBodySchema], "{path}");
    }

    // The writeOnly flag reached through an anchor relaxes `required` in the response view
    // and still raises the annotation warning when the property is returned.
    let omitted = engine.check(&json_response(2, "/secret", b"{}"));
    assert!(omitted.findings.is_empty(), "{:?}", omitted.findings);
    let returned = engine.check(&json_response(3, "/secret", br#"{"secret":"x"}"#));
    assert_eq!(rules(&returned), vec![RuleId::ResWriteonlyReturned]);
}

/// CR-007: a relative reference inside an embedded resource resolves against that resource,
/// not the OpenAPI document root.
#[test]
fn embedded_resource_refs_do_not_fall_back_to_document_root() {
    let yaml = r##"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /p:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                $id: "urn:test:sub"
                $ref: "#/components/schemas/A"
components:
  schemas:
    A: {type: integer}
"##;
    assert!(matches!(
        load_error(yaml),
        specwatch_core::spec::SpecError::UnresolvedRef { .. }
    ));
}
