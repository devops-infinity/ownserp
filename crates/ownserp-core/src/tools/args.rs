use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Url;

use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::types::{MapViewport, Preset, TextMode, TimeFilter};

pub(crate) const MAX_BATCH_QUERIES: usize = 100;
pub(crate) const MAX_RESOLVE_LINKS: usize = 100;
pub(crate) const DEFAULT_RESULT_COUNT: u8 = 10;
pub(crate) const MAX_QUERY_CHARS: usize = 2048;
pub(crate) const MAX_URL_CHARS: usize = 2048;
pub(crate) const MAX_RESULT_NUM: u8 = 100;
pub(crate) const MIN_RESULT_NUM: u8 = 10;
pub(crate) const MAX_IDENTIFIER_CHARS: usize = 512;
const DEFAULT_COUNTRY: &str = "us";
const DEFAULT_LANGUAGE: &str = "en";

const QUERY: &str = "Search query, 1 to 2048 characters.";
const COUNTRY: &str = "Two-letter country code the results come from; us when not set.";
const LANGUAGE: &str = "Language code for the results, such as fil or pt-br; en when not set.";
const RESULT_COUNT: &str = "Number of results to ask for, 1 to 100; a count below 10 is raised to 10 because the price is the same; web search defaults to 10.";
const PAGE: &str = "Result page to return, starting at 1.";
const TIME_WINDOW: &str = "Time window for the results; all lifts the server's default window.";
const AUTOCORRECT: &str = "Set false to stop Google from correcting the query's spelling.";
const RESOLVE_LINKS: &str =
    "Set false to keep Google redirect links as sent; the server setting decides by default.";
const LOCATION: &str =
    "Location name from the locations tool, such as Dhaka, Bangladesh; up to 256 characters.";
const VIEWPORT: &str =
    "Map viewport as @latitude,longitude,zoomz with zoom 1 to 21, such as @40.75,-73.98,14z.";
const FIELDS: &str = "How much of each result to return: minimal, standard (the default), or full.";
const RESULT_TEXT: &str =
    "Text part of the answer: summary, a one-line default, or full, the whole JSON.";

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

presented_args!(SearchArgs, ReviewsArgs, LensArgs, ScrapeArgs, BatchArgs);

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SearchArgs {
    #[schemars(description = QUERY, length(min = 1, max = MAX_QUERY_CHARS))]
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
    #[schemars(description = LOCATION, length(min = 1, max = 256))]
    pub(crate) location: Option<String>,
    #[serde(default)]
    #[schemars(description = VIEWPORT)]
    pub(crate) ll: Option<MapViewport>,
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
        };
        search_body(&fields, endpoint, default_freshness)
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct AutocompleteArgs {
    #[schemars(description = QUERY, length(min = 1, max = MAX_QUERY_CHARS))]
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
}

fn search_body(
    fields: &QueryFields<'_>,
    endpoint: Endpoint,
    default_freshness: Option<TimeFilter>,
) -> Result<Value> {
    let mut body = Map::new();
    body.insert("q".to_owned(), Value::String(validate_query(fields.q)?));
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
        None if endpoint.accepts_freshness() => default_freshness,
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
        length(min = 1, max = MAX_IDENTIFIER_CHARS)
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
            identifier,
        )?;
        insert_text(&mut body, "sortBy", self.sort_by.as_ref(), identifier)?;
        insert_text(&mut body, "topicId", self.topic_id.as_ref(), identifier)?;
        if let Some(num) = self.num {
            body.insert("num".to_owned(), json!(within_hundred(num, "num")?));
        }
        Ok(Value::Object(body))
    }
}

fn identifier(raw: &str, field: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_IDENTIFIER_CHARS {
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
    #[schemars(description = FIELDS)]
    pub(crate) fields: Option<Preset>,
    #[serde(default)]
    #[schemars(description = RESULT_TEXT)]
    pub(crate) result_text: Option<TextMode>,
}

impl ScrapeArgs {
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
    #[schemars(description = QUERY, length(min = 1, max = MAX_QUERY_CHARS))]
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
    #[schemars(description = LOCATION, length(min = 1, max = 256))]
    pub(crate) location: Option<String>,
    #[serde(default)]
    #[schemars(description = VIEWPORT)]
    pub(crate) ll: Option<MapViewport>,
}

impl BatchQueryArgs {
    fn body(&self, endpoint: Endpoint, default_freshness: Option<TimeFilter>) -> Result<Value> {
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
        };
        search_body(&fields, endpoint, default_freshness)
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
