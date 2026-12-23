use std::collections::BTreeMap;

use serde_json::Value;

use super::STANDARD_FIELD_CHARS;
use super::fields::{
    array, count_field, full_only, integer_field, number_field, number_or_text, sanitized_array,
    sanitized_non_null, sanitized_object, text_array, text_field, text_or_number_field,
    tiered_text, unless_minimal,
};
use crate::response::{
    ImageItem, LensItem, LocationItem, NewsItem, OrganicItem, PatentItem, PlaceItem, ResolvedLink,
    ReviewItem, ScholarItem, ShoppingItem, Suggestion, VideoItem,
};
use crate::text::{cap, sanitize};
use crate::types::Preset;

const GOOGLE_REDIRECT_PREFIX: &str = "https://www.google.com/goto";
const HIT_TITLE_CHARS: usize = 200;
const HIT_DATE_CHARS: usize = 40;
const HIT_DATE_KEYS: [&str; 3] = ["date", "publicationDate", "filingDate"];

pub(super) fn shape_items<T>(
    entries: &[Value],
    mut shape: impl FnMut(&Value) -> (T, bool),
) -> (Vec<T>, bool) {
    let mut truncated = false;
    let items = entries
        .iter()
        .map(|value| {
            let (item, cut) = shape(value);
            truncated |= cut;
            item
        })
        .collect();
    (items, truncated)
}

fn reviewer_name(value: &Value) -> Option<String> {
    value
        .get("user")
        .and_then(|user| user.get("name"))
        .and_then(Value::as_str)
        .map(sanitize)
}

pub(crate) fn organic(raw: &Value, preset: Preset) -> (Vec<OrganicItem>, bool) {
    shape_items(array(raw, "organic"), |value| {
        let (snippet, cut) = tiered_text(value, "snippet", preset);
        let item = OrganicItem {
            title: text_field(value, "title"),
            link: text_field(value, "link"),
            displayed_link: text_field(value, "displayedLink"),
            snippet,
            position: integer_field(value, "position"),
            date: text_field(value, "date"),
            sitelinks: full_only(preset, || sanitized_array(value, "sitelinks")),
            attributes: full_only(preset, || sanitized_object(value, "attributes")),
            truncated: cut.then_some(true),
        };
        (item, cut)
    })
}

pub(crate) fn images(raw: &Value, preset: Preset) -> (Vec<ImageItem>, bool) {
    let items = array(raw, "images")
        .iter()
        .map(|value| ImageItem {
            title: text_field(value, "title"),
            image_url: text_field(value, "imageUrl"),
            thumbnail_url: unless_minimal(preset, || text_field(value, "thumbnailUrl")),
            image_width: unless_minimal(preset, || integer_field(value, "imageWidth")),
            image_height: unless_minimal(preset, || integer_field(value, "imageHeight")),
            thumbnail_width: full_only(preset, || integer_field(value, "thumbnailWidth")),
            thumbnail_height: full_only(preset, || integer_field(value, "thumbnailHeight")),
            source: unless_minimal(preset, || text_field(value, "source")),
            domain: unless_minimal(preset, || text_field(value, "domain")),
            google_url: full_only(preset, || text_field(value, "googleUrl")),
            link: text_field(value, "link"),
            position: integer_field(value, "position"),
            truncated: None,
        })
        .collect();
    (items, false)
}

pub(crate) fn news(raw: &Value, preset: Preset) -> (Vec<NewsItem>, bool) {
    shape_items(array(raw, "news"), |value| {
        let (snippet, cut) = tiered_text(value, "snippet", preset);
        let item = NewsItem {
            title: text_field(value, "title"),
            link: text_field(value, "link"),
            snippet,
            date: text_field(value, "date"),
            source: text_field(value, "source"),
            image_url: full_only(preset, || text_field(value, "imageUrl")),
            position: integer_field(value, "position"),
            truncated: cut.then_some(true),
        };
        (item, cut)
    })
}

pub(crate) fn places(raw: &Value, preset: Preset) -> (Vec<PlaceItem>, bool) {
    shape_items(array(raw, "places"), |value| {
        let (description, cut) = tiered_text(value, "description", preset);
        let item = PlaceItem {
            title: text_field(value, "title"),
            address: text_field(value, "address"),
            latitude: unless_minimal(preset, || number_field(value, "latitude")),
            longitude: unless_minimal(preset, || number_field(value, "longitude")),
            rating: number_field(value, "rating"),
            rating_count: unless_minimal(preset, || count_field(value, "ratingCount")),
            kind: unless_minimal(preset, || text_field(value, "type")),
            price_level: unless_minimal(preset, || text_field(value, "priceLevel")),
            place_id: text_field(value, "placeId"),
            fid: text_field(value, "fid"),
            opening_hours: full_only(preset, || sanitized_non_null(value, "openingHours")),
            thumbnail_url: full_only(preset, || text_field(value, "thumbnailUrl")),
            phone: unless_minimal(preset, || {
                text_field(value, "phone").or_else(|| text_field(value, "phoneNumber"))
            }),
            website: unless_minimal(preset, || text_field(value, "website")),
            cid: text_field(value, "cid"),
            category: full_only(preset, || text_field(value, "category")),
            description,
            types: full_only(preset, || text_array(value, "types")),
            position: integer_field(value, "position"),
            truncated: cut.then_some(true),
        };
        (item, cut)
    })
}

pub(crate) fn videos(raw: &Value, preset: Preset) -> (Vec<VideoItem>, bool) {
    shape_items(array(raw, "videos"), |value| {
        let (snippet, cut) = tiered_text(value, "snippet", preset);
        let item = VideoItem {
            title: text_field(value, "title"),
            link: text_field(value, "link"),
            snippet,
            duration: unless_minimal(preset, || text_field(value, "duration")),
            channel: unless_minimal(preset, || text_field(value, "channel")),
            channel_link: unless_minimal(preset, || text_field(value, "channelLink")),
            source: unless_minimal(preset, || text_field(value, "source")),
            date: text_field(value, "date"),
            image_url: full_only(preset, || text_field(value, "imageUrl")),
            position: integer_field(value, "position"),
            truncated: cut.then_some(true),
        };
        (item, cut)
    })
}

pub(crate) fn shopping(raw: &Value, preset: Preset) -> (Vec<ShoppingItem>, bool) {
    let items = array(raw, "shopping")
        .iter()
        .map(|value| ShoppingItem {
            title: text_field(value, "title"),
            price: text_field(value, "price"),
            rating: unless_minimal(preset, || number_field(value, "rating")),
            rating_count: unless_minimal(preset, || count_field(value, "ratingCount")),
            product_id: unless_minimal(preset, || text_field(value, "productId")),
            link: text_field(value, "link"),
            source: unless_minimal(preset, || text_field(value, "source")),
            delivery: unless_minimal(preset, || text_field(value, "delivery")),
            image_url: full_only(preset, || text_field(value, "imageUrl")),
            position: integer_field(value, "position"),
            truncated: None,
        })
        .collect();
    (items, false)
}

pub(crate) fn scholar(raw: &Value, preset: Preset) -> (Vec<ScholarItem>, bool) {
    shape_items(array(raw, "organic"), |value| {
        let (snippet, cut) = tiered_text(value, "snippet", preset);
        let item = ScholarItem {
            id: full_only(preset, || text_field(value, "id")),
            title: text_field(value, "title"),
            link: text_field(value, "link"),
            snippet,
            publication_info: unless_minimal(preset, || text_field(value, "publicationInfo")),
            year: number_or_text(value, "year"),
            cited_by: unless_minimal(preset, || count_field(value, "citedBy")),
            pdf_url: full_only(preset, || text_field(value, "pdfUrl")),
            cluster_id: full_only(preset, || text_field(value, "clusterId")),
            versions: full_only(preset, || count_field(value, "versions")),
            position: integer_field(value, "position"),
            truncated: cut.then_some(true),
        };
        (item, cut)
    })
}

pub(super) fn patent_entries(raw: &Value) -> &[Value] {
    first_filled(raw, "patents", "organic")
}

pub(super) fn lens_entries(raw: &Value) -> &[Value] {
    first_filled(raw, "visualMatches", "organic")
}

fn first_filled<'a>(raw: &'a Value, preferred: &str, fallback: &str) -> &'a [Value] {
    let entries = array(raw, preferred);
    if entries.is_empty() {
        array(raw, fallback)
    } else {
        entries
    }
}

pub(crate) fn patents(raw: &Value, preset: Preset) -> (Vec<PatentItem>, bool) {
    shape_items(patent_entries(raw), |value| {
        let (snippet, cut) = tiered_text(value, "snippet", preset);
        let item = PatentItem {
            title: text_field(value, "title"),
            link: text_field(value, "link"),
            snippet,
            assignee: unless_minimal(preset, || text_field(value, "assignee")),
            inventor: unless_minimal(preset, || text_field(value, "inventor")),
            language: unless_minimal(preset, || text_field(value, "language")),
            publication_date: text_field(value, "publicationDate"),
            publication_number: text_field(value, "publicationNumber"),
            filing_date: unless_minimal(preset, || text_field(value, "filingDate")),
            grant_date: unless_minimal(preset, || text_field(value, "grantDate")),
            priority_date: unless_minimal(preset, || text_field(value, "priorityDate")),
            figures: full_only(preset, || sanitized_array(value, "figures")),
            position: integer_field(value, "position"),
            truncated: cut.then_some(true),
        };
        (item, cut)
    })
}

pub(crate) fn suggestions(raw: &Value) -> Vec<Suggestion> {
    array(raw, "suggestions")
        .iter()
        .filter_map(|entry| {
            let text = match entry {
                Value::String(text) => Some(text.clone()),
                _ => entry
                    .get("value")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            }?;
            Some(Suggestion {
                value: sanitize(&text),
            })
        })
        .filter(|item| !item.value.is_empty())
        .collect()
}

pub(crate) fn reviews(raw: &Value, preset: Preset) -> (Vec<ReviewItem>, bool) {
    shape_items(array(raw, "reviews"), |value| {
        // The words of a review are what the call is for, so the short form keeps them too.
        let words = match preset {
            Preset::Minimal => Preset::Standard,
            other => other,
        };
        let (snippet, cut) = tiered_text(value, "snippet", words);
        let item = ReviewItem {
            rating: number_field(value, "rating"),
            date: text_field(value, "date"),
            snippet,
            author: unless_minimal(preset, || {
                text_field(value, "author").or_else(|| reviewer_name(value))
            }),
            title: unless_minimal(preset, || text_field(value, "title")),
            position: integer_field(value, "position"),
            truncated: cut.then_some(true),
        };
        (item, cut)
    })
}

pub(crate) fn lens(raw: &Value, preset: Preset) -> (Vec<LensItem>, bool) {
    let items = lens_entries(raw)
        .iter()
        .map(|value| LensItem {
            title: text_field(value, "title"),
            image_url: unless_minimal(preset, || text_field(value, "imageUrl")),
            link: text_field(value, "link"),
            source: text_field(value, "source"),
            // The thumbnail is a small copy of the image, and lens answers with up to 60 of both.
            thumbnail_url: if text_field(value, "imageUrl").is_some() {
                full_only(preset, || text_field(value, "thumbnailUrl"))
            } else {
                unless_minimal(preset, || text_field(value, "thumbnailUrl"))
            },
            position: integer_field(value, "position"),
            truncated: None,
        })
        .collect();
    (items, false)
}

pub(crate) fn locations(raw: &Value) -> Vec<LocationItem> {
    let entries = match raw {
        Value::Array(items) => items.as_slice(),
        _ => array(raw, "locations"),
    };
    entries
        .iter()
        .map(|value| LocationItem {
            name: text_field(value, "name"),
            canonical_name: text_field(value, "canonicalName"),
            google_id: text_or_number_field(value, "googleId"),
            country_code: text_field(value, "countryCode"),
            target_type: text_field(value, "targetType"),
        })
        .collect()
}

pub(crate) fn is_google_redirect(link: &str) -> bool {
    link.starts_with(GOOGLE_REDIRECT_PREFIX)
}

pub(crate) fn holds_goto_link(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(holds_goto_link),
        Value::Object(map) => map.iter().any(|(key, field)| match field {
            Value::String(text) => key == "link" && is_google_redirect(text),
            other => holds_goto_link(other),
        }),
        _ => false,
    }
}

/// Adds every link that `holds_goto_link` would find.
pub(crate) fn collect_goto_links(value: &Value, links: &mut Vec<String>) {
    match value {
        Value::Array(items) => items
            .iter()
            .for_each(|item| collect_goto_links(item, links)),
        Value::Object(map) => {
            for (key, field) in map {
                match field {
                    Value::String(text) if key == "link" && is_google_redirect(text) => {
                        links.push(text.clone());
                    }
                    other => collect_goto_links(other, links),
                }
            }
        }
        _ => {}
    }
}

/// Puts each known address in the place of its link.
pub(crate) fn replace_links(value: &mut Value, addresses: &BTreeMap<String, String>) {
    match value {
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| replace_links(item, addresses)),
        Value::Object(map) => {
            for (key, field) in map.iter_mut() {
                match field {
                    Value::String(text) if key == "link" => {
                        if let Some(address) = addresses.get(text.as_str()) {
                            text.clone_from(address);
                        }
                    }
                    other => replace_links(other, addresses),
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn resolved_links(raw: &Value, sent: &[String]) -> (Vec<ResolvedLink>, Option<u64>) {
    let returned = array(raw, "organic");
    let items = sent
        .iter()
        .enumerate()
        .map(|(index, link)| ResolvedLink {
            link: Some(sanitize(link)),
            resolved: returned
                .get(index)
                .and_then(|value| text_field(value, "link")),
        })
        .collect();
    let retry_after = raw.get("retryAfter").and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_f64().map(|seconds| seconds as u64))
    });
    (items, retry_after)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResearchHit {
    pub(crate) url: String,
    pub(crate) title: Option<String>,
    pub(crate) snippet: Option<String>,
    pub(crate) date: Option<String>,
}

pub(crate) fn research_hits(envelope: &Value) -> Vec<ResearchHit> {
    let capped = |text: String, max_chars: usize| cap(&text, max_chars).0;
    array(envelope, "results")
        .iter()
        .filter_map(|item| {
            let link = text_field(item, "link");
            let url = link.or_else(|| text_field(item, "pdfUrl"))?;
            let title = text_field(item, "title");
            Some(ResearchHit {
                url,
                title: title.map(|title| capped(title, HIT_TITLE_CHARS)),
                snippet: text_field(item, "snippet")
                    .or_else(|| text_field(item, "publicationInfo"))
                    .map(|snippet| capped(snippet, STANDARD_FIELD_CHARS)),
                date: HIT_DATE_KEYS
                    .iter()
                    .find_map(|key| text_field(item, key))
                    .or_else(|| text_or_number_field(item, "year"))
                    .map(|date| capped(date, HIT_DATE_CHARS)),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw() -> Value {
        json!({
            "images": [{"title":"i","imageUrl":"u","thumbnailUrl":"t","imageWidth":10,"imageHeight":20,"source":"s","domain":"d","googleUrl":"g","link":"l","position":1}],
            "news": [{"title":"n","link":"l","snippet":"s","date":"d","source":"src","imageUrl":"i","position":1}],
            "places": [{"title":"p","address":"a","latitude":1.5,"longitude":2.5,"rating":4.5,"ratingCount":10,"type":"t","phone":"ph","website":"w","cid":"c","category":"cat","description":"desc","types":["t1","t2"],"position":1}],
            "videos": [{"title":"v","link":"l","snippet":"s","duration":"1:00","channel":"c","channelLink":"cl","date":"d","imageUrl":"i","position":1}],
            "shopping": [{"title":"sh","price":"$1","link":"l","source":"src","delivery":"d","imageUrl":"i","position":1}],
            "patents": [{"title":"pt","link":"l","snippet":"s","assignee":"a","publicationNumber":"1","filingDate":"f","grantDate":"g","priorityDate":"p","position":1}],
            "suggestions": [{"value":"s1"}, {"value":"s2"}],
            "reviews": [{"rating":5.0,"date":"d","snippet":"s","author":"a","title":"t","position":1}],
            "visualMatches": [{"title":"l","link":"l","source":"s","thumbnailUrl":"t","position":1}]
        })
    }

    #[test]
    fn a_scholar_year_is_read_when_it_is_a_number() {
        let raw = json!({
            "organic": [{"title": "t", "link": "l", "snippet": "s", "year": 2024}]
        });
        let items = scholar(&raw, Preset::Standard).0;
        assert_eq!(items[0].year.as_deref(), Some("2024"));
    }

    #[test]
    fn a_scholar_version_count_is_kept_under_full() {
        let raw = json!({"organic": [{"title": "t", "versions": 12}]});
        let (items, _) = scholar(&raw, Preset::Full);
        assert_eq!(items.first().and_then(|item| item.versions), Some(12));
    }

    #[test]
    fn a_reviewer_name_is_read_from_the_user_object() {
        let raw = json!({
            "reviews": [{"rating": 5, "date": "d", "snippet": "s", "user": {"name": "A Reviewer"}}]
        });
        let items = reviews(&raw, Preset::Standard).0;
        assert_eq!(items[0].author.as_deref(), Some("A Reviewer"));
    }

    #[test]
    fn a_goto_link_keeps_the_destination_google_displayed() {
        let raw = json!({
            "organic": [{
                "title": "t",
                "link": "https://www.google.com/goto?url=CAESabc",
                "displayedLink": "example.org › posts › why\u{200B}",
                "position": 4
            }]
        });
        for preset in [Preset::Minimal, Preset::Standard, Preset::Full] {
            let (items, _) = organic(&raw, preset);
            let first = items.first().expect("one item");
            assert_eq!(
                first.displayed_link.as_deref(),
                Some("example.org › posts › why")
            );
            assert_eq!(
                first.link.as_deref(),
                Some("https://www.google.com/goto?url=CAESabc")
            );
        }
    }

    #[test]
    fn the_minimal_preset_keeps_what_each_answer_is_asked_for() {
        let raw = json!({
            "organic": [{"title": "t", "link": "l", "position": 2, "snippet": "s", "date": "d"}]
        });
        let (items, _) = organic(&raw, Preset::Minimal);
        let first = items.first().expect("one item");
        assert_eq!(first.position, Some(2));
        assert!(first.snippet.is_none());
        assert_eq!(first.date.as_deref(), Some("d"));
        let raw = json!({"reviews": [{"rating": 1, "date": "d", "snippet": "always closed", "author": "a"}]});
        let (items, _) = reviews(&raw, Preset::Minimal);
        assert_eq!(items[0].snippet.as_deref(), Some("always closed"));
        assert!(items[0].author.is_none());
        let raw = json!({"news": [{"title": "t", "link": "l", "source": "The Paper"}]});
        let (items, _) = news(&raw, Preset::Minimal);
        assert_eq!(items[0].source.as_deref(), Some("The Paper"));
    }

    #[test]
    fn lens_falls_back_to_organic_when_visual_matches_is_empty() {
        let raw = json!({
            "visualMatches": [],
            "organic": [{"title": "organic", "link": "l"}]
        });
        let (items, _) = lens(&raw, Preset::Standard);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items.first().and_then(|item| item.title.as_deref()),
            Some("organic")
        );
    }

    #[test]
    fn lens_names_the_small_copy_of_an_image_only_in_full_or_in_place_of_the_image() {
        let raw = json!({"organic": [
            {"title": "a", "link": "l", "source": "s", "imageUrl": "i", "thumbnailUrl": "t"},
            {"title": "b", "link": "l", "source": "s", "thumbnailUrl": "t"}
        ]});
        let shown = |preset| {
            let (items, _) = lens(&raw, preset);
            items
                .into_iter()
                .map(|item| (item.image_url, item.thumbnail_url))
                .collect::<Vec<_>>()
        };
        let some = |text: &str| Some(text.to_owned());
        assert_eq!(shown(Preset::Minimal), [(None, None), (None, None)]);
        assert_eq!(
            shown(Preset::Standard),
            [(some("i"), None), (None, some("t"))]
        );
        assert_eq!(
            shown(Preset::Full),
            [(some("i"), some("t")), (None, some("t"))]
        );
    }

    #[test]
    fn resolved_links_line_up_with_the_links_that_were_sent() {
        let sent = vec![
            "https://www.google.com/goto?url=CAESa".to_owned(),
            "https://example.org/ready".to_owned(),
        ];
        let raw = json!({
            "organic": [
                {"title": "Apple Inc. - Wikipedia", "link": "https://en.wikipedia.org/wiki/Apple_Inc."},
                {"title": "Apple", "link": "https://www.apple.com/"}
            ],
            "retryAfter": 30
        });
        let (items, retry_after) = resolved_links(&raw, &sent);
        assert_eq!(retry_after, Some(30));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].link.as_deref(), Some(sent[0].as_str()));
        assert_eq!(
            items[0].resolved.as_deref(),
            Some("https://en.wikipedia.org/wiki/Apple_Inc.")
        );
        assert_eq!(items[1].resolved.as_deref(), Some("https://www.apple.com/"));
    }

    #[test]
    fn only_a_link_field_with_the_redirect_prefix_counts_as_a_goto_link() {
        let real = json!({
            "organic": [{"link": "https://www.google.com/goto?url=CAESa", "sitelinks": []}]
        });
        assert!(holds_goto_link(&real));
        let nested = json!({
            "organic": [{"sitelinks": [{"link": "https://www.google.com/goto?url=b"}]}]
        });
        assert!(holds_goto_link(&nested));
        let in_snippet = json!({
            "organic": [{
                "link": "https://example.org/",
                "snippet": "see https://www.google.com/goto?url=x for more",
                "title": "google.com/goto"
            }]
        });
        assert!(!holds_goto_link(&in_snippet));
        let other_host = json!({
            "organic": [{"link": "https://evil.example/google.com/goto?url=x"}]
        });
        assert!(!holds_goto_link(&other_host));
        let plain_string = json!(["https://www.google.com/goto?url=x"]);
        assert!(!holds_goto_link(&plain_string));
    }

    #[test]
    fn a_link_google_did_not_release_stays_ready_for_a_retry() {
        let sent = vec!["https://www.google.com/goto?url=CAESa".to_owned()];
        let raw = json!({"organic": [{"link": "https://www.google.com/goto?url=CAESa"}]});
        let (items, retry_after) = resolved_links(&raw, &sent);
        assert_eq!(retry_after, None);
        assert_eq!(items[0].resolved.as_deref(), Some(sent[0].as_str()));
    }

    #[test]
    fn locations_accept_a_numeric_google_id() {
        let raw = json!([
            {"name": "Dhaka", "googleId": 9069450},
            {"name": "Chittagong", "googleId": "12345"}
        ]);
        let items = locations(&raw);
        assert_eq!(
            items
                .first()
                .and_then(|item| item.google_id.clone())
                .as_deref(),
            Some("9069450")
        );
        assert_eq!(
            items
                .get(1)
                .and_then(|item| item.google_id.clone())
                .as_deref(),
            Some("12345")
        );
    }

    #[test]
    fn locations_accept_a_bare_array_or_a_wrapped_one() {
        let bare = json!([{"name": "Dhaka", "canonicalName": "Dhaka,BD"}]);
        assert_eq!(locations(&bare).len(), 1);
        let wrapped = json!({"locations": [{"name": "Dhaka"}]});
        assert_eq!(locations(&wrapped).len(), 1);
    }

    #[test]
    fn every_family_projects_its_own_array_in_standard_mode() {
        let raw = raw();
        assert_eq!(images(&raw, Preset::Standard).0.len(), 1);
        assert_eq!(news(&raw, Preset::Standard).0.len(), 1);
        assert_eq!(places(&raw, Preset::Standard).0.len(), 1);
        assert_eq!(videos(&raw, Preset::Standard).0.len(), 1);
        assert_eq!(shopping(&raw, Preset::Standard).0.len(), 1);
        assert_eq!(patents(&raw, Preset::Standard).0.len(), 1);
        assert_eq!(suggestions(&raw).len(), 2);
        assert_eq!(reviews(&raw, Preset::Standard).0.len(), 1);
        assert_eq!(lens(&raw, Preset::Standard).0.len(), 1);
    }

    #[test]
    fn patents_reads_the_organic_array_the_api_returns() {
        let raw = json!({
            "organic": [{
                "title": "Wireless charging pad",
                "link": "https://patents.google.com/patent/US123",
                "snippet": "A charging pad.",
                "publicationNumber": "US123",
                "assignee": "Example Corp",
                "position": 1
            }]
        });
        let (items, _) = patents(&raw, Preset::Standard);
        let first = items.first().expect("patent item");
        assert_eq!(first.publication_number.as_deref(), Some("US123"));
        assert_eq!(first.assignee.as_deref(), Some("Example Corp"));
    }

    #[test]
    fn the_full_preset_keeps_fields_the_standard_preset_drops() {
        let raw = raw();
        let (images_std, _) = images(&raw, Preset::Standard);
        let (images_full, _) = images(&raw, Preset::Full);
        let std_image = images_std.first().expect("image");
        let full_image = images_full.first().expect("image");
        assert!(std_image.google_url.is_none());
        assert_eq!(full_image.google_url.as_deref(), Some("g"));

        let (places_std, _) = places(&raw, Preset::Standard);
        let (places_full, _) = places(&raw, Preset::Full);
        assert!(
            places_std
                .first()
                .and_then(|place| place.types.as_ref())
                .is_none()
        );
        assert_eq!(
            places_full
                .first()
                .and_then(|place| place.types.as_ref())
                .map(Vec::len),
            Some(2)
        );

        let (shopping_std, _) = shopping(&raw, Preset::Standard);
        let (shopping_full, _) = shopping(&raw, Preset::Full);
        assert!(
            shopping_std
                .first()
                .and_then(|shopping_item| shopping_item.image_url.as_ref())
                .is_none()
        );
        assert!(
            shopping_full
                .first()
                .and_then(|shopping_item| shopping_item.image_url.as_ref())
                .is_some()
        );
    }

    #[test]
    fn the_minimal_preset_keeps_only_the_rank_and_identity_fields() {
        let raw = raw();
        let (images_min, _) = images(&raw, Preset::Minimal);
        let image = images_min.first().expect("image");
        assert!(image.thumbnail_url.is_none());
        assert!(image.source.is_none());
        assert_eq!(image.position, Some(1));
        let (places_min, _) = places(&raw, Preset::Minimal);
        let place = places_min.first().expect("place");
        assert!(place.phone.is_none());
        assert_eq!(place.address.as_deref(), Some("a"));
        assert_eq!(
            place.cid.as_deref(),
            Some("c"),
            "reviews needs the place id"
        );
    }

    #[test]
    fn an_image_names_its_source_page_under_every_preset() {
        let raw = raw();
        for preset in [Preset::Minimal, Preset::Standard, Preset::Full] {
            let (items, _) = images(&raw, preset);
            assert_eq!(
                items.first().and_then(|item| item.link.as_deref()),
                Some("l"),
                "{preset:?}"
            );
        }
    }

    #[test]
    fn news_keeps_its_rank_in_the_minimal_preset() {
        let raw = raw();
        let (items, _) = news(&raw, Preset::Minimal);
        assert_eq!(items.first().and_then(|item| item.position), Some(1));
    }

    #[test]
    fn a_research_hit_reads_the_link_title_snippet_and_any_date_field() {
        let envelope = json!({"results": [
            {"title": "Paper\u{200B} one", "link": "https://a.example/p", "publicationInfo": "J Doe, 2024", "year": 2024},
            {"title": "Patent", "link": "https://b.example/q", "snippet": "s", "filingDate": "2023-01-02"},
            {"title": "no link"},
            {"title": "pdf only", "pdfUrl": "https://c.example/r.pdf"}
        ]});
        let hits = research_hits(&envelope);
        assert_eq!(hits.len(), 3);
        let paper = hits.first().expect("paper");
        assert_eq!(paper.title.as_deref(), Some("Paper one"));
        assert_eq!(paper.snippet.as_deref(), Some("J Doe, 2024"));
        assert_eq!(paper.date.as_deref(), Some("2024"));
        assert_eq!(
            hits.get(1).and_then(|hit| hit.date.as_deref()),
            Some("2023-01-02")
        );
        assert_eq!(
            hits.get(2).map(|hit| hit.url.as_str()),
            Some("https://c.example/r.pdf")
        );
    }
}
