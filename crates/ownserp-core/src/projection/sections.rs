use std::collections::HashSet;

use serde_json::Value;

use super::fields::{
    array, full_only, integer_field, multiline_text_field, object, sanitized_non_null,
    sanitized_object, text_array, text_field, text_or_object_array, tiered_text,
};
use super::items::shape_items;
use super::{MAX_SCRAPE_CHARS, STANDARD_RELATED};
use crate::page;
use crate::response::{AnswerBox, KnowledgeGraph, OutlineEntry, PageMetadata, PeopleAlsoAsk};
use crate::text::cap;
use crate::types::Preset;
use crate::urls::{LinkTarget, link_target};
use url::Url;

#[derive(Debug, Default)]
pub(crate) struct SearchSections {
    pub(crate) knowledge_graph: Option<KnowledgeGraph>,
    pub(crate) answer_box: Option<AnswerBox>,
    pub(crate) people_also_ask: Option<Vec<PeopleAlsoAsk>>,
    pub(crate) related_searches: Option<Vec<String>>,
    pub(crate) search_parameters: Option<Value>,
    pub(crate) truncated: bool,
}

pub(crate) fn search_sections(raw: &Value, preset: Preset) -> SearchSections {
    if preset == Preset::Minimal {
        return SearchSections::default();
    }
    let knowledge_graph = knowledge_graph(raw, preset);
    let answer_box = answer_box(raw, preset);
    let (people_also_ask, asked_cut) = people_also_ask(raw, preset);
    let (related_searches, related_cut) = related_searches(raw, preset);
    let truncated = asked_cut
        || related_cut
        || knowledge_graph
            .as_ref()
            .is_some_and(|graph| graph.truncated.is_some())
        || answer_box
            .as_ref()
            .is_some_and(|answer| answer.truncated.is_some());
    SearchSections {
        knowledge_graph,
        answer_box,
        people_also_ask,
        related_searches,
        search_parameters: full_only(preset, || sanitized_non_null(raw, "searchParameters")),
        truncated,
    }
}

fn limited(entries: &[Value], preset: Preset) -> (&[Value], bool) {
    let limit = match preset {
        Preset::Standard => STANDARD_RELATED,
        _ => entries.len(),
    };
    (
        entries.get(..limit).unwrap_or(entries),
        entries.len() > limit,
    )
}

fn knowledge_graph(raw: &Value, preset: Preset) -> Option<KnowledgeGraph> {
    object(raw, "knowledgeGraph").map(|value| {
        let (description, cut) = tiered_text(value, "description", preset);
        KnowledgeGraph {
            title: text_field(value, "title"),
            kind: text_field(value, "type"),
            website: text_field(value, "website"),
            image_url: text_field(value, "imageUrl"),
            description,
            description_source: text_field(value, "descriptionSource"),
            description_link: text_field(value, "descriptionLink"),
            attributes: full_only(preset, || sanitized_object(value, "attributes")),
            truncated: cut.then_some(true),
        }
    })
}

fn answer_box(raw: &Value, preset: Preset) -> Option<AnswerBox> {
    object(raw, "answerBox").map(|value| {
        let (answer, answer_cut) = tiered_text(value, "answer", preset);
        let (snippet, snippet_cut) = tiered_text(value, "snippet", preset);
        AnswerBox {
            title: text_field(value, "title"),
            answer,
            snippet,
            link: text_field(value, "link"),
            list: text_array(value, "list"),
            truncated: (answer_cut || snippet_cut).then_some(true),
        }
    })
}

fn people_also_ask(raw: &Value, preset: Preset) -> (Option<Vec<PeopleAlsoAsk>>, bool) {
    let entries = array(raw, "peopleAlsoAsk");
    if entries.is_empty() {
        return (None, false);
    }
    let (kept, dropped) = limited(entries, preset);
    let (items, cut) = shape_items(kept, |value| {
        let (snippet, cut) = tiered_text(value, "snippet", preset);
        let item = PeopleAlsoAsk {
            question: text_field(value, "question"),
            snippet,
            title: text_field(value, "title"),
            link: text_field(value, "link"),
            truncated: cut.then_some(true),
        };
        (item, cut)
    });
    (Some(items), cut || dropped)
}

fn related_searches(raw: &Value, preset: Preset) -> (Option<Vec<String>>, bool) {
    let (kept, dropped) = limited(array(raw, "relatedSearches"), preset);
    let values: Vec<String> = kept
        .iter()
        .filter_map(|value| text_field(value, "query"))
        .collect();
    let values = if values.is_empty() {
        None
    } else {
        Some(values)
    };
    (values, dropped)
}

#[derive(Debug)]
pub(crate) struct ScrapeContent {
    pub(crate) markdown: Option<String>,
    pub(crate) text: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) credits: Option<u32>,
    pub(crate) images: Option<Vec<String>>,
    pub(crate) links: Option<Vec<String>>,
    pub(crate) videos: Option<Vec<Value>>,
    pub(crate) next_offset: Option<usize>,
    pub(crate) outline: Option<Vec<OutlineEntry>>,
    pub(crate) metadata: Option<PageMetadata>,
    pub(crate) structured_data: Option<Vec<Value>>,
    pub(crate) page_data_added: bool,
    pub(crate) truncated: bool,
    pub(crate) hidden_chars: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PageWindow {
    pub(crate) offset: Option<usize>,
    pub(crate) max_chars: Option<usize>,
}

impl PageWindow {
    const fn is_set(self) -> bool {
        self.offset.is_some() || self.max_chars.is_some()
    }

    const fn starts_the_page(self) -> bool {
        matches!(self.offset, None | Some(0))
    }

    fn cut(self, text: &str) -> (String, Option<usize>) {
        let start = self.offset.unwrap_or(0);
        let limit = self.max_chars.unwrap_or(MAX_SCRAPE_CHARS);
        let mut rest = text.chars().skip(start);
        let kept: String = rest.by_ref().take(limit).collect();
        let next = rest.next().is_some().then(|| start.saturating_add(limit));
        (kept, next)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ScrapeLists {
    pub(crate) images: bool,
    pub(crate) links: bool,
    pub(crate) videos: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ScrapeRequest<'a> {
    pub(crate) preset: Preset,
    pub(crate) asked: ScrapeLists,
    pub(crate) window: PageWindow,
    pub(crate) page: Option<&'a Url>,
}

#[cfg(test)]
pub(crate) fn scrape_content(raw: &Value, preset: Preset, asked: ScrapeLists) -> ScrapeContent {
    scrape_window(
        raw,
        ScrapeRequest {
            preset,
            asked,
            ..ScrapeRequest::default()
        },
    )
}

struct PageTexts {
    markdown: Option<String>,
    text: Option<String>,
    page_data_added: bool,
}

fn page_texts(raw: &Value, request: ScrapeRequest<'_>, structured: &[Value]) -> PageTexts {
    let should_keep_images = request.asked.images || request.preset == Preset::Full;
    let mut markdown = multiline_text_field(raw, "markdown")
        .map(|markdown| page::tidy(&markdown, request.page, should_keep_images))
        .filter(|markdown| !markdown.is_empty());
    let mut text = if request.preset == Preset::Minimal && markdown.is_some() {
        None
    } else {
        multiline_text_field(raw, "text")
    };
    let primary = markdown.as_mut().or(text.as_mut());
    let added = match primary {
        Some(content) => page::with_page_data(content, structured).map(|added| *content = added),
        None => page::with_page_data("", structured).map(|added| markdown = Some(added)),
    };
    PageTexts {
        markdown,
        text,
        page_data_added: added.is_some(),
    }
}

fn web_links(raw: &Value, key: &str, page: Option<&Url>) -> Option<Vec<String>> {
    let mut kept: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for link in text_array(raw, key)? {
        if let LinkTarget::Web(address) = link_target(&link, page)
            && seen.insert(address.clone())
        {
            kept.push(address);
        }
    }
    (!kept.is_empty()).then_some(kept)
}

fn web_videos(raw: &Value, page: Option<&Url>) -> Option<Vec<Value>> {
    let mut videos = text_or_object_array(raw, "videos")?;
    videos.retain_mut(|video| match video {
        Value::Object(map) => {
            map.retain(|key, value| {
                !(page::is_link_key(key) && page::is_blocked_link(value, page))
            });
            !map.is_empty()
        }
        other => !page::is_blocked_link(other, page),
    });
    (!videos.is_empty()).then_some(videos)
}

pub(crate) fn scrape_window(raw: &Value, request: ScrapeRequest<'_>) -> ScrapeContent {
    let ScrapeRequest {
        preset,
        asked,
        window,
        page,
    } = request;
    let structured = page::structured_data(raw);
    let texts = page_texts(raw, request, &structured);
    let outline = texts
        .markdown
        .as_deref()
        .filter(|_| preset != Preset::Minimal && window.starts_the_page())
        .map(page::outline)
        .filter(|entries| !entries.is_empty());
    let title = page::title(raw, texts.markdown.as_deref());
    let mut truncated = false;
    let mut next_offset = None;
    let mut fit = |content: Option<String>| -> Option<String> {
        let content = content?;
        if window.is_set() {
            let (kept, next) = window.cut(&content);
            next_offset = next_offset.max(next);
            return Some(kept);
        }
        let (capped, cut) = cap(&content, MAX_SCRAPE_CHARS);
        truncated |= cut;
        Some(capped)
    };
    let markdown = fit(texts.markdown);
    let text = fit(texts.text);
    let text = if text == markdown { None } else { text };
    let hidden_chars = ["markdown", "text"]
        .into_iter()
        .filter_map(|key| raw.get(key).and_then(Value::as_str))
        .map(crate::text::hidden_char_count)
        .max()
        .unwrap_or(0);
    let is_beyond_minimal = preset != Preset::Minimal;
    ScrapeContent {
        markdown,
        text,
        title,
        credits: integer_field(raw, "credits"),
        images: (asked.images || is_beyond_minimal)
            .then(|| web_links(raw, "images", page))
            .flatten(),
        links: (asked.links || is_beyond_minimal)
            .then(|| web_links(raw, "links", page))
            .flatten(),
        videos: (asked.videos || preset == Preset::Full)
            .then(|| web_videos(raw, page))
            .flatten(),
        next_offset,
        outline,
        metadata: is_beyond_minimal
            .then(|| page::metadata(raw, page, preset == Preset::Full))
            .flatten(),
        structured_data: (is_beyond_minimal && !structured.is_empty()).then_some(structured),
        page_data_added: texts.page_data_added,
        truncated,
        hidden_chars,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_window_cuts_the_page_text_exactly_and_names_where_to_read_on() {
        let raw = json!({"markdown": "abcdefghij", "text": "abcdefghij plain"});
        let first = PageWindow {
            offset: None,
            max_chars: Some(4),
        };
        let content = scrape_window(
            &raw,
            ScrapeRequest {
                preset: Preset::Standard,
                window: first,
                ..ScrapeRequest::default()
            },
        );
        assert_eq!(content.markdown.as_deref(), Some("abcd"));
        assert_eq!(content.next_offset, Some(4));
        assert!(
            !content.truncated,
            "a cut the caller asked for is not a clip"
        );
        let last = PageWindow {
            offset: Some(8),
            max_chars: Some(4),
        };
        let content = scrape_window(
            &raw,
            ScrapeRequest {
                preset: Preset::Standard,
                window: last,
                ..ScrapeRequest::default()
            },
        );
        assert_eq!(content.markdown.as_deref(), Some("ij"));
        assert_eq!(
            content.next_offset,
            Some(12),
            "the longer text field still has more"
        );
        let whole = scrape_content(&raw, Preset::Standard, ScrapeLists::default());
        assert_eq!(whole.markdown.as_deref(), Some("abcdefghij"));
        assert_eq!(whole.next_offset, None);
        let past = PageWindow {
            offset: Some(100),
            max_chars: None,
        };
        let content = scrape_window(
            &raw,
            ScrapeRequest {
                preset: Preset::Minimal,
                window: past,
                ..ScrapeRequest::default()
            },
        );
        assert_eq!(content.markdown.as_deref(), Some(""));
        assert_eq!(content.next_offset, None);
    }

    #[test]
    fn a_scrape_title_is_read_from_the_page_metadata_under_every_preset() {
        let raw = json!({"markdown": "# Page", "metadata": {"title": "Page\u{200B} title"}});
        for preset in [Preset::Minimal, Preset::Standard, Preset::Full] {
            let content = scrape_content(&raw, preset, ScrapeLists::default());
            assert_eq!(content.title.as_deref(), Some("Page title"), "{preset:?}");
        }
        let flat = json!({"title": "Flat"});
        let content = scrape_content(&flat, Preset::Standard, ScrapeLists::default());
        assert_eq!(content.title.as_deref(), Some("Flat"));
    }

    #[test]
    fn a_standard_list_keeps_the_first_six_and_reports_the_rest() {
        let entries: Vec<Value> = (0..9).map(|index| json!(index)).collect();
        let (kept, dropped) = limited(&entries, Preset::Standard);
        assert_eq!(kept.len(), STANDARD_RELATED);
        assert!(dropped);
        let (kept, dropped) = limited(&entries, Preset::Full);
        assert_eq!(kept.len(), 9);
        assert!(!dropped);
        let short = [json!(1)];
        let (kept, dropped) = limited(&short, Preset::Standard);
        assert_eq!(kept.len(), 1);
        assert!(!dropped);
    }

    #[test]
    fn capped_section_fields_carry_a_truncated_marker() {
        let raw = json!({
            "knowledgeGraph": {"description": "d".repeat(400)},
            "answerBox": {"answer": "a".repeat(400), "snippet": "s".repeat(400)},
            "peopleAlsoAsk": [{"question": "q", "snippet": "p".repeat(400)}]
        });
        let sections = search_sections(&raw, Preset::Standard);
        let graph = sections.knowledge_graph.expect("graph");
        assert_eq!(graph.truncated, Some(true));
        let answer_box = sections.answer_box.expect("answer box");
        assert_eq!(answer_box.truncated, Some(true));
        let asked = sections.people_also_ask.expect("questions");
        assert_eq!(asked.first().and_then(|item| item.truncated), Some(true));
        assert!(sections.truncated);
    }

    #[test]
    fn full_sections_keep_the_parameters_and_attributes() {
        let raw = json!({
            "searchParameters": {"q": "x"},
            "knowledgeGraph": {"title": "t", "attributes": {"a": "b"}},
            "answerBox": {"title": "a", "answer": "yes", "list": ["one", "two"]},
            "peopleAlsoAsk": [{"question": "q"}],
            "relatedSearches": [{"query": "r"}]
        });
        let sections = search_sections(&raw, Preset::Full);
        assert!(sections.search_parameters.is_some());
        assert!(
            sections
                .knowledge_graph
                .as_ref()
                .and_then(|graph| graph.attributes.as_ref())
                .is_some()
        );
        assert_eq!(
            sections
                .answer_box
                .as_ref()
                .and_then(|answer_box| answer_box.list.as_ref())
                .map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn scrape_markdown_keeps_its_line_structure() {
        let raw = json!({
            "markdown": "# Title\n\n- one\n- two\tcell",
            "text": "line one\r\nline two\rdone"
        });
        let content = scrape_content(&raw, Preset::Standard, ScrapeLists::default());
        let markdown = content.markdown.expect("markdown");
        assert_eq!(markdown.matches('\n').count(), 3);
        assert!(markdown.contains('\t'));
        let text = content.text.expect("text");
        assert!(!text.contains('\r'));
        assert_eq!(text.matches('\n').count(), 2);
    }

    #[test]
    fn scrape_text_drops_invisible_characters_inside_a_line() {
        let raw = json!({"markdown": "a\u{200B}b\u{061C}c"});
        let content = scrape_content(&raw, Preset::Standard, ScrapeLists::default());
        assert_eq!(content.markdown.as_deref(), Some("abc"));
    }

    #[test]
    fn scrape_drops_text_when_it_repeats_the_markdown() {
        let raw = json!({"markdown": "# Title\nbody", "text": "# Title\nbody"});
        let content = scrape_content(&raw, Preset::Standard, ScrapeLists::default());
        assert!(content.markdown.is_some());
        assert!(content.text.is_none());
    }

    #[test]
    fn scrape_content_reads_the_markdown_and_the_reported_credits() {
        let raw = json!({"markdown": "# Title", "text": "plain", "credits": 6, "images": ["https://example.org/i.png"], "links": ["https://example.org/l"], "videos": ["v"]});
        let unasked = ScrapeLists::default();
        let standard = scrape_content(&raw, Preset::Standard, unasked);
        assert_eq!(standard.markdown.as_deref(), Some("# Title"));
        assert_eq!(standard.text.as_deref(), Some("plain"));
        assert_eq!(standard.credits, Some(6));
        assert!(standard.images.is_some());
        assert!(standard.videos.is_none());

        let full = scrape_content(&raw, Preset::Full, unasked);
        assert!(full.videos.is_some());

        let minimal = scrape_content(&raw, Preset::Minimal, unasked);
        assert!(minimal.text.is_none());
        assert!(minimal.images.is_none());
        assert!(minimal.links.is_none());
        assert!(minimal.videos.is_none());
    }

    #[test]
    fn scrape_returns_every_list_the_caller_asked_for_under_every_preset() {
        let raw = json!({"markdown": "# Title", "images": ["https://example.org/i.png"], "links": ["https://example.org/l"], "videos": ["v"]});
        let asked = ScrapeLists {
            images: true,
            links: true,
            videos: true,
        };
        for preset in [Preset::Minimal, Preset::Standard, Preset::Full] {
            let content = scrape_content(&raw, preset, asked);
            assert_eq!(
                content.images,
                Some(vec!["https://example.org/i.png".to_owned()]),
                "{preset:?}"
            );
            assert_eq!(
                content.links,
                Some(vec!["https://example.org/l".to_owned()]),
                "{preset:?}"
            );
            assert_eq!(content.videos, Some(vec![json!("v")]), "{preset:?}");
        }
    }

    #[test]
    fn scrape_keeps_video_strings_and_objects_and_sanitizes_both() {
        let raw = json!({"videos": [
            "https://example.org/a\u{200B}.mp4",
            {"url\u{FEFF}": "https://example.org/b\u{202E}.mp4", "tags": ["x\u{2028}y"], "poster": null},
            "\u{200B}",
            {},
            7,
            null
        ]});
        let content = scrape_content(&raw, Preset::Full, ScrapeLists::default());
        assert_eq!(
            content.videos,
            Some(vec![
                json!("https://example.org/a.mp4"),
                json!({"url": "https://example.org/b.mp4", "tags": ["x y"]}),
            ])
        );
    }

    #[test]
    fn scrape_drops_video_links_with_unsafe_schemes() {
        let raw = json!({"videos": [
            "javascript:alert(1)",
            "https://example.org/a.mp4",
            {"url": "javascript:alert(2)", "title": "Clip: one"},
            {"embedUrl": "JavaScript:alert(3)"},
            "v"
        ]});
        let content = scrape_content(&raw, Preset::Full, ScrapeLists::default());
        assert_eq!(
            content.videos,
            Some(vec![
                json!("https://example.org/a.mp4"),
                json!({"title": "Clip: one"}),
                json!("v"),
            ])
        );
        let only_unsafe = json!({"videos": ["javascript:alert(1)"]});
        let content = scrape_content(&only_unsafe, Preset::Full, ScrapeLists::default());
        assert_eq!(content.videos, None);
    }

    #[test]
    fn a_minimal_scrape_without_markdown_keeps_the_page_text() {
        let raw = json!({"text": "the page body"});
        let content = scrape_content(&raw, Preset::Minimal, ScrapeLists::default());
        assert_eq!(content.text.as_deref(), Some("the page body"));
    }

    #[test]
    fn scrape_lists_keep_web_addresses_once_without_tracking_parameters() {
        let raw = json!({
            "links": ["/a?utm_source=x", "https://example.org/a", "mailto:x@example.org", "javascript:void(0)"],
            "images": ["data:image/png;base64,AAAA", "https://example.org/i.png", "https://example.org/i.png"]
        });
        let page = Url::parse("https://example.org/start").ok();
        let content = scrape_window(
            &raw,
            ScrapeRequest {
                preset: Preset::Standard,
                page: page.as_ref(),
                ..ScrapeRequest::default()
            },
        );
        assert_eq!(
            content.links,
            Some(vec!["https://example.org/a".to_owned()])
        );
        assert_eq!(
            content.images,
            Some(vec!["https://example.org/i.png".to_owned()])
        );
    }

    #[test]
    fn many_links_come_back_once_each_in_first_seen_order() {
        let distinct: Vec<String> = (0..50_000)
            .map(|index| format!("https://example.org/{index}"))
            .collect();
        let mut links = distinct.clone();
        links.extend(distinct.iter().rev().cloned());
        links.extend(distinct.iter().step_by(7).cloned());
        let raw = json!({ "links": links });
        assert_eq!(web_links(&raw, "links", None), Some(distinct));
    }

    #[test]
    fn scrape_reads_tidied_markdown_an_outline_and_the_page_facts() {
        let raw = json!({
            "markdown": "[Skip to content](#main)\n# Guide\n\n\n![hero](/hero.png)\nSee [docs](/docs?utm_medium=x).\n## Setup\nsteps",
            "metadata": {"og:title": "Guide", "description": "How to start", "og:type": "article", "theme-color": "#fff"},
            "jsonld": {"@type": "Article", "headline": "Guide", "author": {"@type": "Person", "name": "Ann"}}
        });
        let page = Url::parse("https://example.org/guide").ok();
        let request = |preset| ScrapeRequest {
            preset,
            page: page.as_ref(),
            ..ScrapeRequest::default()
        };
        let standard = scrape_window(&raw, request(Preset::Standard));
        assert_eq!(
            standard.markdown.as_deref(),
            Some("# Guide\n\nSee [docs](https://example.org/docs).\n## Setup\nsteps")
        );
        let outline: Vec<(u8, String, u64)> = standard
            .outline
            .iter()
            .flatten()
            .map(|entry| (entry.level, entry.text.clone(), entry.offset))
            .collect();
        assert_eq!(
            outline,
            [(1, "Guide".to_owned(), 0), (2, "Setup".to_owned(), 47)]
        );
        let metadata = standard.metadata.expect("metadata");
        assert_eq!(metadata.description.as_deref(), Some("How to start"));
        assert_eq!(metadata.authors, ["Ann"]);
        assert!(metadata.tags.is_none());
        assert_eq!(
            standard.structured_data,
            Some(vec![
                json!({"@type": "Article", "headline": "Guide", "author": "Ann"})
            ])
        );
        assert!(!standard.page_data_added);

        let full = scrape_window(&raw, request(Preset::Full));
        assert!(
            full.markdown
                .as_deref()
                .is_some_and(|markdown| markdown.contains("![hero](https://example.org/hero.png)"))
        );
        let tags = full
            .metadata
            .and_then(|metadata| metadata.tags)
            .expect("tags");
        assert_eq!(tags.get("theme-color").map(String::as_str), Some("#fff"));

        let minimal = scrape_window(&raw, request(Preset::Minimal));
        assert!(
            minimal.outline.is_none()
                && minimal.metadata.is_none()
                && minimal.structured_data.is_none()
        );
        assert_eq!(minimal.title.as_deref(), Some("Guide"));

        let later = scrape_window(
            &raw,
            ScrapeRequest {
                window: PageWindow {
                    offset: Some(10),
                    max_chars: None,
                },
                ..request(Preset::Standard)
            },
        );
        assert!(
            later.outline.is_none(),
            "only the first read carries the outline"
        );
    }

    #[test]
    fn a_thin_page_gains_its_product_data_before_the_window_cuts_it() {
        let raw = json!({
            "markdown": "# Lamp",
            "jsonld": {"@type": "Product", "name": "Lamp", "offers": {"@type": "Offer", "price": "12.50"}}
        });
        let content = scrape_window(
            &raw,
            ScrapeRequest {
                preset: Preset::Minimal,
                window: PageWindow {
                    offset: None,
                    max_chars: Some(20),
                },
                ..ScrapeRequest::default()
            },
        );
        assert!(content.page_data_added);
        assert_eq!(content.markdown.as_deref(), Some("# Lamp\n\n## From the "));
        assert_eq!(content.next_offset, Some(20));
        let bare = scrape_window(
            &json!({"jsonld": {"@type": "FAQPage", "name": "Help"}}),
            ScrapeRequest::default(),
        );
        assert_eq!(
            bare.markdown.as_deref(),
            Some("## From the page's data\n\n### FAQPage\n- name: Help")
        );
    }
}
