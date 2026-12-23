use std::path::Path;

use super::*;
use crate::scratch_dir::ScratchDir;

fn everything(_: &str) -> bool {
    true
}

fn told(sessions: &Sessions, ledger_dir: &Path, caller: Option<&str>) -> Vec<Problem> {
    sessions.take_news(ledger_dir, caller, &everything)
}

fn codes(problems: &[Problem]) -> Vec<&str> {
    problems
        .iter()
        .map(|problem| problem.code.as_str())
        .collect()
}

#[test]
fn a_failure_and_its_end_are_each_told_once_and_a_new_session_hears_of_it_again() {
    let scratch = ScratchDir::new("work-once");
    let sessions = Sessions::default();
    let report = Report::ledger();
    for _ in 0..3 {
        note_failure(
            &scratch,
            &report,
            "no space left for /home/someone/calls.jsonl",
        );
    }
    let problems = told(&sessions, &scratch, Some("alpha"));
    assert_eq!(codes(&problems), ["ledger.unwritten"]);
    assert_eq!(
        (problems[0].level, problems[0].count),
        (ProblemLevel::Failed, 3)
    );
    assert!(problems[0].is_open);
    let line = problems[0].line();
    assert!(!line.contains("/home/"), "{line}");
    for part in [
        "failed: ledger.unwritten",
        "3 times",
        "Effect: ",
        "Fix (operator): ",
    ] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert!(told(&sessions, &scratch, Some("alpha")).is_empty());
    assert_eq!(told(&sessions, &scratch, None).len(), 1);
    sessions.begin(Some("alpha"));
    assert_eq!(told(&sessions, &scratch, Some("alpha")).len(), 1);
    note_success(&scratch, &[report]);
    let over = told(&sessions, &scratch, Some("alpha"));
    assert_eq!(over[0].level, ProblemLevel::Recovered);
    assert!(told(&sessions, &scratch, Some("alpha")).is_empty());
    assert!(
        told(&sessions, &scratch, Some("beta")).is_empty(),
        "who never heard of the failure is not told of its end"
    );
    assert!(!recorded_problems(&scratch)[0].is_open);
}

#[test]
fn another_cause_of_a_known_failure_is_told_again() {
    let scratch = ScratchDir::new("work-cause");
    let sessions = Sessions::default();
    note_failure(
        &scratch,
        &Report::ledger(),
        "the reservation file is a folder",
    );
    assert_eq!(told(&sessions, &scratch, None).len(), 1);
    note_failure(
        &scratch,
        &Report::ledger(),
        "the reservation file is a folder",
    );
    assert!(told(&sessions, &scratch, None).is_empty());
    note_failure(&scratch, &Report::ledger(), "no space left");
    let again = told(&sessions, &scratch, None);
    assert!(again[0].message.contains("no space left"), "{again:?}");
    assert_eq!(again[0].count, 3);
}

#[test]
fn a_restarted_process_still_tells_what_happened_and_the_file_is_owner_only() {
    let scratch = ScratchDir::new("work-disk");
    note_failure(&scratch, &Report::serper_credits(), "none left");
    let path = store::states_path(&scratch);
    let text = std::fs::read_to_string(&path).expect("the states are on disk");
    assert!(text.contains("serper.no_credits"), "{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let problems = told(&Sessions::default(), &scratch, None);
    let call = problems[0].next_call.as_ref().expect("a typed next call");
    assert_eq!(call.tool, "usage");
    assert_eq!(call.arguments["live"], true);
    let without = Sessions::default().take_news(&scratch, Some("beta"), &|_| false);
    assert!(without.iter().all(|problem| problem.next_call.is_none()));
}

fn end_process_of(ledger_dir: &Path) {
    let path = store::states_path(ledger_dir);
    let run = store::own_run(ledger_dir).expect("a mark");
    let text = std::fs::read_to_string(&path).expect("states");
    std::fs::write(&path, text.replace(&run, "00000000deadbeef")).expect("a dead process");
}

#[test]
fn a_running_call_of_a_killed_process_is_cut_off_and_told_to_its_caller_once() {
    let scratch = ScratchDir::new("work-killed");
    let sessions = Sessions::default();
    let call = PaidCall::new(&scratch, "research", Some("alpha"));
    call.send(1);
    call.send(10);
    assert_eq!(running_calls(&scratch, Some("alpha")).len(), 1);
    assert!(running_calls(&scratch, Some("beta")).is_empty());
    assert!(told(&sessions, &scratch, Some("alpha")).is_empty());
    end_process_of(&scratch);
    mark_cut_off_work(&scratch);
    assert!(told(&sessions, &scratch, Some("beta")).is_empty());
    let problems = told(&sessions, &scratch, Some("alpha"));
    assert_eq!(codes(&problems), ["call.cut_off"]);
    assert!(
        problems[0].message.contains(
            "its ownserp process ended, after 2 paid requests; the ledger counts at most 11 credits for it"
        ),
        "{problems:?}"
    );
    sessions.begin(Some("alpha"));
    assert!(told(&sessions, &scratch, Some("alpha")).is_empty(), "once");
    call.end(CallEnd::Answered);
}

#[test]
fn an_answered_call_leaves_nothing_and_a_dropped_one_is_cut_off() {
    let scratch = ScratchDir::new("work-dropped");
    let answered = PaidCall::new(&scratch, "search", None);
    answered.send(1);
    answered.end(CallEnd::Answered);
    assert!(recorded_problems(&scratch).is_empty());
    drop(PaidCall::new(&scratch, "search", None));
    assert!(recorded_problems(&scratch).is_empty(), "nothing was sent");
    let free = PaidCall::new(&scratch, "search", None);
    free.send(1);
    free.settle(1, 0);
    drop(free);
    assert!(recorded_problems(&scratch).is_empty(), "it cost nothing");
    let dropped = PaidCall::new(&scratch, "search", None);
    dropped.send(1);
    drop(dropped);
    assert_eq!(codes(&recorded_problems(&scratch)), ["call.cut_off"]);
}

#[test]
fn rows_that_wait_in_a_process_that_dies_are_named_with_their_credits() {
    let scratch = ScratchDir::new("work-rows");
    note_waiting_rows(&scratch, || (2, 11));
    assert!(recorded_problems(&scratch).is_empty(), "they still wait");
    assert!(running_calls(&scratch, None).is_empty(), "no call runs");
    end_process_of(&scratch);
    let problems = told(&Sessions::default(), &scratch, None);
    assert_eq!(codes(&problems), ["ledger.rows_lost"]);
    assert_eq!(problems[0].level, ProblemLevel::DataLost);
    assert!(
        problems[0]
            .message
            .starts_with("missing from the ledger: 2 calls with 11 credits"),
        "{problems:?}"
    );
    let written = ScratchDir::new("work-rows-written");
    note_waiting_rows(&written, || (2, 11));
    note_waiting_rows(&written, || (0, 0));
    end_process_of(&written);
    assert!(recorded_problems(&written).is_empty());
}

#[test]
fn a_damaged_file_is_moved_aside_and_a_newer_one_is_left_alone() {
    let scratch = ScratchDir::new("work-damaged");
    note_failure(&scratch, &Report::refused_api_key(), "status 401");
    let path = store::states_path(&scratch);
    std::fs::write(&path, "{broken").expect("damage");
    note_failure(&scratch, &Report::ledger(), "no space");
    let kept = recorded_problems(&scratch);
    assert_eq!(codes(&kept), ["file.moved_aside", "ledger.unwritten"]);
    let scratch = ScratchDir::new("work-newer");
    note_failure(&scratch, &Report::refused_api_key(), "status 401");
    let path = store::states_path(&scratch);
    let newer = r#"{"v":9,"states":{"x":{"other":1}}}"#;
    std::fs::write(&path, newer).expect("a newer file");
    note_failure(&scratch, &Report::ledger(), "no space");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), newer);
    let in_memory = recorded_problems(&scratch);
    assert_eq!(
        codes(&in_memory),
        ["ledger.unwritten", "problem_list.unsaved"],
        "kept in memory, and the list itself is a problem"
    );
}

#[cfg(unix)]
#[test]
fn problems_that_cannot_be_written_stay_in_memory_until_they_can() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = ScratchDir::new("work-unwritable");
    note_failure(&scratch, &Report::refused_api_key(), "status 401");
    let path = store::states_path(&scratch);
    let folder = path.parent().expect("folder").to_path_buf();
    let chmod = |mode: u32| {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    chmod(0o500);
    note_failure(&scratch, &Report::ledger(), "read-only");
    chmod(0o700);
    let on_disk = std::fs::read_to_string(&path).expect("states");
    if on_disk.contains("read-only") {
        return;
    }
    assert!(codes(&recorded_problems(&scratch)).contains(&"problem_list.unsaved"));
    note_failure(&scratch, &Report::serper_credits(), "none left");
    let on_disk = std::fs::read_to_string(&path).expect("states");
    assert!(on_disk.contains("read-only"), "saved with the next change");
    let list = recorded_problems(&scratch)
        .into_iter()
        .find(|problem| problem.code == "problem_list.unsaved")
        .expect("the list");
    assert!(!list.is_open, "{list:?}");
}

#[test]
fn a_known_failure_of_another_process_counts_once_for_its_time() {
    let scratch = ScratchDir::new("work-download");
    let report = Report::passage_model();
    let failed_at = unix_now() + 5;
    for _ in 0..3 {
        note_failure_at(&scratch, &report, "no route", failed_at);
    }
    assert_eq!(recorded_problems(&scratch)[0].count, 1);
    note_failure_at(&scratch, &report, "no route", failed_at + 1);
    assert_eq!(recorded_problems(&scratch)[0].count, 2);
}

#[test]
fn a_caller_sees_its_own_entry_and_the_operator_sees_all() {
    let scratch = ScratchDir::new("work-usage");
    note_failure(&scratch, &Report::ledger(), "no space");
    note_failure(
        &scratch,
        &Report::caller_entry("alpha"),
        "it is not an object",
    );
    let seen = |caller| problems_for(&scratch, caller, &everything).len();
    assert_eq!(seen(Some("beta")), 1);
    assert_eq!(seen(Some("alpha")), 2);
    assert_eq!(seen(None), 2);
}

#[test]
fn a_full_list_drops_what_is_over_before_what_is_open() {
    let scratch = ScratchDir::new("work-full");
    note_failure(&scratch, &Report::ledger(), "no space");
    for index in 0..260 {
        let report = Report::new(&INTERNAL_ERROR, "").at_place(&format!("place {index}"));
        store::change(&scratch, false, |states| {
            let mut entry = Entry::new(&report, WorkState::Happened, "it broke", unix_now());
            entry.happen(unix_now());
            states.insert(report.key.clone(), entry);
            Some(())
        });
    }
    let kept = recorded_problems(&scratch);
    assert_eq!(kept.len(), 256);
    assert!(
        kept.iter()
            .any(|problem| problem.code == "ledger.unwritten")
    );
}

#[test]
fn the_opening_names_two_open_problems_and_counts_the_rest() {
    let scratch = ScratchDir::new("work-opening");
    assert_eq!(opening_problems(&scratch, None, &everything), None);
    note_failure(&scratch, &Report::refused_api_key(), "status 401");
    note_failure(&scratch, &Report::serper(), "it answered 502");
    note_event(
        &scratch,
        &Report::new(&LEDGER_ROW_CUT, ""),
        "the last row was removed",
    );
    let text = opening_problems(&scratch, None, &everything).expect("open problems");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert!(lines[1].contains("data_lost: ledger.row_cut"), "{text}");
    assert_eq!(lines[3], "- and 1 more");
}

#[test]
fn a_shell_command_says_an_open_problem_once_an_hour_and_its_end_once() {
    let scratch = ScratchDir::new("work-shell");
    let say = || Listener::Shell.take_news(&scratch, None, &everything).len();
    note_failure(&scratch, &Report::ledger(), "no space");
    assert_eq!((say(), say()), (1, 0));
    note_success(&scratch, &[Report::ledger()]);
    assert_eq!((say(), say()), (1, 0));
}
