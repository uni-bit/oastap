//! SARIF 2.1.0 reporter (`docs/cli-spec.md` §6.3) for GitHub Code Scanning integration.

use std::io::Write;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value, json};

use super::Reporter;
use super::model::Report;
use crate::check::RuleId;

const SARIF_SCHEMA_URI: &str = "https://json.schemastore.org/sarif-2.1.0.json";
/// Columns are counted in Unicode scalar values (`docs/cli-spec.md` §6.3, SARIF §3.14.27).
const COLUMN_KIND: &str = "unicodeCodePoints";

/// Characters kept as-is inside a URI path segment: RFC 3986 `unreserved` and the
/// `sub-delims` plus `@`. `:` is encoded so a relative path never looks like a scheme.
const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b';')
    .remove(b'=')
    .remove(b'@');
const REPO_URL: &str = "https://github.com/uni-bit/specwatch";

/// Formats a [`Report`] as a SARIF 2.1.0 log.
#[derive(Debug, Clone, Copy, Default)]
pub struct SarifReporter;

impl Reporter for SarifReporter {
    fn write_report(&self, report: &Report, writer: &mut dyn Write) -> std::io::Result<()> {
        let sarif = build_sarif_value(report);
        serde_json::to_writer_pretty(&mut *writer, &sarif).map_err(std::io::Error::other)?;
        writer.write_all(b"\n")
    }
}

/// Renders a SARIF 2.1.0 failure log when specification loading fails (`exit 3`) so GitHub's
/// `upload-sarif` step never fails due to a missing artifact file.
#[must_use]
pub fn render_spec_error_sarif(spec_path: &str, error_message: &str) -> Value {
    let artifact_location = artifact_location(spec_path);
    json!({
        "$schema": SARIF_SCHEMA_URI,
        "version": "2.1.0",
        "runs": [
            {
                "tool": {
                    "driver": build_driver()
                },
                "invocations": [
                    {
                        "executionSuccessful": false,
                        "toolExecutionNotifications": [
                            {
                                "level": "error",
                                "message": {
                                    "text": error_message
                                },
                                "locations": [
                                    {
                                        "physicalLocation": {
                                            "artifactLocation": artifact_location
                                        }
                                    }
                                ]
                            }
                        ]
                    }
                ],
                "columnKind": COLUMN_KIND,
                "results": []
            }
        ]
    })
}

fn build_sarif_value(report: &Report) -> Value {
    let spec_location = artifact_location(&report.spec.path);
    let results: Vec<Value> = report
        .findings
        .iter()
        .map(|finding| {
            let mut phys_loc = Map::new();
            phys_loc.insert("artifactLocation".to_owned(), spec_location.clone());
            if let Some(start_line) = finding.location.spec_line {
                let mut region = Map::new();
                region.insert("startLine".to_owned(), json!(start_line));
                if let Some(start_col) = finding.location.spec_column {
                    region.insert("startColumn".to_owned(), json!(start_col));
                }
                phys_loc.insert("region".to_owned(), Value::Object(region));
            }

            let mut msg_text = finding.message.clone();
            if finding.occurrences > 1 {
                msg_text.push_str(&format!(" (×{} occurrences)", finding.occurrences));
            }

            let mut props = Map::new();
            props.insert("occurrences".to_owned(), json!(finding.occurrences));
            props.insert("part".to_owned(), json!(finding.location.part));
            if let Some(inst) = &finding.location.instance_pointer {
                props.insert("instancePointer".to_owned(), json!(inst));
            }
            if let Some(spec_ptr) = &finding.location.spec_pointer {
                props.insert("specPointer".to_owned(), json!(spec_ptr));
            }

            json!({
                "ruleId": finding.rule,
                "level": finding.severity.as_sarif_level(),
                "message": {
                    "text": msg_text
                },
                "locations": [
                    {
                        "physicalLocation": Value::Object(phys_loc)
                    }
                ],
                "partialFingerprints": {
                    "specwatch/v1": finding.fingerprint
                },
                "properties": Value::Object(props)
            })
        })
        .collect();

    json!({
        "$schema": SARIF_SCHEMA_URI,
        "version": "2.1.0",
        "runs": [
            {
                "tool": {
                    "driver": build_driver()
                },
                "invocations": [
                    {
                        "executionSuccessful": true
                    }
                ],
                "columnKind": COLUMN_KIND,
                "results": results
            }
        ]
    })
}

fn build_driver() -> Value {
    let rules: Vec<Value> = RuleId::ALL
        .iter()
        .map(|rule| {
            let meta = rule.meta();
            json!({
                "id": meta.code,
                "shortDescription": {
                    "text": meta.short_description
                },
                "fullDescription": {
                    "text": meta.full_description
                },
                "defaultConfiguration": {
                    "level": meta.default_severity.as_sarif_level()
                },
                "helpUri": format!("{REPO_URL}/blob/main/docs/rules.md")
            })
        })
        .collect();

    json!({
        "name": "specwatch",
        "version": crate::VERSION,
        "informationUri": REPO_URL,
        "rules": rules
    })
}

/// Builds a SARIF `artifactLocation` for a file path given on the command line.
///
/// Relative paths become percent-encoded URI references resolved against `%SRCROOT%`.
/// Absolute paths (`/…`, `C:\…`, `\\server\share\…`) become `file:` URIs without
/// `uriBaseId`, because SARIF forbids a base for an absolute URI.
fn artifact_location(path: &str) -> Value {
    let forward = path.replace('\\', "/");
    if let Some(unc) = forward.strip_prefix("//") {
        let (host, tail) = unc.split_once('/').unwrap_or((unc, ""));
        return json!({ "uri": format!("file://{}/{}", encode_path(host), encode_path(tail)) });
    }
    let bytes = forward.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let tail = forward[2..].trim_start_matches('/');
        return json!({ "uri": format!("file:///{}/{}", &forward[..2], encode_path(tail)) });
    }
    if let Some(tail) = forward.strip_prefix('/') {
        return json!({ "uri": format!("file:///{}", encode_path(tail)) });
    }
    let mut relative = forward.as_str();
    while let Some(rest) = relative.strip_prefix("./") {
        relative = rest;
    }
    json!({ "uri": encode_path(relative), "uriBaseId": "%SRCROOT%" })
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|segment| utf8_percent_encode(segment, PATH_SEGMENT).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{artifact_location, render_spec_error_sarif};

    /// CR-026: file names are encoded as URI references and absolute paths become `file:` URIs.
    #[test]
    fn artifact_locations_are_valid_uris() {
        assert_eq!(
            artifact_location("spec # \u{1F600}.json"),
            json!({"uri": "spec%20%23%20%F0%9F%98%80.json", "uriBaseId": "%SRCROOT%"})
        );
        assert_eq!(
            artifact_location("./api/open api.yaml"),
            json!({"uri": "api/open%20api.yaml", "uriBaseId": "%SRCROOT%"})
        );
        assert_eq!(
            artifact_location("api\\100%.yaml"),
            json!({"uri": "api/100%25.yaml", "uriBaseId": "%SRCROOT%"})
        );
        assert_eq!(
            artifact_location("C:\\work\\my spec.yaml"),
            json!({"uri": "file:///C:/work/my%20spec.yaml"})
        );
        assert_eq!(
            artifact_location("/home/u/spec.yaml"),
            json!({"uri": "file:///home/u/spec.yaml"})
        );
        assert_eq!(
            artifact_location("\\\\server\\share\\spec.yaml"),
            json!({"uri": "file://server/share/spec.yaml"})
        );
    }

    #[test]
    fn spec_error_sarif_declares_column_kind() {
        let sarif = render_spec_error_sarif("spec.yaml", "boom");
        assert_eq!(sarif["runs"][0]["columnKind"], "unicodeCodePoints");
    }
}
