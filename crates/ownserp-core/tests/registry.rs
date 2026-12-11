//! Tests for the tool registry and its schemas.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test fails loudly on any value it did not expect"
)]

mod common;

use std::collections::BTreeSet;

use std::time::Duration;

use common::{ScratchDir, no_env, settings_in};
use ownserp_core::{MAX_RESULT_BYTES, OwnserpHandler, SPECS, tool_catalog};
use serde_json::{Map, Value};

const MAX_INPUT_SCHEMA_BYTES: usize = 4_400;

#[test]
fn catalog_tools_have_unique_plain_names_and_complete_schemas() {
    let scratch = ScratchDir::new("catalog");
    let handler = OwnserpHandler::new(common::settings(&scratch)).expect("handler");
    let tools = handler.tools();
    assert_eq!(tools.len(), 18, "batch stays disabled by default");
    let mut names = BTreeSet::new();
    let mut descriptions = BTreeSet::new();
    for tool in tools {
        assert!(
            !tool.name.contains("serper")
                && tool
                    .name
                    .chars()
                    .all(|character| character.is_ascii_lowercase() || character == '_'),
            "{} is not a plain snake_case name",
            tool.name
        );
        assert!(
            tool.name.len() <= 64,
            "{} is longer than 64 characters",
            tool.name
        );
        assert!(
            names.insert(tool.name.to_string()),
            "{} is duplicated",
            tool.name
        );
        let description = tool.description.clone().unwrap_or_default();
        assert!(!description.is_empty(), "{} has no description", tool.name);
        assert!(
            description.len() <= 2048,
            "{} description is {} bytes",
            tool.name,
            description.len()
        );
        assert!(
            descriptions.insert(description.clone()),
            "{} repeats another description",
            tool.name
        );
        assert!(
            tool.output_schema.is_some(),
            "{} has no output schema",
            tool.name
        );
        assert_eq!(
            tool.input_schema.get("type"),
            Some(&Value::String("object".to_owned())),
            "{} input schema is not object rooted",
            tool.name
        );
        assert_eq!(
            tool.input_schema.get("additionalProperties"),
            Some(&Value::Bool(false)),
            "{} accepts unknown fields",
            tool.name
        );
        let annotations = tool.annotations.as_ref().expect("annotations");
        let free = matches!(
            tool.name.as_ref(),
            "locations" | "usage" | "status" | "resolve"
        );
        assert_eq!(
            annotations.read_only_hint,
            Some(free),
            "{} spends credits, so it must not report read-only",
            tool.name
        );
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(
            annotations.idempotent_hint,
            Some(free),
            "{} must report idempotent only when a repeat costs nothing",
            tool.name
        );
        assert_eq!(
            annotations.open_world_hint,
            Some(tool.name != "usage"),
            "{} reaches the open web unless it only reads the local ledger",
            tool.name
        );
    }
    assert!(names.contains("search"));
    assert!(names.contains("usage"));
    assert!(names.contains("locations"));
}

#[test]
fn the_server_info_declares_tools_and_both_protocol_versions() {
    use rmcp::ServerHandler;

    let scratch = ScratchDir::new("info");
    let handler = OwnserpHandler::new(common::settings(&scratch)).expect("handler");
    let info = handler.get_info();
    assert!(info.capabilities.tools.is_some());
    assert!(info.instructions.is_some());
    assert_eq!(info.server_info.name, "OwnSERP");
    let versions = handler.supported_protocol_versions();
    assert_eq!(versions.len(), 2);
    assert!(
        versions
            .iter()
            .any(|version| version.to_string() == "2026-07-28")
    );
    assert!(
        versions
            .iter()
            .any(|version| version.to_string() == "2025-11-25")
    );
}

#[test]
fn catalog_fits_the_measured_budget() {
    let scratch = ScratchDir::new("budget");
    let handler = OwnserpHandler::new(common::settings(&scratch)).expect("handler");
    let bytes = serde_json::to_vec(handler.tools()).expect("serialize catalog");
    assert!(
        bytes.len() < 82_000,
        "default tools list is {} bytes, above the 82 KB budget",
        bytes.len()
    );
}

#[test]
fn the_batch_tool_appears_only_when_enabled() {
    let base = ScratchDir::new("gate");
    let handler = OwnserpHandler::new(common::settings(&base)).expect("handler");
    assert!(!handler.tools().iter().any(|tool| tool.name == "batch"));

    let scratch = ScratchDir::new("batch-enabled");
    let enabled = settings_in(&scratch, no_env, |overrides| {
        let mut built = overrides;
        built.enable_batch = Some(true);
        built
    })
    .expect("settings");
    let handler = OwnserpHandler::new(enabled).expect("handler");
    let batch = handler
        .tools()
        .iter()
        .find(|tool| tool.name == "batch")
        .expect("batch is listed once enabled");
    let description = batch.description.as_deref().expect("description");
    for switch in [
        "enable_batch = true is set in the profile",
        "`ownserp serve --enable-batch`",
    ] {
        assert!(description.contains(switch), "{switch}: {description}");
    }
    assert!(
        !description.contains("OWNSERP_ENABLE_BATCH"),
        "{description}"
    );
    assert!(
        !description.contains("or the --enable-batch flag"),
        "{description}"
    );
    let annotations = batch.annotations.as_ref().expect("annotations");
    assert_eq!(
        annotations.read_only_hint,
        Some(false),
        "batch spends credits, so it must not report read-only"
    );
    assert_eq!(
        annotations.idempotent_hint,
        Some(false),
        "a repeated batch spends credits again"
    );
}

fn properties_of(schema: &Map<String, Value>) -> Vec<(String, &Value)> {
    let mut found: Vec<(String, &Value)> = schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, property)| (name.clone(), property))
        .collect();
    for (definition, body) in schema
        .get("$defs")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        for (name, property) in body
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            found.push((format!("{definition}.{name}"), property));
        }
    }
    found
}

#[test]
fn every_input_property_carries_a_description() {
    for tool in tool_catalog().expect("catalog") {
        for (name, property) in properties_of(&tool.input_schema) {
            let description = property
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default();
            assert!(
                !description.trim().is_empty(),
                "{}.{name} has no description",
                tool.name
            );
            assert!(
                !description.contains('\u{2014}'),
                "{}.{name} uses an em dash",
                tool.name
            );
        }
    }
}

#[test]
fn every_input_property_name_is_camel_case() {
    for tool in tool_catalog().expect("catalog") {
        for (name, _) in properties_of(&tool.input_schema) {
            let field = name.rsplit('.').next().unwrap_or(&name);
            assert!(
                field
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric())
                    && field
                        .chars()
                        .next()
                        .is_some_and(|first| first.is_ascii_lowercase()),
                "{}.{name} is not camelCase",
                tool.name
            );
        }
    }
}

#[test]
fn every_input_schema_stays_under_the_size_cap() {
    for tool in tool_catalog().expect("catalog") {
        let bytes = serde_json::to_vec(tool.input_schema.as_ref())
            .expect("serialize schema")
            .len();
        assert!(
            bytes <= MAX_INPUT_SCHEMA_BYTES,
            "{} input schema is {bytes} bytes, above the {MAX_INPUT_SCHEMA_BYTES} byte cap",
            tool.name
        );
    }
}

#[test]
fn autocomplete_publishes_only_the_arguments_it_accepts() {
    let catalog = tool_catalog().expect("catalog");
    let autocomplete = catalog
        .iter()
        .find(|tool| tool.name == "autocomplete")
        .expect("autocomplete");
    let names: BTreeSet<&str> = autocomplete
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("properties")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "q",
            "gl",
            "hl",
            "resolveLinks",
            "fields",
            "resultText",
            "runOnceKey"
        ])
    );
}

#[test]
fn only_the_web_search_families_and_research_publish_the_query_shaping_arguments() {
    const SHAPING: [&str; 10] = [
        "exactPhrases",
        "anyWords",
        "excludeWords",
        "sites",
        "excludeSites",
        "filetypes",
        "titleTerms",
        "urlTerms",
        "publishedAfter",
        "publishedBefore",
    ];
    let catalog = tool_catalog().expect("catalog");
    let properties = |name: &str| -> BTreeSet<String> {
        catalog
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} is listed"))
            .input_schema
            .get("properties")
            .and_then(Value::as_object)
            .expect("properties")
            .keys()
            .cloned()
            .collect()
    };
    for name in [
        "search", "news", "images", "videos", "scholar", "patents", "research",
    ] {
        let published = properties(name);
        for argument in SHAPING {
            assert!(published.contains(argument), "{name} lacks {argument}");
        }
    }
    for name in ["places", "maps", "shopping"] {
        let published = properties(name);
        for argument in SHAPING {
            assert!(!published.contains(argument), "{name} publishes {argument}");
        }
        for argument in ["q", "location", "ll", "num", "fields", "resultText"] {
            assert!(published.contains(argument), "{name} lacks {argument}");
        }
    }
}

#[test]
fn the_runtime_bounds_are_published_in_the_schema() {
    let catalog = tool_catalog().expect("catalog");
    let search = catalog
        .iter()
        .find(|tool| tool.name == "search")
        .expect("search");
    let num = search
        .input_schema
        .get("properties")
        .and_then(|properties| properties.get("num"))
        .expect("num");
    assert_eq!(num.get("minimum").and_then(Value::as_u64), Some(1));
    assert_eq!(num.get("maximum").and_then(Value::as_u64), Some(100));
    let resolve = catalog
        .iter()
        .find(|tool| tool.name == "resolve")
        .expect("resolve");
    let links = resolve
        .input_schema
        .get("properties")
        .and_then(|properties| properties.get("links"))
        .expect("links");
    assert_eq!(links.get("minItems").and_then(Value::as_u64), Some(1));
    assert_eq!(links.get("maxItems").and_then(Value::as_u64), Some(100));
}

#[test]
fn every_tool_publishes_its_result_cap_and_annotation_title() {
    for tool in tool_catalog().expect("catalog") {
        let spec = SPECS
            .iter()
            .find(|spec| spec.name == tool.name)
            .expect("spec");
        let cap = tool
            .meta
            .as_ref()
            .and_then(|meta| meta.get("anthropic/maxResultSizeChars"))
            .and_then(Value::as_u64);
        assert_eq!(
            cap,
            Some(MAX_RESULT_BYTES as u64),
            "{} lacks its result cap",
            tool.name
        );
        let annotations = tool.annotations.as_ref().expect("annotations");
        assert_eq!(
            annotations.title.as_deref(),
            Some(spec.title),
            "{}",
            tool.name
        );
        assert_eq!(tool.title.as_deref(), Some(spec.title), "{}", tool.name);
    }
}

#[test]
fn resolve_gets_a_longer_deadline_than_a_search() {
    let scratch = ScratchDir::new("deadline");
    let settings = common::settings(&scratch);
    let deadline = |name: &str| {
        SPECS
            .iter()
            .find(|spec| spec.name == name)
            .expect("spec")
            .call_deadline(&settings)
    };
    let backoff = Duration::from_millis(1_250);
    assert_eq!(
        deadline("search"),
        Duration::from_secs(settings.request_timeout_secs() * 3) + backoff
    );
    assert_eq!(deadline("resolve"), Duration::from_secs(90 * 3) + backoff);
    assert!(deadline("resolve") > deadline("search"));
}
