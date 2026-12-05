pub(crate) mod args;
mod call;
pub(crate) mod progress;
mod recovery;
mod research;
pub(crate) mod specs;

pub use call::{ToolContext, call};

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
                .open_world(true),
        );
    Ok(tool.with_raw_output_schema((spec.output_schema)()))
}

pub(crate) fn output_schema<T: JsonSchema + 'static>() -> Arc<JsonObject> {
    let mut object = schema_for_output::<T>().as_ref().clone();
    object.remove("$schema");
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
