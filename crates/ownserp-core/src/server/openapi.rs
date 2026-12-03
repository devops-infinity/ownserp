use std::collections::BTreeSet;

use rmcp::model::{JsonObject, Tool};
use serde_json::{Map, Value, json};

use super::rest::{
    OPENAPI_PATH, PROBLEM_CONTENT_TYPE, STATUS_TABLE, TOOLS_PATH, reads_by_get, rest_path,
};
use crate::{APP_NAME, VERSION};

const SCHEMA_REF_PREFIX: &str = "#/components/schemas/";
const RESPONSE_REF_PREFIX: &str = "#/components/responses/";
const PROBLEM_DESCRIPTION: &str = "The call failed. The body is an RFC 9457 problem document with the ownserp error code, message, and remedy.";
const DEFINITION_KEYS: [&str; 2] = ["$defs", "definitions"];

pub(super) fn document(tools: &[Tool]) -> Value {
    let mut schemas = Map::new();
    schemas.insert("Problem".to_owned(), problem_schema());
    let mut paths = Map::new();
    for tool in tools {
        let name = tool.name.as_ref();
        let input = hoist(
            &mut schemas,
            &format!("{name}.input"),
            tool.input_schema.as_ref(),
        );
        let output = tool
            .output_schema
            .as_ref()
            .map(|schema| hoist(&mut schemas, &format!("{name}.output"), schema.as_ref()));
        let mut item = Map::new();
        item.insert(
            "post".to_owned(),
            operation(tool, name.to_owned(), Some(&input), output.as_ref()),
        );
        if reads_by_get(name) {
            item.insert(
                "get".to_owned(),
                operation(tool, format!("{name}Read"), None, output.as_ref()),
            );
        }
        paths.insert(rest_path(name), Value::Object(item));
    }
    paths.insert(
        TOOLS_PATH.to_owned(),
        json!({ "get": meta_operation("listTools", "List the enabled tools with their schemas and REST paths.") }),
    );
    paths.insert(
        OPENAPI_PATH.to_owned(),
        json!({ "get": meta_operation("openapi", "This OpenAPI document, built from the enabled tools.") }),
    );
    json!({
        "openapi": "3.1.1",
        "info": {
            "title": APP_NAME,
            "version": VERSION,
            "description": "REST access to the same tools the MCP endpoint serves. Every POST takes the tool arguments as a JSON object and answers with the tool's structured result; every failure is an RFC 9457 problem document.",
        },
        "security": [{ "bearerAuth": [] }],
        "paths": paths,
        "components": {
            "schemas": schemas,
            "responses": problem_responses(),
            "securitySchemes": {
                "bearerAuth": {
                    "type": "http",
                    "scheme": "bearer",
                    "description": "A token that ownserp token create printed, of the form ownserp_<id>_<secret>, or the token part of a name:token entry in OWNSERP_BEARER_TOKENS or the bearer token file. Required unless the operator set require_token to false and configured no token.",
                },
            },
        },
    })
}

fn operation(
    tool: &Tool,
    operation_id: String,
    input: Option<&Value>,
    output: Option<&Value>,
) -> Value {
    let mut operation = Map::new();
    operation.insert("operationId".to_owned(), json!(operation_id));
    operation.insert(
        "summary".to_owned(),
        json!(tool.title.as_deref().unwrap_or(tool.name.as_ref())),
    );
    if let Some(description) = &tool.description {
        operation.insert("description".to_owned(), json!(description));
    }
    operation.insert("tags".to_owned(), json!(["tools"]));
    if let Some(input) = input {
        operation.insert(
            "requestBody".to_owned(),
            json!({
                "required": false,
                "description": "The tool arguments. An empty body counts as an empty object.",
                "content": { "application/json": { "schema": input } },
            }),
        );
    }
    let result = output
        .cloned()
        .unwrap_or_else(|| json!({ "type": "object" }));
    operation.insert(
        "responses".to_owned(),
        responses("The tool's structured result.", result, input.is_some()),
    );
    Value::Object(operation)
}

fn meta_operation(operation_id: &str, summary: &str) -> Value {
    json!({
        "operationId": operation_id,
        "summary": summary,
        "tags": ["meta"],
        "responses": responses(summary, json!({ "type": "object" }), false),
    })
}

fn responses(description: &str, schema: Value, takes_body: bool) -> Value {
    let mut statuses: BTreeSet<u16> = STATUS_TABLE
        .iter()
        .map(|(_, status, _)| status.as_u16())
        .collect();
    statuses.insert(405);
    if takes_body {
        statuses.insert(413);
    }
    let mut responses = Map::new();
    responses.insert(
        "200".to_owned(),
        json!({
            "description": description,
            "content": { "application/json": { "schema": schema } },
        }),
    );
    for status in statuses {
        let reference = format!("{RESPONSE_REF_PREFIX}{}", problem_response_name(status));
        responses.insert(status.to_string(), json!({ "$ref": reference }));
    }
    Value::Object(responses)
}

fn problem_response_name(status: u16) -> &'static str {
    match status {
        401 => "Unauthorized",
        405 => "MethodNotAllowed",
        429 | 503 => "RetryableProblem",
        _ => "Problem",
    }
}

fn problem_responses() -> Value {
    json!({
        "Problem": problem_response(None),
        "Unauthorized": problem_response(Some(json!({
            "WWW-Authenticate": {
                "description": "The scheme to authenticate with.",
                "required": true,
                "schema": { "type": "string", "const": "Bearer" },
            },
        }))),
        "MethodNotAllowed": problem_response(Some(json!({
            "Allow": {
                "description": "The methods this route answers.",
                "required": true,
                "schema": { "type": "string" },
            },
        }))),
        "RetryableProblem": problem_response(Some(json!({
            "Retry-After": {
                "description": "Seconds to wait before a retry, sent when the wait is known.",
                "schema": { "type": "integer", "minimum": 1 },
            },
        }))),
    })
}

fn problem_response(headers: Option<Value>) -> Value {
    let mut response = Map::new();
    response.insert("description".to_owned(), json!(PROBLEM_DESCRIPTION));
    if let Some(headers) = headers {
        response.insert("headers".to_owned(), headers);
    }
    response.insert(
        "content".to_owned(),
        json!({ PROBLEM_CONTENT_TYPE: { "schema": { "$ref": format!("{SCHEMA_REF_PREFIX}Problem") } } }),
    );
    Value::Object(response)
}

fn problem_schema() -> Value {
    json!({
        "type": "object",
        "required": ["type", "title", "status", "detail", "code", "message", "remedy", "isRetryable"],
        "properties": {
            "type": { "type": "string", "description": "A tag URI naming the error code." },
            "title": { "type": "string" },
            "status": { "type": "integer" },
            "detail": { "type": "string" },
            "instance": { "type": "string", "description": "The request id, echoed in the x-request-id header." },
            "code": { "type": "string", "description": "The stable ownserp error code." },
            "message": { "type": "string" },
            "remedy": { "type": "string" },
            "isRetryable": { "type": "boolean", "description": "Whether sending the same request again is safe and may succeed." },
            "retryAfterSecs": { "type": "integer", "minimum": 1, "description": "Seconds to wait before a retry, the same value as the Retry-After header." },
            "causes": { "type": "array", "items": { "type": "string" } },
            "nextCalls": {
                "type": "array",
                "description": "Tool calls that may help after this failure.",
                "items": {
                    "type": "object",
                    "required": ["tool", "arguments", "reason"],
                    "properties": {
                        "tool": { "type": "string" },
                        "arguments": { "type": "object" },
                        "reason": { "type": "string" },
                    },
                },
            },
        },
    })
}

fn hoist(schemas: &mut Map<String, Value>, base: &str, schema: &JsonObject) -> Value {
    let mut root = schema.clone();
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut definitions: Vec<(String, Value)> = Vec::new();
    for key in DEFINITION_KEYS {
        if let Some(Value::Object(found)) = root.remove(key) {
            for (name, definition) in found {
                let component = format!("{base}.{}", component_name(&name));
                let escaped = name.replace('~', "~0").replace('/', "~1");
                renames.push((
                    format!("#/{key}/{escaped}"),
                    format!("{SCHEMA_REF_PREFIX}{component}"),
                ));
                definitions.push((component, definition));
            }
        }
    }
    renames.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
    let root_ref = format!("{SCHEMA_REF_PREFIX}{base}");
    let mut root = Value::Object(root);
    rewrite_refs(&mut root, &renames, &root_ref);
    schemas.insert(base.to_owned(), root);
    for (component, mut definition) in definitions {
        rewrite_refs(&mut definition, &renames, &root_ref);
        schemas.insert(component, definition);
    }
    json!({ "$ref": root_ref })
}

fn component_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn rewrite_refs(value: &mut Value, renames: &[(String, String)], root_ref: &str) {
    match value {
        Value::Object(members) => {
            for (key, member) in members.iter_mut() {
                if key == "$ref"
                    && let Value::String(target) = member
                {
                    *target = relocated(target, renames, root_ref);
                } else {
                    rewrite_refs(member, renames, root_ref);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_refs(item, renames, root_ref);
            }
        }
        _ => {}
    }
}

fn relocated(target: &str, renames: &[(String, String)], root_ref: &str) -> String {
    for (from, to) in renames {
        if target == from {
            return to.clone();
        }
        if let Some(rest) = target.strip_prefix(from.as_str())
            && rest.starts_with('/')
        {
            return format!("{to}{rest}");
        }
    }
    match target.strip_prefix('#') {
        Some(pointer) => format!("{root_ref}{pointer}"),
        None => target.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::scratch_dir::ScratchDir;
    use crate::server::test_support::test_settings;

    fn collect_refs(value: &Value, found: &mut Vec<String>) {
        match value {
            Value::Object(members) => {
                for (key, member) in members {
                    if key == "$ref"
                        && let Some(target) = member.as_str()
                    {
                        found.push(target.to_owned());
                    } else {
                        collect_refs(member, found);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_refs(item, found);
                }
            }
            _ => {}
        }
    }

    fn assert_refs_resolve(document: &Value) {
        let mut refs = Vec::new();
        collect_refs(document, &mut refs);
        assert!(!refs.is_empty());
        for target in refs {
            let pointer = target
                .strip_prefix('#')
                .unwrap_or_else(|| panic!("{target} is not a local reference"));
            assert!(
                document.pointer(pointer).is_some(),
                "{target} does not resolve"
            );
        }
    }

    #[test]
    fn every_tool_gets_a_path_and_every_ref_resolves() {
        let scratch = ScratchDir::new("openapi");
        let settings = test_settings(&scratch, &[], true);
        let tools = crate::tools::definitions(&settings).expect("definitions");
        let document = document(&tools);
        assert_eq!(document["openapi"], "3.1.1");
        assert_eq!(document["info"]["title"], APP_NAME);
        assert_eq!(document["info"]["version"], VERSION);
        for tool in &tools {
            let path = rest_path(tool.name.as_ref());
            assert!(
                document["paths"][&path]["post"].is_object(),
                "{path} has no POST"
            );
        }
        assert!(document["paths"]["/v1/status"]["get"].is_object());
        assert!(document["paths"]["/v1/usage"]["get"].is_object());
        assert!(document["paths"]["/v1/search"]["get"].is_null());
        assert_refs_resolve(&document);
        let text = serde_json::to_string(&document).expect("serialize");
        let parsed: Value = serde_json::from_str(&text).expect("valid json");
        assert_eq!(parsed, document);
    }

    #[test]
    fn problem_responses_declare_the_headers_and_members_the_server_sends() {
        let scratch = ScratchDir::new("openapi-problem");
        let settings = test_settings(&scratch, &[], false);
        let tools = crate::tools::definitions(&settings).expect("definitions");
        let document = document(&tools);
        let responses = &document["paths"]["/v1/search"]["post"]["responses"];
        for (status, name) in [
            ("400", "Problem"),
            ("401", "Unauthorized"),
            ("405", "MethodNotAllowed"),
            ("429", "RetryableProblem"),
            ("500", "Problem"),
            ("503", "RetryableProblem"),
        ] {
            assert_eq!(
                responses[status]["$ref"],
                format!("{RESPONSE_REF_PREFIX}{name}"),
                "{status}"
            );
        }
        let components = &document["components"]["responses"];
        assert!(components["Problem"].get("headers").is_none());
        for (name, header, required) in [
            ("Unauthorized", "WWW-Authenticate", true),
            ("MethodNotAllowed", "Allow", true),
            ("RetryableProblem", "Retry-After", false),
        ] {
            let headers = components[name]["headers"].as_object().expect("headers");
            assert_eq!(headers.keys().collect::<Vec<_>>(), [header], "{name}");
            assert_eq!(
                headers[header]["required"].as_bool().unwrap_or(false),
                required,
                "{name}"
            );
        }
        let problem = &document["components"]["schemas"]["Problem"];
        assert_eq!(problem["properties"]["isRetryable"]["type"], "boolean");
        assert_eq!(problem["properties"]["retryAfterSecs"]["type"], "integer");
        assert_eq!(
            problem["properties"]["nextCalls"]["items"]["required"],
            json!(["tool", "arguments", "reason"])
        );
        assert!(
            problem["required"]
                .as_array()
                .is_some_and(|required| required.contains(&json!("isRetryable")))
        );
    }

    #[test]
    fn nested_definitions_move_into_components() {
        let schema: JsonObject = serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "item": { "$ref": "#/$defs/Item" },
                "again": { "$ref": "#/properties/item" },
            },
            "$defs": {
                "Item": { "type": "object", "properties": { "next": { "$ref": "#/$defs/Item" } } },
                "List<Item>": { "type": "array", "items": { "$ref": "#/$defs/Item" } },
            },
        }))
        .expect("schema");
        let tool = Tool::new("probe", "A probe.", Arc::new(schema));
        let document = document(&[tool]);
        assert!(
            document
                .pointer("/components/schemas/probe.input.Item")
                .is_some()
        );
        assert!(
            document
                .pointer("/components/schemas/probe.input.List_Item_")
                .is_some()
        );
        assert_refs_resolve(&document);
    }
}
