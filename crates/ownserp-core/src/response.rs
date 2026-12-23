use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::numbers::ReferenceNumber;
use crate::projection;
use crate::tools::args::{ResearchAngle, ResearchEffort};
use crate::work_states::{Problem, ProblemLevel, RunningCall};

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
    pub(crate) const NUMBER_PASSED: &str = "number_passed";
    pub(crate) const NUMBER_UNCHECKED: &str = "number_unchecked";
    pub(crate) const UNKNOWN_FORM: &str = "unknown_form";
    pub(crate) const ROWS_INCOMPLETE: &str = "rows_incomplete";
    pub(crate) const COST_ESTIMATED: &str = "cost_estimated";
    pub(crate) const FEW_RESULTS: &str = "few_results";
    pub(crate) const DATES_UNCHECKED: &str = "dates_unchecked";
    pub(crate) const QUERY_REWRITTEN: &str = "query_rewritten";
    pub(crate) const QUERY_GUESSED: &str = "query_guessed";
    pub(crate) const PAGE_BLOCKED: &str = "page_blocked";
    pub(crate) const PAGE_READ_AGAIN: &str = "page_read_again";
    pub(crate) const OFFSET_PAST_END: &str = "offset_past_end";
    pub(crate) const ANSWER_NOT_STORED: &str = "answer_not_stored";
    pub(crate) const ANGLE_EMPTY: &str = "angle_empty";
    pub(crate) const ANGLE_NOTE: &str = "angle_note";
    pub(crate) const SOURCE_CUT: &str = "source_cut";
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
    note::NUMBER_PASSED,
    note::NUMBER_UNCHECKED,
    note::UNKNOWN_FORM,
    note::ROWS_INCOMPLETE,
    note::COST_ESTIMATED,
    note::FEW_RESULTS,
    note::DATES_UNCHECKED,
    note::QUERY_REWRITTEN,
    note::QUERY_GUESSED,
    note::PAGE_BLOCKED,
    note::PAGE_READ_AGAIN,
    note::OFFSET_PAST_END,
    note::ANSWER_NOT_STORED,
    note::ANGLE_EMPTY,
    note::ANGLE_NOTE,
    note::SOURCE_CUT,
];

/// How much a note takes away from its answer; None is a hint that takes nothing away.
fn note_level(code: &str) -> Option<ProblemLevel> {
    match code {
        note::ANGLE_FAILED
        | note::ANSWER_NOT_STORED
        | note::PAGE_BLOCKED
        | note::PAGE_EMPTY
        | note::QUERIES_FAILED
        | note::READ_FAILED
        | note::UNKNOWN_FORM => Some(ProblemLevel::Failed),
        note::ANGLES_NOT_ALLOWED
        | note::ANGLE_EMPTY
        | note::ANSWER_CLIPPED
        | note::COST_ESTIMATED
        | note::DATES_UNCHECKED
        | note::LINKS_UNRESOLVED
        | note::PAGE_READ_AGAIN
        | note::PASSAGES_BY_WORDS
        | note::QUERY_GUESSED
        | note::READS_NOT_ALLOWED
        | note::RESEARCH_STOPPED
        | note::ROWS_INCOMPLETE
        | note::SOURCE_CUT => Some(ProblemLevel::Reduced),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Note {
    pub(crate) code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) level: Option<ProblemLevel>,
    pub(crate) message: String,
    pub(crate) next_step: String,
}

/// A call that helps with what a problem says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NoteCall {
    pub(crate) tool: String,
    pub(crate) arguments: Map<String, Value>,
    pub(crate) reason: String,
}

impl NoteCall {
    pub(crate) fn new(tool: &str, arguments: Value, reason: &str) -> Self {
        Self {
            tool: tool.to_owned(),
            arguments: match arguments {
                Value::Object(members) => members,
                _ => Map::new(),
            },
            reason: reason.to_owned(),
        }
    }

    pub(crate) fn text(&self) -> String {
        let arguments = Value::Object(self.arguments.clone());
        format!("{} {arguments}, because {}", self.tool, self.reason)
    }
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
            level: note_level(code),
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

/// Edits a finished answer and adds one note to it, in the body and in its text.
pub(crate) fn with_added_note(
    result: CallToolResult,
    added: &Note,
    edit: impl FnOnce(&mut Map<String, Value>),
) -> CallToolResult {
    rewrite_body(
        result,
        |body| {
            edit(body);
            push_member(body, "notes", added);
        },
        Some(&added.clause()),
    )
}

fn push_member(body: &mut Map<String, Value>, member: &str, added: &impl Serialize) {
    let list = body
        .entry(member.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let (Value::Array(list), Ok(value)) = (list, serde_json::to_value(added)) {
        list.push(value);
    }
}

fn is_cut(body: &Map<String, Value>) -> bool {
    body.get("truncated").and_then(Value::as_bool) == Some(true)
}

/// Makes room for more members in a body that must stay within the size an answer may have.
fn make_room(body: &mut Map<String, Value>, added_bytes: usize) {
    let was_cut = is_cut(body);
    let room = projection::MAX_RESULT_BYTES.saturating_sub(added_bytes);
    if let Value::Object(fitted) =
        projection::fit_to_budget(Value::Object(std::mem::take(body)), room)
    {
        *body = fitted;
    }
    if !was_cut && is_cut(body) {
        push_member(body, "notes", &cut_for_notice());
    }
}

fn cut_for_notice() -> Note {
    Note::new(
        note::ANSWER_CLIPPED,
        "the end of this answer was left out to make room for what ownserp has to say",
        "ask for less, such as a lower num or maxChars, to see the rest",
    )
}

fn byte_count(added: &impl Serialize) -> usize {
    // The cut note, a member name, and its brackets need room too.
    const MARGIN: usize = 400;
    serde_json::to_vec(added).map_or(0, |text| text.len().saturating_add(MARGIN))
}

/// Adds a note to a finished answer that stays within the size an answer may have.
pub(crate) fn with_fitted_note(result: CallToolResult, added: &Note) -> CallToolResult {
    with_added_note(result, added, |body| make_room(body, byte_count(added)))
}

fn problem_lines(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(|problem| format!("\nOwnSERP problem: {}", problem.line()))
        .collect()
}

/// Adds the problems to the text alone, for an answer whose body lists them already.
pub(crate) fn with_problem_lines(result: CallToolResult, problems: &[Problem]) -> CallToolResult {
    if problems.is_empty() {
        return result;
    }
    rewrite_body(result, |_| {}, Some(&problem_lines(problems)))
}

/// Adds the problems a listener has not heard yet to an answer or an error, in the body and in its text.
pub(crate) fn with_problems(result: CallToolResult, problems: &[Problem]) -> CallToolResult {
    if problems.is_empty() {
        return result;
    }
    let lines = problem_lines(problems);
    let is_error = result.is_error == Some(true);
    rewrite_body(
        result,
        |body| {
            if !is_error {
                make_room(body, byte_count(&problems));
            }
            for problem in problems {
                push_member(body, "problems", problem);
            }
        },
        Some(&lines),
    )
}

pub(crate) fn rewrite_body(
    mut result: CallToolResult,
    edit: impl FnOnce(&mut Map<String, Value>),
    summary_clause: Option<&str>,
) -> CallToolResult {
    let Some(Value::Object(body)) = result.structured_content.as_mut() else {
        return result;
    };
    let stored = Value::Object(body.clone());
    edit(body);
    let full_text = Value::Object(body.clone()).to_string();
    for block in &mut result.content {
        if let ContentBlock::Text(shown) = block {
            let is_full =
                serde_json::from_str::<Value>(&shown.text).is_ok_and(|text| text == stored);
            if is_full {
                shown.text.clone_from(&full_text);
            } else if let Some(clause) = summary_clause {
                let points_to_results = shown.text.ends_with(WHERE_RESULTS_ARE);
                if points_to_results {
                    let end = shown.text.len().saturating_sub(WHERE_RESULTS_ARE.len());
                    shown.text.truncate(end);
                }
                shown.text.push_str(clause);
                if points_to_results {
                    shown.text.push_str(WHERE_RESULTS_ARE);
                }
            }
        }
    }
    result
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CostInfo {
    pub(crate) credits: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "f64")]
    pub(crate) usd: Option<f64>,
    pub(crate) session_credits: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "f64")]
    pub(crate) session_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "bool")]
    pub(crate) cache_hit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub(crate) cached_age_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "bool")]
    pub(crate) is_estimate: Option<bool>,
}

impl CostInfo {
    /// Marks the credits as an estimate, for a call whose cost Serper did not report.
    pub(crate) fn estimated(self, is_estimate: bool) -> Self {
        Self {
            is_estimate: is_estimate.then_some(true),
            ..self
        }
    }

    /// The word before "cost" in a text, so an estimate never reads as the real cost.
    pub(crate) fn cost_word(&self) -> &'static str {
        if self.is_estimate == Some(true) {
            "estimated cost"
        } else {
            "cost"
        }
    }

    pub(crate) fn estimate_note(&self) -> Option<Note> {
        self.is_estimate?;
        Some(Note::new(
            note::COST_ESTIMATED,
            format!(
                "Serper did not report the whole cost, so {} is an estimate, and the real cost can differ",
                crate::text::counted(self.credits.into(), "credit", "credits")
            ),
            "usage counts the estimate; compare the live balance before and after when the exact cost matters",
        ))
    }
}

/// What a text of a result says about the place of the whole result.
pub(crate) const WHERE_RESULTS_ARE: &str =
    "\nThe results are in structuredContent; pass resultText full to get them as text.";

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
    #[schemars(with = "bool")]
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
    // Spelled out, its members would add 15 KB to the tool list that every client reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub(crate) problems: Vec<Problem>,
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "bool")]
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
    #[schemars(with = "Vec<Value>")]
    pub(crate) problems: Vec<Problem>,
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
            problems: Vec::new(),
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
    #[schemars(with = "Vec<Value>")]
    pub(crate) problems: Vec<Problem>,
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
    #[schemars(with = "f64")]
    pub(crate) usd: Option<f64>,
    pub(crate) tokens: u64,
    pub(crate) tokens_saved: u64,
    pub(crate) cache_hits: u64,
    pub(crate) per_tool: Vec<ToolUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub(crate) budget_credits: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub(crate) budget_remaining: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) reference_numbers: Vec<ReferenceNumber>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub(crate) live_balance: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub(crate) live_balance_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ledger: Option<LedgerHealth>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub(crate) running_calls: Vec<RunningCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub(crate) problems: Vec<Problem>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cache_hit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cached_age_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BatchOutput {
    pub(crate) entries: Vec<BatchEntry>,
    pub(crate) cost: CostInfo,
    #[serde(default)]
    pub(crate) truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub(crate) problems: Vec<Problem>,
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
    #[schemars(with = "Vec<Value>")]
    pub(crate) problems: Vec<Problem>,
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
            problems: Vec::new(),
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
    #[schemars(with = "Vec<Value>")]
    pub(crate) problems: Vec<Problem>,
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
    #[schemars(with = "Vec<Value>")]
    pub(crate) problems: Vec<Problem>,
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
        let expected = serde_json::json!({"code": "answer_clipped", "level": "reduced", "message": "clipped", "nextStep": "ask for less"});
        assert_eq!(value, expected);
    }
}
