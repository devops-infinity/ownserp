use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::ToolContext;
use crate::config::Overrides;
use crate::config::test_support::settings_in;
use crate::scratch_dir::ScratchDir;
use crate::work_states::recorded_problems;

struct Asked {
    context: ToolContext,
    _scratch: ScratchDir,
}

impl Asked {
    fn at(label: &str, server: &MockServer) -> Self {
        let scratch = ScratchDir::new(label);
        let settings = settings_in(&scratch, &[("SERPER_API_KEY", "test-key")], |overrides| {
            Overrides {
                cache_ttl_secs: Some(3_600),
                ..overrides
            }
        });
        Self {
            context: ToolContext::with_base_url(settings, &server.uri()).expect("context"),
            _scratch: scratch,
        }
    }

    async fn call(&self, tool: &str, arguments: Value) -> (Value, String) {
        let answer = super::call(
            &self.context,
            tool,
            arguments.as_object(),
            &CancellationToken::new(),
        )
        .await;
        assert_ne!(answer.is_error, Some(true), "{answer:?}");
        let text = answer
            .content
            .first()
            .and_then(|block| block.as_text())
            .map(|block| block.text.clone())
            .expect("a text");
        (answer.structured_content.expect("a body"), text)
    }

    fn open_problems(&self) -> Vec<(String, Option<String>)> {
        recorded_problems(self.context.settings.ledger_dir())
            .into_iter()
            .filter(|problem| problem.is_open)
            .map(|problem| (problem.code, problem.place))
            .collect()
    }
}

async fn answering(route: &str, body: Value) -> MockServer {
    let server = MockServer::start().await;
    answer_with(&server, route, body).await;
    server
}

async fn answer_with(server: &MockServer, route: &str, body: Value) {
    Mock::given(method("POST"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

fn note<'a>(body: &'a Value, code: &str) -> &'a str {
    body["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|note| note["code"] == code)
        .and_then(|note| note["message"].as_str())
        .unwrap_or_else(|| panic!("no note {code}: {body}"))
}

fn has_note(body: &Value, code: &str) -> bool {
    body["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|note| note["code"] == code)
}

#[tokio::test]
async fn an_answer_without_its_list_never_reads_as_no_results_and_is_kept_as_a_problem() {
    let server = answering("/news", json!({"stories": [{"title": "t"}], "credits": 1})).await;
    let asked = Asked::at("told-form", &server);
    let (body, text) = asked.call("news", json!({"q": "tides"})).await;
    assert!(
        note(&body, "unknown_form").contains("has no news"),
        "{body}"
    );
    assert!(note(&body, "unknown_form").contains("stories"), "{body}");
    assert!(!has_note(&body, "no_results"), "{body}");
    assert!(text.starts_with("the answer could not be read"), "{text}");
    assert_eq!(
        asked.open_problems(),
        [("serper.unknown_form".to_owned(), Some("/news".to_owned()))]
    );
    server.reset().await;
    answer_with(
        &server,
        "/news",
        json!({"news": [{"title": "t", "link": "https://example.com/"}], "credits": 1}),
    )
    .await;
    let (body, _) = asked.call("news", json!({"q": "tides"})).await;
    assert!(!has_note(&body, "unknown_form"), "{body}");
    assert!(asked.open_problems().is_empty());
}

#[tokio::test]
async fn a_message_in_place_of_results_is_told_to_the_caller_and_kept_out_of_the_record() {
    let server = answering("/search", json!({"message": "No index for tides"})).await;
    let asked = Asked::at("told-message", &server);
    let (body, _) = asked.call("search", json!({"q": "tides"})).await;
    assert!(
        note(&body, "unknown_form").contains("No index for tides"),
        "{body}"
    );
    let kept = recorded_problems(asked.context.settings.ledger_dir());
    assert!(!kept[0].message.contains("No index"), "{kept:?}");
}

#[tokio::test]
async fn an_empty_list_is_still_no_results() {
    let server = answering("/search", json!({"organic": [], "credits": 1})).await;
    let asked = Asked::at("told-empty", &server);
    let (body, _) = asked.call("search", json!({"q": "tides"})).await;
    assert!(has_note(&body, "no_results") && !has_note(&body, "unknown_form"));
    assert!(asked.open_problems().is_empty());
}

#[tokio::test]
async fn a_search_tells_incomplete_rows_other_words_the_window_and_an_estimated_cost() {
    let server = answering(
        "/search",
        json!({
            "organic": [
                {"title": "Tides", "link": "https://example.com/a"},
                {"heading": "renamed", "link": "https://example.com/b"},
            ],
            "searchInformation": {"showingResultsFor": "tide tables"},
        }),
    )
    .await;
    let asked = Asked::at("told-search", &server);
    let (body, text) = asked
        .call("search", json!({"q": "tyde tabels", "fields": "minimal"}))
        .await;
    assert!(note(&body, "rows_incomplete").starts_with("1 of 2 rows"));
    assert!(note(&body, "query_rewritten").contains("tide tables"));
    assert!(note(&body, "cost_estimated").contains("1 credit is an estimate"));
    assert_eq!(body["cost"]["isEstimate"], true);
    assert!(text.contains("estimated cost: 1 credit"), "{text}");
    assert!(
        text.ends_with("pass resultText full to get them as text."),
        "{text}"
    );
    let (again, text) = asked
        .call("search", json!({"q": "tyde tabels", "fields": "minimal"}))
        .await;
    assert_eq!(again["cost"]["credits"], 0);
    assert!(again["cost"]["isEstimate"].is_null(), "{again}");
    assert!(text.contains("from the cache, 0 seconds old"), "{text}");
}

#[tokio::test]
async fn undated_results_under_a_date_limit_are_named() {
    let server = answering(
        "/search",
        json!({"organic": [{"title": "Tides", "link": "https://example.com/a"}], "credits": 1}),
    )
    .await;
    let asked = Asked::at("told-dates", &server);
    let (body, _) = asked
        .call(
            "search",
            json!({"q": "tides", "publishedAfter": "2026-01-01"}),
        )
        .await;
    assert!(note(&body, "dates_unchecked").starts_with("1 result has no date"));
    assert!(!has_note(&body, "date_filtered"), "{body}");
}

#[tokio::test]
async fn a_bot_check_an_end_of_page_and_a_second_paid_read_are_each_told() {
    let server = answering(
        "/",
        json!({"text": "Verify you are human to go on.", "markdown": "Verify you are human to go on."}),
    )
    .await;
    let asked = Asked::at("told-scrape", &server);
    let url = "https://example.com/a";
    let (body, text) = asked.call("scrape", json!({"url": url})).await;
    assert!(
        note(&body, "page_blocked").contains("a bot check"),
        "{body}"
    );
    assert!(note(&body, "cost_estimated").contains("10 credits is an estimate"));
    assert!(text.contains("estimated cost: 10 credits"), "{text}");
    let fresh = Asked::at("told-offset", &server);
    let (body, _) = fresh
        .call("scrape", json!({"url": url, "offset": 500}))
        .await;
    assert!(
        note(&body, "offset_past_end").contains("30 characters"),
        "{body}"
    );
    assert!(has_note(&body, "page_read_again"), "{body}");
    assert!(!has_note(&body, "page_empty"), "{body}");
}

#[tokio::test]
async fn a_batch_names_a_guessed_place_an_unknown_form_and_an_unresolved_link() {
    let server = answering(
        "/search",
        json!([
            {"organic": [{"title": "t", "link": "https://www.google.com/goto?url=x"}], "credits": 1},
            {"searchParameters": {"q": "b"}, "results": [], "credits": 1},
        ]),
    )
    .await;
    let asked = Asked::at("told-batch", &server);
    let (body, _) = asked
        .call(
            "batch",
            json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b"}]}),
        )
        .await;
    assert!(
        note(&body, "query_guessed").starts_with("entry 1 "),
        "{body}"
    );
    assert!(has_note(&body, "links_unresolved"), "{body}");
    assert!(
        body["entries"][1]["error"]
            .as_str()
            .is_some_and(|error| error.contains("not an empty result")),
        "{body}"
    );
    assert!(body["cost"]["isEstimate"].is_null(), "{body}");
}

#[tokio::test]
async fn a_link_that_stays_a_redirect_and_a_place_without_a_match_are_told() {
    let redirect = "https://www.google.com/goto?url=x";
    let server = answering(
        "/resolve",
        json!({"organic": [{"link": redirect}], "retryAfter": 7}),
    )
    .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    let asked = Asked::at("told-resolve", &server);
    let (body, text) = asked.call("resolve", json!({"links": [redirect]})).await;
    assert!(
        note(&body, "links_unresolved").starts_with("1 of 1 links"),
        "{body}"
    );
    assert!(text.contains("after 7 seconds"), "{text}");
    let (body, _) = asked.call("locations", json!({"q": "Atlantis"})).await;
    assert!(note(&body, "no_results").contains("no location"), "{body}");
}

fn page_of(request: &Request) -> ResponseTemplate {
    let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
    let url = body["url"].as_str().unwrap_or_default();
    let page = if url.contains("blocked") {
        "Just a moment... Checking your browser before accessing the site.".to_owned()
    } else if url.contains("empty") {
        String::new()
    } else if url.contains("long") {
        format!("Ocean tides follow the moon at {url}. ").repeat(1_200)
    } else {
        format!("Ocean tides follow the moon and the sun, as {url} explains in detail.")
    };
    ResponseTemplate::new(200).set_body_json(json!({"markdown": page, "text": page, "credits": 2}))
}

#[tokio::test]
async fn research_passes_on_what_its_searches_say_and_counts_no_refused_or_empty_page_as_read() {
    let row = |name: &str| json!({"title": "Ocean tides", "link": format!("https://{name}.example/tides"), "snippet": "ocean tides"});
    let server = answering(
        "/search",
        json!({
            "organic": [row("blocked"), row("empty"), row("long")],
            "searchInformation": {"showingResultsFor": "ocean tides"},
            "credits": 1,
        }),
    )
    .await;
    answer_with(&server, "/news", json!({"news": [], "credits": 1})).await;
    Mock::given(method("POST"))
        .respond_with(page_of)
        .mount(&server)
        .await;
    let asked = Asked::at("told-research", &server);
    let (body, _) = asked
        .call(
            "research",
            json!({"question": "how do ocean tides work", "angles": ["search", "news"], "maxPages": 3}),
        )
        .await;
    assert_eq!(body["coverage"]["pagesRead"], 1, "{body}");
    assert_eq!(body["coverage"]["pagesFailed"], 2, "{body}");
    assert_ne!(body["assessment"]["verdict"], "sufficient", "{body}");
    let failed = note(&body, "read_failed");
    assert!(
        failed.contains("S1 (this looks like a bot check")
            && failed.contains("S2 (the page gave no"),
        "{failed}"
    );
    assert!(note(&body, "angle_empty").contains("news"), "{body}");
    assert!(note(&body, "source_cut").contains("S3"), "{body}");
    let messages: Vec<&str> = body["notes"]
        .as_array()
        .expect("notes")
        .iter()
        .filter(|note| note["code"] == "angle_note")
        .filter_map(|note| note["message"].as_str())
        .collect();
    assert!(
        messages
            .iter()
            .any(|message| message.starts_with("search: Google searched for \"ocean tides\"")),
        "{messages:?}"
    );
}

#[tokio::test]
async fn a_research_angle_with_an_unknown_answer_counts_as_failed() {
    let server = answering("/search", json!({"hits": [], "credits": 1})).await;
    let asked = Asked::at("told-angle", &server);
    let (body, _) = asked
        .call(
            "research",
            json!({"question": "how do ocean tides work", "angles": ["search"], "maxPages": 0}),
        )
        .await;
    assert_eq!(body["coverage"]["anglesFailed"], 1, "{body}");
    assert_eq!(body["coverage"]["anglesAnswered"], 0, "{body}");
    assert!(
        note(&body, "angle_failed").contains("unknown form"),
        "{body}"
    );
}
