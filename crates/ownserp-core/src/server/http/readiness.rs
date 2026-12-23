use std::collections::BTreeSet;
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
use crate::tools;
use crate::work_states::{Problem, recorded_problems};

const NO_USABLE_TOKEN_REMEDY: &str = "The operator runs ownserp token create <name> on the server host and gives the token to each HTTP client. The server reads a changed token store at once, and /readyz answers 200 again once a token is active; ownserp doctor shows how many tokens are usable.";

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
    if let Err(error) = state.handler.context().client.require_key().await {
        return Some(error.to_json());
    }
    if let Some(problem) = ledger_problem(state).await {
        return Some(problem);
    }
    token_problem(state).await
}

async fn ledger_problem(state: &HttpState) -> Option<Value> {
    if state.handler.context().ledger.healthy() {
        return None;
    }
    let context = state.handler.context();
    let recovery = tokio::task::spawn_blocking(move || {
        let _ = context.ledger.recover_if_unhealthy();
        context.ledger.healthy()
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
        let ledger = &state.handler.context().ledger;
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
    if usable > 0 {
        return None;
    }
    if refusing {
        return Some(token_store_refusal().to_json());
    }
    Some(
        Error::Refused {
            code: code::CONFIG_ERROR,
            message: "no usable bearer token is left, so every request to /mcp, /v1, and /metrics is refused".to_owned(),
            remedy: NO_USABLE_TOKEN_REMEDY,
        }
        .to_json(),
    )
}

/// The recorded problems that are still open.
pub(super) async fn open_problems(state: &HttpState) -> Vec<Problem> {
    let context = state.handler.context();
    let read = tokio::task::spawn_blocking(move || {
        tools::settle_ledger_problem(&context);
        let mut problems = recorded_problems(context.settings.ledger_dir());
        problems.retain(|problem| problem.is_open);
        problems
    });
    read.await.unwrap_or_default()
}

/// The open problems for a page that every token without rules may read, so no message of a caller stands in it.
pub(super) fn problem_counts(open: &[Problem]) -> Value {
    open.iter()
        .map(|problem| {
            json!({
                "code": problem.code,
                "level": problem.level,
                "area": problem.area,
                "count": problem.count,
                "firstAt": problem.first_at,
                "lastAt": problem.last_at,
            })
        })
        .collect()
}

// Everybody can read this route, so it names codes only.
fn ready_text(open: &[Problem]) -> String {
    if open.is_empty() {
        return "ready".to_owned();
    }
    let codes: BTreeSet<String> = open
        .iter()
        .map(|problem| format!("{} ({})", problem.code, problem.level.as_str()))
        .collect();
    let codes: Vec<String> = codes.into_iter().collect();
    format!("ready, with open problems: {}", codes.join(", "))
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
        return (StatusCode::OK, ready_text(&open_problems(&state).await)).into_response();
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
    use super::super::tests::{ALPHA_TOKENS, ask, assert_minimal_problem};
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
    async fn a_store_that_breaks_keeps_a_server_ready_and_one_broken_at_the_start_does_not() {
        let scratch = ScratchDir::new("ready-token-store");
        let clock = ManualClock::new();
        let path = scratch.join("config").join("tokens.json");
        crate::token_store::create_token(&path, "ci", None, clock.unix_secs(), &[])
            .expect("create");
        let good = std::fs::read(&path).expect("read the store");
        let store = path.display().to_string();
        let env = [KEY_ENV, ("OWNSERP_TOKEN_STORE", store.as_str())];
        let state = clocked_state(&env, &scratch, &clock);
        let running = readyz_only(state.clone());
        assert_eq!(ask(&running, "/readyz").await.body, "ready");
        std::fs::write(&path, "{broken").expect("damage");
        clock.advance(Duration::from_secs(3_600));
        let kept = ask(&running, "/readyz").await;
        assert_eq!(kept.status, 200, "{}", kept.body);

        let restarted = clocked_state(&env, &scratch, &clock);
        let router = readyz_only(restarted.clone());
        let unready = ask(&router, "/readyz").await;
        assert_minimal_problem(
            &unready,
            code::TOKEN_STORE_UNREADABLE,
            &[store.as_str(), "tokens.json", "chmod"],
        );
        let problem = readiness_problem(&restarted).await.expect("a problem");
        assert_eq!(problem["code"], code::TOKEN_STORE_UNREADABLE);
        assert_eq!(problem["isRetryable"], true);
        let remedy = problem["remedy"].as_str().expect("remedy");
        assert!(remedy.contains("ownserp doctor"), "{remedy}");
        assert!(!problem.to_string().contains("tokens.json"), "{problem}");
        let with_static = clocked_state(
            &[
                KEY_ENV,
                ALPHA_TOKENS,
                ("OWNSERP_TOKEN_STORE", store.as_str()),
            ],
            &scratch,
            &clock,
        );
        let served = ask(&readyz_only(with_static), "/readyz").await;
        assert_eq!(served.status, 200, "a static token still works");

        std::fs::write(&path, &good).expect("repair");
        let healed = ask(&router, "/readyz").await;
        assert_eq!(healed.status, 200, "{}", healed.body);
    }

    #[tokio::test]
    async fn a_ready_server_names_its_open_problems_by_code_alone() {
        let scratch = ScratchDir::new("ready-problems");
        let clock = ManualClock::new();
        let state = clocked_state(&[KEY_ENV, ALPHA_TOKENS], &scratch, &clock);
        crate::work_states::note_internal_error(&scratch, "crates/ownserp-core/src/client.rs:7");
        let served = ask(&readyz_only(state.clone()), "/readyz").await;
        assert_eq!(served.status, 200);
        assert_eq!(
            served.body,
            "ready, with open problems: internal.error (failed)"
        );
        let counts = problem_counts(&open_problems(&state).await);
        assert_eq!(counts[0]["code"], "internal.error");
        assert!(counts[0]["message"].is_null() && counts[0]["place"].is_null());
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
        let state = clocked_state(&[KEY_ENV, ALPHA_TOKENS], &scratch, &clock);
        assert!(state.credentials.store_view(state.clock.now()).is_none());
        clock.advance(Duration::from_secs(120));
        assert!(state.credentials.store_view(state.clock.now()).is_none());
        let ready = ask(&readyz_only(state), "/readyz").await;
        assert_eq!(ready.status, 200, "{}", ready.body);
        assert_eq!(ready.body, "ready");
    }
}
