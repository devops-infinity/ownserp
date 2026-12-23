use serde_json::Value;

use super::fields::{array, text_field};
use crate::cost::Endpoint;
use crate::text::{LABEL_CHARS, MESSAGE_CHARS, clean};

const MAX_NAMED_MEMBERS: usize = 12;

/// Whether an answer of Serper has the form that ownserp reads.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AnswerForm {
    pub(crate) fault: Option<FormFault>,
    pub(crate) row_count: usize,
    /// Rows that lack a field without which a result of this kind is of no use.
    pub(crate) incomplete_count: usize,
}

/// Why the results of an answer cannot be read, so its missing results say nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FormFault {
    /// What is wrong, with nothing that the user sent.
    pub(crate) cause: String,
    /// What the answer says and holds, for the caller alone.
    pub(crate) facts: String,
}

impl FormFault {
    pub(crate) fn message(&self) -> String {
        format!(
            "{}, so its form may have changed; this is not an empty result{}",
            self.cause, self.facts
        )
    }
}

const fn list_names(endpoint: Endpoint) -> &'static [&'static str] {
    match endpoint {
        Endpoint::Search | Endpoint::Scholar | Endpoint::Resolve => &["organic"],
        Endpoint::Images => &["images"],
        Endpoint::News => &["news"],
        Endpoint::Places | Endpoint::Maps => &["places"],
        Endpoint::Videos => &["videos"],
        Endpoint::Shopping => &["shopping"],
        Endpoint::Patents => &["patents", "organic"],
        Endpoint::Autocomplete => &["suggestions"],
        Endpoint::Reviews => &["reviews"],
        Endpoint::Lens => &["visualMatches", "organic"],
        Endpoint::Locations => &["locations"],
        Endpoint::Scrape => &["markdown", "text"],
    }
}

fn is_expected(endpoint: Endpoint, value: &Value) -> bool {
    if endpoint == Endpoint::Scrape {
        value.is_string() || value.is_null()
    } else {
        value.is_array()
    }
}

fn holds_what_is_needed(endpoint: Endpoint, row: &Value) -> bool {
    let has = |key: &str| text_field(row, key).is_some();
    match endpoint {
        Endpoint::Images => has("imageUrl"),
        // A counted citation has no link of its own, and Google sends about half of the offers without one.
        Endpoint::Places | Endpoint::Maps | Endpoint::Scholar | Endpoint::Shopping => has("title"),
        Endpoint::Autocomplete => row.is_string() || has("value"),
        Endpoint::Reviews => has("snippet") || row.get("rating").is_some(),
        Endpoint::Locations => has("canonicalName") || has("name"),
        Endpoint::Resolve | Endpoint::Scrape => true,
        Endpoint::Search
        | Endpoint::News
        | Endpoint::Videos
        | Endpoint::Patents
        | Endpoint::Lens => has("title") && has("link"),
    }
}

fn quoted(names: &[&str]) -> String {
    names.join(" or ")
}

fn fault_of(endpoint: Endpoint, raw: &Value) -> Option<FormFault> {
    let names = list_names(endpoint);
    if endpoint == Endpoint::Locations && raw.is_array() {
        return None;
    }
    if names.iter().any(|name| {
        raw.get(name)
            .is_some_and(|value| is_expected(endpoint, value))
    }) {
        return None;
    }
    let message = text_field(raw, "message").map(|message| clean(&message, MESSAGE_CHARS));
    let path = endpoint.path();
    let has_another_type = names.iter().any(|name| raw.get(name).is_some());
    let cause = if has_another_type {
        format!(
            "Serper's answer of {path} holds {} in another type",
            quoted(names)
        )
    } else if message.is_some() {
        format!(
            "Serper's answer of {path} holds a message and no {}",
            quoted(names)
        )
    } else {
        format!("Serper's answer of {path} has no {}", quoted(names))
    };
    let mut facts = message.map_or_else(String::new, |message| {
        format!(". Its message is \"{message}\"")
    });
    let members: Vec<String> = raw
        .as_object()
        .into_iter()
        .flat_map(serde_json::Map::keys)
        .take(MAX_NAMED_MEMBERS)
        .map(|name| clean(name, LABEL_CHARS))
        .collect();
    facts.push_str(&if members.is_empty() {
        ". It holds nothing else".to_owned()
    } else {
        format!(". It holds {}", members.join(", "))
    });
    Some(FormFault { cause, facts })
}

pub(crate) fn answer_form(endpoint: Endpoint, raw: &Value) -> AnswerForm {
    let rows = match raw {
        Value::Array(rows) => rows.as_slice(),
        _ => list_names(endpoint)
            .iter()
            .map(|name| array(raw, name))
            .find(|rows| !rows.is_empty())
            .unwrap_or_default(),
    };
    AnswerForm {
        fault: fault_of(endpoint, raw),
        row_count: rows.len(),
        incomplete_count: rows
            .iter()
            .filter(|row| !holds_what_is_needed(endpoint, row))
            .count(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_empty_list_is_an_empty_result_and_anything_else_is_a_fault() {
        let cause = |endpoint, raw: Value| {
            answer_form(endpoint, &raw)
                .fault
                .map(|fault| fault.message())
        };
        assert_eq!(cause(Endpoint::News, json!({"news": []})), None);
        assert_eq!(cause(Endpoint::Patents, json!({"organic": []})), None);
        assert_eq!(cause(Endpoint::Locations, json!([])), None);
        assert_eq!(cause(Endpoint::Scrape, json!({"text": ""})), None);
        let renamed = cause(Endpoint::News, json!({"stories": [], "credits": 1})).expect("a fault");
        assert!(renamed.contains("has no news"), "{renamed}");
        assert!(renamed.contains("not an empty result"), "{renamed}");
        assert!(renamed.contains("It holds stories, credits"), "{renamed}");
        let another = cause(Endpoint::Search, json!({"organic": {"0": {}}})).expect("a fault");
        assert!(another.contains("in another type"), "{another}");
        let told = answer_form(
            Endpoint::Search,
            &json!({"message": "Service is degraded for q secret words"}),
        )
        .fault
        .expect("a fault");
        assert!(told.message().contains("Service is degraded"), "{told:?}");
        assert!(!told.cause.contains("secret words"), "{told:?}");
    }

    #[test]
    fn rows_without_their_needed_fields_are_counted() {
        let raw = json!({"organic": [
            {"title": "whole", "link": "https://example.com/"},
            {"heading": "renamed", "link": "https://example.com/"},
        ]});
        let form = answer_form(Endpoint::Search, &raw);
        assert_eq!((form.row_count, form.incomplete_count), (2, 1));
        let citation = json!({"organic": [{"title": "a citation"}]});
        assert_eq!(
            answer_form(Endpoint::Scholar, &citation).incomplete_count,
            0
        );
        let offer =
            json!({"shopping": [{"title": "a kit", "price": "$175.00", "source": "A Shop"}]});
        assert_eq!(answer_form(Endpoint::Shopping, &offer).incomplete_count, 0);
        let suggestions = json!({"suggestions": [{"value": "a"}, "b", {"text": "c"}]});
        assert_eq!(
            answer_form(Endpoint::Autocomplete, &suggestions).incomplete_count,
            1
        );
    }
}
