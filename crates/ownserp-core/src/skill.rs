use rmcp::ErrorData as McpError;
use rmcp::model::{ReadResourceResult, Resource, ResourceContents};

/// Name of the agent skill this crate embeds.
pub const SKILL_NAME: &str = "ownserp";
/// MCP resource address of the skill document.
pub const SKILL_URI: &str = "skill://ownserp/SKILL.md";

const SKILL_DOCUMENT: &str = include_str!("../skill/SKILL.md");
const SKILL_MIME_TYPE: &str = "text/markdown";
const SKILL_RESOURCE_NAME: &str = "ownserp-skill";
const SKILL_TITLE: &str = "OwnSERP agent skill";
const SKILL_DESCRIPTION: &str = "How to pick an OwnSERP tool by job and price, keep spend inside the budget, shape results, and recover from every ownserp error code. Read it before the first tool call.";

/// Text of the embedded SKILL.md.
#[must_use]
pub fn skill_markdown() -> &'static str {
    SKILL_DOCUMENT
}

/// MCP resource list, which holds only the skill.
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

/// Reads the skill resource; refuses any other address.
pub fn read_skill_resource(uri: &str) -> Result<ReadResourceResult, McpError> {
    if uri != SKILL_URI {
        let shown = crate::text::clean(uri, crate::text::LABEL_CHARS);
        return Err(McpError::invalid_params(
            format!("no resource is served at {shown}; the only resource is {SKILL_URI}"),
            None,
        ));
    }
    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(SKILL_DOCUMENT, SKILL_URI).with_mime_type(SKILL_MIME_TYPE),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_uri_is_echoed_cleaned_and_capped_at_the_label_length() {
        let uri = format!("skill://other/\u{202e}{}\u{7}", "x".repeat(200));
        let error = read_skill_resource(&uri).expect_err("unknown uri");
        let shown = crate::text::clean(&uri, crate::text::LABEL_CHARS);
        assert_eq!(shown.chars().count(), crate::text::LABEL_CHARS);
        assert!(
            error.message.contains(&format!("served at {shown};")),
            "{}",
            error.message
        );
        assert!(!error.message.contains('\u{202e}'), "{}", error.message);
        assert!(!error.message.contains('\u{7}'), "{}", error.message);
    }
}
