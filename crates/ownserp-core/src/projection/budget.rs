use std::io;

use serde_json::Value;

use crate::text::cap;

const SHRINK_ITEM_BUDGET: usize = 20;
// Every other top-level key of a content answer, such as an unmapped section or the scrape page facts, goes before the page text.
const SHAPED_KEYS: [&str; 20] = [
    "results",
    "cost",
    "truncated",
    "status",
    "info",
    "markdown",
    "text",
    "title",
    "credits",
    "images",
    "links",
    "videos",
    "nextPageToken",
    "searchInformation",
    "peopleAlsoAsk",
    "relatedSearches",
    "retryAfter",
    "entries",
    "nextOffset",
    "notes",
];

struct ByteCount(usize);

impl io::Write for ByteCount {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buffer.len());
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn byte_len(value: &Value) -> Option<usize> {
    let mut counter = ByteCount(0);
    serde_json::to_writer(&mut counter, value)
        .ok()
        .map(|()| counter.0)
}

fn within(size_bytes: Option<usize>, max_bytes: usize) -> bool {
    size_bytes.is_some_and(|len| len <= max_bytes)
}

fn fits_budget(value: &Value, max_bytes: usize) -> bool {
    within(byte_len(value), max_bytes)
}

pub(crate) fn fit_to_budget(mut envelope: Value, max_bytes: usize) -> Value {
    if fits_budget(&envelope, max_bytes) {
        return envelope;
    }
    mark_truncated(&mut envelope);
    let string_budget = (max_bytes / 64).max(256);
    shrink_sections(&mut envelope, string_budget);
    if fits_budget(&envelope, max_bytes) {
        return envelope;
    }
    drop_secondary(&mut envelope);
    if fits_budget(&envelope, max_bytes) {
        return envelope;
    }
    drop_unmapped_sections(&mut envelope);
    cap_videos(&mut envelope, max_bytes);
    let size = byte_len(&envelope);
    if within(size, max_bytes) {
        return envelope;
    }
    let size = shrink_text(&mut envelope, max_bytes, size);
    if within(size, max_bytes) {
        return envelope;
    }
    shrink_result_items(&mut envelope, string_budget);
    if fits_budget(&envelope, max_bytes) {
        return envelope;
    }
    trim_entry_results(&mut envelope, max_bytes);
    if fits_budget(&envelope, max_bytes) {
        return envelope;
    }
    drop_answered_entries(&mut envelope, max_bytes);
    for key in ["results", "entries", "sources"] {
        fit_array(&mut envelope, key, max_bytes);
        if fits_budget(&envelope, max_bytes) {
            return envelope;
        }
    }
    keep_essential(&mut envelope);
    if fits_budget(&envelope, max_bytes) {
        return envelope;
    }
    truncate_array(&mut envelope, "results", 0);
    truncate_array(&mut envelope, "entries", 0);
    truncate_array(&mut envelope, "sources", 0);
    if let Some(markdown) = envelope.get_mut("markdown") {
        *markdown = Value::String(String::new());
    }
    if let Some(text) = envelope.get_mut("text") {
        *text = Value::String(String::new());
    }
    if fits_budget(&envelope, max_bytes) {
        return envelope;
    }
    minimal_envelope(&envelope, max_bytes)
}

fn shrink_sections(value: &mut Value, string_budget: usize) {
    if let Some(map) = value.as_object_mut() {
        for (key, item) in map.iter_mut() {
            if matches!(
                key.as_str(),
                "results" | "entries" | "sources" | "markdown" | "text" | "nextPageToken"
            ) {
                continue;
            }
            shrink_nested(item, string_budget, SHRINK_ITEM_BUDGET);
        }
    }
}

fn shrink_result_items(value: &mut Value, string_budget: usize) {
    if let Some(map) = value.as_object_mut() {
        for key in ["results", "sources"] {
            if let Some(items) = map.get_mut(key).and_then(Value::as_array_mut) {
                for item in items.iter_mut() {
                    shrink_nested(item, string_budget, SHRINK_ITEM_BUDGET);
                }
            }
        }
        // How many results a batch entry keeps is decided evenly later, so none is capped here.
        let entries = map.get_mut("entries").and_then(Value::as_array_mut);
        for entry in entries.into_iter().flatten() {
            let results = entry.get_mut("results").and_then(Value::as_array_mut);
            for result in results.into_iter().flatten() {
                shrink_nested(result, string_budget, SHRINK_ITEM_BUDGET);
            }
        }
    }
}

fn drop_unmapped_sections(value: &mut Value) {
    if let Some(map) = value.as_object_mut()
        && ["results", "markdown", "text"]
            .iter()
            .any(|key| map.contains_key(*key))
    {
        map.retain(|key, _| SHAPED_KEYS.contains(&key.as_str()));
    }
}

fn drop_secondary(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for key in [
                "knowledgeGraph",
                "answerBox",
                "searchParameters",
                "sitelinks",
                "attributes",
            ] {
                map.remove(key);
            }
            for item in map.values_mut() {
                drop_secondary(item);
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                drop_secondary(item);
            }
        }
        _ => {}
    }
}

fn shrink_nested(value: &mut Value, string_budget: usize, item_budget: usize) -> bool {
    match value {
        Value::String(text) => {
            if text.chars().count() > string_budget {
                let (capped, _) = cap(text, string_budget);
                *text = capped;
                true
            } else {
                false
            }
        }
        Value::Array(items) => {
            let mut was_cut = items.len() > item_budget;
            items.truncate(item_budget);
            for item in items.iter_mut() {
                was_cut |= shrink_nested(item, string_budget, item_budget);
            }
            was_cut
        }
        Value::Object(map) => {
            let mut was_cut = false;
            while map.len() > item_budget {
                let Some(key) = map.keys().nth(item_budget).cloned() else {
                    break;
                };
                map.remove(&key);
                was_cut = true;
            }
            for item in map.values_mut() {
                was_cut |= shrink_nested(item, string_budget, item_budget);
            }
            if was_cut {
                map.insert("truncated".to_owned(), Value::Bool(true));
            }
            was_cut
        }
        _ => false,
    }
}

// Video objects can be large enough to push out the page text, which matters more.
fn cap_videos(value: &mut Value, max_bytes: usize) {
    if let Some(videos) = value.get_mut("videos").and_then(Value::as_array_mut) {
        let fitting = longest_prefix(videos, "[]".len(), max_bytes / 4);
        videos.truncate(fitting);
    }
}

// Every batch query is billed, so each keeps its top results before any query is left out.
fn trim_entry_results(value: &mut Value, max_bytes: usize) {
    let longest = value
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("results").and_then(Value::as_array))
        .map(Vec::len)
        .max()
        .unwrap_or(0);
    let (mut low, mut high) = (2, longest.saturating_sub(1));
    let mut keep = 1;
    while low <= high {
        let middle = low + (high - low) / 2;
        let mut probe = value.clone();
        keep_top_results(&mut probe, middle);
        if fits_budget(&probe, max_bytes) {
            keep = middle;
            low = middle + 1;
        } else {
            high = middle - 1;
        }
    }
    if longest > keep {
        keep_top_results(value, keep);
    }
}

fn keep_top_results(value: &mut Value, keep: usize) {
    if let Some(entries) = value.get_mut("entries").and_then(Value::as_array_mut) {
        for entry in entries {
            truncate_array(entry, "results", keep);
        }
    }
}

// A failed batch entry is small and names a query the caller must see, so answered ones go first.
fn drop_answered_entries(value: &mut Value, max_bytes: usize) {
    let mut size = byte_len(value).unwrap_or(usize::MAX);
    let Some(entries) = value.get_mut("entries").and_then(Value::as_array_mut) else {
        return;
    };
    for index in (0..entries.len()).rev() {
        if size <= max_bytes {
            break;
        }
        if entries
            .get(index)
            .is_some_and(|entry| entry.get("error").is_none())
        {
            let removed = entries.remove(index);
            let freed = byte_len(&removed).map_or(0, |len| len.saturating_add(1));
            size = size.saturating_sub(freed);
        }
    }
}

fn fit_array(value: &mut Value, key: &str, max_bytes: usize) {
    let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) else {
        return;
    };
    let mut kept = std::mem::take(items);
    let fitting = byte_len(value)
        .filter(|&empty| empty <= max_bytes)
        .map_or(0, |empty| longest_prefix(&kept, empty, max_bytes));
    kept.truncate(fitting);
    if let Some(slot) = value.get_mut(key) {
        *slot = Value::Array(kept);
    }
}

fn longest_prefix(items: &[Value], empty: usize, max_bytes: usize) -> usize {
    let mut size = empty;
    let mut fitting = 0;
    for (index, item) in items.iter().enumerate() {
        let Some(item_len) = byte_len(item) else {
            break;
        };
        let separator = usize::from(index > 0);
        size = size.saturating_add(item_len).saturating_add(separator);
        if size > max_bytes {
            break;
        }
        fitting = index + 1;
    }
    fitting
}

fn keep_essential(value: &mut Value) {
    const KEEP: [&str; 21] = [
        "question",
        "isPlanOnly",
        "plan",
        "sources",
        "coverage",
        "assessment",
        "nextCalls",
        "searchInformation",
        "results",
        "entries",
        "cost",
        "truncated",
        "status",
        "markdown",
        "text",
        "title",
        "credits",
        "info",
        "nextPageToken",
        "nextOffset",
        "notes",
    ];
    if let Some(map) = value.as_object_mut() {
        map.retain(|key, _| KEEP.contains(&key.as_str()));
        map.insert("truncated".to_owned(), Value::Bool(true));
    }
}

fn truncate_array(value: &mut Value, key: &str, keep: usize) {
    if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
        items.truncate(keep);
    }
}

fn mark_truncated(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        object.insert("truncated".to_owned(), Value::Bool(true));
    }
}

fn minimal_envelope(original: &Value, max_bytes: usize) -> Value {
    let mut minimal = serde_json::Map::new();
    if original.get("results").is_some() {
        minimal.insert("results".to_owned(), Value::Array(Vec::new()));
    }
    if original.get("entries").is_some() {
        minimal.insert("entries".to_owned(), Value::Array(Vec::new()));
    }
    if let Some(cost) = original.get("cost") {
        minimal.insert("cost".to_owned(), cost.clone());
    }
    minimal.insert("truncated".to_owned(), Value::Bool(true));
    let mut value = Value::Object(minimal);
    for key in ["cost", "entries", "results"] {
        if fits_budget(&value, max_bytes) {
            break;
        }
        if let Some(map) = value.as_object_mut() {
            map.remove(key);
        }
    }
    value
}

fn shrink_text(
    value: &mut Value,
    max_bytes: usize,
    mut size_bytes: Option<usize>,
) -> Option<usize> {
    for key in ["text", "markdown"] {
        let current = size_bytes.unwrap_or(usize::MAX);
        if current <= max_bytes {
            break;
        }
        let over = current.saturating_sub(max_bytes);
        let Some(text) = value
            .get(key)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
        else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let cut = over.saturating_add(3).min(text.len());
        let end = text.len().saturating_sub(cut);
        let mut capped = String::with_capacity(end);
        for character in text.chars() {
            if capped.len().saturating_add(character.len_utf8()) > end {
                break;
            }
            capped.push(character);
        }
        if capped.len() < text.len() {
            capped.push_str("...");
        }
        if let Some(object) = value.as_object_mut() {
            object.insert(key.to_owned(), Value::String(capped));
        }
        size_bytes = byte_len(value);
    }
    size_bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::MAX_RESULT_BYTES;
    use proptest::prelude::*;

    fn arb_value(depth: u32) -> BoxedStrategy<Value> {
        if depth == 0 {
            prop_oneof![
                any::<String>().prop_map(Value::String),
                any::<i64>().prop_map(|number| Value::Number(number.into())),
                any::<bool>().prop_map(Value::Bool),
                Just(Value::Null),
            ]
            .boxed()
        } else {
            prop_oneof![
                any::<String>().prop_map(Value::String),
                any::<i64>().prop_map(|number| Value::Number(number.into())),
                any::<bool>().prop_map(Value::Bool),
                Just(Value::Null),
                proptest::collection::vec(arb_value(depth - 1), 0..4).prop_map(Value::Array),
                proptest::collection::btree_map(any::<String>(), arb_value(depth - 1), 0..4)
                    .prop_map(|map| Value::Object(map.into_iter().collect())),
            ]
            .boxed()
        }
    }

    fn prefix_by_search(value: &Value, key: &str, max_bytes: usize) -> usize {
        let items = value
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        (0..=items.len())
            .rev()
            .find(|&count| {
                let mut probe = value.clone();
                if let Some(slot) = probe.get_mut(key) {
                    *slot = Value::Array(items.iter().take(count).cloned().collect());
                }
                fits_budget(&probe, max_bytes)
            })
            .unwrap_or(0)
    }

    proptest! {
        #[test]
        fn fitting_arbitrary_json_keeps_the_byte_budget(value in arb_value(3), budget in 32usize..4096) {
            let fitted = fit_to_budget(value, budget);
            let size = serde_json::to_vec(&fitted).expect("serialize").len();
            prop_assert!(size <= budget, "fitted size {size} exceeded budget {budget}");
        }

        #[test]
        fn the_counted_length_matches_the_serialized_bytes(value in arb_value(3)) {
            let bytes = serde_json::to_vec(&value).expect("serialize").len();
            prop_assert_eq!(byte_len(&value), Some(bytes));
        }

        #[test]
        fn fit_array_keeps_the_longest_prefix_that_fits(
            items in proptest::collection::vec(arb_value(2), 0..12),
            budget in 16usize..2048,
        ) {
            let mut value = serde_json::json!({"cost": {"credits": 1}, "results": items});
            let expected = prefix_by_search(&value, "results", budget);
            fit_array(&mut value, "results", budget);
            let kept = value.get("results").and_then(Value::as_array).map_or(0, Vec::len);
            prop_assert_eq!(kept, expected);
        }
    }

    #[test]
    fn the_budget_shrinks_nested_strings_and_arrays() {
        let big = "x".repeat(4096);
        let value = serde_json::json!({
            "results": [{"title": big, "attributes": {"k": big}}],
            "cost": {"credits": 1}
        });
        let fitted = fit_to_budget(value, 2048);
        let size = serde_json::to_vec(&fitted).expect("serialize").len();
        assert!(size <= 2048, "fitted size was {size}");
    }

    #[test]
    fn the_budget_shrinks_a_wide_object_instead_of_emptying_it() {
        let mut info = serde_json::Map::new();
        for index in 0..200 {
            info.insert(format!("k{index}"), Value::String("y".repeat(200)));
        }
        let value = serde_json::json!({
            "status": "ok",
            "info": info,
            "cost": {"credits": 0}
        });
        let fitted = fit_to_budget(value, 16_384);
        let size = serde_json::to_vec(&fitted).expect("serialize").len();
        assert!(size <= 16_384, "fitted size was {size}");
        assert_eq!(fitted.get("truncated").and_then(Value::as_bool), Some(true));
        let kept = fitted
            .get("info")
            .and_then(Value::as_object)
            .map(|map| map.len());
        assert!(
            kept.is_some_and(|len| len <= SHRINK_ITEM_BUDGET + 1),
            "the wide object was dropped instead of narrowed: {kept:?}"
        );
    }

    #[test]
    fn the_budget_drops_results_until_it_fits() {
        let envelope = serde_json::json!({
            "results": (0..64).map(|i| serde_json::json!({"title": i.to_string().repeat(20)})).collect::<Vec<_>>(),
            "truncated": false
        });
        let fitted = fit_to_budget(envelope, 512);
        let kept = fitted
            .get("results")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        assert!(kept < 64);
        assert_eq!(
            fitted.get("truncated"),
            Some(&serde_json::Value::Bool(true))
        );
        assert!(serde_json::to_vec(&fitted).expect("serialize").len() <= 512);
    }

    #[test]
    fn the_budget_shrinks_secondary_sections_before_results() {
        let mut attributes = serde_json::Map::new();
        for index in 0..1000 {
            attributes.insert(format!("k{index}"), Value::String("v".repeat(300)));
        }
        let results: Vec<Value> = (0..10)
            .map(|index| {
                serde_json::json!({
                    "title": format!("result {index}"),
                    "snippet": "s".repeat(5000)
                })
            })
            .collect();
        let value = serde_json::json!({
            "results": results,
            "knowledgeGraph": {"title": "k", "attributes": Value::Object(attributes)},
            "cost": {"credits": 1}
        });
        let fitted = fit_to_budget(value, MAX_RESULT_BYTES);
        let kept = fitted
            .get("results")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        assert_eq!(
            kept, 10,
            "paid results must survive when a secondary section is the oversized part"
        );
        assert!(serde_json::to_vec(&fitted).expect("serialize").len() <= MAX_RESULT_BYTES);
    }

    #[test]
    fn the_budget_keeps_the_largest_prefix_that_fits() {
        let entries: Vec<Value> = (0..100)
            .map(|index| {
                serde_json::json!({
                    "query": format!("q{index}"),
                    "results": [{"title": "t".repeat(4000)}]
                })
            })
            .collect();
        let value = serde_json::json!({"entries": entries, "cost": {"credits": 300}});
        let fitted = fit_to_budget(value, MAX_RESULT_BYTES);
        let kept = fitted
            .get("entries")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        assert!(kept > 50, "binary search kept only {kept} entries");
        assert!(kept < 100);
        assert!(serde_json::to_vec(&fitted).expect("serialize").len() <= MAX_RESULT_BYTES);
    }

    #[test]
    fn oversized_video_objects_are_trimmed_before_the_page_text() {
        let video: serde_json::Map<String, Value> = (0..5)
            .map(|index| (format!("k{index}"), Value::String("v".repeat(5000))))
            .collect();
        let value = serde_json::json!({
            "markdown": "m".repeat(150_000),
            "videos": vec![Value::Object(video); 40],
            "cost": {"credits": 2}
        });
        let fitted = fit_to_budget(value, MAX_RESULT_BYTES);
        let markdown = fitted
            .get("markdown")
            .and_then(Value::as_str)
            .expect("markdown");
        assert_eq!(markdown.chars().count(), 150_000);
        let videos = fitted
            .get("videos")
            .and_then(Value::as_array)
            .expect("videos");
        assert_eq!(videos.len(), 3);
        assert_eq!(fitted.get("truncated"), Some(&Value::Bool(true)));
        assert!(serde_json::to_vec(&fitted).expect("serialize").len() <= MAX_RESULT_BYTES);
    }

    #[test]
    fn a_failed_batch_entry_outlives_the_answered_ones() {
        let mut entries: Vec<Value> = (0..100)
            .map(|index| {
                serde_json::json!({
                    "query": format!("q{index}"),
                    "results": [{"title": "t".repeat(4000)}]
                })
            })
            .collect();
        entries.push(serde_json::json!({"query": "lost", "results": [], "error": "no entry"}));
        let value = serde_json::json!({"entries": entries, "cost": {"credits": 303}});
        let fitted = fit_to_budget(value, MAX_RESULT_BYTES);
        let kept = fitted
            .get("entries")
            .and_then(Value::as_array)
            .expect("entries");
        assert!(kept.len() > 50 && kept.len() < 101, "kept {}", kept.len());
        assert_eq!(
            kept.first().and_then(|entry| entry.get("query")),
            Some(&Value::from("q0"))
        );
        assert_eq!(
            kept.last().and_then(|entry| entry.get("query")),
            Some(&Value::from("lost"))
        );
        assert!(serde_json::to_vec(&fitted).expect("serialize").len() <= MAX_RESULT_BYTES);
    }

    #[test]
    fn an_oversized_batch_keeps_every_query_with_an_equal_share_of_top_results() {
        let entries: Vec<Value> = (0..100)
            .map(|index| {
                let results: Vec<Value> = (0..10)
                    .map(|rank| serde_json::json!({"position": rank, "snippet": "s".repeat(600)}))
                    .collect();
                serde_json::json!({"query": format!("q{index}"), "results": results})
            })
            .collect();
        let value = serde_json::json!({"entries": entries, "cost": {"credits": 100}});
        let fitted = fit_to_budget(value, MAX_RESULT_BYTES);
        let kept = fitted
            .get("entries")
            .and_then(Value::as_array)
            .expect("entries");
        assert_eq!(kept.len(), 100);
        let counts: Vec<usize> = kept
            .iter()
            .filter_map(|entry| entry.get("results").and_then(Value::as_array))
            .map(Vec::len)
            .collect();
        let share = counts.first().copied().expect("a count");
        assert!((2..10).contains(&share), "each query kept {share}");
        assert!(counts.iter().all(|&count| count == share), "{counts:?}");
        assert_eq!(
            kept.first()
                .and_then(|entry| entry.pointer("/results/0/position")),
            Some(&Value::from(0))
        );
        assert_eq!(fitted.get("truncated"), Some(&Value::Bool(true)));
        let size = serde_json::to_vec(&fitted).expect("serialize").len();
        assert!(size <= MAX_RESULT_BYTES);
        let one_more = (share + 1) * 600 * 100;
        assert!(
            one_more + 100 * 600 > MAX_RESULT_BYTES,
            "room for another result was left unused: {share}"
        );
    }

    #[test]
    fn a_batch_entry_keeps_as_many_results_as_fit_not_a_fixed_twenty() {
        let entries: Vec<Value> = (0..2)
            .map(|index| {
                let results: Vec<Value> = (0..100)
                    .map(|rank| serde_json::json!({"position": rank, "snippet": "s".repeat(1600)}))
                    .collect();
                serde_json::json!({"query": format!("q{index}"), "results": results})
            })
            .collect();
        let value = serde_json::json!({"entries": entries, "cost": {"credits": 4}});
        let fitted = fit_to_budget(value, MAX_RESULT_BYTES);
        let kept = fitted
            .pointer("/entries/0/results")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        assert!(kept > 60, "only {kept} results were kept");
        assert!(serde_json::to_vec(&fitted).expect("serialize").len() <= MAX_RESULT_BYTES);
    }

    #[test]
    fn unmapped_sections_go_before_the_page_text_is_cut() {
        let rows: Vec<Value> = (0..20)
            .map(|_| serde_json::json!(["x".repeat(4096), "y".repeat(4096)]))
            .collect();
        let value = serde_json::json!({
            "markdown": "m".repeat(200_000),
            "jsonld": {"rows": rows},
            "metadata": {"title": "t"},
            "structuredData": [{"@type": "Thing"}],
            "outline": [{"level": 1, "text": "m", "offset": 0, "charCount": 200_000}],
            "cost": {"credits": 2}
        });
        let fitted = fit_to_budget(value, MAX_RESULT_BYTES);
        let markdown = fitted.get("markdown").and_then(Value::as_str);
        assert_eq!(markdown.map(str::len), Some(200_000));
        for gone in ["jsonld", "metadata", "structuredData", "outline"] {
            assert!(fitted.get(gone).is_none(), "{gone} stayed");
        }
        assert_eq!(fitted.get("truncated"), Some(&Value::Bool(true)));
    }

    #[test]
    fn shrink_text_trims_only_the_overage_and_keeps_markdown_intact() {
        let value = serde_json::json!({
            "markdown": "m".repeat(200_000),
            "text": "t".repeat(150_000),
            "cost": {"credits": 1}
        });
        let fitted = fit_to_budget(value, MAX_RESULT_BYTES);
        let markdown = fitted
            .get("markdown")
            .and_then(Value::as_str)
            .expect("markdown");
        assert_eq!(markdown.chars().count(), 200_000);
        let text = fitted.get("text").and_then(Value::as_str).expect("text");
        assert!(text.chars().count() < 150_000);
        assert!(serde_json::to_vec(&fitted).expect("serialize").len() <= MAX_RESULT_BYTES);
    }

    #[test]
    fn shrink_text_leaves_a_string_that_fits_the_byte_budget_alone() {
        let mut value = serde_json::json!({"markdown": "字".repeat(11_000)});
        let size = byte_len(&value);
        shrink_text(&mut value, MAX_RESULT_BYTES, size);
        let after = value
            .get("markdown")
            .and_then(Value::as_str)
            .expect("markdown");
        assert_eq!(after.chars().count(), 11_000);
        assert!(!after.ends_with("..."));
    }

    #[test]
    fn a_shrunk_string_marks_its_own_object() {
        let mut value = serde_json::json!({"attributes": {"note": "x".repeat(100)}});
        shrink_nested(&mut value, 10, SHRINK_ITEM_BUDGET);
        assert_eq!(
            value.pointer("/attributes/truncated"),
            Some(&Value::Bool(true))
        );
    }

    #[test]
    fn the_last_resort_keeps_the_paging_token() {
        let mut value = serde_json::json!({"results": [], "nextPageToken": "token", "noise": "x"});
        keep_essential(&mut value);
        assert_eq!(
            value.get("nextPageToken").and_then(Value::as_str),
            Some("token")
        );
    }

    #[test]
    fn the_last_resort_keeps_an_empty_result_array() {
        let value = serde_json::json!({"results": [1, 2, 3], "cost": {"credits": 1}});
        let fitted = minimal_envelope(&value, 64);
        assert!(fitted.get("results").and_then(Value::as_array).is_some());
        assert_eq!(fitted.get("truncated"), Some(&Value::Bool(true)));
    }

    #[test]
    fn an_oversized_research_answer_keeps_its_plan_and_verdict_and_drops_tail_sources() {
        let sources: Vec<Value> = (0..30)
            .map(|index| {
                serde_json::json!({
                    "id": format!("S{}", index + 1),
                    "url": format!("https://example.org/{index}"),
                    "passages": ["p".repeat(400), "q".repeat(400), "r".repeat(400)]
                })
            })
            .collect();
        let value = serde_json::json!({
            "question": "q",
            "plan": {"angles": [{"endpoint": "search"}]},
            "sources": sources,
            "assessment": {"verdict": "thin", "reasons": ["few hosts"]},
            "nextCalls": [],
            "cost": {"credits": 1}
        });
        let fitted = fit_to_budget(value, 8_000);
        let size = byte_len(&fitted).unwrap_or(usize::MAX);
        assert!(size <= 8_000, "{size} bytes: {fitted}");
        assert!(fitted.get("plan").is_some(), "{fitted}");
        assert_eq!(
            fitted
                .pointer("/assessment/verdict")
                .and_then(Value::as_str),
            Some("thin")
        );
        let kept = fitted
            .get("sources")
            .and_then(Value::as_array)
            .expect("sources");
        assert!(!kept.is_empty() && kept.len() < 30, "{}", kept.len());
        assert_eq!(
            kept.first().and_then(|source| source.get("id")),
            Some(&Value::String("S1".to_owned()))
        );
    }
}
