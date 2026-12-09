//! End-to-end CLI verification tests covering exit codes 0, 1, 2, 3, 4 and 3.0/3.1 parity.

use std::path::PathBuf;

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::Value;
use tempfile::tempdir;

fn specwatch_cmd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_specwatch"))
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

#[test]
fn verify_valid_har_exits_0_with_full_coverage_for_both_30_and_31() {
    for spec_name in ["petstore-3.0.yaml", "petstore-3.1.yaml"] {
        let output = specwatch_cmd()
            .args([
                "verify",
                "--spec",
                fixture(spec_name).to_str().unwrap(),
                "--format",
                "json",
                fixture("valid.har").to_str().unwrap(),
            ])
            .assert()
            .code(0)
            .get_output()
            .stdout
            .clone();

        let report: Value = serde_json::from_slice(&output).expect("valid JSON stdout");
        assert_eq!(report["schema_version"], "1");
        assert_eq!(report["summary"]["result"], "pass");
        assert_eq!(report["summary"]["errors"], 0);
        assert_eq!(report["coverage"]["operations"]["percent"], 100.0);
        assert_eq!(report["coverage"]["responses"]["percent"], 100.0);
    }
}

#[test]
fn verify_drift_har_exits_1_and_matches_between_30_and_31() {
    let out_30 = specwatch_cmd()
        .args([
            "verify",
            "--spec",
            fixture("petstore-3.0.yaml").to_str().unwrap(),
            "--format",
            "json",
            fixture("drift.har").to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();

    let out_31 = specwatch_cmd()
        .args([
            "verify",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--format",
            "json",
            fixture("drift.har").to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();

    let rep_30: Value = serde_json::from_slice(&out_30).unwrap();
    let rep_31: Value = serde_json::from_slice(&out_31).unwrap();

    assert_eq!(rep_30["summary"]["result"], "fail");
    assert_eq!(rep_30["summary"], rep_31["summary"]);
    assert_eq!(
        rep_30["findings"].as_array().unwrap().len(),
        rep_31["findings"].as_array().unwrap().len()
    );

    let rules: Vec<&str> = rep_31["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["rule"].as_str().unwrap())
        .collect();
    assert!(rules.contains(&"SW-RES-BODY-SCHEMA"));
    assert!(rules.contains(&"SW-RES-WRITEONLY-RETURNED"));
}

#[test]
fn verify_emits_sarif_and_markdown_via_report_flag() {
    let dir = tempdir().unwrap();
    let sarif_path = dir.path().join("out.sarif");
    let md_path = dir.path().join("summary.md");

    specwatch_cmd()
        .args([
            "verify",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--color",
            "never",
            "--report",
            &format!("sarif={}", sarif_path.display()),
            "--report",
            &format!("markdown={}", md_path.display()),
            fixture("drift.har").to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("Result: FAIL"));

    let sarif: Value =
        serde_json::from_str(&std::fs::read_to_string(&sarif_path).unwrap()).unwrap();
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(
        sarif["runs"][0]["tool"]["driver"]["rules"]
            .as_array()
            .unwrap()
            .len(),
        24
    );
    assert!(!sarif["runs"][0]["results"].as_array().unwrap().is_empty());

    let md = std::fs::read_to_string(&md_path).unwrap();
    assert!(md.contains("specwatch Contract Verification — FAIL"));
}

#[test]
fn exit_codes_for_spec_error_and_input_error_and_usage_error() {
    let dir = tempdir().unwrap();

    // exit 3: invalid OpenAPI version + emits failure SARIF when requested.
    let bad_spec = dir.path().join("swagger2.yaml");
    std::fs::write(
        &bad_spec,
        "swagger: \"2.0\"\ninfo:\n  title: Old\n  version: \"1\"\n",
    )
    .unwrap();
    let sarif_err_path = dir.path().join("err.sarif");

    specwatch_cmd()
        .args([
            "verify",
            "--spec",
            bad_spec.to_str().unwrap(),
            "--report",
            &format!("sarif={}", sarif_err_path.display()),
            fixture("valid.har").to_str().unwrap(),
        ])
        .assert()
        .code(3);

    let err_sarif: Value =
        serde_json::from_str(&std::fs::read_to_string(&sarif_err_path).unwrap()).unwrap();
    assert_eq!(
        err_sarif["runs"][0]["invocations"][0]["executionSuccessful"],
        false
    );

    // exit 4: invalid HAR JSON.
    let bad_har = dir.path().join("broken.har");
    std::fs::write(&bad_har, "{ not json").unwrap();
    specwatch_cmd()
        .args([
            "verify",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            bad_har.to_str().unwrap(),
        ])
        .assert()
        .code(4);

    // exit 2: invalid CLI argument (`--upstream https://...`).
    specwatch_cmd()
        .args([
            "proxy",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--upstream",
            "https://example.com",
        ])
        .assert()
        .code(2);
}

#[test]
fn explain_and_coverage_subcommands_work() {
    specwatch_cmd()
        .args(["explain", "SW-RES-BODY-SCHEMA"])
        .assert()
        .code(0)
        .stdout(predicate::str::contains("SW-RES-BODY-SCHEMA"));

    specwatch_cmd()
        .args([
            "coverage",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--show-uncovered",
            "--color",
            "never",
            fixture("drift.har").to_str().unwrap(),
        ])
        .assert()
        .code(0)
        .stdout(predicate::str::contains("Uncovered operations"));
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// CR-021: when the spec fails to load, a SARIF target that cannot be written is reported on
/// stderr, and the exit code stays 3.
#[test]
fn spec_error_reports_unwritable_sarif_target() {
    let dir = tempdir().unwrap();
    let bad_spec = dir.path().join("swagger2.yaml");
    std::fs::write(&bad_spec, "swagger: \"2.0\"\n").unwrap();
    let missing_dir_target = dir.path().join("absent").join("out.sarif");

    let output = specwatch_cmd()
        .args([
            "verify",
            "--color",
            "never",
            "--spec",
            bad_spec.to_str().unwrap(),
            "--report",
            &format!("sarif={}", missing_dir_target.display()),
            fixture("valid.har").to_str().unwrap(),
        ])
        .assert()
        .code(3)
        .get_output()
        .clone();
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("output error: failed to write SARIF report"),
        "{stderr}"
    );
}

/// CR-021: one failing `--report` target does not stop the others; the run exits 4.
#[test]
fn every_report_target_is_attempted() {
    let dir = tempdir().unwrap();
    let missing_dir_target = dir.path().join("absent").join("out.json");
    let ok_target = dir.path().join("out.md");

    let output = specwatch_cmd()
        .args([
            "verify",
            "--color",
            "never",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--format",
            "json",
            "--report",
            &format!("json={}", missing_dir_target.display()),
            "--report",
            &format!("markdown={}", ok_target.display()),
            fixture("valid.har").to_str().unwrap(),
        ])
        .assert()
        .code(4)
        .get_output()
        .clone();
    assert!(
        ok_target.exists(),
        "the second report must still be written"
    );
    let stderr = stderr_of(&output);
    assert!(stderr.contains("output error"), "{stderr}");
}

/// CR-023: load errors render a snippet of the specification, including both labels of a
/// duplicate key and of an ambiguous route.
#[test]
fn spec_errors_render_source_snippets() {
    let dir = tempdir().unwrap();
    let cases = [
        (
            "dup.yaml",
            "openapi: 3.1.0\ninfo:\n  title: First\n  version: '1'\n  title: Second\npaths: {}\n",
            vec![
                "title: Second",
                "first defined here",
                "duplicate key defined here",
            ],
        ),
        (
            "unresolved.yaml",
            "openapi: 3.1.0\ninfo: {title: t, version: '1'}\npaths:\n  /p:\n    get:\n      responses:\n        '200':\n          description: ok\n          content:\n            application/json:\n              schema: {$ref: '#/components/schemas/Missing'}\n",
            vec!["#/components/schemas/Missing", "unresolved `$ref` here"],
        ),
        (
            "ambiguous.yaml",
            "openapi: 3.1.0\ninfo: {title: t, version: '1'}\npaths:\n  /p/{a}:\n    get: {responses: {'200': {description: ok}}}\n  /p/{b}:\n    get: {responses: {'200': {description: ok}}}\n",
            vec![
                "/p/{a}",
                "/p/{b}",
                "first path template defined here",
                "conflicts with path template defined here",
            ],
        ),
    ];
    for (name, text, expected) in cases {
        let spec = dir.path().join(name);
        std::fs::write(&spec, text).unwrap();
        let output = specwatch_cmd()
            .env("NO_COLOR", "1")
            .args([
                "verify",
                "--spec",
                spec.to_str().unwrap(),
                fixture("valid.har").to_str().unwrap(),
            ])
            .assert()
            .code(3)
            .get_output()
            .clone();
        let stderr = stderr_of(&output);
        for needle in expected {
            assert!(
                stderr.contains(needle),
                "{name}: missing `{needle}` in\n{stderr}"
            );
        }
    }
}

/// CR-026: SARIF output declares the column unit and encodes the artifact URI.
#[test]
fn sarif_uses_encoded_uri_and_column_kind() {
    let dir = tempdir().unwrap();
    let spec = dir.path().join("spec # 1.yaml");
    std::fs::copy(fixture("petstore-3.1.yaml"), &spec).unwrap();
    let output = specwatch_cmd()
        .current_dir(dir.path())
        .args([
            "verify",
            "--spec",
            "spec # 1.yaml",
            "--format",
            "sarif",
            fixture("drift.har").to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let sarif: Value = serde_json::from_slice(&output).unwrap();
    let run = &sarif["runs"][0];
    assert_eq!(run["columnKind"], "unicodeCodePoints");
    let location = &run["results"][0]["locations"][0]["physicalLocation"]["artifactLocation"];
    assert_eq!(location["uri"], "spec%20%23%201.yaml");
    assert_eq!(location["uriBaseId"], "%SRCROOT%");
}

const EMPTY_HAR: &str = r#"{"log":{"version":"1.2","entries":[]}}"#;

fn check_capture(command: &str, har: &str, extra: &[&str], code: i32) -> (Value, String) {
    let output = specwatch_cmd()
        .arg(command)
        .arg("--spec")
        .arg(fixture("petstore-3.1.yaml"))
        .args(["--format", "json"])
        .args(extra)
        .arg("-")
        .write_stdin(har)
        .assert()
        .code(code)
        .get_output()
        .clone();
    (
        serde_json::from_slice(&output.stdout).unwrap(),
        stderr_of(&output),
    )
}

#[test]
fn empty_capture_warns_by_default_and_fails_when_required() {
    for command in ["verify", "coverage"] {
        let (report, stderr) = check_capture(command, EMPTY_HAR, &[], 0);
        assert_eq!(report["summary"]["result"], "pass");
        assert!(stderr.contains("no HAR exchanges were checked"));
        let (_, quiet_stderr) = check_capture(command, EMPTY_HAR, &["--quiet"], 0);
        assert!(!quiet_stderr.contains("no HAR exchanges were checked"));

        let (report, stderr) = check_capture(
            command,
            EMPTY_HAR,
            &["--require-complete", "--fail-on", "never", "--quiet"],
            1,
        );
        assert_eq!(report["input"]["exchanges_checked"], 0);
        assert_eq!(report["summary"]["result"], "fail");
        assert!(stderr.contains("no HAR exchanges were checked"));
    }
}

#[test]
fn require_complete_applies_after_filters_and_across_all_inputs() {
    let valid = std::fs::read_to_string(fixture("valid.har")).unwrap();
    for command in ["verify", "coverage"] {
        for filter in [
            ["--base-url", "https://absent.invalid/"],
            ["--skip-path", "/pets"],
        ] {
            let (report, _) = check_capture(
                command,
                &valid,
                &["--require-complete", filter[0], filter[1]],
                1,
            );
            assert_eq!(report["summary"]["result"], "fail");
            assert_eq!(report["input"]["exchanges_checked"], 0);
        }

        // An empty file in a batch and deliberate exclusions should not fail an otherwise
        // useful verification. Only a subset of valid.har matches the GET query prefix.
        let valid_path = fixture("valid.har");
        let (report, _) = check_capture(
            command,
            EMPTY_HAR,
            &[
                "--require-complete",
                "--base-url",
                "https://api.example.com/v1/pets?",
                valid_path.to_str().unwrap(),
            ],
            0,
        );
        assert_eq!(report["summary"]["result"], "pass");
        assert!(report["input"]["exchanges_checked"].as_u64().unwrap() > 0);
        assert!(report["input"]["exchanges_skipped"].as_u64().unwrap() > 0);
    }
}

#[test]
fn require_complete_rejects_incomplete_selected_entries_even_if_findings_are_ignored() {
    let har = r#"{"log":{"version":"1.2","entries":[{"request":{"method":"GET","url":"https://api.example.com/v1/pets"},"response":{"status":0}}]}}"#;
    let (report, stderr) = check_capture(
        "verify",
        har,
        &[
            "--require-complete",
            "--fail-on",
            "never",
            "--ignore-rule",
            "SW-HAR-ENTRY-INCOMPLETE",
        ],
        1,
    );
    assert_eq!(report["summary"]["result"], "fail");
    assert!(stderr.contains("could not be fully verified"));

    let valid = std::fs::read_to_string(fixture("valid.har")).unwrap();
    let (report, _) = check_capture(
        "verify",
        &valid,
        &[
            "--require-complete",
            "--fail-on",
            "never",
            "--max-body-size",
            "1B",
        ],
        1,
    );
    assert_eq!(report["summary"]["result"], "fail");
}
