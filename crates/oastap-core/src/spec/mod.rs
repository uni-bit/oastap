//! OpenAPI 3.0 / 3.1 specification loader, `$ref` resolver, 3.0 -> 2020-12 normalizer,
//! and intermediate representation (IR).

pub mod error;
pub mod media;
pub mod model;
pub mod normalize;
pub mod refs;
pub mod resolve;
pub mod version;

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use http::Method;
use serde_json::Value;

pub use error::{ExternalRefPolicy, LoadOptions, SpecError, SpecWarning};
pub use media::MediaRange;
pub use model::{
    HeaderSpec, MediaContent, Operation, OperationId, ParamLocation, ParamStyle, Parameter,
    RequestBody, ResponseSpec, Responses, StatusKey, derive_base_paths,
};
pub use normalize::{build_directional_views, normalize_openapi_document};
use resolve::check_component_refs;
pub use resolve::{resolve_ref_chain, resolve_structural_refs};
pub use version::OasVersion;

use crate::pointer::JsonPointer;
use crate::router::{PathTemplate, Router};
use crate::schema::{SchemaArena, SchemaView, ValidatorKey, ValidatorSet};
use crate::source::{LoadLimits, SourceError, SourceFile};

/// Loaded and normalized OpenAPI 3.0 / 3.1 specification intermediate representation.
#[derive(Debug, Clone)]
pub struct Spec {
    pub version: OasVersion,
    pub source: SourceFile,
    pub base: Arc<Value>,
    pub request_doc: Arc<Value>,
    pub response_doc: Arc<Value>,
    pub base_paths: Vec<String>,
    pub operations: Vec<Operation>,
    pub router: Router,
    pub schemas: SchemaArena,
    pub validators: ValidatorSet,
    pub warnings: Vec<SpecWarning>,
}

impl Spec {
    /// Loads and parses an OpenAPI specification from disk.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError`] if reading, parsing, `$ref` resolution, normalization, route
    /// construction, or schema compilation fails.
    pub fn load_file(path: impl AsRef<Path>, opts: &LoadOptions) -> Result<Self, SpecError> {
        let path_ref = path.as_ref();
        let text = read_spec_file(path_ref, LoadLimits::default().max_bytes)?;
        Self::load_from_str(path_ref, text, opts)
    }

    /// Loads and parses an OpenAPI specification from an in-memory string.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError`] if parsing, `$ref` resolution, normalization, route construction,
    /// or schema compilation fails.
    pub fn load_from_str(
        path: impl AsRef<Path>,
        text: impl Into<Arc<str>>,
        opts: &LoadOptions,
    ) -> Result<Self, SpecError> {
        Self::load_from_str_with_limits(path, text, opts, LoadLimits::default())
    }

    /// Loads and parses an OpenAPI specification with explicit YAML/JSON [`LoadLimits`].
    ///
    /// # Errors
    ///
    /// Returns [`SpecError`] if parsing, `$ref` resolution, normalization, route construction,
    /// or schema compilation fails.
    pub fn load_from_str_with_limits(
        path: impl AsRef<Path>,
        text: impl Into<Arc<str>>,
        opts: &LoadOptions,
        limits: LoadLimits,
    ) -> Result<Self, SpecError> {
        let (source, mut doc) = SourceFile::parse_with_limits(path.as_ref(), text, limits)?;
        let mut warnings = Vec::new();

        let root_obj = doc.as_object().ok_or_else(|| SpecError::InvalidRootType {
            span: source
                .spans
                .resolve_span(&JsonPointer::root())
                .map(Into::into),
        })?;

        let version_ptr = JsonPointer::root().push("openapi");
        let version_val = root_obj
            .get("openapi")
            .ok_or(SpecError::MissingOpenApiVersion)?;
        let version_str = version_val
            .as_str()
            .ok_or_else(|| SpecError::UnsupportedVersion {
                found: version_val.to_string(),
                span: source.spans.resolve_span(&version_ptr).map(Into::into),
            })?;
        let version =
            OasVersion::parse(version_str).ok_or_else(|| SpecError::UnsupportedVersion {
                found: version_str.to_owned(),
                span: source.spans.resolve_span(&version_ptr).map(Into::into),
            })?;

        let base_paths = derive_base_paths(&doc, opts.base_path.as_deref());

        // Resolve non-schema structural `$ref`s (`PathItem`, `Parameter`, `RequestBody`, `Response`, `Header`).
        resolve_structural_refs(&mut doc, opts.external_refs, &source.spans, &mut warnings)?;
        check_component_refs(&doc, opts.external_refs, &source.spans, &mut warnings)?;

        // Rewrite schema `$ref`s (percent-encoded pointers, `$anchor`s, embedded `$id`
        // resources) to document-root pointers shared by the arena, views, and registry.
        refs::canonicalize_schema_refs(&mut doc, &mut warnings);

        // Normalize OpenAPI 3.0 schemas to JSON Schema Draft 2020-12 and check 3.1 dialect/external refs.
        normalize_openapi_document(&mut doc, version, opts.external_refs, &mut warnings)
            .map_err(|err| with_pointer_span(err, &source))?;

        // Build direction-specific views (`request_doc` and `response_doc`) for `readOnly`/`writeOnly`.
        let (request_doc, response_doc) = build_directional_views(&doc);

        // Extract operations and build the prioritized segment-trie router.
        let (operations, router) = extract_operations(&doc, &source, &mut warnings)?;

        // Collect all schema usage points, build cycle-tolerant SchemaArena, and pre-compile validators.
        // Declared-but-unused schemas join the arena for local `$ref` integrity (unresolved
        // targets, alias cycles); validators are still compiled for usage points (and the
        // `oneOf` / `anyOf` branches reachable from them) only.
        let usage_points = collect_schema_usage_points(&operations);
        let mut root_pointers: Vec<JsonPointer> =
            usage_points.iter().map(|(_, ptr)| ptr.clone()).collect();
        root_pointers.extend(collect_declared_schema_pointers(&doc));
        let schemas = SchemaArena::build(&doc, &root_pointers, &source.spans)?;

        let validator_keys: Vec<ValidatorKey> = usage_points
            .iter()
            .map(|(view, ptr)| {
                let resolved = schemas
                    .resolved_pointer(ptr)
                    .cloned()
                    .unwrap_or_else(|| ptr.clone());
                ValidatorKey {
                    view: *view,
                    pointer: resolved,
                }
            })
            .collect();

        // `oneOf` / `anyOf` branches get their own validators so annotation checks only trust
        // branches the instance actually matches.
        let branch_keys: Vec<ValidatorKey> = [SchemaView::Request, SchemaView::Response]
            .into_iter()
            .flat_map(|view| {
                let roots = usage_points
                    .iter()
                    .filter(|(usage_view, _)| *usage_view == view)
                    .filter_map(|(_, ptr)| schemas.id_for_pointer(ptr));
                let schemas = &schemas;
                schemas
                    .reachable_union_branches(roots)
                    .into_iter()
                    .map(move |id| ValidatorKey {
                        view,
                        pointer: schemas.get(schemas.deref_pure(id)).pointer.clone(),
                    })
            })
            .collect();

        let validators = ValidatorSet::compile_with_branches(
            &request_doc,
            &response_doc,
            &validator_keys,
            &branch_keys,
            opts.validate_formats,
            opts.lenient_spec,
            &source.spans,
            &mut warnings,
        )?;

        Ok(Self {
            version,
            source,
            base: Arc::new(doc),
            request_doc: Arc::new(request_doc),
            response_doc: Arc::new(response_doc),
            base_paths,
            operations,
            router,
            schemas,
            validators,
            warnings,
        })
    }

    /// Retrieves the pre-compiled validator for a schema usage-point pointer and direction.
    #[must_use]
    pub fn validator_for(
        &self,
        view: SchemaView,
        usage_pointer: &JsonPointer,
    ) -> Option<&jsonschema::Validator> {
        let resolved = self
            .schemas
            .resolved_pointer(usage_pointer)
            .unwrap_or(usage_pointer);
        self.validators.get(view, resolved)
    }
}

fn collect_schema_usage_points(operations: &[Operation]) -> Vec<(SchemaView, JsonPointer)> {
    let mut out = Vec::new();
    for op in operations {
        for param in &op.parameters {
            if let Some(ptr) = &param.schema_pointer {
                out.push((SchemaView::Request, ptr.clone()));
            }
        }
        if let Some(rb) = &op.request_body {
            for media in &rb.content {
                if let Some(ptr) = &media.schema_pointer {
                    out.push((SchemaView::Request, ptr.clone()));
                }
            }
        }
        for resp in op.responses.entries.values() {
            for media in &resp.content {
                if let Some(ptr) = &media.schema_pointer {
                    out.push((SchemaView::Response, ptr.clone()));
                }
            }
            for header in &resp.headers {
                if let Some(ptr) = &header.schema_pointer {
                    out.push((SchemaView::Response, ptr.clone()));
                }
            }
        }
    }
    out
}

/// Schema declaration sites that are not operation usage points: component schemas, the
/// schemas of component parameters/headers/request bodies/responses, and `content`
/// parameter schemas.
fn collect_declared_schema_pointers(doc: &Value) -> Vec<JsonPointer> {
    fn push_content_schemas(container: &Value, ptr: &JsonPointer, out: &mut Vec<JsonPointer>) {
        let Some(content) = container.get("content").and_then(Value::as_object) else {
            return;
        };
        for (media, media_val) in content {
            if media_val.get("schema").is_some() {
                out.push(ptr.push("content").push(media).push("schema"));
            }
        }
    }
    fn push_parameter_schemas(
        params: Option<&Value>,
        ptr: &JsonPointer,
        out: &mut Vec<JsonPointer>,
    ) {
        let Some(params) = params.and_then(Value::as_array) else {
            return;
        };
        for (idx, param) in params.iter().enumerate() {
            push_content_schemas(param, &ptr.push_index(idx), out);
        }
    }

    let mut out = Vec::new();
    if let Some(components) = doc.get("components").and_then(Value::as_object) {
        let comp_ptr = JsonPointer::root().push("components");
        if let Some(schemas) = components.get("schemas").and_then(Value::as_object) {
            let schemas_ptr = comp_ptr.push("schemas");
            out.extend(schemas.keys().map(|name| schemas_ptr.push(name)));
        }
        for section in ["parameters", "headers", "requestBodies", "responses"] {
            let Some(entries) = components.get(section).and_then(Value::as_object) else {
                continue;
            };
            let section_ptr = comp_ptr.push(section);
            for (name, entry) in entries {
                let entry_ptr = section_ptr.push(name);
                if entry.get("schema").is_some() {
                    out.push(entry_ptr.push("schema"));
                }
                push_content_schemas(entry, &entry_ptr, &mut out);
                if let Some(headers) = entry.get("headers").and_then(Value::as_object) {
                    let headers_ptr = entry_ptr.push("headers");
                    for (header_name, header) in headers {
                        if header.get("schema").is_some() {
                            out.push(headers_ptr.push(header_name).push("schema"));
                        }
                    }
                }
            }
        }
    }
    if let Some(paths) = doc.get("paths").and_then(Value::as_object) {
        let paths_ptr = JsonPointer::root().push("paths");
        for (raw_path, path_item) in paths {
            if raw_path.starts_with("x-") || !path_item.is_object() {
                continue;
            }
            let path_ptr = paths_ptr.push(raw_path);
            push_parameter_schemas(
                path_item.get("parameters"),
                &path_ptr.push("parameters"),
                &mut out,
            );
            for (method_key, _) in HTTP_METHODS {
                if let Some(op) = path_item.get(method_key) {
                    let params_ptr = path_ptr.push(method_key).push("parameters");
                    push_parameter_schemas(op.get("parameters"), &params_ptr, &mut out);
                }
            }
        }
    }
    out
}

const HTTP_METHODS: [(&str, Method); 8] = [
    ("get", Method::GET),
    ("put", Method::PUT),
    ("post", Method::POST),
    ("delete", Method::DELETE),
    ("options", Method::OPTIONS),
    ("head", Method::HEAD),
    ("patch", Method::PATCH),
    ("trace", Method::TRACE),
];

/// Fills in the source span of errors raised without access to the [`SourceFile`], using the
/// JSON Pointer they carry, so they render with a snippet.
fn with_pointer_span(err: SpecError, source: &SourceFile) -> SpecError {
    let span_of = |pointer: &str| {
        pointer
            .parse::<JsonPointer>()
            .ok()
            .and_then(|ptr| source.spans.resolve_span(&ptr))
            .map(Into::into)
    };
    match err {
        SpecError::InvalidStructure {
            pointer,
            message,
            span: None,
        } => SpecError::InvalidStructure {
            span: span_of(&pointer),
            pointer,
            message,
        },
        SpecError::ExternalRef {
            reference,
            pointer,
            span: None,
        } => SpecError::ExternalRef {
            span: span_of(&format!("{pointer}/$ref")).or_else(|| span_of(&pointer)),
            reference,
            pointer,
        },
        other => other,
    }
}

/// Reads a specification file as UTF-8 without reading more than `max_bytes + 1` bytes, so an
/// oversized input is rejected before it is fully loaded into memory.
///
/// # Errors
///
/// Returns [`SpecError::IoError`] if the file cannot be read or is not valid UTF-8, and
/// [`SourceError::InputTooLarge`] (wrapped in [`SpecError::Source`]) if it exceeds `max_bytes`.
pub fn read_spec_file(path: &Path, max_bytes: usize) -> Result<String, SpecError> {
    let io_error = |message: String| SpecError::IoError {
        path: path.display().to_string(),
        message,
    };
    let file = fs::File::open(path).map_err(|err| io_error(err.to_string()))?;
    let limit = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| io_error(err.to_string()))?;
    if bytes.len() > max_bytes {
        let actual = fs::metadata(path)
            .ok()
            .and_then(|meta| usize::try_from(meta.len()).ok())
            .unwrap_or(bytes.len());
        return Err(SourceError::InputTooLarge {
            actual,
            max: max_bytes,
        }
        .into());
    }
    String::from_utf8(bytes).map_err(|err| io_error(format!("file is not valid UTF-8: {err}")))
}

fn extract_operations(
    doc: &Value,
    source: &SourceFile,
    warnings: &mut Vec<SpecWarning>,
) -> Result<(Vec<Operation>, Router), SpecError> {
    let mut operations = Vec::new();
    let mut router = Router::new();

    let paths_ptr = JsonPointer::root().push("paths");
    let Some(paths_val) = doc.get("paths") else {
        return Ok((operations, router));
    };
    let paths_obj = paths_val
        .as_object()
        .ok_or_else(|| SpecError::InvalidStructure {
            pointer: paths_ptr.to_string(),
            message: "`paths` must be an object".to_owned(),
            span: source.spans.resolve_span(&paths_ptr).map(Into::into),
        })?;

    for (raw_path, path_item_val) in paths_obj {
        if raw_path.starts_with("x-") {
            continue;
        }
        let path_ptr = paths_ptr.push(raw_path);
        let path_span = source.spans.get(&path_ptr).and_then(|n| n.key_span);

        let Some(path_item_obj) = path_item_val.as_object() else {
            // An external Path Item skipped under `--external-refs skip`: keep the path routable
            // so matching traffic is skipped explicitly instead of being reported as undocumented.
            if path_item_val.as_bool() == Some(true) {
                let template = PathTemplate::parse(raw_path, path_span.map(Into::into))?;
                router.insert_skipped(&template, path_span)?;
                continue;
            }
            return Err(SpecError::InvalidStructure {
                pointer: path_ptr.to_string(),
                message: "path item must be an object".to_owned(),
                span: source.spans.resolve_span(&path_ptr).map(Into::into),
            });
        };

        let template = PathTemplate::parse(raw_path, path_span.map(Into::into))?;
        if template.has_multi_param_segment() {
            warnings.push(SpecWarning {
                message: format!(
                    "path template `{raw_path}` contains multiple parameters in a single segment; those parameters are not extracted and their validation will be skipped"
                ),
                pointer: Some(path_ptr.clone()),
                span: path_span,
                is_warning_severity: false,
            });
        }

        let path_level_params = parse_parameters(
            path_item_obj.get("parameters"),
            &path_ptr.push("parameters"),
            source,
            warnings,
        )?;

        let mut path_has_operation = false;
        for (method_key, method) in &HTTP_METHODS {
            let Some(op_val) = path_item_obj.get(*method_key) else {
                continue;
            };
            let op_ptr = path_ptr.push(*method_key);
            let op_obj = op_val
                .as_object()
                .ok_or_else(|| SpecError::InvalidStructure {
                    pointer: op_ptr.to_string(),
                    message: format!("operation `{method_key}` must be an object"),
                    span: source.spans.resolve_span(&op_ptr).map(Into::into),
                })?;

            path_has_operation = true;
            let op_id = OperationId(u32::try_from(operations.len()).unwrap_or(u32::MAX));

            let operation_id = op_obj
                .get("operationId")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let deprecated = op_obj
                .get("deprecated")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let op_level_params = parse_parameters(
                op_obj.get("parameters"),
                &op_ptr.push("parameters"),
                source,
                warnings,
            )?;
            let parameters = merge_parameters(path_level_params.clone(), op_level_params);

            let request_body = parse_request_body(
                op_obj.get("requestBody"),
                &op_ptr.push("requestBody"),
                source,
                warnings,
            )?;

            let responses = parse_responses(
                op_obj.get("responses"),
                &op_ptr.push("responses"),
                source,
                warnings,
            )?;

            let operation = Operation {
                id: op_id,
                method: method.clone(),
                template: template.clone(),
                operation_id,
                pointer: op_ptr,
                parameters,
                request_body,
                responses,
                deprecated,
            };

            router.insert(&template, method.clone(), op_id, path_span)?;
            operations.push(operation);
        }

        if !path_has_operation {
            router.register_template_only(&template, path_span)?;
        }
    }

    Ok((operations, router))
}

fn merge_parameters(path_params: Vec<Parameter>, op_params: Vec<Parameter>) -> Vec<Parameter> {
    let mut merged: BTreeMap<(ParamLocation, String), Parameter> = BTreeMap::new();
    for p in path_params {
        merged.insert((p.location, p.name.clone()), p);
    }
    for p in op_params {
        merged.insert((p.location, p.name.clone()), p);
    }
    merged.into_values().collect()
}

fn parse_parameters(
    params_val: Option<&Value>,
    params_ptr: &JsonPointer,
    source: &SourceFile,
    warnings: &mut Vec<SpecWarning>,
) -> Result<Vec<Parameter>, SpecError> {
    let Some(val) = params_val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| SpecError::InvalidStructure {
        pointer: params_ptr.to_string(),
        message: "`parameters` must be an array".to_owned(),
        span: source.spans.resolve_span(params_ptr).map(Into::into),
    })?;

    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let item_ptr = params_ptr.push_index(idx);
        if item.as_bool() == Some(true) {
            continue;
        }
        let obj = item
            .as_object()
            .ok_or_else(|| SpecError::InvalidStructure {
                pointer: item_ptr.to_string(),
                message: "parameter entry must be an object".to_owned(),
                span: source.spans.resolve_span(&item_ptr).map(Into::into),
            })?;

        let raw_name =
            obj.get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| SpecError::InvalidStructure {
                    pointer: item_ptr.to_string(),
                    message: "parameter missing string `name`".to_owned(),
                    span: source.spans.resolve_span(&item_ptr).map(Into::into),
                })?;

        let in_str =
            obj.get("in")
                .and_then(Value::as_str)
                .ok_or_else(|| SpecError::InvalidStructure {
                    pointer: item_ptr.to_string(),
                    message: "parameter missing string `in`".to_owned(),
                    span: source.spans.resolve_span(&item_ptr).map(Into::into),
                })?;

        let location = match in_str {
            "path" => ParamLocation::Path,
            "query" => ParamLocation::Query,
            "header" => ParamLocation::Header,
            "cookie" => ParamLocation::Cookie,
            other => {
                return Err(SpecError::InvalidStructure {
                    pointer: item_ptr.to_string(),
                    message: format!("unknown parameter location `in: {other}`"),
                    span: source.spans.resolve_span(&item_ptr).map(Into::into),
                });
            }
        };

        let name = if location == ParamLocation::Header {
            raw_name.to_ascii_lowercase()
        } else {
            raw_name.to_owned()
        };

        let required = if location == ParamLocation::Path {
            true
        } else {
            obj.get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };

        let default_style = match location {
            ParamLocation::Path | ParamLocation::Header => "simple",
            ParamLocation::Query | ParamLocation::Cookie => "form",
        };
        let style_str = obj
            .get("style")
            .and_then(Value::as_str)
            .unwrap_or(default_style);

        let style = match (location, style_str) {
            (ParamLocation::Path | ParamLocation::Header, "simple") => ParamStyle::Simple,
            (ParamLocation::Query, "form") => ParamStyle::Form,
            (_, other) => {
                warnings.push(SpecWarning {
                    message: format!(
                        "unsupported parameter style `{other}` for `{raw_name}` in `{in_str}`; parameter validation will be skipped"
                    ),
                    pointer: Some(item_ptr.clone()),
                    span: source.spans.resolve_span(&item_ptr),
                    is_warning_severity: false,
                });
                ParamStyle::Unsupported(other.to_owned())
            }
        };

        if location == ParamLocation::Cookie && !matches!(style, ParamStyle::Unsupported(_)) {
            warnings.push(SpecWarning {
                message: format!(
                    "cookie parameter `{raw_name}` schema validation is not supported in MVP; skipping"
                ),
                pointer: Some(item_ptr.clone()),
                span: source.spans.resolve_span(&item_ptr),
                is_warning_severity: false,
            });
        }

        let default_explode = style_str == "form";
        let explode = obj
            .get("explode")
            .and_then(Value::as_bool)
            .unwrap_or(default_explode);

        let schema_pointer = obj.get("schema").is_some().then(|| item_ptr.push("schema"));

        if schema_pointer.is_none()
            && let Some(content) = obj.get("content")
        {
            let media_types = content
                .as_object()
                .map(|map| map.keys().cloned().collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            let content_ptr = item_ptr.push("content");
            warnings.push(SpecWarning {
                message: format!(
                    "parameter `{raw_name}` in `{in_str}` is described with `content` (`{media_types}`); decoding such values is not supported, so only its presence is checked"
                ),
                span: source.spans.resolve_span(&content_ptr),
                pointer: Some(content_ptr),
                is_warning_severity: false,
            });
        }

        out.push(Parameter {
            name,
            raw_name: raw_name.to_owned(),
            location,
            required,
            style,
            explode,
            schema_pointer,
            pointer: item_ptr,
        });
    }

    Ok(out)
}

fn parse_request_body(
    rb_val: Option<&Value>,
    rb_ptr: &JsonPointer,
    source: &SourceFile,
    warnings: &mut Vec<SpecWarning>,
) -> Result<Option<RequestBody>, SpecError> {
    let Some(val) = rb_val else {
        return Ok(None);
    };
    if val.as_bool() == Some(true) {
        return Ok(None);
    }
    let obj = val.as_object().ok_or_else(|| SpecError::InvalidStructure {
        pointer: rb_ptr.to_string(),
        message: "`requestBody` must be an object".to_owned(),
        span: source.spans.resolve_span(rb_ptr).map(Into::into),
    })?;

    let required = obj
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let content = parse_content_map(
        obj.get("content"),
        &rb_ptr.push("content"),
        source,
        warnings,
    )?;

    Ok(Some(RequestBody {
        required,
        content,
        pointer: rb_ptr.clone(),
    }))
}

fn parse_responses(
    res_val: Option<&Value>,
    res_ptr: &JsonPointer,
    source: &SourceFile,
    warnings: &mut Vec<SpecWarning>,
) -> Result<Responses, SpecError> {
    let Some(val) = res_val else {
        return Ok(Responses::default());
    };
    let obj = val.as_object().ok_or_else(|| SpecError::InvalidStructure {
        pointer: res_ptr.to_string(),
        message: "`responses` must be an object".to_owned(),
        span: source.spans.resolve_span(res_ptr).map(Into::into),
    })?;

    let mut entries = BTreeMap::new();
    for (raw_status, spec_val) in obj {
        if raw_status.starts_with("x-") {
            continue;
        }
        let status_ptr = res_ptr.push(raw_status);
        let status = StatusKey::parse(raw_status).ok_or_else(|| SpecError::InvalidStructure {
            pointer: status_ptr.to_string(),
            message: format!("invalid response status key `{raw_status}`"),
            span: source.spans.resolve_span(&status_ptr).map(Into::into),
        })?;

        // An external Response skipped under `--external-refs skip` (already reported as a
        // warning) still documents its status code; only its content and headers are unknown.
        if spec_val.as_bool() == Some(true) {
            entries.insert(
                status,
                ResponseSpec {
                    status,
                    content: Vec::new(),
                    headers: Vec::new(),
                    pointer: status_ptr,
                },
            );
            continue;
        }
        let spec_obj = spec_val
            .as_object()
            .ok_or_else(|| SpecError::InvalidStructure {
                pointer: status_ptr.to_string(),
                message: "response entry must be an object".to_owned(),
                span: source.spans.resolve_span(&status_ptr).map(Into::into),
            })?;

        let content = parse_content_map(
            spec_obj.get("content"),
            &status_ptr.push("content"),
            source,
            warnings,
        )?;
        let headers =
            parse_response_headers(spec_obj.get("headers"), &status_ptr.push("headers"), source)?;

        entries.insert(
            status,
            ResponseSpec {
                status,
                content,
                headers,
                pointer: status_ptr,
            },
        );
    }

    Ok(Responses { entries })
}

fn parse_content_map(
    content_val: Option<&Value>,
    content_ptr: &JsonPointer,
    source: &SourceFile,
    warnings: &mut Vec<SpecWarning>,
) -> Result<Vec<MediaContent>, SpecError> {
    let Some(val) = content_val else {
        return Ok(Vec::new());
    };
    let obj = val.as_object().ok_or_else(|| SpecError::InvalidStructure {
        pointer: content_ptr.to_string(),
        message: "`content` must be an object".to_owned(),
        span: source.spans.resolve_span(content_ptr).map(Into::into),
    })?;

    let mut out = Vec::with_capacity(obj.len());
    for (raw_media, media_val) in obj {
        let media_ptr = content_ptr.push(raw_media);
        let media_range =
            MediaRange::parse(raw_media).ok_or_else(|| SpecError::InvalidStructure {
                pointer: media_ptr.to_string(),
                message: format!("invalid media type `{raw_media}`"),
                span: source.spans.resolve_span(&media_ptr).map(Into::into),
            })?;

        let media_obj = media_val
            .as_object()
            .ok_or_else(|| SpecError::InvalidStructure {
                pointer: media_ptr.to_string(),
                message: "media type entry must be an object".to_owned(),
                span: source.spans.resolve_span(&media_ptr).map(Into::into),
            })?;

        let schema_pointer = media_obj
            .get("schema")
            .is_some()
            .then(|| media_ptr.push("schema"));

        if !media_range.is_json() && !media_range.is_wildcard() {
            warnings.push(SpecWarning {
                message: format!(
                    "non-JSON media type `{raw_media}` body schema validation is not supported in MVP"
                ),
                pointer: Some(media_ptr.clone()),
                span: source.spans.resolve_span(&media_ptr),
                is_warning_severity: false,
            });
        }

        out.push(MediaContent {
            media_range,
            schema_pointer,
            pointer: media_ptr,
        });
    }

    Ok(out)
}

fn parse_response_headers(
    headers_val: Option<&Value>,
    headers_ptr: &JsonPointer,
    source: &SourceFile,
) -> Result<Vec<HeaderSpec>, SpecError> {
    let Some(val) = headers_val else {
        return Ok(Vec::new());
    };
    let obj = val.as_object().ok_or_else(|| SpecError::InvalidStructure {
        pointer: headers_ptr.to_string(),
        message: "`headers` must be an object".to_owned(),
        span: source.spans.resolve_span(headers_ptr).map(Into::into),
    })?;

    let mut out = Vec::with_capacity(obj.len());
    for (raw_name, header_val) in obj {
        let header_ptr = headers_ptr.push(raw_name);
        if header_val.as_bool() == Some(true) {
            continue;
        }
        let header_obj = header_val
            .as_object()
            .ok_or_else(|| SpecError::InvalidStructure {
                pointer: header_ptr.to_string(),
                message: "response header entry must be an object".to_owned(),
                span: source.spans.resolve_span(&header_ptr).map(Into::into),
            })?;

        let name = raw_name.to_ascii_lowercase();
        let required = if name == "content-type" {
            false
        } else {
            header_obj
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let schema_pointer = header_obj
            .get("schema")
            .is_some()
            .then(|| header_ptr.push("schema"));

        out.push(HeaderSpec {
            name,
            required,
            schema_pointer,
            pointer: header_ptr,
        });
    }

    Ok(out)
}
