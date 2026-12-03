use std::sync::Arc;
use std::time::Duration;

use rmcp::model::JsonObject;

use crate::config::Settings;
use crate::cost::Endpoint;
use crate::response::{
    BatchOutput, Envelope, ImageItem, LensItem, ListOutput, LocationItem, NewsItem, OrganicItem,
    PatentItem, PlaceItem, ResolveOutput, ReviewItem, ScholarItem, ScrapeOutput, ShoppingItem,
    StatusOutput, Suggestion, UsageOutput, VideoItem,
};
use crate::tools::output_schema;

pub(crate) const STATUS_TOOL: &str = "status";
pub(crate) const USAGE_TOOL: &str = "usage";
pub(crate) const BATCH_TOOL: &str = "batch";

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
}

impl ToolSpec {
    #[must_use]
    pub(crate) fn rest_path(&self) -> String {
        format!("/v1/{}", self.name)
    }

    pub(crate) fn requires_api_key(&self) -> bool {
        self.kind == ToolKind::Batch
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
    },
    ToolSpec {
        name: "images",
        title: "Google image search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Images),
        description: "Google image results with dimensions, source, and thumbnail links. Use it when the answer needs a picture, not prose.",
        output_schema: output_schema::<ListOutput<ImageItem>>,
    },
    ToolSpec {
        name: "news",
        title: "Google news search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::News),
        description: "Google news results with source and publication date, verbatim including relative dates. Use it for current events; the search tool covers evergreen pages.",
        output_schema: output_schema::<ListOutput<NewsItem>>,
    },
    ToolSpec {
        name: "places",
        title: "Google places search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Places),
        description: "Local business results with address, rating, phone, and website, filtered by a location name from the locations tool. Use the maps tool when a map viewport matters.",
        output_schema: output_schema::<ListOutput<PlaceItem>>,
    },
    ToolSpec {
        name: "maps",
        title: "Google maps search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Maps),
        description: "Map-anchored place results using an ll viewport in @lat,lng,zoomz form. Use it when results must sit near a coordinate; the places tool takes a named location instead.",
        output_schema: output_schema::<ListOutput<PlaceItem>>,
    },
    ToolSpec {
        name: "videos",
        title: "Google video search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Videos),
        description: "Google video results with duration, channel, and publish date. Use it to find talks or tutorials rather than written pages.",
        output_schema: output_schema::<ListOutput<VideoItem>>,
    },
    ToolSpec {
        name: "shopping",
        title: "Google shopping search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Shopping),
        description: "Product listings with price, seller, and delivery text. Use it for prices and availability; the search tool returns editorial pages.",
        output_schema: output_schema::<ListOutput<ShoppingItem>>,
    },
    ToolSpec {
        name: "scholar",
        title: "Google scholar search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Scholar),
        description: "Academic papers with publication info, year, and citation counts. Use it for research literature; the search tool returns pages about the topic.",
        output_schema: output_schema::<ListOutput<ScholarItem>>,
    },
    ToolSpec {
        name: "patents",
        title: "Google patents search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Patents),
        description: "Patent records with assignee, publication number, and filing dates. Use it for prior-art checks.",
        output_schema: output_schema::<ListOutput<PatentItem>>,
    },
    ToolSpec {
        name: "autocomplete",
        title: "Google autocomplete",
        kind: ToolKind::Autocomplete,
        endpoint: Some(Endpoint::Autocomplete),
        description: "Query suggestions for a partial phrase, with gl and hl as the only search filters. Use it to widen or correct a query before a paid search. Batch is not supported.",
        output_schema: output_schema::<ListOutput<Suggestion>>,
    },
    ToolSpec {
        name: "reviews",
        title: "Place reviews",
        kind: ToolKind::Reviews,
        endpoint: Some(Endpoint::Reviews),
        description: "Reviews for one place, selected by cid, fid, or placeId, with cursor pagination through nextPageToken. Use it after the places tool returns a place identifier. Batch is not supported.",
        output_schema: output_schema::<ListOutput<ReviewItem>>,
    },
    ToolSpec {
        name: "lens",
        title: "Reverse image search",
        kind: ToolKind::Lens,
        endpoint: Some(Endpoint::Lens),
        description: "Reverse image search for a public image URL, returning visual matches. Use it when a picture itself is the query. Batch is not supported.",
        output_schema: output_schema::<ListOutput<LensItem>>,
    },
    ToolSpec {
        name: "scrape",
        title: "Extract page content",
        kind: ToolKind::Scrape,
        endpoint: Some(Endpoint::Scrape),
        description: "Extract readable content from one public page as Markdown, plus text when it differs from the Markdown, optionally with images, links, and videos. Use it after a search returns a URL worth reading.",
        output_schema: output_schema::<ScrapeOutput>,
    },
    ToolSpec {
        name: "locations",
        title: "Look up a location name",
        kind: ToolKind::Locations,
        endpoint: Some(Endpoint::Locations),
        description: "Canonical location names for a place term, to pass as the location argument elsewhere. Call it before a location-filtered search.",
        output_schema: output_schema::<ListOutput<LocationItem>>,
    },
    ToolSpec {
        name: "resolve",
        title: "Resolve Google redirect links",
        kind: ToolKind::Resolve,
        endpoint: Some(Endpoint::Resolve),
        description: "Real destination URLs for the https://www.google.com/goto links a search returns; any other link is refused. Send the links from a recent search. It waits for Google, so it answers in about 30 seconds right after a search; when links are not ready, the response carries retryAfter and the same links are sent again after that many seconds.",
        output_schema: output_schema::<ResolveOutput>,
    },
    ToolSpec {
        name: BATCH_TOOL,
        title: "Batch search",
        kind: ToolKind::Batch,
        endpoint: None,
        description: "Run up to 100 queries against one search family in a single call. Disabled until enable_batch = true is set in the profile or OWNSERP_ENABLE_BATCH=true in the environment, which the server and the command line both read; `ownserp serve --enable-batch` also turns it on for that server.",
        output_schema: output_schema::<BatchOutput>,
    },
    ToolSpec {
        name: STATUS_TOOL,
        title: "Upstream service status",
        kind: ToolKind::Status,
        endpoint: None,
        description: "Health of the upstream search API from api.serper.dev, unauthenticated and free. Call it before a long run, or when another tool reports an upstream failure.",
        output_schema: output_schema::<StatusOutput>,
    },
    ToolSpec {
        name: USAGE_TOOL,
        title: "Session usage and spend",
        kind: ToolKind::Usage,
        endpoint: None,
        description: "Call count, credits, dollars, tokens served and saved, cache hits, and the budget left for this ledger, read locally with no network call. Set live to also probe the account balance.",
        output_schema: output_schema::<UsageOutput>,
    },
];

pub(crate) fn switch(spec: &ToolSpec) -> Option<&'static str> {
    (spec.kind == ToolKind::Batch).then_some("enable_batch")
}

pub(crate) fn enabled(spec: &ToolSpec, settings: &Settings) -> bool {
    switch(spec).is_none_or(|_| settings.enable_batch())
}

pub(crate) fn free(spec: &ToolSpec) -> bool {
    match spec.kind {
        ToolKind::Status | ToolKind::Usage | ToolKind::Locations | ToolKind::Resolve => true,
        ToolKind::Search
        | ToolKind::Autocomplete
        | ToolKind::Reviews
        | ToolKind::Lens
        | ToolKind::Scrape
        | ToolKind::Batch => false,
    }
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
        (ToolKind::Batch, _) => "Every query costs three times its single price.".to_owned(),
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
    fn the_batch_description_promises_no_progress_reports() {
        let batch = find("batch").expect("batch spec");
        assert!(!batch.description.contains("progress"));
    }

    #[test]
    fn every_rest_path_follows_the_tool_name() {
        let spec = find("search").expect("search spec");
        assert_eq!(spec.rest_path(), "/v1/search");
    }
}
