use serde_json::Value;

use super::fields::{
    array, full_only, integer_field, multiline_text_field, object, sanitized_non_null,
    sanitized_object, text_array, text_field, text_or_object_array, tiered_text,
};
use super::items::shape_items;
use super::{MAX_SCRAPE_CHARS, STANDARD_RELATED};
use crate::response::{AnswerBox, KnowledgeGraph, PeopleAlsoAsk};
use crate::text::cap;
use crate::types::Preset;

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
    pub(crate) truncated: bool,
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

#[cfg(test)]
pub(crate) fn scrape_content(raw: &Value, preset: Preset, asked: ScrapeLists) -> ScrapeContent {
    scrape_window(raw, preset, asked, PageWindow::default())
}

pub(crate) fn scrape_window(
    raw: &Value,
    preset: Preset,
    asked: ScrapeLists,
    window: PageWindow,
) -> ScrapeContent {
    let mut truncated = false;
    let mut next_offset = None;
    let mut capped_text = |key: &str| -> Option<String> {
        let text = multiline_text_field(raw, key)?;
        if window.is_set() {
            let (kept, next) = window.cut(&text);
            next_offset = next_offset.max(next);
            return Some(kept);
        }
        let (capped, cut) = cap(&text, MAX_SCRAPE_CHARS);
        truncated |= cut;
        Some(capped)
    };
    let markdown = capped_text("markdown");
    let text = if preset == Preset::Minimal && markdown.is_some() {
        None
    } else {
        capped_text("text")
    };
    let text = if text == markdown { None } else { text };
    let list = |key: &str, wanted: bool| wanted.then(|| text_array(raw, key)).flatten();
    ScrapeContent {
        markdown,
        text,
        title: object(raw, "metadata")
            .and_then(|metadata| text_field(metadata, "title"))
            .or_else(|| text_field(raw, "title")),
        credits: integer_field(raw, "credits"),
        images: list("images", asked.images || preset != Preset::Minimal),
        links: list("links", asked.links || preset != Preset::Minimal),
        videos: (asked.videos || preset == Preset::Full)
            .then(|| text_or_object_array(raw, "videos"))
            .flatten(),
        next_offset,
        truncated,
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
        let content = scrape_window(&raw, Preset::Standard, ScrapeLists::default(), first);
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
        let content = scrape_window(&raw, Preset::Standard, ScrapeLists::default(), last);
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
        let content = scrape_window(&raw, Preset::Minimal, ScrapeLists::default(), past);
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
        let raw = json!({"markdown": "# Title", "text": "plain", "credits": 6, "images": ["i"], "links": ["l"], "videos": ["v"]});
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
        let raw = json!({"markdown": "# Title", "images": ["i"], "links": ["l"], "videos": ["v"]});
        let asked = ScrapeLists {
            images: true,
            links: true,
            videos: true,
        };
        for preset in [Preset::Minimal, Preset::Standard, Preset::Full] {
            let content = scrape_content(&raw, preset, asked);
            assert_eq!(content.images, Some(vec!["i".to_owned()]), "{preset:?}");
            assert_eq!(content.links, Some(vec!["l".to_owned()]), "{preset:?}");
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
    fn a_minimal_scrape_without_markdown_keeps_the_page_text() {
        let raw = json!({"text": "the page body"});
        let content = scrape_content(&raw, Preset::Minimal, ScrapeLists::default());
        assert_eq!(content.text.as_deref(), Some("the page body"));
    }
}
