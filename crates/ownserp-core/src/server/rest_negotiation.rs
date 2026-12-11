use axum::http::header::ACCEPT;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;

use super::rest_problem::refused_request;

pub(super) const MARKDOWN_CONTENT_TYPE: &str = "text/markdown; charset=utf-8";
const PLAIN_CONTENT_TYPE: &str = "text/plain; charset=utf-8";
const FULL_QUALITY: u16 = 1000;
const ACCEPT_REMEDY: &str = "Send Accept: application/json for the structured result, or text/markdown or text/plain for its text summary; leave Accept out to get JSON.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Representation {
    Json,
    Markdown,
    Plain,
}

impl Representation {
    const PREFERENCE: [Self; 3] = [Self::Json, Self::Markdown, Self::Plain];

    const fn media_type(self) -> (&'static str, &'static str) {
        match self {
            Self::Json => ("application", "json"),
            Self::Markdown => ("text", "markdown"),
            Self::Plain => ("text", "plain"),
        }
    }

    pub(super) const fn text_content_type(self) -> Option<&'static str> {
        match self {
            Self::Json => None,
            Self::Markdown => Some(MARKDOWN_CONTENT_TYPE),
            Self::Plain => Some(PLAIN_CONTENT_TYPE),
        }
    }
}

#[derive(Debug)]
struct MediaRange {
    kind: String,
    subtype: String,
    quality: u16,
}

pub(super) fn negotiate(headers: &HeaderMap) -> Option<Representation> {
    let ranges: Vec<MediaRange> = headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(media_range)
        .collect();
    if ranges.is_empty() {
        return Some(Representation::Json);
    }
    let mut best: Option<(Representation, u16, u8)> = None;
    for candidate in Representation::PREFERENCE {
        let Some((quality, specificity)) = acceptance(&ranges, candidate) else {
            continue;
        };
        let better =
            best.is_none_or(|(_, top, precision)| (quality, specificity) > (top, precision));
        if quality > 0 && better {
            best = Some((candidate, quality, specificity));
        }
    }
    best.map(|(chosen, _, _)| chosen)
}

fn acceptance(ranges: &[MediaRange], candidate: Representation) -> Option<(u16, u8)> {
    let (kind, subtype) = candidate.media_type();
    ranges
        .iter()
        .filter_map(|range| {
            let specificity = match (range.kind.as_str(), range.subtype.as_str()) {
                ("*", "*") => 0,
                (found, "*") if found == kind => 1,
                (found, named) if found == kind && named == subtype => 2,
                _ => return None,
            };
            Some((specificity, range.quality))
        })
        .max_by_key(|(specificity, _)| *specificity)
        .map(|(specificity, quality)| (quality, specificity))
}

fn media_range(text: &str) -> Option<MediaRange> {
    let mut pieces = text.split(';');
    let media = pieces.next()?.trim().to_ascii_lowercase();
    let (kind, subtype) = media.split_once('/')?;
    if kind.is_empty() || subtype.is_empty() {
        return None;
    }
    let mut quality = FULL_QUALITY;
    for parameter in pieces {
        if let Some((name, value)) = parameter.split_once('=')
            && name.trim().eq_ignore_ascii_case("q")
        {
            quality = quality_thousandths(value.trim())?;
        }
    }
    Some(MediaRange {
        kind: kind.to_owned(),
        subtype: subtype.to_owned(),
        quality,
    })
}

fn quality_thousandths(text: &str) -> Option<u16> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let thousandths: u16 = format!("{fraction:0<3}").parse().ok()?;
    match whole {
        "0" => Some(thousandths),
        "1" if thousandths == 0 => Some(FULL_QUALITY),
        _ => None,
    }
}

pub(super) fn not_acceptable(instance: Option<&str>) -> Response {
    refused_request(
        StatusCode::NOT_ACCEPTABLE,
        "the Accept header names no media type this route can send".to_owned(),
        ACCEPT_REMEDY,
        instance,
    )
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn negotiation_follows_quality_and_precision() {
        let pick = |accept: Option<&str>| {
            let mut headers = HeaderMap::new();
            if let Some(accept) = accept {
                headers.insert(ACCEPT, HeaderValue::from_str(accept).expect("header"));
            }
            negotiate(&headers)
        };
        assert_eq!(pick(None), Some(Representation::Json));
        assert_eq!(pick(Some("*/*")), Some(Representation::Json));
        assert_eq!(
            pick(Some("application/json, text/event-stream")),
            Some(Representation::Json)
        );
        assert_eq!(pick(Some("text/plain")), Some(Representation::Plain));
        assert_eq!(pick(Some("text/*")), Some(Representation::Markdown));
        assert_eq!(pick(Some("text/plain, */*")), Some(Representation::Plain));
        assert_eq!(
            pick(Some("text/markdown;q=0.4, application/json;q=0.9")),
            Some(Representation::Json)
        );
        assert_eq!(
            pick(Some("text/markdown, application/json;q=0.9")),
            Some(Representation::Markdown)
        );
        assert_eq!(pick(Some("image/png")), None);
        assert_eq!(pick(Some("text/plain;q=0")), None);
        assert_eq!(quality_thousandths("0.25"), Some(250));
        assert_eq!(quality_thousandths("1.000"), Some(1000));
        assert_eq!(quality_thousandths("1.5"), None);
        assert_eq!(quality_thousandths("0.1234"), None);
    }
}
