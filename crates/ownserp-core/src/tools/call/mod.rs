mod account;
mod arguments;
mod batch;
mod pages;
mod record;
mod search;

use std::time::Instant;

use rmcp::model::CallToolResult;
use secrecy::SecretBox;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::cache::ResponseCache;
use crate::client::SerperClient;
use crate::config::Settings;
use crate::error::{Error, Result};
use crate::ledger::Ledger;
use crate::text;
use crate::tools::recovery;
use crate::tools::specs::{self, ToolKind};

use arguments::parse;

pub struct ToolContext {
    pub(crate) client: SerperClient,
    pub(crate) settings: Settings,
    pub(crate) ledger: Ledger,
    pub(crate) cache: ResponseCache,
    hash_key: SecretBox<[u8; 32]>,
}

impl ToolContext {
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

    fn assemble(settings: Settings, client: SerperClient) -> Result<Self> {
        let ledger = Ledger::open(settings.ledger_dir().join("calls.jsonl"))?;
        let cache = ResponseCache::new(settings.cache_ttl_secs(), settings.cache_max_bytes());
        let hash_key = crate::hash_key::load_hash_key(settings.ledger_dir())?;
        Ok(Self {
            client,
            settings,
            ledger,
            cache,
            hash_key,
        })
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
            .field("hash_key", &"<redacted>")
            .finish()
    }
}

pub async fn call(
    ctx: &ToolContext,
    tool_name: &str,
    arguments: Option<&Map<String, Value>>,
    cancellation: &CancellationToken,
) -> CallToolResult {
    match dispatch(ctx, tool_name, arguments, cancellation).await {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(
                tool = %text::tool_label(tool_name),
                code = error.code(),
                causes = ?error.causes(),
                "tool call failed"
            );
            CallToolResult::structured_error(error_body(tool_name, arguments, &error))
        }
    }
}

fn error_body(tool_name: &str, arguments: Option<&Map<String, Value>>, error: &Error) -> Value {
    let mut body = error.to_json();
    let next_calls = specs::find(tool_name)
        .map(|spec| recovery::next_calls(spec, arguments, error))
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
    body
}

async fn dispatch(
    ctx: &ToolContext,
    tool_name: &str,
    arguments: Option<&Map<String, Value>>,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let Some(spec) = specs::find(tool_name) else {
        return Err(Error::UnknownTool {
            name: text::tool_label(tool_name),
        });
    };
    if let Some(switch) = specs::switch(spec)
        && !specs::enabled(spec, &ctx.settings)
    {
        return Err(Error::ToolDisabled {
            name: tool_name.to_owned(),
            switch,
        });
    }
    if spec
        .endpoint
        .is_some_and(|endpoint| endpoint.requires_key())
    {
        ctx.settings.require_api_key()?;
    }
    let deadline = Instant::now().checked_add(spec.call_deadline(&ctx.settings));
    match spec.kind {
        ToolKind::Search => {
            let endpoint = spec.endpoint.ok_or_else(|| {
                Error::Config(format!("tool {} has no upstream endpoint", spec.name))
            })?;
            search::search_from_args(ctx, endpoint, parse(arguments)?, deadline, cancellation)
                .await
        }
        ToolKind::Reviews => search::reviews(ctx, parse(arguments)?, cancellation).await,
        ToolKind::Lens => search::lens(ctx, parse(arguments)?, cancellation).await,
        ToolKind::Scrape => pages::scrape(ctx, parse(arguments)?, cancellation).await,
        ToolKind::Locations => pages::locations(ctx, parse(arguments)?, cancellation).await,
        ToolKind::Resolve => pages::resolve(ctx, parse(arguments)?, cancellation).await,
        ToolKind::Batch => {
            batch::reject_oversized_queries(arguments)?;
            batch::batch(ctx, parse(arguments)?, cancellation).await
        }
        ToolKind::Status => account::status(ctx, parse(arguments)?, cancellation).await,
        ToolKind::Usage => account::usage(ctx, parse(arguments)?, cancellation).await,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_budget_refusal_body_carries_typed_next_calls() {
        let arguments = serde_json::json!({"q": "cats", "num": 50});
        let body = error_body(
            "images",
            arguments.as_object(),
            &Error::BudgetRefused("2 credits".to_owned()),
        );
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

    #[tokio::test(flavor = "current_thread")]
    async fn a_held_ledger_lock_does_not_stall_the_async_thread() {
        let dir = std::env::temp_dir().join(format!("ownserp-reserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let profile = dir.join("profile.toml");
        std::fs::write(&profile, "session_budget_credits = 100\n").expect("profile");
        let settings = Settings::load(crate::config::Overrides {
            profile: Some(profile),
            ledger_dir: Some(dir.clone()),
            cache_ttl_secs: Some(0),
            ..crate::config::Overrides::default()
        })
        .expect("settings");
        let context = ToolContext::new(settings).expect("context");
        let path = context.ledger.path().to_owned();
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)
            .expect("holder");
        holder.try_lock().expect("exclusive lock");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let _ = holder.unlock();
        });

        let ticks = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = Arc::clone(&ticks);
        let ticker = tokio::spawn(async move {
            for _ in 0..40 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });

        let reservation = record::reserve_budget(&context, 1)
            .await
            .expect("reservation");
        let observed = ticks.load(std::sync::atomic::Ordering::Relaxed);
        assert!(reservation.is_some(), "a budget of 100 admits one credit");
        assert!(
            observed >= 5,
            "the async thread stalled while the file lock was held: {observed} ticks"
        );
        ticker.abort();
        let _ = releaser.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn keyed_context(
        label: &str,
        base_url: &str,
        cache_ttl_secs: u64,
    ) -> (ToolContext, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("ownserp-flight-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let profile = dir.join("profile.toml");
        std::fs::write(&profile, "").expect("profile");
        let settings = Settings::load_with_keychain(
            crate::config::Overrides {
                profile: Some(profile),
                ledger_dir: Some(dir.clone()),
                cache_ttl_secs: Some(cache_ttl_secs),
                ..crate::config::Overrides::default()
            },
            |name| (name == "SERPER_API_KEY").then(|| "test-key".to_owned()),
            || Ok(None),
        )
        .expect("settings");
        let context = ToolContext::with_base_url(settings, base_url).expect("context");
        (context, dir)
    }

    async fn slow_upstream(status: u16) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/search"))
            .respond_with(
                wiremock::ResponseTemplate::new(status)
                    .set_body_json(serde_json::json!({
                        "organic": [{"title": "first", "link": "https://a.example/", "position": 1}]
                    }))
                    .set_delay(std::time::Duration::from_millis(300)),
            )
            .mount(&server)
            .await;
        server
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
        ctx: &ToolContext,
        arguments: &Map<String, Value>,
    ) -> (CallToolResult, CallToolResult) {
        let (first_cancel, second_cancel) = (CancellationToken::new(), CancellationToken::new());
        tokio::join!(
            call(ctx, "search", Some(arguments), &first_cancel),
            call(ctx, "search", Some(arguments), &second_cancel),
        )
    }

    #[tokio::test]
    async fn identical_concurrent_searches_make_one_upstream_request() {
        for cache_ttl_secs in [0, 60] {
            let server = slow_upstream(200).await;
            let (ctx, dir) = keyed_context(
                &format!("shared-{cache_ttl_secs}"),
                &server.uri(),
                cache_ttl_secs,
            );
            let arguments = same_words();
            let (first, second) = two_concurrent_searches(&ctx, &arguments).await;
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
            let totals = ctx.ledger.totals().expect("totals");
            assert_eq!(totals.credits, 1, "ttl {cache_ttl_secs}");
            assert_eq!(totals.cache_hits, 1, "ttl {cache_ttl_secs}");
            if cache_ttl_secs == 0 {
                assert_eq!(ctx.cache.usage().0, 0, "a disabled cache must stay empty");
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn a_waiter_makes_its_own_call_when_the_first_call_fails() {
        let server = slow_upstream(400).await;
        let (ctx, dir) = keyed_context("fallback", &server.uri(), 60);
        let arguments = same_words();
        let (first, second) = two_concurrent_searches(&ctx, &arguments).await;
        assert_eq!(first.is_error, Some(true));
        assert_eq!(second.is_error, Some(true));
        let requests = server.received_requests().await.expect("recording");
        assert_eq!(requests.len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_cancelled_waiter_returns_at_once_while_the_first_call_finishes() {
        let server = slow_upstream(200).await;
        let (ctx, dir) = keyed_context("cancelled-waiter", &server.uri(), 0);
        let arguments = same_words();
        let waiter_cancel = CancellationToken::new();
        let leader_cancel = CancellationToken::new();
        let leader = call(&ctx, "search", Some(&arguments), &leader_cancel);
        let waiter = async {
            tokio::task::yield_now().await;
            let started = std::time::Instant::now();
            let cancel = waiter_cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                cancel.cancel();
            });
            let result = call(&ctx, "search", Some(&arguments), &waiter_cancel).await;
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
        assert!(
            waited < std::time::Duration::from_millis(250),
            "the waiter took {waited:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_cancelled_leader_hands_over_to_one_waiter_instead_of_all_of_them() {
        let server = slow_upstream(200).await;
        let (ctx, dir) = keyed_context("re-elect", &server.uri(), 0);
        let arguments = same_words();
        let leader_cancel = CancellationToken::new();
        let signal = leader_cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            signal.cancel();
        });
        let leader = call(&ctx, "search", Some(&arguments), &leader_cancel);
        let waiters = async {
            tokio::task::yield_now().await;
            let tokens: Vec<CancellationToken> = (0..4).map(|_| CancellationToken::new()).collect();
            let (first, second, third, fourth) = tokio::join!(
                call(&ctx, "search", Some(&arguments), &tokens[0]),
                call(&ctx, "search", Some(&arguments), &tokens[1]),
                call(&ctx, "search", Some(&arguments), &tokens[2]),
                call(&ctx, "search", Some(&arguments), &tokens[3]),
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
        let _ = std::fs::remove_dir_all(dir);
    }

    async fn redirect_upstream(resolve_status: u16, resolved_link: &str) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/search"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "organic": [{"title": "t", "link": "https://www.google.com/goto?url=CAESa", "position": 1}]
            })))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/resolve"))
            .respond_with(
                wiremock::ResponseTemplate::new(resolve_status).set_body_json(serde_json::json!({
                    "organic": [{"title": "t", "link": resolved_link, "position": 1}]
                })),
            )
            .mount(&server)
            .await;
        server
    }

    async fn searches_sent_for_two_calls(label: &str, server: &wiremock::MockServer) -> usize {
        let (ctx, dir) = keyed_context(label, &server.uri(), 60);
        let arguments = same_words();
        for _ in 0..2 {
            let result = call(&ctx, "search", Some(&arguments), &CancellationToken::new()).await;
            assert_ne!(result.is_error, Some(true), "{result:?}");
        }
        let requests = server.received_requests().await.expect("recording");
        let _ = std::fs::remove_dir_all(dir);
        requests
            .iter()
            .filter(|request| request.url.path() == "/search")
            .count()
    }

    #[tokio::test]
    async fn an_unresolved_result_is_not_cached() {
        let failed = redirect_upstream(500, "https://a.example/").await;
        assert_eq!(
            searches_sent_for_two_calls("resolve-failed", &failed).await,
            2
        );
        let unchanged = redirect_upstream(200, "https://www.google.com/goto?url=CAESa").await;
        assert_eq!(
            searches_sent_for_two_calls("resolve-unchanged", &unchanged).await,
            2
        );
        let resolved = redirect_upstream(200, "https://a.example/").await;
        assert_eq!(
            searches_sent_for_two_calls("resolve-done", &resolved).await,
            1,
            "a resolved result is cached as before"
        );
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
        let (ctx, dir) = keyed_context("free-failure", &server.uri(), 0);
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
            let result = call(&ctx, tool, Some(&arguments), &CancellationToken::new()).await;
            assert_eq!(result.is_error, Some(true), "{tool}");
        }
        let ledger = std::fs::read_to_string(ctx.ledger.path()).expect("ledger");
        for tool in ["resolve", "locations", "status"] {
            assert!(
                ledger.contains(&format!("\"tool\":\"{tool}\"")),
                "{tool} failure is missing from the ledger: {ledger}"
            );
        }
        assert_eq!(ledger.matches("\"status\":\"error:").count(), 3, "{ledger}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
