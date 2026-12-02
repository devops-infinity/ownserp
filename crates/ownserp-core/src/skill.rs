use rmcp::ErrorData as McpError;
use rmcp::model::{ReadResourceResult, Resource, ResourceContents};

pub const SKILL_NAME: &str = "ownserp";
pub const SKILL_URI: &str = "skill://ownserp/SKILL.md";

const SKILL_DOCUMENT: &str = include_str!("../skill/SKILL.md");
const SKILL_MIME_TYPE: &str = "text/markdown";
const SKILL_RESOURCE_NAME: &str = "ownserp-skill";
const SKILL_TITLE: &str = "OwnSERP agent skill";
const SKILL_DESCRIPTION: &str = "How to pick an OwnSERP tool by job and price, keep spend inside the budget, shape results, and recover from every ownserp error code. Read it before the first tool call.";

#[must_use]
pub fn skill_markdown() -> &'static str {
    SKILL_DOCUMENT
}

#[must_use]
pub fn skill_resources() -> Vec<Resource> {
    vec![
        Resource::new(SKILL_URI, SKILL_RESOURCE_NAME)
            .with_title(SKILL_TITLE)
            .with_description(SKILL_DESCRIPTION)
            .with_mime_type(SKILL_MIME_TYPE)
            .with_size(u64::try_from(SKILL_DOCUMENT.len()).unwrap_or(u64::MAX)),
    ]
}

pub fn read_skill_resource(uri: &str) -> Result<ReadResourceResult, McpError> {
    if uri != SKILL_URI {
        let shown: String = uri
            .chars()
            .filter(|character| !character.is_control())
            .take(128)
            .collect();
        return Err(McpError::invalid_params(
            format!("no resource is served at {shown}; the only resource is {SKILL_URI}"),
            None,
        ));
    }
    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(SKILL_DOCUMENT, SKILL_URI).with_mime_type(SKILL_MIME_TYPE),
    ]))
}
