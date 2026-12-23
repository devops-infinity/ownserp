use serde_json::Value;

use super::record::answer_clipped;
use super::research::{PAGE_READ_CHARS, Run};
use crate::projection::{SUMMARY_TITLE_CHARS, usd_text};
use crate::response::{CostInfo, Note, ResearchCoverage, note, note_clauses};
use crate::text::{self, MESSAGE_CHARS};
use crate::tools::args::ResearchAngle;
use crate::tools::research::ResearchRequest;

fn names_of(angles: &[ResearchAngle]) -> String {
    let names: Vec<&str> = angles.iter().map(|angle| angle.as_str()).collect();
    names.join(" and ")
}

fn source_name(index: usize) -> String {
    format!("S{}", index.saturating_add(1))
}

fn source_names(indexes: impl Iterator<Item = usize>) -> String {
    indexes.map(source_name).collect::<Vec<_>>().join(" and ")
}

pub(super) fn run_notes(
    request: &ResearchRequest,
    run: &Run,
    coverage: &ResearchCoverage,
) -> Vec<Note> {
    let mut notes: Vec<Note> = request.routed_note().into_iter().collect();
    notes.extend(run.withheld.notes());
    notes.extend(run.stop_note());
    if !run.failed_angles.is_empty() {
        let failed: Vec<String> = run
            .failed_angles
            .iter()
            .map(|(angle, code)| format!("{} ({code})", angle.as_str()))
            .collect();
        notes.push(Note::new(
            note::ANGLE_FAILED,
            format!("a search angle failed: {}", failed.join(", ")),
            "run research again, or call the failed endpoint's own tool to see its error",
        ));
    }
    if !run.empty_angles.is_empty() {
        notes.push(Note::new(
            note::ANGLE_EMPTY,
            format!("no result came back from {}", names_of(&run.empty_angles)),
            "ask in other words, or name other angles, when this kind of source matters",
        ));
    }
    notes.extend(run.angle_notes.iter().map(|told| {
        Note::new(
            note::ANGLE_NOTE,
            format!("{}: {}", names_of(&told.angles), told.message),
            told.next_step.clone(),
        )
    }));
    if !run.unresolved.is_empty() {
        let mut message = format!(
            "still a Google redirect link: {}",
            source_names(run.unresolved.iter().copied())
        );
        if !run.unread_redirects.is_empty() {
            message.push_str(&format!(
                "; research would have read {}",
                source_names(run.unread_redirects.iter().copied())
            ));
        }
        notes.push(Note::new(
            note::LINKS_UNRESOLVED,
            message,
            "pass the links to resolve, which is free, then call scrape on the address you need",
        ));
    }
    if !run.cut_reads.is_empty() {
        notes.push(Note::new(
            note::SOURCE_CUT,
            format!(
                "only the first {PAGE_READ_CHARS} characters of {} were read",
                source_names(run.cut_reads.iter().copied())
            ),
            format!("call scrape on it with offset {PAGE_READ_CHARS} to read on"),
        ));
    }
    if let Some(fallback) = &run.passages_fallback {
        notes.push(Note::new(
            note::PASSAGES_BY_WORDS,
            format!(
                "passages were picked by word match: {}",
                text::clean(&fallback.reason(), MESSAGE_CHARS)
            ),
            fallback.next_step(),
        ));
    }
    if run.unanswered > 0 {
        notes.push(Note::new(
            note::PASSAGES_UNANSWERED,
            format!(
                "the passage model found no passage that answers the question on {} of {}",
                run.unanswered,
                text::counted(
                    u64::try_from(coverage.pages_read).unwrap_or(u64::MAX),
                    "read page",
                    "read pages"
                )
            ),
            "call scrape on a source without passages to read it whole, or ask the question in other words",
        ));
    }
    if coverage.pages_failed > 0 {
        let tried = coverage.pages_failed.saturating_add(coverage.pages_read);
        let causes: Vec<String> = run
            .failed_reads
            .iter()
            .map(|(index, cause)| format!("{} ({cause})", source_name(*index)))
            .collect();
        let failed = format!(
            "{} of {tried} page reads failed, so they do not count as read: {}",
            coverage.pages_failed,
            causes.join(", ")
        );
        notes.push(match &run.local_address_advice {
            Some(advice) => Note::new(
                note::READ_FAILED,
                format!("{failed}: {}", advice.reason),
                advice.next_step.clone(),
            ),
            None => Note::new(
                note::READ_FAILED,
                failed,
                "read another source for the same fact, because reading a failed page again is paid again",
            ),
        });
    }
    if let Some((tried, read)) = run.replacement_reads {
        notes.push(Note::new(
            note::PAGES_BACKFILLED,
            format!(
                "after reads failed, research tried {} from other hosts and read {read}",
                text::counted(
                    u64::try_from(tried).unwrap_or(u64::MAX),
                    "more page",
                    "more pages"
                )
            ),
            "cite the replacement pages like any other source",
        ));
    }
    notes
}

pub(super) fn with_clip_note(notes: &[Note], delivered: &Value) -> Vec<Note> {
    let mut found = notes.to_vec();
    if answer_clipped(delivered) {
        found.push(Note::new(
            note::ANSWER_CLIPPED,
            "sources were left out to fit the response limits",
            "pass a lower maxSources, or use fields=minimal",
        ));
    }
    found
}

pub(super) fn research_line(delivered: &Value, cost: &CostInfo, notes: &[Note]) -> String {
    let verdict = delivered
        .pointer("/assessment/verdict")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let sources = delivered.get("sources").and_then(Value::as_array);
    let count = sources.map_or(0, Vec::len);
    let read = sources.map_or(0, |sources| {
        sources
            .iter()
            .filter(|source| source.get("page").and_then(Value::as_str) == Some("read"))
            .count()
    });
    let mut line = format!(
        "{verdict}: {count} sources, {read} pages read; {}: {} credits ({})",
        cost.cost_word(),
        cost.credits,
        usd_text(cost.usd)
    );
    line.push_str(&note_clauses(notes));
    let top = sources
        .and_then(|sources| sources.first())
        .and_then(|first| first.get("title"))
        .and_then(Value::as_str);
    if let Some(title) = top {
        line.push_str(&format!(
            "; top: {}",
            text::cap(title, SUMMARY_TITLE_CHARS).0
        ));
    }
    line
}
