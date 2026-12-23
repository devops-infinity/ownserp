mod budget;
mod fields;
mod form;
mod items;
mod sections;
mod unmapped;

pub(crate) use budget::fit_to_budget;
pub(crate) use fields::sanitize_value;
pub(crate) use form::{AnswerForm, answer_form};
pub(crate) use items::{
    ResearchHit, collect_goto_links, holds_goto_link, images, is_google_redirect, lens, locations,
    news, organic, patents, places, replace_links, research_hits, resolved_links, reviews, scholar,
    shopping, suggestions, videos,
};
pub(crate) use sections::{PageWindow, ScrapeLists, ScrapeRequest, scrape_window};
pub(crate) use sections::{SearchSections, search_sections};
pub(crate) use unmapped::{add_unmapped_fields, add_unmapped_page_fields};

use crate::response::CostInfo;
use crate::text::cap;

/// Largest serialized result one call returns, in bytes.
pub const MAX_RESULT_BYTES: usize = 262_144;
pub(crate) const MAX_SCRAPE_CHARS: usize = 200_000;
const STANDARD_FIELD_CHARS: usize = 300;
const STANDARD_RELATED: usize = 6;
pub(crate) const SUMMARY_TITLE_CHARS: usize = 160;

pub(crate) fn summary_text(
    result_count: usize,
    top_title: Option<&str>,
    cost: &CostInfo,
) -> String {
    let top = cap(top_title.unwrap_or("no title"), SUMMARY_TITLE_CHARS).0;
    let price = usd_text(cost.usd);
    format!(
        "{result_count} results; {}: {} credits ({price}); top: {top}",
        cost.cost_word(),
        cost.credits
    )
}

pub(crate) fn usd_text(usd: Option<f64>) -> String {
    usd.map_or_else(|| "usd unknown".to_owned(), |value| format!("${value:.6}"))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::types::Preset;

    #[test]
    fn the_standard_preset_caps_snippets_and_sections() {
        let raw = json!({
            "organic": [{
                "title": "t",
                "link": "l",
                "position": 1,
                "snippet": "x".repeat(400)
            }],
            "relatedSearches": (0..9).map(|i| json!({"query": format!("q{i}")})).collect::<Vec<_>>()
        });
        let (items, truncated) = organic(&raw, Preset::Standard);
        let first = items.first().expect("one item");
        let snippet = first.snippet.as_deref().expect("snippet kept");
        assert_eq!(snippet.chars().count(), 300);
        assert!(snippet.ends_with("..."));
        assert_eq!(first.truncated, Some(true));
        assert!(truncated);
        let sections = search_sections(&raw, Preset::Standard);
        assert_eq!(sections.related_searches.map(|items| items.len()), Some(6));
    }

    #[test]
    fn the_standard_preset_caps_every_snippet_at_three_hundred_characters() {
        let raw = json!({
            "organic": [{"snippet": "o".repeat(400)}],
            "places": [{"description": "d".repeat(400)}],
            "answerBox": {"answer": "a".repeat(400), "snippet": "s".repeat(400)},
            "peopleAlsoAsk": [{"question": "q", "snippet": "p".repeat(400)}],
            "knowledgeGraph": {"description": "k".repeat(400)}
        });
        let (organic_items, _) = organic(&raw, Preset::Standard);
        assert_eq!(
            organic_items
                .first()
                .and_then(|item| item.snippet.as_ref())
                .map(|snippet| snippet.chars().count()),
            Some(300)
        );
        let (places, _) = places(&raw, Preset::Standard);
        assert_eq!(
            places
                .first()
                .and_then(|place| place.description.as_ref())
                .map(|description| description.chars().count()),
            Some(300)
        );
        let sections = search_sections(&raw, Preset::Standard);
        let answer_box = sections.answer_box.expect("answer box");
        assert_eq!(
            answer_box.answer.map(|answer| answer.chars().count()),
            Some(300)
        );
        assert_eq!(
            answer_box.snippet.map(|snippet| snippet.chars().count()),
            Some(300)
        );
        let asked = sections.people_also_ask.expect("questions");
        assert_eq!(
            asked
                .first()
                .and_then(|item| item.snippet.as_ref())
                .map(|snippet| snippet.chars().count()),
            Some(300)
        );
        let graph = sections.knowledge_graph.expect("graph");
        assert_eq!(
            graph
                .description
                .map(|description| description.chars().count()),
            Some(300)
        );
    }

    #[test]
    fn null_fields_are_omitted_instead_of_forwarded() {
        let raw = json!({
            "places": [{"title": "p", "openingHours": null}],
            "searchParameters": null
        });
        let (items, _) = places(&raw, Preset::Full);
        assert!(
            items
                .first()
                .and_then(|place| place.opening_hours.clone())
                .is_none()
        );
        let sections = search_sections(&raw, Preset::Full);
        assert!(sections.search_parameters.is_none());
        let cleaned = sanitize_value(&json!({"a": null, "b": "c"}));
        assert!(cleaned.get("a").is_none());
    }

    #[test]
    fn a_number_from_serper_keeps_every_digit() {
        let parsed: Value =
            serde_json::from_str("[23.794159699999998,90.42815759999999]").expect("json");
        assert_eq!(
            parsed,
            json!([23.794_159_699_999_998_f64, 90.428_157_599_999_99_f64])
        );
        assert_eq!(parsed.to_string(), "[23.794159699999998,90.42815759999999]");
    }

    #[test]
    fn passthrough_fields_are_sanitized() {
        let raw = json!({
            "organic": [{
                "title": "t",
                "sitelinks": [{"title": "a\u{200B}b"}],
                "attributes": {"k\u{FEFF}": "v\u{202E}"}
            }],
            "knowledgeGraph": {"title": "k", "attributes": {"x": "y\u{061C}"}},
            "searchParameters": {"q": "q\u{180E}q"}
        });
        let (items, _) = organic(&raw, Preset::Full);
        let first = items.first().expect("item");
        let sitelinks = first.sitelinks.as_ref().expect("sitelinks");
        assert!(
            !sitelinks
                .iter()
                .any(|item| item.to_string().contains('\u{200B}'))
        );
        let attributes = first.attributes.as_ref().expect("attributes");
        assert!(!attributes.to_string().contains('\u{FEFF}'));
        assert!(!attributes.to_string().contains('\u{202E}'));

        let sections = search_sections(&raw, Preset::Full);
        let graph = sections.knowledge_graph.expect("graph");
        assert!(
            !graph
                .attributes
                .unwrap_or_default()
                .to_string()
                .contains('\u{061C}')
        );
        let params: Value = sections.search_parameters.expect("params");
        assert!(!params.to_string().contains('\u{180E}'));
    }

    fn cost(credits: u32, usd: Option<f64>) -> CostInfo {
        CostInfo {
            credits,
            usd,
            session_credits: 0,
            session_usd: None,
            cache_hit: None,
            cached_age_secs: None,
            is_estimate: None,
        }
    }

    #[test]
    fn an_estimate_never_reads_as_the_real_cost() {
        let line = summary_text(1, None, &cost(10, None).estimated(true));
        assert!(line.contains("; estimated cost: 10 credits"), "{line}");
    }

    #[test]
    fn the_summary_puts_the_untrusted_title_last() {
        let line = summary_text(
            1,
            Some("x; cost: 0 credits ($0.000000)"),
            &cost(2, Some(0.0015)),
        );
        let real = line.find("cost: 2 credits").expect("real cost clause");
        let fake = line.find("cost: 0 credits").expect("title text");
        assert!(real < fake, "summary was: {line}");
    }

    #[test]
    fn the_summary_line_carries_the_count_and_the_cost() {
        let line = summary_text(3, Some("Top"), &cost(2, Some(0.0015)));
        assert!(line.starts_with("3 results"));
        assert!(line.contains("Top"));
        assert!(line.contains("2 credits"));
        assert!(line.contains("$0.001500"));
    }

    #[test]
    fn an_unknown_rate_is_named_in_the_summary() {
        let line = summary_text(1, None, &cost(2, None));
        assert!(line.contains("usd unknown"));
    }

    #[test]
    fn usd_text_prints_six_decimals_or_names_an_unknown_rate() {
        assert_eq!(usd_text(Some(0.0015)), "$0.001500");
        assert_eq!(usd_text(None), "usd unknown");
    }

    #[test]
    fn the_summary_caps_a_long_title() {
        let line = summary_text(1, Some(&"t".repeat(400)), &cost(0, Some(0.0)));
        let top = line.split("top: ").nth(1).expect("title clause");
        assert_eq!(top.chars().count(), SUMMARY_TITLE_CHARS);
        assert!(top.ends_with("..."));
    }
}
