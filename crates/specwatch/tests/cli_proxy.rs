//! End-to-end tests for `specwatch proxy` (exit codes 0/2/5, `-- <CMD>`, `--ready-file`,
//! `--har-out` redaction, `--max-duration`).
//!
//! The wrapped child command is this test binary itself, re-invoked to run
//! [`child_client_helper`] with `SPECWATCH_TEST_CHILD_MODE` set. Because the proxy only shuts
//! down after the child exits, every request the child made is complete before the report is
//! produced; no test depends on fixed sleeps.

use std::convert::Infallible;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::Command;

use assert_cmd::Command as AssertCommand;
use bytes::Bytes;
use http_body_util::Full;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tempfile::tempdir;

const CHILD_MODE_ENV: &str = "SPECWATCH_TEST_CHILD_MODE";
const CHILD_READY_FILE_ENV: &str = "SPECWATCH_TEST_READY_FILE";

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

/// Starts a local upstream on `127.0.0.1:0` serving a valid `GET /v1/pets` response.
fn spawn_upstream() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                tokio::spawn(async move {
                    let svc = service_fn(|_req: Request<hyper::body::Incoming>| async {
                        let res = Response::builder()
                            .header("content-type", "application/json")
                            .header("set-cookie", "sid=upstream-session")
                            .body(Full::new(Bytes::from_static(br#"[{"id":1,"name":"rex"}]"#)))
                            .unwrap();
                        Ok::<_, Infallible>(res)
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                });
            }
        });
    });
    addr
}

fn proxy_cmd(upstream: SocketAddr) -> AssertCommand {
    let mut cmd = AssertCommand::new(env!("CARGO_BIN_EXE_specwatch"));
    cmd.args([
        "proxy",
        "--spec",
        fixture("petstore-3.1.yaml").to_str().unwrap(),
        "--upstream",
        &format!("http://{upstream}"),
        "--listen",
        "127.0.0.1:0",
        "--format",
        "json",
        "--live",
        "off",
    ]);
    cmd
}

/// Arguments that make the proxy run this test binary as its child in `mode`.
fn child_args() -> Vec<String> {
    let exe = std::env::current_exe().unwrap();
    vec![
        "--".to_owned(),
        exe.to_string_lossy().into_owned(),
        "--exact".to_owned(),
        "child_client_helper".to_owned(),
        "--nocapture".to_owned(),
        "--test-threads".to_owned(),
        "1".to_owned(),
    ]
}

/// Child-side helper: a no-op unless run as `proxy -- <this binary>`.
///
/// Sends `GET /v1/pets` through `$SPECWATCH_PROXY_URL` with sensitive headers, checks the
/// `--ready-file` contents, and fails (exit 101) when the mode is `fail`.
#[test]
fn child_client_helper() {
    let Ok(mode) = std::env::var(CHILD_MODE_ENV) else {
        return;
    };
    let url = std::env::var("SPECWATCH_PROXY_URL").expect("proxy URL exported to child");
    if let Ok(ready) = std::env::var(CHILD_READY_FILE_ENV) {
        assert_eq!(std::fs::read_to_string(ready).unwrap(), url);
    }
    let authority = url.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(authority).unwrap();
    write!(
        stream,
        "GET /v1/pets HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer secret-token\r\n\
         X-Api-Key: key-123\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.ends_with(r#"[{"id":1,"name":"rex"}]"#),
        "{response}"
    );
    assert_ne!(mode, "fail", "child asked to fail");
}

#[test]
fn proxy_wrapped_child_success_writes_ready_file_and_redacted_har() {
    let upstream = spawn_upstream();
    let dir = tempdir().unwrap();
    let ready = dir.path().join("ready.txt");
    let har = dir.path().join("out.har");

    let output = proxy_cmd(upstream)
        .args([
            "--ready-file",
            ready.to_str().unwrap(),
            "--har-out",
            har.to_str().unwrap(),
            "--redact-header",
            "X-API-KEY",
        ])
        .args(child_args())
        .env(CHILD_MODE_ENV, "ok")
        .env(CHILD_READY_FILE_ENV, &ready)
        .assert()
        .code(0)
        .get_output()
        .stdout
        .clone();

    let report: Value = serde_json::from_slice(&output).expect("JSON report on stdout");
    assert_eq!(report["input"]["kind"], "proxy");
    assert_eq!(report["input"]["exchanges_checked"], 1);
    assert_eq!(report["input"]["child_exit_code"], 0);
    assert_eq!(report["summary"]["result"], "pass");

    let url = std::fs::read_to_string(&ready).unwrap();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(!url.ends_with('\n'));

    let har_text = std::fs::read_to_string(&har).unwrap();
    assert!(!har_text.contains("secret-token"));
    assert!(!har_text.contains("key-123"));
    assert!(!har_text.contains("upstream-session"));
    let har_doc: Value = serde_json::from_str(&har_text).unwrap();
    let entries = har_doc["log"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let req_headers = entries[0]["request"]["headers"].as_array().unwrap();
    for name in ["authorization", "x-api-key"] {
        assert!(
            req_headers
                .iter()
                .any(|h| h["name"] == name && h["value"] == "[REDACTED]"),
            "{name} not redacted"
        );
    }
    let res_headers = entries[0]["response"]["headers"].as_array().unwrap();
    assert!(
        res_headers
            .iter()
            .any(|h| h["name"] == "set-cookie" && h["value"] == "[REDACTED]")
    );

    // The recorded HAR verifies cleanly with `verify`.
    AssertCommand::new(env!("CARGO_BIN_EXE_specwatch"))
        .args([
            "verify",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--format",
            "json",
            har.to_str().unwrap(),
        ])
        .assert()
        .code(0);
}

#[test]
fn proxy_wrapped_child_failure_exits_5_and_still_reports() {
    let upstream = spawn_upstream();
    let output = proxy_cmd(upstream)
        .args(child_args())
        .env(CHILD_MODE_ENV, "fail")
        .assert()
        .code(5)
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&output).expect("JSON report on stdout");
    assert_eq!(report["input"]["exchanges_checked"], 1);
    assert_ne!(report["input"]["child_exit_code"], 0);
    assert!(report["input"]["child_exit_code"].is_i64());
}

#[test]
fn proxy_max_duration_shuts_down_and_reports() {
    let upstream = spawn_upstream();
    let output = proxy_cmd(upstream)
        .args(["--max-duration", "300ms"])
        .assert()
        .code(0)
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&output).expect("JSON report on stdout");
    assert_eq!(report["input"]["kind"], "proxy");
    assert_eq!(report["input"]["exchanges_total"], 0);
    assert!(report["input"]["child_exit_code"].is_null());
}

#[test]
fn proxy_rejects_invalid_upstream_and_listen_with_exit_2() {
    for (upstream, listen) in [
        ("https://localhost:3000", "127.0.0.1:0"),
        ("http://localhost:3000/api", "127.0.0.1:0"),
        ("http://localhost:3000", "not-an-address"),
    ] {
        AssertCommand::new(env!("CARGO_BIN_EXE_specwatch"))
            .args([
                "proxy",
                "--spec",
                fixture("petstore-3.1.yaml").to_str().unwrap(),
                "--upstream",
                upstream,
                "--listen",
                listen,
            ])
            .assert()
            .code(2);
    }
}

#[test]
fn proxy_bind_failure_exits_4() {
    let upstream = spawn_upstream();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_specwatch"))
        .args([
            "proxy",
            "--spec",
            fixture("petstore-3.1.yaml").to_str().unwrap(),
            "--upstream",
            &format!("http://{upstream}"),
            "--listen",
            &addr.to_string(),
            "--max-duration",
            "1s",
        ])
        .output()
        .unwrap();
    assert_eq!(status.status.code(), Some(4));
    drop(taken);
}

#[test]
fn proxy_patch_out_writes_inferred_patch_and_embeds_it_in_the_report() {
    let upstream = spawn_upstream();
    let dir = tempdir().unwrap();
    // Petstore without `Pet.name`: the upstream's `{"id":1,"name":"rex"}` is then drift.
    let spec_text = std::fs::read_to_string(fixture("petstore-3.1.yaml"))
        .unwrap()
        .replace("\r\n", "\n")
        .replacen("        - id\n        - name\n", "        - id\n", 1)
        .replacen("        name:\n          type: string\n", "", 1);
    let spec = dir.path().join("spec.yaml");
    std::fs::write(&spec, &spec_text).unwrap();
    let json_patch = dir.path().join("drift.json");
    let diff_patch = dir.path().join("drift.diff");
    let expected_op = serde_json::json!({
        "op": "add",
        "path": "/components/schemas/Pet/properties/name",
        "value": {"x-specwatch-observed": {"type": "string"}}
    });

    for (out, expect_json) in [(&json_patch, true), (&diff_patch, false)] {
        let stdout = AssertCommand::new(env!("CARGO_BIN_EXE_specwatch"))
            .args([
                "proxy",
                "--spec",
                spec.to_str().unwrap(),
                "--upstream",
                &format!("http://{upstream}"),
                "--listen",
                "127.0.0.1:0",
                "--format",
                "json",
                "--live",
                "off",
                "--patch-out",
                out.to_str().unwrap(),
            ])
            .args(child_args())
            .env(CHILD_MODE_ENV, "ok")
            .assert()
            .code(0)
            .get_output()
            .stdout
            .clone();
        let report: Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(report["patch"]["ops"], serde_json::json!([expected_op]));

        let written = std::fs::read_to_string(out).unwrap();
        if expect_json {
            let ops: Value = serde_json::from_str(&written).unwrap();
            assert_eq!(ops, serde_json::json!([expected_op]));
        } else {
            assert!(written.starts_with("--- a/"), "{written}");
            assert!(
                written.contains(
                    "+        name:\n+          x-specwatch-observed:\n+            type: string\n"
                ),
                "{written}"
            );
        }
    }
}
