use serde_json::{Map, Value, json};

use crate::cost::Endpoint;
use crate::error::Error;
use crate::tools::specs::{STATUS_TOOL, ToolKind, ToolSpec, USAGE_TOOL};

const MAX_NEXT_CALLS: usize = 3;
const SMALLER_RESULT_COUNT: u8 = 10;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NextCall {
    pub(crate) tool: &'static str,
    pub(crate) arguments: Value,
    pub(crate) reason: String,
}

impl NextCall {
    pub(crate) fn to_value(&self) -> Value {
        json!({
            "tool": self.tool,
            "arguments": self.arguments,
            "reason": self.reason,
        })
    }
}

pub(crate) fn next_calls(
    spec: &ToolSpec,
    arguments: Option<&Map<String, Value>>,
    error: &Error,
) -> Vec<NextCall> {
    let mut calls = Vec::new();
    match error {
        Error::BudgetRefused(_) => {
            if spec.kind != ToolKind::Usage {
                calls.push(NextCall {
                    tool: USAGE_TOOL,
                    arguments: json!({}),
                    reason: "Free: shows the credits spent and the budget left.".to_owned(),
                });
            }
            calls.extend(smaller_result_count(spec, arguments));
        }
        Error::CreditsExhausted { .. } => calls.extend(status_check(
            spec,
            "Free: confirms the search API is up once the account is topped up.",
        )),
        _ if error.code() == "ownserp.upstream_failed" => calls.extend(status_check(
            spec,
            "Free: checks whether the search API is up before a retry.",
        )),
        _ => {}
    }
    calls.truncate(MAX_NEXT_CALLS);
    calls
}

fn status_check(spec: &ToolSpec, reason: &str) -> Option<NextCall> {
    (spec.kind != ToolKind::Status).then(|| NextCall {
        tool: STATUS_TOOL,
        arguments: json!({}),
        reason: reason.to_owned(),
    })
}

fn smaller_result_count(
    spec: &ToolSpec,
    arguments: Option<&Map<String, Value>>,
) -> Option<NextCall> {
    let endpoint = spec.endpoint?;
    if spec.kind != ToolKind::Search || endpoint == Endpoint::Autocomplete {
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
            &Error::BudgetRefused("2 credits".to_owned()),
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
        let refused = Error::BudgetRefused("1 credit".to_owned());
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
            Error::network("calling Serper", std::io::Error::other("reset")),
            Error::ConnectFailed {
                message: String::new(),
            },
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
    fn other_errors_carry_no_next_calls() {
        let search = find("search").expect("search spec");
        for error in [
            Error::InvalidArgs("num".to_owned()),
            Error::RateLimited {
                message: String::new(),
            },
            Error::DeadlineExceeded,
            Error::Cancelled,
            Error::Upstream {
                status: 401,
                message: String::new(),
            },
        ] {
            assert!(next_calls(search, None, &error).is_empty(), "{error:?}");
        }
    }
}
