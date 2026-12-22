use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::{HttpState, token_store_refusal};
use crate::error::{Error, code};
use crate::server::{rest, rest_problem};

const NO_USABLE_TOKEN_REMEDY: &str = "The operator runs ownserp token create <name> on the server host and gives the token to each HTTP client. The server rereads the token store every second, and /readyz answers 200 again once a token is active; ownserp doctor shows how many tokens are usable.";

pub(super) async fn readiness_problem(state: &HttpState) -> Option<Value> {
    if state.draining.load(Ordering::SeqCst) {
        return Some(
            Error::Refused {
                code: code::SHUTTING_DOWN,
                message: "the server is shutting down and takes no new work".to_owned(),
                remedy: "Send new requests to another instance; this one stops accepting connections in a few seconds.",
            }
            .to_json(),
        );
    }
    if let Err(error) = state.handler.context.client.require_key().await {
        return Some(error.to_json());
    }
    if let Some(problem) = ledger_problem(state).await {
        return Some(problem);
    }
    token_problem(state).await
}

async fn ledger_problem(state: &HttpState) -> Option<Value> {
    if state.handler.context.ledger.healthy() {
        return None;
    }
    let ledger = state.handler.context.ledger.clone();
    let recovery = tokio::task::spawn_blocking(move || {
        let _ = ledger.recover_if_unhealthy();
        ledger.healthy()
    })
    .await;
    let healthy = match recovery {
        Ok(healthy) => healthy,
        Err(error) => {
            tracing::warn!(%error, "the ledger recovery task failed; readiness stays off");
            false
        }
    };
    (!healthy).then(|| {
        let ledger = &state.handler.context.ledger;
        let message = ledger.last_fault().map_or_else(
            || "the call ledger failed its last write".to_owned(),
            |fault| format!("the call ledger failed its last write: {fault}"),
        );
        Error::Refused {
            code: code::LEDGER_FAULT,
            message,
            remedy: ledger.fault_remedy(),
        }
        .to_json()
    })
}

async fn token_problem(state: &HttpState) -> Option<Value> {
    let credentials = Arc::clone(&state.credentials);
    let now = state.clock.now();
    let reread = tokio::task::spawn_blocking(move || {
        let view = credentials.store_view(now);
        let refusing = view
            .as_ref()
            .is_some_and(|view| view.should_refuse_store_tokens);
        (refusing, credentials.usable_count(view.as_ref()))
    })
    .await;
    let (refusing, usable) = reread.unwrap_or_else(|error| {
        tracing::warn!(%error, "the token store reload task failed; readiness stays off");
        (true, 0)
    });
    if refusing {
        return Some(token_store_refusal().to_json());
    }
    (usable == 0).then(|| {
        Error::Refused {
            code: code::CONFIG_ERROR,
            message: "no usable bearer token is left, so every request to /mcp, /v1, and /metrics is refused".to_owned(),
            remedy: NO_USABLE_TOKEN_REMEDY,
        }
        .to_json()
    })
}

fn minimal_problem(problem: &Value) -> Response {
    let code = problem
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or(code::INTERNAL_ERROR);
    let title = rest::status_for(code).map_or("Not ready", |(_, title)| title);
    rest_problem::problem_with_status(
        StatusCode::SERVICE_UNAVAILABLE,
        title,
        &json!({ "code": code }),
        None,
    )
}

pub(super) async fn readyz(State(state): State<HttpState>) -> Response {
    let Some(problem) = readiness_problem(&state).await else {
        return (StatusCode::OK, "ready").into_response();
    };
    if let Some(suppressed) = state.readiness_log.admit(Instant::now()) {
        tracing::warn!(
            %problem,
            suppressed,
            "/readyz answered 503; the detail is logged at most once a minute and shown in /metrics"
        );
    }
    minimal_problem(&problem)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{KEY_ENV, ManualClock};
    use super::super::tests::{SPEND_CAP_TOKENS, ask, assert_minimal_problem};
    use super::super::{MAX_CONCURRENT_REQUESTS, Shared, build_state};
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use crate::server::OwnserpHandler;
    use crate::server::test_support::test_settings;
    use axum::Router;
    use axum::routing::get;
    use std::time::Duration;

    fn clocked_state(env: &[(&str, &str)], scratch: &ScratchDir, clock: &ManualClock) -> HttpState {
        let settings = test_settings(scratch, env, false);
        let handler = OwnserpHandler::new(settings.clone()).expect("handler");
        let mut state = build_state(&settings, handler, Shared::new(MAX_CONCURRENT_REQUESTS));
        state.clock = clock.clock();
        state
    }

    fn readyz_only(state: HttpState) -> Router {
        Router::new()
            .route("/readyz", get(readyz))
            .with_state(state)
    }

    #[tokio::test]
    async fn readiness_drops_while_store_tokens_are_refused_and_returns_once_the_store_reads() {
        let scratch = ScratchDir::new("ready-token-store");
        let clock = ManualClock::new();
        let path = scratch.join("config").join("tokens.json");
        crate::token_store::create_token(&path, "ci", None, clock.unix_secs(), &[])
            .expect("create");
        let good = std::fs::read(&path).expect("read the store");
        let store = path.display().to_string();
        let state = clocked_state(
            &[KEY_ENV, ("OWNSERP_TOKEN_STORE", &store)],
            &scratch,
            &clock,
        );
        let router = readyz_only(state.clone());
        let healthy = ask(&router, "/readyz").await;
        assert_eq!(healthy.status, 200, "{}", healthy.body);
        assert_eq!(healthy.body, "ready");

        std::fs::write(&path, "{broken").expect("damage");
        clock.advance(Duration::from_secs(1));
        let failing = state
            .credentials
            .store_view(state.clock.now())
            .expect("store");
        assert!(failing.is_reload_failing && !failing.should_refuse_store_tokens);
        let grace = ask(&router, "/readyz").await;
        assert_eq!(
            grace.status, 200,
            "the last good copy still serves: {}",
            grace.body
        );

        clock.advance(Duration::from_secs(61));
        let refused = state
            .credentials
            .store_view(state.clock.now())
            .expect("store");
        assert!(refused.should_refuse_store_tokens);
        let unready = ask(&router, "/readyz").await;
        assert_minimal_problem(
            &unready,
            code::TOKEN_STORE_UNREADABLE,
            &[store.as_str(), "tokens.json", "chmod"],
        );
        let problem = readiness_problem(&state).await.expect("a problem");
        assert_eq!(problem["code"], code::TOKEN_STORE_UNREADABLE);
        assert_eq!(problem["isRetryable"], true);
        let remedy = problem["remedy"].as_str().expect("remedy");
        assert!(remedy.contains("ownserp doctor"), "{remedy}");
        assert!(!problem.to_string().contains("tokens.json"), "{problem}");

        std::fs::write(&path, &good).expect("repair");
        clock.advance(Duration::from_secs(1));
        let healed = ask(&router, "/readyz").await;
        assert_eq!(
            healed.status, 200,
            "no heal without traffic: {}",
            healed.body
        );
        assert_eq!(healed.body, "ready");
        let view = state
            .credentials
            .store_view(state.clock.now())
            .expect("store");
        assert!(!view.should_refuse_store_tokens);
    }

    #[tokio::test]
    async fn readiness_alone_starts_the_fail_closed_clock_on_an_idle_server() {
        let scratch = ScratchDir::new("ready-idle-store");
        let clock = ManualClock::new();
        let path = scratch.join("config").join("tokens.json");
        crate::token_store::create_token(&path, "ci", None, clock.unix_secs(), &[])
            .expect("create");
        let store = path.display().to_string();
        let state = clocked_state(
            &[KEY_ENV, ("OWNSERP_TOKEN_STORE", &store)],
            &scratch,
            &clock,
        );
        let router = readyz_only(state);
        assert_eq!(ask(&router, "/readyz").await.status, 200);
        std::fs::write(&path, "{broken").expect("damage");
        clock.advance(Duration::from_secs(1));
        assert_eq!(ask(&router, "/readyz").await.status, 200);
        clock.advance(Duration::from_secs(61));
        let unready = ask(&router, "/readyz").await;
        assert_minimal_problem(&unready, code::TOKEN_STORE_UNREADABLE, &["tokens.json"]);
    }

    #[tokio::test]
    async fn readiness_drops_while_no_bearer_token_is_usable_and_returns_once_one_is_created() {
        let scratch = ScratchDir::new("ready-no-token");
        let clock = ManualClock::new();
        let path = scratch.join("config").join("tokens.json");
        let now = crate::utc::unix_now();
        crate::token_store::create_token(&path, "ci", None, now, &[]).expect("create");
        let store = path.display().to_string();
        let state = clocked_state(
            &[KEY_ENV, ("OWNSERP_TOKEN_STORE", &store)],
            &scratch,
            &clock,
        );
        let router = readyz_only(state.clone());
        assert_eq!(ask(&router, "/readyz").await.status, 200);
        crate::token_store::revoke_token(&path, "ci", now).expect("revoke");
        clock.advance(Duration::from_secs(1));
        let unready = ask(&router, "/readyz").await;
        assert_minimal_problem(
            &unready,
            code::CONFIG_ERROR,
            &[store.as_str(), "tokens.json"],
        );
        let problem = readiness_problem(&state).await.expect("a problem");
        let remedy = problem["remedy"].as_str().expect("remedy");
        assert!(remedy.contains("ownserp token create <name>"), "{remedy}");
        assert!(!problem.to_string().contains("require_token"), "{problem}");
        crate::token_store::create_token(&path, "ops", None, now, &[]).expect("create");
        clock.advance(Duration::from_secs(1));
        let ready = ask(&router, "/readyz").await;
        assert_eq!(ready.status, 200, "{}", ready.body);
    }

    #[tokio::test]
    async fn readiness_ignores_the_token_store_when_none_is_configured() {
        let scratch = ScratchDir::new("ready-no-store");
        let clock = ManualClock::new();
        let state = clocked_state(&[KEY_ENV, SPEND_CAP_TOKENS], &scratch, &clock);
        assert!(state.credentials.store_view(state.clock.now()).is_none());
        clock.advance(Duration::from_secs(120));
        assert!(state.credentials.store_view(state.clock.now()).is_none());
        let ready = ask(&readyz_only(state), "/readyz").await;
        assert_eq!(ready.status, 200, "{}", ready.body);
        assert_eq!(ready.body, "ready");
    }
}
