use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;

use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::projection::{MAX_SCRAPE_CHARS, PageWindow};
use crate::response::{Note, note};
use crate::types::{MapViewport, Preset, TextMode, TimeFilter};

pub(crate) const MAX_BATCH_QUERIES: usize = 100;
pub(crate) const MAX_RESOLVE_LINKS: usize = 100;
pub(crate) const DEFAULT_RESULT_COUNT: u8 = 10;
pub(crate) const MAX_QUERY_CHARS: usize = 2048;
pub(crate) const MAX_URL_CHARS: usize = 2048;
pub(crate) const MAX_RESULT_NUM: u8 = 100;
pub(crate) const MIN_RESULT_NUM: u8 = 10;
pub(crate) const MAX_IDENTIFIER_CHARS: usize = 512;
pub(crate) const MAX_PAGE_TOKEN_CHARS: usize = 4096;
pub(crate) const MAX_QUERY_TERMS: usize = 32;
pub(crate) const MAX_TERM_CHARS: usize = 128;
pub(crate) const MAX_PAGE_OFFSET: usize = 4_194_304;
pub(crate) const MAX_RESEARCH_ANGLES: usize = 4;
pub(crate) const MAX_RESEARCH_PAGES: u8 = 10;
pub(crate) const MAX_RESEARCH_SOURCES: u8 = 30;
pub(crate) const DEFAULT_RESEARCH_SOURCES: u8 = 15;
pub(crate) const RESEARCH_RESULT_COUNT: u8 = 20;
pub(crate) const ALLOWED_FILETYPES: [&str; 19] = [
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "csv",
    "xml", "kml", "kmz", "ps", "tex", "svg",
];
const MAX_HOST_CHARS: usize = 253;
const DEFAULT_COUNTRY: &str = "us";
const DEFAULT_LANGUAGE: &str = "en";

const QUERY: &str = "Search query, 1 to 2048 characters.";
const COUNTRY: &str = "Two-letter country code the results come from; us when not set.";
const LANGUAGE: &str = "Language code for the results, such as fil or pt-br; en when not set.";
const RESULT_COUNT: &str =
    "Number of results; a number below 10 is raised to 10, which costs the same.";
const PAGE: &str = "Result page to return, starting at 1.";
const TIME_WINDOW: &str = "Time window for the results; all lifts the server's default window.";
const AUTOCORRECT: &str = "Set false to stop Google from correcting the query's spelling.";
const RESOLVE_LINKS: &str =
    "Set false to keep Google redirect links; the server setting decides by default.";
const LOCATION: &str = "Location name from the locations tool.";
const VIEWPORT: &str = "Map viewport as @lat,lng,zoomz with zoom 1 to 21.";
const FIELDS: &str = "How much of each result to return; standard by default.";
const RESULT_TEXT: &str = "Answer text: summary, one line and the default, or full JSON.";
const EXACT_PHRASES: &str = "Exact phrases, added as \"phrase\".";
const ANY_WORDS: &str = "Any of these words, added as (a OR b).";
const EXCLUDE_WORDS: &str = "Words to leave out, added as -word.";
const SITES: &str = "Hosts to search within, added as site:host.";
const EXCLUDE_SITES: &str = "Hosts to leave out, added as -site:host.";
const FILETYPES: &str = "File types, added as filetype:pdf; pdf, doc, docx, xls, xlsx, ppt, pptx, odt, ods, odp, rtf, txt, csv, xml, kml, kmz, ps, tex, or svg.";
const TITLE_TERMS: &str = "Title words, added as intitle:word.";
const URL_TERMS: &str = "URL words, added as inurl:word.";
const PUBLISHED_AFTER: &str =
    "Earliest date, YYYY-MM-DD, added as after:date; it replaces the default time window.";
const PUBLISHED_BEFORE: &str =
    "Latest date, YYYY-MM-DD, added as before:date; it replaces the default time window.";
const SORT: &str = "relevance (default) keeps Google's order; date puts the newest dated results first and undated ones last, within this page.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ResultOrder {
    #[default]
    Relevance,
    Date,
}
const QUERY_TERM_LISTS: [&str; 8] = [
    "exactPhrases",
    "anyWords",
    "excludeWords",
    "sites",
    "excludeSites",
    "filetypes",
    "titleTerms",
    "urlTerms",
];

pub(crate) trait PresentedArgs {
    fn fields(&self) -> Option<Preset>;
    fn result_text(&self) -> Option<TextMode>;

    fn preset(&self) -> Preset {
        self.fields().unwrap_or_default()
    }

    fn text_mode(&self) -> TextMode {
        self.result_text().unwrap_or_default()
    }
}

macro_rules! query_shaping {
    ($args:expr) => {
        QueryShaping {
            exact_phrases: $args.exact_phrases.as_deref().unwrap_or_default(),
            any_words: $args.any_words.as_deref().unwrap_or_default(),
            exclude_words: $args.exclude_words.as_deref().unwrap_or_default(),
            sites: $args.sites.as_deref().unwrap_or_default(),
            exclude_sites: $args.exclude_sites.as_deref().unwrap_or_default(),
            filetypes: $args.filetypes.as_deref().unwrap_or_default(),
            title_terms: $args.title_terms.as_deref().unwrap_or_default(),
            url_terms: $args.url_terms.as_deref().unwrap_or_default(),
            published_after: $args.published_after.as_deref(),
            published_before: $args.published_before.as_deref(),
        }
    };
}

macro_rules! presented_args {
    ($($args:ty),+ $(,)?) => {
        $(
            impl PresentedArgs for $args {
                fn fields(&self) -> Option<Preset> {
                    self.fields
                }

                fn result_text(&self) -> Option<TextMode> {
                    self.result_text
                }
            }
        )+
    };
}

presented_args!(
    SearchArgs,
    ReviewsArgs,
    LensArgs,
    ScrapeArgs,
    BatchArgs,
    ResearchArgs
);

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SearchArgs {
    #[schemars(description = QUERY, example = &"apple inc", length(min = 1, max = MAX_QUERY_CHARS))]
    pub(crate) q: String,
    #[serde(default)]
    #[schemars(description = COUNTRY, length(min = 2, max = 2))]
    pub(crate) gl: Option<String>,
    #[serde(default)]
    #[schemars(description = LANGUAGE, length(min = 2, max = 7))]
    pub(crate) hl: Option<String>,
    #[serde(default)]
    #[schemars(description = RESULT_COUNT, range(min = 1, max = MAX_RESULT_NUM))]
    pub(crate) num: Option<u8>,
    #[serde(default)]
    #[schemars(description = PAGE, range(min = 1))]
    pub(crate) page: Option<u32>,
    #[serde(default)]
    #[schemars(description = TIME_WINDOW)]
    pub(crate) tbs: Option<TimeFilter>,
    #[serde(default)]
    #[schemars(description = AUTOCORRECT)]
    pub(crate) autocorrect: Option<bool>,
    #[serde(default)]
    #[schemars(description = RESOLVE_LINKS)]
    pub(crate) resolve_links: Option<bool>,
    #[serde(default)]
    #[schemars(description = LOCATION, example = &"Dhaka, Bangladesh", length(min = 1, max = 256))]
    pub(crate) location: Option<String>,
    #[serde(default)]
    #[schemars(description = VIEWPORT, example = &"@40.75,-73.98,14z")]
    pub(crate) ll: Option<MapViewport>,
    #[serde(default)]
    #[schemars(description = EXACT_PHRASES, length(max = MAX_QUERY_TERMS))]
    pub(crate) exact_phrases: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = ANY_WORDS, length(max = MAX_QUERY_TERMS))]
    pub(crate) any_words: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = EXCLUDE_WORDS, length(max = MAX_QUERY_TERMS))]
    pub(crate) exclude_words: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = SITES, length(max = MAX_QUERY_TERMS))]
    pub(crate) sites: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = EXCLUDE_SITES, length(max = MAX_QUERY_TERMS))]
    pub(crate) exclude_sites: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = FILETYPES, length(max = MAX_QUERY_TERMS))]
    pub(crate) filetypes: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = TITLE_TERMS, length(max = MAX_QUERY_TERMS))]
    pub(crate) title_terms: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = URL_TERMS, length(max = MAX_QUERY_TERMS))]
    pub(crate) url_terms: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = PUBLISHED_AFTER, example = &"2026-01-01", length(min = 10, max = 10))]
    pub(crate) published_after: Option<String>,
    #[serde(default)]
    #[schemars(description = PUBLISHED_BEFORE, example = &"2026-06-30", length(min = 10, max = 10))]
    pub(crate) published_before: Option<String>,
    #[serde(default)]
    #[schemars(description = SORT)]
    pub(crate) sort: Option<ResultOrder>,
    #[serde(default)]
    #[schemars(description = FIELDS)]
    pub(crate) fields: Option<Preset>,
    #[serde(default)]
    #[schemars(description = RESULT_TEXT)]
    pub(crate) result_text: Option<TextMode>,
}

impl SearchArgs {
    pub(crate) fn body(
        &self,
        endpoint: Endpoint,
        default_freshness: Option<TimeFilter>,
    ) -> Result<Value> {
        let fields = QueryFields {
            q: &self.q,
            gl: self.gl.as_ref(),
            hl: self.hl.as_ref(),
            num: self.num,
            page: self.page,
            tbs: self.tbs,
            autocorrect: self.autocorrect,
            location: self.location.as_ref(),
            ll: self.ll.as_ref(),
            shaping: query_shaping!(self),
        };
        search_body(&fields, endpoint, default_freshness)
    }

    pub(crate) fn adjustments(&self) -> Vec<Note> {
        self.num
            .filter(|asked| is_raised(*asked))
            .map(|asked| {
                Note::new(
                    note::INPUT_ADJUSTED,
                    format!(
                        "num {asked} was raised to {MIN_RESULT_NUM}, because {MIN_RESULT_NUM} results cost the same"
                    ),
                    format!("pass num {MIN_RESULT_NUM} or more to have the count sent as given"),
                )
            })
            .into_iter()
            .collect()
    }
}

fn is_raised(asked: u8) -> bool {
    (1..MIN_RESULT_NUM).contains(&asked)
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct PlainSearchArgs {
    #[schemars(description = QUERY, example = &"coffee", length(min = 1, max = MAX_QUERY_CHARS))]
    pub(crate) q: String,
    #[serde(default)]
    #[schemars(description = COUNTRY, length(min = 2, max = 2))]
    pub(crate) gl: Option<String>,
    #[serde(default)]
    #[schemars(description = LANGUAGE, length(min = 2, max = 7))]
    pub(crate) hl: Option<String>,
    #[serde(default)]
    #[schemars(description = RESULT_COUNT, range(min = 1, max = MAX_RESULT_NUM))]
    pub(crate) num: Option<u8>,
    #[serde(default)]
    #[schemars(description = PAGE, range(min = 1))]
    pub(crate) page: Option<u32>,
    #[serde(default)]
    #[schemars(description = TIME_WINDOW)]
    pub(crate) tbs: Option<TimeFilter>,
    #[serde(default)]
    #[schemars(description = AUTOCORRECT)]
    pub(crate) autocorrect: Option<bool>,
    #[serde(default)]
    #[schemars(description = RESOLVE_LINKS)]
    pub(crate) resolve_links: Option<bool>,
    #[serde(default)]
    #[schemars(description = LOCATION, example = &"Dhaka, Bangladesh", length(min = 1, max = 256))]
    pub(crate) location: Option<String>,
    #[serde(default)]
    #[schemars(description = VIEWPORT, example = &"@40.75,-73.98,14z")]
    pub(crate) ll: Option<MapViewport>,
    #[serde(default)]
    #[schemars(description = FIELDS)]
    pub(crate) fields: Option<Preset>,
    #[serde(default)]
    #[schemars(description = RESULT_TEXT)]
    pub(crate) result_text: Option<TextMode>,
}

impl From<PlainSearchArgs> for SearchArgs {
    fn from(args: PlainSearchArgs) -> Self {
        Self {
            q: args.q,
            gl: args.gl,
            hl: args.hl,
            num: args.num,
            page: args.page,
            tbs: args.tbs,
            autocorrect: args.autocorrect,
            resolve_links: args.resolve_links,
            location: args.location,
            ll: args.ll,
            exact_phrases: None,
            any_words: None,
            exclude_words: None,
            sites: None,
            exclude_sites: None,
            filetypes: None,
            title_terms: None,
            url_terms: None,
            published_after: None,
            published_before: None,
            sort: None,
            fields: args.fields,
            result_text: args.result_text,
        }
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct AutocompleteArgs {
    #[schemars(description = QUERY, example = &"how to", length(min = 1, max = MAX_QUERY_CHARS))]
    pub(crate) q: String,
    #[serde(default)]
    #[schemars(description = COUNTRY, length(min = 2, max = 2))]
    pub(crate) gl: Option<String>,
    #[serde(default)]
    #[schemars(description = LANGUAGE, length(min = 2, max = 7))]
    pub(crate) hl: Option<String>,
    #[serde(default)]
    #[schemars(description = RESOLVE_LINKS)]
    pub(crate) resolve_links: Option<bool>,
    #[serde(default)]
    #[schemars(description = FIELDS)]
    pub(crate) fields: Option<Preset>,
    #[serde(default)]
    #[schemars(description = RESULT_TEXT)]
    pub(crate) result_text: Option<TextMode>,
}

impl From<AutocompleteArgs> for SearchArgs {
    fn from(args: AutocompleteArgs) -> Self {
        Self {
            q: args.q,
            gl: args.gl,
            hl: args.hl,
            num: None,
            page: None,
            tbs: None,
            autocorrect: None,
            resolve_links: args.resolve_links,
            location: None,
            ll: None,
            exact_phrases: None,
            any_words: None,
            exclude_words: None,
            sites: None,
            exclude_sites: None,
            filetypes: None,
            title_terms: None,
            url_terms: None,
            published_after: None,
            published_before: None,
            sort: None,
            fields: args.fields,
            result_text: args.result_text,
        }
    }
}

struct QueryFields<'a> {
    q: &'a str,
    gl: Option<&'a String>,
    hl: Option<&'a String>,
    num: Option<u8>,
    page: Option<u32>,
    tbs: Option<TimeFilter>,
    autocorrect: Option<bool>,
    location: Option<&'a String>,
    ll: Option<&'a MapViewport>,
    shaping: QueryShaping<'a>,
}

#[derive(Debug)]
struct QueryShaping<'a> {
    exact_phrases: &'a [String],
    any_words: &'a [String],
    exclude_words: &'a [String],
    sites: &'a [String],
    exclude_sites: &'a [String],
    filetypes: &'a [String],
    title_terms: &'a [String],
    url_terms: &'a [String],
    published_after: Option<&'a str>,
    published_before: Option<&'a str>,
}

impl QueryShaping<'_> {
    const fn has_dates(&self) -> bool {
        self.published_after.is_some() || self.published_before.is_some()
    }

    fn lists(&self) -> [&[String]; 8] {
        [
            self.exact_phrases,
            self.any_words,
            self.exclude_words,
            self.sites,
            self.exclude_sites,
            self.filetypes,
            self.title_terms,
            self.url_terms,
        ]
    }
}

fn compiled_query(raw: &str, shaping: &QueryShaping<'_>) -> Result<String> {
    for (name, list) in QUERY_TERM_LISTS.iter().zip(shaping.lists()) {
        if list.len() > MAX_QUERY_TERMS {
            return Err(Error::InvalidArgs(format!(
                "{name} holds {} items, above the {MAX_QUERY_TERMS} limit",
                list.len()
            )));
        }
    }
    let mut operands = vec![validate_query(raw)?];
    for phrase in shaping.exact_phrases {
        operands.push(format!("\"{}\"", query_term(phrase, "exactPhrases")?));
    }
    operands.extend(either_of(shaping.any_words, |term| {
        query_term(term, "anyWords").map(quoted_if_spaced)
    })?);
    push_prefixed(&mut operands, "intitle:", shaping.title_terms, "titleTerms")?;
    push_prefixed(&mut operands, "inurl:", shaping.url_terms, "urlTerms")?;
    operands.extend(either_of(shaping.sites, |site| {
        query_host(site, "sites").map(|host| format!("site:{host}"))
    })?);
    for site in shaping.exclude_sites {
        operands.push(format!("-site:{}", query_host(site, "excludeSites")?));
    }
    operands.extend(either_of(shaping.filetypes, |filetype| {
        query_filetype(filetype).map(|filetype| format!("filetype:{filetype}"))
    })?);
    push_prefixed(&mut operands, "-", shaping.exclude_words, "excludeWords")?;
    let after = shaping
        .published_after
        .map(|date| query_date(date, "publishedAfter"))
        .transpose()?;
    let before = shaping
        .published_before
        .map(|date| query_date(date, "publishedBefore"))
        .transpose()?;
    if let (Some(after), Some(before)) = (&after, &before)
        && after > before
    {
        return Err(Error::InvalidArgs(format!(
            "publishedAfter {after} is later than publishedBefore {before}"
        )));
    }
    operands.extend(after.map(|date| format!("after:{date}")));
    operands.extend(before.map(|date| format!("before:{date}")));
    let query = operands.join(" ");
    let length = query.chars().count();
    if length > MAX_QUERY_CHARS {
        return Err(Error::InvalidArgs(format!(
            "q with its query operators is {length} characters, above the {MAX_QUERY_CHARS} limit; send fewer terms"
        )));
    }
    Ok(query)
}

fn push_prefixed(
    operands: &mut Vec<String>,
    prefix: &str,
    terms: &[String],
    field: &str,
) -> Result<()> {
    for term in terms {
        operands.push(format!(
            "{prefix}{}",
            quoted_if_spaced(query_term(term, field)?)
        ));
    }
    Ok(())
}

fn either_of(items: &[String], render: impl Fn(&str) -> Result<String>) -> Result<Option<String>> {
    let rendered = items
        .iter()
        .map(|item| render(item.as_str()))
        .collect::<Result<Vec<_>>>()?;
    Ok(match rendered.len() {
        0 => None,
        1 => rendered.into_iter().next(),
        _ => Some(format!("({})", rendered.join(" OR "))),
    })
}

fn quoted_if_spaced(term: String) -> String {
    if term.chars().any(char::is_whitespace) {
        format!("\"{term}\"")
    } else {
        term
    }
}

fn query_term(raw: &str, field: &str) -> Result<String> {
    let term = raw.trim();
    if term.is_empty() {
        return Err(Error::InvalidArgs(format!("{field} holds an empty term")));
    }
    if term.chars().count() > MAX_TERM_CHARS {
        return Err(Error::InvalidArgs(format!(
            "{field} holds a term longer than {MAX_TERM_CHARS} characters"
        )));
    }
    if term.contains('"') {
        return Err(Error::InvalidArgs(format!(
            "{field} holds a quote; send the words without quotes, and use exactPhrases for a phrase"
        )));
    }
    if term.chars().any(char::is_control) {
        return Err(Error::InvalidArgs(format!(
            "{field} holds a control character"
        )));
    }
    Ok(term.to_owned())
}

fn query_host(raw: &str, field: &str) -> Result<String> {
    let host = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    let valid = !host.is_empty()
        && host.len() <= MAX_HOST_CHARS
        && host
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '.'));
    if !valid {
        let shown: String = raw.chars().take(64).collect();
        return Err(Error::InvalidArgs(format!(
            "{field} takes hosts such as example.com, got: {shown}"
        )));
    }
    Ok(host)
}

fn query_filetype(raw: &str) -> Result<String> {
    let filetype = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    if ALLOWED_FILETYPES.contains(&filetype.as_str()) {
        return Ok(filetype);
    }
    let shown: String = raw.chars().take(16).collect();
    Err(Error::InvalidArgs(format!(
        "filetypes takes one of {}, got: {shown}",
        ALLOWED_FILETYPES.join(", ")
    )))
}

fn query_date(raw: &str, field: &str) -> Result<String> {
    let date = raw.trim();
    if date.len() == 10 && crate::utc::parse_rfc3339(&format!("{date}T00:00:00Z")).is_some() {
        return Ok(date.to_owned());
    }
    let shown: String = raw.chars().take(16).collect();
    Err(Error::InvalidArgs(format!(
        "{field} takes a calendar date as YYYY-MM-DD, got: {shown}"
    )))
}

fn search_body(
    fields: &QueryFields<'_>,
    endpoint: Endpoint,
    default_freshness: Option<TimeFilter>,
) -> Result<Value> {
    let mut body = Map::new();
    body.insert(
        "q".to_owned(),
        Value::String(compiled_query(fields.q, &fields.shaping)?),
    );
    insert_region(&mut body, fields.gl, fields.hl)?;
    if let Some(num) = fields.num.or(default_result_count(endpoint)) {
        body.insert("num".to_owned(), json!(result_count(num)?));
    }
    if let Some(page) = fields.page {
        if page == 0 {
            return Err(Error::InvalidArgs("page starts at 1".into()));
        }
        body.insert("page".to_owned(), json!(page));
    }
    let tbs = match fields.tbs {
        Some(filter) => Some(filter),
        None if endpoint.accepts_freshness() && !fields.shaping.has_dates() => default_freshness,
        None => None,
    };
    if let Some(value) = tbs.and_then(TimeFilter::as_str) {
        body.insert("tbs".to_owned(), Value::String(value.to_owned()));
    }
    if let Some(autocorrect) = fields.autocorrect {
        body.insert("autocorrect".to_owned(), Value::Bool(autocorrect));
    }
    if let Some(location) = fields.location {
        let location = crate::types::LocationQuery::try_from(location.clone())?;
        body.insert("location".to_owned(), Value::String(location.into()));
    }
    if let Some(ll) = fields.ll {
        body.insert("ll".to_owned(), Value::String(ll.as_str().to_owned()));
    }
    Ok(Value::Object(body))
}

fn default_result_count(endpoint: Endpoint) -> Option<u8> {
    (endpoint == Endpoint::Search).then_some(DEFAULT_RESULT_COUNT)
}

// Every call asks for US English unless the caller names another country or language.
fn insert_region(
    body: &mut Map<String, Value>,
    gl: Option<&String>,
    hl: Option<&String>,
) -> Result<()> {
    let country = match gl {
        Some(raw) => validate_code(raw, "gl")?,
        None => DEFAULT_COUNTRY.to_owned(),
    };
    let language = match hl {
        Some(raw) => validate_language(raw, "hl")?,
        None => DEFAULT_LANGUAGE.to_owned(),
    };
    body.insert("gl".to_owned(), Value::String(country));
    body.insert("hl".to_owned(), Value::String(language));
    Ok(())
}

fn insert_text(
    body: &mut Map<String, Value>,
    key: &str,
    raw: Option<&String>,
    normalize: fn(&str, &str) -> Result<String>,
) -> Result<()> {
    if let Some(raw) = raw {
        body.insert(key.to_owned(), Value::String(normalize(raw, key)?));
    }
    Ok(())
}

fn result_count(value: u8) -> Result<u8> {
    within_hundred(value, "num").map(|count| count.max(MIN_RESULT_NUM))
}

fn within_hundred(value: u8, field: &str) -> Result<u8> {
    if (1..=MAX_RESULT_NUM).contains(&value) {
        Ok(value)
    } else {
        Err(Error::InvalidArgs(format!(
            "{field} {value} is outside 1..{MAX_RESULT_NUM}"
        )))
    }
}

fn validate_query(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidArgs("q is empty".into()));
    }
    if trimmed.chars().count() > MAX_QUERY_CHARS {
        return Err(Error::InvalidArgs(format!(
            "q is longer than {MAX_QUERY_CHARS} characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_code(raw: &str, field: &str) -> Result<String> {
    let trimmed = raw.trim();
    let is_valid = trimmed.chars().count() == 2
        && trimmed
            .chars()
            .all(|character| character.is_ascii_alphabetic());
    if !is_valid {
        let shown: String = raw.chars().take(16).collect();
        return Err(Error::InvalidArgs(format!(
            "{field} takes a two-letter code, got: {shown}"
        )));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn validate_language(raw: &str, field: &str) -> Result<String> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split('-');
    let base = parts.next().unwrap_or_default();
    let region = parts.next();
    let base_ok = (2..=3).contains(&base.chars().count())
        && base
            .chars()
            .all(|character| character.is_ascii_alphabetic());
    let region_ok = match region {
        None => true,
        Some(region) => {
            (2..=3).contains(&region.chars().count())
                && region
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric())
        }
    };
    let valid = base_ok && region_ok && parts.next().is_none();
    if !valid {
        let shown: String = raw.chars().take(16).collect();
        return Err(Error::InvalidArgs(format!(
            "{field} takes a two or three letter code with an optional region, got: {shown}"
        )));
    }
    Ok(trimmed.to_ascii_lowercase())
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ReviewsArgs {
    #[serde(default)]
    #[schemars(
        description = "Google cid of the place; pass exactly one of cid, fid, or placeId.",
        length(min = 1, max = MAX_IDENTIFIER_CHARS)
    )]
    pub(crate) cid: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Google fid of the place; pass exactly one of cid, fid, or placeId.",
        length(min = 1, max = MAX_IDENTIFIER_CHARS)
    )]
    pub(crate) fid: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Place ID from the places or maps tool; pass exactly one of cid, fid, or placeId.",
        length(min = 1, max = MAX_IDENTIFIER_CHARS)
    )]
    pub(crate) place_id: Option<String>,
    #[serde(default)]
    #[schemars(description = COUNTRY, length(min = 2, max = 2))]
    pub(crate) gl: Option<String>,
    #[serde(default)]
    #[schemars(description = LANGUAGE, length(min = 2, max = 7))]
    pub(crate) hl: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Cursor from the nextPageToken of the previous page.",
        length(min = 1, max = MAX_PAGE_TOKEN_CHARS)
    )]
    pub(crate) next_page_token: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Review order, passed to Serper unchanged, such as newest.",
        length(min = 1, max = MAX_IDENTIFIER_CHARS)
    )]
    pub(crate) sort_by: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Review topic ID, passed to Serper unchanged, to narrow the reviews to one topic.",
        length(min = 1, max = MAX_IDENTIFIER_CHARS)
    )]
    pub(crate) topic_id: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Number of reviews to ask for, 1 to 100.",
        range(min = 1, max = MAX_RESULT_NUM)
    )]
    pub(crate) num: Option<u8>,
    #[serde(default)]
    #[schemars(description = FIELDS)]
    pub(crate) fields: Option<Preset>,
    #[serde(default)]
    #[schemars(description = RESULT_TEXT)]
    pub(crate) result_text: Option<TextMode>,
}

impl ReviewsArgs {
    pub(crate) fn body(&self) -> Result<Value> {
        let identifiers = [&self.cid, &self.fid, &self.place_id]
            .iter()
            .filter(|value| value.is_some())
            .count();
        if identifiers != 1 {
            return Err(Error::InvalidArgs(
                "pass exactly one of cid, fid, or placeId".into(),
            ));
        }
        let mut body = Map::new();
        insert_text(&mut body, "cid", self.cid.as_ref(), identifier)?;
        insert_text(&mut body, "fid", self.fid.as_ref(), identifier)?;
        insert_text(&mut body, "placeId", self.place_id.as_ref(), identifier)?;
        insert_region(&mut body, self.gl.as_ref(), self.hl.as_ref())?;
        insert_text(
            &mut body,
            "nextPageToken",
            self.next_page_token.as_ref(),
            page_token,
        )?;
        insert_text(&mut body, "sortBy", self.sort_by.as_ref(), identifier)?;
        insert_text(&mut body, "topicId", self.topic_id.as_ref(), identifier)?;
        if let Some(num) = self.num {
            body.insert("num".to_owned(), json!(within_hundred(num, "num")?));
        }
        Ok(Value::Object(body))
    }
}

fn page_token(raw: &str, field: &str) -> Result<String> {
    bounded_text(raw, field, MAX_PAGE_TOKEN_CHARS)
}

fn identifier(raw: &str, field: &str) -> Result<String> {
    bounded_text(raw, field, MAX_IDENTIFIER_CHARS)
}

fn bounded_text(raw: &str, field: &str, max_chars: usize) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max_chars {
        return Err(Error::InvalidArgs(format!("{field} is empty or too long")));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(Error::InvalidArgs(format!(
            "{field} contains a control character"
        )));
    }
    Ok(trimmed.to_owned())
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct LensArgs {
    #[schemars(
        description = "Public http or https URL of the image, up to 2048 characters.",
        example = &"https://example.org/photo.jpg",
        length(min = 1, max = MAX_URL_CHARS)
    )]
    pub(crate) url: String,
    #[serde(default)]
    #[schemars(description = COUNTRY, length(min = 2, max = 2))]
    pub(crate) gl: Option<String>,
    #[serde(default)]
    #[schemars(description = LANGUAGE, length(min = 2, max = 7))]
    pub(crate) hl: Option<String>,
    #[serde(default)]
    #[schemars(description = FIELDS)]
    pub(crate) fields: Option<Preset>,
    #[serde(default)]
    #[schemars(description = RESULT_TEXT)]
    pub(crate) result_text: Option<TextMode>,
}

impl LensArgs {
    pub(crate) fn body(&self) -> Result<Value> {
        let mut body = Map::new();
        body.insert("url".to_owned(), Value::String(valid_url(&self.url)?));
        insert_region(&mut body, self.gl.as_ref(), self.hl.as_ref())?;
        Ok(Value::Object(body))
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ScrapeArgs {
    #[schemars(
        description = "Public http or https URL of the page, up to 2048 characters.",
        example = &"https://example.org/article",
        length(min = 1, max = MAX_URL_CHARS)
    )]
    pub(crate) url: String,
    #[serde(default)]
    #[schemars(description = "Return the page as Markdown; defaults to true.")]
    pub(crate) include_markdown: Option<bool>,
    #[serde(default)]
    #[schemars(description = "Also return the images on the page; defaults to false.")]
    pub(crate) include_images: Option<bool>,
    #[serde(default)]
    #[schemars(description = "Also return the links on the page; defaults to false.")]
    pub(crate) include_links: Option<bool>,
    #[serde(default)]
    #[schemars(description = "Also return the videos on the page; defaults to false.")]
    pub(crate) include_videos: Option<bool>,
    #[serde(default)]
    #[schemars(
        description = "Most characters of page text to return, 1 to 200000; the answer names nextOffset when more follows.",
        range(min = 1, max = MAX_SCRAPE_CHARS)
    )]
    pub(crate) max_chars: Option<u32>,
    #[serde(default)]
    #[schemars(
        description = "Character position to start the page text at, the nextOffset of an earlier read; a read with offset within 600 seconds of the first is served from memory at 0 credits.",
        range(min = 0, max = MAX_PAGE_OFFSET)
    )]
    pub(crate) offset: Option<u32>,
    #[serde(default)]
    #[schemars(description = FIELDS)]
    pub(crate) fields: Option<Preset>,
    #[serde(default)]
    #[schemars(description = RESULT_TEXT)]
    pub(crate) result_text: Option<TextMode>,
}

impl ScrapeArgs {
    pub(crate) fn window(&self) -> Result<PageWindow> {
        let max_chars = self
            .max_chars
            .map(|max| usize::try_from(max).unwrap_or(usize::MAX));
        if let Some(max) = max_chars
            && !(1..=MAX_SCRAPE_CHARS).contains(&max)
        {
            return Err(Error::InvalidArgs(format!(
                "maxChars {max} is outside 1..{MAX_SCRAPE_CHARS}"
            )));
        }
        let offset = self
            .offset
            .map(|offset| usize::try_from(offset).unwrap_or(usize::MAX));
        if let Some(offset) = offset
            && offset > MAX_PAGE_OFFSET
        {
            return Err(Error::InvalidArgs(format!(
                "offset {offset} is above {MAX_PAGE_OFFSET}"
            )));
        }
        Ok(PageWindow { offset, max_chars })
    }

    pub(crate) fn body(&self) -> Result<Value> {
        let mut body = Map::new();
        body.insert("url".to_owned(), Value::String(valid_url(&self.url)?));
        body.insert(
            "includeMarkdown".to_owned(),
            Value::Bool(self.include_markdown.unwrap_or(true)),
        );
        body.insert(
            "includeImages".to_owned(),
            Value::Bool(self.include_images.unwrap_or(false)),
        );
        body.insert(
            "includeLinks".to_owned(),
            Value::Bool(self.include_links.unwrap_or(false)),
        );
        body.insert(
            "includeVideos".to_owned(),
            Value::Bool(self.include_videos.unwrap_or(false)),
        );
        Ok(Value::Object(body))
    }
}

fn valid_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let parsed =
        Url::parse(trimmed).map_err(|error| Error::InvalidArgs(format!("url: {error}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Error::InvalidArgs(
            "url must start with http:// or https://".into(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(Error::InvalidArgs("url has no host".into()));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Error::InvalidArgs(
            "url must not carry a username or password".into(),
        ));
    }
    let normalized = parsed.as_str().to_owned();
    if normalized.chars().count() > MAX_URL_CHARS {
        return Err(Error::InvalidArgs(format!(
            "url is longer than {MAX_URL_CHARS} characters"
        )));
    }
    Ok(normalized)
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct LocationsArgs {
    #[schemars(
        description = "Place term to look up, such as dhaka; 1 to 2048 characters.",
        example = &"dhaka",
        length(min = 1, max = MAX_QUERY_CHARS)
    )]
    pub(crate) q: String,
    #[serde(default)]
    #[schemars(
        description = "Most location names to return, 1 to 100.",
        range(min = 1, max = MAX_RESULT_NUM)
    )]
    pub(crate) limit: Option<u8>,
}

impl LocationsArgs {
    pub(crate) fn query(&self) -> Result<Vec<(&'static str, String)>> {
        let query = validate_query(&self.q)?;
        let mut pairs = vec![("q", query)];
        if let Some(limit) = self.limit {
            pairs.push(("limit", within_hundred(limit, "limit")?.to_string()));
        }
        Ok(pairs)
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ResolveArgs {
    #[schemars(
        description = "Google redirect links from a recent search, 1 to 100 links of the form https://www.google.com/goto?...",
        length(min = 1, max = MAX_RESOLVE_LINKS)
    )]
    pub(crate) links: Vec<String>,
}

fn google_redirect(raw: &str) -> Result<String> {
    let normalized = valid_url(raw)?;
    let parsed =
        Url::parse(&normalized).map_err(|error| Error::InvalidArgs(format!("url: {error}")))?;
    let host = parsed.host_str().unwrap_or_default();
    let is_redirect = parsed.scheme() == "https"
        && matches!(host, "google.com" | "www.google.com")
        && parsed.port().is_none()
        && parsed.path() == "/goto"
        && parsed.query().is_some_and(|query| !query.is_empty());
    if is_redirect {
        Ok(normalized)
    } else {
        Err(Error::InvalidArgs(
            "links must be Google redirect links, the www.google.com/goto URLs a search returns"
                .into(),
        ))
    }
}

impl ResolveArgs {
    pub(crate) fn body(&self) -> Result<Value> {
        if self.links.is_empty() {
            return Err(Error::InvalidArgs("links is empty".into()));
        }
        if self.links.len() > MAX_RESOLVE_LINKS {
            return Err(Error::InvalidArgs(format!(
                "links holds {} items, above the {MAX_RESOLVE_LINKS} limit",
                self.links.len()
            )));
        }
        let organic = self
            .links
            .iter()
            .map(|link| Ok(json!({ "link": google_redirect(link)? })))
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({ "organic": organic }))
    }
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub(crate) enum BatchKind {
    Search,
    Images,
    News,
    Places,
    Videos,
    Shopping,
    Scholar,
    Patents,
}

impl BatchKind {
    pub(crate) const fn endpoint(self) -> Endpoint {
        match self {
            Self::Search => Endpoint::Search,
            Self::Images => Endpoint::Images,
            Self::News => Endpoint::News,
            Self::Places => Endpoint::Places,
            Self::Videos => Endpoint::Videos,
            Self::Shopping => Endpoint::Shopping,
            Self::Scholar => Endpoint::Scholar,
            Self::Patents => Endpoint::Patents,
        }
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct BatchQueryArgs {
    #[schemars(description = QUERY, example = &"apple inc", length(min = 1, max = MAX_QUERY_CHARS))]
    pub(crate) q: String,
    #[serde(default)]
    #[schemars(description = COUNTRY, length(min = 2, max = 2))]
    pub(crate) gl: Option<String>,
    #[serde(default)]
    #[schemars(description = LANGUAGE, length(min = 2, max = 7))]
    pub(crate) hl: Option<String>,
    #[serde(default)]
    #[schemars(description = RESULT_COUNT, range(min = 1, max = MAX_RESULT_NUM))]
    pub(crate) num: Option<u8>,
    #[serde(default)]
    #[schemars(description = PAGE, range(min = 1))]
    pub(crate) page: Option<u32>,
    #[serde(default)]
    #[schemars(description = TIME_WINDOW)]
    pub(crate) tbs: Option<TimeFilter>,
    #[serde(default)]
    #[schemars(description = AUTOCORRECT)]
    pub(crate) autocorrect: Option<bool>,
    #[serde(default)]
    #[schemars(description = LOCATION, example = &"Dhaka, Bangladesh", length(min = 1, max = 256))]
    pub(crate) location: Option<String>,
    #[serde(default)]
    #[schemars(description = VIEWPORT, example = &"@40.75,-73.98,14z")]
    pub(crate) ll: Option<MapViewport>,
    #[serde(default)]
    #[schemars(description = EXACT_PHRASES, length(max = MAX_QUERY_TERMS))]
    pub(crate) exact_phrases: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = ANY_WORDS, length(max = MAX_QUERY_TERMS))]
    pub(crate) any_words: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = EXCLUDE_WORDS, length(max = MAX_QUERY_TERMS))]
    pub(crate) exclude_words: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = SITES, length(max = MAX_QUERY_TERMS))]
    pub(crate) sites: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = EXCLUDE_SITES, length(max = MAX_QUERY_TERMS))]
    pub(crate) exclude_sites: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = FILETYPES, length(max = MAX_QUERY_TERMS))]
    pub(crate) filetypes: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = TITLE_TERMS, length(max = MAX_QUERY_TERMS))]
    pub(crate) title_terms: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = URL_TERMS, length(max = MAX_QUERY_TERMS))]
    pub(crate) url_terms: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = PUBLISHED_AFTER, example = &"2026-01-01", length(min = 10, max = 10))]
    pub(crate) published_after: Option<String>,
    #[serde(default)]
    #[schemars(description = PUBLISHED_BEFORE, example = &"2026-06-30", length(min = 10, max = 10))]
    pub(crate) published_before: Option<String>,
}

impl BatchQueryArgs {
    fn body(&self, endpoint: Endpoint, default_freshness: Option<TimeFilter>) -> Result<Value> {
        if self.has_query_shaping() && !endpoint.takes_query_operators() {
            return Err(Error::InvalidArgs(format!(
                "a {} batch query takes no query-shaping arguments such as sites or exactPhrases; put the words in q instead",
                endpoint.tool_name()
            )));
        }
        let fields = QueryFields {
            q: &self.q,
            gl: self.gl.as_ref(),
            hl: self.hl.as_ref(),
            num: self.num,
            page: self.page,
            tbs: self.tbs,
            autocorrect: self.autocorrect,
            location: self.location.as_ref(),
            ll: self.ll.as_ref(),
            shaping: query_shaping!(self),
        };
        search_body(&fields, endpoint, default_freshness)
    }
}

impl BatchQueryArgs {
    fn has_query_shaping(&self) -> bool {
        [
            &self.exact_phrases,
            &self.any_words,
            &self.exclude_words,
            &self.sites,
            &self.exclude_sites,
            &self.filetypes,
            &self.title_terms,
            &self.url_terms,
        ]
        .iter()
        .any(|list| list.as_ref().is_some_and(|items| !items.is_empty()))
            || self.published_after.is_some()
            || self.published_before.is_some()
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct BatchArgs {
    #[schemars(description = "Search family every query runs against.")]
    pub(crate) kind: BatchKind,
    #[schemars(
        description = "Queries to run, 1 to 100, each with its own q and filters.",
        length(min = 1, max = MAX_BATCH_QUERIES)
    )]
    pub(crate) queries: Vec<BatchQueryArgs>,
    #[serde(default)]
    #[schemars(description = FIELDS)]
    pub(crate) fields: Option<Preset>,
    #[serde(default)]
    #[schemars(description = RESULT_TEXT)]
    pub(crate) result_text: Option<TextMode>,
}

impl BatchArgs {
    pub(crate) fn bodies(&self, default_freshness: Option<TimeFilter>) -> Result<Vec<Value>> {
        if self.queries.is_empty() {
            return Err(Error::InvalidArgs("queries is empty".into()));
        }
        self.queries
            .iter()
            .map(|query| query.body(self.kind.endpoint(), default_freshness))
            .collect()
    }

    pub(crate) fn adjustments(&self) -> Vec<Note> {
        let raised = self
            .queries
            .iter()
            .filter(|query| query.num.is_some_and(is_raised))
            .count();
        (raised > 0)
            .then(|| {
                Note::new(
                    note::INPUT_ADJUSTED,
                    format!(
                        "num below {MIN_RESULT_NUM} was raised to {MIN_RESULT_NUM} on {raised} of the queries, because {MIN_RESULT_NUM} results cost the same"
                    ),
                    format!("pass num {MIN_RESULT_NUM} or more to have the count sent as given"),
                )
            })
            .into_iter()
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub(crate) enum ResearchEffort {
    Quick,
    #[default]
    Standard,
    Deep,
}

impl ResearchEffort {
    pub(crate) const fn angle_count(self) -> usize {
        match self {
            Self::Quick => 1,
            Self::Standard => 2,
            Self::Deep => 3,
        }
    }

    pub(crate) const fn page_reads(self) -> u8 {
        match self {
            Self::Quick => 3,
            Self::Standard => 6,
            Self::Deep => MAX_RESEARCH_PAGES,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Standard => "standard",
            Self::Deep => "deep",
        }
    }

    pub(crate) const fn wider(self) -> Option<Self> {
        match self {
            Self::Quick => Some(Self::Standard),
            Self::Standard => Some(Self::Deep),
            Self::Deep => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub(crate) enum ResearchAngle {
    Search,
    News,
    Scholar,
    Patents,
    Videos,
}

impl ResearchAngle {
    pub(crate) const fn endpoint(self) -> Endpoint {
        match self {
            Self::Search => Endpoint::Search,
            Self::News => Endpoint::News,
            Self::Scholar => Endpoint::Scholar,
            Self::Patents => Endpoint::Patents,
            Self::Videos => Endpoint::Videos,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        self.endpoint().tool_name()
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ResearchArgs {
    #[schemars(
        description = "Question to research, 1 to 2048 characters; its words pick the search angles.",
        example = &"what did recent papers find about transformer attention",
        length(min = 1, max = MAX_QUERY_CHARS)
    )]
    pub(crate) question: String,
    #[serde(default)]
    #[schemars(
        description = "quick, standard (the default), or deep: 1, 2, or 3 search angles and 3, 6, or 10 page reads."
    )]
    pub(crate) effort: Option<ResearchEffort>,
    #[serde(default)]
    #[schemars(
        description = "Endpoints to search, 1 to 4 of search, news, scholar, patents, or videos; they replace the angles the effort and the question words pick.",
        length(min = 1, max = MAX_RESEARCH_ANGLES)
    )]
    pub(crate) angles: Option<Vec<ResearchAngle>>,
    #[serde(default)]
    #[schemars(
        description = "Pages to read through scrape, 0 to 10; the effort sets it when not given. Each read reserves 10 credits and usually costs 2.",
        range(min = 0, max = MAX_RESEARCH_PAGES)
    )]
    pub(crate) max_pages: Option<u8>,
    #[serde(default)]
    #[schemars(
        description = "Most sources to return, 1 to 30; 15 when not set.",
        range(min = 1, max = MAX_RESEARCH_SOURCES)
    )]
    pub(crate) max_sources: Option<u8>,
    #[serde(default)]
    #[schemars(description = COUNTRY, length(min = 2, max = 2))]
    pub(crate) gl: Option<String>,
    #[serde(default)]
    #[schemars(description = LANGUAGE, length(min = 2, max = 7))]
    pub(crate) hl: Option<String>,
    #[serde(default)]
    #[schemars(description = EXACT_PHRASES, length(max = MAX_QUERY_TERMS))]
    pub(crate) exact_phrases: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = ANY_WORDS, length(max = MAX_QUERY_TERMS))]
    pub(crate) any_words: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = EXCLUDE_WORDS, length(max = MAX_QUERY_TERMS))]
    pub(crate) exclude_words: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = SITES, length(max = MAX_QUERY_TERMS))]
    pub(crate) sites: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = EXCLUDE_SITES, length(max = MAX_QUERY_TERMS))]
    pub(crate) exclude_sites: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = FILETYPES, length(max = MAX_QUERY_TERMS))]
    pub(crate) filetypes: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = TITLE_TERMS, length(max = MAX_QUERY_TERMS))]
    pub(crate) title_terms: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = URL_TERMS, length(max = MAX_QUERY_TERMS))]
    pub(crate) url_terms: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = PUBLISHED_AFTER, example = &"2026-01-01", length(min = 10, max = 10))]
    pub(crate) published_after: Option<String>,
    #[serde(default)]
    #[schemars(description = PUBLISHED_BEFORE, example = &"2026-06-30", length(min = 10, max = 10))]
    pub(crate) published_before: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Set true to return the plan and its credit estimate without any paid call."
    )]
    pub(crate) is_plan_only: Option<bool>,
    #[serde(default)]
    #[schemars(description = FIELDS)]
    pub(crate) fields: Option<Preset>,
    #[serde(default)]
    #[schemars(description = RESULT_TEXT)]
    pub(crate) result_text: Option<TextMode>,
}

impl ResearchArgs {
    pub(crate) fn question(&self) -> Result<String> {
        validate_query(&self.question).map_err(|_| {
            Error::InvalidArgs(format!(
                "question takes 1 to {MAX_QUERY_CHARS} characters besides spaces"
            ))
        })
    }

    pub(crate) fn effort(&self) -> ResearchEffort {
        self.effort.unwrap_or_default()
    }

    pub(crate) fn asked_angles(&self) -> Result<Option<Vec<ResearchAngle>>> {
        let Some(angles) = &self.angles else {
            return Ok(None);
        };
        if angles.is_empty() || angles.len() > MAX_RESEARCH_ANGLES {
            return Err(Error::InvalidArgs(format!(
                "angles takes 1 to {MAX_RESEARCH_ANGLES} endpoints, got {}",
                angles.len()
            )));
        }
        for (position, angle) in angles.iter().enumerate() {
            if angles.iter().take(position).any(|earlier| earlier == angle) {
                return Err(Error::InvalidArgs(format!(
                    "angles names {} twice",
                    angle.as_str()
                )));
            }
        }
        Ok(Some(angles.clone()))
    }

    pub(crate) fn page_reads(&self) -> Result<u8> {
        match self.max_pages {
            Some(pages) if pages > MAX_RESEARCH_PAGES => Err(Error::InvalidArgs(format!(
                "maxPages {pages} is outside 0..{MAX_RESEARCH_PAGES}"
            ))),
            Some(pages) => Ok(pages),
            None => Ok(self.effort().page_reads()),
        }
    }

    pub(crate) fn source_count(&self) -> Result<u8> {
        match self.max_sources {
            Some(sources) if !(1..=MAX_RESEARCH_SOURCES).contains(&sources) => {
                Err(Error::InvalidArgs(format!(
                    "maxSources {sources} is outside 1..{MAX_RESEARCH_SOURCES}"
                )))
            }
            Some(sources) => Ok(sources),
            None => Ok(DEFAULT_RESEARCH_SOURCES),
        }
    }

    pub(crate) const fn needs_dates(&self) -> bool {
        self.published_after.is_some() || self.published_before.is_some()
    }

    pub(crate) fn search_args(&self) -> SearchArgs {
        SearchArgs {
            q: self.question.clone(),
            gl: self.gl.clone(),
            hl: self.hl.clone(),
            num: Some(RESEARCH_RESULT_COUNT),
            page: None,
            tbs: None,
            autocorrect: None,
            resolve_links: None,
            location: None,
            ll: None,
            exact_phrases: self.exact_phrases.clone(),
            any_words: self.any_words.clone(),
            exclude_words: self.exclude_words.clone(),
            sites: self.sites.clone(),
            exclude_sites: self.exclude_sites.clone(),
            filetypes: self.filetypes.clone(),
            title_terms: self.title_terms.clone(),
            url_terms: self.url_terms.clone(),
            published_after: self.published_after.clone(),
            published_before: self.published_before.clone(),
            sort: None,
            fields: Some(Preset::Standard),
            result_text: Some(TextMode::Summary),
        }
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct UsageArgs {
    #[serde(default)]
    #[schemars(
        description = "Set true to also ask Serper for the account balance, a network call."
    )]
    pub(crate) live: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct StatusArgs {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_of_places_or_shopping_refuses_query_shaping_arguments() {
        for kind in ["places", "shopping"] {
            let args: BatchArgs = serde_json::from_value(serde_json::json!({
                "kind": kind,
                "queries": [{"q": "coffee", "sites": ["example.com"]}]
            }))
            .expect("parses");
            let error = args.bodies(None).expect_err("refused");
            assert_eq!(error.code(), "ownserp.bad_request", "{kind}");
            assert!(
                error.to_string().contains("query-shaping"),
                "{kind}: {error}"
            );
        }
        let news: BatchArgs = serde_json::from_value(serde_json::json!({
            "kind": "news",
            "queries": [{"q": "rust", "sites": ["example.com"]}]
        }))
        .expect("parses");
        let bodies = news.bodies(None).expect("news takes them");
        assert!(
            bodies[0]["q"]
                .as_str()
                .is_some_and(|q| q.contains("site:example.com"))
        );
    }

    fn parse_search_args(raw: serde_json::Value) -> SearchArgs {
        serde_json::from_value(raw).expect("args parse")
    }

    #[test]
    fn a_web_search_asks_for_a_full_page_by_default() {
        let args = parse_search_args(serde_json::json!({"q": "apple"}));
        let search = args.body(Endpoint::Search, None).expect("search body");
        assert_eq!(
            search.get("num").and_then(Value::as_u64),
            Some(u64::from(DEFAULT_RESULT_COUNT))
        );
        let asked = parse_search_args(serde_json::json!({"q": "apple", "num": 100}));
        let search = asked.body(Endpoint::Search, None).expect("search body");
        assert_eq!(search.get("num").and_then(Value::as_u64), Some(100));
    }

    #[test]
    fn a_result_count_below_ten_is_raised_to_ten_because_the_price_is_the_same() {
        for endpoint in [Endpoint::Search, Endpoint::News, Endpoint::Images] {
            for asked in [1_u64, 5, 9] {
                let args = parse_search_args(serde_json::json!({"q": "apple", "num": asked}));
                let body = args.body(endpoint, None).expect("body");
                assert_eq!(
                    body.get("num").and_then(Value::as_u64),
                    Some(u64::from(MIN_RESULT_NUM)),
                    "{} num {asked}",
                    endpoint.tool_name()
                );
            }
            let args = parse_search_args(serde_json::json!({"q": "apple", "num": 10}));
            let body = args.body(endpoint, None).expect("body");
            assert_eq!(body.get("num").and_then(Value::as_u64), Some(10));
        }
    }

    #[test]
    fn a_result_count_outside_web_search_is_sent_only_when_asked() {
        let args = parse_search_args(serde_json::json!({"q": "apple"}));
        for endpoint in [Endpoint::News, Endpoint::Images, Endpoint::Videos] {
            let body = args.body(endpoint, None).expect("body");
            assert!(
                body.get("num").is_none(),
                "{} sent a default",
                endpoint.tool_name()
            );
        }
        let asked = parse_search_args(serde_json::json!({"q": "apple", "num": 20}));
        let news = asked.body(Endpoint::News, None).expect("news body");
        assert_eq!(news.get("num").and_then(Value::as_u64), Some(20));
    }

    #[test]
    fn a_search_body_carries_only_what_was_set() {
        let args = parse_search_args(serde_json::json!({"q": "apple inc", "gl": "US", "num": 25}));
        let body = args.body(Endpoint::Search, None).expect("body");
        assert_eq!(body.get("gl").and_then(Value::as_str), Some("us"));
        assert_eq!(body.get("num").and_then(Value::as_u64), Some(25));
        assert_eq!(body.get("hl").and_then(Value::as_str), Some("en"));
        assert!(body.get("tbs").is_none());
    }

    #[test]
    fn every_call_asks_for_us_english_unless_the_caller_says_otherwise() {
        let region = |body: &Value| {
            (
                body.get("gl")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                body.get("hl")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            )
        };
        let us_english = (Some("us".to_owned()), Some("en".to_owned()));
        let query = "\u{0986}\u{09AC}\u{09B9}\u{09BE}\u{0993}\u{09DF}\u{09BE}";
        let plain = parse_search_args(serde_json::json!({"q": query}));
        for endpoint in [
            Endpoint::Search,
            Endpoint::Images,
            Endpoint::News,
            Endpoint::Places,
            Endpoint::Maps,
            Endpoint::Videos,
            Endpoint::Shopping,
            Endpoint::Scholar,
            Endpoint::Patents,
            Endpoint::Autocomplete,
        ] {
            let body = plain.body(endpoint, None).expect("body");
            assert_eq!(region(&body), us_english, "{}", endpoint.tool_name());
        }
        let reviews: ReviewsArgs =
            serde_json::from_value(serde_json::json!({"cid": "1"})).expect("parse");
        assert_eq!(region(&reviews.body().expect("body")), us_english);
        let lens: LensArgs =
            serde_json::from_value(serde_json::json!({"url": "https://example.org/a.png"}))
                .expect("parse");
        assert_eq!(region(&lens.body().expect("body")), us_english);
        let batch: BatchArgs = serde_json::from_value(
            serde_json::json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b", "gl": "bd"}]}),
        )
        .expect("parse");
        let bodies = batch.bodies(None).expect("bodies");
        assert_eq!(bodies.first().map(region), Some(us_english));
        assert_eq!(
            bodies.get(1).map(region),
            Some((Some("bd".to_owned()), Some("en".to_owned())))
        );
        let asked = parse_search_args(serde_json::json!({"q": "x", "gl": "JP", "hl": "ja"}));
        assert_eq!(
            region(&asked.body(Endpoint::Search, None).expect("body")),
            (Some("jp".to_owned()), Some("ja".to_owned()))
        );
    }

    #[test]
    fn search_body_rejects_bad_codes_out_of_range_numbers_and_blank_queries() {
        let bad_gl = parse_search_args(serde_json::json!({"q": "x", "gl": "usa"}));
        assert!(bad_gl.body(Endpoint::Search, None).is_err());
        let bad_num = parse_search_args(serde_json::json!({"q": "x", "num": 0}));
        assert!(bad_num.body(Endpoint::Search, None).is_err());
        let big_num = parse_search_args(serde_json::json!({"q": "x", "num": 101}));
        assert!(big_num.body(Endpoint::Search, None).is_err());
        let bad_page = parse_search_args(serde_json::json!({"q": "x", "page": 0}));
        assert!(bad_page.body(Endpoint::Search, None).is_err());
        let empty_query = parse_search_args(serde_json::json!({"q": "   "}));
        assert!(empty_query.body(Endpoint::Search, None).is_err());
    }

    #[test]
    fn autocomplete_rejects_parameters_it_does_not_take() {
        for (name, value) in [
            ("num", json!(5)),
            ("page", json!(2)),
            ("autocorrect", json!(false)),
            ("location", json!("Dhaka, Bangladesh")),
            ("ll", json!("@40.75,-73.98,14z")),
            ("tbs", json!("all")),
            ("tbs", json!("qdr:d")),
        ] {
            let mut raw = Map::new();
            raw.insert("q".to_owned(), json!("appl"));
            raw.insert(name.to_owned(), value);
            let error = serde_json::from_value::<AutocompleteArgs>(Value::Object(raw))
                .expect_err(name)
                .to_string();
            assert!(error.starts_with("unknown field"), "{name}: {error}");
        }
        let accepted: AutocompleteArgs =
            serde_json::from_value(json!({"q": "appl", "gl": "US", "hl": "en"})).expect("parse");
        let body = SearchArgs::from(accepted)
            .body(Endpoint::Autocomplete, Some(TimeFilter::Year))
            .expect("body");
        assert_eq!(body, json!({"q": "appl", "gl": "us", "hl": "en"}));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let parsed =
            serde_json::from_value::<SearchArgs>(serde_json::json!({"q": "x", "extra": 1}));
        assert!(parsed.is_err());
    }

    #[test]
    fn a_plain_search_refuses_every_query_shaping_argument() {
        for (name, value) in [
            ("exactPhrases", json!(["a b"])),
            ("anyWords", json!(["a"])),
            ("excludeWords", json!(["a"])),
            ("sites", json!(["example.com"])),
            ("excludeSites", json!(["example.com"])),
            ("filetypes", json!(["pdf"])),
            ("titleTerms", json!(["a"])),
            ("urlTerms", json!(["a"])),
            ("publishedAfter", json!("2026-01-01")),
            ("publishedBefore", json!("2026-06-30")),
        ] {
            let mut raw = Map::new();
            raw.insert("q".to_owned(), json!("coffee"));
            raw.insert(name.to_owned(), value);
            let error = serde_json::from_value::<PlainSearchArgs>(Value::Object(raw.clone()))
                .expect_err(name)
                .to_string();
            assert!(error.starts_with("unknown field"), "{name}: {error}");
            assert!(
                serde_json::from_value::<SearchArgs>(Value::Object(raw)).is_ok(),
                "{name} was refused by the web search arguments"
            );
        }
        let plain: PlainSearchArgs = serde_json::from_value(json!({
            "q": "coffee",
            "location": "Dhaka, Bangladesh",
            "ll": "@40.75,-73.98,14z",
            "num": 20
        }))
        .expect("parse");
        let body = SearchArgs::from(plain)
            .body(Endpoint::Places, None)
            .expect("body");
        assert_eq!(body.get("q").and_then(Value::as_str), Some("coffee"));
        assert_eq!(body.get("num").and_then(Value::as_u64), Some(20));
    }

    #[test]
    fn reviews_needs_exactly_one_identifier() {
        let two: ReviewsArgs =
            serde_json::from_value(serde_json::json!({"cid": "1", "fid": "2"})).expect("parse");
        assert!(two.body().is_err());
        let one: ReviewsArgs =
            serde_json::from_value(serde_json::json!({"placeId": "abc"})).expect("parse");
        let body = one.body().expect("body");
        assert_eq!(body.get("placeId").and_then(Value::as_str), Some("abc"));
    }

    #[test]
    fn every_argument_is_camel_case_and_the_snake_case_names_are_refused() {
        let reviews: ReviewsArgs = serde_json::from_value(serde_json::json!({
            "placeId": "abc",
            "nextPageToken": "token",
            "sortBy": "newest",
            "topicId": "topic"
        }))
        .expect("parse");
        let body = reviews.body().expect("body");
        assert_eq!(
            body.get("nextPageToken").and_then(Value::as_str),
            Some("token")
        );
        assert_eq!(body.get("sortBy").and_then(Value::as_str), Some("newest"));
        assert_eq!(body.get("topicId").and_then(Value::as_str), Some("topic"));
        for old in ["place_id", "next_page_token", "sort_by", "topic_id"] {
            let parsed = serde_json::from_value::<ReviewsArgs>(serde_json::json!({old: "x"}));
            assert!(parsed.is_err(), "{old} was accepted");
        }
        let scrape: ScrapeArgs = serde_json::from_value(serde_json::json!({
            "url": "https://example.org",
            "includeLinks": true,
            "resultText": "full"
        }))
        .expect("parse");
        assert_eq!(scrape.include_links, Some(true));
        for old in [
            "include_markdown",
            "include_images",
            "include_links",
            "include_videos",
        ] {
            let parsed = serde_json::from_value::<ScrapeArgs>(
                serde_json::json!({"url": "https://example.org", old: true}),
            );
            assert!(parsed.is_err(), "{old} was accepted");
        }
        for old in ["resolve_links", "result_text"] {
            let parsed =
                serde_json::from_value::<SearchArgs>(serde_json::json!({"q": "x", old: false}));
            assert!(parsed.is_err(), "{old} was accepted");
        }
    }

    #[test]
    fn a_resolve_body_wraps_each_link_in_an_organic_entry() {
        let args: ResolveArgs = serde_json::from_value(serde_json::json!({
            "links": ["https://www.google.com/goto?url=CAESabc", "https://google.com/goto?url=CAESdef"]
        }))
        .expect("parse");
        let body = args.body().expect("body");
        let organic = body
            .get("organic")
            .and_then(Value::as_array)
            .expect("organic");
        assert_eq!(organic.len(), 2);
        assert_eq!(
            organic[1].get("link").and_then(Value::as_str),
            Some("https://google.com/goto?url=CAESdef")
        );
    }

    #[test]
    fn a_resolve_body_refuses_no_links_a_crowd_or_a_non_http_link() {
        let empty: ResolveArgs =
            serde_json::from_value(serde_json::json!({"links": []})).expect("parse");
        assert_eq!(
            empty.body().expect_err("no links").to_string(),
            "invalid arguments: links is empty"
        );
        let crowd: ResolveArgs = serde_json::from_value(serde_json::json!({
            "links": vec!["https://www.google.com/goto?url=a"; MAX_RESOLVE_LINKS + 1]
        }))
        .expect("parse");
        assert_eq!(
            crowd.body().expect_err("too many links").to_string(),
            format!(
                "invalid arguments: links holds {} items, above the {MAX_RESOLVE_LINKS} limit",
                MAX_RESOLVE_LINKS + 1
            )
        );
        let bad: ResolveArgs =
            serde_json::from_value(serde_json::json!({"links": ["ftp://example.org/a"]}))
                .expect("parse");
        assert_eq!(
            bad.body().expect_err("ftp link").to_string(),
            "invalid arguments: url must start with http:// or https://"
        );
    }

    #[test]
    fn resolve_accepts_only_google_redirect_links() {
        let accepted = [
            "https://www.google.com/goto?url=CAESabc",
            "https://google.com/goto?url=CAESabc",
            "https://WWW.Google.com/goto?url=CAESabc",
        ];
        for link in accepted {
            assert!(google_redirect(link).is_ok(), "{link} was refused");
        }
        let refused = [
            "https://example.org/a",
            "http://www.google.com/goto?url=CAESabc",
            "https://www.google.com/search?q=x",
            "https://www.google.com/goto",
            "https://www.google.com/goto?",
            "https://www.google.com/gotox?url=a",
            "https://www.google.com:8443/goto?url=a",
            "https://evil.google.com/goto?url=a",
            "https://www.google.com.evil.example/goto?url=a",
            "https://user@www.google.com/goto?url=a",
            "https://www.google.co.uk/goto?url=a",
        ];
        for link in refused {
            let args: ResolveArgs =
                serde_json::from_value(serde_json::json!({"links": [link]})).expect("parse");
            assert!(args.body().is_err(), "{link} was accepted");
        }
    }

    #[test]
    fn the_resolve_links_argument_is_read_by_the_caller() {
        let quiet = parse_search_args(serde_json::json!({"q": "apple"}));
        assert_eq!(quiet.resolve_links, None);
        let told = parse_search_args(serde_json::json!({"q": "apple", "resolveLinks": false}));
        assert_eq!(told.resolve_links, Some(false));
        let body = told.body(Endpoint::Search, None).expect("body");
        assert!(body.get("resolveLinks").is_none());
    }

    #[test]
    fn urls_must_be_http_or_https() {
        let args: LensArgs =
            serde_json::from_value(serde_json::json!({"url": "ftp://example.org/a.png"}))
                .expect("parse");
        assert!(args.body().is_err());
        let valid_args: LensArgs =
            serde_json::from_value(serde_json::json!({"url": "https://example.org/a.png"}))
                .expect("parse");
        assert!(valid_args.body().is_ok());
    }

    #[test]
    fn location_queries_carry_the_limit_within_bounds() {
        let within_bounds: LocationsArgs =
            serde_json::from_value(serde_json::json!({"q": "dhaka", "limit": 5})).expect("parse");
        let query = within_bounds.query().expect("query");
        assert_eq!(query.len(), 2);
        assert_eq!(query[1].0, "limit");
        assert_eq!(query[1].1, "5");

        let too_many: LocationsArgs =
            serde_json::from_value(serde_json::json!({"q": "dhaka", "limit": 101})).expect("parse");
        assert!(too_many.query().is_err());
    }

    #[test]
    fn the_usage_tool_parses_the_live_flag() {
        let live: UsageArgs =
            serde_json::from_value(serde_json::json!({"live": true})).expect("parse");
        assert_eq!(live.live, Some(true));
        let default: UsageArgs = serde_json::from_value(serde_json::json!({})).expect("parse");
        assert_eq!(default.live, None);
    }

    #[test]
    fn a_url_is_normalized_before_it_is_sent() {
        let args: ScrapeArgs =
            serde_json::from_value(serde_json::json!({"url": "https://example.org/\tevil"}))
                .expect("parse");
        let body = args.body().expect("body");
        let sent = body.get("url").and_then(Value::as_str).expect("url");
        assert!(!sent.contains('\t'));
        assert_eq!(sent, "https://example.org/evil");
    }

    #[test]
    fn long_urls_are_refused() {
        let long = format!("https://example.org/{}", "a".repeat(3000));
        let args: LensArgs =
            serde_json::from_value(serde_json::json!({"url": long})).expect("parse");
        assert!(args.body().is_err());
    }

    #[test]
    fn batch_rejects_an_empty_query_list_and_accepts_two_queries() {
        let empty: BatchArgs =
            serde_json::from_value(serde_json::json!({"kind": "search", "queries": []}))
                .expect("parse");
        assert_eq!(
            empty.bodies(None).expect_err("no queries").to_string(),
            "invalid arguments: queries is empty"
        );
        let one: BatchArgs = serde_json::from_value(
            serde_json::json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b"}]}),
        )
        .expect("parse");
        assert_eq!(one.bodies(None).expect("bodies").len(), 2);
    }

    #[test]
    fn scrape_defaults_to_markdown_only() {
        let args: ScrapeArgs =
            serde_json::from_value(serde_json::json!({"url": "https://example.org"}))
                .expect("parse");
        let body = args.body().expect("body");
        assert_eq!(
            body.get("includeMarkdown").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            body.get("includeImages").and_then(Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn hl_accepts_three_letter_bases_and_regions() {
        for code in ["zh-cn", "zh-tw", "pt-br", "es-419", "fil", "EN-gb"] {
            let args = parse_search_args(serde_json::json!({"q": "x", "hl": code}));
            let body = args.body(Endpoint::Search, None).expect("body");
            let expected = code.to_ascii_lowercase();
            assert_eq!(
                body.get("hl").and_then(Value::as_str),
                Some(expected.as_str()),
                "hl {code} was refused"
            );
        }
    }

    #[test]
    fn gl_still_takes_only_two_letters() {
        let args = parse_search_args(serde_json::json!({"q": "x", "gl": "zh-cn"}));
        assert!(args.body(Endpoint::Search, None).is_err());
    }

    #[test]
    fn hl_rejects_a_malformed_region() {
        for code in ["en-", "en-usa-extra", "e", "123", "en_US", "fil-"] {
            let args = parse_search_args(serde_json::json!({"q": "x", "hl": code}));
            assert!(
                args.body(Endpoint::Search, None).is_err(),
                "hl {code} was accepted"
            );
        }
    }

    #[test]
    fn batch_queries_reject_per_query_presentation_fields() {
        let with_fields = serde_json::from_value::<BatchArgs>(
            serde_json::json!({"kind": "search", "queries": [{"q": "a", "fields": "full"}]}),
        );
        assert!(with_fields.is_err());
        let with_text = serde_json::from_value::<BatchArgs>(
            serde_json::json!({"kind": "search", "queries": [{"q": "a", "resultText": "full"}]}),
        );
        assert!(with_text.is_err());
    }

    #[test]
    fn a_search_takes_the_configured_freshness_window() {
        let args = parse_search_args(serde_json::json!({"q": "apple"}));
        for endpoint in [Endpoint::Search, Endpoint::Images, Endpoint::Videos] {
            let body = args.body(endpoint, Some(TimeFilter::Year)).expect("body");
            assert_eq!(
                body.get("tbs").and_then(Value::as_str),
                Some("qdr:y"),
                "{} lost the window",
                endpoint.tool_name()
            );
        }
        for endpoint in [Endpoint::News, Endpoint::Places] {
            let body = args.body(endpoint, Some(TimeFilter::Year)).expect("body");
            assert!(
                body.get("tbs").is_none(),
                "{} took a window it does not use",
                endpoint.tool_name()
            );
        }
        let off = args.body(Endpoint::Search, None).expect("body");
        assert!(off.get("tbs").is_none());
    }

    #[test]
    fn a_caller_time_filter_beats_the_configured_one() {
        let asked = parse_search_args(serde_json::json!({"q": "apple", "tbs": "qdr:d"}));
        let body = asked
            .body(Endpoint::Search, Some(TimeFilter::Year))
            .expect("body");
        assert_eq!(body.get("tbs").and_then(Value::as_str), Some("qdr:d"));
    }

    #[test]
    fn the_all_filter_asks_google_for_every_year() {
        let any_time = parse_search_args(serde_json::json!({"q": "apple", "tbs": "all"}));
        let body = any_time
            .body(Endpoint::Search, Some(TimeFilter::Year))
            .expect("body");
        assert!(body.get("tbs").is_none());
    }

    #[test]
    fn batch_queries_still_build_their_body() {
        let args: BatchArgs = serde_json::from_value(
            serde_json::json!({"kind": "search", "queries": [{"q": "a", "num": 5}]}),
        )
        .expect("parse");
        let bodies = args.bodies(None).expect("bodies");
        let num = bodies
            .first()
            .and_then(|body| body.get("num"))
            .and_then(Value::as_u64);
        assert_eq!(num, Some(u64::from(MIN_RESULT_NUM)));
    }

    fn sent_query(raw: Value) -> Result<String> {
        let args = parse_search_args(raw);
        let body = args.body(Endpoint::Search, None)?;
        Ok(body.get("q").and_then(Value::as_str).expect("q").to_owned())
    }

    #[test]
    fn each_query_shaping_argument_compiles_into_its_operator() {
        let cases = [
            (
                json!({"exactPhrases": ["solar panel"]}),
                "rust \"solar panel\"",
            ),
            (json!({"anyWords": ["cheap"]}), "rust cheap"),
            (
                json!({"anyWords": ["cheap", "low cost"]}),
                "rust (cheap OR \"low cost\")",
            ),
            (
                json!({"excludeWords": ["java", "two words"]}),
                "rust -java -\"two words\"",
            ),
            (json!({"sites": ["Docs.RS"]}), "rust site:docs.rs"),
            (
                json!({"sites": ["docs.rs", ".github.com"]}),
                "rust (site:docs.rs OR site:github.com)",
            ),
            (
                json!({"excludeSites": ["pinterest.com"]}),
                "rust -site:pinterest.com",
            ),
            (json!({"filetypes": ["PDF"]}), "rust filetype:pdf"),
            (
                json!({"filetypes": ["pdf", "docx"]}),
                "rust (filetype:pdf OR filetype:docx)",
            ),
            (json!({"titleTerms": ["guide"]}), "rust intitle:guide"),
            (json!({"urlTerms": ["blog"]}), "rust inurl:blog"),
            (
                json!({"publishedAfter": "2026-01-31"}),
                "rust after:2026-01-31",
            ),
            (
                json!({"publishedBefore": "2026-02-28"}),
                "rust before:2026-02-28",
            ),
        ];
        for (extra, expected) in cases {
            let mut raw = extra.as_object().cloned().expect("object");
            raw.insert("q".to_owned(), json!("rust"));
            assert_eq!(
                sent_query(Value::Object(raw)).expect("compiles"),
                expected,
                "{extra}"
            );
        }
        let batch: BatchArgs = serde_json::from_value(json!({
            "kind": "news",
            "queries": [{"q": "rust", "sites": ["blog.rust-lang.org"]}]
        }))
        .expect("parse");
        let bodies = batch.bodies(None).expect("bodies");
        assert_eq!(
            bodies
                .first()
                .and_then(|body| body.get("q"))
                .and_then(Value::as_str),
            Some("rust site:blog.rust-lang.org")
        );
    }

    #[test]
    fn invalid_or_over_long_shaping_is_a_bad_request() {
        let refused = [
            json!({"q": "x", "filetypes": ["exe"]}),
            json!({"q": "x", "sites": ["bad host/path"]}),
            json!({"q": "x", "exactPhrases": ["a \"quoted\" word"]}),
            json!({"q": "x", "anyWords": ["  "]}),
            json!({"q": "x", "titleTerms": ["t".repeat(MAX_TERM_CHARS + 1)]}),
            json!({"q": "x", "publishedAfter": "2026-02-30"}),
            json!({"q": "x", "publishedBefore": "31/01/2026"}),
            json!({"q": "x", "publishedAfter": "2026-05-01", "publishedBefore": "2026-04-01"}),
            json!({"q": "x", "excludeWords": vec!["w"; MAX_QUERY_TERMS + 1]}),
        ];
        for raw in refused {
            let error = sent_query(raw.clone()).expect_err("refused");
            assert_eq!(error.code(), "ownserp.bad_request", "{raw}");
        }
        let base = "q".repeat(MAX_QUERY_CHARS - 10);
        let error = sent_query(json!({"q": base, "sites": ["example.com"]}))
            .expect_err("the compiled query passes the cap");
        assert_eq!(error.code(), "ownserp.bad_request");
        assert!(error.to_string().contains("2048"), "{error}");
        let fits = "q".repeat(MAX_QUERY_CHARS - 20);
        assert!(sent_query(json!({"q": fits, "sites": ["example.com"]})).is_ok());
    }

    #[test]
    fn a_publication_date_replaces_the_default_time_window() {
        let dated = parse_search_args(json!({"q": "x", "publishedAfter": "2025-01-01"}));
        let body = dated
            .body(Endpoint::Search, Some(TimeFilter::Year))
            .expect("body");
        assert!(body.get("tbs").is_none(), "{body}");
        let windowed =
            parse_search_args(json!({"q": "x", "publishedAfter": "2025-01-01", "tbs": "qdr:m"}));
        let body = windowed
            .body(Endpoint::Search, Some(TimeFilter::Year))
            .expect("body");
        assert_eq!(body.get("tbs").and_then(Value::as_str), Some("qdr:m"));
    }

    #[test]
    fn a_raised_result_count_is_named_as_an_input_adjustment() {
        let asked = parse_search_args(json!({"q": "x", "num": 5}));
        let notes = asked.adjustments();
        let raised = notes.first().expect("num 5 was raised");
        assert_eq!(raised.code, "input_adjusted");
        assert!(raised.message.contains("num 5"), "{raised:?}");
        assert!(raised.message.contains("10"), "{raised:?}");
        assert!(raised.next_step.contains("num 10"), "{raised:?}");
        for num in [10, 50] {
            let plain = parse_search_args(json!({"q": "x", "num": num}));
            assert!(plain.adjustments().is_empty());
        }
        assert!(
            parse_search_args(json!({"q": "x"}))
                .adjustments()
                .is_empty()
        );
    }

    #[test]
    fn a_scrape_window_is_bounded_and_kept_out_of_the_body() {
        let args: ScrapeArgs = serde_json::from_value(
            json!({"url": "https://example.org", "maxChars": 500, "offset": 1000}),
        )
        .expect("parse");
        assert_eq!(
            args.window().expect("window"),
            PageWindow {
                offset: Some(1000),
                max_chars: Some(500)
            }
        );
        let body = args.body().expect("body");
        assert!(body.get("maxChars").is_none() && body.get("offset").is_none());
        for raw in [
            json!({"url": "https://example.org", "maxChars": 0}),
            json!({"url": "https://example.org", "maxChars": MAX_SCRAPE_CHARS + 1}),
            json!({"url": "https://example.org", "offset": MAX_PAGE_OFFSET + 1}),
        ] {
            let args: ScrapeArgs = serde_json::from_value(raw.clone()).expect("parse");
            assert!(args.window().is_err(), "{raw}");
        }
    }

    #[test]
    fn urls_with_embedded_credentials_are_refused() {
        for url in [
            "https://user:secret@example.org/x",
            "https://user@example.org/x",
        ] {
            let args: ScrapeArgs =
                serde_json::from_value(serde_json::json!({"url": url})).expect("parse");
            assert!(args.body().is_err(), "accepted {url}");
        }
        let clean: ScrapeArgs =
            serde_json::from_value(serde_json::json!({"url": "https://example.org/x"}))
                .expect("parse");
        assert!(clean.body().is_ok());
    }
}
