use std::time::Duration;

use crate::config::Settings;
use crate::cost::Endpoint;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToolKind {
    Search,
    Reviews,
    Lens,
    Scrape,
    Locations,
    Resolve,
    Batch,
    Status,
    Usage,
}

#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub kind: ToolKind,
    pub endpoint: Option<Endpoint>,
    pub timeout_secs: Option<u64>,
}

impl ToolSpec {
    #[must_use]
    pub fn rest_path(&self) -> String {
        format!("/v1/{}", self.name)
    }

    #[must_use]
    pub fn call_deadline(&self, settings: &Settings) -> Duration {
        crate::client::call_deadline(self.request_timeout_secs(settings.request_timeout_secs()))
    }

    pub(crate) fn request_timeout_secs(&self, profile_secs: u64) -> u64 {
        self.timeout_secs
            .map_or(profile_secs, |secs| secs.max(profile_secs))
    }
}

pub const SPECS: &[ToolSpec] = &[
    ToolSpec {
        name: "search",
        title: "Google web search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Search),
        description: "Google web results with knowledge graph, answer box, and related searches, over the last year and with redirect links resolved to their destinations. Use it for general research; use the news tool for dated stories and the scholar tool for papers.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "images",
        title: "Google image search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Images),
        description: "Google image results with dimensions, source, and thumbnail links. Use it when the answer needs a picture, not prose.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "news",
        title: "Google news search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::News),
        description: "Google news results with source and publication date, verbatim including relative dates. Use it for current events; the search tool covers evergreen pages.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "places",
        title: "Google places search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Places),
        description: "Local business results with address, rating, phone, and website, filtered by a location name from the locations tool. Use the maps tool when a map viewport matters.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "maps",
        title: "Google maps search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Maps),
        description: "Map-anchored place results using an ll viewport in @lat,lng,zoomz form. Use it when results must sit near a coordinate; the places tool takes a named location instead.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "videos",
        title: "Google video search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Videos),
        description: "Google video results with duration, channel, and publish date. Use it to find talks or tutorials rather than written pages.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "shopping",
        title: "Google shopping search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Shopping),
        description: "Product listings with price, seller, and delivery text. Use it for prices and availability; the search tool returns editorial pages.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "scholar",
        title: "Google scholar search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Scholar),
        description: "Academic papers with publication info, year, and citation counts. Use it for research literature; the search tool returns pages about the topic.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "patents",
        title: "Google patents search",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Patents),
        description: "Patent records with assignee, publication number, and filing dates. Use it for prior-art checks.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "autocomplete",
        title: "Google autocomplete",
        kind: ToolKind::Search,
        endpoint: Some(Endpoint::Autocomplete),
        description: "Query suggestions for a partial phrase, taking only q, gl, and hl. Use it to widen or correct a query before a paid search. Batch is not supported.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "reviews",
        title: "Place reviews",
        kind: ToolKind::Reviews,
        endpoint: Some(Endpoint::Reviews),
        description: "Reviews for one place, selected by cid, fid, or placeId, with cursor pagination through nextPageToken. Use it after the places tool returns a place identifier. Batch is not supported.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "lens",
        title: "Reverse image search",
        kind: ToolKind::Lens,
        endpoint: Some(Endpoint::Lens),
        description: "Reverse image search for a public image URL, returning visual matches. Use it when a picture itself is the query. Batch is not supported.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "scrape",
        title: "Extract page content",
        kind: ToolKind::Scrape,
        endpoint: Some(Endpoint::Scrape),
        description: "Extract readable content from one public page as Markdown, plus text when it differs from the Markdown, optionally with images, links, and videos. Use it after a search returns a URL worth reading.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "locations",
        title: "Look up a location name",
        kind: ToolKind::Locations,
        endpoint: Some(Endpoint::Locations),
        description: "Canonical location names for a place term, to pass as the location argument elsewhere. Call it before a location-filtered search.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "resolve",
        title: "Resolve Google redirect links",
        kind: ToolKind::Resolve,
        endpoint: Some(Endpoint::Resolve),
        description: "Real destination URLs for the https://www.google.com/goto links a search returns; any other link is refused. Send the links from a recent search. It waits for Google, so it answers in about 30 seconds right after a search; when links are not ready, the response carries retryAfter and the same links are sent again after that many seconds.",
        timeout_secs: Some(90),
    },
    ToolSpec {
        name: "batch",
        title: "Batch search",
        kind: ToolKind::Batch,
        endpoint: None,
        description: "Run up to 100 queries against one search family in a single call. Disabled unless enable_batch is set in the profile, the environment variable OWNSERP_ENABLE_BATCH, or the --enable-batch flag.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "status",
        title: "Upstream service status",
        kind: ToolKind::Status,
        endpoint: None,
        description: "Health of the upstream search API from api.serper.dev, unauthenticated and free. Call it before a long run, or when another tool reports an upstream failure.",
        timeout_secs: None,
    },
    ToolSpec {
        name: "usage",
        title: "Session usage and spend",
        kind: ToolKind::Usage,
        endpoint: None,
        description: "Call count, credits, dollars, tokens served and saved, cache hits, and the budget left for this ledger, read locally with no network call. Set live to also probe the account balance.",
        timeout_secs: None,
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

pub(crate) fn endpoint_timeout_secs(endpoint: Endpoint, profile_secs: u64) -> u64 {
    SPECS
        .iter()
        .find(|spec| spec.endpoint == Some(endpoint))
        .map_or(profile_secs, |spec| spec.request_timeout_secs(profile_secs))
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
        assert_eq!(endpoint_timeout_secs(Endpoint::Resolve, 30), 90);
        let search = find("search").expect("search spec");
        assert_eq!(search.request_timeout_secs(30), 30);
        assert_eq!(endpoint_timeout_secs(Endpoint::Search, 45), 45);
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
