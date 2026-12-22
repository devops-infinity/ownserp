use serde_json::Value;

use super::record::answer_clipped;
use super::research::{Run, Stop};
use crate::projection::{SUMMARY_TITLE_CHARS, usd_text};
use crate::response::{CostInfo, Note, ResearchCoverage, note, note_clauses};
use crate::text::{self, MESSAGE_CHARS};
use crate::tools::research::ResearchRequest;

pub(super) fn run_notes(
    request: &ResearchRequest,
    run: &Run,
    coverage: &ResearchCoverage,
) -> Vec<Note> {
    let mut notes: Vec<Note> = request.routed_note().into_iter().collect();
    notes.extend(run.withheld.notes());
    notes.extend(run.stop.as_ref().map(Stop::note));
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
        let failed = format!("{} of {tried} page reads failed", coverage.pages_failed);
        notes.push(match &run.local_address_advice {
            Some(advice) => Note::new(
                note::READ_FAILED,
                format!("{failed}: {}", advice.reason),
                advice.next_step.clone(),
            ),
            None => Note::new(
                note::READ_FAILED,
                failed,
                "call scrape on a source whose page is failed to see its error, or read another source",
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
        "{verdict}: {count} sources, {read} pages read; cost: {} credits ({})",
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
