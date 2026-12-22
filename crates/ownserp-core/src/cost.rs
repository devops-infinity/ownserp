use crate::types::{CreditCost, PackTier};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Host {
    Google,
    Scrape,
    Api,
}

impl Host {
    pub(crate) const fn base_url(self) -> &'static str {
        match self {
            Self::Google => "https://google.serper.dev",
            Self::Scrape => "https://scrape.serper.dev",
            Self::Api => "https://api.serper.dev",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Endpoint {
    Search,
    Images,
    News,
    Places,
    Maps,
    Videos,
    Shopping,
    Scholar,
    Patents,
    Autocomplete,
    Reviews,
    Lens,
    Scrape,
    Locations,
    Resolve,
}

pub(crate) const SCRAPE_RESERVATION_CREDITS: u32 = 10;
const RESOLVE_TIMEOUT_SECS: u64 = 90;

impl Endpoint {
    pub(crate) const fn path(self) -> &'static str {
        match self {
            Self::Search => "/search",
            Self::Images => "/images",
            Self::News => "/news",
            Self::Places => "/places",
            Self::Maps => "/maps",
            Self::Videos => "/videos",
            Self::Shopping => "/shopping",
            Self::Scholar => "/scholar",
            Self::Patents => "/patents",
            Self::Autocomplete => "/autocomplete",
            Self::Reviews => "/reviews",
            Self::Lens => "/lens",
            Self::Scrape => "/",
            Self::Locations => "/locations",
            Self::Resolve => "/resolve",
        }
    }

    pub(crate) const fn host(self) -> Host {
        match self {
            Self::Search
            | Self::Images
            | Self::News
            | Self::Places
            | Self::Maps
            | Self::Videos
            | Self::Shopping
            | Self::Scholar
            | Self::Patents
            | Self::Autocomplete
            | Self::Reviews
            | Self::Lens
            | Self::Resolve => Host::Google,
            Self::Scrape => Host::Scrape,
            Self::Locations => Host::Api,
        }
    }

    pub(crate) const fn base_cost(self) -> CreditCost {
        match self {
            Self::Maps | Self::Lens => CreditCost::new(3),
            Self::Shopping | Self::Scrape => CreditCost::new(2),
            Self::Search
            | Self::Images
            | Self::News
            | Self::Places
            | Self::Videos
            | Self::Scholar
            | Self::Patents
            | Self::Autocomplete
            | Self::Reviews => CreditCost::new(1),
            Self::Locations | Self::Resolve => CreditCost::new(0),
        }
    }

    pub(crate) const fn timeout_override_secs(self) -> Option<u64> {
        match self {
            Self::Resolve => Some(RESOLVE_TIMEOUT_SECS),
            _ => None,
        }
    }

    pub(crate) const fn request_timeout_secs(self, profile_secs: u64) -> u64 {
        match self.timeout_override_secs() {
            Some(secs) if secs > profile_secs => secs,
            _ => profile_secs,
        }
    }

    pub(crate) const fn takes_query_operators(self) -> bool {
        matches!(
            self,
            Self::Search | Self::News | Self::Images | Self::Videos | Self::Scholar | Self::Patents
        )
    }

    pub(crate) const fn tool_name(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Images => "images",
            Self::News => "news",
            Self::Places => "places",
            Self::Maps => "maps",
            Self::Videos => "videos",
            Self::Shopping => "shopping",
            Self::Scholar => "scholar",
            Self::Patents => "patents",
            Self::Autocomplete => "autocomplete",
            Self::Reviews => "reviews",
            Self::Lens => "lens",
            Self::Scrape => "scrape",
            Self::Locations => "locations",
            Self::Resolve => "resolve",
        }
    }

    pub(crate) const fn requires_key(self) -> bool {
        !matches!(self, Self::Locations)
    }

    pub(crate) const fn accepts_freshness(self) -> bool {
        matches!(self, Self::Search | Self::Images | Self::Videos)
    }

    pub(crate) fn estimated_cost(self, result_count: Option<u8>) -> CreditCost {
        let base = self.base_cost();
        if self == Self::Images && result_count.is_some_and(|count| count > 10) {
            CreditCost::new(base.get().saturating_mul(2))
        } else {
            base
        }
    }
}

// Returns the usual price of a research run and the price it holds while it runs.
pub(crate) fn research_credits(searches: &[Endpoint], num: u8, page_reads: u8) -> (u32, u32) {
    let search_credits = searches.iter().fold(0u32, |sum, endpoint| {
        sum.saturating_add(endpoint.estimated_cost(Some(num)).get())
    });
    let reads = u32::from(page_reads);
    let usual_reads = reads.saturating_mul(Endpoint::Scrape.base_cost().get());
    let held_reads = reads.saturating_mul(SCRAPE_RESERVATION_CREDITS);
    (
        search_credits.saturating_add(usual_reads),
        search_credits.saturating_add(held_reads),
    )
}

pub(crate) fn usd_for_call(
    credits: u32,
    pack: PackTier,
    override_rate: Option<f64>,
) -> Option<f64> {
    usd_for_credits(u64::from(credits), pack, override_rate)
}

pub(crate) fn usd_for_credits(
    credits: u64,
    pack: PackTier,
    override_rate: Option<f64>,
) -> Option<f64> {
    let usd_per_1k = override_rate.or_else(|| pack.usd_per_1k())?;
    let raw = credits as f64 * usd_per_1k / 1000.0;
    Some(round_micros(raw))
}

fn round_micros(dollars: f64) -> f64 {
    (dollars * 1_000_000.0).round() / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credit_table_matches_the_contract() {
        assert_eq!(Endpoint::Search.estimated_cost(None).get(), 1);
        assert_eq!(Endpoint::Maps.estimated_cost(None).get(), 3);
        assert_eq!(Endpoint::Shopping.estimated_cost(None).get(), 2);
        assert_eq!(Endpoint::Lens.estimated_cost(None).get(), 3);
        assert_eq!(Endpoint::Locations.estimated_cost(None).get(), 0);
    }

    #[test]
    fn images_double_past_ten_results() {
        assert_eq!(Endpoint::Images.estimated_cost(Some(10)).get(), 1);
        assert_eq!(Endpoint::Images.estimated_cost(Some(11)).get(), 2);
        assert_eq!(Endpoint::Search.estimated_cost(Some(100)).get(), 1);
    }

    #[test]
    fn dollars_round_to_six_places() {
        assert_eq!(usd_for_call(1, PackTier::Starter, None), Some(0.001));
        assert_eq!(usd_for_call(3, PackTier::Standard, None), Some(0.00225));
        assert_eq!(usd_for_call(1, PackTier::Custom, Some(2.0)), Some(0.002));
    }

    #[test]
    fn an_unset_custom_rate_stays_unknown() {
        assert_eq!(usd_for_call(1, PackTier::Custom, None), None);
        assert_eq!(usd_for_credits(500, PackTier::Custom, None), None);
    }

    #[test]
    fn resolve_waits_longer_than_the_default_and_never_less_than_the_profile() {
        assert_eq!(Endpoint::Resolve.request_timeout_secs(30), 90);
        assert_eq!(Endpoint::Resolve.request_timeout_secs(300), 300);
        assert_eq!(Endpoint::Search.request_timeout_secs(45), 45);
        assert_eq!(Endpoint::Search.timeout_override_secs(), None);
    }

    #[test]
    fn a_research_run_costs_its_searches_plus_its_page_reads() {
        let searches = [Endpoint::Search, Endpoint::News];
        let standard = research_credits(&searches, 20, 6);
        assert_eq!(standard, (2 + 6 * 2, 2 + 6 * 10));
        assert_eq!(research_credits(&[Endpoint::Images], 20, 0), (2, 2));
        assert_eq!(research_credits(&[], 20, 0), (0, 0));
    }

    #[test]
    fn hosts_split_by_endpoint() {
        assert_eq!(Endpoint::Scrape.host(), Host::Scrape);
        assert_eq!(Endpoint::Locations.host(), Host::Api);
        assert_eq!(Endpoint::Search.host(), Host::Google);
    }
}
