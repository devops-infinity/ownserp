use serde::Serialize;
use serde_json::Value;

use super::record::{placeholder_cost, shaped};
use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::projection::{self, SearchSections};
use crate::response::{Envelope, ListOutput, Note, note};
use crate::text;
use crate::types::Preset;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct DateShaping {
    pub(super) is_newest_first: bool,
    pub(super) after: Option<String>,
    pub(super) before: Option<String>,
}

pub(super) fn shape_dates(envelope: &mut Value, dates: &DateShaping, now: u64) -> Vec<Note> {
    let Some(results) = envelope.get_mut("results").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let age_of = |item: &Value| age_range(item, now);
    let mut notes = Vec::new();
    let oldest = dates
        .after
        .as_deref()
        .and_then(|date| crate::eval::age_days(date, now));
    let newest = dates
        .before
        .as_deref()
        .and_then(|date| crate::eval::age_days(date, now));
    if oldest.is_some() || newest.is_some() {
        let before = results.len();
        results.retain(|item| {
            age_of(item).is_none_or(|(least, most)| {
                oldest.is_none_or(|limit| least <= limit)
                    && newest.is_none_or(|limit| most >= limit)
            })
        });
        let kept_undated = results.iter().filter(|item| age_of(item).is_none()).count();
        let dropped = before.saturating_sub(results.len());
        if dropped > 0 {
            notes.push(Note::new(
                note::DATE_FILTERED,
                format!(
                    "{dropped} results dated outside publishedAfter and publishedBefore were dropped; undated results were kept"
                ),
                "widen publishedAfter or publishedBefore to see them, and check the date on each page you cite",
            ));
        }
        if kept_undated > 0 {
            notes.push(Note::new(
                note::DATES_UNCHECKED,
                format!(
                    "{} no date, so publishedAfter and publishedBefore could not be checked",
                    text::counted(
                        u64::try_from(kept_undated).unwrap_or(u64::MAX),
                        "result has",
                        "results have"
                    )
                ),
                "check the date on each of these pages before you cite it",
            ));
        }
    }
    if dates.is_newest_first {
        if results.iter().any(|item| age_of(item).is_some()) {
            results.sort_by_key(|item| (age_of(item).is_none(), age_of(item)));
        } else if !results.is_empty() {
            notes.push(Note::new(
                note::SORT_WITHOUT_DATES,
                "no result on this page carries a date, so it keeps Google's order",
                "call news for dated stories, or read the date on each page",
            ));
        }
    }
    notes
}

/// The least and the most days since a result was published, which are a year apart when only its year is known.
fn age_range(item: &Value, now: u64) -> Option<(i64, i64)> {
    let field = |key: &str| item.get(key).and_then(Value::as_str);
    let date = field("date").or_else(|| field("publicationDate"));
    if let Some(age) = date.and_then(|date| crate::eval::age_days(date, now)) {
        return Some((age, age));
    }
    let year = field("year")?;
    let day_of_year = |day: &str| crate::eval::age_days(&format!("{year}-{day}"), now);
    Some((day_of_year("12-31")?, day_of_year("01-01")?))
}

pub(super) struct Projection {
    pub(super) envelope: Value,
    pub(super) result_count: usize,
    pub(super) top_title: Option<String>,
    pub(super) next_token: Option<String>,
}

struct Shaped {
    envelope: Value,
    result_count: usize,
    top_title: Option<String>,
    is_cut: bool,
}

pub(super) fn project(endpoint: Endpoint, raw: &Value, preset: Preset) -> Result<Projection> {
    // Only a web search shows these, so only a web search may be marked as shortened by them.
    let sections = if endpoint == Endpoint::Search {
        projection::search_sections(raw, preset)
    } else {
        SearchSections::default()
    };
    let truncated = sections.truncated;
    let shaped = shape(endpoint, raw, preset, sections)?;
    let next_token = raw
        .get("nextPageToken")
        .and_then(Value::as_str)
        .map(text::sanitize);
    let mut envelope = shaped.envelope;
    if preset == Preset::Full {
        projection::add_unmapped_fields(endpoint, raw, &mut envelope);
    }
    if preset != Preset::Minimal
        && let Some(note) = raw.get("searchInformation").filter(|note| note.is_object())
        && let Some(object) = envelope.as_object_mut()
    {
        object.insert(
            "searchInformation".to_owned(),
            projection::sanitize_value(note),
        );
    }
    if let Some(token) = &next_token
        && let Some(object) = envelope.as_object_mut()
    {
        object.insert("nextPageToken".to_owned(), Value::String(token.clone()));
    }
    if (truncated || shaped.is_cut)
        && let Some(object) = envelope.as_object_mut()
    {
        object.insert("truncated".to_owned(), Value::Bool(true));
    }
    Ok(Projection {
        envelope,
        result_count: shaped.result_count,
        top_title: shaped.top_title,
        next_token,
    })
}

fn shape(
    endpoint: Endpoint,
    raw: &Value,
    preset: Preset,
    sections: SearchSections,
) -> Result<Shaped> {
    match endpoint {
        Endpoint::Search => {
            let (items, cut) = projection::organic(raw, preset);
            let top_title = items.first().and_then(|item| item.title.clone());
            let envelope = with_sections(Envelope::new(items, placeholder_cost()), sections)?;
            Ok(Shaped {
                result_count: result_count(&envelope),
                envelope,
                top_title,
                is_cut: cut,
            })
        }
        Endpoint::Images => list_shape(projection::images(raw, preset), |item| item.title.clone()),
        Endpoint::News => list_shape(projection::news(raw, preset), |item| item.title.clone()),
        Endpoint::Places | Endpoint::Maps => {
            list_shape(projection::places(raw, preset), |item| item.title.clone())
        }
        Endpoint::Videos => list_shape(projection::videos(raw, preset), |item| item.title.clone()),
        Endpoint::Shopping => {
            list_shape(projection::shopping(raw, preset), |item| item.title.clone())
        }
        Endpoint::Scholar => {
            list_shape(projection::scholar(raw, preset), |item| item.title.clone())
        }
        Endpoint::Patents => {
            list_shape(projection::patents(raw, preset), |item| item.title.clone())
        }
        Endpoint::Autocomplete => list_shape((projection::suggestions(raw), false), |item| {
            Some(item.value.clone())
        }),
        Endpoint::Reviews => {
            list_shape(projection::reviews(raw, preset), |item| item.title.clone())
        }
        Endpoint::Lens => list_shape(projection::lens(raw, preset), |item| item.title.clone()),
        Endpoint::Locations => list_shape((projection::locations(raw), false), |item| {
            item.canonical_name.clone()
        }),
        Endpoint::Scrape | Endpoint::Resolve => Err(Error::InvalidArgs(format!(
            "{} is not a search family endpoint",
            endpoint.tool_name()
        ))),
    }
}

fn list_shape<T: Serialize>(
    (items, cut): (Vec<T>, bool),
    top_of: impl Fn(&T) -> Option<String>,
) -> Result<Shaped> {
    let top_title = items.first().and_then(top_of);
    let envelope = shaped(&ListOutput::new(items, placeholder_cost()))?;
    Ok(Shaped {
        result_count: result_count(&envelope),
        envelope,
        top_title,
        is_cut: cut,
    })
}

fn with_sections<T: Serialize>(envelope: Envelope<T>, sections: SearchSections) -> Result<Value> {
    let mut envelope = envelope;
    envelope.knowledge_graph = sections.knowledge_graph;
    envelope.answer_box = sections.answer_box;
    envelope.people_also_ask = sections.people_also_ask;
    envelope.related_searches = sections.related_searches;
    envelope.search_parameters = sections.search_parameters;
    envelope.truncated |= sections.truncated;
    shaped(&envelope)
}

pub(super) fn result_count(envelope: &Value) -> usize {
    envelope
        .get("results")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_answer_a_paper_and_a_patent_are_filtered_by_the_date_they_have() {
        let now = crate::utc::parse_rfc3339("2026-12-23T00:00:00Z").expect("now");
        let since = DateShaping {
            after: Some("2025-06-01".to_owned()),
            ..DateShaping::default()
        };
        let row = |title: &str, key: &str, date: &Value| {
            let mut row = serde_json::json!({"title": title, "link": "https://a.example/"});
            row[key] = date.clone();
            row
        };
        for (endpoint, list, key, old, new) in [
            (
                Endpoint::Search,
                "organic",
                "date",
                "Mar 3, 2024".into(),
                "Jul 1, 2026".into(),
            ),
            (
                Endpoint::Scholar,
                "organic",
                "year",
                2024.into(),
                2025.into(),
            ),
            (
                Endpoint::Patents,
                "organic",
                "publicationDate",
                "2024-03-03".into(),
                "2026-07-01".into(),
            ),
        ] {
            let raw = serde_json::json!({ (list): [row("old", key, &old), row("new", key, &new)] });
            let mut found = project(endpoint, &raw, Preset::Minimal)
                .expect("projection")
                .envelope;
            let codes: Vec<String> = shape_dates(&mut found, &since, now)
                .into_iter()
                .map(|note| note.code.to_string())
                .collect();
            assert_eq!(codes, ["date_filtered"], "{found}");
            assert_eq!(result_count(&found), 1, "{found}");
            assert_eq!(found["results"][0]["title"], "new", "{found}");
        }
    }

    #[test]
    fn dates_filter_and_sort_only_what_they_can_prove() {
        let now = crate::utc::unix_now();
        let page = || {
            serde_json::json!({"results": [
                {"title": "old", "date": "400 days ago"},
                {"title": "undated"},
                {"title": "new", "date": "2 days ago"},
                {"title": "mid", "date": "30 days ago"},
            ]})
        };
        let titles = |envelope: &Value| -> Vec<String> {
            envelope["results"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item["title"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut sorted = page();
        let sort = DateShaping {
            is_newest_first: true,
            ..DateShaping::default()
        };
        assert!(shape_dates(&mut sorted, &sort, now).is_empty());
        assert_eq!(titles(&sorted), ["new", "mid", "old", "undated"]);
        let mut filtered = page();
        let window_start = crate::utc::rfc3339(now.saturating_sub(100 * 86_400));
        let window = DateShaping {
            after: window_start.get(..10).map(str::to_owned),
            ..DateShaping::default()
        };
        let notes = shape_dates(&mut filtered, &window, now);
        assert_eq!(titles(&filtered), ["undated", "new", "mid"]);
        assert_eq!(
            notes.first().map(|found| found.code.as_str()),
            Some("date_filtered")
        );
        let mut undated = serde_json::json!({"results": [{"title": "a"}]});
        let notes = shape_dates(&mut undated, &sort, now);
        assert_eq!(
            notes.first().map(|found| found.code.as_str()),
            Some("sort_without_dates")
        );
    }
}
