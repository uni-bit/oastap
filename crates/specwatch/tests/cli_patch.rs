//! End-to-end tests for `specwatch patch` (formats, `--check`, `--only`, `--write`, exit codes).

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::{Value, json};
use tempfile::tempdir;

fn specwatch_cmd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_specwatch"))
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

/// Copies a fixture into `dir` with LF line endings (checkouts may convert to CRLF).
fn copy_fixture(dir: &Path, name: &str) -> PathBuf {
    let text = std::fs::read_to_string(fixture(name))
        .unwrap()
        .replace("\r\n", "\n");
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

/// Writes a HAR with one `GET {url}` entry per `(url, status, body)`.
fn write_har(dir: &Path, entries: &[(&str, u16, Value)]) -> PathBuf {
    let entries: Vec<Value> = entries
        .iter()
        .map(|(url, status, body)| {
            json!({
                "request": {"method": "GET", "url": url, "headers": []},
                "response": {
                    "status": status,
                    "headers": [{"name": "Content-Type", "value": "application/json"}],
                    "content": {"mimeType": "application/json", "text": body.to_string()}
                }
            })
        })
        .collect();
    let har = json!({"log": {"version": "1.2", "creator": {"name": "t", "version": "1"}, "entries": entries}});
    let path = dir.join("traffic.har");
    std::fs::write(&path, har.to_string()).unwrap();
    path
}

fn run_patch(args: &[&str], code: i32) -> String {
    let out = specwatch_cmd()
        .arg("patch")
        .args(args)
        .assert()
        .code(code)
        .get_output()
        .stdout
        .clone();
    String::from_utf8(out).unwrap()
}

#[test]
fn json_patch_widens_type_for_31_and_records_observed_types_for_30() {
    let stdout = run_patch(
        &[
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--patch-format",
            "json-patch",
            fixture("drift.har").to_str().unwrap(),
        ],
        0,
    );
    let ops: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        ops,
        json!([{"op": "replace", "path": "/components/schemas/Pet/properties/id/type", "value": ["integer", "string"]}])
    );

    let stdout = run_patch(
        &[
            "--spec",
            fixture("petstore-3.0.yaml").to_str().unwrap(),
            "--patch-format",
            "json-patch",
            fixture("drift.har").to_str().unwrap(),
        ],
        0,
    );
    let ops: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        ops,
        json!([{"op": "add", "path": "/components/schemas/Pet/properties/id/x-specwatch-observed-types", "value": ["string", "integer"]}])
    );
}

#[test]
fn check_exits_1_on_drift_and_0_without_drift() {
    let spec = fixture("petstore-3.1.yaml");
    run_patch(
        &[
            "--spec",
            spec.to_str().unwrap(),
            "--check",
            fixture("drift.har").to_str().unwrap(),
        ],
        1,
    );
    let stdout = run_patch(
        &[
            "--spec",
            spec.to_str().unwrap(),
            "--check",
            fixture("valid.har").to_str().unwrap(),
        ],
        0,
    );
    assert!(
        stdout.is_empty(),
        "no drift must produce an empty diff: {stdout}"
    );
}

#[test]
fn only_filters_drift_kinds_and_write_conflicts_with_check() {
    let stdout = run_patch(
        &[
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--patch-format",
            "json-patch",
            "--only",
            "nullable,required",
            fixture("drift.har").to_str().unwrap(),
        ],
        0,
    );
    assert_eq!(serde_json::from_str::<Value>(&stdout).unwrap(), json!([]));

    specwatch_cmd()
        .args([
            "patch",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--write",
            "--check",
            fixture("drift.har").to_str().unwrap(),
        ])
        .assert()
        .code(2);

    specwatch_cmd()
        .args([
            "patch",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--only",
            "bogus",
            fixture("drift.har").to_str().unwrap(),
        ])
        .assert()
        .code(2);
}

#[test]
fn diff_and_write_patch_yaml_surgically_and_converge() {
    let dir = tempdir().unwrap();
    let spec = copy_fixture(dir.path(), "petstore-3.1.yaml");
    let original = std::fs::read_to_string(&spec).unwrap();
    let har = write_har(
        dir.path(),
        &[
            (
                "https://api.example.com/v1/pets/1",
                200,
                json!({"id": 1, "name": "Milo", "color": "brown"}),
            ),
            (
                "https://api.example.com/v1/pets/2",
                200,
                json!({"id": 2, "tag": "dog"}),
            ),
            (
                "https://api.example.com/v1/pets/3",
                202,
                json!({"queued": true}),
            ),
        ],
    );

    let diff = run_patch(
        &["--spec", spec.to_str().unwrap(), har.to_str().unwrap()],
        0,
    );
    assert!(diff.starts_with("--- a/"), "{diff}");
    assert!(
        diff.contains(
            "+        color:\n+          x-specwatch-observed:\n+            type: string\n"
        ),
        "{diff}"
    );
    assert!(diff.contains("-        - name\n"), "{diff}");
    assert!(diff.contains("+        \"202\":\n"), "{diff}");
    assert_eq!(std::fs::read_to_string(&spec).unwrap(), original);

    // `--write` rewrites the file atomically with exactly the diffed text.
    let patched = run_patch(
        &[
            "--spec",
            spec.to_str().unwrap(),
            "--patch-format",
            "patched",
            har.to_str().unwrap(),
        ],
        0,
    );
    run_patch(
        &[
            "--spec",
            spec.to_str().unwrap(),
            "--write",
            "-q",
            har.to_str().unwrap(),
        ],
        0,
    );
    assert_eq!(std::fs::read_to_string(&spec).unwrap(), patched);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());

    // Converged: no further drift, and `verify` no longer reports body/status violations.
    run_patch(
        &[
            "--spec",
            spec.to_str().unwrap(),
            "--check",
            har.to_str().unwrap(),
        ],
        0,
    );
    let report = specwatch_cmd()
        .args([
            "verify",
            "--spec",
            spec.to_str().unwrap(),
            "--format",
            "json",
            har.to_str().unwrap(),
        ])
        .assert()
        .code(0)
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&report).unwrap();
    let rules: Vec<&str> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["rule"].as_str())
        .collect();
    assert!(!rules.contains(&"SW-RES-BODY-SCHEMA"), "{rules:?}");
    assert!(!rules.contains(&"SW-RES-STATUS-UNDOCUMENTED"), "{rules:?}");
}

#[test]
fn flow_style_yaml_falls_back_to_json_patch_and_write_refuses() {
    let dir = tempdir().unwrap();
    let spec = dir.path().join("flow.yaml");
    std::fs::write(
        &spec,
        "openapi: 3.1.0\ninfo: {title: t, version: '1'}\npaths:\n  /r:\n    get:\n      responses:\n        '200':\n          description: ok\n          content:\n            application/json:\n              schema: {type: object, properties: {a: {type: string}}}\n",
    )
    .unwrap();
    let har = write_har(
        dir.path(),
        &[("http://localhost/r", 200, json!({"a": "x", "b": 1}))],
    );

    let out = specwatch_cmd()
        .args([
            "patch",
            "--spec",
            spec.to_str().unwrap(),
            har.to_str().unwrap(),
        ])
        .assert()
        .code(0)
        .get_output()
        .clone();
    let ops: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        ops[0]["path"],
        "/paths/~1r/get/responses/200/content/application~1json/schema/properties/b"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("falling back"));

    specwatch_cmd()
        .args([
            "patch",
            "--spec",
            spec.to_str().unwrap(),
            "--write",
            har.to_str().unwrap(),
        ])
        .assert()
        .code(4);
}

#[test]
fn json_specs_get_a_json_diff_and_missing_inputs_map_to_exit_codes() {
    let dir = tempdir().unwrap();
    let spec = dir.path().join("spec.json");
    let doc = json!({
        "openapi": "3.1.0",
        "info": {"title": "t", "version": "1"},
        "paths": {"/r": {"get": {"responses": {"200": {
            "description": "ok",
            "content": {"application/json": {"schema": {"type": "string"}}}
        }}}}}
    });
    std::fs::write(&spec, serde_json::to_string_pretty(&doc).unwrap() + "\n").unwrap();
    let har = write_har(dir.path(), &[("http://localhost/r", 200, json!(null))]);

    let diff = run_patch(
        &["--spec", spec.to_str().unwrap(), har.to_str().unwrap()],
        0,
    );
    assert!(diff.starts_with("--- a/"), "{diff}");
    assert!(
        diff.lines()
            .any(|l| l.starts_with('+') && l.trim_end().ends_with("\"null\"")),
        "{diff}"
    );

    specwatch_cmd()
        .args(["patch", "--spec", "missing.yaml", har.to_str().unwrap()])
        .assert()
        .code(3);
    specwatch_cmd()
        .args(["patch", "--spec", spec.to_str().unwrap(), "missing.har"])
        .assert()
        .code(4);
}
