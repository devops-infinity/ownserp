use serde_json::{Map, Value, json};

use crate::cost::SCRAPE_RESERVATION_CREDITS;
use crate::error::{Error, code};
use crate::holds::worst_hold;
use crate::tools::specs::{STATUS_TOOL, ToolKind, ToolSpec, USAGE_TOOL};
use crate::urls::{LocalAddressAdvice, local_address_advice};

const MAX_NEXT_CALLS: usize = 3;
const SMALLER_RESULT_COUNT: u8 = 10;
const DEFAULT_RETRY_AFTER_SECS: u64 = 5;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NextCall {
    pub(crate) tool: &'static str,
    pub(crate) arguments: Value,
    pub(crate) reason: String,
    pub(crate) after_secs: Option<u64>,
}

impl NextCall {
    pub(crate) fn to_value(&self) -> Value {
        let mut call = json!({
            "tool": self.tool,
            "arguments": self.arguments,
            "reason": self.reason,
        });
        if let Some(seconds) = self.after_secs
            && let Some(object) = call.as_object_mut()
        {
            object.insert("afterSecs".to_owned(), json!(seconds));
        }
        call
    }
}

pub(crate) fn retry_call(
    spec: &ToolSpec,
    arguments: Option<&Map<String, Value>>,
    error: &Error,
) -> Option<NextCall> {
    if !retry_is_free(error) {
        return None;
    }
    let after_secs = error.retry_after_secs().unwrap_or(DEFAULT_RETRY_AFTER_SECS);
    Some(NextCall {
        tool: spec.name,
        arguments: Value::Object(arguments.cloned().unwrap_or_default()),
        reason: format!(
            "The failed call was not billed: send the same call again after {after_secs} seconds."
        ),
        after_secs: Some(after_secs),
    })
}

fn retry_is_free(error: &Error) -> bool {
    match error {
        Error::RateLimited { .. } | Error::ConnectFailed { .. } => true,
        Error::Upstream { status, .. } => matches!(status, 429 | 500 | 503),
        _ => error.is_retryable() && !error.may_be_billed() && error.retry_after_secs().is_some(),
    }
}

/// Drops each suggested call whose tool the caller may not call; a call to the failed tool itself stays.
pub(crate) fn drop_refused_calls(
    body: &mut Value,
    failed_tool: &str,
    may_call: impl Fn(&str) -> bool,
) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let Some(Value::Array(calls)) = object.get_mut("nextCalls") else {
        return;
    };
    calls.retain(|call| {
        call.get("tool")
            .and_then(Value::as_str)
            .is_some_and(|tool| tool == failed_tool || may_call(tool))
    });
    if calls.is_empty() {
        object.remove("nextCalls");
    }
}

pub(crate) fn next_calls(
    spec: &ToolSpec,
    arguments: Option<&Map<String, Value>>,
    error: &Error,
) -> Vec<NextCall> {
    let mut calls = Vec::new();
    match error {
        Error::BudgetRefused { cause, .. } if !cause.frees_by_waiting() => {
            calls.extend(usage_check(
                spec,
                "Free: shows the credits spent and the budget left.",
            ));
            calls.extend(smaller_result_count(spec, arguments));
            calls.extend(fewer_page_reads(spec, arguments));
        }
        Error::CreditsExhausted { .. } => calls.extend(status_check(
            spec,
            "Free: confirms the search API is up once the account is topped up.",
        )),
        Error::Cancelled => calls.extend(usage_check(spec, &counted_reason(spec, arguments))),
        Error::DeadlineExceeded => {
            calls.extend(usage_check(spec, &counted_reason(spec, arguments)));
            calls.extend(smaller_result_count(spec, arguments));
            calls.extend(fewer_page_reads(spec, arguments));
        }
        _ if crate::server::run_once::is_store_fault(error) => {
            calls.extend(without_run_once_key(spec, arguments));
        }
        _ if error.code() == code::UPSTREAM_FAILED => {
            if !error.is_unbilled() {
                calls.extend(usage_check(spec, &counted_reason(spec, arguments)));
            }
            calls.extend(status_check(
                spec,
                "Free: checks whether the search API is up before a retry.",
            ));
        }
        _ => {}
    }
    calls.truncate(MAX_NEXT_CALLS);
    calls
}

/// The advice for a `scrape` or `lens` call on a local address that Serper took and could not answer.
pub(crate) fn failed_local_read_advice(
    spec: &ToolSpec,
    arguments: Option<&Map<String, Value>>,
    error: &Error,
) -> Option<LocalAddressAdvice> {
    let is_page_read = matches!(spec.kind, ToolKind::Scrape | ToolKind::Lens);
    let was_read_tried = match error {
        Error::Upstream { status, .. } => *status != 429,
        Error::Network { .. } | Error::ConnectFailed { .. } | Error::DeadlineExceeded => true,
        _ => false,
    };
    if !is_page_read || !was_read_tried {
        return None;
    }
    local_address_advice(arguments?.get("url")?.as_str()?)
}

/// Puts the advice in the body, and drops the calls that would only send the same read again.
pub(crate) fn add_local_address_advice(
    body: &mut Value,
    advice: &LocalAddressAdvice,
    error: &Error,
) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    // A 401 or 403 can also be a bad API key, so its own fix stays.
    let remedy = if error.code() == code::AUTH_FAILED {
        format!("{} {}", advice.remedy(), error.remedy())
    } else {
        advice.remedy()
    };
    object.insert("remedy".to_owned(), json!(remedy));
    object.insert("isRetryable".to_owned(), json!(false));
    drop_refused_calls(body, "", |tool| tool == USAGE_TOOL);
}

// Serper never says whether it billed a call that failed, so the counted price is all a caller can learn.
fn counted_reason(spec: &ToolSpec, arguments: Option<&Map<String, Value>>) -> String {
    let price = worst_hold(spec.name, arguments, true);
    let is_sum = matches!(spec.kind, ToolKind::Batch | ToolKind::Research);
    let counted = if price == 0 {
        "at its price".to_owned()
    } else {
        format!(
            "at {}{}",
            if is_sum { "up to " } else { "" },
            crate::text::counted(price, "credit", "credits")
        )
    };
    format!(
        "Free: shows the credits spent so far. The failed call is already counted {counted}, and Serper does not say whether it billed it."
    )
}

fn without_run_once_key(
    spec: &ToolSpec,
    arguments: Option<&Map<String, Value>>,
) -> Option<NextCall> {
    let mut arguments_without_key = arguments?.clone();
    arguments_without_key.remove(crate::tools::RUN_ONCE_KEY);
    Some(NextCall {
        tool: spec.name,
        arguments: Value::Object(arguments_without_key),
        reason: "Runs the call without a runOnceKey, which needs no store; sending it a second time pays again.".to_owned(),
        after_secs: None,
    })
}

fn usage_check(spec: &ToolSpec, reason: &str) -> Option<NextCall> {
    (spec.kind != ToolKind::Usage).then(|| NextCall {
        tool: USAGE_TOOL,
        arguments: json!({}),
        reason: reason.to_owned(),
        after_secs: None,
    })
}

fn status_check(spec: &ToolSpec, reason: &str) -> Option<NextCall> {
    (spec.kind != ToolKind::Status).then(|| NextCall {
        tool: STATUS_TOOL,
        arguments: json!({}),
        reason: reason.to_owned(),
        after_secs: None,
    })
}

fn smaller_result_count(
    spec: &ToolSpec,
    arguments: Option<&Map<String, Value>>,
) -> Option<NextCall> {
    let endpoint = spec.endpoint?;
    if spec.kind != ToolKind::Search {
        return None;
    }
    let arguments = arguments?;
    let asked = arguments
        .get("num")
        .and_then(Value::as_u64)
        .and_then(|num| u8::try_from(num).ok())?;
    let current = endpoint.estimated_cost(Some(asked)).get();
    let smaller = endpoint.estimated_cost(Some(SMALLER_RESULT_COUNT)).get();
    if asked <= SMALLER_RESULT_COUNT || smaller >= current {
        return None;
    }
    let mut retry = arguments.clone();
    retry.insert("num".to_owned(), json!(SMALLER_RESULT_COUNT));
    Some(NextCall {
        tool: spec.name,
        arguments: Value::Object(retry),
        reason: format!(
            "Asks for {SMALLER_RESULT_COUNT} results, which costs {smaller} credits instead of {current}."
        ),
        after_secs: None,
    })
}

fn fewer_page_reads(spec: &ToolSpec, arguments: Option<&Map<String, Value>>) -> Option<NextCall> {
    if spec.kind != ToolKind::Research {
        return None;
    }
    let arguments = arguments?;
    if arguments.get("maxPages").and_then(Value::as_u64) == Some(0) {
        return None;
    }
    let mut retry = arguments.clone();
    retry.insert("maxPages".to_owned(), json!(0));
    retry.remove("isPlanOnly");
    Some(NextCall {
        tool: spec.name,
        arguments: Value::Object(retry),
        reason: format!(
            "Runs the searches without page reads, which reserve {SCRAPE_RESERVATION_CREDITS} credits each."
        ),
        after_secs: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::specs::find;

    fn arguments(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn tools(calls: &[NextCall]) -> Vec<&'static str> {
        calls.iter().map(|call| call.tool).collect()
    }

    #[test]
    fn a_budget_refusal_suggests_usage_and_a_cheaper_image_search() {
        let spec = find("images").expect("images spec");
        let asked = arguments(json!({"q": "cats", "num": 40}));
        let calls = next_calls(
            spec,
            Some(&asked),
            &Error::budget(crate::error::BudgetCause::Spent, "2 credits"),
        );
        assert_eq!(tools(&calls), vec!["usage", "images"]);
        let retry = calls.get(1).expect("retry");
        assert_eq!(
            retry.arguments.get("num").and_then(Value::as_u64),
            Some(u64::from(SMALLER_RESULT_COUNT))
        );
        assert_eq!(
            retry.arguments.get("q").and_then(Value::as_str),
            Some("cats")
        );
        let value = retry.to_value();
        assert!(value.get("reason").and_then(Value::as_str).is_some());
    }

    #[test]
    fn a_smaller_count_is_offered_only_when_it_costs_less() {
        let refused = Error::budget(crate::error::BudgetCause::Spent, "1 credit");
        let search = find("search").expect("search spec");
        let asked = arguments(json!({"q": "apple", "num": 100}));
        assert_eq!(
            tools(&next_calls(search, Some(&asked), &refused)),
            vec!["usage"]
        );
        let images = find("images").expect("images spec");
        let small = arguments(json!({"q": "cats", "num": 5}));
        assert_eq!(
            tools(&next_calls(images, Some(&small), &refused)),
            vec!["usage"]
        );
        let scrape = find("scrape").expect("scrape spec");
        assert_eq!(tools(&next_calls(scrape, None, &refused)), vec!["usage"]);
    }

    #[test]
    fn exhausted_credits_and_upstream_failures_suggest_the_free_status_check() {
        let search = find("search").expect("search spec");
        let failures = [
            Error::CreditsExhausted {
                message: String::new(),
            },
            Error::Upstream {
                status: 503,
                message: String::new(),
            },
            Error::connect_failed(std::io::Error::other("refused")),
        ];
        for error in failures {
            assert_eq!(
                tools(&next_calls(search, None, &error)),
                vec!["status"],
                "{error:?}"
            );
        }
        let status = find("status").expect("status spec");
        let down = Error::Upstream {
            status: 503,
            message: String::new(),
        };
        assert!(next_calls(status, None, &down).is_empty());
    }

    #[test]
    fn a_failure_that_may_be_billed_points_to_usage_before_status() {
        let search = find("search").expect("search spec");
        for error in [
            Error::network("calling Serper", std::io::Error::other("reset")),
            Error::Upstream {
                status: 502,
                message: String::new(),
            },
        ] {
            assert!(!error.is_unbilled(), "{error:?}");
            assert!(error.remedy().contains("`usage`"), "{error:?}");
            assert_eq!(
                tools(&next_calls(search, None, &error)),
                vec!["usage", "status"],
                "{error:?}"
            );
        }
        for error in [Error::Cancelled, Error::DeadlineExceeded] {
            assert!(error.remedy().contains("`usage`"), "{error:?}");
            assert_eq!(
                tools(&next_calls(search, None, &error)),
                vec!["usage"],
                "{error:?}"
            );
        }
        let usage = find("usage").expect("usage spec");
        assert!(next_calls(usage, None, &Error::DeadlineExceeded).is_empty());
    }

    #[test]
    fn an_unbilled_retryable_failure_offers_the_same_call_after_a_wait() {
        let search = find("search").expect("search spec");
        let asked = arguments(json!({"q": "apple", "num": 20}));
        let unavailable = Error::Upstream {
            status: 503,
            message: String::new(),
        };
        let retry = retry_call(search, Some(&asked), &unavailable).expect("a 503 is retried");
        assert_eq!(retry.tool, "search");
        assert_eq!(retry.arguments, Value::Object(asked.clone()));
        assert_eq!(retry.after_secs, Some(DEFAULT_RETRY_AFTER_SECS));
        assert_eq!(
            retry.to_value().get("afterSecs").and_then(Value::as_u64),
            Some(DEFAULT_RETRY_AFTER_SECS)
        );
        let busy = Error::Refused {
            code: "ownserp.busy",
            message: "busy".to_owned(),
            remedy: "Retry after one second.",
        };
        let waited = retry_call(search, None, &busy).expect("busy is retried");
        assert_eq!(waited.after_secs, Some(1));
        assert_eq!(waited.arguments, json!({}));
        for free in [
            Error::RateLimited {
                message: String::new(),
            },
            Error::connect_failed(std::io::Error::other("refused")),
            Error::Upstream {
                status: 429,
                message: String::new(),
            },
            Error::Upstream {
                status: 500,
                message: String::new(),
            },
        ] {
            assert!(retry_call(search, None, &free).is_some(), "{free:?}");
        }
    }

    #[test]
    fn a_rate_limit_retry_waits_as_long_as_the_error_says() {
        let search = find("search").expect("search spec");
        for limited in [
            Error::RateLimited {
                message: String::new(),
            },
            Error::Upstream {
                status: 429,
                message: String::new(),
            },
        ] {
            let retry = retry_call(search, None, &limited).expect("a rate limit is retried");
            assert_eq!(retry.after_secs, limited.retry_after_secs(), "{limited:?}");
            assert_eq!(retry.after_secs, Some(60), "{limited:?}");
        }
    }

    #[test]
    fn a_billed_or_final_failure_offers_no_retry() {
        let search = find("search").expect("search spec");
        for error in [
            Error::Upstream {
                status: 502,
                message: String::new(),
            },
            Error::Upstream {
                status: 504,
                message: String::new(),
            },
            Error::Upstream {
                status: 401,
                message: String::new(),
            },
            Error::network("calling Serper", std::io::Error::other("reset")),
            Error::DeadlineExceeded,
            Error::Cancelled,
            Error::budget(crate::error::BudgetCause::Spent, "2 credits"),
            Error::InvalidArgs("q".to_owned()),
            Error::CreditsExhausted {
                message: String::new(),
            },
        ] {
            assert!(retry_call(search, None, &error).is_none(), "{error:?}");
        }
        let gateway = Error::Upstream {
            status: 502,
            message: String::new(),
        };
        assert!(
            next_calls(search, None, &gateway)
                .iter()
                .all(|call| call.after_secs.is_none())
        );
    }

    #[test]
    fn a_refused_research_run_offers_usage_and_a_run_without_page_reads() {
        let research = find("research").expect("research spec");
        let refused = Error::budget(crate::error::BudgetCause::Spent, "10 credits");
        let asked = arguments(json!({"question": "tides", "effort": "deep", "isPlanOnly": false}));
        let calls = next_calls(research, Some(&asked), &refused);
        assert_eq!(tools(&calls), vec!["usage", "research"]);
        let retry = calls.get(1).expect("retry");
        assert_eq!(
            retry.arguments,
            json!({"question": "tides", "effort": "deep", "maxPages": 0})
        );
        let without_reads = arguments(json!({"question": "tides", "maxPages": 0}));
        assert_eq!(
            tools(&next_calls(research, Some(&without_reads), &refused)),
            vec!["usage"]
        );
    }

    #[test]
    fn every_free_retryable_wait_gets_its_retry_call() {
        let search = find("search").expect("search spec");
        let waits = [
            Error::CallerRateLimited {
                message: "full".to_owned(),
                retry_after_secs: 30,
            },
            Error::LedgerBusy("held".to_owned()),
            crate::error::budget_refused(crate::error::BudgetCause::HeldElsewhere, "held"),
            Error::Refused {
                code: "ownserp.run_once_in_flight",
                message: "in flight".to_owned(),
                remedy: "wait",
            },
        ];
        for error in waits {
            let retry = retry_call(search, None, &error).expect("a free wait is retried");
            assert_eq!(retry.after_secs, error.retry_after_secs(), "{error:?}");
        }
        assert!(
            next_calls(
                search,
                None,
                &crate::error::budget_refused(crate::error::BudgetCause::HeldHere, "held")
            )
            .is_empty()
        );
    }

    #[test]
    fn a_refused_tool_is_dropped_from_the_suggested_calls() {
        let mut body = json!({
            "code": "ownserp.budget_refused",
            "nextCalls": [
                {"tool": "usage", "arguments": {}, "reason": "free"},
                {"tool": "images", "arguments": {"num": 10}, "reason": "cheaper"}
            ]
        });
        drop_refused_calls(&mut body, "images", |tool| tool != "usage");
        assert_eq!(body["nextCalls"].as_array().map(Vec::len), Some(1));
        assert_eq!(body["nextCalls"][0]["tool"], "images");
        drop_refused_calls(&mut body, "search", |_| false);
        assert!(body.get("nextCalls").is_none());
    }

    #[test]
    fn other_errors_carry_no_next_calls() {
        let search = find("search").expect("search spec");
        for error in [
            Error::InvalidArgs("num".to_owned()),
            Error::RateLimited {
                message: String::new(),
            },
            Error::Upstream {
                status: 401,
                message: String::new(),
            },
        ] {
            assert!(next_calls(search, None, &error).is_empty(), "{error:?}");
        }
    }
}
