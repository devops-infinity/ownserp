pub mod args;
mod call;
mod recovery;
pub(crate) mod specs;

pub use call::{ToolContext, call};

use std::sync::Arc;

use rmcp::handler::server::tool::{schema_for_input, schema_for_output};
use rmcp::model::{JsonObject, MetaObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde_json::Value;

use crate::config::Settings;
use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::response::{
    BatchOutput, Envelope, HealthOutput, ImageItem, LensItem, ListOutput, LocationItem, NewsItem,
    OrganicItem, PatentItem, PlaceItem, ResolveOutput, ReviewItem, ScholarItem, ScrapeOutput,
    SessionOutput, ShoppingItem, Suggestion, VideoItem,
};
use crate::tools::args::{
    BatchArgs, HealthArgs, LensArgs, LocationsArgs, ResolveArgs, ReviewsArgs, ScrapeArgs,
    SearchArgs, SessionArgs,
};
use crate::tools::specs::{ToolKind, ToolSpec};

const MAX_RESULT_SIZE_KEY: &str = "anthropic/maxResultSizeChars";

pub fn definitions(settings: &Settings) -> Result<Vec<Tool>> {
    specs::enabled_specs(settings)
        .into_iter()
        .map(build_tool)
        .collect()
}

pub fn catalog() -> Result<Vec<Tool>> {
    specs::SPECS.iter().map(build_tool).collect()
}

fn build_tool(spec: &'static ToolSpec) -> Result<Tool> {
    let schema = match spec.kind {
        ToolKind::Search => input_schema::<SearchArgs>()?,
        ToolKind::Reviews => input_schema::<ReviewsArgs>()?,
        ToolKind::Lens => input_schema::<LensArgs>()?,
        ToolKind::Scrape => input_schema::<ScrapeArgs>()?,
        ToolKind::Locations => input_schema::<LocationsArgs>()?,
        ToolKind::Resolve => input_schema::<ResolveArgs>()?,
        ToolKind::Batch => input_schema::<BatchArgs>()?,
        ToolKind::Status => input_schema::<HealthArgs>()?,
        ToolKind::Usage => input_schema::<SessionArgs>()?,
    };
    let description = format!("{} {}", spec.description, specs::cost_sentence(spec));
    let mut meta = MetaObject::new();
    meta.insert(
        MAX_RESULT_SIZE_KEY.to_owned(),
        Value::from(crate::projection::MAX_RESULT_BYTES),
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
    Ok(match (spec.kind, spec.endpoint) {
        (ToolKind::Search, Some(Endpoint::Search)) => {
            attach_output_schema::<Envelope<OrganicItem>>(tool)
        }
        (ToolKind::Search, Some(Endpoint::Images)) => {
            attach_output_schema::<ListOutput<ImageItem>>(tool)
        }
        (ToolKind::Search, Some(Endpoint::News)) => {
            attach_output_schema::<ListOutput<NewsItem>>(tool)
        }
        (ToolKind::Search, Some(Endpoint::Places | Endpoint::Maps)) => {
            attach_output_schema::<ListOutput<PlaceItem>>(tool)
        }
        (ToolKind::Search, Some(Endpoint::Videos)) => {
            attach_output_schema::<ListOutput<VideoItem>>(tool)
        }
        (ToolKind::Search, Some(Endpoint::Shopping)) => {
            attach_output_schema::<ListOutput<ShoppingItem>>(tool)
        }
        (ToolKind::Search, Some(Endpoint::Scholar)) => {
            attach_output_schema::<ListOutput<ScholarItem>>(tool)
        }
        (ToolKind::Search, Some(Endpoint::Patents)) => {
            attach_output_schema::<ListOutput<PatentItem>>(tool)
        }
        (ToolKind::Search, Some(Endpoint::Autocomplete)) => {
            attach_output_schema::<ListOutput<Suggestion>>(tool)
        }
        (ToolKind::Reviews, _) => attach_output_schema::<ListOutput<ReviewItem>>(tool),
        (ToolKind::Lens, _) => attach_output_schema::<ListOutput<LensItem>>(tool),
        (ToolKind::Locations, _) => attach_output_schema::<ListOutput<LocationItem>>(tool),
        (ToolKind::Resolve, _) => attach_output_schema::<ResolveOutput>(tool),
        (ToolKind::Scrape, _) => attach_output_schema::<ScrapeOutput>(tool),
        (ToolKind::Batch, _) => attach_output_schema::<BatchOutput>(tool),
        (ToolKind::Usage, _) => attach_output_schema::<SessionOutput>(tool),
        (ToolKind::Status, _) => attach_output_schema::<HealthOutput>(tool),
        (ToolKind::Search, _) => tool,
    })
}

fn attach_output_schema<T: JsonSchema + 'static>(tool: Tool) -> Tool {
    let schema = strip_meta(schema_for_output::<T>());
    tool.with_raw_output_schema(schema)
}

fn strip_meta(schema: Arc<JsonObject>) -> Arc<JsonObject> {
    let mut object = schema.as_ref().clone();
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
