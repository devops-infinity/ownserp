use std::sync::Arc;
use std::time::Duration;

use rmcp::model::JsonObject;

use crate::config::Settings;
use crate::cost::Endpoint;
use crate::response::{
    BatchOutput, Envelope, ImageItem, LensItem, ListOutput, LocationItem, NewsItem, OrganicItem,
    PatentItem, PlaceItem, ResearchOutput, ResolveOutput, ReviewItem, ScholarItem, ScrapeOutput,
    ShoppingItem, StatusOutput, Suggestion, UsageOutput, VideoItem,
};
use crate::tools::output_schema;

pub(crate) const STATUS_TOOL: &str = "status";
pub(crate) const USAGE_TOOL: &str = "usage";
pub(crate) const BATCH_TOOL: &str = "batch";
pub(crate) const RESEARCH_TOOL: &str = "research";
// A research run chains several searches and page reads inside one call deadline.
const RESEARCH_TIMEOUT_FACTOR: u64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum ToolKind {
    Search,
    Autocomplete,
    Reviews,
    Lens,
    Scrape,
    Locations,
    Resolve,
    Batch,
    Research,
    Status,
    Usage,
}

/// Registry entry for one tool.
#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    /// Tool name used by MCP, REST, and the command line.
    pub name: &'static str,
    /// Human-readable title of the tool.
    pub title: &'static str,
    pub(crate) description: &'static str,
    pub(crate) kind: ToolKind,
    pub(crate) endpoint: Option<Endpoint>,
    pub(crate) output_schema: fn() -> Arc<JsonObject>,
    pub(crate) example: &'static str,
    pub(crate) runs_as_task: bool,
}

impl ToolSpec {
    /// REST route that serves this tool.
    #[must_use]
    pub fn rest_path(&self) -> String {
        format!("/v1/{}", self.name)
    }

    /// HTTP methods the REST route of this tool accepts.
    #[must_use]
    pub fn rest_methods(&self) -> &'static [&'static str] {
        match self.kind {
            ToolKind::Status | ToolKind::Usage | ToolKind::Locations | ToolKind::Resolve => {
                &["GET", "POST"]
            }
            ToolKind::Search
            | ToolKind::Autocomplete
            | ToolKind::Reviews
            | ToolKind::Lens
            | ToolKind::Scrape
            | ToolKind::Batch
            | ToolKind::Research => &["POST"],
        }
    }

    /// Credits one call usually costs, or None when a batch or a research run sums its own price.
    #[must_use]
    pub fn estimated_credits(&self) -> Option<u32> {
        if free(self) {
            return Some(0);
        }
        self.endpoint
            .map(|endpoint| endpoint.estimated_cost(None).get())
    }

    /// Sentence that states the price of one call.
    #[must_use]
    pub fn price(&self) -> String {
        cost_sentence(self)
    }

    pub(crate) fn takes_query_operators(&self) -> bool {
        self.kind == ToolKind::Search && self.endpoint.is_some_and(Endpoint::takes_query_operators)
    }

    pub(crate) fn requires_api_key(&self) -> bool {
        matches!(self.kind, ToolKind::Batch | ToolKind::Research)
            || self
                .endpoint
                .is_some_and(|endpoint| endpoint.requires_key())
    }

    /// Longest a call to this tool may run, from its endpoint timeout or the configured one.
    #[must_use]
    pub fn call_deadline(&self, settings: &Settings) -> Duration {
        crate::client::call_deadline(self.request_timeout_secs(settings.request_timeout_secs()))
    }

    pub(crate) fn request_timeout_secs(&self, profile_secs: u64) -> u64 {
        if self.kind == ToolKind::Research {
            return profile_secs.saturating_mul(RESEARCH_TIMEOUT_FACTOR);
        }
        self.endpoint.map_or(profile_secs, |endpoint| {
            endpoint.request_timeout_secs(profile_secs)
        })
    }
}

/// Every tool the server can serve.
pub const SPECS: &[ToolSpec] = &[
    ToolSpec {
        name: "search",
        title: "Google web search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Search),
        description: "Google web results with knowledge graph, answer box, and related searches, over the last year and with redirect links resolved to their destinations. Use it for general research; use the news tool for dated stories and the scholar tool for papers.",
        output_schema: output_schema::<Envelope<OrganicItem>>,
        example: r#"{"q":"apple inc","num":10}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "images",
        title: "Google image search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Images),
        description: "Google image results with dimensions, source, and thumbnail links. Use it when the answer needs a picture, not prose.",
        output_schema: output_schema::<ListOutput<ImageItem>>,
        example: r#"{"q":"golden gate bridge"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "news",
        title: "Google news search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::News),
        description: "Google news results with source and publication date, verbatim including relative dates. Use it for current events; the search tool covers evergreen pages.",
        output_schema: output_schema::<ListOutput<NewsItem>>,
        example: r#"{"q":"interest rates","tbs":"qdr:w"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "places",
        title: "Google places search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Places),
        description: "Local business results with address, rating, phone, and website, filtered by a location name from the locations tool. Use the maps tool when a map viewport matters.",
        output_schema: output_schema::<ListOutput<PlaceItem>>,
        example: r#"{"q":"coffee","location":"Dhaka, Bangladesh"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "maps",
        title: "Google maps search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Maps),
        description: "Map-anchored place results using an ll viewport in @lat,lng,zoomz form. Use it when results must sit near a coordinate; the places tool takes a named location instead.",
        output_schema: output_schema::<ListOutput<PlaceItem>>,
        example: r#"{"q":"coffee","ll":"@40.75,-73.98,14z"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "videos",
        title: "Google video search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Videos),
        description: "Google video results with duration, channel, and publish date. Use it to find talks or tutorials rather than written pages.",
        output_schema: output_schema::<ListOutput<VideoItem>>,
        example: r#"{"q":"rust async tutorial"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "shopping",
        title: "Google shopping search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Shopping),
        description: "Product listings with price, seller, and delivery text. Use it for prices and availability; the search tool returns editorial pages.",
        output_schema: output_schema::<ListOutput<ShoppingItem>>,
        example: r#"{"q":"noise cancelling headphones"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "scholar",
        title: "Google scholar search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Scholar),
        description: "Academic papers with publication info, year, and citation counts. Use it for research literature; the search tool returns pages about the topic.",
        output_schema: output_schema::<ListOutput<ScholarItem>>,
        example: r#"{"q":"transformer attention","publishedAfter":"2020-01-01"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "patents",
        title: "Google patents search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Patents),
        description: "Patent records with assignee, publication number, and filing dates. Use it for prior-art checks.",
        output_schema: output_schema::<ListOutput<PatentItem>>,
        example: r#"{"q":"solid state battery"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "autocomplete",
        title: "Google autocomplete",
        kind: ToolKind::Autocomplete,
        endpoint: Some(Endpoint::Autocomplete),
        description: "Query suggestions for a partial phrase, with gl and hl as the only search filters. Use it to widen or correct a query before a paid search. Batch is not supported.",
        output_schema: output_schema::<ListOutput<Suggestion>>,
        example: r#"{"q":"how to"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "reviews",
        title: "Place reviews",
        kind: ToolKind::Reviews,
        endpoint: Some(Endpoint::Reviews),
        description: "Reviews for one place, selected by cid, fid, or placeId, with cursor pagination through nextPageToken. Use it after the places tool returns a place identifier. Batch is not supported.",
        output_schema: output_schema::<ListOutput<ReviewItem>>,
        example: r#"{"placeId":"ChIJN1t_tDeuEmsRUsoyG83frY4"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "lens",
        title: "Reverse image search",
        kind: ToolKind::Lens,
        endpoint: Some(Endpoint::Lens),
        description: "Reverse image search for a public image URL, returning visual matches. Use it when a picture itself is the query. Batch is not supported.",
        output_schema: output_schema::<ListOutput<LensItem>>,
        example: r#"{"url":"https://example.org/photo.jpg"}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "scrape",
        title: "Extract page content",
        kind: ToolKind::Scrape,
        endpoint: Some(Endpoint::Scrape),
        description: "Extract readable content from one public page as Markdown, plus text when it differs from the Markdown, optionally with images, links, and videos. Use it after a search returns a URL worth reading.",
        output_schema: output_schema::<ScrapeOutput>,
        example: r#"{"url":"https://example.org/article","maxChars":20000}"#,
        runs_as_task: true,
    },
    ToolSpec {
        name: "locations",
        title: "Look up a location name",
        kind: ToolKind::Locations,
        endpoint: Some(Endpoint::Locations),
        description: "Canonical location names for a place term, to pass as the location argument elsewhere. Call it before a location-filtered search.",
        output_schema: output_schema::<ListOutput<LocationItem>>,
        example: r#"{"q":"dhaka","limit":5}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: "resolve",
        title: "Resolve Google redirect links",
        kind: ToolKind::Resolve,
        endpoint: Some(Endpoint::Resolve),
        description: "Real destination URLs for the https://www.google.com/goto links a search returns; any other link is refused. Send the links from a recent search. It waits for Google, so it answers in about 30 seconds right after a search; when links are not ready, the response carries retryAfter and the same links are sent again after that many seconds.",
        output_schema: output_schema::<ResolveOutput>,
        example: r#"{"links":["https://www.google.com/goto?url=CAESabc"]}"#,
        runs_as_task: true,
    },
    ToolSpec {
        name: RESEARCH_TOOL,
        title: "Research a question",
        kind: ToolKind::Research,
        endpoint: None,
        description: "Answer one question in a bounded run: it searches 1 to 3 angles picked from the question words and the effort, or up to 4 named in angles, merges the results by URL, reads the best pages through scrape at most 2 per host, and returns numbered sources with the passages that match the question, a verdict of empty, thin, or sufficient with its reasons, and up to 3 next calls. Every search and page read is reserved, sent, and recorded on its own, and a budget refusal stops the run with what it gathered. Set isPlanOnly to see the plan and its credit estimate without spending.",
        output_schema: output_schema::<ResearchOutput>,
        example: r#"{"question":"what did recent papers find about transformer attention","effort":"quick"}"#,
        runs_as_task: true,
    },
    ToolSpec {
        name: BATCH_TOOL,
        title: "Batch search",
        kind: ToolKind::Batch,
        endpoint: None,
        description: "Run up to 100 queries against one search family in a single call. When the request carries a progressToken, the server sends one progress notification per finished query. Disabled until enable_batch = true is set in the profile, which the server and the command line both read; `ownserp serve --enable-batch` also turns it on for that server.",
        output_schema: output_schema::<BatchOutput>,
        example: r#"{"kind":"search","queries":[{"q":"apple inc"},{"q":"microsoft"}]}"#,
        runs_as_task: true,
    },
    ToolSpec {
        name: STATUS_TOOL,
        title: "Upstream service status",
        kind: ToolKind::Status,
        endpoint: None,
        description: "Health of the upstream search API from api.serper.dev, unauthenticated and free. Call it before a long run, or when another tool reports an upstream failure.",
        output_schema: output_schema::<StatusOutput>,
        example: r#"{}"#,
        runs_as_task: false,
    },
    ToolSpec {
        name: USAGE_TOOL,
        title: "Session usage and spend",
        kind: ToolKind::Usage,
        endpoint: None,
        description: "Call count, credits, dollars, tokens served and saved, cache hits, and the budget left for this ledger, read locally with no network call. Set live to also probe the account balance.",
        output_schema: output_schema::<UsageOutput>,
        example: r#"{"live":false}"#,
        runs_as_task: false,
    },
];

pub(crate) fn switch(spec: &ToolSpec) -> Option<&'static str> {
    (spec.kind == ToolKind::Batch).then_some("enable_batch")
}

pub(crate) fn enabled(spec: &ToolSpec, settings: &Settings) -> bool {
    settings.disabled_by(spec.name, switch(spec)).is_none()
}

pub(crate) fn free(spec: &ToolSpec) -> bool {
    match spec.kind {
        ToolKind::Status | ToolKind::Usage | ToolKind::Locations | ToolKind::Resolve => true,
        ToolKind::Search
        | ToolKind::Autocomplete
        | ToolKind::Reviews
        | ToolKind::Lens
        | ToolKind::Scrape
        | ToolKind::Batch
        | ToolKind::Research => false,
    }
}

fn smallest_reservation(spec: &ToolSpec) -> u64 {
    match spec.kind {
        ToolKind::Scrape => u64::from(crate::cost::SCRAPE_RESERVATION_CREDITS),
        _ => spec.estimated_credits().map_or(1, u64::from).max(1),
    }
}

/// Each enabled paid tool that the per-call ceiling or the session budget refuses on every call, with the reason.
#[must_use]
pub fn tools_closed_by_limits(settings: &Settings) -> Vec<(&'static str, String)> {
    let ceiling = settings.per_call_credit_ceiling().map(u64::from);
    let budget = settings.session_budget_credits().map(crate::Credits::get);
    enabled_specs(settings)
        .into_iter()
        .filter(|spec| !free(spec))
        .filter_map(|spec| {
            let smallest = smallest_reservation(spec);
            let reason = match (ceiling, budget) {
                (Some(limit), _) if smallest > limit => format!(
                    "reserves at least {smallest} credits per call, above per_call_credit_ceiling {limit}"
                ),
                (_, Some(limit)) if smallest > limit => format!(
                    "reserves at least {smallest} credits per call, above session_budget_credits {limit}"
                ),
                _ => return None,
            };
            Some((spec.name, reason))
        })
        .collect()
}

pub(crate) fn enabled_specs(settings: &Settings) -> Vec<&'static ToolSpec> {
    SPECS
        .iter()
        .filter(|spec| enabled(spec, settings))
        .collect()
}

pub(crate) fn find(name: &str) -> Option<&'static ToolSpec> {
    SPECS.iter().find(|spec| spec.name == name)
}

pub(crate) fn cost_sentence(spec: &ToolSpec) -> String {
    match (spec.kind, spec.endpoint) {
        (ToolKind::Search, Some(Endpoint::Images)) => {
            "Costs 1 credit, doubling to 2 when num exceeds 10.".to_owned()
        }
        (ToolKind::Scrape, _) => {
            "Costs 2, 6, or 10 credits by page difficulty, while the response reports the actual figure. The session budget reserves 10 credits before the call.".to_owned()
        }
        (ToolKind::Batch, _) => "Every query costs its single price.".to_owned(),
        (ToolKind::Research, _) => {
            "Costs the sum of its sub-calls: 1 credit per search angle and 2, 6, or 10 credits per page read, each read reserving 10 credits before it is sent; isPlanOnly costs nothing.".to_owned()
        }
        (ToolKind::Locations | ToolKind::Resolve | ToolKind::Usage | ToolKind::Status, _) => {
            "Free.".to_owned()
        }
        (_, endpoint) => {
            let credits = endpoint.map_or(0, |endpoint| endpoint.base_cost().get());
            match credits {
                0 => "Free.".to_owned(),
                1 => "Costs 1 credit.".to_owned(),
                other => format!("Costs {other} credits."),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_below_a_tools_smallest_reservation_closes_that_tool() {
        let scratch = crate::scratch_dir::ScratchDir::new("specs-closed-by-limits");
        let settings_with = |profile: &str| {
            std::fs::write(scratch.profile(), profile).expect("profile");
            crate::config::test_support::settings_in(&scratch, &[], |overrides| overrides)
        };
        let names = |profile: &str| -> Vec<&'static str> {
            tools_closed_by_limits(&settings_with(profile))
                .into_iter()
                .map(|(name, _)| name)
                .collect()
        };
        assert!(names("").is_empty());
        let ceiling = names("per_call_credit_ceiling = 5\n");
        assert_eq!(ceiling, ["scrape"]);
        let budget = names("session_budget_credits = 2\n");
        assert!(
            budget.contains(&"maps") && budget.contains(&"lens"),
            "{budget:?}"
        );
        assert!(budget.contains(&"scrape"), "{budget:?}");
        assert!(
            !budget.contains(&"search") && !budget.contains(&"shopping"),
            "{budget:?}"
        );
        let settings = settings_with("per_call_credit_ceiling = 0\n");
        assert!(
            tools_closed_by_limits(&settings)
                .iter()
                .all(
                    |(name, reason)| !free(find(name).expect("spec")) && reason.contains("ceiling")
                )
        );
    }
    use crate::tools::args::{
        AutocompleteArgs, BatchArgs, LensArgs, LocationsArgs, PlainSearchArgs, ResearchArgs,
        ResolveArgs, ReviewsArgs, ScrapeArgs, SearchArgs, StatusArgs, UsageArgs,
    };
    use crate::tools::research::ResearchRequest;

    fn accepted<T: serde::de::DeserializeOwned>(spec: &ToolSpec, example: &serde_json::Value) -> T {
        serde_json::from_value(example.clone())
            .unwrap_or_else(|error| panic!("{} example was refused: {error}", spec.name))
    }

    #[test]
    fn every_example_is_a_json_object_its_tool_accepts() {
        for spec in SPECS {
            let example: serde_json::Value =
                serde_json::from_str(spec.example).expect("the example is JSON");
            assert!(
                example.is_object(),
                "{} example is not an object",
                spec.name
            );
            let built = match spec.kind {
                ToolKind::Search => {
                    let endpoint = spec.endpoint.expect("endpoint");
                    let args = if spec.takes_query_operators() {
                        accepted::<SearchArgs>(spec, &example)
                    } else {
                        SearchArgs::from(accepted::<PlainSearchArgs>(spec, &example))
                    };
                    args.body(endpoint, None).map(drop)
                }
                ToolKind::Autocomplete => {
                    SearchArgs::from(accepted::<AutocompleteArgs>(spec, &example))
                        .body(Endpoint::Autocomplete, None)
                        .map(drop)
                }
                ToolKind::Reviews => accepted::<ReviewsArgs>(spec, &example).body().map(drop),
                ToolKind::Lens => accepted::<LensArgs>(spec, &example).body().map(drop),
                ToolKind::Scrape => {
                    let args = accepted::<ScrapeArgs>(spec, &example);
                    args.body().and_then(|_| args.window()).map(drop)
                }
                ToolKind::Locations => accepted::<LocationsArgs>(spec, &example).query().map(drop),
                ToolKind::Resolve => accepted::<ResolveArgs>(spec, &example).body().map(drop),
                ToolKind::Batch => accepted::<BatchArgs>(spec, &example).bodies(None).map(drop),
                ToolKind::Research => {
                    let args = accepted::<ResearchArgs>(spec, &example);
                    ResearchRequest::new(&args).map(drop)
                }
                ToolKind::Status => {
                    accepted::<StatusArgs>(spec, &example);
                    Ok(())
                }
                ToolKind::Usage => {
                    accepted::<UsageArgs>(spec, &example);
                    Ok(())
                }
            };
            assert!(built.is_ok(), "{} example: {built:?}", spec.name);
        }
    }

    #[test]
    fn only_the_web_search_families_take_query_operators() {
        let shaped: Vec<&str> = SPECS
            .iter()
            .filter(|spec| spec.takes_query_operators())
            .map(|spec| spec.name)
            .collect();
        assert_eq!(
            shaped.join(", "),
            "search, images, news, videos, scholar, patents"
        );
    }

    #[test]
    fn the_rest_methods_and_prices_follow_the_tool_kind() {
        let usage = find("usage").expect("usage spec");
        assert_eq!(usage.rest_methods(), ["GET", "POST"]);
        assert_eq!(usage.estimated_credits(), Some(0));
        assert_eq!(usage.price(), "Free.");
        let resolve = find("resolve").expect("resolve spec");
        assert_eq!(resolve.rest_methods(), ["GET", "POST"]);
        let search = find("search").expect("search spec");
        assert_eq!(search.rest_methods(), ["POST"]);
        assert_eq!(search.estimated_credits(), Some(1));
        assert_eq!(search.price(), "Costs 1 credit.");
        let batch = find("batch").expect("batch spec");
        assert_eq!(batch.estimated_credits(), None);
        let lens = find("lens").expect("lens spec");
        assert_eq!(lens.estimated_credits(), Some(3));
    }

    #[test]
    fn the_lens_description_states_its_price_once() {
        let spec = find("lens").expect("lens spec");
        assert!(!spec.description.contains("Costs 3 credits"));
        assert!(cost_sentence(spec).contains("Costs 3 credits"));
    }

    #[test]
    fn every_name_is_unique_and_free_of_the_vendor_prefix() {
        let mut seen = std::collections::BTreeSet::new();
        for spec in SPECS {
            assert!(seen.insert(spec.name), "{} is duplicated", spec.name);
            assert!(
                !spec.name.contains("serper"),
                "{} names the vendor",
                spec.name
            );
        }
    }

    #[test]
    fn resolve_waits_longer_than_the_default_and_never_less_than_the_profile() {
        let resolve = find("resolve").expect("resolve spec");
        assert_eq!(resolve.request_timeout_secs(30), 90);
        assert_eq!(resolve.request_timeout_secs(300), 300);
        let search = find("search").expect("search spec");
        assert_eq!(search.request_timeout_secs(30), 30);
        let batch = find("batch").expect("batch spec");
        assert_eq!(batch.request_timeout_secs(45), 45);
    }

    #[test]
    fn the_batch_description_promises_one_progress_report_per_query() {
        let batch = find("batch").expect("batch spec");
        assert!(batch.description.contains("progressToken"));
        assert!(
            batch
                .description
                .contains("one progress notification per finished query")
        );
    }

    #[test]
    fn research_is_paid_keyed_posted_and_given_a_longer_deadline() {
        let research = find("research").expect("research spec");
        assert!(!free(research));
        assert!(research.requires_api_key());
        assert_eq!(research.rest_methods(), ["POST"]);
        assert_eq!(research.estimated_credits(), None);
        assert!(research.price().contains("sum of its sub-calls"));
        assert_eq!(research.request_timeout_secs(30), 120);
        assert!(switch(research).is_none());
    }

    #[test]
    fn every_rest_path_follows_the_tool_name() {
        let spec = find("search").expect("search spec");
        assert_eq!(spec.rest_path(), "/v1/search");
    }
}
