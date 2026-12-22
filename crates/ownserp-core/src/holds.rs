use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::cost::{Endpoint, SCRAPE_RESERVATION_CREDITS, research_credits};
use crate::tools::args::{
    BatchArgs, BatchKind, RESEARCH_RESULT_COUNT, ResearchAngle, ResearchArgs,
};
use crate::tools::specs::{self, ToolKind};

const RESEARCH_ANGLES: [ResearchAngle; 5] = [
    ResearchAngle::Search,
    ResearchAngle::News,
    ResearchAngle::Scholar,
    ResearchAngle::Patents,
    ResearchAngle::Videos,
];

pub(crate) fn scrape_tool() -> Option<&'static str> {
    specs::SPECS
        .iter()
        .find(|spec| spec.kind == ToolKind::Scrape)
        .map(|spec| spec.name)
}

pub(crate) fn worst_hold(
    name: &str,
    arguments: Option<&Map<String, Value>>,
    can_read_pages: bool,
) -> u64 {
    let Some(spec) = specs::find(name) else {
        return 0;
    };
    let held = match spec.kind {
        ToolKind::Scrape => Some(SCRAPE_RESERVATION_CREDITS),
        ToolKind::Batch => batch_hold(arguments),
        ToolKind::Research => research_hold(arguments, can_read_pages),
        _ => spec.estimated_credits().map(|usual| {
            let num = arguments
                .and_then(|given| given.get("num"))
                .and_then(Value::as_u64)
                .and_then(|num| u8::try_from(num).ok());
            spec.endpoint
                .filter(|_| usual > 0)
                .map_or(usual, |endpoint| endpoint.estimated_cost(num).get())
        }),
    };
    u64::from(held.unwrap_or(0))
}

pub(crate) fn least_hold(name: &str) -> u64 {
    match specs::find(name).map(|spec| spec.kind) {
        Some(ToolKind::Research) | None => 0,
        Some(ToolKind::Batch) => u64::from(BatchKind::Search.endpoint().estimated_cost(None).get()),
        Some(_) => worst_hold(name, None, true),
    }
}

fn batch_hold(arguments: Option<&Map<String, Value>>) -> Option<u32> {
    let args: BatchArgs = parsed(arguments)?;
    let endpoint = args.kind.endpoint();
    Some(args.queries.iter().fold(0u32, |sum, query| {
        sum.saturating_add(endpoint.estimated_cost(query.num).get())
    }))
}

fn research_hold(arguments: Option<&Map<String, Value>>, can_read_pages: bool) -> Option<u32> {
    let args: ResearchArgs = parsed(arguments)?;
    if args.is_plan_only == Some(true) {
        return Some(0);
    }
    let pages = if can_read_pages {
        args.page_reads().ok()?.min(args.source_count().ok()?)
    } else {
        0
    };
    let searches: Vec<Endpoint> = match args.asked_angles().ok()? {
        Some(angles) => angles.into_iter().map(ResearchAngle::endpoint).collect(),
        None => {
            let costliest = RESEARCH_ANGLES
                .into_iter()
                .map(ResearchAngle::endpoint)
                .max_by_key(|endpoint| {
                    endpoint.estimated_cost(Some(RESEARCH_RESULT_COUNT)).get()
                })?;
            vec![costliest; args.effort().angle_count()]
        }
    };
    Some(research_credits(&searches, RESEARCH_RESULT_COUNT, pages).1)
}

fn parsed<T: DeserializeOwned>(arguments: Option<&Map<String, Value>>) -> Option<T> {
    let mut given = arguments.cloned().unwrap_or_default();
    given.remove(crate::tools::RUN_ONCE_KEY);
    serde_json::from_value(Value::Object(given)).ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_tool_holds_its_worst_price() {
        let hold = |name: &str, arguments: Value| worst_hold(name, arguments.as_object(), true);
        assert_eq!(hold("search", json!({"q": "apple"})), 1);
        assert_eq!(hold("images", json!({"q": "cats", "num": 40})), 2);
        assert_eq!(hold("maps", json!({"q": "coffee"})), 3);
        assert_eq!(hold("status", json!({})), 0);
        assert_eq!(hold("scrape", json!({"url": "https://example.com"})), 10);
        let queries = json!({"kind": "images", "queries": [{"q": "a"}, {"q": "b", "num": 40}]});
        assert_eq!(hold("batch", queries), 3);
        assert_eq!(hold("research", json!({"question": "tides"})), 2 + 6 * 10);
        let named = json!({"question": "tides", "angles": ["news"], "maxPages": 1});
        assert_eq!(hold("research", named), 1 + 10);
        let plan = json!({"question": "tides", "isPlanOnly": true});
        assert_eq!(hold("research", plan), 0);
        assert_eq!(hold("nope", json!({})), 0);
    }

    #[test]
    fn a_run_once_key_does_not_change_the_hold() {
        let hold = |name: &str, arguments: Value| worst_hold(name, arguments.as_object(), true);
        let batch = json!({
            "kind": "news",
            "queries": [{"q": "a"}, {"q": "b"}],
            "runOnceKey": "batch-key-01",
        });
        assert_eq!(hold("batch", batch), 2);
        let research = json!({
            "question": "tides",
            "angles": ["news"],
            "maxPages": 1,
            "runOnceKey": "research-key",
        });
        assert_eq!(hold("research", research), 1 + 10);
    }
}
