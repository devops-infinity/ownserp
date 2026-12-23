use ownserp_core::serde_json::{Map, Value};

use crate::output::{as_sentence, commands_in, counted, plural, shell_word};
use crate::ui::{Page, Problem, Row};

const WINDOWED: &[&str] = &[
    "search", "news", "images", "videos", "shopping", "scholar", "patents", "places", "maps",
];
const DETAIL_KEYS: &[&str] = &[
    "date",
    "source",
    "channel",
    "duration",
    "publicationInfo",
    "year",
    "assignee",
    "inventor",
    "publicationNumber",
    "publicationDate",
    "domain",
];
const ADDRESS_KEYS: &[&str] = &["link", "website", "url"];

/// Draws the result of one tool call as a page for a person.
pub(crate) fn draw(page: &mut Page, tool: &str, arguments: &Map<String, Value>, body: &Value) {
    match tool {
        "scrape" => draw_scrape(page, arguments, body),
        "research" => draw_research(page, body),
        "status" => draw_status(page, body),
        "usage" => draw_usage(page, body),
        "batch" => draw_batch(page, body),
        _ => draw_results(page, tool, arguments, body),
    }
    draw_problems(page, body);
    draw_messages(page, "Notes", entries_at(body, "notes"));
}

/// Draws what ownserp says about itself: the open problems in full, and one line for those that are over.
pub(crate) fn draw_problems(page: &mut Page, body: &Value) {
    let problems = entries_at(body, "problems");
    if problems.is_empty() {
        return;
    }
    page.heading("Problems of ownserp");
    let mut over_count = 0usize;
    for problem in problems {
        let level = text_at(problem, "level").unwrap_or_default();
        if problem.get("isOpen").and_then(Value::as_bool) == Some(false) && level != "recovered" {
            over_count = over_count.saturating_add(1);
            continue;
        }
        let part = |key: &str| text_at(problem, key).unwrap_or_default();
        indented(
            page,
            2,
            &as_sentence(&format!("{level}: {} ({})", part("message"), part("code"))),
        );
        for (label, key) in [("Effect", "effect"), ("Fix", "remedy")] {
            if let Some(words) = text_at(problem, key) {
                indented(page, 4, &as_sentence(&format!("{label}: {words}")));
            }
        }
    }
    if over_count > 0 {
        indented(
            page,
            2,
            &format!(
                "{} over; --json shows them.",
                counted(over_count, "problem is", "problems are")
            ),
        );
    }
}

/// The error body of a tool call as the shared error shape.
pub(crate) fn problem_of_body(body: &Value) -> Problem {
    let remedy = text_at(body, "remedy").unwrap_or_default();
    let mut commands = commands_in(&remedy);
    commands.extend(entries_at(body, "nextCalls").iter().map(command_of));
    commands.dedup();
    Problem {
        what: text_at(body, "message").unwrap_or_else(|| shown(body).unwrap_or_default()),
        causes: entries_at(body, "causes")
            .iter()
            .filter_map(shown)
            .collect(),
        fix: remedy,
        commands,
        code: text_at(body, "code").unwrap_or_default(),
        ..Problem::default()
    }
}

fn shown(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let words: Vec<String> = items.iter().filter_map(shown).collect();
            Some(words.join(", "))
        }
        other => Some(other.to_string()),
    }
    .filter(|text| !text.trim().is_empty())
}

fn text_at(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(shown)
}

fn entries_at<'a>(body: &'a Value, key: &str) -> &'a [Value] {
    body.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn number_at(body: &Value, pointer: &str) -> u64 {
    body.pointer(pointer).and_then(Value::as_u64).unwrap_or(0)
}

fn counted_or_no(count: usize, one: &str, many: &str) -> String {
    if count == 0 {
        format!("no {many}")
    } else {
        counted(count, one, many)
    }
}

fn capitalized(name: &str) -> String {
    let mut characters = name.chars();
    let first = characters.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(characters).collect()
}

fn dollars(usd: Option<f64>) -> String {
    usd.filter(|usd| *usd > 0.0)
        .map_or_else(String::new, |usd| format!(" (${usd:.4})"))
}

fn cost_text(body: &Value) -> String {
    if body.pointer("/cost/cacheHit").and_then(Value::as_bool) == Some(true) {
        return "0 credits, from memory".to_owned();
    }
    let usd = body.pointer("/cost/usd").and_then(Value::as_f64);
    let is_estimate = body.pointer("/cost/isEstimate").and_then(Value::as_bool) == Some(true);
    format!(
        "{}{}{}",
        if is_estimate { "an estimated " } else { "" },
        plural(number_at(body, "/cost/credits"), "credit"),
        dollars(usd)
    )
}

fn command_of(call: &Value) -> String {
    let tool = text_at(call, "tool").unwrap_or_default();
    match call.get("arguments") {
        Some(Value::Object(arguments)) if !arguments.is_empty() => format!(
            "ownserp {tool} --args {}",
            shell_word(&Value::Object(arguments.clone()).to_string())
        ),
        _ => format!("ownserp {tool}"),
    }
}

fn indented(page: &mut Page, indent: usize, words: &str) {
    page.table(indent, &[], &[vec![words.to_owned()]]);
}

fn draw_item(page: &mut Page, label: &str, title: &str, address: Option<&str>, details: &[String]) {
    page.blank();
    page.table(0, &[], &[vec![label.to_owned(), title.to_owned()]]);
    let indent = label.chars().count() + 2;
    if let Some(address) = address {
        page.command(indent, address);
    }
    for words in details {
        indented(page, indent, words);
    }
}

fn draw_messages(page: &mut Page, heading: &str, messages: &[Value]) {
    if messages.is_empty() {
        return;
    }
    page.heading(heading);
    for note in messages {
        let message = as_sentence(&text_at(note, "message").unwrap_or_default());
        indented(page, 2, &message);
        if let Some(step) = text_at(note, "nextStep") {
            page.table(4, &[], &[vec!["next:".to_owned(), as_sentence(&step)]]);
        }
    }
}

fn draw_results(page: &mut Page, tool: &str, arguments: &Map<String, Value>, body: &Value) {
    let results = entries_at(body, "results");
    page.sentence(&format!(
        "{tool}: {}, {}",
        counted_or_no(results.len(), "result", "results"),
        cost_text(body)
    ));
    if results.is_empty() {
        draw_widening(page, tool, arguments);
        return;
    }
    draw_answer(page, body);
    match table_of(tool) {
        Some(columns) => draw_table(page, columns, results),
        None => {
            for (index, result) in results.iter().enumerate() {
                draw_web_result(page, &format!("{}.", index + 1), result);
            }
        }
    }
    draw_more(page, body);
}

fn draw_widening(page: &mut Page, tool: &str, arguments: &Map<String, Value>) {
    let query = arguments.get("q").and_then(Value::as_str);
    let is_widest = arguments.get("tbs").and_then(Value::as_str) == Some("all");
    if let Some(query) = query
        && WINDOWED.contains(&tool)
        && !is_widest
    {
        page.blank();
        page.sentence("Search again over all time:");
        page.command(
            2,
            &format!("ownserp {tool} {} --tbs all", shell_word(query)),
        );
    }
}

fn address_of(result: &Value) -> Option<String> {
    ADDRESS_KEYS.iter().find_map(|key| text_at(result, key))
}

fn draw_web_result(page: &mut Page, label: &str, result: &Value) {
    let title = text_at(result, "title").unwrap_or_else(|| "no title".to_owned());
    let facts: Vec<String> = DETAIL_KEYS
        .iter()
        .filter_map(|key| text_at(result, key))
        .collect();
    let mut details = Vec::new();
    if !facts.is_empty() {
        details.push(facts.join(", "));
    }
    details.extend(text_at(result, "citedBy").map(|count| format!("cited by {count}")));
    details.extend(text_at(result, "imageUrl").map(|image| format!("image: {image}")));
    details.extend(text_at(result, "pdfUrl").map(|file| format!("PDF: {file}")));
    details.extend(text_at(result, "snippet"));
    draw_item(page, label, &title, address_of(result).as_deref(), &details);
}

fn draw_answer(page: &mut Page, body: &Value) {
    if let Some(answer) = body.get("answerBox") {
        page.heading("Answer");
        for key in ["title", "answer", "snippet", "list"] {
            if let Some(words) = text_at(answer, key) {
                indented(page, 2, &words);
            }
        }
        if let Some(link) = text_at(answer, "link") {
            page.command(2, &link);
        }
    }
    if let Some(graph) = body.get("knowledgeGraph") {
        let rows: Vec<Row> = [
            ("Name", "title"),
            ("Type", "type"),
            ("About", "description"),
            ("Website", "website"),
        ]
        .into_iter()
        .filter_map(|(label, key)| text_at(graph, key).map(|words| Row::new(label, &words)))
        .collect();
        if !rows.is_empty() {
            page.record(&[("Knowledge panel", rows)]);
        }
    }
}

fn draw_more(page: &mut Page, body: &Value) {
    let questions: Vec<String> = entries_at(body, "peopleAlsoAsk")
        .iter()
        .filter_map(|question| text_at(question, "question"))
        .collect();
    let related: Vec<String> = entries_at(body, "relatedSearches")
        .iter()
        .filter_map(shown)
        .collect();
    for (heading, lines) in [
        ("People also ask", questions),
        ("Related searches", related),
    ] {
        if !lines.is_empty() {
            page.heading(heading);
            for line in lines {
                indented(page, 2, &line);
            }
        }
    }
    if let Some(token) = text_at(body, "nextPageToken") {
        page.blank();
        page.sentence("Next page, with the same command and this flag:");
        page.command(2, &format!("--next-page-token {}", shell_word(&token)));
    }
}

type Column = (&'static str, &'static str);

const PLACE_COLUMNS: &[Column] = &[
    ("Name", "title"),
    ("Rating", "rating"),
    ("Ratings", "ratingCount"),
    ("Category", "category"),
    ("Phone", "phone"),
    ("Website", "website"),
    ("Place id", "placeId"),
    ("Address", "address"),
];
const SHOPPING_COLUMNS: &[Column] = &[
    ("Product", "title"),
    ("Price", "price"),
    ("Shop", "source"),
    ("Delivery", "delivery"),
    ("Rating", "rating"),
    ("Address", "link"),
];
const REVIEW_COLUMNS: &[Column] = &[
    ("Rating", "rating"),
    ("Date", "date"),
    ("Author", "author"),
    ("Review", "snippet"),
];
const LOCATION_COLUMNS: &[Column] = &[
    ("Country", "countryCode"),
    ("Type", "targetType"),
    ("Location", "canonicalName"),
];
const SUGGESTION_COLUMNS: &[Column] = &[("Suggestion", "value")];
const LINK_COLUMNS: &[Column] = &[("Redirect", "link"), ("Target", "resolved")];

fn table_of(tool: &str) -> Option<&'static [Column]> {
    match tool {
        "places" | "maps" => Some(PLACE_COLUMNS),
        "shopping" => Some(SHOPPING_COLUMNS),
        "reviews" => Some(REVIEW_COLUMNS),
        "locations" => Some(LOCATION_COLUMNS),
        "autocomplete" => Some(SUGGESTION_COLUMNS),
        "resolve" => Some(LINK_COLUMNS),
        _ => None,
    }
}

fn draw_table(page: &mut Page, columns: &[Column], results: &[Value]) {
    let filled: Vec<&Column> = columns
        .iter()
        .filter(|(_, key)| results.iter().any(|result| text_at(result, key).is_some()))
        .collect();
    let header: Vec<&str> = filled.iter().map(|(label, _)| *label).collect();
    let rows: Vec<Vec<String>> = results
        .iter()
        .map(|result| {
            filled
                .iter()
                .map(|(_, key)| text_at(result, key).unwrap_or_else(|| "none".to_owned()))
                .collect()
        })
        .collect();
    page.blank();
    page.table(0, &header, &rows);
}

fn draw_batch(page: &mut Page, body: &Value) {
    let entries = entries_at(body, "entries");
    let failed = entries.iter().filter(|entry| is_failed(entry)).count();
    page.sentence(&format!(
        "batch: {}, {} failed, {}",
        counted_or_no(entries.len(), "query", "queries"),
        failed,
        cost_text(body)
    ));
    for entry in entries {
        let query = text_at(entry, "query").unwrap_or_else(|| "a query without words".to_owned());
        let results = entries_at(entry, "results");
        page.heading(&query);
        if entry.get("cacheHit").and_then(Value::as_bool) == Some(true) {
            indented(page, 2, "0 credits, from memory");
        }
        if let Some(error) = text_at(entry, "error") {
            page.table(2, &[], &[vec!["failed:".to_owned(), error]]);
        } else if results.is_empty() {
            indented(page, 2, "no results");
        }
        for (index, result) in results.iter().enumerate() {
            draw_web_result(page, &format!("{}.", index + 1), result);
        }
    }
}

fn is_failed(entry: &Value) -> bool {
    entry.get("error").is_some_and(|error| !error.is_null())
}

/// Whether a batch answer holds queries and every one of them failed.
pub(crate) fn every_query_failed(body: &Value) -> bool {
    let entries = entries_at(body, "entries");
    !entries.is_empty() && entries.iter().all(is_failed)
}

fn draw_scrape(page: &mut Page, arguments: &Map<String, Value>, body: &Value) {
    let address = arguments.get("url").and_then(Value::as_str);
    let mut rows = Vec::new();
    rows.extend(text_at(body, "title").map(|title| Row::new("Title", &title)));
    rows.extend(address.map(|address| Row::exact("Address", address)));
    let metadata = body.get("metadata").unwrap_or(&Value::Null);
    for (label, key) in [
        ("Site", "siteName"),
        ("Authors", "authors"),
        ("Published", "published"),
        ("Modified", "modified"),
        ("Language", "language"),
    ] {
        rows.extend(text_at(metadata, key).map(|words| Row::new(label, &words)));
    }
    rows.push(Row::new("Cost", &cost_text(body)));
    page.record(&[("", rows)]);
    page.blank();
    match text_at(body, "markdown").or_else(|| text_at(body, "text")) {
        Some(text) => draw_text(page, &text),
        None => page.sentence("The page gave no text to read."),
    }
    for (heading, key) in [
        ("Images", "images"),
        ("Links", "links"),
        ("Videos", "videos"),
    ] {
        let listed = entries_at(body, key);
        if !listed.is_empty() {
            page.heading(heading);
            for line in listed.iter().filter_map(shown) {
                page.command(2, &line);
            }
        }
    }
    if let (Some(offset), Some(address)) = (text_at(body, "nextOffset"), address) {
        page.blank();
        page.sentence("Read on:");
        page.command(
            2,
            &format!("ownserp scrape {} --offset {offset}", shell_word(address)),
        );
    }
}

fn draw_text(page: &mut Page, text: &str) {
    let mut is_code = false;
    for line in text.lines() {
        let is_fence = line.trim_start().starts_with("```");
        if line.trim().is_empty() {
            page.blank();
        } else if is_code || is_fence || line.starts_with([' ', '\t', '|']) {
            page.command(0, line);
        } else {
            page.sentence(line);
        }
        is_code ^= is_fence;
    }
}

fn draw_research(page: &mut Page, body: &Value) {
    let sources = entries_at(body, "sources");
    if body.get("isPlanOnly").and_then(Value::as_bool) == Some(true) {
        page.sentence("research: a plan only, nothing was spent");
    } else {
        let verdict = body.pointer("/assessment/verdict").and_then(shown);
        page.sentence(&format!(
            "research: {} evidence, {}, {}",
            verdict.as_deref().unwrap_or("unrated"),
            counted_or_no(sources.len(), "source", "sources"),
            cost_text(body)
        ));
    }
    let question = text_at(body, "question").unwrap_or_default();
    page.change("", vec![Row::new("Question", &question)]);
    let reasons = body.get("assessment").unwrap_or(&Value::Null);
    for reason in entries_at(reasons, "reasons").iter().filter_map(shown) {
        indented(page, 2, &as_sentence(&reason));
    }
    draw_plan(page, body);
    for source in sources {
        draw_source(page, source);
    }
    draw_coverage(page, body);
    draw_next_calls(page, body);
}

fn draw_plan(page: &mut Page, body: &Value) {
    let Some(plan) = body.get("plan") else {
        return;
    };
    let angles: Vec<String> = entries_at(plan, "angles")
        .iter()
        .filter_map(|angle| text_at(angle, "endpoint"))
        .collect();
    let mut rows = vec![Row::new("Searches", &angles.join(", "))];
    for (label, key) in [
        ("Effort", "effort"),
        ("Page reads", "maxPages"),
        ("Usual credits", "usualCredits"),
        ("Reserved credits", "reservedCredits"),
    ] {
        rows.extend(text_at(plan, key).map(|words| Row::new(label, &words)));
    }
    page.record(&[("Plan", rows)]);
}

fn draw_source(page: &mut Page, source: &Value) {
    let label = text_at(source, "id").unwrap_or_default();
    let title = text_at(source, "title").unwrap_or_else(|| "no title".to_owned());
    let state = match source.get("page").and_then(Value::as_str) {
        Some("read") => "page read",
        Some("failed") => "page could not be read",
        _ => "page not read",
    };
    let mut facts = vec![state.to_owned()];
    facts.extend(text_at(source, "endpoint").map(|angle| format!("found by {angle}")));
    facts.extend(text_at(source, "publishedAt").or_else(|| text_at(source, "date")));
    facts.extend(text_at(source, "mirrorOf").map(|other| format!("same text as {other}")));
    let mut details = vec![facts.join(", ")];
    let passages = entries_at(source, "passages");
    details.extend(passages.iter().filter_map(shown));
    if passages.is_empty() {
        details.extend(text_at(source, "snippet"));
    }
    let address = text_at(source, "url");
    draw_item(page, &label, &title, address.as_deref(), &details);
}

fn draw_coverage(page: &mut Page, body: &Value) {
    let Some(coverage) = body.get("coverage") else {
        return;
    };
    let rows: Vec<Row> = [
        ("Searches answered", "anglesAnswered"),
        ("Searches failed", "anglesFailed"),
        ("Results seen", "resultsSeen"),
        ("Sources kept", "keptSources"),
        ("Hosts", "hosts"),
        ("Independent origins", "independentOrigins"),
        ("Pages read", "pagesRead"),
        ("Pages failed", "pagesFailed"),
        ("Newest date", "newestDate"),
    ]
    .into_iter()
    .filter_map(|(label, key)| text_at(coverage, key).map(|words| Row::new(label, &words)))
    .collect();
    page.record(&[("Coverage", rows)]);
}

fn draw_next_calls(page: &mut Page, body: &Value) {
    let calls = entries_at(body, "nextCalls");
    if calls.is_empty() {
        return;
    }
    page.heading("Next");
    for call in calls {
        if let Some(reason) = text_at(call, "reason") {
            indented(page, 2, &as_sentence(&reason));
        }
        page.command(4, &command_of(call));
    }
}

fn draw_status(page: &mut Page, body: &Value) {
    let mut rows = vec![Row::new(
        "Serper API",
        &text_at(body, "status").unwrap_or_else(|| "unknown".to_owned()),
    )];
    match body.get("info") {
        Some(Value::Object(info)) => rows.extend(info.iter().filter_map(|(name, value)| {
            shown(value).map(|words| Row::new(&capitalized(name), &words))
        })),
        Some(info) => rows.extend(shown(info).map(|words| Row::new("Details", &words))),
        None => {}
    }
    rows.push(Row::new("Cost", &cost_text(body)));
    page.record(&[("", rows)]);
}

fn number_row(entry: &Value) -> Row {
    let part = |key: &str| text_at(entry, key).unwrap_or_default();
    let used = text_at(entry, "used").unwrap_or_else(|| "unknown".to_owned());
    Row::new(
        &part("name"),
        &format!("{}, used {used} ({})", part("number"), part("counts")),
    )
}

fn draw_usage(page: &mut Page, body: &Value) {
    let count = |key: &str| text_at(body, key).unwrap_or_else(|| "0".to_owned());
    let spent = format!(
        "{}{}",
        plural(number_at(body, "/credits"), "credit"),
        dollars(body.get("usd").and_then(Value::as_f64))
    );
    let mut money = vec![Row::new("Spent", &spent)];
    money.extend(entries_at(body, "referenceNumbers").iter().map(number_row));
    money.extend(text_at(body, "liveBalance").map(|left| Row::new("Account balance", &left)));
    money.extend(
        text_at(body, "liveBalanceError").map(|reason| Row::new("Account balance", &reason)),
    );
    let calls = vec![
        Row::new("Calls", &count("calls")),
        Row::new("Failed", &count("errorCount")),
        Row::new("From memory", &count("cacheHits")),
        Row::new("Tokens", &count("tokens")),
        Row::new("Tokens saved", &count("tokensSaved")),
    ];
    let mut sections = vec![("Credits", money), ("Calls", calls)];
    if let Some(ledger) = body.get("ledger") {
        let is_healthy = ledger.get("healthy").and_then(Value::as_bool) == Some(true);
        let mut rows = vec![Row::new(
            "State",
            if is_healthy {
                "healthy"
            } else {
                "rows could not be written"
            },
        )];
        for (label, key) in [("Rows waiting", "queued"), ("Rows lost", "lost")] {
            rows.extend(text_at(ledger, key).map(|words| Row::new(label, &words)));
        }
        sections.push(("Ledger", rows));
    }
    page.record(&sections);
    let tools: Vec<Vec<String>> = entries_at(body, "perTool")
        .iter()
        .map(|tool| {
            ["tool", "calls", "credits", "tokens", "cacheHits"]
                .iter()
                .map(|key| text_at(tool, key).unwrap_or_default())
                .collect()
        })
        .collect();
    if !tools.is_empty() {
        page.heading("Tools");
        page.table(
            2,
            &["Tool", "Calls", "Credits", "Tokens", "From memory"],
            &tools,
        );
    }
}

#[cfg(test)]
mod tests {
    use ownserp_core::serde_json::json;

    use super::*;
    use crate::output::fixtures::{at_both_widths, drawn};

    fn arguments(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn both(tool: &str, given: Value, body: &Value) -> String {
        let given = arguments(given);
        at_both_widths(|page| draw(page, tool, &given, body))
    }

    fn web_answer() -> Value {
        json!({
            "results": [
                {
                    "title": "Tokio select",
                    "link": "https://docs.rs/tokio/latest/tokio/macro.select.html",
                    "snippet": "Waits on multiple concurrent branches, returning when the first branch completes and cancelling the remaining branches.",
                    "date": "2026-11-02",
                    "position": 1
                },
                {"title": "Select in Rust", "link": "https://example.org/select", "position": 2}
            ],
            "answerBox": {"title": "select!", "answer": "A macro of the tokio crate.", "link": "https://docs.rs/tokio"},
            "peopleAlsoAsk": [{"question": "Is select fair?"}],
            "relatedSearches": ["tokio join"],
            "cost": {"credits": 1, "usd": 0.001, "sessionCredits": 8},
            "truncated": false,
            "notes": [{"code": "next_page", "message": "more results follow", "nextStep": "pass page 2"}]
        })
    }

    #[test]
    fn a_web_search_is_a_numbered_list_with_each_address_alone() {
        let shown = both("search", json!({"q": "tokio select"}), &web_answer());
        assert!(
            shown
                .lines()
                .any(|line| line.trim() == "https://docs.rs/tokio/latest/tokio/macro.select.html"),
            "{shown}"
        );
        insta::assert_snapshot!("search", shown);
    }

    #[test]
    fn an_empty_search_names_the_command_that_widens_it() {
        let empty = json!({"results": [], "cost": {"credits": 1}, "notes": []});
        let shown = both("search", json!({"q": "no such thing"}), &empty);
        assert!(
            shown.contains("  ownserp search 'no such thing' --tbs all\n"),
            "{shown}"
        );
        let widest = both("search", json!({"q": "x", "tbs": "all"}), &empty);
        assert!(!widest.contains("ownserp search"), "{widest}");
        insta::assert_snapshot!("search-empty", shown);
    }

    #[test]
    fn places_shopping_reviews_locations_and_suggestions_are_lists() {
        let cost = json!({"credits": 1});
        let place = json!({"results": [{"title": "North End Coffee", "rating": 4.5, "ratingCount": 120, "category": "Coffee shop", "phone": "+880 1700 000000", "placeId": "ChIJN1t_tDeuEmsRUsoyG83frY4", "address": "House 1, Road 2, Dhaka"}], "cost": cost});
        let shop = json!({"results": [{"title": "Headphones", "price": "$99.00", "source": "Shop", "link": "https://shop.example/1"}], "cost": cost});
        let review = json!({"results": [{"rating": 5, "date": "a week ago", "author": "Sam", "snippet": "Good coffee and quiet rooms."}], "nextPageToken": "abc", "cost": cost});
        let location = json!({"results": [{"canonicalName": "Dhaka,Dhaka Division,Bangladesh", "countryCode": "BD", "targetType": "City"}], "cost": {"credits": 0}});
        let suggestion = json!({"results": [{"value": "how to tie a tie"}, {"value": "how to boil eggs"}], "cost": cost});
        let link = json!({"results": [{"link": "https://www.google.com/goto?url=a", "resolved": "https://example.org/"}], "cost": {"credits": 0}});
        let shown: Vec<String> = [
            ("places", place),
            ("shopping", shop),
            ("reviews", review),
            ("locations", location),
            ("autocomplete", suggestion),
            ("resolve", link),
        ]
        .iter()
        .map(|(tool, body)| both(tool, json!({}), body))
        .collect();
        insta::assert_snapshot!("lists", shown.join("\n"));
    }

    #[test]
    fn a_page_read_shows_a_record_the_text_and_the_way_to_read_on() {
        let body = json!({
            "title": "Release notes",
            "markdown": "# Release notes\n\nThe scheduler now wakes one worker at a time, which saves power on small machines.\n\n```\nlet x = 1;\n```\n",
            "metadata": {"siteName": "Example", "published": "2026-11-02", "language": "en"},
            "nextOffset": 20000,
            "cost": {"credits": 2, "usd": 0.002},
            "notes": []
        });
        let shown = both("scrape", json!({"url": "https://example.org/notes"}), &body);
        assert!(
            shown.contains("  ownserp scrape https://example.org/notes --offset 20000\n"),
            "{shown}"
        );
        assert!(shown.contains("let x = 1;\n"), "{shown}");
        insta::assert_snapshot!("scrape", shown);
    }

    #[test]
    fn a_research_run_shows_the_verdict_the_sources_the_coverage_and_the_next_command() {
        let body = json!({
            "question": "what changed in HTTP/3",
            "isPlanOnly": false,
            "plan": {"effort": "quick", "angles": [{"endpoint": "search", "reason": "web"}], "resultsPerAngle": 10, "maxPages": 3, "maxSources": 15, "usualCredits": 7, "reservedCredits": 31},
            "sources": [
                {"id": "S1", "url": "https://www.rfc-editor.org/rfc/rfc9114", "title": "HTTP/3", "endpoint": "search", "publishedAt": "2022-06-06", "page": "read", "passages": ["HTTP/3 maps HTTP semantics over QUIC."]},
                {"id": "S2", "url": "https://example.org/http3", "title": "HTTP/3 explained", "endpoint": "search", "snippet": "A short guide.", "page": "notRead"}
            ],
            "coverage": {"anglesPlanned": 1, "anglesAnswered": 1, "anglesFailed": 0, "resultsSeen": 10, "keptSources": 2, "hosts": 2, "independentOrigins": 2, "pagesRead": 1, "pagesFailed": 0},
            "assessment": {"verdict": "thin", "reasons": ["only one page was read"]},
            "nextCalls": [{"tool": "scrape", "arguments": {"url": "https://example.org/http3"}, "reason": "reads the second source"}],
            "cost": {"credits": 3}
        });
        let shown = both("research", json!({}), &body);
        assert!(
            shown.contains("    ownserp scrape --args '{\"url\":\"https://example.org/http3\"}'\n"),
            "{shown}"
        );
        insta::assert_snapshot!("research", shown);
    }

    #[test]
    fn usage_and_status_are_records_and_a_batch_shows_each_query() {
        let usage = json!({
            "version": "0.0.0", "calls": 12, "errorCount": 1, "credits": 14, "usd": 0.014, "tokens": 5200,
            "tokensSaved": 900, "cacheHits": 2,
            "perTool": [{"tool": "search", "calls": 10, "credits": 10, "tokens": 4000, "cacheHits": 2}],
            "budgetCredits": 100, "budgetRemaining": 86,
            "referenceNumbers": [{"name": "session_budget_credits", "number": 100, "used": 14, "counts": "credits all callers spent in this ledger chain"}],
            "ledger": {"healthy": true, "queued": 0, "lost": 0, "lostCredits": 0, "creditsStale": false},
            "problems": [{
                "code": "api_key.refused", "level": "failed", "area": "API key", "isOpen": true, "count": 1,
                "firstAt": "2026-12-23T07:00:00Z", "lastAt": "2026-12-23T07:00:00Z", "whoCanFix": "operator", "version": "7.0.1",
                "message": "the Serper API key fails: Serper refused it with status 401",
                "effect": "every paid call fails, and nothing is billed",
                "remedy": "store a valid key with ownserp config set-api-key; the next call uses it"
            }]
        });
        let status = json!({"status": "ok", "info": {"region": "us"}, "cost": {"credits": 0}});
        let batch = json!({
            "entries": [
                {"query": "apple inc", "results": [{"title": "Apple", "link": "https://www.apple.com/"}]},
                {"query": "microsoft", "results": [], "error": "Serper answered 502 for this query"}
            ],
            "cost": {"credits": 2}
        });
        let shown = [("usage", usage), ("status", status), ("batch", batch)]
            .iter()
            .map(|(tool, body)| both(tool, json!({}), body))
            .collect::<Vec<_>>()
            .join("\n");
        insta::assert_snapshot!("records", shown);
    }

    #[test]
    fn a_batch_counts_as_failed_only_when_every_query_failed() {
        let failed = json!({"query": "a", "results": [], "error": "boom"});
        let answered = json!({"query": "b", "results": []});
        assert!(every_query_failed(&json!({"entries": [failed, failed]})));
        assert!(!every_query_failed(&json!({"entries": [failed, answered]})));
        assert!(!every_query_failed(&json!({"entries": []})));
        assert!(!every_query_failed(&json!({"results": []})));
    }

    #[test]
    fn an_error_body_becomes_the_shared_error_shape() {
        let body = json!({
            "code": "ownserp.upstream_failed",
            "message": "could not reach Serper",
            "remedy": "Check network reachability, then retry.",
            "causes": ["connection refused"],
            "isRetryable": true,
            "mayBeBilled": false,
            "nextCalls": [{"tool": "status", "arguments": {}, "reason": "free"}]
        });
        assert_eq!(
            drawn(None, |page| page.error(&problem_of_body(&body))),
            "error: could not reach Serper\n  cause: connection refused\n  fix: Check network reachability, then retry.\n    ownserp status\n  code: ownserp.upstream_failed\n"
        );
    }

    #[test]
    fn text_from_a_page_cannot_color_or_move_the_output() {
        let body = json!({
            "results": [{"title": "a\u{1b}[31mb", "link": "https://example.org/\u{202e}", "snippet": "one\u{7}two"}],
            "cost": {"credits": 1}
        });
        let mut page = Page::new(None);
        draw(&mut page, "search", &Map::new(), &body);
        let text = page.finish();
        assert!(
            !text.contains("[31m") && !text.contains('\u{202e}'),
            "{text}"
        );
    }
}
