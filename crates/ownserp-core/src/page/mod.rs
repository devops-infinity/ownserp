mod linked_data;
mod markdown;
mod meta;

pub(crate) use markdown::{outline, tidy};
pub(crate) use meta::{metadata, title};

use serde_json::Value;

const THIN_PAGE_CHARS: usize = 1_000;
const PAGE_DATA_HEADING: &str = "## From the page's data";

pub(crate) fn structured_data(raw: &Value) -> Vec<Value> {
    raw.get("jsonld")
        .map(linked_data::simplify)
        .unwrap_or_default()
}

pub(crate) fn with_page_data(text: &str, structured: &[Value]) -> Option<String> {
    if text.chars().count() >= THIN_PAGE_CHARS {
        return None;
    }
    let data = linked_data::fallback_markdown(structured, text)?;
    let trimmed = text.trim_end();
    Some(if trimmed.is_empty() {
        format!("{PAGE_DATA_HEADING}\n\n{}", data.trim_end())
    } else {
        format!("{trimmed}\n\n{PAGE_DATA_HEADING}\n\n{}", data.trim_end())
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_short_page_gains_its_product_data_and_a_long_one_does_not() {
        let structured =
            structured_data(&json!({"jsonld": {"@type": "Product", "name": "Lamp", "sku": "L1"}}));
        assert_eq!(
            with_page_data("# Lamp\n", &structured).as_deref(),
            Some("# Lamp\n\n## From the page's data\n\n### Product\n- name: Lamp\n- sku: L1")
        );
        assert_eq!(
            with_page_data("", &structured).as_deref(),
            Some("## From the page's data\n\n### Product\n- name: Lamp\n- sku: L1")
        );
        assert_eq!(
            with_page_data(&"x".repeat(THIN_PAGE_CHARS), &structured),
            None
        );
        assert_eq!(with_page_data("short", &[]), None);
    }
}
