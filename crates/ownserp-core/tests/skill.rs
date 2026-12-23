//! Tests that the skill document matches the registered tools and error codes.
#![allow(
    clippy::expect_used,
    reason = "the frontmatter helper fails loudly when the skill lost its fences"
)]

mod common;

use std::collections::BTreeSet;

use ownserp_core::{
    ERROR_CODES, OwnserpHandler, PROBLEM_CODES, Problem, SKILL_NAME, SKILL_URI, SPECS,
    read_skill_resource, skill_markdown, skill_resources,
};
use serde_json::Value;

fn frontmatter() -> &'static str {
    let rest = skill_markdown()
        .strip_prefix("---\n")
        .expect("the skill starts with a frontmatter fence");
    rest.split_once("\n---\n").expect("a closing fence").0
}

#[test]
fn the_skill_starts_with_a_frontmatter_that_names_and_describes_it() {
    let block = frontmatter();
    let name = block
        .lines()
        .find_map(|line| line.strip_prefix("name: "))
        .expect("name");
    assert_eq!(name, SKILL_NAME);
    let description = block
        .lines()
        .find_map(|line| line.strip_prefix("description: "))
        .expect("description");
    assert!(!description.is_empty());
    assert!(
        description.chars().count() < 1024,
        "description is too long"
    );
}

#[test]
fn the_skill_names_every_registered_tool() {
    let text = skill_markdown();
    for spec in SPECS {
        assert!(
            text.contains(&format!("`{}`", spec.name)),
            "the skill does not name {}",
            spec.name
        );
    }
}

#[test]
fn the_skill_uses_no_old_tool_names_and_no_em_dash() {
    let text = skill_markdown();
    assert!(
        !text.contains("serper_"),
        "an old serper_ tool name remains"
    );
    assert!(!text.contains('\u{2014}'), "the skill holds an em dash");
}

const SKILL_CHARACTER_LIMIT: usize = 5000;

const CODES_THAT_NEED_MORE_THAN_THEIR_REMEDY: &[&str] = &[
    "ownserp.upstream_failed",
    "ownserp.deadline_exceeded",
    "ownserp.cancelled",
    "ownserp.auth_missing",
    "ownserp.auth_failed",
    "ownserp.unauthorized",
    "ownserp.credits_exhausted",
    "ownserp.run_once_unknown",
];

#[test]
fn the_skill_stays_under_its_character_limit() {
    let length = skill_markdown().chars().count();
    assert!(
        length < SKILL_CHARACTER_LIMIT,
        "the skill holds {length} characters"
    );
}

#[test]
fn the_skill_shows_a_call_for_each_surface() {
    let text = skill_markdown();
    for call in [
        "`mcp__ownserp__search`",
        "`POST /v1/search`",
        "`ownserp search --args",
    ] {
        assert!(text.contains(call), "the skill does not show {call}");
    }
}

#[test]
fn the_skill_names_only_error_codes_the_server_can_return() {
    let text = skill_markdown();
    for code in CODES_THAT_NEED_MORE_THAN_THEIR_REMEDY {
        assert!(
            text.contains(&format!("`{code}`")),
            "the skill does not say what to do on {code}"
        );
    }
    for (index, _) in text.match_indices("`ownserp.") {
        let rest = &text[index + 1..];
        let code = &rest[..rest.find('`').expect("closing backtick")];
        assert!(
            ERROR_CODES.contains(&code),
            "{code} is not a code the server returns"
        );
    }
}

const WORDS_OF_ANSWERS_AND_PROTOCOLS: [&str; 7] = [
    "structuredContent",
    "mcp__ownserp__search",
    "afterSecs",
    "mayBeBilled",
    "creditsAtRisk",
    "all",
    "@lat,lng,zoomz",
];

fn collect_words(schema: &Value, words: &mut BTreeSet<String>) {
    match schema {
        Value::Object(members) => {
            for (name, member) in members {
                match (name.as_str(), member) {
                    ("properties", Value::Object(properties)) => {
                        words.extend(properties.keys().cloned());
                    }
                    ("enum", Value::Array(values)) => {
                        words.extend(values.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                    ("const", Value::String(value)) => {
                        words.insert(value.clone());
                    }
                    _ => {}
                }
                collect_words(member, words);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_words(item, words);
            }
        }
        _ => {}
    }
}

fn note_codes() -> impl Iterator<Item = &'static str> {
    let source = include_str!("../src/response.rs");
    let registry = source
        .split_once("pub(crate) mod note {")
        .and_then(|(_, rest)| rest.split_once("\n}"))
        .expect("the note registry")
        .0;
    registry.split('"').skip(1).step_by(2)
}

#[test]
fn every_tool_argument_and_code_that_the_skill_names_exists() {
    let scratch = common::ScratchDir::new("skill-words");
    let handler = OwnserpHandler::new(common::settings(&scratch)).expect("handler");
    let mut known: BTreeSet<String> = WORDS_OF_ANSWERS_AND_PROTOCOLS
        .into_iter()
        .chain(SPECS.iter().map(|spec| spec.name))
        .chain(ERROR_CODES.iter().copied())
        .chain(PROBLEM_CODES.iter().copied())
        .chain(note_codes())
        .map(str::to_owned)
        .collect();
    for tool in handler.tools().iter() {
        collect_words(&serde_json::to_value(tool).expect("json"), &mut known);
    }
    let problem = schemars::schema_for!(Problem);
    collect_words(problem.as_value(), &mut known);
    let search = handler.tools();
    let search = search
        .iter()
        .find(|tool| tool.name == "search")
        .expect("search");
    let (_, body) = skill_markdown().split_once("\n---\n").expect("the body");
    for word in body.split('`').skip(1).step_by(2) {
        if word.starts_with('{') {
            let example: Value = serde_json::from_str(word).expect("an example is JSON");
            for name in example.as_object().expect("arguments").keys() {
                let is_argument = search.input_schema["properties"].get(name).is_some();
                assert!(is_argument, "search takes no {name}");
            }
        } else if !word.contains([' ', '/']) {
            assert!(known.contains(word), "{word} does not exist");
        }
    }
}

#[test]
fn the_skill_says_how_to_act_on_every_kind_of_problem() {
    let text = skill_markdown();
    for word in [
        "problems",
        "agent",
        "operator",
        "tool_itself",
        "developer",
        "data_lost",
        "damaged",
        "unknown_form",
        "page_blocked",
        "call.finished_late",
        "program.replaced",
    ] {
        assert!(
            text.contains(&format!("`{word}`")),
            "the skill does not say what to do on {word}"
        );
    }
}

#[test]
fn the_resource_list_holds_only_the_skill() {
    let resources = skill_resources();
    assert_eq!(resources.len(), 1);
    let resource = serde_json::to_value(&resources[0]).expect("json");
    assert_eq!(resource["uri"], SKILL_URI);
    assert_eq!(resource["name"], "ownserp-skill");
    assert_eq!(resource["mimeType"], "text/markdown");
    assert!(
        resource["title"]
            .as_str()
            .is_some_and(|title| !title.is_empty())
    );
    assert!(
        resource["description"]
            .as_str()
            .is_some_and(|description| !description.is_empty())
    );
    assert_eq!(resource["size"], skill_markdown().len());
}

#[test]
fn reading_the_skill_uri_returns_the_markdown() {
    let read_result = read_skill_resource(SKILL_URI).expect("read");
    let body = serde_json::to_value(&read_result).expect("json");
    let contents = body["contents"].as_array().expect("contents");
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["uri"], SKILL_URI);
    assert_eq!(contents[0]["mimeType"], "text/markdown");
    assert_eq!(contents[0]["text"].as_str(), Some(skill_markdown()));
}

#[test]
fn reading_any_other_uri_is_an_invalid_params_error() {
    for uri in [
        "skill://ownserp/",
        "skill://ownserp/other.md",
        "skill://ownserp/../SKILL.md",
        "file:///etc/hosts",
        "",
    ] {
        let error = read_skill_resource(uri).expect_err(uri);
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS, "{uri}");
    }
}

#[test]
fn the_server_declares_resources_and_points_at_the_skill() {
    use rmcp::ServerHandler;

    let scratch = common::ScratchDir::new("skill");
    let handler = OwnserpHandler::new(common::settings(&scratch)).expect("handler");
    let info = handler.get_info();
    assert!(info.capabilities.resources.is_some());
    assert!(info.capabilities.tools.is_some());
    let instructions = info.instructions.as_deref().expect("instructions");
    assert!(instructions.contains(SKILL_URI));
    let info_json = serde_json::to_value(&info).expect("json");
    assert!(info_json["capabilities"]["resources"].is_object());
}

#[cfg(unix)]
#[test]
fn the_skills_folder_holds_a_link_to_the_embedded_skill() {
    let link =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ownserp/SKILL.md");
    let found = std::fs::symlink_metadata(&link).expect("skills/ownserp/SKILL.md");
    assert!(
        found.file_type().is_symlink(),
        "{} is a copy",
        link.display()
    );
    assert_eq!(
        std::fs::read_to_string(&link).expect("the link resolves"),
        skill_markdown()
    );
}
