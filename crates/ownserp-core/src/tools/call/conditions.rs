use std::path::Path;
use std::time::Duration;

use super::ToolContext;
use crate::client::Standing;
use crate::cost::Endpoint;
use crate::file_safety::take_shared_files;
use crate::outbound::Route;
use crate::projection::AnswerForm;
use crate::response::{Note, note};
use crate::work_states::{self, FILE_WAS_SHARED, LEDGER_UNWRITTEN, Report, SERPER_UNKNOWN_FORM};

const NO_DIRECT_CONNECTION: &str = "no direct connection could be made";
const NO_CREDITS: &str = "Serper says that the account has no credits left";
const LEDGER_HELD: &str =
    "another process holds the ledger, so the rows of finished calls wait in memory";
const HELD_TOO_LONG: Duration = Duration::from_secs(10);

/// Brings the problem list in line with what the calls so far showed; reads and writes files.
pub(crate) fn note_conditions(context: &ToolContext) {
    note_ledger(context);
    context.hash_key.settle();
    let ledger_dir = context.settings.ledger_dir();
    match context.client.take_route_news() {
        Some(Route::Proxy) => work_states::note_failure(
            ledger_dir,
            &Report::direct_connection(),
            NO_DIRECT_CONNECTION,
        ),
        Some(Route::Direct) => {
            work_states::note_success(ledger_dir, &[Report::direct_connection()]);
        }
        None => {}
    }
    note_standing(context);
    note_missing_key(context);
    note_shared_files(ledger_dir);
    // A test server stands in for Serper only in tests, which never look at the real model folder.
    if context.client.calls_serper()
        && let Ok(directory) = crate::passage_model::research_directory()
    {
        crate::passage_model::note_download_state(&directory, ledger_dir);
    }
}

/// Keeps that the answers of one address have an unknown form, or that they read again.
pub(super) async fn note_form(context: &ToolContext, endpoint: Endpoint, form: &AnswerForm) {
    let report = Report::new(&SERPER_UNKNOWN_FORM, "").at_place(endpoint.path());
    let cause = match &form.fault {
        Some(fault) => Some(fault.cause.clone()),
        None if form.row_count > 0 && form.incomplete_count == form.row_count => Some(format!(
            "no row in Serper's answer of {} has the fields of a result",
            endpoint.path()
        )),
        None if form.row_count == 0 => return,
        None => None,
    };
    let ledger_dir = context.settings.ledger_dir().to_path_buf();
    let noted = tokio::task::spawn_blocking(move || match cause {
        Some(cause) => work_states::note_failure(&ledger_dir, &report, &cause),
        None => work_states::note_success(&ledger_dir, &[report]),
    });
    if let Err(error) = noted.await {
        tracing::warn!(%error, "the task that keeps the form of an answer failed");
    }
}

/// What the form of an answer means for its reader.
pub(super) fn form_notes(tool: &str, form: &AnswerForm) -> Vec<Note> {
    let mut notes = Vec::new();
    if let Some(fault) = &form.fault {
        notes.push(Note::new(
            note::UNKNOWN_FORM,
            fault.message(),
            format!(
                "do not report that nothing was found; use another source, tell the user, and look for a newer release with ownserp update, because another {tool} call is paid again"
            ),
        ));
    }
    if form.incomplete_count > 0 {
        notes.push(Note::new(
            note::ROWS_INCOMPLETE,
            format!(
                "{} of {} rows came without a field that a result needs, such as its title or link",
                form.incomplete_count, form.row_count
            ),
            "use the other rows, and pass fields full to see every field that Serper sent",
        ));
    }
    notes
}

fn note_standing(context: &ToolContext) {
    let ledger_dir = context.settings.ledger_dir();
    let key = Report::refused_api_key();
    match context.client.take_standing_news() {
        Some(Standing::KeyRefused(status)) => {
            work_states::note_success(ledger_dir, &[Report::serper()]);
            work_states::note_failure(
                ledger_dir,
                &key,
                &format!("Serper refused it with status {status}"),
            );
        }
        Some(Standing::NoCredits) => {
            work_states::note_success(ledger_dir, &[key, Report::serper()]);
            work_states::note_failure(ledger_dir, &Report::serper_credits(), NO_CREDITS);
        }
        Some(Standing::Failing(cause)) => {
            work_states::note_failure(ledger_dir, &Report::serper(), &cause);
        }
        Some(Standing::Working) => work_states::note_success(
            ledger_dir,
            &[key, Report::serper_credits(), Report::serper()],
        ),
        None => {}
    }
}

/// Ends the open ledger problem once the ledger works again, also when no call follows.
pub(crate) fn settle_ledger_problem(context: &ToolContext) {
    let ledger_dir = context.settings.ledger_dir();
    if context.ledger.healthy()
        && work_states::open_problem(ledger_dir, LEDGER_UNWRITTEN.code(), &|_| false).is_some()
    {
        note_ledger(context);
    }
}

/// Tells which files other users could read or write until ownserp closed them.
pub(crate) fn note_shared_files(ledger_dir: &Path) {
    for label in take_shared_files() {
        work_states::note_event(
            ledger_dir,
            &Report::new(&FILE_WAS_SHARED, "").at_place(&label),
            &format!("other users of this machine could read or write {label}"),
        );
    }
}

fn note_missing_key(context: &ToolContext) {
    let ledger_dir = context.settings.ledger_dir();
    let report = Report::unusable_api_key();
    match context.client.key_problem() {
        Some(problem) => work_states::note_condition(ledger_dir, &report, &problem),
        None => work_states::note_success(ledger_dir, &[report]),
    }
}

fn note_ledger(context: &ToolContext) {
    let ledger_dir = context.settings.ledger_dir();
    // Settings that cannot be used name no ledger folder, and their own problem already says so.
    if ledger_dir.as_os_str().is_empty() {
        return;
    }
    let ledger = &context.ledger;
    ledger.tell_waiting_rows();
    if ledger.healthy() {
        if ledger.has_written() {
            work_states::note_success(ledger_dir, &[Report::ledger()]);
        }
    } else {
        let cause = ledger.last_fault();
        let cause = cause.as_deref().unwrap_or("its last write failed");
        work_states::note_failure(ledger_dir, &Report::ledger(), cause);
    }
    let waits_long = ledger
        .queued_oldest_secs()
        .is_some_and(|age| age >= HELD_TOO_LONG.as_secs());
    if ledger.healthy() && waits_long {
        work_states::note_condition(ledger_dir, &Report::ledger_busy(), LEDGER_HELD);
    } else if ledger.queued() == 0 {
        work_states::note_success(ledger_dir, &[Report::ledger_busy()]);
    }
}
