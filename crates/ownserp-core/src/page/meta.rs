use std::collections::BTreeMap;

use serde_json::Value;
use url::Url;

use super::linked_data::Ranked;
use super::markdown::front_matter_tags;
use crate::response::PageMetadata;
use crate::text::clean;
use crate::urls::{LinkTarget, link_target};
use crate::utc::iso_day;

const MAX_META_CHARS: usize = 512;
const MAX_LIST: usize = 32;
const MAX_TAGS: usize = 256;
const TITLE_KEYS: [&str; 3] = ["title", "og:title", "twitter:title"];
const DESCRIPTION_KEYS: [&str; 4] = [
    "description",
    "og:description",
    "twitter:description",
    "dc.description",
];
const CANONICAL_KEYS: [&str; 3] = ["canonical", "og:url", "twitter:url"];
const LANGUAGE_KEYS: [&str; 5] = [
    "language",
    "lang",
    "content-language",
    "dc.language",
    "og:locale",
];
const PUBLISHED_KEYS: [&str; 20] = [
    "article:published_time",
    "date",
    "datepublished",
    "og:published_time",
    "article:published",
    "parsely-pub-date",
    "sailthru.date",
    "citation_publication_date",
    "citation_online_date",
    "citation_date",
    "dc.date.issued",
    "dc.date",
    "dcterms.issued",
    "dcterms.created",
    "pubdate",
    "publishdate",
    "publish_date",
    "publish-date",
    "published_time",
    "publisheddate",
];
const MODIFIED_KEYS: [&str; 6] = [
    "article:modified_time",
    "og:updated_time",
    "last-modified",
    "date.modified",
    "dcterms.modified",
    "datemodified",
];
const AUTHOR_KEYS: [&str; 4] = ["author", "article:author", "dc.creator", "citation_author"];
const SITE_KEYS: [&str; 2] = ["og:site_name", "application-name"];
const IMAGE_KEYS: [&str; 5] = [
    "og:image",
    "og:image:secure_url",
    "og:image:url",
    "twitter:image",
    "twitter:image:src",
];
const TYPE_KEYS: [&str; 1] = ["og:type"];
const ROBOTS_KEYS: [&str; 1] = ["robots"];
const KEYWORD_KEYS: [&str; 1] = ["keywords"];

struct Tags(Vec<(String, Vec<String>)>);

impl Tags {
    fn new(raw: &Value) -> Self {
        let mut tags: Vec<(String, Vec<String>)> = raw
            .get("metadata")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .map(|(key, value)| (key.trim().to_ascii_lowercase(), strings(value)))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(markdown) = raw.get("markdown").and_then(Value::as_str) {
            tags.extend(
                front_matter_tags(markdown)
                    .into_iter()
                    .map(|(key, value)| (key, vec![value])),
            );
        }
        Self(tags)
    }

    fn values(&self, keys: &[&str]) -> Vec<String> {
        keys.iter()
            .flat_map(|wanted| {
                self.0
                    .iter()
                    .filter(move |(key, _)| key == wanted)
                    .flat_map(|(_, values)| values.iter().cloned())
            })
            .filter_map(|text| fact(&text))
            .collect()
    }

    fn first(&self, keys: &[&str]) -> Option<String> {
        self.values(keys).into_iter().next()
    }
}

fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::String(text) => vec![text.clone()],
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn fact(text: &str) -> Option<String> {
    let cleaned = clean(text, MAX_META_CHARS);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn web_address(text: &str, page: Option<&Url>) -> Option<String> {
    match link_target(text, page) {
        LinkTarget::Web(address) => Some(address),
        LinkTarget::Other | LinkTarget::Blocked => None,
    }
}

fn dated(candidates: Vec<String>) -> Option<String> {
    let mut with_digits = candidates
        .into_iter()
        .filter(|text| text.chars().any(|character| character.is_ascii_digit()));
    let first = with_digits.next()?;
    if iso_day(&first).is_some() {
        return Some(first);
    }
    with_digits
        .find(|text| iso_day(text).is_some())
        .or(Some(first))
}

fn listed(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for name in names {
        let name = name.trim().to_owned();
        if name.is_empty()
            || name.starts_with("http")
            || kept.iter().any(|seen| seen.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        kept.push(name);
        if kept.len() == MAX_LIST {
            break;
        }
    }
    kept
}

fn split_commas(values: Vec<String>) -> Vec<String> {
    values
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::to_owned)
        .collect()
}

fn all_tags(tags: &Tags) -> Option<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for (key, value) in &tags.0 {
        let joined = value.join(", ");
        if let (Some(key), Some(value)) = (fact(key), fact(&joined)) {
            map.entry(key).or_insert(value);
        }
        if map.len() == MAX_TAGS {
            break;
        }
    }
    (!map.is_empty()).then_some(map)
}

pub(crate) fn title(raw: &Value, markdown: Option<&str>) -> Option<String> {
    Tags::new(raw)
        .first(&TITLE_KEYS)
        .or_else(|| raw.get("title").and_then(Value::as_str).and_then(fact))
        .or_else(|| {
            markdown?
                .lines()
                .find_map(|line| fact(line.strip_prefix("# ")?))
        })
}

pub(crate) fn metadata(
    raw: &Value,
    page: Option<&Url>,
    should_add_tags: bool,
) -> Option<PageMetadata> {
    let tags = Tags::new(raw);
    let ranked = Ranked::new(raw.get("jsonld"));
    let mut published = tags.values(&PUBLISHED_KEYS);
    published.extend(ranked.texts("datePublished"));
    let mut modified = tags.values(&MODIFIED_KEYS);
    modified.extend(ranked.texts("dateModified"));
    let mut authors = ranked.names("author");
    authors.extend(split_commas(tags.values(&AUTHOR_KEYS)));
    let keywords = split_commas(tags.values(&KEYWORD_KEYS));
    let keywords = if keywords.is_empty() {
        ranked.words("keywords")
    } else {
        keywords
    };
    let found = PageMetadata {
        description: tags
            .first(&DESCRIPTION_KEYS)
            .or_else(|| ranked.texts("description").into_iter().next()),
        canonical: tags
            .values(&CANONICAL_KEYS)
            .iter()
            .find_map(|address| web_address(address, page)),
        language: tags
            .first(&LANGUAGE_KEYS)
            .or_else(|| ranked.texts("inLanguage").into_iter().next()),
        published: dated(published),
        modified: dated(modified),
        authors: listed(authors),
        site_name: tags
            .first(&SITE_KEYS)
            .or_else(|| ranked.names("publisher").into_iter().next()),
        keywords: listed(keywords.iter().filter_map(|word| fact(word))),
        image: tags
            .values(&IMAGE_KEYS)
            .into_iter()
            .chain(ranked.link("image"))
            .find_map(|address| web_address(&address, page)),
        kind: tags.first(&TYPE_KEYS).or_else(|| ranked.primary_type()),
        robots: tags.first(&ROBOTS_KEYS),
        tags: if should_add_tags {
            all_tags(&tags)
        } else {
            None
        },
    };
    (found != PageMetadata::default()).then_some(found)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn page_facts_follow_the_meta_tags_then_the_ranked_json_ld() {
        let raw = json!({
            "metadata": {
                "Title": "Meta title",
                "og:description": "From Open Graph",
                "Description": "From the description tag",
                "og:url": "/guide?utm_source=feed",
                "og:locale": "en_US",
                "date": "Posted 3 days ago",
                "article:published_time": "2026-01-02T03:04:05Z",
                "article:modified_time": ["2026-02-01"],
                "author": "Jane Doe, https://example.com/jane, Omar Khan",
                "og:site_name": "Example",
                "keywords": "rust, Rust, async",
                "og:image": "/cover.png",
                "og:type": "article",
                "robots": "index, follow",
                "viewport": "width=device-width"
            },
            "jsonld": {"@type": "Article", "author": {"name": "Lee Wong"}, "datePublished": "2025-12-30"}
        });
        let page = Url::parse("https://example.com/docs/").ok();
        let facts = metadata(&raw, page.as_ref(), false).expect("facts");
        assert_eq!(
            facts,
            PageMetadata {
                description: Some("From the description tag".to_owned()),
                canonical: Some("https://example.com/guide".to_owned()),
                language: Some("en_US".to_owned()),
                published: Some("2026-01-02T03:04:05Z".to_owned()),
                modified: Some("2026-02-01".to_owned()),
                authors: vec![
                    "Lee Wong".to_owned(),
                    "Jane Doe".to_owned(),
                    "Omar Khan".to_owned()
                ],
                site_name: Some("Example".to_owned()),
                keywords: vec!["rust".to_owned(), "async".to_owned()],
                image: Some("https://example.com/cover.png".to_owned()),
                kind: Some("article".to_owned()),
                robots: Some("index, follow".to_owned()),
                tags: None,
            }
        );
        let full = metadata(&raw, page.as_ref(), true).expect("facts");
        let tags = full.tags.expect("tags");
        assert_eq!(
            tags.get("viewport").map(String::as_str),
            Some("width=device-width")
        );
        assert_eq!(
            tags.get("article:modified_time").map(String::as_str),
            Some("2026-02-01")
        );
        assert_eq!(title(&raw, None).as_deref(), Some("Meta title"));
    }

    #[test]
    fn json_ld_fills_what_the_meta_tags_leave_out() {
        let raw = json!({
            "jsonld": {"@graph": [
                {"@type": "NewsArticle", "datePublished": "March 3, 2026", "dateModified": "2026-03-04",
                 "description": "From JSON-LD", "inLanguage": "bn", "publisher": {"name": "Daily"},
                 "keywords": ["one", "two"], "image": "https://example.com/n.png"}
            ]},
            "metadata": {"date": "yesterday"}
        });
        let facts = metadata(&raw, None, false).expect("facts");
        assert_eq!(facts.published.as_deref(), Some("March 3, 2026"));
        assert_eq!(facts.modified.as_deref(), Some("2026-03-04"));
        assert_eq!(facts.description.as_deref(), Some("From JSON-LD"));
        assert_eq!(facts.language.as_deref(), Some("bn"));
        assert_eq!(facts.site_name.as_deref(), Some("Daily"));
        assert_eq!(facts.keywords, ["one", "two"]);
        assert_eq!(facts.image.as_deref(), Some("https://example.com/n.png"));
        assert_eq!(facts.kind.as_deref(), Some("NewsArticle"));
        assert!(metadata(&json!({"markdown": "x"}), None, true).is_none());
    }

    #[test]
    fn a_title_falls_back_to_serper_then_the_first_heading() {
        assert_eq!(
            title(&json!({"title": "Flat"}), Some("# Heading")).as_deref(),
            Some("Flat")
        );
        assert_eq!(
            title(&json!({}), Some("intro\n# First heading\n# Second")).as_deref(),
            Some("First heading")
        );
        assert_eq!(title(&json!({}), Some("## only a subheading")), None);
    }

    #[test]
    fn front_matter_tags_in_the_markdown_count_after_serpers_own_tags() {
        let raw = json!({
            "metadata": {"title": "From Serper"},
            "markdown": "---\nmeta-description: From the front matter\ntitle: From front matter\nmeta-og:site_name: Book\n---\n# Heading"
        });
        let facts = metadata(&raw, None, true).expect("facts");
        assert_eq!(facts.description.as_deref(), Some("From the front matter"));
        assert_eq!(facts.site_name.as_deref(), Some("Book"));
        assert_eq!(
            facts
                .tags
                .and_then(|tags| tags.get("title").cloned())
                .as_deref(),
            Some("From Serper")
        );
        assert_eq!(title(&raw, None).as_deref(), Some("From Serper"));
    }
}
