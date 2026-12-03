use std::collections::BTreeSet;

use schemars::{JsonSchema, schema_for};
use serde_json::{Map, Value};

use super::fields::{array, sanitize_value};
use super::items::{lens_entries, patent_entries};
use crate::cost::Endpoint;
use crate::response::{
    AnswerBox, ImageItem, KnowledgeGraph, LensItem, NewsItem, OrganicItem, PatentItem,
    PeopleAlsoAsk, PlaceItem, ReviewItem, ScholarItem, ShoppingItem, VideoItem,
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
