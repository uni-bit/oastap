//! Deterministic JSON reporter conforming to `docs/report.schema.json`.

use std::io::Write;

use super::Reporter;
use super::model::Report;

/// Formats a [`Report`] as pretty-printed JSON terminated with a trailing newline.
#[derive(Debug, Clone, Copy, Default)]
pub struct JsonReporter;

impl Reporter for JsonReporter {
    fn write_report(&self, report: &Report, writer: &mut dyn Write) -> std::io::Result<()> {
        serde_json::to_writer_pretty(&mut *writer, report).map_err(std::io::Error::other)?;
        writer.write_all(b"\n")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bytes::Bytes;
    use http::Method;
    use jsonschema::Draft;
    use serde_json::Value;

    use super::*;
    use crate::aggregate::{Aggregate, FinishOptions};
    use crate::check::{CheckOptions, Engine};
    use crate::spec::{LoadOptions, Spec};
    use crate::traffic::{CapturedBody, Exchange, ExchangeOrigin, RequestRecord, ResponseRecord};

    const REPORT_SCHEMA_JSON: &str = include_str!("../../../../docs/report.schema.json");

    #[test]
    fn json_report_validates_against_official_report_schema() {
        let spec_yaml = include_str!("../../../../tests/fixtures/petstore-3.1.yaml");
        let spec = Arc::new(
            Spec::load_from_str(
                "tests/fixtures/petstore-3.1.yaml",
                spec_yaml,
                &LoadOptions::default(),
            )
            .unwrap(),
        );
        let engine = Engine::new(Arc::clone(&spec), CheckOptions::default());

        let ex = Exchange {
            seq: 0,
            origin: ExchangeOrigin::Har { file: 0, entry: 0 },
            request: RequestRecord {
                method: Method::GET,
                raw_url: "https://api.example.com/v1/pets/1".to_owned(),
                path_and_query: "/v1/pets/1".to_owned(),
                headers: Vec::new(),
                body: CapturedBody::Empty,
            },
            response: Some(ResponseRecord {
                content_decoded: false,
                status: 200,
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: CapturedBody::Complete(Bytes::from_static(
                    br#"{"id":"wrong-type","name":"Milo"}"#,
                )),
            }),
            har_issues: Vec::new(),
        };

        let mut agg = Aggregate::new();
        agg.absorb(engine.check(&ex), false);
        let report = agg.finish(
            &spec,
            &FinishOptions {
                input_files: vec!["drift.har".to_owned()],
                ..FinishOptions::default()
            },
        );

        let mut buf = Vec::new();
        JsonReporter.write_report(&report, &mut buf).unwrap();

        let rendered: Value = serde_json::from_slice(&buf).unwrap();
        let schema: Value = serde_json::from_str(REPORT_SCHEMA_JSON).unwrap();
        let validator = jsonschema::options()
            .with_draft(Draft::Draft202012)
            .build(&schema)
            .unwrap();

        let errors: Vec<String> = validator
            .iter_errors(&rendered)
            .map(|e| format!("{}: {e}", e.instance_path()))
            .collect();
        assert!(
            errors.is_empty(),
            "report.schema.json violations: {errors:#?}"
        );
    }
}
