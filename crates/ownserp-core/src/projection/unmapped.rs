use std::collections::BTreeSet;

use schemars::{JsonSchema, schema_for};
use serde_json::{Map, Value};

use super::fields::{array, sanitize_value};
use super::items::{lens_entries, patent_entries};
use crate::cost::Endpoint;
use crate::response::{
    AnswerBox, Envelope, ImageItem, KnowledgeGraph, LensItem, ListOutput, NewsItem, OrganicItem,
    PatentItem, PeopleAlsoAsk, PlaceItem, ReviewItem, ScholarItem, ScrapeOutput, ShoppingItem,
    VideoItem,
};
use crate::text::sanitize;

// A declared field that was left out had a type the output schema does not allow, so it stays out.
pub(crate) fn add_unmapped_fields(endpoint: Endpoint, raw: &Value, envelope: &mut Value) {
    match endpoint {
        Endpoint::Search => {
            extend_results::<OrganicItem>(envelope, array(raw, "organic"));
            extend_section::<KnowledgeGraph>(envelope, raw, "knowledgeGraph");
            extend_section::<AnswerBox>(envelope, raw, "answerBox");
            if let Some(items) = envelope.get_mut("peopleAlsoAsk") {
                extend_items::<PeopleAlsoAsk>(items, array(raw, "peopleAlsoAsk"));
            }
        }
        Endpoint::Images => extend_results::<ImageItem>(envelope, array(raw, "images")),
        Endpoint::News => extend_results::<NewsItem>(envelope, array(raw, "news")),
        Endpoint::Places | Endpoint::Maps => {
            extend_results::<PlaceItem>(envelope, array(raw, "places"));
        }
        Endpoint::Videos => extend_results::<VideoItem>(envelope, array(raw, "videos")),
        Endpoint::Shopping => extend_results::<ShoppingItem>(envelope, array(raw, "shopping")),
        Endpoint::Scholar => extend_results::<ScholarItem>(envelope, array(raw, "organic")),
        Endpoint::Patents => extend_results::<PatentItem>(envelope, patent_entries(raw)),
        Endpoint::Reviews => extend_results::<ReviewItem>(envelope, array(raw, "reviews")),
        Endpoint::Lens => extend_results::<LensItem>(envelope, lens_entries(raw)),
        Endpoint::Autocomplete | Endpoint::Locations | Endpoint::Scrape | Endpoint::Resolve => {}
    }
    let declared = if endpoint == Endpoint::Search {
        declared_fields::<Envelope<OrganicItem>>()
    } else {
        declared_fields::<ListOutput<Value>>()
    };
    extend_top_level(envelope, raw, &declared, list_keys(endpoint, raw));
}

pub(crate) fn add_unmapped_page_fields(raw: &Value, output: &mut Value) {
    extend_top_level(output, raw, &declared_fields::<ScrapeOutput>(), &[]);
}

// The lists already shown as results, which must not appear a second time.
fn list_keys(endpoint: Endpoint, raw: &Value) -> &'static [&'static str] {
    match endpoint {
        Endpoint::Search | Endpoint::Scholar => &["organic"],
        Endpoint::Images => &["images"],
        Endpoint::News => &["news"],
        Endpoint::Places | Endpoint::Maps => &["places"],
        Endpoint::Videos => &["videos"],
        Endpoint::Shopping => &["shopping"],
        Endpoint::Patents if !array(raw, "patents").is_empty() => &["patents"],
        Endpoint::Patents => &["patents", "organic"],
        Endpoint::Reviews => &["reviews"],
        Endpoint::Lens if !array(raw, "visualMatches").is_empty() => &["visualMatches"],
        Endpoint::Lens => &["visualMatches", "organic"],
        Endpoint::Autocomplete => &["suggestions"],
        Endpoint::Locations | Endpoint::Scrape | Endpoint::Resolve => &[],
    }
}

fn extend_top_level(output: &mut Value, raw: &Value, declared: &BTreeSet<String>, shown: &[&str]) {
    let (Some(output), Some(raw)) = (output.as_object_mut(), raw.as_object()) else {
        return;
    };
    for (key, value) in raw {
        let name = sanitize(key);
        let is_empty = value.is_null()
            || value.as_str().is_some_and(str::is_empty)
            || value.as_array().is_some_and(Vec::is_empty)
            || value.as_object().is_some_and(Map::is_empty);
        // The credit figure is already reported in the cost object.
        if is_empty
            || name == "credits"
            || shown.contains(&name.as_str())
            || declared.contains(&name)
            || output.contains_key(&name)
        {
            continue;
        }
        output.insert(name, sanitize_value(value));
    }
}

fn extend_results<T: JsonSchema>(envelope: &mut Value, entries: &[Value]) {
    if let Some(items) = envelope.get_mut("results") {
        extend_items::<T>(items, entries);
    }
}

fn extend_items<T: JsonSchema>(items: &mut Value, entries: &[Value]) {
    let declared = declared_fields::<T>();
    for (item, entry) in items.as_array_mut().into_iter().flatten().zip(entries) {
        extend(item, entry, &declared);
    }
}

fn extend_section<T: JsonSchema>(envelope: &mut Value, raw: &Value, key: &str) {
    if let (Some(item), Some(entry)) = (envelope.get_mut(key), raw.get(key)) {
        extend(item, entry, &declared_fields::<T>());
    }
}

fn declared_fields<T: JsonSchema>() -> BTreeSet<String> {
    schema_for!(T)
        .as_value()
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default()
}

fn extend(item: &mut Value, entry: &Value, declared: &BTreeSet<String>) {
    let (Some(item), Some(entry)) = (item.as_object_mut(), entry.as_object()) else {
        return;
    };
    for (key, value) in entry {
        let name = sanitize(key);
        let is_blank = value.is_null() || value.as_str().is_some_and(str::is_empty);
        if is_blank || declared.contains(&name) || is_shown(item, &name) {
            continue;
        }
        item.insert(name, sanitize_value(value));
    }
}

fn is_shown(item: &Map<String, Value>, name: &str) -> bool {
    item.contains_key(name) || (name == "phoneNumber" && item.contains_key("phone"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_full_result_gains_the_fields_its_type_does_not_declare() {
        let raw = json!({"shopping": [{
            "title": "t",
            "originalPrice": "$9",
            "discount": "10%\u{200B} off",
            "empty": "",
            "gone": null
        }]});
        let mut envelope = json!({"results": [{"title": "t"}]});
        add_unmapped_fields(Endpoint::Shopping, &raw, &mut envelope);
        assert_eq!(
            envelope,
            json!({"results": [{"title": "t", "originalPrice": "$9", "discount": "10% off"}]})
        );
    }

    #[test]
    fn a_declared_field_of_the_wrong_type_stays_out() {
        let raw = json!({"shopping": [{"title": "t", "ratingCount": "1,234"}]});
        let mut envelope = json!({"results": [{"title": "t"}]});
        add_unmapped_fields(Endpoint::Shopping, &raw, &mut envelope);
        assert_eq!(envelope, json!({"results": [{"title": "t"}]}));
    }

    #[test]
    fn nested_values_arrive_clean_and_a_shown_phone_is_not_repeated() {
        let raw = json!({"places": [{
            "phoneNumber": "123",
            "bookingLinks": [{"name": "a\u{202E}b", "skip": null}]
        }]});
        let mut envelope = json!({"results": [{"phone": "123"}]});
        add_unmapped_fields(Endpoint::Maps, &raw, &mut envelope);
        assert_eq!(
            envelope,
            json!({"results": [{"phone": "123", "bookingLinks": [{"name": "ab"}]}]})
        );
    }

    #[test]
    fn the_search_sections_gain_their_unmapped_fields_too() {
        let raw = json!({
            "organic": [],
            "knowledgeGraph": {"title": "k", "rating": 4, "ratingCount": 7},
            "peopleAlsoAsk": [{"question": "q", "date": "today"}]
        });
        let mut envelope = json!({
            "results": [],
            "knowledgeGraph": {"title": "k"},
            "peopleAlsoAsk": [{"question": "q"}]
        });
        add_unmapped_fields(Endpoint::Search, &raw, &mut envelope);
        assert_eq!(envelope["knowledgeGraph"]["rating"], json!(4));
        assert_eq!(envelope["knowledgeGraph"]["ratingCount"], json!(7));
        assert_eq!(envelope["peopleAlsoAsk"][0]["date"], json!("today"));
    }

    #[test]
    fn a_full_answer_gains_the_top_level_sections_without_repeating_the_list() {
        let raw = json!({
            "organic": [{"title": "t"}],
            "places": [{"title": "p\u{200B}"}],
            "topStories": [],
            "credits": 1,
            "relatedSearches": [{"query": "q"}]
        });
        let mut envelope = json!({"results": [{"title": "t"}]});
        add_unmapped_fields(Endpoint::Search, &raw, &mut envelope);
        assert_eq!(
            envelope,
            json!({"results": [{"title": "t"}], "places": [{"title": "p"}]})
        );
        let raw = json!({"visualMatches": [], "organic": [{}], "searchParameters": {"url": "u"}});
        let mut envelope = json!({"results": [{}]});
        add_unmapped_fields(Endpoint::Lens, &raw, &mut envelope);
        assert_eq!(
            envelope,
            json!({"results": [{}], "searchParameters": {"url": "u"}})
        );
    }

    #[test]
    fn the_second_list_of_lens_or_patents_is_passed_on_when_it_was_not_the_results() {
        let raw = json!({"visualMatches": [{"title": "v"}], "organic": [{"title": "o"}]});
        let mut envelope = json!({"results": [{"title": "v"}]});
        add_unmapped_fields(Endpoint::Lens, &raw, &mut envelope);
        assert_eq!(envelope["organic"], json!([{"title": "o"}]));
        assert!(envelope.get("visualMatches").is_none());
    }

    #[test]
    fn a_full_scrape_gains_the_raw_json_ld_while_metadata_stays_the_page_facts() {
        let raw = json!({
            "markdown": "m",
            "metadata": {"og:title": "o"},
            "jsonld": {"datePublished": "d"},
            "credits": 2
        });
        let mut output = json!({"markdown": "m"});
        add_unmapped_page_fields(&raw, &mut output);
        assert_eq!(
            output,
            json!({"markdown": "m", "jsonld": {"datePublished": "d"}})
        );
    }

    #[test]
    fn patents_and_lens_read_the_same_list_they_were_shaped_from() {
        let raw = json!({"organic": [{"pdfUrl": "p", "extra": 1}]});
        let mut envelope = json!({"results": [{}]});
        add_unmapped_fields(Endpoint::Patents, &raw, &mut envelope);
        assert_eq!(envelope["results"][0]["pdfUrl"], json!("p"));
        let mut envelope = json!({"results": [{}]});
        add_unmapped_fields(Endpoint::Lens, &raw, &mut envelope);
        assert_eq!(envelope["results"][0]["extra"], json!(1));
    }
}
