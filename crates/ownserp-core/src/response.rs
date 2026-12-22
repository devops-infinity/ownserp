use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::tools::args::{ResearchAngle, ResearchEffort};

pub(crate) mod note {
    pub(crate) const ANSWER_CLIPPED: &str = "answer_clipped";
    pub(crate) const FIELDS_SHORTENED: &str = "fields_shortened";
    pub(crate) const INPUT_ADJUSTED: &str = "input_adjusted";
    pub(crate) const LINKS_UNRESOLVED: &str = "links_unresolved";
    pub(crate) const NEXT_PAGE: &str = "next_page";
    pub(crate) const PAGE_TEXT_CUT: &str = "page_text_cut";
    pub(crate) const PASSAGES_BY_WORDS: &str = "passages_by_words";
    pub(crate) const QUERIES_FAILED: &str = "queries_failed";
    pub(crate) const ANGLE_FAILED: &str = "angle_failed";
    pub(crate) const ANGLES_NOT_ALLOWED: &str = "angles_not_allowed";
    pub(crate) const READ_FAILED: &str = "read_failed";
    pub(crate) const READS_NOT_ALLOWED: &str = "reads_not_allowed";
    pub(crate) const RESEARCH_STOPPED: &str = "research_stopped";
    pub(crate) const ROUTED: &str = "routed";
    pub(crate) const NO_RESULTS: &str = "no_results";
    pub(crate) const DEFAULT_WINDOW: &str = "default_window";
    pub(crate) const HIDDEN_TEXT: &str = "hidden_text";
    pub(crate) const PAGE_EMPTY: &str = "page_empty";
    pub(crate) const QUERY_LONG: &str = "query_long";
    pub(crate) const DATE_FILTERED: &str = "date_filtered";
    pub(crate) const SORT_WITHOUT_DATES: &str = "sort_without_dates";
    pub(crate) const REPLAYED: &str = "replayed";
    pub(crate) const PASSAGES_UNANSWERED: &str = "passages_unanswered";
    pub(crate) const NO_NEXT_CALL: &str = "no_next_call";
    pub(crate) const PAGES_BACKFILLED: &str = "pages_backfilled";
    pub(crate) const PAGE_DATA_ADDED: &str = "page_data_added";
    pub(crate) const LEDGER_MOVED_ASIDE: &str = "ledger_moved_aside";
}

pub(crate) const NOTE_CODES: &[&str] = &[
    note::ANSWER_CLIPPED,
    note::FIELDS_SHORTENED,
    note::INPUT_ADJUSTED,
    note::LINKS_UNRESOLVED,
    note::NEXT_PAGE,
    note::PAGE_TEXT_CUT,
    note::PASSAGES_BY_WORDS,
    note::QUERIES_FAILED,
    note::ANGLE_FAILED,
    note::ANGLES_NOT_ALLOWED,
    note::READ_FAILED,
    note::READS_NOT_ALLOWED,
    note::RESEARCH_STOPPED,
    note::ROUTED,
    note::NO_RESULTS,
    note::DEFAULT_WINDOW,
    note::HIDDEN_TEXT,
    note::PAGE_EMPTY,
    note::QUERY_LONG,
    note::DATE_FILTERED,
    note::SORT_WITHOUT_DATES,
    note::REPLAYED,
    note::PASSAGES_UNANSWERED,
    note::NO_NEXT_CALL,
    note::PAGES_BACKFILLED,
    note::PAGE_DATA_ADDED,
    note::LEDGER_MOVED_ASIDE,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Note {
    pub(crate) code: String,
    pub(crate) message: String,
    pub(crate) next_step: String,
}

impl Note {
    pub(crate) fn new(
        code: &'static str,
        message: impl Into<String>,
        next_step: impl Into<String>,
    ) -> Self {
        debug_assert!(
            NOTE_CODES.contains(&code),
            "{code} is not a registered note"
        );
        Self {
            code: code.to_owned(),
            message: message.into(),
            next_step: next_step.into(),
        }
    }

    pub(crate) fn clause(&self) -> String {
        format!("; {}: {}", self.message, self.next_step)
    }
}

pub(crate) fn note_clauses(notes: &[Note]) -> String {
    notes.iter().map(Note::clause).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CostInfo {
    pub(crate) credits: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) usd: Option<f64>,
    pub(crate) session_credits: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) session_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cache_hit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cached_age_secs: Option<u64>,
}

/// One organic web result from a Serper search.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(description = "")]
pub struct OrganicItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) displayed_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sitelinks: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) attributes: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResolvedLink {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resolved: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResolveOutput {
    pub(crate) results: Vec<ResolvedLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retry_after: Option<u64>,
    pub(crate) cost: CostInfo,
    #[serde(default)]
    pub(crate) truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) notes: Vec<Note>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImageItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thumbnail_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thumbnail_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thumbnail_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) google_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NewsItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaceItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) latitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) longitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rating_count: Option<u64>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub(crate) kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) phone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) price_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) place_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) opening_hours: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thumbnail_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) website: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) types: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VideoItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) duration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) channel_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShoppingItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) price: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) delivery: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rating_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) product_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScholarItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) publication_info: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) year: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cited_by: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pdf_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cluster_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) versions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PatentItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) assignee: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) inventor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) publication_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) publication_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) filing_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) grant_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) priority_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) figures: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub(crate) struct Suggestion {
    pub(crate) value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReviewItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LensItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thumbnail_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocationItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) canonical_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) google_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) country_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target_type: Option<String>,
}

/// Knowledge panel that Serper returns for a search.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(description = "")]
pub struct KnowledgeGraph {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub(crate) kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) website: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) attributes: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

/// Direct answer box that Serper returns for a search.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(description = "")]
pub struct AnswerBox {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) list: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

/// One related question with its answer snippet.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(description = "")]
pub struct PeopleAlsoAsk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) question: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Envelope<T> {
    pub(crate) results: Vec<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) knowledge_graph: Option<KnowledgeGraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) answer_box: Option<AnswerBox>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) people_also_ask: Option<Vec<PeopleAlsoAsk>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) related_searches: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) search_parameters: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) search_information: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next_page_token: Option<String>,
    pub(crate) cost: CostInfo,
    #[serde(default)]
    pub(crate) truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) notes: Vec<Note>,
}

impl<T> Envelope<T> {
    pub(crate) fn new(results: Vec<T>, cost: CostInfo) -> Self {
        Self {
            results,
            knowledge_graph: None,
            answer_box: None,
            people_also_ask: None,
            related_searches: None,
            search_parameters: None,
            search_information: None,
            next_page_token: None,
            cost,
            truncated: false,
            notes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScrapeOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) credits: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) images: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) links: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) videos: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next_offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) outline: Option<Vec<OutlineEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) metadata: Option<PageMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) structured_data: Option<Vec<Value>>,
    #[serde(default)]
    pub(crate) truncated: bool,
    pub(crate) cost: CostInfo,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) notes: Vec<Note>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OutlineEntry {
    pub(crate) level: u8,
    pub(crate) text: String,
    pub(crate) offset: u64,
    pub(crate) char_count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) canonical: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) published: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) modified: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) authors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) site_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image: Option<String>,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub(crate) kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) robots: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tags: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolUsage {
    pub(crate) tool: String,
    pub(crate) calls: u64,
    pub(crate) credits: u64,
    pub(crate) tokens: u64,
    pub(crate) cache_hits: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UsageOutput {
    pub(crate) version: String,
    pub(crate) calls: u64,
    pub(crate) error_count: u64,
    pub(crate) credits: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) usd: Option<f64>,
    pub(crate) tokens: u64,
    pub(crate) tokens_saved: u64,
    pub(crate) cache_hits: u64,
    pub(crate) per_tool: Vec<ToolUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) budget_credits: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) budget_remaining: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) live_balance: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) live_balance_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ledger: Option<LedgerHealth>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) notes: Vec<Note>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LedgerHealth {
    pub(crate) healthy: bool,
    pub(crate) queued: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) queued_oldest_secs: Option<u64>,
    pub(crate) lost: u64,
    #[serde(default)]
    pub(crate) lost_credits: u64,
    pub(crate) credits_stale: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BatchEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) query: Option<String>,
    pub(crate) results: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) search_information: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BatchOutput {
    pub(crate) entries: Vec<BatchEntry>,
    pub(crate) cost: CostInfo,
    #[serde(default)]
    pub(crate) truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) notes: Vec<Note>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListOutput<T> {
    pub(crate) results: Vec<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) search_information: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next_page_token: Option<String>,
    pub(crate) cost: CostInfo,
    #[serde(default)]
    pub(crate) truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) notes: Vec<Note>,
}

impl<T> ListOutput<T> {
    pub(crate) fn new(results: Vec<T>, cost: CostInfo) -> Self {
        Self {
            results,
            search_information: None,
            next_page_token: None,
            cost,
            truncated: false,
            notes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatusOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) info: Option<Value>,
    pub(crate) cost: CostInfo,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) notes: Vec<Note>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlannedAngle {
    pub(crate) endpoint: ResearchAngle,
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResearchPlan {
    pub(crate) effort: ResearchEffort,
    pub(crate) angles: Vec<PlannedAngle>,
    pub(crate) results_per_angle: u8,
    pub(crate) max_pages: u8,
    pub(crate) max_sources: u8,
    pub(crate) usual_credits: u32,
    pub(crate) reserved_credits: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub(crate) enum PageState {
    Read,
    Failed,
    NotRead,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub(crate) enum DateSource {
    Page,
    Search,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResearchSource {
    pub(crate) id: String,
    pub(crate) url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    pub(crate) endpoint: ResearchAngle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) date_source: Option<DateSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snippet: Option<String>,
    pub(crate) page: PageState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mirror_of: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) passages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) found_by: Option<Vec<ResearchAngle>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResearchCoverage {
    pub(crate) angles_planned: usize,
    pub(crate) angles_answered: usize,
    pub(crate) angles_failed: usize,
    pub(crate) results_seen: usize,
    pub(crate) distinct_sources: usize,
    pub(crate) kept_sources: usize,
    pub(crate) filtered_out: usize,
    pub(crate) hosts: usize,
    pub(crate) independent_origins: usize,
    pub(crate) read_origins: usize,
    pub(crate) dated_sources: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) newest_date: Option<String>,
    pub(crate) pages_read: usize,
    pub(crate) pages_failed: usize,
    pub(crate) pages_with_passages: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub(crate) enum Verdict {
    Empty,
    Thin,
    Sufficient,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Assessment {
    pub(crate) verdict: Verdict,
    pub(crate) reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResearchNextCall {
    pub(crate) tool: String,
    pub(crate) arguments: Value,
    pub(crate) reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResearchOutput {
    pub(crate) question: String,
    pub(crate) is_plan_only: bool,
    pub(crate) plan: ResearchPlan,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) sources: Vec<ResearchSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) coverage: Option<ResearchCoverage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) assessment: Option<Assessment>,
    #[serde(default)]
    pub(crate) next_calls: Vec<ResearchNextCall>,
    pub(crate) cost: CostInfo,
    #[serde(default)]
    pub(crate) truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) notes: Vec<Note>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_note_code_is_registered_once_and_renders_as_a_summary_clause() {
        let unique: std::collections::BTreeSet<&str> = NOTE_CODES.iter().copied().collect();
        assert_eq!(unique.len(), NOTE_CODES.len());
        assert!(NOTE_CODES.iter().all(|code| !code.starts_with("ownserp.")));
        let notes = [
            Note::new(note::ANSWER_CLIPPED, "clipped", "ask for less"),
            Note::new(note::NEXT_PAGE, "more follows", "pass page 2"),
        ];
        assert_eq!(
            note_clauses(&notes),
            "; clipped: ask for less; more follows: pass page 2"
        );
        let value = serde_json::to_value(&notes[0]).expect("json");
        let expected = serde_json::json!({"code": "answer_clipped", "message": "clipped", "nextStep": "ask for less"});
        assert_eq!(value, expected);
    }
}
