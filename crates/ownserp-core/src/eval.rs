use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::audit::CallIdentity;
use crate::error::{Error, Result};
use crate::server::OwnserpHandler;
use crate::tools::specs::{SPECS, ToolKind, ToolSpec};
use crate::utc::{SECONDS_PER_DAY, parse_rfc3339, unix_now};

const DEFAULT_TOOL: &str = "search";
const MAX_GOLDEN_BYTES: u64 = 4 * 1024 * 1024;
const MAX_AGE_DAYS: u32 = 36_500;
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn default_tool() -> String {
    DEFAULT_TOOL.to_owned()
}

/// One case of a golden file: a query and the results it should return.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoldenCase {
    query: String,
    #[serde(default = "default_tool")]
    tool: String,
    #[serde(default)]
    gl: Option<String>,
    #[serde(default)]
    hl: Option<String>,
    #[serde(default)]
    expect_urls: Vec<String>,
    #[serde(default)]
    expect_hosts: Vec<String>,
    #[serde(default)]
    max_age_days: Option<u32>,
}

impl GoldenCase {
    fn spec(&self) -> Option<&'static ToolSpec> {
        search_specs().find(|spec| spec.name == self.tool)
    }

    fn arguments(&self) -> Map<String, Value> {
        let mut arguments = Map::new();
        arguments.insert("q".to_owned(), Value::String(self.query.clone()));
        for (key, value) in [("gl", &self.gl), ("hl", &self.hl)] {
            if let Some(value) = value {
                arguments.insert(key.to_owned(), Value::String(value.clone()));
            }
        }
        arguments
    }
}

/// Score of one golden case.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CaseScore {
    /// Position of the case in the golden file, from 1.
    pub case: usize,
    /// Query the case sent.
    pub query: String,
    /// Tool the case called.
    pub tool: String,
    /// Whether any expected URL or host appeared in the results.
    pub is_hit: bool,
    /// Share of the expected URLs and hosts that appeared, from 0 to 1.
    pub recall: f64,
    /// One over the rank of the first result that met an expectation, or 0.
    pub reciprocal_rank: f64,
    /// Share of dated results within maxAgeDays, or None without maxAgeDays or dated results.
    pub freshness: Option<f64>,
    /// Number of results the call returned.
    pub result_count: usize,
    /// Wall time of the call in milliseconds.
    pub elapsed_ms: u64,
    /// Credits the call spent, from its cost object.
    pub credits: u64,
    /// Expected URLs and hosts that no result met.
    pub missing: Vec<String>,
    /// Error code of a failed call.
    pub error: Option<String>,
}

impl CaseScore {
    /// Whether the case failed: its call returned an error or no result met an expectation.
    #[must_use]
    pub const fn is_failed(&self) -> bool {
        self.error.is_some() || !self.is_hit
    }
}

/// Scores of a whole golden file.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct EvalSummary {
    /// Number of cases that ran.
    pub case_count: usize,
    /// Share of cases with a hit.
    pub hit_rate: f64,
    /// Mean recall over every case.
    pub mean_recall: f64,
    /// Mean reciprocal rank over every case.
    pub mean_reciprocal_rank: f64,
    /// Mean freshness over the cases that measured it, or None when none did.
    pub freshness: Option<f64>,
    /// Number of cases that measured freshness.
    pub freshness_case_count: usize,
    /// Number of cases whose call failed.
    pub error_count: usize,
    /// Median call latency in milliseconds.
    pub latency_p50_ms: u64,
    /// 95th percentile call latency in milliseconds.
    pub latency_p95_ms: u64,
    /// Credits the cases spent together.
    pub credits_spent: u64,
    /// Positions of the cases that failed.
    pub failed_cases: Vec<usize>,
}

/// Bars a golden file run must meet; an unset bar is not checked.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[non_exhaustive]
pub struct EvalThresholds {
    /// Lowest hit rate allowed.
    pub min_hit_rate: Option<f64>,
    /// Lowest mean recall allowed.
    pub min_recall: Option<f64>,
    /// Lowest mean reciprocal rank allowed.
    pub min_reciprocal_rank: Option<f64>,
    /// Lowest mean freshness allowed.
    pub min_freshness: Option<f64>,
    /// Highest 95th percentile latency allowed, in milliseconds.
    pub max_p95_ms: Option<u64>,
}

impl EvalSummary {
    /// One line per threshold the run missed, each naming the threshold.
    #[must_use]
    pub fn unmet_thresholds(&self, thresholds: &EvalThresholds) -> Vec<String> {
        let mut unmet = Vec::new();
        let floors = [
            ("hit rate", self.hit_rate, thresholds.min_hit_rate),
            ("mean recall", self.mean_recall, thresholds.min_recall),
            (
                "mean reciprocal rank",
                self.mean_reciprocal_rank,
                thresholds.min_reciprocal_rank,
            ),
        ];
        for (name, value, minimum) in floors {
            if let Some(minimum) = minimum
                && value < minimum
            {
                unmet.push(format!("{name} {value} is below the minimum {minimum}"));
            }
        }
        if let Some(minimum) = thresholds.min_freshness {
            match self.freshness {
                Some(value) if value < minimum => unmet.push(format!(
                    "freshness {value} is below the minimum {minimum}"
                )),
                Some(_) => {}
                None => unmet.push(format!(
                    "freshness cannot be measured against the minimum {minimum}: no case with maxAgeDays returned a dated result"
                )),
            }
        }
        if let Some(maximum) = thresholds.max_p95_ms
            && self.latency_p95_ms > maximum
        {
            unmet.push(format!(
                "p95 latency {} ms is above the maximum {maximum} ms",
                self.latency_p95_ms
            ));
        }
        unmet
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReturnedResult {
    url: String,
    date: Option<String>,
}

fn search_specs() -> impl Iterator<Item = &'static ToolSpec> {
    SPECS.iter().filter(|spec| spec.kind == ToolKind::Search)
}

fn search_tool_names() -> String {
    search_specs()
        .map(|spec| spec.name)
        .collect::<Vec<_>>()
        .join(", ")
}

fn invalid(message: String) -> Error {
    Error::InvalidArgs(message)
}

fn case_problem(case: &GoldenCase) -> Option<String> {
    if case.query.trim().is_empty() {
        return Some("query is empty".to_owned());
    }
    if case.spec().is_none() {
        return Some(format!(
            "tool {} is not a search tool; use one of {}",
            case.tool,
            search_tool_names()
        ));
    }
    if case.expect_urls.is_empty() && case.expect_hosts.is_empty() {
        return Some("it needs expectUrls or expectHosts".to_owned());
    }
    if case
        .expect_urls
        .iter()
        .chain(&case.expect_hosts)
        .any(|expected| expected.trim().is_empty())
    {
        return Some("expectUrls and expectHosts may not hold an empty entry".to_owned());
    }
    if let Some(days) = case.max_age_days
        && !(1..=MAX_AGE_DAYS).contains(&days)
    {
        return Some(format!("maxAgeDays {days} is outside 1 to {MAX_AGE_DAYS}"));
    }
    None
}

pub(crate) fn parse_golden(text: &str, source: &str) -> Result<Vec<GoldenCase>> {
    if text.trim().is_empty() {
        return Err(invalid(format!("{source} is empty")));
    }
    let cases: Vec<GoldenCase> = serde_json::from_str(text).map_err(|error| {
        invalid(format!(
            "{source} is not a golden file, a JSON array of cases: {error}"
        ))
    })?;
    if cases.is_empty() {
        return Err(invalid(format!("{source} holds no case")));
    }
    for (index, case) in cases.iter().enumerate() {
        if let Some(problem) = case_problem(case) {
            return Err(invalid(format!(
                "{source}: case {}: {problem}",
                index.saturating_add(1)
            )));
        }
    }
    Ok(cases)
}

/// Reads and checks a golden file; a missing, oversized, or malformed file is a bad request.
pub fn load_golden(path: &Path) -> Result<Vec<GoldenCase>> {
    let source = path.display().to_string();
    let unreadable = |error: std::io::Error| invalid(format!("{source} cannot be read: {error}"));
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let text = crate::fs_read::read_capped_text(file, MAX_GOLDEN_BYTES)
        .map_err(unreadable)?
        .ok_or_else(|| invalid(format!("{source} holds more than {MAX_GOLDEN_BYTES} bytes")))?;
    parse_golden(&text, &source)
}

/// Credits the golden cases are expected to spend together, from each tool's price.
#[must_use]
pub fn planned_credits(cases: &[GoldenCase]) -> u64 {
    cases
        .iter()
        .filter_map(GoldenCase::spec)
        .filter_map(ToolSpec::estimated_credits)
        .map(u64::from)
        .sum()
}

fn normalized_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

fn normalized_host(host: &str) -> String {
    host.trim().trim_matches('.').to_ascii_lowercase()
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url.trim())
        .ok()
        .and_then(|parsed| parsed.host_str().map(normalized_host))
}

fn host_matches(expected: &str, host: &str) -> bool {
    host == expected
        || host
            .strip_suffix(expected)
            .is_some_and(|rest| rest.ends_with('.'))
}

enum Expectation {
    Url(String),
    Host(String),
}

impl Expectation {
    fn is_met_by(&self, result: &ReturnedResult) -> bool {
        match self {
            Self::Url(expected) => normalized_url(&result.url) == *expected,
            Self::Host(expected) => {
                host_of(&result.url).is_some_and(|host| host_matches(expected, &host))
            }
        }
    }
}

fn expectations_of(case: &GoldenCase) -> Vec<(String, Expectation)> {
    let urls = case
        .expect_urls
        .iter()
        .map(|url| (url.trim().to_owned(), Expectation::Url(normalized_url(url))));
    let hosts = case.expect_hosts.iter().map(|host| {
        (
            host.trim().to_owned(),
            Expectation::Host(normalized_host(host)),
        )
    });
    urls.chain(hosts).collect()
}

fn ratio(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    f64::from(u32::try_from(part).unwrap_or(u32::MAX))
        / f64::from(u32::try_from(whole).unwrap_or(u32::MAX))
}

fn rounded(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, count) = values.fold((0.0, 0_u32), |(sum, count), value| {
        (sum + value, count.saturating_add(1))
    });
    (count > 0).then(|| rounded(sum / f64::from(count)))
}

fn month_number(word: &str) -> Option<i64> {
    let prefix = word.get(..3)?;
    let month_index = MONTHS.iter().position(|month| *month == prefix)?;
    i64::try_from(month_index)
        .ok()
        .map(|month_index| month_index.saturating_add(1))
}

fn relative_age_days(words: &[&str]) -> Option<i64> {
    let [count, unit, "ago"] = words else {
        return None;
    };
    let count: i64 = match *count {
        "a" | "an" => 1,
        digits => digits.parse().ok()?,
    };
    let days_per_unit = match unit.trim_end_matches('s') {
        "second" | "sec" | "minute" | "min" | "hour" | "hr" => 0,
        "day" => 1,
        "week" => 7,
        "month" => 30,
        "year" => 365,
        _ => return None,
    };
    Some(count.saturating_mul(days_per_unit))
}

fn calendar_day(text: &str) -> Option<(i64, i64, i64)> {
    let bytes = text.as_bytes();
    if bytes.get(4) == Some(&b'-') && bytes.get(7) == Some(&b'-') {
        let field =
            |range: std::ops::Range<usize>| -> Option<i64> { text.get(range)?.parse().ok() };
        return Some((field(0..4)?, field(5..7)?, field(8..10)?));
    }
    let words: Vec<&str> = text
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|word| !word.is_empty())
        .collect();
    match words.as_slice() {
        [year] if year.len() == 4 => Some((year.parse().ok()?, 1, 1)),
        [month, day, year] if month_number(month).is_some() => {
            Some((year.parse().ok()?, month_number(month)?, day.parse().ok()?))
        }
        [day, month, year] => Some((year.parse().ok()?, month_number(month)?, day.parse().ok()?)),
        _ => None,
    }
}

pub(crate) fn age_days(date: &str, now_unix: u64) -> Option<i64> {
    let lowered = date.trim().to_ascii_lowercase();
    match lowered.as_str() {
        "today" | "just now" => return Some(0),
        "yesterday" => return Some(1),
        _ => {}
    }
    let words: Vec<&str> = lowered.split_whitespace().collect();
    if let Some(days) = relative_age_days(&words) {
        return Some(days);
    }
    let (year, month, day) = calendar_day(&lowered)?;
    let midnight = parse_rfc3339(&format!("{year:04}-{month:02}-{day:02}T00:00:00Z"))?;
    let elapsed = i64::try_from(now_unix)
        .ok()?
        .saturating_sub(i64::try_from(midnight).ok()?);
    Some(elapsed.div_euclid(SECONDS_PER_DAY.cast_signed()))
}

fn freshness_of(results: &[ReturnedResult], window_days: u32, now_unix: u64) -> Option<f64> {
    let ages: Vec<i64> = results
        .iter()
        .filter_map(|result| result.date.as_deref())
        .filter_map(|date| age_days(date, now_unix))
        .collect();
    let fresh = ages
        .iter()
        .filter(|age| **age <= i64::from(window_days))
        .count();
    (!ages.is_empty()).then(|| rounded(ratio(fresh, ages.len())))
}

fn score_case(
    case: &GoldenCase,
    position: usize,
    results: &[ReturnedResult],
    elapsed_ms: u64,
    now_unix: u64,
) -> CaseScore {
    let expectations = expectations_of(case);
    let first_hit = results.iter().position(|result| {
        expectations
            .iter()
            .any(|(_, expectation)| expectation.is_met_by(result))
    });
    let missing: Vec<String> = expectations
        .iter()
        .filter(|(_, expectation)| !results.iter().any(|result| expectation.is_met_by(result)))
        .map(|(text, _)| text.clone())
        .collect();
    let found = expectations.len().saturating_sub(missing.len());
    CaseScore {
        case: position,
        query: case.query.clone(),
        tool: case.tool.clone(),
        is_hit: first_hit.is_some(),
        recall: rounded(ratio(found, expectations.len())),
        reciprocal_rank: first_hit.map_or(0.0, |index| rounded(ratio(1, index.saturating_add(1)))),
        freshness: case
            .max_age_days
            .and_then(|window| freshness_of(results, window, now_unix)),
        result_count: results.len(),
        elapsed_ms,
        credits: 0,
        missing,
        error: None,
    }
}

fn first_text<'a>(item: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| item.get(*key).and_then(Value::as_str))
}

fn returned_results(structured: &Value) -> Vec<ReturnedResult> {
    structured
        .get("results")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| ReturnedResult {
                    url: first_text(item, &["link", "website"])
                        .unwrap_or_default()
                        .to_owned(),
                    date: first_text(item, &["date", "publicationDate", "year"]).map(str::to_owned),
                })
                .collect()
        })
        .unwrap_or_default()
}

// An error carries no cost, and the ledger counts a call that may have been billed at its price.
fn possibly_billed_credits(case: &GoldenCase, answer: &Value) -> u64 {
    let may_be_billed = answer
        .get(crate::error::MAY_BE_BILLED)
        .and_then(Value::as_bool)
        == Some(true);
    case.spec()
        .and_then(ToolSpec::estimated_credits)
        .filter(|_| may_be_billed)
        .map_or(0, u64::from)
}

/// Runs one golden case through the handler, so the call is budgeted and written to the ledger, and scores it.
pub async fn run_case(
    handler: &OwnserpHandler,
    case: &GoldenCase,
    position: usize,
    cancellation: &CancellationToken,
) -> CaseScore {
    let arguments = case.arguments();
    let started = Instant::now();
    let answer = handler
        .invoke_with(
            &CallIdentity::cli(),
            &case.tool,
            Some(&arguments),
            cancellation,
        )
        .await;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let structured = answer.structured_content.unwrap_or(Value::Null);
    let credits = structured
        .pointer("/cost/credits")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| possibly_billed_credits(case, &structured));
    let is_failed = answer.is_error == Some(true);
    let results = if is_failed {
        Vec::new()
    } else {
        returned_results(&structured)
    };
    let mut score = score_case(case, position, &results, elapsed_ms, unix_now());
    score.credits = credits;
    if is_failed {
        let code = structured
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("ownserp.internal_error");
        score.error = Some(code.to_owned());
    }
    score
}

fn nearest_rank(sorted: &[u64], percent: usize) -> u64 {
    let rank = percent
        .saturating_mul(sorted.len())
        .div_ceil(100)
        .saturating_sub(1);
    sorted.get(rank).copied().unwrap_or(0)
}

/// Sums the case scores into the run's hit rate, recall, reciprocal rank, freshness, latency, and spend.
#[must_use]
pub fn summarize(scores: &[CaseScore]) -> EvalSummary {
    let mut latencies: Vec<u64> = scores.iter().map(|score| score.elapsed_ms).collect();
    latencies.sort_unstable();
    let hits = scores.iter().filter(|score| score.is_hit).count();
    EvalSummary {
        case_count: scores.len(),
        hit_rate: rounded(ratio(hits, scores.len())),
        mean_recall: mean(scores.iter().map(|score| score.recall)).unwrap_or(0.0),
        mean_reciprocal_rank: mean(scores.iter().map(|score| score.reciprocal_rank)).unwrap_or(0.0),
        freshness: mean(scores.iter().filter_map(|score| score.freshness)),
        freshness_case_count: scores
            .iter()
            .filter(|score| score.freshness.is_some())
            .count(),
        error_count: scores.iter().filter(|score| score.error.is_some()).count(),
        latency_p50_ms: nearest_rank(&latencies, 50),
        latency_p95_ms: nearest_rank(&latencies, 95),
        credits_spent: scores.iter().map(|score| score.credits).sum(),
        failed_cases: scores
            .iter()
            .filter(|score| score.is_failed())
            .map(|score| score.case)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::settings_in;
    use crate::scratch_dir::ScratchDir;
    use crate::tools::ToolContext;

    const NOW: u64 = 1_764_892_800;

    fn case(json: &str) -> GoldenCase {
        serde_json::from_str(json).expect("case")
    }

    fn result(url: &str, date: Option<&str>) -> ReturnedResult {
        ReturnedResult {
            url: url.to_owned(),
            date: date.map(str::to_owned),
        }
    }

    fn refusal(text: &str) -> String {
        match parse_golden(text, "golden.json").expect_err(text) {
            Error::InvalidArgs(message) => message,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_golden_file_parses_with_defaults_and_plans_its_credits() {
        let cases = parse_golden(
            r#"[
                {"query": "rust", "expectHosts": ["rust-lang.org"]},
                {"query": "news", "tool": "news", "gl": "us", "hl": "en", "expectUrls": ["https://a.example/x"], "maxAgeDays": 7}
            ]"#,
            "golden.json",
        )
        .expect("golden");
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].tool, "search");
        assert_eq!(cases[1].max_age_days, Some(7));
        let arguments = cases[1].arguments();
        assert_eq!(arguments.get("q"), Some(&Value::from("news")));
        assert_eq!(arguments.get("gl"), Some(&Value::from("us")));
        assert_eq!(arguments.get("hl"), Some(&Value::from("en")));
        assert!(cases[0].arguments().get("gl").is_none());
        assert_eq!(planned_credits(&cases), 2);
    }

    #[test]
    fn a_bad_golden_file_is_refused_with_the_case_and_the_problem() {
        assert!(refusal("  ").contains("is empty"));
        assert!(refusal("[]").contains("holds no case"));
        assert!(refusal("{}").contains("JSON array of cases"));
        let unknown = refusal(r#"[{"query": "x", "expectHosts": ["a.example"], "limit": 5}]"#);
        assert!(unknown.contains("unknown field `limit`"), "{unknown}");
        let tool = refusal(r#"[{"query": "x", "tool": "scrape", "expectHosts": ["a.example"]}]"#);
        assert!(
            tool.contains("case 1: tool scrape is not a search tool"),
            "{tool}"
        );
        assert!(tool.contains("news"), "{tool}");
        let bare = refusal(r#"[{"query": "x", "expectHosts": ["a.example"]}, {"query": "y"}]"#);
        assert!(
            bare.contains("case 2: it needs expectUrls or expectHosts"),
            "{bare}"
        );
        let empty = refusal(r#"[{"query": "x", "expectUrls": [" "]}]"#);
        assert!(empty.contains("empty entry"), "{empty}");
        let blank = refusal(r#"[{"query": " ", "expectHosts": ["a.example"]}]"#);
        assert!(blank.contains("query is empty"), "{blank}");
        let window = refusal(r#"[{"query": "x", "expectHosts": ["a.example"], "maxAgeDays": 0}]"#);
        assert!(window.contains("maxAgeDays 0 is outside"), "{window}");
    }

    #[test]
    fn a_missing_golden_file_is_a_bad_request() {
        let scratch = ScratchDir::new("eval-missing");
        let error = load_golden(&scratch.join("absent.json")).expect_err("missing");
        assert_eq!(error.code(), "ownserp.bad_request");
        assert!(error.to_string().contains("cannot be read"), "{error}");
    }

    #[test]
    fn hit_recall_and_reciprocal_rank_follow_the_expectations() {
        let golden = case(
            r#"{"query": "q", "expectHosts": ["b.example"], "expectUrls": ["https://c.example/page/", "https://gone.example"]}"#,
        );
        let results = [
            result("https://a.example/", None),
            result("https://docs.b.example/guide", None),
            result("https://C.example/page", None),
        ];
        let score = score_case(&golden, 3, &results, 40, NOW);
        assert!(score.is_hit);
        assert_eq!(score.case, 3);
        assert_eq!(score.recall, 0.6667);
        assert_eq!(score.reciprocal_rank, 0.5);
        assert_eq!(score.missing, vec!["https://gone.example".to_owned()]);
        assert_eq!(score.result_count, 3);
        assert!(!score.is_failed());
        let miss = score_case(&golden, 1, &[result("https://notb.example/", None)], 5, NOW);
        assert!(!miss.is_hit);
        assert_eq!(miss.recall, 0.0);
        assert_eq!(miss.reciprocal_rank, 0.0);
        assert!(miss.is_failed());
    }

    #[test]
    fn an_expected_url_matches_only_the_same_url_after_normalizing() {
        let golden = case(r#"{"query": "q", "expectUrls": ["https://c.example/page"]}"#);
        let score = |url: &str| score_case(&golden, 1, &[result(url, None)], 5, NOW);
        let longer = score("https://c.example/page2");
        assert!(!longer.is_hit);
        assert_eq!(longer.missing, vec!["https://c.example/page".to_owned()]);
        assert!(!score("https://c.example/page/x").is_hit);
        let same = score(" HTTPS://C.Example/Page/ ");
        assert!(same.is_hit);
        assert!(same.missing.is_empty());
    }

    #[test]
    fn a_host_matches_itself_and_its_subdomains_only() {
        assert!(host_matches("b.example", "b.example"));
        assert!(host_matches("b.example", "www.b.example"));
        assert!(!host_matches("b.example", "notb.example"));
        assert_eq!(
            host_of("https://WWW.B.example/x").as_deref(),
            Some("www.b.example")
        );
        assert_eq!(host_of("not a url"), None);
    }

    #[test]
    fn serper_dates_read_as_ages_in_days() {
        assert_eq!(age_days("3 days ago", NOW), Some(3));
        assert_eq!(age_days("2 hours ago", NOW), Some(0));
        assert_eq!(age_days("1 week ago", NOW), Some(7));
        assert_eq!(age_days("a month ago", NOW), Some(30));
        assert_eq!(age_days("2 years ago", NOW), Some(730));
        assert_eq!(age_days("yesterday", NOW), Some(1));
        assert_eq!(age_days("2025-12-01", NOW), Some(4));
        assert_eq!(age_days("2025-11-25T10:00:00Z", NOW), Some(10));
        assert_eq!(age_days("Nov 30, 2025", NOW), Some(5));
        assert_eq!(age_days("30 Nov 2025", NOW), Some(5));
        assert_eq!(age_days("2025", NOW), Some(338));
        assert_eq!(age_days("Dec 25, 2025", NOW), Some(-20));
        for undated in [
            "soon",
            "Feb 30, 2025",
            "13 Foo 2025",
            "3 fortnights ago",
            "",
        ] {
            assert_eq!(age_days(undated, NOW), None, "{undated}");
        }
    }

    #[test]
    fn freshness_is_the_share_of_dated_results_inside_the_window() {
        let golden = case(r#"{"query": "q", "expectHosts": ["a.example"], "maxAgeDays": 7}"#);
        let results = [
            result("https://a.example/1", Some("2 days ago")),
            result("https://a.example/2", Some("Jan 1, 2020")),
            result("https://a.example/3", None),
        ];
        assert_eq!(
            score_case(&golden, 1, &results, 1, NOW).freshness,
            Some(0.5)
        );
        let undated = [result("https://a.example/1", None)];
        assert_eq!(score_case(&golden, 1, &undated, 1, NOW).freshness, None);
        let unwindowed = case(r#"{"query": "q", "expectHosts": ["a.example"]}"#);
        assert_eq!(score_case(&unwindowed, 1, &results, 1, NOW).freshness, None);
    }

    fn scored(case: usize, is_hit: bool, recall: f64, elapsed_ms: u64) -> CaseScore {
        CaseScore {
            case,
            query: format!("q{case}"),
            tool: "search".to_owned(),
            is_hit,
            recall,
            reciprocal_rank: if is_hit { 1.0 } else { 0.0 },
            freshness: None,
            result_count: 10,
            elapsed_ms,
            credits: 1,
            missing: Vec::new(),
            error: None,
        }
    }

    #[test]
    fn the_summary_averages_the_cases_and_names_each_missed_threshold() {
        let mut errored = scored(3, false, 0.0, 300);
        errored.error = Some("ownserp.upstream_failed".to_owned());
        errored.credits = 0;
        let mut fresh = scored(1, true, 1.0, 100);
        fresh.freshness = Some(0.5);
        let summary = summarize(&[fresh, scored(2, true, 0.5, 200), errored]);
        assert_eq!(summary.case_count, 3);
        assert_eq!(summary.hit_rate, 0.6667);
        assert_eq!(summary.mean_recall, 0.5);
        assert_eq!(summary.mean_reciprocal_rank, 0.6667);
        assert_eq!(summary.freshness, Some(0.5));
        assert_eq!(summary.freshness_case_count, 1);
        assert_eq!(summary.error_count, 1);
        assert_eq!(summary.latency_p50_ms, 200);
        assert_eq!(summary.latency_p95_ms, 300);
        assert_eq!(summary.credits_spent, 2);
        assert_eq!(summary.failed_cases, vec![3]);
        assert!(
            summary
                .unmet_thresholds(&EvalThresholds::default())
                .is_empty()
        );
        let unmet = summary.unmet_thresholds(&EvalThresholds {
            min_hit_rate: Some(0.9),
            min_recall: Some(0.4),
            min_reciprocal_rank: Some(0.7),
            min_freshness: Some(0.6),
            max_p95_ms: Some(250),
        });
        assert_eq!(unmet.len(), 4, "{unmet:?}");
        assert!(
            unmet[0].starts_with("hit rate 0.6667 is below the minimum 0.9"),
            "{unmet:?}"
        );
        assert!(unmet[1].starts_with("mean reciprocal rank"), "{unmet:?}");
        assert!(unmet[2].starts_with("freshness 0.5"), "{unmet:?}");
        assert!(unmet[3].starts_with("p95 latency 300 ms"), "{unmet:?}");
        let unmeasured = summarize(&[scored(1, true, 1.0, 1)]).unmet_thresholds(&EvalThresholds {
            min_freshness: Some(0.1),
            ..EvalThresholds::default()
        });
        assert!(
            unmeasured[0].contains("cannot be measured"),
            "{unmeasured:?}"
        );
        let empty = summarize(&[]);
        assert_eq!((empty.hit_rate, empty.latency_p95_ms), (0.0, 0));
    }

    #[tokio::test]
    async fn the_cases_run_through_the_budgeted_handler_and_are_scored() {
        let upstream = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/search"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "organic": [
                        {"title": "one", "link": "https://www.a.example/one", "date": "2 days ago", "position": 1},
                        {"title": "two", "link": "https://b.example/page", "date": "Jan 1, 2001", "position": 2}
                    ],
                    "credits": 1
                }),
            ))
            .mount(&upstream)
            .await;
        let scratch = ScratchDir::new("eval-run");
        let settings = settings_in(&scratch, &[("SERPER_API_KEY", "test-key")], |overrides| {
            overrides
        });
        let context = ToolContext::with_base_url(settings, &upstream.uri()).expect("context");
        let ledger = context.ledger().clone();
        let handler = OwnserpHandler::from_context(context, None).expect("handler");
        let cases = parse_golden(
            r#"[
                {"query": "first", "expectHosts": ["a.example"], "expectUrls": ["https://c.example/"], "maxAgeDays": 7},
                {"query": "second", "gl": "us", "expectUrls": ["https://b.example/page"]},
                {"query": "third", "expectHosts": ["missing.example"]}
            ]"#,
            "golden.json",
        )
        .expect("golden");
        assert_eq!(planned_credits(&cases), 3);
        let cancellation = CancellationToken::new();
        let mut scores = Vec::new();
        for (index, case) in cases.iter().enumerate() {
            scores.push(run_case(&handler, case, index + 1, &cancellation).await);
        }
        assert!(
            scores.iter().all(|score| score.error.is_none()),
            "{scores:?}"
        );
        assert_eq!(scores[0].recall, 0.5);
        assert_eq!(scores[0].reciprocal_rank, 1.0);
        assert_eq!(scores[0].freshness, Some(0.5));
        assert_eq!(scores[1].reciprocal_rank, 0.5);
        assert_eq!(scores[2].missing, vec!["missing.example".to_owned()]);
        let summary = summarize(&scores);
        assert_eq!(summary.hit_rate, 0.6667);
        assert_eq!(summary.mean_recall, 0.5);
        assert_eq!(summary.mean_reciprocal_rank, 0.5);
        assert_eq!(summary.credits_spent, 3);
        assert_eq!(summary.failed_cases, vec![3]);
        ledger.flush().expect("flush");
        assert_eq!(crate::ledger::verify(ledger.path()).expect("chain"), 3);
        let sent = upstream.received_requests().await.expect("requests");
        assert_eq!(sent.len(), 3);
        let body: Value = serde_json::from_slice(&sent[1].body).expect("body");
        assert_eq!(body["q"], "second");
        assert_eq!(body["gl"], "us");
    }

    #[tokio::test]
    async fn a_failed_call_is_scored_as_an_error_with_its_code() {
        let upstream = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({"message": "bad query"})),
            )
            .mount(&upstream)
            .await;
        let scratch = ScratchDir::new("eval-error");
        let settings = settings_in(&scratch, &[("SERPER_API_KEY", "test-key")], |overrides| {
            overrides
        });
        let context = ToolContext::with_base_url(settings, &upstream.uri()).expect("context");
        let handler = OwnserpHandler::from_context(context, None).expect("handler");
        let golden = case(r#"{"query": "x", "expectHosts": ["a.example"]}"#);
        let score = run_case(&handler, &golden, 1, &CancellationToken::new()).await;
        assert!(
            score
                .error
                .as_deref()
                .is_some_and(|code| code.starts_with("ownserp.")),
            "{score:?}"
        );
        assert!(score.is_failed());
        assert_eq!(score.result_count, 0);
    }

    #[tokio::test]
    async fn a_failed_case_that_may_be_billed_costs_what_the_ledger_counts() {
        for (status, credits) in [(502, 1), (400, 0)] {
            let upstream = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(wiremock::ResponseTemplate::new(status))
                .mount(&upstream)
                .await;
            let scratch = ScratchDir::new("eval-billed-error");
            let settings = settings_in(&scratch, &[("SERPER_API_KEY", "test-key")], |overrides| {
                overrides
            });
            let context = ToolContext::with_base_url(settings, &upstream.uri()).expect("context");
            let ledger = context.ledger.clone();
            let handler = OwnserpHandler::from_context(context, None).expect("handler");
            let golden = case(r#"{"query": "x", "expectHosts": ["a.example"]}"#);
            let score = run_case(&handler, &golden, 1, &CancellationToken::new()).await;
            assert_eq!(score.credits, credits, "{status}");
            assert_eq!(ledger.totals().expect("totals").credits, credits);
        }
    }
}
