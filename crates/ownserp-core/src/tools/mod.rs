pub(crate) mod args;
mod call;
pub(crate) mod progress;
mod query;
mod recovery;
mod research;
pub(crate) mod specs;

pub use call::{ToolContext, call};
pub(crate) use call::{
    check_arguments, error_body, note_conditions, note_shared_files, settle_ledger_problem,
};
pub(crate) use recovery::drop_refused_calls;

use std::sync::Arc;

use rmcp::handler::server::tool::{schema_for_input, schema_for_output};
use rmcp::model::{JsonObject, MetaObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde_json::Value;

use crate::config::Settings;
use crate::error::{Error, Result};
use crate::projection::MAX_RESULT_BYTES;
use crate::tools::args::{
    AutocompleteArgs, BatchArgs, LensArgs, LocationsArgs, PlainSearchArgs, ResearchArgs,
    ResolveArgs, ReviewsArgs, ScrapeArgs, SearchArgs, StatusArgs, UsageArgs,
};
use crate::tools::specs::{ToolKind, ToolSpec};

const MAX_RESULT_SIZE_KEY: &str = "anthropic/maxResultSizeChars";
/// Argument that makes a repeated paid call over one server replay its first answer.
pub(crate) const RUN_ONCE_KEY: &str = "runOnceKey";
const RUN_ONCE_DESCRIPTION: &str =
    "A repeat with this key within 24 hours replays the answer at 0 credits.";

/// MCP definitions of the tools these settings enable.
pub fn definitions(settings: &Settings) -> Result<Vec<Tool>> {
    specs::enabled_specs(settings)
        .into_iter()
        .map(build_tool)
        .collect()
}

/// MCP definitions of every tool, enabled or not.
pub fn catalog() -> Result<Vec<Tool>> {
    specs::SPECS.iter().map(build_tool).collect()
}

fn build_tool(spec: &'static ToolSpec) -> Result<Tool> {
    let schema = match spec.kind {
        ToolKind::Search if spec.takes_query_operators() => input_schema::<SearchArgs>()?,
        ToolKind::Search => input_schema::<PlainSearchArgs>()?,
        ToolKind::Autocomplete => input_schema::<AutocompleteArgs>()?,
        ToolKind::Reviews => input_schema::<ReviewsArgs>()?,
        ToolKind::Lens => input_schema::<LensArgs>()?,
        ToolKind::Scrape => input_schema::<ScrapeArgs>()?,
        ToolKind::Locations => input_schema::<LocationsArgs>()?,
        ToolKind::Resolve => input_schema::<ResolveArgs>()?,
        ToolKind::Batch => input_schema::<BatchArgs>()?,
        ToolKind::Research => input_schema::<ResearchArgs>()?,
        ToolKind::Status => input_schema::<StatusArgs>()?,
        ToolKind::Usage => input_schema::<UsageArgs>()?,
    };
    let schema = if specs::free(spec) {
        schema
    } else {
        with_run_once_key(&schema)
    };
    let description = format!("{} {}", spec.description, specs::cost_sentence(spec));
    let mut meta = MetaObject::new();
    meta.insert(
        MAX_RESULT_SIZE_KEY.to_owned(),
        Value::from(MAX_RESULT_BYTES),
    );
    let tool = Tool::new(spec.name, description, schema)
        .with_title(spec.title)
        .with_meta(meta)
        .annotate(
            ToolAnnotations::with_title(spec.title)
                .read_only(specs::free(spec))
                .destructive(false)
                .idempotent(specs::free(spec))
                .open_world(spec.kind != ToolKind::Usage),
        );
    Ok(tool.with_raw_output_schema((spec.output_schema)()))
}

pub(crate) fn output_schema<T: JsonSchema + 'static>() -> Arc<JsonObject> {
    let mut schema = Value::Object(schema_for_output::<T>().as_ref().clone());
    compact_schema(&mut schema);
    let Value::Object(mut object) = schema else {
        return Arc::new(JsonObject::new());
    };
    object.remove("$schema");
    Arc::new(object)
}

const IMPLIED_FORMATS: [&str; 9] = [
    "uint", "uint8", "uint16", "uint32", "uint64", "int32", "int64", "double", "float",
];

fn compact_schema(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("description");
            map.remove("title");
            let implied = map
                .get("format")
                .and_then(Value::as_str)
                .is_some_and(|format| IMPLIED_FORMATS.contains(&format));
            if implied {
                map.remove("format");
            }
            if map.get("minimum") == Some(&Value::from(0)) {
                map.remove("minimum");
            }
            for (keyword, child) in map.iter_mut() {
                match (keyword.as_str(), child) {
                    (
                        "properties" | "patternProperties" | "$defs" | "definitions",
                        Value::Object(named),
                    ) => {
                        named.values_mut().for_each(compact_schema);
                    }
                    ("default" | "const" | "enum" | "examples", _) => {}
                    (_, child) => compact_schema(child),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(compact_schema),
        _ => {}
    }
}

fn with_run_once_key(schema: &Arc<JsonObject>) -> Arc<JsonObject> {
    let mut object = schema.as_ref().clone();
    if let Some(Value::Object(properties)) = object.get_mut("properties") {
        properties.insert(
            RUN_ONCE_KEY.to_owned(),
            serde_json::json!({
                "type": "string",
                "pattern": "^[A-Za-z0-9._:-]{8,128}$",
                "description": RUN_ONCE_DESCRIPTION,
            }),
        );
    }
    Arc::new(object)
}

fn input_schema<T: JsonSchema + 'static>() -> Result<Arc<JsonObject>> {
    let schema =
        schema_for_input::<T>().map_err(|error| Error::Config(format!("input schema: {error}")))?;
    let mut object = schema.as_ref().clone();
    object.remove("$schema");
    object.insert("additionalProperties".to_owned(), Value::Bool(false));
    Ok(Arc::new(object))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_schemas_drop_text_and_implied_keywords_but_keep_every_field() {
        let mut schema = serde_json::json!({
            "type": "object",
            "properties": {
                "credits": {"type": "integer", "format": "uint32", "minimum": 0, "description": "x"},
                "ratio": {"type": "number", "format": "double", "minimum": 1},
                "url": {"type": "string", "format": "uri", "title": "Url"},
                "title": {"type": ["string", "null"], "description": "x"},
                "description": {"type": "string", "default": {"title": "kept"}}
            },
            "$defs": {"title": {"type": "string", "title": "Title"}},
            "required": ["credits", "title"]
        });
        compact_schema(&mut schema);
        assert_eq!(
            schema,
            serde_json::json!({
                "type": "object",
                "properties": {
                    "credits": {"type": "integer"},
                    "ratio": {"type": "number", "minimum": 1},
                    "url": {"type": "string", "format": "uri"},
                    "title": {"type": ["string", "null"]},
                    "description": {"type": "string", "default": {"title": "kept"}}
                },
                "$defs": {"title": {"type": "string"}},
                "required": ["credits", "title"]
            })
        );
    }
}
