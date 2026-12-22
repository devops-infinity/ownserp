use std::ops::Deref;

use ownserp_core::{Settings, ToolContext, call_tool};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::common::{ScratchDir, no_env, settings_in};

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) struct Scoped {
    context: ToolContext,
    _scratch: ScratchDir,
}

impl Deref for Scoped {
    type Target = ToolContext;

    fn deref(&self) -> &ToolContext {
        &self.context
    }
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn tool_context(label: &str, base_url: &str, cache_ttl_secs: u64) -> Scoped {
    context_with(label, base_url, cache_ttl_secs, false)
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn context_with(
    label: &str,
    base_url: &str,
    cache_ttl_secs: u64,
    enable_batch: bool,
) -> Scoped {
    let scratch = ScratchDir::new(label);
    let settings = settings_in(&scratch, test_key, |overrides| {
        let mut built = overrides;
        built.cache_ttl_secs = Some(cache_ttl_secs);
        built.enable_batch = Some(enable_batch);
        built
    })
    .expect("settings load");
    connected(scratch, settings, Some(base_url))
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn context_with_profile(label: &str, base_url: &str, profile_text: &str) -> Scoped {
    let scratch = ScratchDir::new(label);
    std::fs::write(scratch.profile(), profile_text).expect("profile");
    let settings = settings_in(&scratch, test_key, |overrides| overrides).expect("settings");
    connected(scratch, settings, Some(base_url))
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn keyless_context(label: &str, base_url: Option<&str>) -> Scoped {
    let scratch = ScratchDir::new(label);
    let settings = settings_in(&scratch, no_env, |overrides| overrides).expect("settings load");
    connected(scratch, settings, base_url)
}

#[allow(dead_code, reason = "some test binaries never call it")]
fn test_key(name: &str) -> Option<String> {
    (name == "SERPER_API_KEY").then(|| "test-key".to_owned())
}

#[allow(dead_code, reason = "some test binaries never call it")]
fn connected(scratch: ScratchDir, settings: Settings, base_url: Option<&str>) -> Scoped {
    let context = match base_url {
        Some(base_url) => ToolContext::with_base_url(settings, base_url),
        None => ToolContext::new(settings),
    }
    .expect("context");
    Scoped {
        context,
        _scratch: scratch,
    }
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) const RECORDED_SEARCH: &str = include_str!("../fixtures/search.json");

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn fixture() -> Value {
    serde_json::from_str(RECORDED_SEARCH).expect("recorded fixture")
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn arguments(value: Value) -> Map<String, Value> {
    value.as_object().expect("object arguments").clone()
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn result_json(result: &impl serde::Serialize) -> Value {
    serde_json::to_value(result).expect("result serializes")
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn error_code(value: &Value) -> Option<&str> {
    value
        .get("structuredContent")
        .and_then(|body| body.get("code"))
        .and_then(Value::as_str)
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn error_message(value: &Value) -> &str {
    value
        .pointer("/structuredContent/message")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) async fn call(context: &ToolContext, tool: &str, args: Value) -> Value {
    let args = arguments(args);
    let result = call_tool(context, tool, Some(&args), &CancellationToken::new()).await;
    result_json(&result)
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) async fn mount(
    server: &MockServer,
    verb: &str,
    route: &str,
    response: ResponseTemplate,
) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(response)
        .mount(server)
        .await;
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) async fn serve(verb: &str, route: &str, response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    mount(&server, verb, route, response).await;
    server
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn assert_settled(context: &ToolContext, credits: u64) {
    let totals = context.ledger().totals().expect("totals");
    assert_eq!(totals.credits, credits);
    assert_eq!(
        context.ledger().pending(),
        0,
        "no reservation may stay held"
    );
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn remedy_text(value: &Value) -> &str {
    value
        .pointer("/structuredContent/remedy")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn retryable(value: &Value) -> Option<bool> {
    value
        .pointer("/structuredContent/isRetryable")
        .and_then(Value::as_bool)
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn note_with_code<'a>(body: &'a Value, code: &str) -> Option<&'a Value> {
    body.pointer("/structuredContent/notes")
        .and_then(Value::as_array)
        .and_then(|notes| {
            notes
                .iter()
                .find(|note| note.get("code").and_then(Value::as_str) == Some(code))
        })
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn note_text<'a>(note: &'a Value, field: &str) -> &'a str {
    note.get(field).and_then(Value::as_str).unwrap_or_default()
}
