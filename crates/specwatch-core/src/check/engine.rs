//! Pure synchronous verification engine (`Engine::check(&Exchange) -> CheckOutcome`).

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::finding::{
    ExchangeRef, Finding, FindingLocation, MessagePart, OperationRef, compute_fingerprint,
};
use super::rules::{RuleId, Severity};
use crate::pointer::JsonPointer;
use crate::router::{
    RouteOutcome, decode_path_segment, normalize_request_path, raw_path_param_value,
};
use crate::schema::{
    AnnotationKind, SchemaId, SchemaView, find_annotated_properties, locate_spec_pointer,
};
use crate::spec::Spec;
use crate::spec::media::MediaRange;
use crate::spec::model::{Operation, OperationId, ParamLocation, ParamStyle, Parameter, StatusKey};
use crate::traffic::{
    CapturedBody, CoerceType, DecodeError, Exchange, ExchangeOrigin, HarIssue, ResponseRecord,
    coerce_param_value, decode_body, decode_query_component, parse_raw_query_params,
    split_delimited,
};

/// Options configuring runtime contract verification.
#[derive(Debug, Clone)]
pub struct CheckOptions {
    /// Path prefixes excluded from verification and coverage (`--skip-path`).
    pub skip_paths: Vec<String>,
    /// Maximum decoded body size in bytes (`--max-body-size`, default 1 MiB).
    pub max_body_size: u64,
    /// Maximum schema validation errors emitted per message body (`--max-errors-per-body`, default 20).
    pub max_errors_per_body: usize,
    /// Automatically downgrade `SW-REQ-*` findings to `info` on `4xx` responses (default `true`).
    pub downgrade_negative_tests: bool,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            skip_paths: Vec::new(),
            max_body_size: 1024 * 1024,
            max_errors_per_body: 20,
            downgrade_negative_tests: true,
        }
    }
}

/// Observed response passed through `CheckOutcome` for downstream drift inference.
///
/// Produced for every response whose status is undocumented (with or without a body) and for
/// every documented 2xx response whose JSON body was parsed.
#[derive(Debug, Clone)]
pub struct ObservedResponseJson {
    pub operation_id: OperationId,
    pub status: u16,
    /// Media type the body was observed under: the documented `content` key selected for the
    /// response, or the observed media type essence (`type/subtype`) when the status is
    /// undocumented. `None` when no JSON body was observed.
    pub media_type: Option<String>,
    /// Unresolved schema usage pointer (`.../content/<media>/schema`) of the selected media type.
    pub usage_pointer: Option<JsonPointer>,
    /// Pure-alias resolved schema pointer of [`ObservedResponseJson::usage_pointer`].
    pub schema_pointer: Option<JsonPointer>,
    /// Parsed JSON body (2xx responses only).
    pub body: Option<Value>,
    /// The body was reported as `SW-RES-BODY-SCHEMA`.
    pub schema_violation: bool,
}

/// Output of checking a single [`Exchange`].
#[derive(Debug, Clone)]
pub struct CheckOutcome {
    pub seq: u64,
    pub skipped: bool,
    pub truncated_bodies: u64,
    pub matched_operation: Option<OperationId>,
    pub matched_status_key: Option<StatusKey>,
    pub undocumented_status: Option<u16>,
    pub findings: Vec<Finding>,
    pub observed_response_json: Option<ObservedResponseJson>,
}

/// Stateless synchronous contract verification engine (`P4`: zero async/I/O).
#[derive(Debug, Clone)]
pub struct Engine {
    spec: Arc<Spec>,
    opts: CheckOptions,
}

impl Engine {
    /// Creates a new verification [`Engine`].
    #[must_use]
    pub fn new(spec: Arc<Spec>, opts: CheckOptions) -> Self {
        Self { spec, opts }
    }

    /// Returns a reference to the loaded [`Spec`].
    #[must_use]
    pub fn spec(&self) -> &Spec {
        &self.spec
    }

    /// Pure function verifying a single HTTP [`Exchange`] against [`Spec`].
    #[must_use]
    pub fn check(&self, ex: &Exchange) -> CheckOutcome {
        let mut outcome = CheckOutcome {
            seq: ex.seq,
            skipped: false,
            truncated_bodies: 0,
            matched_operation: None,
            matched_status_key: None,
            undocumented_status: None,
            findings: Vec::new(),
            observed_response_json: None,
        };

        if self.should_skip_path(&ex.request.path_and_query) {
            outcome.skipped = true;
            return outcome;
        }

        let invalid_method = ex.har_issues.iter().find_map(|issue| match issue {
            HarIssue::InvalidMethod(raw) => Some(raw.clone()),
            _ => None,
        });
        let ex_ref = ExchangeRef {
            seq: ex.seq,
            method: invalid_method
                .clone()
                .unwrap_or_else(|| ex.request.method.as_str().to_owned()),
            url: ex.request.raw_url.clone(),
            status: ex.response.as_ref().map(|r| r.status),
            origin: ex.origin,
        };

        // An entry without a usable method cannot be routed; report only the capture problem.
        if invalid_method.is_some() {
            outcome
                .findings
                .extend(self.har_issue_findings(ex, &ex_ref, None));
            return outcome;
        }

        // A proxy-generated failure did not produce an upstream exchange to validate or count
        // toward coverage. Report it even when the request path is not in the spec.
        if matches!(ex.origin, ExchangeOrigin::Proxy { .. }) && ex.response.is_none() {
            outcome.findings.push(self.make_finding(
                RuleId::ProxyUpstreamError,
                None,
                format!(
                    "upstream failed to return a response for {} {}",
                    ex.request.method, ex.request.path_and_query
                ),
                &ex_ref,
                None,
                MessagePart::ResponseStatus,
                None,
                None,
                Map::new(),
            ));
            return outcome;
        }

        // 1. Route resolution.
        let route_outcome = self.spec.router.match_request(
            &ex.request.method,
            &ex.request.path_and_query,
            &self.spec.base_paths,
        );

        let route_match = match route_outcome {
            RouteOutcome::Matched(m) => m,
            // The Path Item was skipped at load time (reported there as SW-SPEC-UNSUPPORTED).
            RouteOutcome::Skipped { .. } => {
                outcome.skipped = true;
                return outcome;
            }
            failed => {
                outcome
                    .findings
                    .extend(self.route_failure_finding(failed, ex, &ex_ref));
                // HAR capture problems do not depend on routing (CR-019).
                outcome
                    .findings
                    .extend(self.har_issue_findings(ex, &ex_ref, None));
                return outcome;
            }
        };

        let op = &self.spec.operations[route_match.operation_id.0 as usize];
        let op_ref = OperationRef {
            id: op.id,
            method: op.method.as_str().to_owned(),
            path: op.template.raw.clone(),
            operation_id: op.operation_id.clone(),
        };
        outcome.matched_operation = Some(op.id);

        if route_match.head_fallback {
            outcome.findings.push(self.make_finding(
                RuleId::RouteHeadFallback,
                None,
                format!(
                    "HEAD `{}` matched against documented GET `{}`; response body validation skipped",
                    ex.request.path_and_query, op.template.raw
                ),
                &ex_ref,
                Some(&op_ref),
                MessagePart::Route,
                None,
                Some(op.pointer.clone()),
                Map::new(),
            ));
        }

        // 2. Surface HAR incomplete entry issues before payload validation.
        outcome
            .findings
            .extend(self.har_issue_findings(ex, &ex_ref, Some((&op_ref, &op.pointer))));

        // 3. Validate request parameters and body.
        self.check_request(
            ex,
            &ex_ref,
            op,
            &op_ref,
            &route_match.path_params,
            &mut outcome,
        );

        // 4. Validate response status, headers, and body.
        self.check_response(
            ex,
            &ex_ref,
            op,
            &op_ref,
            route_match.head_fallback,
            &mut outcome,
        );

        // 5. Negative test auto-downgrade (`docs/rules.md` §2).
        if self.opts.downgrade_negative_tests
            && let Some(resp) = &ex.response
        {
            if (400..=499).contains(&resp.status) {
                for f in &mut outcome.findings {
                    if f.rule.is_request_rule() {
                        f.severity = Severity::Info;
                        f.details.insert(
                            "downgraded_reason".to_owned(),
                            Value::String("4xx_response".to_owned()),
                        );
                    }
                }
            } else if (200..=299).contains(&resp.status) {
                let has_req_error = outcome
                    .findings
                    .iter()
                    .any(|f| f.rule.is_request_rule() && f.severity == Severity::Error);
                if has_req_error {
                    for f in &mut outcome.findings {
                        if f.rule.is_request_rule() && f.severity == Severity::Error {
                            f.details
                                .insert("accepted_invalid_request".to_owned(), Value::Bool(true));
                        }
                    }
                }
            }
        }

        outcome
    }

    /// Builds the route finding for a request that did not match an operation.
    fn route_failure_finding(
        &self,
        route_outcome: RouteOutcome,
        ex: &Exchange,
        ex_ref: &ExchangeRef,
    ) -> Option<Finding> {
        match route_outcome {
            RouteOutcome::Matched(_) | RouteOutcome::Skipped { .. } => None,
            RouteOutcome::NotFound {
                trailing_slash_hint,
            } => {
                let mut details = Map::new();
                let mut msg = format!(
                    "undocumented path `{}` for method `{}`",
                    ex.request.path_and_query, ex.request.method
                );
                if let Some(hint) = trailing_slash_hint {
                    msg.push_str(&format!(" (did you mean `{hint}`?)"));
                    details.insert("hint".to_owned(), Value::String(hint));
                }
                Some(self.make_finding(
                    RuleId::RouteUndocumentedPath,
                    None,
                    msg,
                    ex_ref,
                    None,
                    MessagePart::Route,
                    None,
                    None,
                    details,
                ))
            }
            RouteOutcome::InvalidEncoding { raw_segment } => {
                let mut details = Map::new();
                details.insert(
                    "reason".to_owned(),
                    Value::String("invalid_utf8_percent_encoding".to_owned()),
                );
                details.insert("segment".to_owned(), Value::String(raw_segment.clone()));
                Some(self.make_finding(
                    RuleId::RouteUndocumentedPath,
                    None,
                    format!(
                        "path `{}` for method `{}` cannot be matched: segment `{raw_segment}` does not percent-decode to valid UTF-8",
                        ex.request.path_and_query, ex.request.method
                    ),
                    ex_ref,
                    None,
                    MessagePart::Route,
                    None,
                    None,
                    details,
                ))
            }
            RouteOutcome::MethodNotAllowed {
                template,
                allowed_methods,
            } => {
                let allowed: Vec<String> = allowed_methods
                    .iter()
                    .map(|m| m.as_str().to_owned())
                    .collect();
                let mut details = Map::new();
                details.insert("path_template".to_owned(), Value::String(template.clone()));
                details.insert("allowed_methods".to_owned(), json!(allowed));
                let msg = format!(
                    "undocumented method `{}` for path `{template}` (allowed: {})",
                    ex.request.method,
                    allowed.join(", ")
                );
                Some(self.make_finding(
                    RuleId::RouteUndocumentedMethod,
                    None,
                    msg,
                    ex_ref,
                    None,
                    MessagePart::Route,
                    None,
                    Some(JsonPointer::root().push("paths").push(&template)),
                    details,
                ))
            }
        }
    }

    /// Converts HAR capture problems into `SW-HAR-ENTRY-INCOMPLETE` findings. They are emitted
    /// whether or not the request matched an operation; `op` is attached only when it did.
    fn har_issue_findings(
        &self,
        ex: &Exchange,
        ex_ref: &ExchangeRef,
        op: Option<(&OperationRef, &JsonPointer)>,
    ) -> Vec<Finding> {
        ex.har_issues
            .iter()
            .map(|issue| {
                let (part, msg) = match issue {
                    HarIssue::ZeroStatus => (
                        MessagePart::ResponseStatus,
                        "HAR entry has status 0 or missing response (network/cancelled request)"
                            .to_owned(),
                    ),
                    HarIssue::InvalidStatus(status) => (
                        MessagePart::ResponseStatus,
                        format!(
                            "HAR entry has invalid response status `{status}` (expected 100..=599, or 0 for a failed request)"
                        ),
                    ),
                    HarIssue::InvalidMethod(method) => (
                        MessagePart::Route,
                        format!("HAR entry has invalid request method `{method}`; it was not verified"),
                    ),
                    HarIssue::ExternalFileReference(file) => (
                        MessagePart::ResponseBody,
                        format!(
                            "HAR response body references external file `{file}`; re-record with `recordHar: {{ content: 'embed' }}`"
                        ),
                    ),
                    HarIssue::MissingResponseText => (
                        MessagePart::ResponseBody,
                        "HAR response entry has non-zero content size but missing `content.text`"
                            .to_owned(),
                    ),
                    HarIssue::MissingResponseContent => (
                        MessagePart::ResponseBody,
                        "HAR response entry has no `content` object; the body was not captured"
                            .to_owned(),
                    ),
                    HarIssue::UnsupportedContentEncoding(enc) => (
                        MessagePart::ResponseBody,
                        format!(
                            "HAR response `content.encoding` `{enc}` is not supported (only `base64` or absent); body validation skipped"
                        ),
                    ),
                    HarIssue::InvalidBase64Body(err) => (
                        MessagePart::ResponseBody,
                        format!("HAR response base64 body could not be decoded: {err}"),
                    ),
                };
                self.make_finding(
                    RuleId::HarEntryIncomplete,
                    None,
                    msg,
                    ex_ref,
                    op.map(|(op_ref, _)| op_ref),
                    part,
                    None,
                    op.map(|(_, pointer)| pointer.clone()),
                    Map::new(),
                )
            })
            .collect()
    }

    fn should_skip_path(&self, path_and_query: &str) -> bool {
        if self.opts.skip_paths.is_empty() {
            return false;
        }
        let without_frag = path_and_query.split('#').next().unwrap_or(path_and_query);
        let raw_path = without_frag.split('?').next().unwrap_or(without_frag);
        // Compare decoded segment lists rather than a re-joined string, so an encoded `%2F`
        // inside one segment never turns into a segment boundary (`/p/a%2Fb` is not `/p/a/b`).
        let segments = normalize_request_path(path_and_query, &self.spec.base_paths)
            .ok()
            .map(|(segments, _)| segments);

        self.opts.skip_paths.iter().any(|prefix| {
            path_matches_prefix(raw_path, prefix)
                || segments
                    .as_deref()
                    .is_some_and(|segs| segments_match_prefix(segs, prefix))
        })
    }

    fn check_request(
        &self,
        ex: &Exchange,
        ex_ref: &ExchangeRef,
        op: &Operation,
        op_ref: &OperationRef,
        path_params: &std::collections::BTreeMap<String, String>,
        outcome: &mut CheckOutcome,
    ) {
        let query_params = parse_raw_query_params(&ex.request.path_and_query);
        let multi_param_names = op.template.multi_param_names();

        for param in &op.parameters {
            // Placeholders sharing one segment (`/{name}.{ext}`) are not extracted by the router;
            // the load-time `SW-SPEC-UNSUPPORTED` warning covers them, so skip them explicitly
            // instead of reporting them as missing.
            if param.location == ParamLocation::Path && multi_param_names.contains(&param.name) {
                continue;
            }
            self.check_parameter(
                ex,
                ex_ref,
                op,
                op_ref,
                param,
                path_params,
                &query_params,
                outcome,
            );
        }

        let Some(rb) = &op.request_body else {
            return;
        };

        if matches!(ex.request.body, CapturedBody::Empty) {
            if rb.required {
                outcome.findings.push(self.make_finding(
                    RuleId::ReqBodyMissing,
                    None,
                    format!(
                        "required request body is missing for {} {}",
                        op.method, op.template.raw
                    ),
                    ex_ref,
                    Some(op_ref),
                    MessagePart::RequestBody,
                    None,
                    Some(rb.pointer.clone()),
                    Map::new(),
                ));
            }
            return;
        }

        if rb.content.is_empty() {
            return;
        }

        let raw_ct = ex.request.first_header("content-type");
        let matched_media = raw_ct.and_then(MediaRange::parse).and_then(|concrete| {
            MediaRange::select_best(&rb.content, &concrete, |m| &m.media_range)
                .map(|spec_media| (concrete, spec_media))
        });

        let Some((concrete_ct, spec_media)) = matched_media else {
            let mut details = Map::new();
            details.insert(
                "observed_content_type".to_owned(),
                raw_ct.map_or(Value::Null, |s| Value::String(s.to_owned())),
            );
            outcome.findings.push(self.make_finding(
                RuleId::ReqContentType,
                None,
                format!(
                    "request Content-Type `{}` does not match any documented media type",
                    raw_ct.unwrap_or("<missing>")
                ),
                ex_ref,
                Some(op_ref),
                MessagePart::RequestBody,
                None,
                Some(rb.pointer.clone()),
                details,
            ));
            return;
        };

        if !concrete_ct.is_json() {
            outcome.findings.push(self.make_finding(
                RuleId::SpecUnsupported,
                None,
                format!("non-JSON request body (`{concrete_ct}`) schema validation is not supported in MVP"),
                ex_ref,
                Some(op_ref),
                MessagePart::RequestBody,
                None,
                Some(spec_media.pointer.clone()),
                Map::new(),
            ));
            return;
        }

        let Some(body_bytes) = self.extract_decoded_body(
            &ex.request.body,
            ex.request.first_header("content-encoding"),
            MessagePart::RequestBody,
            ex_ref,
            op_ref,
            &spec_media.pointer,
            outcome,
        ) else {
            return;
        };

        let parsed: Value = match serde_json::from_slice(&body_bytes) {
            Ok(v) => v,
            Err(err) => {
                outcome.findings.push(self.make_finding(
                    RuleId::ReqBodyUnparseable,
                    None,
                    format!("request body is not valid JSON: {err}"),
                    ex_ref,
                    Some(op_ref),
                    MessagePart::RequestBody,
                    None,
                    Some(spec_media.pointer.clone()),
                    Map::new(),
                ));
                return;
            }
        };

        if let Some(schema_ptr) = &spec_media.schema_pointer {
            self.validate_json_body(
                SchemaView::Request,
                schema_ptr,
                &parsed,
                RuleId::ReqBodySchema,
                MessagePart::RequestBody,
                ex_ref,
                op_ref,
                outcome,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_parameter(
        &self,
        ex: &Exchange,
        ex_ref: &ExchangeRef,
        op: &Operation,
        op_ref: &OperationRef,
        param: &Parameter,
        path_params: &std::collections::BTreeMap<String, String>,
        raw_query_params: &std::collections::BTreeMap<String, Vec<String>>,
        outcome: &mut CheckOutcome,
    ) {
        if matches!(param.location, ParamLocation::Cookie)
            || matches!(param.style, ParamStyle::Unsupported(_))
        {
            return;
        }

        let part = match param.location {
            ParamLocation::Path => MessagePart::RequestPath,
            ParamLocation::Query => MessagePart::RequestQuery,
            ParamLocation::Header => MessagePart::RequestHeader(param.name.clone()),
            ParamLocation::Cookie => return,
        };

        let coerce_ty = match param
            .schema_pointer
            .as_ref()
            .map(|ptr| self.coerce_type_for_schema(ptr))
        {
            Some(Ok(ty)) => Some(ty),
            Some(Err(reason)) => {
                outcome.findings.push(self.make_finding(
                    RuleId::SpecUnsupported,
                    None,
                    format!(
                        "{} parameter `{}` was not validated: {reason}",
                        param.location.as_str(),
                        param.raw_name
                    ),
                    ex_ref,
                    Some(op_ref),
                    part,
                    None,
                    param.schema_pointer.clone(),
                    Map::new(),
                ));
                return;
            }
            None => None,
        };

        let raw_values: Vec<&str> = match param.location {
            ParamLocation::Path => path_params
                .get(&param.name)
                .map(|v| vec![v.as_str()])
                .unwrap_or_default(),
            ParamLocation::Query => raw_query_params
                .get(&param.name)
                .map(|vals| vals.iter().map(String::as_str).collect())
                .unwrap_or_default(),
            ParamLocation::Header => ex.request.header_values(&param.name),
            ParamLocation::Cookie => Vec::new(),
        };

        if raw_values.is_empty() {
            if param.required {
                outcome.findings.push(self.make_finding(
                    RuleId::ReqParamMissing,
                    None,
                    format!(
                        "missing required {} parameter `{}`",
                        param.location.as_str(),
                        param.raw_name
                    ),
                    ex_ref,
                    Some(op_ref),
                    part,
                    None,
                    Some(param.pointer.clone()),
                    Map::new(),
                ));
            }
            return;
        }

        let (Some(schema_ptr), Some(coerce_ty)) = (&param.schema_pointer, coerce_ty) else {
            return;
        };

        // Split arrays on wire-level delimiters *before* decoding so that an escaped `%2C`
        // stays inside its element (CR-013).
        let values: Vec<String> = match (&coerce_ty, param.location) {
            (CoerceType::Array(_), ParamLocation::Path) => {
                let raw = raw_path_param_value(
                    &ex.request.path_and_query,
                    &self.spec.base_paths,
                    &op.template,
                    &param.name,
                )
                .unwrap_or_else(|| raw_values[0].to_owned());
                split_delimited(&raw, |element| {
                    decode_path_segment(element).unwrap_or_else(|| decode_query_component(element))
                })
            }
            (CoerceType::Array(_), ParamLocation::Query) if !param.explode => raw_values
                .iter()
                .flat_map(|raw| split_delimited(raw, decode_query_component))
                .collect(),
            (CoerceType::Array(_), ParamLocation::Header) => raw_values
                .iter()
                .flat_map(|raw| split_delimited(raw, str::to_owned))
                .collect(),
            (_, ParamLocation::Query) => raw_values
                .iter()
                .map(|raw| decode_query_component(raw))
                .collect(),
            _ => raw_values.iter().map(|v| (*v).to_owned()).collect(),
        };
        let value_refs: Vec<&str> = values.iter().map(String::as_str).collect();

        // Delimiters have already been applied above, so coerce every element as given.
        let coerced = match coerce_param_value(&value_refs, &coerce_ty, true) {
            Ok(v) => v,
            Err(err) => {
                outcome.findings.push(self.make_finding(
                    RuleId::ReqParamInvalid,
                    None,
                    format!(
                        "invalid {} parameter `{}`: {err}",
                        param.location.as_str(),
                        param.raw_name
                    ),
                    ex_ref,
                    Some(op_ref),
                    part,
                    None,
                    Some(schema_ptr.clone()),
                    Map::new(),
                ));
                return;
            }
        };

        if let Some(validator) = self.spec.validator_for(SchemaView::Request, schema_ptr) {
            for err in validator
                .iter_errors(&coerced)
                .take(self.opts.max_errors_per_body)
            {
                outcome.findings.push(self.make_finding(
                    RuleId::ReqParamInvalid,
                    None,
                    format!(
                        "invalid {} parameter `{}`: {err}",
                        param.location.as_str(),
                        param.raw_name
                    ),
                    ex_ref,
                    Some(op_ref),
                    part.clone(),
                    None,
                    Some(schema_ptr.clone()),
                    Map::new(),
                ));
            }
        }
    }

    fn check_response(
        &self,
        ex: &Exchange,
        ex_ref: &ExchangeRef,
        op: &Operation,
        op_ref: &OperationRef,
        head_fallback: bool,
        outcome: &mut CheckOutcome,
    ) {
        let Some(resp) = &ex.response else {
            return;
        };

        let Some(resp_spec) = op.responses.resolve(resp.status) else {
            outcome.undocumented_status = Some(resp.status);
            let mut details = Map::new();
            details.insert("status".to_owned(), json!(resp.status));
            outcome.findings.push(self.make_finding(
                RuleId::ResStatusUndocumented,
                None,
                format!(
                    "undocumented response status `{}` for {} {}",
                    resp.status, op.method, op.template.raw
                ),
                ex_ref,
                Some(op_ref),
                MessagePart::ResponseStatus,
                None,
                Some(op.pointer.push("responses")),
                details,
            ));

            // Record the undocumented status independently of its body (any status code); the
            // JSON body is only captured for 2xx responses, the scope of body inference.
            let mut observed = ObservedResponseJson {
                operation_id: op.id,
                status: resp.status,
                media_type: None,
                usage_pointer: None,
                schema_pointer: None,
                body: None,
                schema_violation: false,
            };
            if (200..=299).contains(&resp.status)
                && !head_fallback
                && let Some(raw_ct) = resp.first_header("content-type")
                && let Some(ct) = MediaRange::parse(raw_ct)
                && ct.is_json()
                && let CapturedBody::Complete(raw_bytes) = &resp.body
                && let Ok(decoded) = decode_body(
                    raw_bytes,
                    response_content_encoding(resp),
                    self.opts.max_body_size,
                )
                && let Ok(parsed) = serde_json::from_slice::<Value>(&decoded)
            {
                observed.media_type = Some(ct.to_string());
                observed.body = Some(parsed);
            }
            outcome.observed_response_json = Some(observed);
            return;
        };

        outcome.matched_status_key = Some(resp_spec.status);

        // Required response headers check.
        for header in &resp_spec.headers {
            if header.required && resp.first_header(&header.name).is_none() {
                outcome.findings.push(self.make_finding(
                    RuleId::ResHeaderMissing,
                    None,
                    format!("missing required response header `{}`", header.name),
                    ex_ref,
                    Some(op_ref),
                    MessagePart::ResponseHeader(header.name.clone()),
                    None,
                    Some(header.pointer.clone()),
                    Map::new(),
                ));
            }
        }

        if head_fallback || resp_spec.content.is_empty() {
            return;
        }

        // If HAR reported missing body text / external _file, avoid cascading into spurious body errors.
        if !ex.har_issues.is_empty() && matches!(resp.body, CapturedBody::Empty) {
            return;
        }

        let raw_ct = resp.first_header("content-type");
        let matched_media = raw_ct.and_then(MediaRange::parse).and_then(|concrete| {
            MediaRange::select_best(&resp_spec.content, &concrete, |m| &m.media_range)
                .map(|spec_media| (concrete, spec_media))
        });

        let Some((concrete_ct, spec_media)) = matched_media else {
            let mut details = Map::new();
            details.insert(
                "observed_content_type".to_owned(),
                raw_ct.map_or(Value::Null, |s| Value::String(s.to_owned())),
            );
            outcome.findings.push(self.make_finding(
                RuleId::ResContentType,
                None,
                format!(
                    "response Content-Type `{}` does not match any documented media type for status `{}`",
                    raw_ct.unwrap_or("<missing>"),
                    resp.status
                ),
                ex_ref,
                Some(op_ref),
                MessagePart::ResponseBody,
                None,
                Some(resp_spec.pointer.clone()),
                details,
            ));
            return;
        };

        if !concrete_ct.is_json() {
            outcome.findings.push(self.make_finding(
                RuleId::SpecUnsupported,
                None,
                format!(
                    "non-JSON response body (`{concrete_ct}`) schema validation is not supported in MVP"
                ),
                ex_ref,
                Some(op_ref),
                MessagePart::ResponseBody,
                None,
                Some(spec_media.pointer.clone()),
                Map::new(),
            ));
            return;
        }

        let Some(body_bytes) = self.extract_decoded_body(
            &resp.body,
            response_content_encoding(resp),
            MessagePart::ResponseBody,
            ex_ref,
            op_ref,
            &spec_media.pointer,
            outcome,
        ) else {
            return;
        };

        let parsed: Value = match serde_json::from_slice(&body_bytes) {
            Ok(v) => v,
            Err(err) => {
                outcome.findings.push(self.make_finding(
                    RuleId::ResBodyUnparseable,
                    None,
                    format!("response body is not valid JSON: {err}"),
                    ex_ref,
                    Some(op_ref),
                    MessagePart::ResponseBody,
                    None,
                    Some(spec_media.pointer.clone()),
                    Map::new(),
                ));
                return;
            }
        };

        let findings_before = outcome.findings.len();
        if let Some(schema_ptr) = &spec_media.schema_pointer {
            self.validate_json_body(
                SchemaView::Response,
                schema_ptr,
                &parsed,
                RuleId::ResBodySchema,
                MessagePart::ResponseBody,
                ex_ref,
                op_ref,
                outcome,
            );
        }
        let schema_violation = outcome.findings[findings_before..]
            .iter()
            .any(|f| f.rule == RuleId::ResBodySchema);

        if (200..=299).contains(&resp.status) {
            let resolved_ptr = spec_media.schema_pointer.as_ref().map(|p| {
                self.spec
                    .schemas
                    .resolved_pointer(p)
                    .cloned()
                    .unwrap_or_else(|| p.clone())
            });
            outcome.observed_response_json = Some(ObservedResponseJson {
                operation_id: op.id,
                status: resp.status,
                media_type: spec_media.pointer.parent().map(|(_, key)| key.to_owned()),
                usage_pointer: spec_media.schema_pointer.clone(),
                schema_pointer: resolved_ptr,
                body: Some(parsed),
                schema_violation,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_decoded_body(
        &self,
        captured: &CapturedBody,
        content_encoding: Option<&str>,
        part: MessagePart,
        ex_ref: &ExchangeRef,
        op_ref: &OperationRef,
        fallback_ptr: &JsonPointer,
        outcome: &mut CheckOutcome,
    ) -> Option<Vec<u8>> {
        let raw_bytes = match captured {
            CapturedBody::Empty => return Some(Vec::new()),
            CapturedBody::Complete(b) => b.as_ref(),
            CapturedBody::Truncated { reason, seen } => {
                outcome.truncated_bodies += 1;
                let mut details = Map::new();
                details.insert(
                    "reason".to_owned(),
                    Value::String(reason.as_str().to_owned()),
                );
                details.insert("seen_bytes".to_owned(), json!(seen));
                outcome.findings.push(self.make_finding(
                    RuleId::BodyTruncated,
                    None,
                    format!(
                        "body validation skipped: captured body truncated ({}, {seen} bytes seen)",
                        reason.as_str()
                    ),
                    ex_ref,
                    Some(op_ref),
                    part,
                    None,
                    Some(fallback_ptr.clone()),
                    details,
                ));
                return None;
            }
            CapturedBody::Aborted => {
                outcome.truncated_bodies += 1;
                let mut details = Map::new();
                details.insert("reason".to_owned(), Value::String("aborted".to_owned()));
                outcome.findings.push(self.make_finding(
                    RuleId::BodyTruncated,
                    None,
                    "body validation skipped: HTTP stream aborted before completion".to_owned(),
                    ex_ref,
                    Some(op_ref),
                    part,
                    None,
                    Some(fallback_ptr.clone()),
                    details,
                ));
                return None;
            }
        };

        match decode_body(raw_bytes, content_encoding, self.opts.max_body_size) {
            Ok(decoded) => Some(decoded.into_owned()),
            Err(err) => {
                let mut details = Map::new();
                if let DecodeError::UnsupportedEncoding(enc) = &err {
                    details.insert("content_encoding".to_owned(), Value::String(enc.clone()));
                }
                outcome.findings.push(self.make_finding(
                    RuleId::BodyUndecodable,
                    None,
                    format!("body validation skipped: {err}"),
                    ex_ref,
                    Some(op_ref),
                    part,
                    None,
                    Some(fallback_ptr.clone()),
                    details,
                ));
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_json_body(
        &self,
        view: SchemaView,
        schema_ptr: &JsonPointer,
        instance: &Value,
        rule: RuleId,
        part: MessagePart,
        ex_ref: &ExchangeRef,
        op_ref: &OperationRef,
        outcome: &mut CheckOutcome,
    ) {
        let root_schema_id = self.spec.schemas.id_for_pointer(schema_ptr);

        if let Some(validator) = self.spec.validator_for(view, schema_ptr) {
            for err in validator
                .iter_errors(instance)
                .take(self.opts.max_errors_per_body)
            {
                let inst_ptr_str = err.instance_path().to_string();
                let inst_ptr: JsonPointer =
                    inst_ptr_str.parse().unwrap_or_else(|_| JsonPointer::root());

                let spec_ptr = root_schema_id
                    .map(|id| locate_spec_pointer(&self.spec.schemas, id, instance, &inst_ptr))
                    .unwrap_or_else(|| schema_ptr.clone());

                let mut details = Map::new();
                details.insert(
                    "evaluation_path".to_owned(),
                    Value::String(err.evaluation_path().to_string()),
                );

                outcome.findings.push(self.make_finding(
                    rule,
                    None,
                    err.to_string(),
                    ex_ref,
                    Some(op_ref),
                    part.clone(),
                    Some(inst_ptr),
                    Some(spec_ptr),
                    details,
                ));
            }
        }

        // Direction-specific `readOnly` / `writeOnly` property check.
        if let Some(root_id) = root_schema_id {
            let (kind, ann_rule) = match view {
                SchemaView::Request => (AnnotationKind::ReadOnly, RuleId::ReqReadonlySent),
                SchemaView::Response => (AnnotationKind::WriteOnly, RuleId::ResWriteonlyReturned),
            };
            let schemas = &self.spec.schemas;
            let branch_matches = |branch: SchemaId, value: &Value| {
                self.spec
                    .validator_for(view, &schemas.get(branch).pointer)
                    .is_some_and(|validator| validator.is_valid(value))
            };
            for hit in find_annotated_properties(schemas, root_id, instance, kind, &branch_matches)
            {
                let msg = match view {
                    SchemaView::Request => format!(
                        "readOnly property `{}` at `{}` was sent in request body",
                        hit.property_name, hit.instance_pointer
                    ),
                    SchemaView::Response => format!(
                        "writeOnly property `{}` at `{}` was returned in response body",
                        hit.property_name, hit.instance_pointer
                    ),
                };
                outcome.findings.push(self.make_finding(
                    ann_rule,
                    None,
                    msg,
                    ex_ref,
                    Some(op_ref),
                    part.clone(),
                    Some(hit.instance_pointer),
                    Some(hit.spec_pointer),
                    Map::new(),
                ));
            }
        }
    }

    /// Derives how a parameter's wire string is converted before schema validation.
    ///
    /// `form` / `simple` serialization can express a scalar or a one-level array of scalars
    /// only, so the derivation never descends further than one `items` level; this also keeps
    /// recursive schemas (`A = {type: array, items: {$ref: A}}`) from looping (CR-006).
    /// Shapes the serialization cannot express are returned as `Err(reason)` and reported as
    /// `SW-SPEC-UNSUPPORTED` instead of being validated.
    fn coerce_type_for_schema(&self, schema_ptr: &JsonPointer) -> Result<CoerceType, String> {
        let Some(id) = self.spec.schemas.id_for_pointer(schema_ptr) else {
            return Ok(CoerceType::Any);
        };
        let node = self.spec.schemas.get(self.spec.schemas.deref_pure(id));
        match primary_type(&node.types) {
            Some("array") => {
                let Some(item_id) = node.items else {
                    return Ok(CoerceType::Array(Box::new(CoerceType::String)));
                };
                let item = self.spec.schemas.get(self.spec.schemas.deref_pure(item_id));
                match primary_type(&item.types) {
                    Some(nested @ ("array" | "object")) => Err(format!(
                        "array items of type `{nested}` cannot be represented by the parameter serialization style"
                    )),
                    other => Ok(CoerceType::Array(Box::new(scalar_coerce_type(other)))),
                }
            }
            Some("object") => Err(
                "object-valued parameters are not supported by the MVP parameter decoder"
                    .to_owned(),
            ),
            other => Ok(scalar_coerce_type(other)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_finding(
        &self,
        rule: RuleId,
        severity_override: Option<Severity>,
        message: String,
        ex_ref: &ExchangeRef,
        op_ref: Option<&OperationRef>,
        part: MessagePart,
        instance_pointer: Option<JsonPointer>,
        spec_pointer: Option<JsonPointer>,
        details: Map<String, Value>,
    ) -> Finding {
        let (spec_line, spec_column) = spec_pointer
            .as_ref()
            .and_then(|ptr| self.spec.source.spans.resolve_span(ptr))
            .map(|span| {
                self.spec
                    .source
                    .lines
                    .line_col(&self.spec.source.text, span.start)
            })
            .map_or((None, None), |(l, c)| (Some(l), Some(c)));

        let location = FindingLocation {
            part,
            instance_pointer,
            spec_pointer,
            spec_line,
            spec_column,
        };

        let method = op_ref.map_or("", |op| op.method.as_str());
        let path_template = op_ref.map_or("", |op| op.path.as_str());
        let fingerprint = compute_fingerprint(rule, method, path_template, &location);

        Finding {
            rule,
            severity: severity_override.unwrap_or_else(|| rule.meta().default_severity),
            message,
            fingerprint,
            exchange: ex_ref.clone(),
            operation: op_ref.cloned(),
            location,
            details,
        }
    }
}

/// `Content-Encoding` still to be applied to a response body; `None` when the capture already
/// holds the decoded body (HAR `content.text`), so it is not decoded twice (CR-015).
fn response_content_encoding(resp: &ResponseRecord) -> Option<&str> {
    if resp.content_decoded {
        None
    } else {
        resp.first_header("content-encoding")
    }
}

/// Returns the first non-`null` JSON Schema type of a node.
fn primary_type(types: &[String]) -> Option<&str> {
    types.iter().map(String::as_str).find(|t| *t != "null")
}

fn scalar_coerce_type(ty: Option<&str>) -> CoerceType {
    match ty {
        Some("integer") => CoerceType::Integer,
        Some("number") => CoerceType::Number,
        Some("boolean") => CoerceType::Boolean,
        Some("string") => CoerceType::String,
        _ => CoerceType::Any,
    }
}

/// Segment-wise `--skip-path` match against an already split and decoded request path.
fn segments_match_prefix(segments: &[String], prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    let clean_prefix = prefix.trim_end_matches('/');
    if clean_prefix.is_empty() {
        return segments.is_empty();
    }
    let Some(inner) = clean_prefix.strip_prefix('/') else {
        return false;
    };
    let mut prefix_segments = Vec::new();
    for raw in inner.split('/') {
        let Some(decoded) = decode_path_segment(raw) else {
            return false;
        };
        prefix_segments.push(decoded);
    }
    segments.len() >= prefix_segments.len()
        && segments
            .iter()
            .zip(&prefix_segments)
            .all(|(actual, expected)| actual == expected)
}

fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    let clean_prefix = prefix.trim_end_matches('/');
    if clean_prefix.is_empty() {
        return path == "/";
    }
    if let Some(rest) = path.strip_prefix(clean_prefix) {
        rest.is_empty() || rest.starts_with('/')
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::Method;

    use super::*;
    use crate::spec::LoadOptions;
    use crate::traffic::{RequestRecord, ResponseRecord};

    const PETSTORE_31: &str = r##"
openapi: 3.1.0
info:
  title: Petstore
  version: 1.0.0
servers:
  - url: https://api.example.com/v1
paths:
  /pets:
    post:
      operationId: createPet
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/Pet"
      responses:
        "201":
          description: created
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/Pet"
        "400":
          description: bad request
components:
  schemas:
    Pet:
      type: object
      additionalProperties: false
      required: [id, name, secret]
      properties:
        id:
          type: integer
          readOnly: true
        name:
          type: string
        secret:
          type: string
          writeOnly: true
"##;

    #[test]
    fn validates_readonly_writeonly_and_negative_test_downgrade() {
        let spec = Arc::new(
            Spec::load_from_str("petstore.yaml", PETSTORE_31, &LoadOptions::default()).unwrap(),
        );
        let engine = Engine::new(spec, CheckOptions::default());

        // 1. Valid request omitting readOnly `id`, response omitting writeOnly `secret`,
        //    plus a leaked writeOnly `secret` warning on a second call.
        let ex_ok = Exchange {
            seq: 0,
            origin: ExchangeOrigin::Har { file: 0, entry: 0 },
            request: RequestRecord {
                method: Method::POST,
                raw_url: "http://localhost/v1/pets".to_owned(),
                path_and_query: "/v1/pets".to_owned(),
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: CapturedBody::Complete(Bytes::from_static(
                    br#"{"name":"Milo","secret":"topsecret"}"#,
                )),
            },
            response: Some(ResponseRecord {
                content_decoded: false,
                status: 201,
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: CapturedBody::Complete(Bytes::from_static(br#"{"id":1,"name":"Milo"}"#)),
            }),
            har_issues: Vec::new(),
        };
        let out_ok = engine.check(&ex_ok);
        assert!(
            out_ok.findings.is_empty(),
            "got findings: {:?}",
            out_ok.findings
        );

        // 2. Request sends readOnly `id` AND response leaks writeOnly `secret` (no double schema error).
        let ex_ann = Exchange {
            seq: 1,
            origin: ExchangeOrigin::Har { file: 0, entry: 1 },
            request: RequestRecord {
                method: Method::POST,
                raw_url: "http://localhost/v1/pets".to_owned(),
                path_and_query: "/v1/pets".to_owned(),
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: CapturedBody::Complete(Bytes::from_static(
                    br#"{"id":99,"name":"Milo","secret":"topsecret"}"#,
                )),
            },
            response: Some(ResponseRecord {
                content_decoded: false,
                status: 201,
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: CapturedBody::Complete(Bytes::from_static(
                    br#"{"id":1,"name":"Milo","secret":"leaked"}"#,
                )),
            }),
            har_issues: Vec::new(),
        };
        let out_ann = engine.check(&ex_ann);
        assert_eq!(out_ann.findings.len(), 2);
        assert_eq!(out_ann.findings[0].rule, RuleId::ReqReadonlySent);
        assert_eq!(out_ann.findings[0].severity, Severity::Warning);
        assert_eq!(out_ann.findings[1].rule, RuleId::ResWriteonlyReturned);
        assert_eq!(out_ann.findings[1].severity, Severity::Warning);

        // 3. Negative test: invalid request + 400 response -> SW-REQ-* downgraded to Info.
        let ex_neg = Exchange {
            seq: 2,
            origin: ExchangeOrigin::Har { file: 0, entry: 2 },
            request: RequestRecord {
                method: Method::POST,
                raw_url: "http://localhost/v1/pets".to_owned(),
                path_and_query: "/v1/pets".to_owned(),
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: CapturedBody::Complete(Bytes::from_static(br#"{"name":123}"#)),
            },
            response: Some(ResponseRecord {
                content_decoded: false,
                status: 400,
                headers: Vec::new(),
                body: CapturedBody::Empty,
            }),
            har_issues: Vec::new(),
        };
        let out_neg = engine.check(&ex_neg);
        assert!(!out_neg.findings.is_empty());
        assert!(
            out_neg
                .findings
                .iter()
                .all(|f| f.severity == Severity::Info)
        );
        assert_eq!(
            out_neg.findings[0].details.get("downgraded_reason"),
            Some(&Value::String("4xx_response".to_owned()))
        );
    }

    fn engine_for(yaml: &str, opts: CheckOptions) -> Engine {
        let spec = Spec::load_from_str("spec.yaml", yaml, &LoadOptions::default())
            .unwrap_or_else(|err| panic!("spec failed to load: {err:?}"));
        Engine::new(Arc::new(spec), opts)
    }

    type TestResponse<'a> = Option<(u16, &'a [(&'a str, &'a str)], CapturedBody)>;

    fn exchange(
        method: Method,
        path_and_query: &str,
        request_headers: &[(&str, &str)],
        request_body: CapturedBody,
        response: TestResponse<'_>,
    ) -> Exchange {
        let to_owned = |headers: &[(&str, &str)]| {
            headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<Vec<_>>()
        };
        Exchange {
            seq: 0,
            origin: ExchangeOrigin::Har { file: 0, entry: 0 },
            request: RequestRecord {
                method,
                raw_url: format!("http://localhost{path_and_query}"),
                path_and_query: path_and_query.to_owned(),
                headers: to_owned(request_headers),
                body: request_body,
            },
            response: response.map(|(status, headers, body)| ResponseRecord {
                content_decoded: false,
                status,
                headers: to_owned(headers),
                body,
            }),
            har_issues: Vec::new(),
        }
    }

    fn rules_of(out: &CheckOutcome) -> Vec<RuleId> {
        out.findings.iter().map(|f| f.rule).collect()
    }

    const SIMPLE_PATH_PARAM: &str = r#"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /p/{id}:
    get:
      parameters:
        - {name: id, in: path, required: true, schema: {type: string}}
      responses:
        "200": {description: ok}
"#;

    /// CR-018: `--skip-path /p/a` must not swallow `/p/a%2Fb`, whose `id` is the single segment
    /// `a/b`.
    #[test]
    fn skip_path_compares_segments_without_rejoining_encoded_slash() {
        let engine = engine_for(
            SIMPLE_PATH_PARAM,
            CheckOptions {
                skip_paths: vec!["/p/a".to_owned()],
                ..CheckOptions::default()
            },
        );
        let ok = Some((200, &[][..], CapturedBody::Empty));

        let encoded = engine.check(&exchange(
            Method::GET,
            "/p/a%2Fb",
            &[],
            CapturedBody::Empty,
            ok.clone(),
        ));
        assert!(!encoded.skipped, "`/p/a%2Fb` must be checked");
        assert!(encoded.matched_operation.is_some());

        for skipped in ["/p/a", "/p/a/", "/p/a/b", "/p/%61"] {
            let out = engine.check(&exchange(
                Method::GET,
                skipped,
                &[],
                CapturedBody::Empty,
                ok.clone(),
            ));
            assert!(out.skipped, "`{skipped}` should be skipped");
        }
    }

    /// CR-018: a request segment with invalid UTF-8 is diagnosed instead of being matched with
    /// replacement characters.
    #[test]
    fn invalid_utf8_request_segment_is_reported() {
        let engine = engine_for(SIMPLE_PATH_PARAM, CheckOptions::default());
        let out = engine.check(&exchange(
            Method::GET,
            "/p/%FE",
            &[],
            CapturedBody::Empty,
            Some((200, &[][..], CapturedBody::Empty)),
        ));
        assert_eq!(rules_of(&out), vec![RuleId::RouteUndocumentedPath]);
        assert_eq!(
            out.findings[0].details.get("reason"),
            Some(&Value::String("invalid_utf8_percent_encoding".to_owned()))
        );
        assert!(out.matched_operation.is_none());
    }

    const PARAMS_SPEC: &str = r##"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /rec:
    get:
      parameters:
        - {name: x, in: query, schema: {$ref: "#/components/schemas/Nested"}}
        - {name: filter, in: query, required: true, schema: {type: object}}
        - {name: limit, in: query, schema: {type: integer}}
      responses:
        "200": {description: ok}
  /q:
    get:
      parameters:
        - name: tag
          in: query
          style: form
          explode: false
          schema: {type: array, items: {type: string, enum: ["a,b", "c"]}}
      responses:
        "200": {description: ok}
  /r/{ids}:
    get:
      parameters:
        - name: ids
          in: path
          required: true
          schema: {type: array, items: {type: string, enum: ["a,b", "c"]}}
      responses:
        "200": {description: ok}
  /s/v{ids}.json:
    get:
      parameters:
        - name: ids
          in: path
          required: true
          schema: {type: array, items: {type: string, enum: ["a,b", "c"]}}
      responses:
        "200": {description: ok}
  /c:
    get:
      parameters:
        - name: x
          in: query
          required: true
          content:
            application/json:
              schema: {type: object}
      responses:
        "200": {description: ok}
  /m/{name}.{ext}:
    get:
      parameters:
        - $ref: "#/components/parameters/Name"
        - $ref: "#/components/parameters/Ext"
        - {name: limit, in: query, required: true, schema: {type: integer}}
      responses:
        "200": {description: ok}
components:
  parameters:
    Name: {name: name, in: path, required: true, schema: {type: string}}
    Ext: {name: ext, in: path, required: true, schema: {type: string}}
  schemas:
    Nested:
      type: array
      items: {$ref: "#/components/schemas/Nested"}
"##;

    fn check_get(engine: &Engine, path_and_query: &str) -> CheckOutcome {
        engine.check(&exchange(
            Method::GET,
            path_and_query,
            &[],
            CapturedBody::Empty,
            Some((200, &[][..], CapturedBody::Empty)),
        ))
    }

    /// CR-006: a self-referencing array schema used to recurse forever while deriving the
    /// coercion type. Nested arrays and objects are reported as unsupported instead.
    #[test]
    fn recursive_and_object_parameters_are_reported_as_unsupported() {
        let engine = engine_for(PARAMS_SPEC, CheckOptions::default());

        let out = check_get(&engine, "/rec?x=1&filter=a&limit=2");
        assert_eq!(
            rules_of(&out),
            vec![RuleId::SpecUnsupported, RuleId::SpecUnsupported],
            "{:?}",
            out.findings
        );
        for name in ["`x`", "`filter`"] {
            assert!(
                out.findings.iter().any(|f| f.message.contains(name)),
                "{name}: {:?}",
                out.findings
            );
        }

        // Other parameters of the operation are still validated.
        let out = check_get(&engine, "/rec?x=1&filter=a&limit=two");
        assert!(rules_of(&out).contains(&RuleId::ReqParamInvalid));
    }

    /// CR-013: `%2C` is data, only a raw `,` separates non-exploded array elements.
    #[test]
    fn array_parameters_split_before_percent_decoding() {
        let engine = engine_for(PARAMS_SPEC, CheckOptions::default());

        for ok in [
            "/q?tag=a%2Cb",
            "/q?tag=a%2Cb,c",
            "/r/a%2Cb",
            "/r/a%2Cb,c",
            "/s/va%2Cb,c.json",
        ] {
            let out = check_get(&engine, ok);
            assert!(out.findings.is_empty(), "{ok}: {:?}", out.findings);
        }
        for bad in ["/q?tag=a,b", "/r/a,b", "/s/va,b.json"] {
            let out = check_get(&engine, bad);
            assert_eq!(
                rules_of(&out),
                vec![RuleId::ReqParamInvalid, RuleId::ReqParamInvalid],
                "{bad}"
            );
        }
    }

    /// CR-014: `content` parameters surface a load-time warning (reported as
    /// `SW-SPEC-UNSUPPORTED`) and are only checked for presence.
    #[test]
    fn content_parameters_are_flagged_and_presence_checked() {
        let engine = engine_for(PARAMS_SPEC, CheckOptions::default());
        assert!(
            engine.spec().warnings.iter().any(|w| w
                .message
                .contains("parameter `x` in `query` is described with `content`")),
            "{:?}",
            engine.spec().warnings
        );
        assert!(check_get(&engine, "/c?x=bad").findings.is_empty());
        assert_eq!(
            rules_of(&check_get(&engine, "/c")),
            vec![RuleId::ReqParamMissing]
        );
    }

    /// CR-014: parameters of a multi-placeholder segment are skipped explicitly, while the
    /// operation's other parameters are still validated.
    #[test]
    fn multi_placeholder_parameters_are_skipped_not_missing() {
        let engine = engine_for(PARAMS_SPEC, CheckOptions::default());
        assert!(check_get(&engine, "/m/a.json?limit=1").findings.is_empty());
        let out = check_get(&engine, "/m/a.json?limit=x");
        assert_eq!(rules_of(&out), vec![RuleId::ReqParamInvalid]);
    }

    const EXTERNAL_STRUCTURAL: &str = r#"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /ext:
    $ref: "./other.yaml#/paths/~1ext"
  /local:
    get:
      responses:
        "200":
          $ref: "./other.yaml#/components/responses/Ok"
        "404": {description: missing}
"#;

    fn engine_skipping_external(yaml: &str) -> Engine {
        let opts = LoadOptions {
            external_refs: crate::spec::ExternalRefPolicy::Skip,
            ..LoadOptions::default()
        };
        let spec = Spec::load_from_str("spec.yaml", yaml, &opts)
            .unwrap_or_else(|err| panic!("spec failed to load: {err:?}"));
        Engine::new(Arc::new(spec), CheckOptions::default())
    }

    /// CR-009: a Response skipped under `--external-refs skip` still documents its status code,
    /// so a matching response is not reported as `SW-RES-STATUS-UNDOCUMENTED`.
    #[test]
    fn skipped_external_response_keeps_status_documented() {
        let engine = engine_skipping_external(EXTERNAL_STRUCTURAL);
        let out = engine.check(&exchange(
            Method::GET,
            "/local",
            &[],
            CapturedBody::Empty,
            Some((
                200,
                &[("content-type", "application/json")][..],
                CapturedBody::Complete(Bytes::from_static(br#"{"anything":true}"#)),
            )),
        ));
        assert!(out.matched_operation.is_some());
        assert!(out.findings.is_empty(), "{:?}", out.findings);

        // Undocumented statuses are still reported.
        let out = engine.check(&exchange(
            Method::GET,
            "/local",
            &[],
            CapturedBody::Empty,
            Some((500, &[][..], CapturedBody::Empty)),
        ));
        assert_eq!(rules_of(&out), vec![RuleId::ResStatusUndocumented]);
    }

    /// CR-009: traffic for a Path Item skipped under `--external-refs skip` is excluded from
    /// verification instead of being reported as `SW-ROUTE-UNDOCUMENTED-PATH`.
    #[test]
    fn skipped_external_path_item_skips_matching_traffic() {
        let engine = engine_skipping_external(EXTERNAL_STRUCTURAL);
        assert!(
            engine
                .spec()
                .warnings
                .iter()
                .any(|w| w.message.contains("./other.yaml#/paths/~1ext")),
            "{:?}",
            engine.spec().warnings
        );
        let out = engine.check(&exchange(
            Method::DELETE,
            "/ext",
            &[],
            CapturedBody::Empty,
            Some((204, &[][..], CapturedBody::Empty)),
        ));
        assert!(out.skipped);
        assert!(out.findings.is_empty(), "{:?}", out.findings);

        // Other paths are still routed normally.
        let out = engine.check(&exchange(
            Method::GET,
            "/nowhere",
            &[],
            CapturedBody::Empty,
            Some((200, &[][..], CapturedBody::Empty)),
        ));
        assert_eq!(rules_of(&out), vec![RuleId::RouteUndocumentedPath]);
    }

    const DIRECTIONAL_REFS: &str = r##"
openapi: 3.1.0
info: {title: t, version: "1"}
paths:
  /all-of:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                properties:
                  secret: {type: string, writeOnly: true}
                allOf:
                  - $ref: "#/components/schemas/R"
  /shared:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: {$ref: "#/components/schemas/R"}
  /sibling:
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
                  secret: {$ref: "#/components/schemas/S", writeOnly: true}
    post:
      requestBody:
        content:
          application/json:
            schema:
              type: object
              required: [id]
              properties:
                id: {$ref: "#/components/schemas/S", readOnly: true}
      responses:
        "204": {description: ok}
components:
  schemas:
    S: {type: string}
    R: {required: [secret]}
"##;

    fn check_json_response(engine: &Engine, path: &str, body: &'static [u8]) -> CheckOutcome {
        engine.check(&exchange(
            Method::GET,
            path,
            &[],
            CapturedBody::Empty,
            Some((
                200,
                &[("content-type", "application/json")][..],
                CapturedBody::Complete(Bytes::from_static(body)),
            )),
        ))
    }

    /// CR-011: a writeOnly property may be omitted even when `required` reaches it through an
    /// `allOf` `$ref`, and returning it is a warning only.
    #[test]
    fn writeonly_required_through_all_of_ref_is_relaxed() {
        let engine = engine_for(DIRECTIONAL_REFS, CheckOptions::default());
        let out = check_json_response(&engine, "/all-of", b"{}");
        assert!(out.findings.is_empty(), "{:?}", out.findings);
        let out = check_json_response(&engine, "/all-of", br#"{"secret":"x"}"#);
        assert_eq!(rules_of(&out), vec![RuleId::ResWriteonlyReturned]);

        // The shared definition keeps its contract where nothing marks `secret` writeOnly.
        let out = check_json_response(&engine, "/shared", b"{}");
        assert_eq!(rules_of(&out), vec![RuleId::ResBodySchema]);
    }

    /// CR-011: 3.1 `{$ref: S, writeOnly: true}` / `{$ref: S, readOnly: true}` relax `required`
    /// in the matching direction, consistently with the annotation warnings.
    #[test]
    fn annotations_beside_refs_relax_required() {
        let engine = engine_for(DIRECTIONAL_REFS, CheckOptions::default());
        let out = check_json_response(&engine, "/sibling", b"{}");
        assert!(out.findings.is_empty(), "{:?}", out.findings);
        let out = check_json_response(&engine, "/sibling", br#"{"secret":"sent"}"#);
        assert_eq!(rules_of(&out), vec![RuleId::ResWriteonlyReturned]);

        let post = |body: &'static [u8]| {
            engine.check(&exchange(
                Method::POST,
                "/sibling",
                &[("content-type", "application/json")],
                CapturedBody::Complete(Bytes::from_static(body)),
                Some((204, &[][..], CapturedBody::Empty)),
            ))
        };
        let out = post(b"{}");
        assert!(out.findings.is_empty(), "{:?}", out.findings);
        let out = post(br#"{"id":"1"}"#);
        assert_eq!(rules_of(&out), vec![RuleId::ReqReadonlySent]);
    }

    fn one_of_spec(discriminator: &str) -> String {
        format!(
            r#"
openapi: 3.1.0
info: {{title: t, version: "1"}}
paths:
  /u:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                oneOf:
                  - type: object
                    required: [kind, field]
                    properties:
                      kind: {{const: a}}
                      field: {{type: string}}
                  - type: object
                    required: [kind, field]
                    properties:
                      kind: {{const: b}}
                      field: {{type: string, writeOnly: true}}
{discriminator}
"#
        )
    }

    /// CR-012: without a discriminator, only `oneOf` branches that validate the instance
    /// contribute writeOnly annotations; a type-only match is not enough.
    #[test]
    fn one_of_annotations_come_from_matching_branch_only() {
        let without = one_of_spec("");
        let with = one_of_spec(
            "                discriminator:\n                  propertyName: kind\n                  mapping: {a: \"#/paths/~1u/get/responses/200/content/application~1json/schema/oneOf/0\", b: \"#/paths/~1u/get/responses/200/content/application~1json/schema/oneOf/1\"}",
        );
        for spec in [without, with] {
            let engine = engine_for(&spec, CheckOptions::default());
            let out = check_json_response(&engine, "/u", br#"{"kind":"a","field":"public"}"#);
            assert!(out.findings.is_empty(), "{spec}\n{:?}", out.findings);
            let out = check_json_response(&engine, "/u", br#"{"kind":"b","field":"secret"}"#);
            assert_eq!(rules_of(&out), vec![RuleId::ResWriteonlyReturned], "{spec}");
        }
    }
}
