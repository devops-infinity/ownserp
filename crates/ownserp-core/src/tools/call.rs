use std::sync::Arc;
use std::time::Instant;

use hmac::{Hmac, KeyInit, Mac};
use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretBox};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use sha2::Sha256;
use tokio_util::sync::CancellationToken;

use crate::cache::{Joined, ResponseCache};
use crate::client::SerperClient;
use crate::config::Settings;
use crate::cost::{BATCH_MULTIPLIER, Endpoint, usd_for_call, usd_for_credits};
use crate::error::{Error, Result, json};
use crate::ledger::{CallRecord, CallStatus, Ledger, Reservation};
use crate::projection::{self, SearchSections};
use crate::response::{
    BatchEntry, BatchOutput, CostInfo, Envelope, HealthOutput, ListOutput, ResolveOutput,
    ScrapeOutput, SessionOutput, ToolUsage,
};
use crate::tools::args::{
    BatchArgs, HealthArgs, LensArgs, LocationsArgs, MAX_BATCH_QUERIES, ResolveArgs, ReviewsArgs,
    ScrapeArgs, SearchArgs, SessionArgs,
};
use crate::tools::recovery;
use crate::tools::specs::{self, ToolKind};
use crate::types::{Preset, TextMode};

pub struct ToolContext {
    #[doc(hidden)]
    pub client: SerperClient,
    #[doc(hidden)]
    pub settings: Settings,
    #[doc(hidden)]
    pub ledger: Ledger,
    #[doc(hidden)]
    pub cache: ResponseCache,
    hash_key: SecretBox<[u8; 32]>,
}

impl ToolContext {
    pub fn new(settings: Settings) -> Result<Self> {
        let client = SerperClient::new(&settings)?;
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

    fn args_hash(&self, body: &Value) -> Result<String> {
        args_hash(&self.hash_key, body)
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
                tool = %tool_name.chars().filter(|character| !character.is_control()).take(64).collect::<String>(),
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
            name: tool_name
                .chars()
                .filter(|character| !character.is_control())
                .take(64)
                .collect(),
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
    match (spec.kind, spec.endpoint) {
        (ToolKind::Search, Some(endpoint)) => {
            search_from_args(ctx, endpoint, parse(arguments)?, deadline, cancellation).await
        }
        (ToolKind::Reviews, _) => reviews(ctx, parse(arguments)?, cancellation).await,
        (ToolKind::Lens, _) => lens(ctx, parse(arguments)?, cancellation).await,
        (ToolKind::Scrape, _) => scrape(ctx, parse(arguments)?, cancellation).await,
        (ToolKind::Locations, _) => locations(ctx, parse(arguments)?, cancellation).await,
        (ToolKind::Resolve, _) => resolve(ctx, parse(arguments)?, cancellation).await,
        (ToolKind::Batch, _) => {
            reject_oversized_queries(arguments)?;
            batch(ctx, parse(arguments)?, cancellation).await
        }
        (ToolKind::Status, _) => health(ctx, parse(arguments)?).await,
        (ToolKind::Usage, _) => session_totals(ctx, parse(arguments)?).await,
        (ToolKind::Search, None) => Err(Error::Config(format!(
            "tool {tool_name} has no upstream endpoint"
        ))),
    }
}

fn parse<T: DeserializeOwned + JsonSchema + 'static>(
    arguments: Option<&Map<String, Value>>,
) -> Result<T> {
    let empty = Map::new();
    let object = arguments.unwrap_or(&empty);
    <T as serde::Deserialize>::deserialize(object).map_err(|error| {
        Error::InvalidArgs(describe_argument_error::<T>(
            &Value::Object(object.clone()),
            &error,
        ))
    })
}

const SECRET_MARKERS: &[&str] = &[
    "key",
    "token",
    "password",
    "passwd",
    "secret",
    "cookie",
    "authorization",
    "credential",
];
const SERDE_DATA_ERRORS: &[&str] = &[
    "invalid type:",
    "invalid value:",
    "invalid length",
    "unknown variant",
];

struct Culprit {
    path: String,
    value: Option<Value>,
    schema: Value,
    error: String,
    allowed: Option<Vec<String>>,
}

fn describe_argument_error<T: DeserializeOwned + JsonSchema + 'static>(
    arguments: &Value,
    error: &serde_json::Error,
) -> String {
    let root = rmcp::handler::server::tool::schema_for_input::<T>()
        .map(|schema| Value::Object(schema.as_ref().clone()))
        .unwrap_or(Value::Null);
    let text = error.to_string();
    let line = match locate::<T>(arguments, &root) {
        Some(culprit) => explain(&culprit),
        None => explain_unlocated(&text, &root),
    };
    projection::cap(&projection::sanitize(&line), 400).0
}

fn locate<T: DeserializeOwned>(arguments: &Value, root: &Value) -> Option<Culprit> {
    let members = arguments.as_object()?;
    let properties = root.get("properties").and_then(Value::as_object);
    let required = required_names(root);
    for (key, value) in members {
        let property = properties.and_then(|known| known.get(key));
        let error = lone_error::<T>(key, value.clone(), &required);
        let unknown = match properties {
            Some(_) => property.is_none(),
            None => error
                .as_deref()
                .is_some_and(|text| text.starts_with("unknown field")),
        };
        if unknown {
            return Some(Culprit {
                path: shown_name(key),
                value: None,
                schema: Value::Null,
                error: String::new(),
                allowed: Some(property_names(root)),
            });
        }
        let Some(error) = error else {
            continue;
        };
        let schema = property.map_or(Value::Null, |node| resolve_schema(root, node).clone());
        if let Some(culprit) = locate_list_culprit::<T>(key, value, &schema, root, &required) {
            return Some(culprit);
        }
        return Some(Culprit {
            path: shown_name(key),
            value: Some(value.clone()),
            schema,
            error,
            allowed: None,
        });
    }
    None
}

fn lone_error<T: DeserializeOwned>(key: &str, value: Value, required: &[String]) -> Option<String> {
    let mut lone = Map::new();
    lone.insert(key.to_owned(), value);
    let error = serde_json::from_value::<T>(Value::Object(lone))
        .err()?
        .to_string();
    let other_argument_missing = quoted_after(&error, "missing field `")
        .is_some_and(|name| name != key && required.contains(&name));
    (!other_argument_missing).then_some(error)
}

fn locate_list_culprit<T: DeserializeOwned>(
    key: &str,
    list: &Value,
    schema: &Value,
    root: &Value,
    required: &[String],
) -> Option<Culprit> {
    let items = list.as_array()?;
    let item_schema = schema
        .get("items")
        .map_or(Value::Null, |node| resolve_schema(root, node).clone());
    let item_properties = item_schema.get("properties").and_then(Value::as_object);
    for (index, item) in items.iter().enumerate() {
        let Some(item_error) = lone_error::<T>(key, Value::Array(vec![item.clone()]), required)
        else {
            continue;
        };
        let item_path = format!("{}[{index}]", shown_name(key));
        if let Some(fields) = item.as_object() {
            for (field, field_value) in fields {
                let path = format!("{item_path}.{}", shown_name(field));
                let property = item_properties.and_then(|known| known.get(field));
                if item_properties.is_some() && property.is_none() {
                    return Some(Culprit {
                        path,
                        value: None,
                        schema: Value::Null,
                        error: String::new(),
                        allowed: Some(property_names(&item_schema)),
                    });
                }
                let mut lone_field = Map::new();
                lone_field.insert(field.clone(), field_value.clone());
                let mut lone = Map::new();
                lone.insert(
                    key.to_owned(),
                    Value::Array(vec![Value::Object(lone_field)]),
                );
                let Err(field_error) = serde_json::from_value::<T>(Value::Object(lone)) else {
                    continue;
                };
                let field_error = field_error.to_string();
                if field_error.starts_with("missing field") {
                    continue;
                }
                return Some(Culprit {
                    path,
                    value: Some(field_value.clone()),
                    schema: property.map_or(Value::Null, |node| resolve_schema(root, node).clone()),
                    error: field_error,
                    allowed: None,
                });
            }
        }
        return Some(Culprit {
            path: item_path,
            value: Some(item.clone()),
            schema: item_schema,
            error: item_error,
            allowed: None,
        });
    }
    None
}

fn explain(culprit: &Culprit) -> String {
    if let Some(allowed) = &culprit.allowed {
        return unknown_argument(&culprit.path, allowed);
    }
    if let Some(name) = quoted_after(&culprit.error, "missing field `") {
        return format!("{} is missing its required {name}", culprit.path);
    }
    let secret = looks_secret(&culprit.path);
    let expected = expectation(&culprit.schema);
    let got = culprit
        .value
        .as_ref()
        .map_or_else(String::new, |value| shown_value(value, secret));
    if SERDE_DATA_ERRORS
        .iter()
        .any(|prefix| culprit.error.starts_with(prefix))
    {
        return format!("{} must be {expected}; got {got}", culprit.path);
    }
    if secret {
        return format!("{} was refused; it must be {expected}", culprit.path);
    }
    let reason = culprit
        .error
        .strip_prefix("invalid arguments: ")
        .unwrap_or(&culprit.error);
    let leaf = culprit
        .path
        .rsplit(['.', '['])
        .next()
        .unwrap_or(&culprit.path);
    if reason.starts_with(leaf) {
        reason.to_owned()
    } else {
        format!("{}: {reason}", culprit.path)
    }
}

fn explain_unlocated(text: &str, root: &Value) -> String {
    if let Some(name) = quoted_after(text, "missing field `") {
        return format!("missing required argument {}", shown_name(&name));
    }
    if let Some(name) = quoted_after(text, "unknown field `") {
        return unknown_argument(&shown_name(&name), &property_names(root));
    }
    match text.split_once(", expected ") {
        Some((_, expected)) => format!("an argument has the wrong type; expected {expected}"),
        None => "the arguments do not match the tool's input schema".to_owned(),
    }
}

fn unknown_argument(path: &str, allowed: &[String]) -> String {
    if allowed.is_empty() {
        format!("unknown argument {path}; this tool takes no arguments")
    } else {
        format!(
            "unknown argument {path}; use one of: {}",
            allowed.join(", ")
        )
    }
}

fn expectation(schema: &Value) -> String {
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        let names: Vec<&str> = options.iter().filter_map(Value::as_str).collect();
        return format!("one of {}", names.join(", "));
    }
    let bound = |name: &str| schema.get(name).and_then(Value::as_u64);
    let kind = schema_type(schema);
    match kind.as_deref() {
        Some("integer") => match (bound("minimum"), bound("maximum")) {
            (Some(min), Some(max)) if max < u64::from(u32::MAX) => {
                format!("a whole number from {min} to {max}")
            }
            (Some(min), _) => format!("a whole number of at least {min}"),
            _ => "a whole number".to_owned(),
        },
        Some("number") => "a number".to_owned(),
        Some("boolean") => "true or false".to_owned(),
        Some("string") => match (bound("minLength"), bound("maxLength")) {
            (Some(min), Some(max)) if min == max => format!("text of exactly {max} characters"),
            (_, Some(max)) => format!("text of up to {max} characters"),
            _ => "text".to_owned(),
        },
        Some("array") => match (bound("minItems"), bound("maxItems")) {
            (Some(min), Some(max)) => format!("a list of {min} to {max} items"),
            _ => "a list".to_owned(),
        },
        Some("object") => "an object".to_owned(),
        _ => "a valid value".to_owned(),
    }
}

fn schema_type(schema: &Value) -> Option<String> {
    match schema.get("type")? {
        Value::String(kind) => Some(kind.clone()),
        Value::Array(kinds) => kinds
            .iter()
            .filter_map(Value::as_str)
            .find(|kind| *kind != "null")
            .map(str::to_owned),
        _ => None,
    }
}

fn shown_value(value: &Value, secret: bool) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(_) if secret => "a boolean".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(_) if secret => "a number".to_owned(),
        Value::Number(number) => number.to_string(),
        Value::String(_) if secret => "a string".to_owned(),
        Value::String(text) => {
            format!("\"{}\"", projection::cap(&projection::sanitize(text), 40).0)
        }
        Value::Array(items) => format!("a list of {} items", items.len()),
        Value::Object(_) => "an object".to_owned(),
    }
}

fn looks_secret(path: &str) -> bool {
    let normalized: String = path
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    SECRET_MARKERS
        .iter()
        .any(|marker| normalized.contains(marker))
}

fn shown_name(name: &str) -> String {
    projection::cap(&projection::sanitize(name), 64).0
}

fn quoted_after(text: &str, prefix: &str) -> Option<String> {
    let rest = text.strip_prefix(prefix)?;
    rest.split_once('`').map(|(name, _)| name.to_owned())
}

fn required_names(schema: &Value) -> Vec<String> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn property_names(schema: &Value) -> Vec<String> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default()
}

fn resolve_schema<'a>(root: &'a Value, node: &'a Value) -> &'a Value {
    let mut current = node;
    for _ in 0..8 {
        if let Some(reference) = current.get("$ref").and_then(Value::as_str) {
            match reference
                .strip_prefix("#/$defs/")
                .and_then(|name| root.get("$defs")?.get(name))
            {
                Some(target) => current = target,
                None => break,
            }
        } else if let Some(options) = current
            .get("anyOf")
            .or_else(|| current.get("oneOf"))
            .and_then(Value::as_array)
        {
            match options
                .iter()
                .find(|option| option.get("type").and_then(Value::as_str) != Some("null"))
            {
                Some(option) => current = option,
                None => break,
            }
        } else {
            break;
        }
    }
    current
}

fn reject_oversized_queries(arguments: Option<&Map<String, Value>>) -> Result<()> {
    let Some(queries) = arguments
        .and_then(|map| map.get("queries"))
        .and_then(Value::as_array)
    else {
        return Ok(());
    };
    if queries.len() > MAX_BATCH_QUERIES {
        return Err(Error::InvalidArgs(format!(
            "queries holds {} items, above the {MAX_BATCH_QUERIES} limit",
            queries.len()
        )));
    }
    Ok(())
}

async fn search_from_args(
    ctx: &ToolContext,
    endpoint: Endpoint,
    args: SearchArgs,
    deadline: Option<Instant>,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let resolve_links = args
        .resolve_links
        .unwrap_or_else(|| ctx.settings.auto_resolve_links());
    let mut body = args.body(endpoint, ctx.settings.default_freshness())?;
    if resolve_links && let Some(object) = body.as_object_mut() {
        object.insert("resolveLinks".to_owned(), Value::Bool(false));
    }
    let plan = SearchPlan {
        endpoint,
        body,
        preset: args.preset(),
        mode: args.text_mode(),
        credits: endpoint.estimated_cost(args.num).get(),
        cache: if args.tbs.is_none() {
            CachePolicy::Use
        } else {
            CachePolicy::Bypass
        },
        links: if resolve_links {
            LinkPolicy::Resolve
        } else {
            LinkPolicy::Keep
        },
        deadline,
    };
    search_and_record(ctx, plan, cancellation).await
}

async fn resolve_in_place(
    ctx: &ToolContext,
    raw: &mut Value,
    deadline: Option<Instant>,
    cancellation: &CancellationToken,
) -> bool {
    if !projection::holds_goto_link(raw) {
        return true;
    }
    let remaining = deadline.map_or(ctx.client.default_timeout(), |deadline| {
        deadline.saturating_duration_since(Instant::now())
    });
    let timeout = ctx.client.default_timeout().min(remaining);
    if timeout.is_zero() {
        tracing::warn!("no time was left in the call deadline to resolve the redirect links");
        return false;
    }
    let outcome = tokio::time::timeout(
        timeout,
        ctx.client
            .post_within(Endpoint::Resolve, &*raw, timeout, cancellation),
    )
    .await;
    match outcome {
        Ok(Ok(resolved)) => {
            let adopted = projection::adopt_resolved_links(raw, &resolved);
            if adopted == 0 {
                tracing::warn!("the response held a Google link that resolve did not replace");
            }
            adopted > 0
        }
        Ok(Err(error)) => {
            tracing::warn!(%error, "the redirect links could not be resolved before answering");
            false
        }
        Err(_) => {
            tracing::warn!("the redirect links were not resolved within the call deadline");
            false
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CachePolicy {
    Use,
    Bypass,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkPolicy {
    Resolve,
    Keep,
}

struct SearchPlan {
    endpoint: Endpoint,
    body: Value,
    preset: Preset,
    mode: TextMode,
    credits: u32,
    cache: CachePolicy,
    links: LinkPolicy,
    deadline: Option<Instant>,
}

async fn search_and_record(
    ctx: &ToolContext,
    plan: SearchPlan,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let SearchPlan {
        endpoint,
        body,
        preset,
        mode,
        credits,
        cache,
        links,
        deadline,
    } = plan;
    let cacheable = cache == CachePolicy::Use;
    let started = Instant::now();
    let hashed = ctx.args_hash(&body)?;
    let key = cache_key(endpoint.tool_name(), &hashed);
    let cached = if cacheable { ctx.cache.get(&key) } else { None };
    let mut _reservation: Option<Reservation> = None;
    let (raw, cache_age) = match cached {
        Some((raw, age)) => (raw, Some(age)),
        None => match ctx.cache.join_flight(&key, cancellation).await? {
            Joined::Shared(raw) => (raw, Some(0)),
            Joined::Lead(lead) => {
                let rechecked = if cacheable { ctx.cache.get(&key) } else { None };
                if let Some((raw, age)) = rechecked {
                    lead.finish(&raw);
                    (raw, Some(age))
                } else {
                    _reservation = reserve_budget(ctx, credits).await?;
                    let attempt = Attempt {
                        tool: endpoint.tool_name(),
                        endpoint: endpoint.path(),
                        args_hash: &hashed,
                        credits,
                        started,
                    };
                    let outcome = ctx.client.post(endpoint, &body, cancellation).await;
                    let mut raw = recorded(ctx, &attempt, outcome).await?;
                    let storable = links == LinkPolicy::Keep
                        || resolve_in_place(ctx, &mut raw, deadline, cancellation).await;
                    let raw = Arc::new(raw);
                    if cacheable
                        && storable
                        && let Err(error) = ctx.cache.put(key, Arc::clone(&raw))
                    {
                        tracing::warn!(%error, "the response could not be cached");
                    }
                    lead.finish(&raw);
                    (raw, None)
                }
            }
        },
    };
    let reported_credits = raw
        .get("credits")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());
    let charged = if cache_age.is_some() {
        0
    } else {
        reported_credits.unwrap_or(credits)
    };
    let record = CallRecord {
        tool: endpoint.tool_name().to_owned(),
        endpoint: endpoint.path().to_owned(),
        args_hash: hashed,
        credits_estimated: if cache_age.is_some() { 0 } else { credits },
        credits_actual: if cache_age.is_some() {
            None
        } else {
            reported_credits
        },
        batch_multiplier: 1,
        cache_hit: cache_age.is_some(),
        ..CallRecord::default()
    };
    let prepared: Result<(Value, usize, Option<String>, Option<String>)> = (|| {
        let projection = project(endpoint, &raw, preset)?;
        Ok((
            projection.envelope,
            projection.result_count,
            projection.top_title,
            projection.next_token,
        ))
    })();
    let (envelope, result_count, top_title, next_token) = match prepared {
        Ok(parts) => parts,
        Err(error) => {
            append_call_or_log(
                ctx,
                CallRecord {
                    duration_ms: elapsed_ms(started),
                    status: CallStatus::of_error(&error).to_string(),
                    ..record
                },
                _reservation.take(),
            )
            .await;
            return Err(error);
        }
    };
    let baseline = serde_json::to_vec(&raw)
        .map_err(json("measuring a result"))?
        .len();
    let fitted = projection::fit_to_budget(envelope, projection::MAX_RESULT_BYTES);
    let emitted = serde_json::to_vec(&fitted)
        .map_err(json("measuring a result"))?
        .len();
    let tokens = (emitted / 4) as u64;
    let saved = ((baseline / 4) as u64).saturating_sub(tokens);
    append_call_or_log(
        ctx,
        CallRecord {
            duration_ms: elapsed_ms(started),
            status: if cache_age.is_some() {
                CallStatus::Cache
            } else {
                CallStatus::Ok
            }
            .to_string(),
            response_bytes: emitted as u64,
            tokens,
            tokens_saved: saved,
            ..record
        },
        _reservation.take(),
    )
    .await;
    let cost = cost_info(ctx, charged, cache_age);
    let mut fitted = fitted;
    set_cost(&mut fitted, &cost)?;
    let fitted = projection::fit_to_budget(fitted, projection::MAX_RESULT_BYTES);
    let delivered = fitted
        .get("results")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(result_count);
    let top = first_title(&fitted).or(top_title);
    let clipped = fitted
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = match mode {
        TextMode::Full => {
            serde_json::to_string(&fitted).map_err(json("writing a result as text"))?
        }
        TextMode::Summary => {
            let mut line = projection::summary_text(delivered, top.as_deref(), charged, cost.usd);
            if clipped {
                line.push_str(
                    "; clipped to fit the response budget: lower num, narrow the query, or use fields=minimal to see the rest",
                );
            }
            if let Some(token) = next_token.as_deref() {
                let token = crate::projection::cap(&crate::projection::sanitize(token), 64).0;
                line.push_str(&format!("; next page token: {token}"));
            }
            if cache_age.is_some() {
                line.push_str("; served from cache");
            }
            line
        }
    };
    Ok(tool_result(fitted, text))
}

struct Projection {
    envelope: Value,
    result_count: usize,
    top_title: Option<String>,
    next_token: Option<String>,
}

fn project(endpoint: Endpoint, raw: &Value, preset: Preset) -> Result<Projection> {
    let sections = projection::search_sections(raw, preset);
    let mut truncated = sections.truncated;
    let (envelope, result_count, top_title, cut) = match endpoint {
        Endpoint::Search => {
            let (items, cut) = projection::organic(raw, preset);
            let top = items.first().and_then(|item| item.title.clone());
            let envelope = with_sections(Envelope::new(items, placeholder_cost()), sections)?;
            let count = result_count(&envelope);
            (envelope, count, top, cut)
        }
        Endpoint::Images => {
            list_projection(projection::images(raw, preset), |item| item.title.clone())?
        }
        Endpoint::News => {
            list_projection(projection::news(raw, preset), |item| item.title.clone())?
        }
        Endpoint::Places | Endpoint::Maps => {
            list_projection(projection::places(raw, preset), |item| item.title.clone())?
        }
        Endpoint::Videos => {
            list_projection(projection::videos(raw, preset), |item| item.title.clone())?
        }
        Endpoint::Shopping => {
            list_projection(projection::shopping(raw, preset), |item| item.title.clone())?
        }
        Endpoint::Scholar => {
            list_projection(projection::scholar(raw, preset), |item| item.title.clone())?
        }
        Endpoint::Patents => {
            list_projection(projection::patents(raw, preset), |item| item.title.clone())?
        }
        Endpoint::Autocomplete => list_projection((projection::suggestions(raw), false), |item| {
            Some(item.value.clone())
        })?,
        Endpoint::Reviews => {
            list_projection(projection::reviews(raw, preset), |item| item.title.clone())?
        }
        Endpoint::Lens => {
            list_projection(projection::lens(raw, preset), |item| item.title.clone())?
        }
        Endpoint::Locations => list_projection((projection::locations(raw), false), |item| {
            item.canonical_name.clone()
        })?,
        Endpoint::Scrape | Endpoint::Resolve => {
            return Err(Error::InvalidArgs(format!(
                "{} is not a search family endpoint",
                endpoint.tool_name()
            )));
        }
    };
    truncated |= cut;
    let next_token = raw
        .get("nextPageToken")
        .and_then(Value::as_str)
        .map(crate::projection::sanitize);
    let mut envelope = envelope;
    if let Some(token) = &next_token
        && let Some(object) = envelope.as_object_mut()
    {
        object.insert("nextPageToken".to_owned(), Value::String(token.clone()));
    }
    if truncated && let Some(object) = envelope.as_object_mut() {
        object.insert("truncated".to_owned(), Value::Bool(true));
    }
    Ok(Projection {
        envelope,
        result_count,
        top_title,
        next_token,
    })
}

fn list_projection<T: Serialize>(
    (items, cut): (Vec<T>, bool),
    top_of: impl Fn(&T) -> Option<String>,
) -> Result<(Value, usize, Option<String>, bool)> {
    let top = items.first().and_then(top_of);
    let envelope = serde_json::to_value(ListOutput::new(items, placeholder_cost()))
        .map_err(json("shaping a result"))?;
    let count = result_count(&envelope);
    Ok((envelope, count, top, cut))
}

fn with_sections<T: Serialize>(envelope: Envelope<T>, sections: SearchSections) -> Result<Value> {
    let mut envelope = envelope;
    envelope.knowledge_graph = sections.knowledge_graph;
    envelope.answer_box = sections.answer_box;
    envelope.people_also_ask = sections.people_also_ask;
    envelope.related_searches = sections.related_searches;
    envelope.search_parameters = sections.search_parameters;
    envelope.truncated |= sections.truncated;
    serde_json::to_value(envelope).map_err(json("shaping a result"))
}

fn result_count(envelope: &Value) -> usize {
    envelope
        .get("results")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

fn first_title(envelope: &Value) -> Option<String> {
    envelope
        .get("results")
        .and_then(Value::as_array)
        .and_then(|results| results.first())
        .and_then(|first| first.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn placeholder_cost() -> CostInfo {
    CostInfo {
        credits: 0,
        usd: None,
        session_credits: 0,
        session_usd: None,
        cache_hit: None,
        cached_age_secs: None,
    }
}

fn set_cost(envelope: &mut Value, cost: &CostInfo) -> Result<()> {
    let object = envelope
        .as_object_mut()
        .ok_or_else(|| Error::Projection("envelope is not a JSON object".into()))?;
    object.insert(
        "cost".to_owned(),
        serde_json::to_value(cost).map_err(json("shaping a result"))?,
    );
    Ok(())
}

async fn reviews(
    ctx: &ToolContext,
    args: ReviewsArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let plan = SearchPlan {
        endpoint: Endpoint::Reviews,
        body: args.body()?,
        preset: args.preset(),
        mode: args.text_mode(),
        credits: Endpoint::Reviews.base_cost().get(),
        cache: CachePolicy::Bypass,
        links: LinkPolicy::Keep,
        deadline: None,
    };
    search_and_record(ctx, plan, cancellation).await
}

async fn lens(
    ctx: &ToolContext,
    args: LensArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let plan = SearchPlan {
        endpoint: Endpoint::Lens,
        body: args.body()?,
        preset: args.preset(),
        mode: args.text_mode(),
        credits: Endpoint::Lens.base_cost().get(),
        cache: CachePolicy::Bypass,
        links: LinkPolicy::Keep,
        deadline: None,
    };
    search_and_record(ctx, plan, cancellation).await
}

async fn scrape(
    ctx: &ToolContext,
    args: ScrapeArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let body = args.body()?;
    let hashed = ctx.args_hash(&body)?;
    let attempt = crate::cost::SCRAPE_RESERVATION_CREDITS;
    let mut _reservation = reserve_budget(ctx, attempt).await?;
    let started = Instant::now();
    let outcome = ctx.client.post(Endpoint::Scrape, &body, cancellation).await;
    let raw = recorded(
        ctx,
        &Attempt {
            tool: "scrape",
            endpoint: Endpoint::Scrape.path(),
            args_hash: &hashed,
            credits: attempt,
            started,
        },
        outcome,
    )
    .await?;
    let preset = args.preset();
    let content = projection::scrape_content(&raw, preset);
    let actual = content.credits;
    let output = ScrapeOutput {
        markdown: content.markdown,
        text: content.text,
        title: content.title,
        credits: content.credits,
        images: content.images,
        links: content.links,
        videos: content.videos,
        truncated: content.truncated,
        cost: placeholder_cost(),
    };
    let mut payload = serde_json::to_value(&output).map_err(json("shaping a result"))?;
    payload = projection::fit_to_budget(payload, projection::MAX_RESULT_BYTES);
    let serialized = serde_json::to_vec(&payload).map_err(json("measuring a result"))?;
    append_call_or_log(
        ctx,
        CallRecord {
            tool: "scrape".to_owned(),
            endpoint: Endpoint::Scrape.path().to_owned(),
            args_hash: hashed,
            credits_estimated: actual.unwrap_or(attempt),
            credits_actual: actual,
            batch_multiplier: 1,
            duration_ms: elapsed_ms(started),
            status: CallStatus::Ok.to_string(),
            response_bytes: serialized.len() as u64,
            tokens: (serialized.len() / 4) as u64,
            tokens_saved: 0,
            cache_hit: false,
        },
        _reservation.take(),
    )
    .await;
    let cost = cost_info(ctx, actual.unwrap_or(attempt), None);
    set_cost(&mut payload, &cost)?;
    let payload = projection::fit_to_budget(payload, projection::MAX_RESULT_BYTES);
    let text = match args.text_mode() {
        TextMode::Full => {
            serde_json::to_string(&payload).map_err(json("writing a result as text"))?
        }
        TextMode::Summary => {
            let chars = output
                .markdown
                .as_ref()
                .map_or(0, |text| text.chars().count());
            format!(
                "{chars} markdown characters; cost: {} credits ({})",
                cost.credits,
                usd_text(cost.usd)
            )
        }
    };
    Ok(tool_result(payload, text))
}

async fn locations(
    ctx: &ToolContext,
    args: LocationsArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let query = args.query()?;
    let started = Instant::now();
    let pairs = Value::Array(
        query
            .iter()
            .map(|(key, value)| Value::String(format!("{key}={value}")))
            .collect(),
    );
    let hashed = ctx.args_hash(&pairs)?;
    let outcome = ctx
        .client
        .get(Endpoint::Locations, &query, cancellation)
        .await;
    let raw = recorded(
        ctx,
        &Attempt {
            tool: "locations",
            endpoint: Endpoint::Locations.path(),
            args_hash: &hashed,
            credits: 0,
            started,
        },
        outcome,
    )
    .await?;
    let items = projection::locations(&raw);
    let top = items.first().and_then(|item| item.canonical_name.clone());
    let mut envelope = serde_json::to_value(Envelope::new(items, placeholder_cost()))
        .map_err(json("shaping a result"))?;
    append_call_or_log(
        ctx,
        CallRecord {
            tool: "locations".to_owned(),
            endpoint: Endpoint::Locations.path().to_owned(),
            args_hash: hashed,
            credits_estimated: 0,
            credits_actual: Some(0),
            batch_multiplier: 1,
            duration_ms: elapsed_ms(started),
            status: CallStatus::Ok.to_string(),
            response_bytes: serde_json::to_vec(&envelope)
                .map_err(json("measuring a result"))?
                .len() as u64,
            tokens: 0,
            tokens_saved: 0,
            cache_hit: false,
        },
        None,
    )
    .await;
    let cost = cost_info(ctx, 0, None);
    set_cost(&mut envelope, &cost)?;
    let envelope = projection::fit_to_budget(envelope, projection::MAX_RESULT_BYTES);
    let text = projection::summary_text(result_count(&envelope), top.as_deref(), 0, Some(0.0));
    Ok(tool_result(envelope, text))
}

async fn resolve(
    ctx: &ToolContext,
    args: ResolveArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let body = args.body()?;
    let hashed = ctx.args_hash(&body)?;
    let started = Instant::now();
    let outcome = ctx
        .client
        .post(Endpoint::Resolve, &body, cancellation)
        .await;
    let raw = recorded(
        ctx,
        &Attempt {
            tool: "resolve",
            endpoint: Endpoint::Resolve.path(),
            args_hash: &hashed,
            credits: 0,
            started,
        },
        outcome,
    )
    .await?;
    let (items, retry_after) = projection::resolved_links(&raw, &args.links);
    let count = items.len();
    let top = items.iter().find_map(|item| item.resolved.clone());
    let output = ResolveOutput {
        results: items,
        retry_after,
        cost: placeholder_cost(),
        truncated: false,
    };
    let mut envelope = serde_json::to_value(output).map_err(json("shaping a result"))?;
    append_call_or_log(
        ctx,
        CallRecord {
            tool: "resolve".to_owned(),
            endpoint: Endpoint::Resolve.path().to_owned(),
            args_hash: hashed,
            credits_estimated: 0,
            credits_actual: Some(0),
            batch_multiplier: 1,
            duration_ms: elapsed_ms(started),
            status: CallStatus::Ok.to_string(),
            response_bytes: serde_json::to_vec(&envelope)
                .map_err(json("measuring a result"))?
                .len() as u64,
            tokens: 0,
            tokens_saved: 0,
            cache_hit: false,
        },
        None,
    )
    .await;
    let cost = cost_info(ctx, 0, None);
    set_cost(&mut envelope, &cost)?;
    let envelope = projection::fit_to_budget(envelope, projection::MAX_RESULT_BYTES);
    let mut text = projection::summary_text(count, top.as_deref(), 0, Some(0.0));
    if let Some(seconds) = retry_after {
        text.push_str(&format!("; retry after {seconds}s"));
    }
    Ok(tool_result(envelope, text))
}

async fn batch(
    ctx: &ToolContext,
    args: BatchArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = args.kind.endpoint();
    let bodies = args.bodies(ctx.settings.default_freshness())?;
    let estimates: Vec<u32> = args
        .queries
        .iter()
        .map(|query| {
            endpoint
                .estimated_cost(query.num)
                .get()
                .saturating_mul(BATCH_MULTIPLIER)
        })
        .collect();
    let total = estimates
        .iter()
        .fold(0u32, |sum, credits| sum.saturating_add(*credits));
    let mut _reservation = reserve_budget(ctx, total).await?;
    let body = Value::Array(bodies);
    let hashed = ctx.args_hash(&body)?;
    let started = Instant::now();
    let attempt = Attempt {
        tool: "batch",
        endpoint: endpoint.path(),
        args_hash: &hashed,
        credits: total,
        started,
    };
    let outcome = ctx.client.post_many(endpoint, &body, cancellation).await;
    let raw = recorded(ctx, &attempt, outcome).await?;
    let Some(responses) = raw.as_array() else {
        let error = Error::Upstream {
            status: 200,
            message: "the batch response was not an array".to_owned(),
        };
        append_failure(ctx, &attempt, &error).await;
        return Err(error);
    };
    let (charged, reported) = reconcile_batch_credits(responses, &estimates);
    let preset = args.preset();
    let entries = responses
        .iter()
        .map(|query_response| {
            let query = query_response
                .get("searchParameters")
                .and_then(|params| params.get("q"))
                .and_then(Value::as_str)
                .map(crate::projection::sanitize);
            let (results, error) = match project(endpoint, query_response, preset) {
                Ok(projection) => (
                    projection
                        .envelope
                        .get("results")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                    None,
                ),
                Err(error) => (
                    Vec::new(),
                    Some(crate::projection::cap(&error.to_string(), 300).0),
                ),
            };
            let error = error.or_else(|| {
                query_response
                    .get("message")
                    .and_then(Value::as_str)
                    .map(|message| {
                        crate::projection::cap(&crate::projection::sanitize(message), 300).0
                    })
                    .or_else(|| query_response.get("statusCode").map(upstream_code_text))
            });
            BatchEntry {
                query,
                results,
                error,
            }
        })
        .collect::<Vec<_>>();
    let output = BatchOutput {
        entries,
        cost: placeholder_cost(),
        truncated: false,
    };
    let mut payload = serde_json::to_value(&output).map_err(json("shaping a result"))?;
    payload = projection::fit_to_budget(payload, projection::MAX_RESULT_BYTES);
    let serialized = serde_json::to_vec(&payload).map_err(json("measuring a result"))?;
    append_call_or_log(
        ctx,
        CallRecord {
            tool: "batch".to_owned(),
            endpoint: endpoint.path().to_owned(),
            args_hash: hashed,
            credits_estimated: total,
            credits_actual: reported.then_some(charged),
            batch_multiplier: BATCH_MULTIPLIER,
            duration_ms: elapsed_ms(started),
            status: CallStatus::Ok.to_string(),
            response_bytes: serialized.len() as u64,
            tokens: (serialized.len() / 4) as u64,
            tokens_saved: 0,
            cache_hit: false,
        },
        _reservation.take(),
    )
    .await;
    let cost = cost_info(ctx, charged, None);
    set_cost(&mut payload, &cost)?;
    let payload = projection::fit_to_budget(payload, projection::MAX_RESULT_BYTES);
    let total_queries = output.entries.len();
    let delivered_queries = payload
        .get("entries")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(total_queries);
    let text = match args.text_mode() {
        TextMode::Full => {
            serde_json::to_string(&payload).map_err(json("writing a result as text"))?
        }
        TextMode::Summary => {
            let mut line = format!(
                "{} queries; cost: {} credits ({})",
                delivered_queries,
                cost.credits,
                usd_text(cost.usd)
            );
            if delivered_queries < total_queries {
                line.push_str(&format!(
                    "; {} queries were left out to fit the response budget: re-run them in a smaller batch",
                    total_queries - delivered_queries
                ));
            }
            line
        }
    };
    Ok(tool_result(payload, text))
}

fn reconcile_batch_credits(responses: &[Value], estimates: &[u32]) -> (u32, bool) {
    let mut reported = false;
    let charged = estimates
        .iter()
        .enumerate()
        .map(|(index, estimate)| {
            match responses
                .get(index)
                .and_then(|entry| entry.get("credits"))
                .and_then(Value::as_u64)
                .and_then(|credits| u32::try_from(credits).ok())
            {
                Some(credits) => {
                    reported = true;
                    credits
                }
                None => *estimate,
            }
        })
        .fold(0u32, u32::saturating_add);
    (charged, reported)
}

fn upstream_code_text(code: &Value) -> String {
    let shown = match code {
        Value::Number(number) => number.to_string(),
        Value::String(text) => projection::sanitize(text),
        _ => "an unreadable status".to_owned(),
    };
    format!("upstream answered {}", projection::cap(&shown, 64).0)
}

async fn health(ctx: &ToolContext, _args: HealthArgs) -> Result<CallToolResult> {
    let hashed = ctx.args_hash(&Value::Object(Map::new()))?;
    let started = Instant::now();
    let outcome = ctx.client.health().await.ok_or_else(|| Error::Upstream {
        status: 503,
        message: "api.serper.dev/health did not answer".to_owned(),
    });
    let health_response = recorded(
        ctx,
        &Attempt {
            tool: "status",
            endpoint: "/health",
            args_hash: &hashed,
            credits: 0,
            started,
        },
        outcome,
    )
    .await?;
    let status = health_response
        .get("status")
        .and_then(Value::as_str)
        .map(|raw| crate::projection::cap(&crate::projection::sanitize(raw), 64).0);
    let service_info = health_response
        .get("info")
        .map(crate::projection::sanitize_value);
    append_call_or_log(
        ctx,
        CallRecord {
            tool: "status".to_owned(),
            endpoint: "/health".to_owned(),
            args_hash: hashed,
            credits_estimated: 0,
            credits_actual: Some(0),
            batch_multiplier: 1,
            duration_ms: elapsed_ms(started),
            status: CallStatus::Ok.to_string(),
            response_bytes: serde_json::to_vec(&health_response)
                .map_err(json("measuring a result"))?
                .len() as u64,
            tokens: 0,
            tokens_saved: 0,
            cache_hit: false,
        },
        None,
    )
    .await;
    let output = HealthOutput {
        status: status.clone(),
        info: service_info,
        cost: cost_info(ctx, 0, None),
    };
    let payload = serde_json::to_value(&output).map_err(json("shaping a result"))?;
    let payload = projection::fit_to_budget(payload, projection::MAX_RESULT_BYTES);
    let text = format!("service status: {}", status.as_deref().unwrap_or("unknown"));
    Ok(tool_result(payload, text))
}

async fn session_totals(ctx: &ToolContext, args: SessionArgs) -> Result<CallToolResult> {
    let ledger = ctx.ledger.clone();
    let (totals, pending, stale) =
        match tokio::task::spawn_blocking(move || (ledger.totals(), ledger.pending())).await {
            Ok((Ok(totals), pending)) => (totals, pending, false),
            Ok((Err(error), pending)) => {
                tracing::warn!(
                    %error,
                    "the ledger totals could not be caught up; reporting the last known snapshot"
                );
                (ctx.ledger.snapshot(), pending, true)
            }
            Err(join_error) => {
                tracing::warn!(
                    %join_error,
                    "the ledger task failed; reporting the last known snapshot"
                );
                (ctx.ledger.snapshot(), ctx.ledger.pending(), true)
            }
        };
    let per_tool = totals
        .per_tool
        .iter()
        .map(|(tool, entry)| ToolUsage {
            tool: crate::projection::cap(&crate::projection::sanitize(tool), 64).0,
            calls: entry.calls,
            credits: entry.credits,
            tokens: entry.tokens,
            cache_hits: entry.cache_hits,
        })
        .collect();
    let (live_balance, live_balance_error) = if args.live.unwrap_or(false) {
        match ctx.client.account_probe().await {
            None => (
                None,
                Some("not read: no API key is attached to this client".to_owned()),
            ),
            Some((_, Some(credits))) => (Some(credits), None),
            Some((status, None)) if !(200..300).contains(&status) => (
                None,
                Some(format!("not read: the account probe answered {status}")),
            ),
            Some((_, None)) => (
                None,
                Some("not read: the account probe carried no credit balance".to_owned()),
            ),
        }
    } else {
        (None, None)
    };
    let committed = ctx.ledger.committed_credits();
    let budget_remaining = ctx
        .settings
        .session_budget_credits()
        .map(|budget| budget.saturating_sub(committed.saturating_add(pending)));
    let lost = ctx.ledger.lost();
    let output = SessionOutput {
        calls: totals.calls,
        credits: totals.credits,
        usd: usd_for_credits(
            totals.credits,
            ctx.settings.pack(),
            ctx.settings.usd_per_1k(),
        ),
        tokens: totals.tokens,
        tokens_saved: totals.tokens_saved,
        cache_hits: totals.cache_hits,
        per_tool,
        budget_credits: ctx.settings.session_budget_credits(),
        budget_remaining,
        live_balance,
        live_balance_error,
        ledger: Some(crate::response::LedgerHealth {
            healthy: ctx.ledger.healthy(),
            queued: ctx.ledger.queued(),
            queued_oldest_secs: ctx.ledger.queued_oldest_secs(),
            lost,
            lost_credits: ctx.ledger.lost_credits(),
            credits_stale: stale,
        }),
    };
    let payload = serde_json::to_value(&output).map_err(json("shaping a result"))?;
    let mut text = format!(
        "{} calls; {} credits ({}); {} tokens, {} saved",
        output.calls,
        output.credits,
        usd_text(output.usd),
        output.tokens,
        output.tokens_saved
    );
    if stale {
        text.push_str("; the ledger totals are the last known snapshot");
    }
    if lost > 0 {
        text.push_str(&format!("; {lost} earlier calls could not be recorded"));
    }
    Ok(tool_result(payload, text))
}

async fn reserve_budget(ctx: &ToolContext, credits: u32) -> Result<Option<Reservation>> {
    if let Some(ceiling) = ctx.settings.per_call_credit_ceiling()
        && credits > ceiling
    {
        return Err(Error::BudgetRefused(format!(
            "{credits} credits is above the per-call ceiling of {ceiling}"
        )));
    }
    let Some(budget) = ctx.settings.session_budget_credits() else {
        return Ok(None);
    };
    let ledger = ctx.ledger.clone();
    let reservation = tokio::task::spawn_blocking(move || ledger.reserve(credits, budget))
        .await
        .map_err(|error| Error::Ledger(error.to_string()))??;
    Ok(Some(reservation))
}

fn usd_text(usd: Option<f64>) -> String {
    usd.map_or_else(|| "usd unknown".to_owned(), |value| format!("${value:.6}"))
}

fn cost_info(ctx: &ToolContext, credits: u32, cache_age: Option<u64>) -> CostInfo {
    let committed = ctx.ledger.committed_credits();
    CostInfo {
        credits,
        usd: usd_for_call(credits, ctx.settings.pack(), ctx.settings.usd_per_1k()),
        session_credits: committed,
        session_usd: usd_for_credits(committed, ctx.settings.pack(), ctx.settings.usd_per_1k()),
        cache_hit: cache_age.map(|_| true),
        cached_age_secs: cache_age,
    }
}

async fn append_call_record(
    ctx: &ToolContext,
    call_record: CallRecord,
    reservation: Option<Reservation>,
) -> Result<()> {
    tracing::debug!(
        tool = %call_record.tool,
        credits = call_record.credits_estimated,
        cache_hit = call_record.cache_hit,
        status = %call_record.status,
        "tool call"
    );
    let ledger = ctx.ledger.clone();
    tokio::task::spawn_blocking(move || ledger.append_reserved(call_record, reservation))
        .await
        .map_err(|error| Error::Ledger(error.to_string()))??;
    Ok(())
}

async fn append_call_or_log(
    ctx: &ToolContext,
    call_record: CallRecord,
    reservation: Option<Reservation>,
) {
    if let Err(error) = append_call_record(ctx, call_record, reservation).await {
        tracing::error!(%error, "a completed call could not be written to the ledger");
    }
}

struct Attempt<'a> {
    tool: &'a str,
    endpoint: &'a str,
    args_hash: &'a str,
    credits: u32,
    started: Instant,
}

async fn recorded<T>(ctx: &ToolContext, attempt: &Attempt<'_>, outcome: Result<T>) -> Result<T> {
    match outcome {
        Ok(value) => Ok(value),
        Err(error) => {
            append_failure(ctx, attempt, &error).await;
            Err(error)
        }
    }
}

async fn append_failure(ctx: &ToolContext, attempt: &Attempt<'_>, error: &Error) {
    let call_record = CallRecord {
        tool: attempt.tool.to_owned(),
        endpoint: attempt.endpoint.to_owned(),
        args_hash: attempt.args_hash.to_owned(),
        credits_estimated: attempt.credits,
        credits_actual: if error.is_unbilled() { Some(0) } else { None },
        batch_multiplier: 1,
        duration_ms: elapsed_ms(attempt.started),
        status: CallStatus::of_error(error).to_string(),
        response_bytes: 0,
        tokens: 0,
        tokens_saved: 0,
        cache_hit: false,
    };
    let ledger = ctx.ledger.clone();
    match tokio::task::spawn_blocking(move || ledger.append(call_record)).await {
        Ok(Ok(_)) => {}
        Ok(Err(ledger_error)) => {
            tracing::warn!(error = %ledger_error, "failed to record a failed call");
        }
        Err(join_error) => {
            tracing::warn!(error = %join_error, "ledger task failed");
        }
    }
}

fn args_hash(key: &SecretBox<[u8; 32]>, body: &Value) -> Result<String> {
    let bytes = serde_json::to_vec(body).map_err(json("hashing the call arguments"))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key.expose_secret())
        .map_err(|error| Error::Config(format!("the arguments key is unusable: {error}")))?;
    mac.update(&bytes);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

fn cache_key(tool: &str, args_hash: &str) -> String {
    format!("{tool}:{args_hash}")
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn tool_result(structured: Value, text: String) -> CallToolResult {
    let mut result = CallToolResult::structured(structured);
    result.content = vec![ContentBlock::text(text)];
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal<T: DeserializeOwned + JsonSchema + 'static>(raw: Value) -> String {
        let arguments = raw.as_object().cloned().expect("object");
        let Err(error) = parse::<T>(Some(&arguments)) else {
            panic!("{raw} was accepted");
        };
        assert_eq!(error.code(), "ownserp.bad_request");
        let message = error.to_string();
        assert!(!message.contains('\n'), "{message}");
        message
    }

    #[test]
    fn an_unknown_argument_names_itself_and_the_accepted_ones() {
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "result_text": "full"}));
        assert!(
            message.contains("unknown argument result_text"),
            "{message}"
        );
        assert!(message.contains("resultText"), "{message}");
    }

    #[test]
    fn a_tool_without_arguments_says_so() {
        let message = refusal::<HealthArgs>(serde_json::json!({"verbose": true}));
        assert!(
            message.contains("unknown argument verbose; this tool takes no arguments"),
            "{message}"
        );
    }

    #[test]
    fn a_missing_argument_is_named() {
        let message = refusal::<SearchArgs>(serde_json::json!({}));
        assert!(message.contains("missing required argument q"), "{message}");
    }

    #[test]
    fn a_wrong_type_names_the_argument_and_its_range() {
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "num": "ten"}));
        assert!(
            message.contains("num must be a whole number from 1 to 100"),
            "{message}"
        );
        assert!(message.contains("\"ten\""), "{message}");
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "num": 300}));
        assert!(message.contains("from 1 to 100; got 300"), "{message}");
    }

    #[test]
    fn a_bad_choice_lists_the_allowed_values() {
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "fields": "tiny"}));
        assert!(
            message.contains("fields must be one of minimal, standard, full"),
            "{message}"
        );
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "tbs": "decade"}));
        assert!(message.contains("tbs must be one of"), "{message}");
        assert!(message.contains("qdr:y"), "{message}");
    }

    #[test]
    fn a_secret_looking_value_is_never_echoed() {
        let message = refusal::<ReviewsArgs>(
            serde_json::json!({"placeId": "abc", "nextPageToken": 9_876_543_210_u64}),
        );
        assert!(message.contains("nextPageToken must be"), "{message}");
        assert!(!message.contains("9876543210"), "{message}");
        assert!(looks_secret("api_key"));
        assert!(looks_secret("Authorization"));
        assert!(looks_secret("session-cookie"));
        assert!(!looks_secret("num"));
    }

    #[test]
    fn a_bad_batch_query_is_named_by_its_position() {
        let message = refusal::<BatchArgs>(serde_json::json!({
            "kind": "search",
            "queries": [{"q": "a"}, {"q": "b", "num": "many"}]
        }));
        assert!(message.contains("queries[1].num must be"), "{message}");
        let message = refusal::<BatchArgs>(serde_json::json!({
            "kind": "search",
            "queries": [{"num": 5}]
        }));
        assert!(
            message.contains("queries[0] is missing its required q"),
            "{message}"
        );
        let message = refusal::<BatchArgs>(serde_json::json!({
            "kind": "search",
            "queries": [{"q": "a", "fields": "full"}]
        }));
        assert!(
            message.contains("unknown argument queries[0].fields"),
            "{message}"
        );
    }

    #[test]
    fn a_custom_refusal_keeps_its_reason() {
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "ll": "@200,10,3z"}));
        assert!(
            message.contains("latitude 200 is outside -90..90"),
            "{message}"
        );
    }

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

    #[test]
    fn the_summary_reads_the_delivered_envelope() {
        let envelope = serde_json::json!({
            "results": [{"title": "first"}, {"title": "second"}],
        });
        assert_eq!(result_count(&envelope), 2);
        assert_eq!(first_title(&envelope).as_deref(), Some("first"));
        let trimmed = serde_json::json!({"results": [], "truncated": true});
        assert_eq!(result_count(&trimmed), 0);
        assert_eq!(first_title(&trimmed), None);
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

        let reservation = reserve_budget(&context, 1).await.expect("reservation");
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
        let mut context = ToolContext::new(settings.clone()).expect("context");
        context.client = SerperClient::with_base_url(&settings, base_url).expect("client");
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

    #[test]
    fn batch_credits_follow_each_reported_figure_and_fall_back_to_the_estimate() {
        let responses = vec![
            serde_json::json!({"credits": 2}),
            serde_json::json!({}),
            serde_json::json!({"credits": "many"}),
        ];
        assert_eq!(reconcile_batch_credits(&responses, &[3, 3, 3]), (8, true));
        assert_eq!(reconcile_batch_credits(&[], &[3, 6]), (9, false));
    }

    #[test]
    fn a_batch_status_code_is_a_number_or_short_clean_text() {
        assert_eq!(
            upstream_code_text(&serde_json::json!(502)),
            "upstream answered 502"
        );
        let noisy = format!("bad\u{200B}{}", "x".repeat(500));
        let shown = upstream_code_text(&serde_json::json!(noisy));
        assert!(!shown.contains('\u{200B}'), "{shown}");
        assert!(
            shown.chars().count() <= "upstream answered ".len() + 64 + 1,
            "{shown}"
        );
        assert_eq!(
            upstream_code_text(&serde_json::json!({"nested": true})),
            "upstream answered an unreadable status"
        );
    }
}
