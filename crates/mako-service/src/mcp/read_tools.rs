//! MCP reads declared on the service's own OpenAPI GET operations.

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, header::AUTHORIZATION, request::Parts},
};
use rmcp::{
    ErrorData,
    handler::server::router::tool::{ToolRoute, ToolRouter},
    model::{CallToolResult, ContentBlock, Tool, ToolAnnotations},
};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tower::ServiceExt as _;

/// A malformed OpenAPI read declaration prevents the tool router from starting.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InvalidReadTool(String);

/// Register the GET operations annotated with `x-mcp = {tool, level: "read"}`.
///
/// # Errors
/// Invalid declarations and duplicate tool names prevent startup.
#[must_use = "Invalid read declarations must prevent startup"]
pub fn register<S: Send + Sync + 'static>(
    tools: &mut ToolRouter<S>,
    api: &Router,
    document: &utoipa::openapi::OpenApi,
) -> Result<(), InvalidReadTool> {
    register_operations(tools, api, document).map_err(|error| InvalidReadTool(error.to_string()))
}

/// Refuse unclassified tools before exposing an MCP endpoint.
///
/// # Errors
/// Returns the first tool whose hint and authority are missing or inconsistent.
#[must_use = "invalid tool authority must prevent startup"]
pub fn validate_authority(tools: Vec<Tool>) -> Result<(), InvalidReadTool> {
    for tool in tools {
        let hint = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
        let level = tool
            .meta
            .as_ref()
            .and_then(|m| m.0.get("x-mcp"))
            .and_then(|m| m["level"].as_str());
        if !crate::mcp_snapshot::valid_authority(hint, level) {
            return Err(InvalidReadTool(format!(
                "{}: missing or inconsistent readOnlyHint and _meta.x-mcp.level",
                tool.name
            )));
        }
    }
    Ok(())
}

// A payment suggestion posts its criteria to keep the payer's IBAN out of URLs.
fn manual_twin_matches(method: &str, declaration: &Value, tool: Option<&Tool>) -> bool {
    let hint = tool.and_then(|t| t.annotations.as_ref()?.read_only_hint);
    let allowed = match method {
        "get" => hint == Some(true),
        "post" if declaration["manual"] == true => true,
        "post" | "put" | "patch" | "delete" => hint == Some(false),
        _ => false,
    };
    allowed && crate::mcp_snapshot::valid_authority(hint, declaration["level"].as_str())
}

fn register_operations<S: Send + Sync + 'static>(
    tools: &mut ToolRouter<S>,
    api: &Router,
    document: &utoipa::openapi::OpenApi,
) -> anyhow::Result<()> {
    validate_authority(tools.list_all())?;
    for (path, item) in &document.paths.paths {
        for (method, operation) in [
            ("get", &item.get),
            ("post", &item.post),
            ("put", &item.put),
            ("patch", &item.patch),
            ("delete", &item.delete),
            ("head", &item.head),
            ("options", &item.options),
            ("trace", &item.trace),
        ] {
            let Some(operation) = operation else { continue };
            let Some(declaration) = operation.extensions.as_ref().and_then(|e| e.get("x-mcp"))
            else {
                continue;
            };
            let name = declaration["tool"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("missing MCP tool name on {path}"))?;
            let is_get = method == "get";
            if !is_get || declaration["manual"] == true {
                // A manual twin must never silently become a generated route.
                anyhow::ensure!(
                    manual_twin_matches(method, declaration, tools.get(name)),
                    "MCP declaration for {name} on {path} needs a matching handler"
                );
                continue;
            }
            anyhow::ensure!(
                declaration["level"] == "read",
                "only reads can generate an MCP tool: {path}"
            );
            anyhow::ensure!(!tools.has_route(name), "duplicate MCP tool {name}");
            let mut fields = Map::new();
            let mut required = Vec::new();
            let mut path_parameters = Vec::new();
            for param in operation.parameters.iter().flatten() {
                use utoipa::openapi::path::ParameterIn;
                anyhow::ensure!(
                    matches!(param.parameter_in, ParameterIn::Query | ParameterIn::Path),
                    "{name}: unsupported parameter {}",
                    param.name
                );
                let schema = parameter_schema(param, document, name)?;
                if matches!(param.required, utoipa::openapi::Required::True) {
                    required.push(param.name.clone());
                }
                if matches!(param.parameter_in, ParameterIn::Path) {
                    path_parameters.push(param.name.clone());
                }
                anyhow::ensure!(
                    fields.insert(param.name.clone(), schema).is_none(),
                    "{name}: duplicate argument {}",
                    param.name
                );
            }
            let input = json!({"type":"object","properties":fields,"required":required,"additionalProperties":false});
            let description = operation.summary.as_deref().unwrap_or(name);
            let mut tool = Tool::new(
                name.to_owned(),
                description.to_owned(),
                Arc::new(input.as_object().cloned().unwrap_or_default()),
            )
            .with_annotations(ToolAnnotations::new().read_only(true));
            if let Some(schema) = output_schema(operation, document)? {
                tool = tool.with_raw_output_schema(Arc::new(schema));
            }
            tool.meta = Some(super::read_meta());
            let api = api.clone();
            let path = path.clone();
            tools.add_route(ToolRoute::new_dyn(tool, move |context| {
                let args = context.arguments.unwrap_or_default();
                let parts = context.request_context.extensions.get::<Parts>();
                let request = build_request(
                    &path,
                    &path_parameters,
                    &fields,
                    &required,
                    &args,
                    parts.map(|p| &p.headers),
                );
                #[cfg(all(feature = "cedar", feature = "oidc"))]
                let request = request.map(|mut request| {
                    if let Some(key) =
                        parts.and_then(|p| p.extensions.get::<crate::oidc::DelegatedKey>())
                    {
                        request.extensions_mut().insert(key.clone());
                    }
                    request
                });
                let api = api.clone();
                Box::pin(async move { dispatch(api, request?).await.map(Into::into) })
            }));
        }
    }
    Ok(())
}

fn parameter_schema(
    param: &utoipa::openapi::path::Parameter,
    document: &utoipa::openapi::OpenApi,
    name: &str,
) -> anyhow::Result<Value> {
    let mut schema = serde_json::to_value(&param.schema)?;
    if let Some(component) = schema["$ref"]
        .as_str()
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
    {
        let definition = document
            .components
            .as_ref()
            .and_then(|c| c.schemas.get(component))
            .ok_or_else(|| anyhow::anyhow!("{name}: missing schema {component}"))?;
        schema = serde_json::to_value(definition)?;
    }
    anyhow::ensure!(
        schema.get("type").is_some(),
        "{name}: {} requires an inline parameter schema",
        param.name
    );
    if let Some(desc) = &param.description {
        schema["description"] = json!(desc);
    }
    Ok(schema)
}

/// Keep component references local to this tool, including recursive definitions.
fn output_schema(
    operation: &utoipa::openapi::path::Operation,
    document: &utoipa::openapi::OpenApi,
) -> anyhow::Result<Option<Map<String, Value>>> {
    let Some(response) = operation.responses.responses.get("200") else {
        return Ok(None);
    };
    let response = serde_json::to_value(response)?;
    let Some(mut root) = response
        .pointer("/content/application~1json/schema")
        .cloned()
    else {
        return Ok(None);
    };
    let components = document.components.as_ref().map(|c| &c.schemas);
    let resolve = |name: &str| -> anyhow::Result<Value> {
        let component = components
            .and_then(|schemas| schemas.get(name))
            .ok_or_else(|| anyhow::anyhow!("unknown response schema {name}"))?;
        Ok(serde_json::to_value(component)?)
    };
    if let Some(name) = root["$ref"]
        .as_str()
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
    {
        root = resolve(name)?;
    }
    if root["type"] != "object" {
        return Ok(None);
    }
    let mut pending = Vec::new();
    let mut definitions = Map::new();
    local_refs(&mut root, &mut pending);
    while let Some(name) = pending.pop() {
        if definitions.contains_key(&name) {
            continue;
        }
        let mut schema = resolve(&name)?;
        local_refs(&mut schema, &mut pending);
        definitions.insert(name, schema);
    }
    if !definitions.is_empty() {
        root["$defs"] = Value::Object(definitions);
    }
    Ok(root.as_object().cloned())
}

fn local_refs(node: &mut Value, pending: &mut Vec<String>) {
    match node {
        Value::Array(values) => values.iter_mut().for_each(|v| local_refs(v, pending)),
        Value::Object(fields) => {
            if let Some(reference) = fields.get_mut("$ref")
                && let Some(name) = reference
                    .as_str()
                    .and_then(|r| r.strip_prefix("#/components/schemas/"))
            {
                pending.push(name.to_owned());
                *reference = json!(format!("#/$defs/{name}"));
            }
            fields.values_mut().for_each(|v| local_refs(v, pending));
        }
        _ => {}
    }
}

async fn dispatch(api: Router, request: Request<Body>) -> Result<CallToolResult, ErrorData> {
    let Ok(response) = api.oneshot(request).await;
    let status = response.status();
    let unavailable = || ErrorData::internal_error("The service could not answer this read.", None);
    if status.is_server_error() {
        return Err(unavailable());
    }
    let body = axum::body::to_bytes(response.into_body(), 4 << 20)
        .await
        .map_err(|_| unavailable())?;
    if !status.is_success() {
        return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
            "GET refused ({status})"
        ))]));
    }
    let data: Value = serde_json::from_slice(&body).map_err(|_| unavailable())?;
    Ok(CallToolResult::structured(data))
}

fn build_request(
    path: &str,
    path_parameters: &[String],
    fields: &Map<String, Value>,
    required: &[String],
    args: &Map<String, Value>,
    headers: Option<&HeaderMap>,
) -> Result<Request<Body>, ErrorData> {
    let invalid = |msg: &str| ErrorData::invalid_params(msg.to_owned(), None);
    if args.keys().any(|key| !fields.contains_key(key))
        || required.iter().any(|key| !args.contains_key(key))
    {
        return Err(invalid("Unknown or missing read argument"));
    }
    for (name, value) in args {
        let schema = &fields[name];
        let accepts = |kind: &str| match kind {
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "integer" => value.is_i64() || value.is_u64(),
            "number" => value.is_number(),
            _ => false,
        };
        let typed = match &schema["type"] {
            Value::String(kind) => accepts(kind),
            Value::Array(types) => types.iter().filter_map(Value::as_str).any(accepts),
            _ => false,
        };
        if !typed
            || schema["enum"]
                .as_array()
                .is_some_and(|values| !values.contains(value))
        {
            return Err(invalid("Invalid read argument"));
        }
    }
    // Url performs component encoding. Only its origin-relative part reaches the local router.
    let mut url = reqwest::Url::parse("https://mako.invalid").expect("fixed URL");
    {
        let mut segments = url
            .path_segments_mut()
            .expect("fixed URL has path segments");
        segments.clear();
        for segment in path.trim_start_matches('/').split('/') {
            if let Some(name) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                let id = args
                    .get(name)
                    .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                    .filter(|s| !s.is_empty() && s != "." && s != "..")
                    .ok_or_else(|| invalid("Missing or invalid path identifier"))?;
                segments.push(&id);
            } else {
                segments.push(segment);
            }
        }
    }
    for (key, value) in args {
        if path_parameters.contains(key) {
            continue;
        }
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Number(_) | Value::Bool(_) => value.to_string(),
            _ => return Err(invalid("A read parameter must be a scalar")),
        };
        url.query_pairs_mut().append_pair(key, &text);
    }
    let mut request = Request::get(
        url.as_str()
            .strip_prefix("https://mako.invalid")
            .expect("fixed origin"),
    );
    if let Some(headers) = headers {
        for value in headers.get_all(AUTHORIZATION) {
            request = request.header(AUTHORIZATION, value);
        }
    } else {
        return Err(ErrorData::invalid_request("Missing caller context", None));
    }
    request
        .body(Body::empty())
        .map_err(|_| invalid("Invalid read request"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn arguments_are_encoded_and_only_the_callers_credentials_travel() {
        let fields = json!({"id":{"type":"string"},"category":{"type":"string"}});
        let args = json!({"id":"a/b","category":"strom&limit=2"});
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer caller"));
        headers.insert("x-role", HeaderValue::from_static("admin"));
        let path = "/api/v1/products/{id}";
        let ids = vec!["id".to_owned()];
        let request = build_request(
            path,
            &ids,
            fields.as_object().unwrap(),
            &ids,
            args.as_object().unwrap(),
            Some(&headers),
        )
        .unwrap();
        assert_eq!(
            request.uri(),
            "/api/v1/products/a%2Fb?category=strom%26limit%3D2"
        );
        assert_eq!(request.headers()[AUTHORIZATION], "Bearer caller");
        assert!(!request.headers().contains_key("x-role"));
        for bad in [
            json!({"id":".."}),
            json!({"id":true}),
            json!({"id":"a","tenant":"other"}),
            json!({}),
        ] {
            assert!(
                build_request(
                    path,
                    &ids,
                    fields.as_object().unwrap(),
                    &ids,
                    bad.as_object().unwrap(),
                    Some(&headers)
                )
                .is_err()
            );
        }
    }
}
