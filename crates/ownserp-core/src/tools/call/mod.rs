mod account;
mod arguments;
mod batch;
mod conditions;
mod links;
mod pages;
mod passed_numbers;
mod record;
mod research;
mod research_notes;
mod search;
mod search_shaping;
#[cfg(test)]
mod told_tests;

use std::sync::Arc;
use std::time::Instant;

use rmcp::model::CallToolResult;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::cache::{ResponseCache, SCRAPE_CACHE_MAX_BYTES, SCRAPE_CACHE_TTL_SECS};
use crate::client::SerperClient;
use crate::config::Settings;
use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::hash_key::LiveHashKey;
use crate::ledger::Ledger;
use crate::text;
use crate::tools::args::{
    AutocompleteArgs, BatchArgs, LensArgs, LocationsArgs, PlainSearchArgs, ResearchArgs,
    ResolveArgs, ReviewsArgs, ScrapeArgs, SearchArgs, StatusArgs, UsageArgs,
};
use crate::tools::recovery;
use crate::tools::specs::{self, ToolKind};

use arguments::parse;
pub(crate) use conditions::{note_conditions, note_shared_files, settle_ledger_problem};

/// Shared state for running tools: the Serper client, the settings, the ledger, and the response cache.
pub struct ToolContext {
    pub(crate) client: SerperClient,
    pub(crate) settings: Settings,
    pub(crate) ledger: Ledger,
    pub(crate) cache: Arc<ResponseCache>,
    pub(crate) scrape_cache: Arc<ResponseCache>,
    hash_key: Arc<LiveHashKey>,
}

impl ToolContext {
    /// Builds the context and opens the ledger, the response cache, and the argument hash key.
    pub fn new(settings: Settings) -> Result<Self> {
        let client = SerperClient::new(&settings)?;
        Self::assemble(settings, client)
    }

    #[doc(hidden)]
    pub fn with_base_url(settings: Settings, base_url: &str) -> Result<Self> {
        let client = SerperClient::with_base_url(&settings, base_url)?;
        Self::assemble(settings, client)
    }

    #[doc(hidden)]
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    #[doc(hidden)]
    pub fn client(&self) -> &SerperClient {
        &self.client
    }

    /// Builds the context of a server, which starts although its ledger or its arguments key cannot be used yet.
    pub(crate) fn for_server(settings: Settings) -> Result<Self> {
        let client = SerperClient::new(&settings)?;
        let ledger_dir = settings.ledger_dir();
        let ledger = if ledger_dir.as_os_str().is_empty() {
            Ledger::without_folder()
        } else {
            Ledger::open_or_wait(crate::ledger::ledger_file_path(ledger_dir))
        };
        let hash_key = LiveHashKey::stored_or_in_memory(ledger_dir)?;
        Ok(Self::from_parts(settings, client, ledger, hash_key))
    }

    fn assemble(settings: Settings, client: SerperClient) -> Result<Self> {
        let ledger = Ledger::open(crate::ledger::ledger_file_path(settings.ledger_dir()))?;
        let hash_key = LiveHashKey::stored(settings.ledger_dir())?;
        Ok(Self::from_parts(settings, client, ledger, hash_key))
    }

    fn from_parts(
        settings: Settings,
        client: SerperClient,
        ledger: Ledger,
        hash_key: LiveHashKey,
    ) -> Self {
        let cache = ResponseCache::new(settings.cache_ttl_secs(), settings.cache_max_bytes());
        let scrape_cache = ResponseCache::new(SCRAPE_CACHE_TTL_SECS, SCRAPE_CACHE_MAX_BYTES);
        Self {
            client,
            settings,
            ledger,
            cache: Arc::new(cache),
            scrape_cache: Arc::new(scrape_cache),
            hash_key: Arc::new(hash_key),
        }
    }

    /// The same client, ledger, and caches under changed settings.
    pub(crate) fn with_settings(&self, settings: Settings) -> Self {
        Self {
            client: self.client.clone(),
            settings,
            ledger: self.ledger.clone(),
            cache: Arc::clone(&self.cache),
            scrape_cache: Arc::clone(&self.scrape_cache),
            hash_key: Arc::clone(&self.hash_key),
        }
    }
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ToolContext")
            .field("client", &self.client)
            .field("settings", &self.settings)
            .field("ledger", &self.ledger)
            .field("cache", &self.cache)
            .field("scrape_cache", &self.scrape_cache)
            .field("hash_key", &"<redacted>")
            .finish()
    }
}

/// Runs one tool by name; a failure comes back as a structured error result.
pub async fn call(
    context: &ToolContext,
    tool_name: &str,
    given: Option<&Map<String, Value>>,
    cancellation: &CancellationToken,
) -> CallToolResult {
    let stripped = without_run_once_key(given);
    let arguments = stripped.as_ref().or(given);
    match dispatch(context, tool_name, arguments, cancellation).await {
        Ok(result) => passed_numbers::noted(context, tool_name, result).await,
        Err(error) => {
            log_failure(tool_name, &error);
            note_own_fault(context, tool_name, &error).await;
            let mut body = error_body(tool_name, given, &error);
            recovery::drop_refused_calls(&mut body, tool_name, |tool| {
                specs::find(tool).is_some_and(|spec| specs::enabled(spec, &context.settings))
            });
            CallToolResult::structured_error(body)
        }
    }
}

fn log_failure(tool_name: &str, error: &Error) {
    if is_own_fault(error) {
        log_own_fault(tool_name, error);
    } else if crate::audit::prints_its_own_failures() {
        tracing::debug!(
            tool = %text::tool_label(tool_name),
            code = error.code(),
            causes = ?error.causes(),
            "tool call failed"
        );
    } else {
        tracing::warn!(
            tool = %text::tool_label(tool_name),
            code = error.code(),
            causes = ?error.causes(),
            "tool call failed"
        );
    }
}

fn log_own_fault(tool_name: &str, error: &Error) {
    tracing::error!(
        tool = %text::tool_label(tool_name),
        code = error.code(),
        causes = ?error.causes(),
        "tool call failed"
    );
}

async fn note_own_fault(context: &ToolContext, tool_name: &str, error: &Error) {
    let Some(step) = error.own_fault_step().filter(|_| is_own_fault(error)) else {
        return;
    };
    let ledger_dir = context.settings.ledger_dir().to_path_buf();
    let place = format!("{} while {step}", text::tool_label(tool_name));
    let noted = tokio::task::spawn_blocking(move || {
        crate::work_states::note_internal_error(&ledger_dir, &place);
    });
    if let Err(error) = noted.await {
        tracing::warn!(%error, "the task that keeps an error of ownserp itself failed");
    }
}

fn is_own_fault(error: &Error) -> bool {
    error.code() == crate::error::code::INTERNAL_ERROR
}

pub(crate) fn error_body(
    tool_name: &str,
    given: Option<&Map<String, Value>>,
    error: &Error,
) -> Value {
    let mut body = error.to_json();
    let stripped = without_run_once_key(given);
    let next_calls = specs::find(tool_name)
        .map(|spec| {
            let mut calls = recovery::next_calls(spec, stripped.as_ref().or(given), error);
            calls.extend(recovery::retry_call(spec, given, error));
            calls
        })
        .unwrap_or_default();
    if !next_calls.is_empty()
        && let Some(object) = body.as_object_mut()
    {
        object.insert(
            "nextCalls".to_owned(),
            Value::Array(
                next_calls
                    .iter()
                    .map(recovery::NextCall::to_value)
                    .collect(),
            ),
        );
    }
    let local_advice = specs::find(tool_name)
        .and_then(|spec| recovery::failed_local_read_advice(spec, given, error));
    if let Some(advice) = local_advice {
        recovery::add_local_address_advice(&mut body, &advice, error);
    }
    body
}

async fn dispatch(
    context: &ToolContext,
    tool_name: &str,
    arguments: Option<&Map<String, Value>>,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let Some(spec) = specs::find(tool_name) else {
        return Err(Error::UnknownTool {
            name: text::tool_label(tool_name),
        });
    };
    if let Some(switch) = context.settings.disabled_by(spec.name, specs::switch(spec)) {
        return Err(Error::ToolDisabled {
            name: tool_name.to_owned(),
            switch,
        });
    }
    check_spec_arguments(spec, arguments)?;
    let deadline = Instant::now().checked_add(spec.call_deadline(&context.settings));
    if spec.requires_api_key() {
        context.client.require_key().await?;
    }
    match spec.kind {
        ToolKind::Search => {
            let endpoint = spec.endpoint.ok_or_else(|| {
                Error::Config(format!("tool {} has no upstream endpoint", spec.name))
            })?;
            let args = if spec.takes_query_operators() {
                parse::<SearchArgs>(arguments)?
            } else {
                SearchArgs::from(parse::<PlainSearchArgs>(arguments)?)
            };
            search::search_from_args(context, endpoint, args, deadline, cancellation).await
        }
        ToolKind::Autocomplete => {
            let args = SearchArgs::from(parse::<AutocompleteArgs>(arguments)?);
            search::search_from_args(
                context,
                Endpoint::Autocomplete,
                args,
                deadline,
                cancellation,
            )
            .await
        }
        ToolKind::Reviews => search::reviews(context, parse(arguments)?, cancellation).await,
        ToolKind::Lens => search::lens(context, parse(arguments)?, cancellation).await,
        ToolKind::Scrape => pages::scrape(context, parse(arguments)?, cancellation).await,
        ToolKind::Locations => pages::locations(context, parse(arguments)?, cancellation).await,
        ToolKind::Resolve => pages::resolve(context, parse(arguments)?, cancellation).await,
        ToolKind::Batch => batch::batch(context, parse(arguments)?, deadline, cancellation).await,
        ToolKind::Research => {
            research::research(
                context,
                parse(arguments)?,
                arguments,
                deadline,
                cancellation,
            )
            .await
        }
        ToolKind::Status => account::status(context, parse(arguments)?, cancellation).await,
        ToolKind::Usage => account::usage(context, parse(arguments)?, cancellation).await,
    }
}

pub(crate) fn check_arguments(name: &str, arguments: Option<&Map<String, Value>>) -> Result<()> {
    let stripped = without_run_once_key(arguments);
    let arguments = stripped.as_ref().or(arguments);
    specs::find(name).map_or(Ok(()), |spec| check_spec_arguments(spec, arguments))
}

fn without_run_once_key(arguments: Option<&Map<String, Value>>) -> Option<Map<String, Value>> {
    arguments
        .filter(|given| given.contains_key(crate::tools::RUN_ONCE_KEY))
        .map(|given| {
            let mut copy = given.clone();
            copy.remove(crate::tools::RUN_ONCE_KEY);
            copy
        })
}

fn check_spec_arguments(
    spec: &specs::ToolSpec,
    arguments: Option<&Map<String, Value>>,
) -> Result<()> {
    match spec.kind {
        ToolKind::Search if spec.takes_query_operators() => {
            parse::<SearchArgs>(arguments)?;
        }
        ToolKind::Search => {
            parse::<PlainSearchArgs>(arguments)?;
        }
        ToolKind::Autocomplete => {
            parse::<AutocompleteArgs>(arguments)?;
        }
        ToolKind::Reviews => {
            parse::<ReviewsArgs>(arguments)?;
        }
        ToolKind::Lens => {
            parse::<LensArgs>(arguments)?.body()?;
        }
        ToolKind::Scrape => {
            let args = parse::<ScrapeArgs>(arguments)?;
            args.body()?;
            args.window()?;
        }
        ToolKind::Locations => {
            parse::<LocationsArgs>(arguments)?;
        }
        ToolKind::Resolve => {
            parse::<ResolveArgs>(arguments)?.body()?;
        }
        ToolKind::Batch => {
            batch::reject_oversized_queries(arguments)?;
            parse::<BatchArgs>(arguments)?;
        }
        ToolKind::Research => {
            parse::<ResearchArgs>(arguments)?;
        }
        ToolKind::Status => {
            parse::<StatusArgs>(arguments)?;
        }
        ToolKind::Usage => {
            parse::<UsageArgs>(arguments)?;
        }
    }
    Ok(())
}

pub(super) fn sub_call_refusal(context: &ToolContext, tool: &str) -> Option<Error> {
    let disabled = specs::find(tool).and_then(|spec| {
        context
            .settings
            .disabled_by(spec.name, specs::switch(spec))
            .map(|switch| Error::ToolDisabled {
                name: tool.to_owned(),
                switch,
            })
    });
    disabled.or_else(|| crate::caller_policy::scoped_tool_refusal(tool))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::settings_in;
    use crate::ledger::testing::{Releaser, exclusive_holder};
    use crate::scratch_dir::ScratchDir;
    use crate::test_upstream::delayed_search_upstream;

    #[test]
    fn a_late_call_body_carries_typed_next_calls() {
        let arguments = serde_json::json!({"q": "cats", "num": 50});
        let body = error_body("images", arguments.as_object(), &Error::DeadlineExceeded);
        let calls = body
            .get("nextCalls")
            .and_then(Value::as_array)
            .expect("nextCalls");
        assert_eq!(
            calls
                .first()
                .and_then(|call| call.get("tool"))
                .and_then(Value::as_str),
            Some("usage")
        );
        assert_eq!(
            body.get("isRetryable").and_then(Value::as_bool),
            Some(false)
        );
        let plain = error_body("search", None, &Error::InvalidArgs("q".to_owned()));
        assert!(plain.get("nextCalls").is_none());
    }

    fn retry_entry(body: &Value) -> Option<&Value> {
        body.get("nextCalls")
            .and_then(Value::as_array)
            .and_then(|calls| calls.iter().find(|call| call.get("afterSecs").is_some()))
    }

    #[test]
    fn only_an_unbilled_upstream_failure_carries_a_timed_retry() {
        let arguments = serde_json::json!({"q": "cats"});
        let upstream = |status| Error::Upstream {
            status,
            message: String::new(),
        };
        let unavailable = error_body("search", arguments.as_object(), &upstream(503));
        let retry = retry_entry(&unavailable).expect("a 503 carries a retry");
        assert_eq!(retry.get("tool").and_then(Value::as_str), Some("search"));
        assert_eq!(retry.get("arguments"), Some(&arguments));
        assert!(retry.get("afterSecs").and_then(Value::as_u64).is_some());
        assert_eq!(
            unavailable
                .pointer("/nextCalls/0/tool")
                .and_then(Value::as_str),
            Some("status"),
            "the free status check still comes first"
        );
        let gateway = error_body("search", arguments.as_object(), &upstream(502));
        assert!(retry_entry(&gateway).is_none(), "{gateway}");
        assert_eq!(
            gateway.pointer("/nextCalls/0/tool").and_then(Value::as_str),
            Some("usage"),
            "a billed failure keeps usage before status"
        );
        assert_eq!(
            gateway.get("upstreamStatus").and_then(Value::as_u64),
            Some(502)
        );
    }

    #[test]
    fn the_suggested_retry_keeps_its_run_once_key_and_a_changed_call_drops_it() {
        let arguments = serde_json::json!({"q": "cats", "num": 50, "runOnceKey": "retry-key-0001"});
        let limited = Error::RateLimited {
            message: String::new(),
        };
        let body = error_body("images", arguments.as_object(), &limited);
        let retry = retry_entry(&body).expect("a rate limit carries a retry");
        assert_eq!(retry.get("arguments"), Some(&arguments));
        let body = error_body("images", arguments.as_object(), &Error::DeadlineExceeded);
        let changed = body
            .pointer("/nextCalls/1/arguments")
            .expect("a cheaper call");
        assert_eq!(changed["num"], 10, "{body}");
        assert!(changed.get("runOnceKey").is_none(), "{body}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_held_ledger_lock_does_not_stall_the_async_thread() {
        let scratch = ScratchDir::new("reserve");
        let settings = settings_in(&scratch, &[], |overrides| overrides);
        let context = ToolContext::new(settings).expect("context");
        let releaser = Releaser::start(
            exclusive_holder(context.ledger.path()),
            std::time::Duration::from_millis(300),
        );

        let ticks = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = Arc::clone(&ticks);
        let ticker = tokio::spawn(async move {
            for _ in 0..40 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });

        let reservation = record::reserve_credits(&context, 1).await;
        let observed = ticks.load(std::sync::atomic::Ordering::Relaxed);
        assert!(reservation.is_some(), "the hold is published");
        assert!(
            observed >= 5,
            "the async thread stalled while the file lock was held: {observed} ticks"
        );
        ticker.abort();
        releaser.finish();
    }

    fn keyed_context(
        label: &str,
        base_url: &str,
        cache_ttl_secs: u64,
    ) -> (ToolContext, ScratchDir) {
        let scratch = ScratchDir::new(label);
        let settings = settings_in(&scratch, &[("SERPER_API_KEY", "test-key")], |overrides| {
            crate::config::Overrides {
                cache_ttl_secs: Some(cache_ttl_secs),
                ..overrides
            }
        });
        let context = ToolContext::with_base_url(settings, base_url).expect("context");
        (context, scratch)
    }

    async fn refusing_upstream(status: u16) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(status)
                    .set_body_json(serde_json::json!({"message": "could not read the url"})),
            )
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_failed_read_of_a_local_address_names_the_tool_that_can_read_it() {
        for (status, is_billed) in [(400, false), (403, false), (500, false), (502, true)] {
            let server = refusing_upstream(status).await;
            let (context, _scratch) =
                keyed_context(&format!("local-read-{status}"), &server.uri(), 0);
            for tool in ["scrape", "lens"] {
                let arguments = serde_json::json!({"url": "http://192.168.1.5:3000/a"});
                let cancellation = CancellationToken::new();
                let result = call(&context, tool, arguments.as_object(), &cancellation).await;
                let body = result.structured_content.expect("an error body");
                let case = format!("{tool} {status}: {body}");
                assert_eq!(result.is_error, Some(true), "{case}");
                assert_eq!(body["upstreamStatus"], status, "{case}");
                let remedy = body["remedy"].as_str().expect("remedy");
                assert!(
                    remedy.starts_with(
                        "Serper reads from the internet, so it cannot reach the local address 192.168.1.5; read it from your own machine with `ownsearch fetch http://192.168.1.5:3000/a`."
                    ),
                    "{case}"
                );
                assert_eq!(remedy.contains("API key"), status == 403, "{case}");
                assert_eq!(body["isRetryable"], false, "{case}");
                assert_eq!(body["mayBeBilled"], is_billed, "{case}");
                let next: Vec<&str> = body["nextCalls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|call| call["tool"].as_str())
                    .collect();
                assert_eq!(
                    next,
                    if is_billed { vec!["usage"] } else { vec![] },
                    "{case}"
                );
            }
            let sent = server.received_requests().await.expect("recording");
            assert_eq!(sent.len(), 2, "both local reads were sent to Serper");
            let totals = context.ledger.totals().expect("totals");
            assert_eq!(totals.credits, if is_billed { 13 } else { 0 }, "{status}");
        }
    }

    #[tokio::test]
    async fn a_failed_public_read_and_a_rate_limit_keep_their_own_remedy() {
        for (status, url) in [
            (500, "https://example.org/a"),
            (429, "http://192.168.1.5:3000/a"),
        ] {
            let server = refusing_upstream(status).await;
            let (context, _scratch) =
                keyed_context(&format!("own-remedy-{status}"), &server.uri(), 0);
            let arguments = serde_json::json!({"url": url});
            let cancellation = CancellationToken::new();
            let result = call(&context, "scrape", arguments.as_object(), &cancellation).await;
            let body = result.structured_content.expect("an error body");
            assert!(!body.to_string().contains("ownsearch"), "{body}");
            assert_eq!(body["isRetryable"], true, "{body}");
        }
    }

    async fn slow_upstream(status: u16) -> wiremock::MockServer {
        delayed_search_upstream(std::time::Duration::from_millis(300), status).await
    }

    fn served_from_cache(result: &CallToolResult) -> bool {
        result
            .structured_content
            .as_ref()
            .and_then(|body| body.pointer("/cost/cacheHit"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn same_words() -> Map<String, Value> {
        serde_json::json!({"q": "same words"})
            .as_object()
            .cloned()
            .expect("object")
    }

    async fn two_concurrent_searches(
        context: &ToolContext,
        arguments: &Map<String, Value>,
    ) -> (CallToolResult, CallToolResult) {
        let (first_cancel, second_cancel) = (CancellationToken::new(), CancellationToken::new());
        tokio::join!(
            call(context, "search", Some(arguments), &first_cancel),
            call(context, "search", Some(arguments), &second_cancel),
        )
    }

    #[tokio::test]
    async fn identical_concurrent_searches_make_one_upstream_request() {
        for cache_ttl_secs in [0, 60] {
            let server = slow_upstream(200).await;
            let (context, _scratch) = keyed_context(
                &format!("shared-{cache_ttl_secs}"),
                &server.uri(),
                cache_ttl_secs,
            );
            let arguments = same_words();
            let (first, second) = two_concurrent_searches(&context, &arguments).await;
            assert_ne!(first.is_error, Some(true), "ttl {cache_ttl_secs}");
            assert_ne!(second.is_error, Some(true), "ttl {cache_ttl_secs}");
            let requests = server.received_requests().await.expect("recording");
            assert_eq!(requests.len(), 1, "ttl {cache_ttl_secs}");
            assert_eq!(
                [&first, &second]
                    .into_iter()
                    .filter(|result| served_from_cache(result))
                    .count(),
                1,
                "exactly one caller waits on the other"
            );
            let totals = context.ledger.totals().expect("totals");
            assert_eq!(totals.credits, 1, "ttl {cache_ttl_secs}");
            assert_eq!(totals.cache_hits, 1, "ttl {cache_ttl_secs}");
            if cache_ttl_secs == 0 {
                assert_eq!(
                    context.cache.usage().0,
                    0,
                    "a disabled cache must stay empty"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_repeated_search_is_free_with_nothing_set_and_tbs_asks_for_a_live_answer() {
        let server = delayed_search_upstream(std::time::Duration::ZERO, 200).await;
        let scratch = ScratchDir::new("cache-default");
        let settings = settings_in(&scratch, &[("SERPER_API_KEY", "test-key")], |overrides| {
            crate::config::Overrides {
                cache_ttl_secs: None,
                ..overrides
            }
        });
        assert_eq!(settings.cache_ttl_secs(), 21_600);
        let context = ToolContext::with_base_url(settings, &server.uri()).expect("context");
        let cancellation = CancellationToken::new();
        let live = serde_json::json!({"q": "same words", "tbs": "all"});
        let live = live.as_object().expect("object");
        for (arguments, is_cached) in [
            (&same_words(), false),
            (&same_words(), true),
            (live, false),
            (live, false),
        ] {
            let result = call(&context, "search", Some(arguments), &cancellation).await;
            assert_eq!(served_from_cache(&result), is_cached, "{arguments:?}");
            let body = result.structured_content.expect("body");
            let credits = u64::from(!is_cached);
            assert_eq!(body["cost"]["credits"], credits, "{body}");
        }
    }

    #[tokio::test]
    async fn an_empty_answer_is_asked_again_and_a_found_one_is_not() {
        for (results, requests) in [
            (serde_json::json!([]), 2),
            (
                serde_json::json!([{"title": "first", "link": "https://a.example/"}]),
                1,
            ),
        ] {
            let server = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(
                    wiremock::ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"organic": results})),
                )
                .mount(&server)
                .await;
            let (context, _scratch) = keyed_context("empty-answer", &server.uri(), 60);
            for _ in 0..2 {
                let result = call_once(&context, "search", Value::Object(same_words())).await;
                assert_ne!(result.is_error, Some(true));
            }
            let sent = server.received_requests().await.expect("recording");
            assert_eq!(sent.len(), requests, "{results}");
        }
    }

    #[test]
    fn a_failure_that_may_be_billed_says_what_is_counted_and_never_that_usage_settles_it() {
        let failed = |status| Error::Upstream {
            status,
            message: String::new(),
        };
        for (tool, given, expected) in [
            ("search", serde_json::json!({"q": "cats"}), "at 1 credit,"),
            (
                "scrape",
                serde_json::json!({"url": "https://a.example/"}),
                "at 10 credits,",
            ),
            (
                "batch",
                serde_json::json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b"}]}),
                "at up to 2 credits,",
            ),
        ] {
            let body = error_body(tool, given.as_object(), &failed(502));
            let reason = body["nextCalls"][0]["reason"].as_str().expect("reason");
            assert!(reason.contains(expected), "{tool}: {reason}");
            for text in [reason, body["remedy"].as_str().expect("remedy")] {
                assert!(text.contains("does not say whether it billed it"), "{text}");
            }
        }
        let late = error_body(
            "images",
            serde_json::json!({"q": "cats", "num": 50}).as_object(),
            &Error::DeadlineExceeded,
        );
        assert_eq!(late["nextCalls"][1]["arguments"]["num"], 10, "{late}");
    }

    #[test]
    fn a_run_once_store_fault_offers_the_call_without_its_key() {
        let given = serde_json::json!({"q": "cats", "runOnceKey": "store-fault-0001"});
        let scratch = ScratchDir::new("store-fault-call");
        std::fs::write(scratch.join("run-once.jsonl"), "{\"v\":99}\n").expect("a newer store");
        let store = crate::server::run_once::RunOnceStore::in_ledger_dir(scratch.path());
        let fault = store
            .claim(
                None,
                "search",
                "store-fault-0001",
                given.as_object(),
                std::time::SystemTime::now(),
                std::time::Duration::from_secs(60),
            )
            .expect_err("a newer store is left alone");
        let body = error_body("search", given.as_object(), &fault);
        assert_eq!(body["nextCalls"][0]["tool"], "search", "{body}");
        assert_eq!(
            body["nextCalls"][0]["arguments"],
            serde_json::json!({"q": "cats"}),
            "{body}"
        );
    }

    #[tokio::test]
    async fn one_caller_never_reads_the_cached_or_shared_answer_of_another() {
        let server = slow_upstream(200).await;
        let (context, _scratch) = keyed_context("per-caller-cache", &server.uri(), 60);
        let policy = Arc::new(crate::caller_policy::CallerPolicy::default());
        let arguments = same_words();
        let search_as = |caller: &'static str| {
            let (context, policy, arguments) = (&context, &policy, &arguments);
            async move {
                let cancellation = CancellationToken::new();
                crate::caller_policy::acting_for(
                    policy,
                    Some(caller),
                    call(context, "search", Some(arguments), &cancellation),
                )
                .await
            }
        };
        let (alpha, beta) = tokio::join!(search_as("alpha"), search_as("beta"));
        assert!(!served_from_cache(&alpha) && !served_from_cache(&beta));
        let again = search_as("alpha").await;
        assert!(served_from_cache(&again), "{again:?}");
        let requests = server.received_requests().await.expect("recording");
        assert_eq!(requests.len(), 2);
        assert_eq!(context.ledger.totals().expect("totals").credits, 2);
    }

    #[tokio::test]
    async fn a_waiter_makes_its_own_call_when_the_first_call_fails() {
        let server = slow_upstream(400).await;
        let (context, _scratch) = keyed_context("fallback", &server.uri(), 60);
        let arguments = same_words();
        let (first, second) = two_concurrent_searches(&context, &arguments).await;
        assert_eq!(first.is_error, Some(true));
        assert_eq!(second.is_error, Some(true));
        let requests = server.received_requests().await.expect("recording");
        assert_eq!(requests.len(), 2);
    }

    #[tokio::test]
    async fn a_cancelled_waiter_returns_at_once_while_the_first_call_finishes() {
        let server = slow_upstream(200).await;
        let (context, _scratch) = keyed_context("cancelled-waiter", &server.uri(), 0);
        let arguments = same_words();
        let waiter_cancel = CancellationToken::new();
        let leader_cancel = CancellationToken::new();
        let leader = call(&context, "search", Some(&arguments), &leader_cancel);
        let waiter = async {
            tokio::task::yield_now().await;
            let started = std::time::Instant::now();
            let cancel = waiter_cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                cancel.cancel();
            });
            let result = call(&context, "search", Some(&arguments), &waiter_cancel).await;
            (result, started.elapsed())
        };
        let (first, (second, waited)) = tokio::join!(leader, waiter);
        assert_ne!(first.is_error, Some(true));
        assert_eq!(second.is_error, Some(true));
        assert_eq!(
            second
                .structured_content
                .as_ref()
                .and_then(|body| body.get("code"))
                .and_then(Value::as_str),
            Some("ownserp.cancelled")
        );
        let body = second.structured_content.as_ref().expect("body");
        assert_eq!(body["mayBeBilled"], false, "it was never sent: {body}");
        assert!(
            waited < std::time::Duration::from_millis(250),
            "the waiter took {waited:?}"
        );
    }

    #[tokio::test]
    async fn a_cancelled_leader_hands_over_to_one_waiter_instead_of_all_of_them() {
        let server = slow_upstream(200).await;
        let (context, _scratch) = keyed_context("re-elect", &server.uri(), 0);
        let arguments = same_words();
        let leader_cancel = CancellationToken::new();
        let signal = leader_cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            signal.cancel();
        });
        let leader = call(&context, "search", Some(&arguments), &leader_cancel);
        let waiters = async {
            tokio::task::yield_now().await;
            let tokens: Vec<CancellationToken> = (0..4).map(|_| CancellationToken::new()).collect();
            let (first, second, third, fourth) = tokio::join!(
                call(&context, "search", Some(&arguments), &tokens[0]),
                call(&context, "search", Some(&arguments), &tokens[1]),
                call(&context, "search", Some(&arguments), &tokens[2]),
                call(&context, "search", Some(&arguments), &tokens[3]),
            );
            vec![first, second, third, fourth]
        };
        let (led, waited) = tokio::join!(leader, waiters);
        assert_eq!(
            led.structured_content
                .as_ref()
                .and_then(|body| body.get("code"))
                .and_then(Value::as_str),
            Some("ownserp.cancelled")
        );
        for result in &waited {
            assert_ne!(result.is_error, Some(true), "{result:?}");
        }
        assert_eq!(
            waited
                .iter()
                .filter(|result| served_from_cache(result))
                .count(),
            3,
            "one waiter takes over and the other three share its answer"
        );
        let requests = server.received_requests().await.expect("recording");
        assert_eq!(
            requests.len(),
            2,
            "the cancelled leader and exactly one successor reach the upstream"
        );
    }

    const REDIRECT: &str = "https://www.google.com/goto?url=CAESa";

    fn organic_links(links: &[&str]) -> Value {
        let organic: Vec<Value> = links
            .iter()
            .map(|link| serde_json::json!({"title": "t", "link": link, "position": 1}))
            .collect();
        serde_json::json!({ "organic": organic })
    }

    async fn answering_search(links: &[&str]) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/search"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(organic_links(links)))
            .mount(&server)
            .await;
        server
    }

    async fn redirect_upstream(
        resolve_status: u16,
        resolved_links: &[&str],
    ) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/search"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(organic_links(&vec![REDIRECT; resolved_links.len()])),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/resolve"))
            .respond_with(
                wiremock::ResponseTemplate::new(resolve_status)
                    .set_body_json(organic_links(resolved_links)),
            )
            .mount(&server)
            .await;
        server
    }

    /// Answers like the resolver: each link it was asked for, or the address it knows for it.
    fn resolver(known: &'static [(&'static str, &'static str)]) -> impl wiremock::Respond {
        move |request: &wiremock::Request| {
            let mut body: Value = serde_json::from_slice(&request.body).expect("json");
            for entry in body["organic"].as_array_mut().expect("links") {
                let address = known.iter().find(|(link, _)| entry["link"] == *link);
                if let Some((_, address)) = address {
                    entry["link"] = serde_json::json!(address);
                }
            }
            wiremock::ResponseTemplate::new(200).set_body_json(body)
        }
    }

    #[tokio::test]
    async fn a_batch_resolves_all_its_links_side_by_side_and_names_what_is_left() {
        const LINKS: [&str; 3] = [
            "https://www.google.com/goto?url=a",
            "https://www.google.com/goto?url=b",
            "https://www.google.com/goto?url=c",
        ];
        let server = wiremock::MockServer::start().await;
        let answer = |query: &str, links: &[&str]| {
            let mut entry = organic_links(links);
            entry["searchParameters"] = serde_json::json!({"q": query, "type": "search"});
            entry["credits"] = serde_json::json!(1);
            entry
        };
        wiremock::Mock::given(wiremock::matchers::path("/search"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([
                    answer("one", &LINKS[..2]),
                    answer("two", &LINKS[2..])
                ])),
            )
            .expect(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/resolve"))
            .respond_with(resolver(&[
                (LINKS[0], "https://a.example/"),
                (LINKS[2], "https://c.example/"),
            ]))
            .up_to_n_times(3)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/resolve"))
            .respond_with(resolver(&[(LINKS[1], "https://b.example/")]))
            .mount(&server)
            .await;
        let (context, _scratch) = keyed_context("batch-links", &server.uri(), 60);
        let ask = || {
            let queries =
                serde_json::json!({"kind": "search", "queries": [{"q": "one"}, {"q": "two"}]});
            call_once(&context, "batch", queries)
        };
        let seen = |result: &CallToolResult| {
            let body = result.structured_content.clone().expect("body");
            let links: Vec<Value> = [
                "/entries/0/results/0/link",
                "/entries/0/results/1/link",
                "/entries/1/results/0/link",
            ]
            .iter()
            .map(|path| body.pointer(path).cloned().unwrap_or_default())
            .collect();
            let is_told = body["notes"].to_string().contains("links_unresolved");
            (links, is_told, body["cost"]["credits"].clone())
        };
        assert_eq!(
            seen(&ask().await),
            (
                vec![
                    serde_json::json!("https://a.example/"),
                    serde_json::json!(LINKS[1]),
                    serde_json::json!("https://c.example/")
                ],
                true,
                serde_json::json!(2)
            )
        );
        for _ in 0..2 {
            let (links, is_told, credits) = seen(&ask().await);
            assert_eq!(links[1], "https://b.example/");
            assert!(!is_told);
            assert_eq!(credits, 0);
        }
        let requests = server.received_requests().await.expect("recording");
        let resolves = requests
            .iter()
            .filter(|request| request.url.path() == "/resolve");
        assert_eq!(
            resolves.count(),
            4,
            "one for each link, then one for the open link"
        );
    }

    #[tokio::test]
    async fn an_answer_waits_no_longer_for_its_links_once_the_quota_is_used_up() {
        let links: Vec<String> = (0..9)
            .map(|rank| format!("https://www.google.com/goto?url={}", 9 - rank))
            .collect();
        let server = wiremock::MockServer::start().await;
        let results = links.iter().map(String::as_str).collect::<Vec<_>>();
        wiremock::Mock::given(wiremock::matchers::path("/search"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(organic_links(&results)),
            )
            .mount(&server)
            .await;
        let known = links.clone();
        // As Serper does: the first address at once, two requests held back, and the others refused with a time.
        wiremock::Mock::given(wiremock::matchers::path("/resolve"))
            .respond_with(move |request: &wiremock::Request| {
                let mut body: Value = serde_json::from_slice(&request.body).expect("json");
                let asked = body["organic"][0]["link"].as_str().map(str::to_owned);
                let rank = known.iter().position(|link| Some(link) == asked.as_ref());
                let answer = wiremock::ResponseTemplate::new(200);
                match rank {
                    Some(0) => answer.set_body_json(organic_links(&["https://first.example/"])),
                    Some(1 | 2) => answer
                        .set_body_json(organic_links(&["https://late.example/"]))
                        .set_delay(std::time::Duration::from_secs(30)),
                    _ => {
                        body["retryAfter"] = serde_json::json!(26);
                        answer.set_body_json(body)
                    }
                }
            })
            .mount(&server)
            .await;
        let (context, _scratch) = keyed_context("resolve-quota", &server.uri(), 60);
        let started = std::time::Instant::now();
        let result = call_once(&context, "search", serde_json::json!({"q": "rust"})).await;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(8),
            "{:?}",
            started.elapsed()
        );
        let body = result.structured_content.expect("body");
        assert_eq!(
            body["results"][0]["link"], "https://first.example/",
            "the first result comes first, whatever its link looks like"
        );
        assert!(
            body["notes"]
                .to_string()
                .contains("8 links are still Google redirects"),
            "{body}"
        );
        let asked = server.received_requests().await.expect("recording");
        let resolves = asked
            .iter()
            .filter(|request| request.url.path() == "/resolve");
        assert!(resolves.count() <= 6, "a used-up quota is not asked again");
    }

    #[tokio::test]
    async fn the_same_search_written_in_another_way_is_paid_once() {
        let server = answering_search(&["https://a.example/"]).await;
        let (context, _scratch) = keyed_context("one-search", &server.uri(), 60);
        for (arguments, credits) in [
            (
                serde_json::json!({"q": "rust", "sites": ["b.example", "a.example"]}),
                1,
            ),
            (
                serde_json::json!({"sites": ["a.example", "b.example"], "q": " rust "}),
                0,
            ),
            (
                serde_json::json!({"q": "rust", "sites": ["a.example", "b.example", "a.example"], "page": 1, "num": 10}),
                0,
            ),
            (
                serde_json::json!({"q": "rust", "sites": ["a.example", "b.example"], "num": 20}),
                0,
            ),
            (
                serde_json::json!({"q": "rust", "sites": ["a.example", "b.example"], "page": 2}),
                1,
            ),
        ] {
            let body = call_once(&context, "search", arguments.clone())
                .await
                .structured_content
                .expect("body");
            assert_eq!(body["cost"]["credits"], credits, "{arguments}");
        }
        let queries = serde_json::json!({"kind": "search", "queries": [
            {"q": "rust  ", "sites": ["b.example", "a.example"], "num": 30}
        ]});
        let body = call_once(&context, "batch", queries)
            .await
            .structured_content
            .expect("body");
        assert_eq!(body["cost"]["credits"], 0, "{body}");
    }

    #[tokio::test]
    async fn a_call_that_is_cancelled_before_it_is_sent_costs_nothing_and_leaves_no_problem() {
        let server = answering_search(&["https://a.example/"]).await;
        let (context, _scratch) = keyed_context("cancelled-unsent", &server.uri(), 0);
        let gone = CancellationToken::new();
        gone.cancel();
        let arguments = same_words();
        let result = call(&context, "search", Some(&arguments), &gone).await;
        let body = result.structured_content.expect("body");
        assert_eq!(body["code"], "ownserp.cancelled", "{body}");
        assert_eq!(body["mayBeBilled"], false, "{body}");
        let sent = server.received_requests().await.expect("recording");
        assert!(sent.is_empty(), "nothing went out");
        let usage = call_once(&context, "usage", serde_json::json!({})).await;
        assert_eq!(usage.structured_content.expect("usage")["credits"], 0);
        assert!(crate::work_states::recorded_problems(context.settings.ledger_dir()).is_empty());
    }

    #[tokio::test]
    async fn a_link_that_cannot_be_resolved_is_a_note_and_no_problem_of_serper() {
        let server = redirect_upstream(429, &["https://a.example/"]).await;
        let (context, _scratch) = keyed_context("resolve-429", &server.uri(), 0);
        let result = call_once(&context, "search", serde_json::json!({"q": "rust"})).await;
        let body = result.structured_content.expect("body");
        assert_eq!(body["results"][0]["link"], REDIRECT);
        assert!(
            body["notes"].to_string().contains("links_unresolved"),
            "{body}"
        );
        let recorded = crate::work_states::recorded_problems(context.settings.ledger_dir());
        assert!(
            recorded
                .iter()
                .all(|problem| problem.code != "serper.failing"),
            "{recorded:?}"
        );
    }

    #[tokio::test]
    async fn a_batch_names_the_queries_that_asked_for_more_than_one_page() {
        let server = wiremock::MockServer::start().await;
        let page: Vec<String> = (0..10)
            .map(|page| format!("https://{page}.example/"))
            .collect();
        let links: Vec<&str> = page.iter().map(String::as_str).collect();
        let mut entry = organic_links(&links);
        entry["searchParameters"] = serde_json::json!({"q": "wide", "num": 30});
        wiremock::Mock::given(wiremock::matchers::path("/search"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([entry])),
            )
            .mount(&server)
            .await;
        let (context, _scratch) = keyed_context("batch-num", &server.uri(), 0);
        let queries = serde_json::json!({"kind": "search", "queries": [{"q": "wide", "num": 30}]});
        let result = call_once(&context, "batch", queries).await;
        let notes = result.structured_content.expect("body")["notes"].to_string();
        assert!(
            notes.contains("next_page") && notes.contains("such as wide"),
            "{notes}"
        );
        assert!(notes.contains("with page 2"), "{notes}");
    }

    async fn searches_sent_for_two_calls(label: &str, server: &wiremock::MockServer) -> usize {
        let (context, _scratch) = keyed_context(label, &server.uri(), 60);
        let arguments = same_words();
        for _ in 0..2 {
            let result = call(
                &context,
                "search",
                Some(&arguments),
                &CancellationToken::new(),
            )
            .await;
            assert_ne!(result.is_error, Some(true), "{result:?}");
        }
        let requests = server.received_requests().await.expect("recording");
        requests
            .iter()
            .filter(|request| request.url.path() == "/search")
            .count()
    }

    #[tokio::test]
    async fn a_repeat_is_never_paid_again_for_links_that_stayed_redirects() {
        let failed = redirect_upstream(500, &["https://a.example/"]).await;
        assert_eq!(
            searches_sent_for_two_calls("resolve-failed", &failed).await,
            1
        );
        let unchanged = redirect_upstream(200, &[REDIRECT]).await;
        assert_eq!(
            searches_sent_for_two_calls("resolve-unchanged", &unchanged).await,
            1
        );
        let partial = redirect_upstream(200, &["https://a.example/", REDIRECT]).await;
        assert_eq!(
            searches_sent_for_two_calls("resolve-partial", &partial).await,
            1
        );
        let resolved = redirect_upstream(200, &["https://a.example/"]).await;
        assert_eq!(
            searches_sent_for_two_calls("resolve-done", &resolved).await,
            1
        );
    }

    #[tokio::test]
    async fn a_repeat_tries_the_waiting_links_again_for_free_and_a_batch_answer_serves_it() {
        let server = wiremock::MockServer::start().await;
        let resolve = |links: &[&str]| {
            wiremock::Mock::given(wiremock::matchers::path("/resolve")).respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(organic_links(links)),
            )
        };
        let mut paid = organic_links(&[REDIRECT]);
        paid["credits"] = serde_json::json!(1);
        wiremock::Mock::given(wiremock::matchers::path("/search"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(paid.clone()))
            .mount(&server)
            .await;
        resolve(&[REDIRECT]).up_to_n_times(1).mount(&server).await;
        resolve(&["https://a.example/"]).mount(&server).await;
        let (context, _scratch) = keyed_context("resolve-again", &server.uri(), 60);
        let link_and_credits = |result: &CallToolResult| {
            let body = result.structured_content.as_ref().expect("body");
            (
                body["results"][0]["link"].clone(),
                body["cost"]["credits"].clone(),
            )
        };
        let ask = || call_once(&context, "search", serde_json::json!({"q": "rust"}));
        assert_eq!(
            link_and_credits(&ask().await),
            (serde_json::json!(REDIRECT), serde_json::json!(1))
        );
        for _ in 0..2 {
            assert_eq!(
                link_and_credits(&ask().await),
                (
                    serde_json::json!("https://a.example/"),
                    serde_json::json!(0)
                )
            );
        }
        let requests = server.received_requests().await.expect("recording");
        let sent_to = |path: &str| {
            requests
                .iter()
                .filter(|request| request.url.path() == path)
                .count()
        };
        assert_eq!((sent_to("/search"), sent_to("/resolve")), (1, 2));

        let after_batch = wiremock::MockServer::start().await;
        let mut entry = paid;
        entry["searchParameters"] = serde_json::json!({"q": "rust", "type": "search"});
        wiremock::Mock::given(wiremock::matchers::path("/search"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([entry])),
            )
            .mount(&after_batch)
            .await;
        resolve(&["https://a.example/"]).mount(&after_batch).await;
        let (context, _scratch) = keyed_context("resolve-after-batch", &after_batch.uri(), 60);
        let batch = serde_json::json!({"kind": "search", "queries": [{"q": "rust"}]});
        let _ = call_once(&context, "batch", batch).await;
        let single = call_once(&context, "search", serde_json::json!({"q": "rust"})).await;
        assert_eq!(
            link_and_credits(&single),
            (
                serde_json::json!("https://a.example/"),
                serde_json::json!(0)
            )
        );
    }

    fn error_code(result: &CallToolResult) -> Option<&str> {
        result
            .structured_content
            .as_ref()
            .and_then(|body| body.get("code"))
            .and_then(Value::as_str)
    }

    async fn call_once(context: &ToolContext, tool: &str, arguments: Value) -> CallToolResult {
        let arguments = arguments.as_object().cloned().expect("object");
        call(context, tool, Some(&arguments), &CancellationToken::new()).await
    }

    fn batch_context(
        label: &str,
        base_url: &str,
        pairs: &[(&str, &str)],
    ) -> (ToolContext, ScratchDir) {
        let scratch = ScratchDir::new(label);
        let settings = settings_in(&scratch, pairs, |overrides| crate::config::Overrides {
            enable_batch: Some(true),
            ..overrides
        });
        let context = ToolContext::with_base_url(settings, base_url).expect("context");
        (context, scratch)
    }

    fn two_queries() -> Value {
        serde_json::json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b"}]})
    }

    #[tokio::test]
    async fn a_keyless_batch_is_refused_before_any_request() {
        let server = wiremock::MockServer::start().await;
        let (context, _scratch) = batch_context("keyless-batch", &server.uri(), &[]);
        let result = call_once(&context, "batch", two_queries()).await;
        assert_eq!(error_code(&result), Some("ownserp.auth_missing"));
        let requests = server.received_requests().await.expect("recording");
        assert!(requests.is_empty(), "{requests:?}");
        assert_eq!(context.ledger.pending(), 0);
    }

    #[tokio::test]
    async fn a_keyless_call_with_bad_arguments_names_the_arguments_before_the_key() {
        let server = wiremock::MockServer::start().await;
        let (context, _scratch) = batch_context("keyless-bad-args", &server.uri(), &[]);
        let wrong_type = call_once(&context, "search", serde_json::json!({"q": 5})).await;
        assert_eq!(error_code(&wrong_type), Some("ownserp.bad_request"));
        let unknown = call_once(&context, "search", serde_json::json!({"query": "rust"})).await;
        assert_eq!(error_code(&unknown), Some("ownserp.bad_request"));
        let valid = call_once(&context, "search", serde_json::json!({"q": "rust"})).await;
        assert_eq!(error_code(&valid), Some("ownserp.auth_missing"));
        for (tool, arguments) in [
            ("scrape", serde_json::json!({"url": "not a url"})),
            (
                "scrape",
                serde_json::json!({"url": "ftp://example.org/file"}),
            ),
            (
                "scrape",
                serde_json::json!({"url": "https://example.org", "maxChars": 0}),
            ),
            ("lens", serde_json::json!({"url": "not a url"})),
            (
                "resolve",
                serde_json::json!({"links": ["https://example.org/page"]}),
            ),
        ] {
            let refused = call_once(&context, tool, arguments).await;
            assert_eq!(
                error_code(&refused),
                Some("ownserp.bad_request"),
                "{tool}: {refused:?}"
            );
        }
        let valid_page = call_once(
            &context,
            "scrape",
            serde_json::json!({"url": "https://example.org"}),
        )
        .await;
        assert_eq!(error_code(&valid_page), Some("ownserp.auth_missing"));
        for spec in specs::SPECS {
            let unknown =
                call_once(&context, spec.name, serde_json::json!({"notAnArgument": 1})).await;
            assert_eq!(
                error_code(&unknown),
                Some("ownserp.bad_request"),
                "{}",
                spec.name
            );
        }
        let requests = server.received_requests().await.expect("recording");
        assert!(requests.is_empty(), "{requests:?}");
    }

    async fn batch_upstream(body: Value) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/search"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_batch_books_the_credits_each_entry_reports() {
        let server = batch_upstream(serde_json::json!([
            {"organic": [], "credits": 1},
            {"organic": [], "credits": 1}
        ]))
        .await;
        let (context, _scratch) = batch_context(
            "batch-billing",
            &server.uri(),
            &[("SERPER_API_KEY", "test-key")],
        );
        let result = call_once(&context, "batch", two_queries()).await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let totals = context.ledger.totals().expect("totals");
        assert_eq!((totals.calls, totals.credits), (1, 2));
        assert_eq!(context.ledger.pending(), 0);
    }

    #[tokio::test]
    async fn a_batch_answer_that_is_not_an_array_is_booked_once_at_the_estimate() {
        let server = batch_upstream(serde_json::json!({"organic": []})).await;
        let (context, _scratch) = batch_context(
            "batch-not-array",
            &server.uri(),
            &[("SERPER_API_KEY", "test-key")],
        );
        let result = call_once(&context, "batch", two_queries()).await;
        assert_eq!(error_code(&result), Some("ownserp.upstream_failed"));
        let ledger = std::fs::read_to_string(context.ledger.path()).expect("ledger");
        let rows: Vec<Value> = ledger
            .lines()
            .map(|line| serde_json::from_str(line).expect("row"))
            .collect();
        assert_eq!(rows.len(), 1, "{ledger}");
        assert_eq!(rows[0]["status"], "error:ownserp.upstream_failed");
        assert_eq!(rows[0]["credits_estimated"], 2);
        assert!(rows[0]["credits_actual"].is_null(), "{ledger}");
        assert_eq!(context.ledger.totals().expect("totals").credits, 2);
        assert_eq!(context.ledger.pending(), 0);
    }

    #[tokio::test]
    async fn a_failed_free_call_still_lands_in_the_ledger() {
        let server = wiremock::MockServer::start().await;
        for (verb, route) in [
            ("POST", "/resolve"),
            ("GET", "/locations"),
            ("GET", "/health"),
        ] {
            wiremock::Mock::given(wiremock::matchers::method(verb))
                .and(wiremock::matchers::path(route))
                .respond_with(wiremock::ResponseTemplate::new(400))
                .mount(&server)
                .await;
        }
        let (context, _scratch) = keyed_context("free-failure", &server.uri(), 0);
        let calls = [
            (
                "resolve",
                serde_json::json!({"links": ["https://www.google.com/goto?url=a"]}),
            ),
            ("locations", serde_json::json!({"q": "dhaka"})),
            ("status", serde_json::json!({})),
        ];
        for (tool, arguments) in calls {
            let arguments = arguments.as_object().cloned().expect("object");
            let result = call(&context, tool, Some(&arguments), &CancellationToken::new()).await;
            assert_eq!(result.is_error, Some(true), "{tool}");
        }
        let ledger = std::fs::read_to_string(context.ledger.path()).expect("ledger");
        for tool in ["resolve", "locations", "status"] {
            assert!(
                ledger.contains(&format!("\"tool\":\"{tool}\"")),
                "{tool} failure is missing from the ledger: {ledger}"
            );
        }
        assert_eq!(ledger.matches("\"status\":\"error:").count(), 3, "{ledger}");
    }
}
