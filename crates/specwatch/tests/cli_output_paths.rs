//! Output path safety across all CLI entry points.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::str::contains;
use tempfile::tempdir;

fn cmd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_specwatch"))
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

#[test]
fn offline_commands_do_not_overwrite_inputs() {
    let dir = tempdir().unwrap();
    let spec = dir.path().join("spec.yaml");
    let har = dir.path().join("input.har");
    fs::copy(fixture("petstore-3.1.yaml"), &spec).unwrap();
    fs::copy(fixture("valid.har"), &har).unwrap();
    let spec_before = fs::read(&spec).unwrap();
    let har_before = fs::read(&har).unwrap();

    for subcommand in ["verify", "coverage", "patch"] {
        for input in [&spec, &har] {
            cmd()
                .arg(subcommand)
                .arg("--spec")
                .arg(&spec)
                .arg("--report")
                .arg(format!("json={}", input.display()))
                .arg(&har)
                .assert()
                .code(2)
                .stderr(contains("same file"));
            assert_eq!(fs::read(&spec).unwrap(), spec_before);
            assert_eq!(fs::read(&har).unwrap(), har_before);
        }
    }
}

#[test]
fn verify_rejects_a_hard_link_even_on_the_invalid_spec_sarif_path() {
    let dir = tempdir().unwrap();
    let spec = dir.path().join("broken.yaml");
    let alias = dir.path().join("alias.sarif");
    fs::write(&spec, "invalid OpenAPI specification\n").unwrap();
    fs::hard_link(&spec, &alias).unwrap();

    cmd()
        .args(["verify", "--spec"])
        .arg(&spec)
        .arg("--report")
        .arg(format!("sarif={}", alias.display()))
        .arg(fixture("valid.har"))
        .assert()
        .code(2)
        .stderr(contains("same file"));
    assert_eq!(
        fs::read_to_string(&spec).unwrap(),
        "invalid OpenAPI specification\n"
    );
}

#[test]
fn proxy_rejects_colliding_output_files_before_opening_them() {
    let dir = tempdir().unwrap();
    let artifact = dir.path().join("capture.har");
    let alias = dir.path().join(".").join("capture.har");

    cmd()
        .args(["proxy", "--spec"])
        .arg(fixture("petstore-3.1.yaml"))
        .args(["--upstream", "http://127.0.0.1:1", "--har-out"])
        .arg(&artifact)
        .arg("--ready-file")
        .arg(&alias)
        .args(["--max-duration", "10ms"])
        .assert()
        .code(2)
        .stderr(contains("same file"));
    assert!(!artifact.exists());
}

#[test]
fn verify_rejects_duplicate_report_outputs_before_writing() {
    let dir = tempdir().unwrap();
    let report = dir.path().join("report.txt");
    cmd()
        .args(["verify", "--spec"])
        .arg(fixture("petstore-3.1.yaml"))
        .arg("--report")
        .arg(format!("json={}", report.display()))
        .arg("--report")
        .arg(format!("markdown={}", report.display()))
        .arg(fixture("valid.har"))
        .assert()
        .code(2)
        .stderr(contains("same file"));
    assert!(!report.exists());
}

#[cfg(unix)]
#[test]
fn verify_rejects_dangling_symlink_to_missing_spec_before_sarif_creation() {
    let dir = tempdir().unwrap();
    let missing_spec = dir.path().join("missing.yaml");
    let report_alias = dir.path().join("report.sarif");
    std::os::unix::fs::symlink("missing.yaml", &report_alias).unwrap();

    cmd()
        .args(["verify", "--spec"])
        .arg(&missing_spec)
        .arg("--report")
        .arg(format!("sarif={}", report_alias.display()))
        .arg(fixture("valid.har"))
        .assert()
        .code(2)
        .stderr(contains("same file"));
    assert!(!missing_spec.exists());
}

#[cfg(unix)]
#[test]
fn path_checks_do_not_open_an_output_fifo_when_the_spec_is_missing() {
    let dir = tempdir().unwrap();
    let fifo = dir.path().join("report.fifo");
    let missing_spec = dir.path().join("missing.yaml");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );

    cmd()
        .timeout(std::time::Duration::from_secs(2))
        .args(["verify", "--spec"])
        .arg(&missing_spec)
        .arg("--report")
        .arg(format!("json={}", fifo.display()))
        .arg(fixture("valid.har"))
        .assert()
        .code(3);
}
