use serde_json::{Map, Value, json};

use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::tools::args::{
    ALLOWED_FILETYPES, DEFAULT_RESULT_COUNT, MAX_QUERY_CHARS, MAX_QUERY_TERMS, MAX_RESULT_NUM,
    MAX_TERM_CHARS, MIN_RESULT_NUM, QUERY_SHAPING_ARGUMENTS,
};
use crate::types::{MapViewport, TimeFilter};

const MAX_HOST_CHARS: usize = 253;
const DEFAULT_COUNTRY: &str = "us";
const DEFAULT_LANGUAGE: &str = "en";

pub(crate) struct QueryFields<'a> {
    pub(crate) q: &'a str,
    pub(crate) gl: Option<&'a String>,
    pub(crate) hl: Option<&'a String>,
    pub(crate) num: Option<u8>,
    pub(crate) page: Option<u32>,
    pub(crate) tbs: Option<TimeFilter>,
    pub(crate) autocorrect: Option<bool>,
    pub(crate) location: Option<&'a String>,
    pub(crate) ll: Option<&'a MapViewport>,
    pub(crate) shaping: QueryShaping<'a>,
}

#[derive(Debug)]
pub(crate) struct QueryShaping<'a> {
    pub(crate) exact_phrases: &'a [String],
    pub(crate) any_words: &'a [String],
    pub(crate) exclude_words: &'a [String],
    pub(crate) sites: &'a [String],
    pub(crate) exclude_sites: &'a [String],
    pub(crate) filetypes: &'a [String],
    pub(crate) title_terms: &'a [String],
    pub(crate) url_terms: &'a [String],
    pub(crate) published_after: Option<&'a str>,
    pub(crate) published_before: Option<&'a str>,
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
    for (name, list) in QUERY_SHAPING_ARGUMENTS.iter().zip(shaping.lists()) {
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
    operands.extend(either_of(
        &in_one_order(shaping.sites, |site| query_host(site, "sites"))?,
        |host| Ok(format!("site:{host}")),
    )?);
    for host in in_one_order(shaping.exclude_sites, |site| {
        query_host(site, "excludeSites")
    })? {
        operands.push(format!("-site:{host}"));
    }
    operands.extend(either_of(
        &in_one_order(shaping.filetypes, query_filetype)?,
        |filetype| Ok(format!("filetype:{filetype}")),
    )?);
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

/// Hosts or file types in another order are the same search, so they get the same words and one cached answer.
fn in_one_order(items: &[String], valid: impl Fn(&str) -> Result<String>) -> Result<Vec<String>> {
    let mut valid_items = items
        .iter()
        .map(|item| valid(item))
        .collect::<Result<Vec<_>>>()?;
    valid_items.sort_unstable();
    valid_items.dedup();
    Ok(valid_items)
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
    let is_valid = !host.is_empty()
        && host.len() <= MAX_HOST_CHARS
        && host
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '.'));
    if !is_valid {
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

pub(crate) fn search_body(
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
        // Page 1 is what comes without it, and the cache keeps one answer for both.
        if page > 1 {
            body.insert("page".to_owned(), json!(page));
        }
    }
    let tbs = match fields.tbs {
        _ if endpoint == Endpoint::Autocomplete => None,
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
pub(crate) fn insert_region(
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

fn result_count(value: u8) -> Result<u8> {
    within_hundred(value, "num").map(|count| count.max(MIN_RESULT_NUM))
}

pub(crate) fn within_hundred(value: u8, field: &str) -> Result<u8> {
    if (1..=MAX_RESULT_NUM).contains(&value) {
        Ok(value)
    } else {
        Err(Error::InvalidArgs(format!(
            "{field} {value} is outside 1..{MAX_RESULT_NUM}"
        )))
    }
}

pub(crate) fn validate_query(raw: &str) -> Result<String> {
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
    let is_base_valid = (2..=3).contains(&base.chars().count())
        && base
            .chars()
            .all(|character| character.is_ascii_alphabetic());
    let is_region_valid = match region {
        None => true,
        Some(region) => {
            (2..=3).contains(&region.chars().count())
                && region
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric())
        }
    };
    let is_valid = is_base_valid && is_region_valid && parts.next().is_none();
    if !is_valid {
        let shown: String = raw.chars().take(16).collect();
        return Err(Error::InvalidArgs(format!(
            "{field} takes a two or three letter code with an optional region, got: {shown}"
        )));
    }
    Ok(trimmed.to_ascii_lowercase())
}
