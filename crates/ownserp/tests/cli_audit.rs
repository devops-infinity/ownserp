//! Tests for the ownserp audit commands.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failed setup step or expectation panics and fails the test"
)]

mod support;

use support::{
    isolated, parse_json, profile_flags, run_in, scratch_folder, scratch_with_profile, seed_ledger,
    text_of,
};

#[test]
fn audit_verify_json_reports_a_missing_named_ledger() {
    let dir = scratch_folder("cli", "audit-json");
    let output = isolated(&dir)
        .args(["audit", "verify", "--json", "--ledger-file"])
        .arg(dir.join("calls.jsonl"))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let value = parse_json(&output.stdout);
    assert_eq!(value["verified"], false);
    assert_eq!(value["exists"], false);
}

#[test]
fn a_damaged_ledger_is_found_archived_and_replaced_by_a_fresh_chain() {
    let (dir, profile) = scratch_with_profile("journey-damaged");
    let path = seed_ledger(&dir.join("ledger"), 2);
    let original = std::fs::read_to_string(&path).expect("ledger text");
    let mut lines: Vec<String> = original.lines().map(str::to_owned).collect();
    lines[1] = lines[1].replacen("\"search\"", "\"scrape\"", 1);
    assert_ne!(lines[1], original.lines().nth(1).expect("second row"));
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).expect("damage");

    let verify = run_in(&dir, &profile, &["audit", "verify"]);
    assert_eq!(verify.status.code(), Some(1), "{}", text_of(&verify));
    assert!(
        text_of(&verify).contains("audit rotate --archive-damaged"),
        "{}",
        text_of(&verify)
    );

    let rotate = run_in(&dir, &profile, &["audit", "rotate", "--archive-damaged"]);
    assert_eq!(rotate.status.code(), Some(0), "{}", text_of(&rotate));
    assert!(
        text_of(&rotate).starts_with("Archived the ledger.\n  File: "),
        "{}",
        text_of(&rotate)
    );
    assert!(!path.exists());

    let again = run_in(&dir, &profile, &["audit", "verify"]);
    assert_eq!(again.status.code(), Some(0), "{}", text_of(&again));
    assert!(
        text_of(&again).contains("no ledger yet"),
        "{}",
        text_of(&again)
    );
}

#[test]
fn a_damaged_reservation_file_is_found_and_cleared() {
    let (dir, profile) = scratch_with_profile("journey-reservations");
    let path = seed_ledger(&dir.join("ledger"), 1);
    let board = path.with_file_name("calls.reservations.jsonl");
    std::fs::write(&board, "{\"owner\":").expect("damage");

    let verify = run_in(&dir, &profile, &["audit", "verify"]);
    assert_eq!(verify.status.code(), Some(1), "{}", text_of(&verify));
    assert!(
        text_of(&verify).contains("ownserp audit clear-reservations"),
        "{}",
        text_of(&verify)
    );

    let dry = run_in(&dir, &profile, &["audit", "clear-reservations"]);
    assert_eq!(dry.status.code(), Some(2), "{}", text_of(&dry));
    assert!(
        String::from_utf8_lossy(&dry.stdout).starts_with(&format!(
            "Would remove 1 file.\n  File: {}\n",
            board.display()
        )),
        "{}",
        text_of(&dry)
    );
    assert!(board.exists());

    let cleared = run_in(&dir, &profile, &["audit", "clear-reservations", "--yes"]);
    assert_eq!(cleared.status.code(), Some(0), "{}", text_of(&cleared));
    let text = text_of(&cleared);
    assert!(
        text.starts_with(&format!("Removed 1 file.\n  File: {}\n", board.display())),
        "{text}"
    );
    assert!(text.contains("next heartbeat"), "{text}");
    assert!(!board.exists());

    let again = run_in(&dir, &profile, &["audit", "verify"]);
    assert_eq!(again.status.code(), Some(0), "{}", text_of(&again));
}

#[test]
fn audit_remove_lists_first_and_deletes_only_with_yes() {
    let (dir, profile) = scratch_with_profile("journey-remove");
    let path = seed_ledger(&dir.join("ledger"), 1);

    let dry = run_in(&dir, &profile, &["audit", "remove"]);
    assert_eq!(dry.status.code(), Some(2), "{}", text_of(&dry));
    let listing = String::from_utf8_lossy(&dry.stdout).to_string();
    assert!(
        listing.contains(&format!("  File: {}\n", path.display())),
        "{listing}"
    );
    assert!(listing.starts_with("Would remove "), "{listing}");
    let advice = String::from_utf8_lossy(&dry.stderr).to_string();
    assert!(
        advice.starts_with("error: nothing was removed\n"),
        "{advice}"
    );
    assert!(
        advice.lines().any(|line| line
            .trim_start()
            .starts_with("ownserp audit remove --profile ")
            && line.ends_with(" --yes")),
        "{advice}"
    );
    assert!(path.exists(), "a dry run removed the ledger");

    let first = run_in(&dir, &profile, &["audit", "remove", "--yes"]);
    assert_eq!(first.status.code(), Some(0), "{}", text_of(&first));
    assert!(
        String::from_utf8_lossy(&first.stdout).contains(&format!("  File: {}\n", path.display())),
        "{}",
        text_of(&first)
    );
    assert!(!path.exists());

    let second = run_in(&dir, &profile, &["audit", "remove", "--yes"]);
    assert_eq!(second.status.code(), Some(0), "{}", text_of(&second));
    assert!(
        text_of(&second).contains("nothing to remove"),
        "{}",
        text_of(&second)
    );
    let empty = run_in(&dir, &profile, &["audit", "remove"]);
    assert_eq!(empty.status.code(), Some(0), "{}", text_of(&empty));
}

#[test]
fn audit_commands_never_read_tokens_or_the_key() {
    let (dir, profile) = scratch_with_profile("journey-ledger-only");
    let output = isolated(&dir)
        .env("SERPER_API_KEY", "two words")
        .env("OWNSERP_BEARER_TOKEN_FILE", dir.join("absent-tokens"))
        .args(["audit", "verify"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    assert!(
        text_of(&output).contains("no ledger yet"),
        "{}",
        text_of(&output)
    );
}

#[test]
fn rotating_twice_reports_that_nothing_is_left_to_rotate() {
    let (dir, profile) = scratch_with_profile("journey-rotate");
    seed_ledger(&dir.join("ledger"), 1);
    let first = run_in(&dir, &profile, &["audit", "rotate"]);
    assert_eq!(first.status.code(), Some(0), "{}", text_of(&first));
    let text = text_of(&first);
    assert!(text.contains("next write"), "{text}");
    assert!(text.contains("Windows"), "{text}");
    assert!(
        text.contains(
            "  Budget: The session budget counts per ledger chain, so the fresh chain starts the budget at zero.\n"
        ),
        "{text}"
    );
    let second = run_in(&dir, &profile, &["audit", "rotate"]);
    assert_eq!(second.status.code(), Some(1), "{}", text_of(&second));
}

#[test]
fn a_rotation_preview_and_every_change_answer_in_json() {
    let (dir, profile) = scratch_with_profile("audit-json-changes");
    let path = seed_ledger(&dir.join("ledger"), 2);
    let planned = run_in(&dir, &profile, &["audit", "rotate", "--dry-run", "--json"]);
    assert_eq!(planned.status.code(), Some(0), "{}", text_of(&planned));
    let value = parse_json(&planned.stdout);
    assert_eq!(value["dryRun"], true, "{value}");
    assert_eq!(value["rows"], 2, "{value}");
    assert!(value["archive"].is_null(), "{value}");
    assert!(path.exists(), "a preview archives nothing");
    let done = run_in(&dir, &profile, &["audit", "rotate", "--json"]);
    let value = parse_json(&done.stdout);
    assert_eq!(value["dryRun"], false, "{value}");
    assert!(value["archive"].is_string(), "{value}");
    assert!(!path.exists());
    let listed = run_in(&dir, &profile, &["audit", "remove", "--json"]);
    assert_eq!(listed.status.code(), Some(2), "{}", text_of(&listed));
    let value = parse_json(&listed.stdout);
    assert_eq!(value["removed"].as_array().map(Vec::len), Some(0));
    assert_ne!(value["wouldRemove"].as_array().map(Vec::len), Some(0));
}

#[test]
fn audit_verify_with_a_relative_ledger_dir_fails_with_a_message() {
    let (dir, profile) = scratch_with_profile("audit-relative-ledger");
    let output = isolated(&dir)
        .env("OWNSERP_LEDGER_DIR", "relative/ledger")
        .args(["audit", "verify", "--profile"])
        .arg(&profile)
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1), "{}", text_of(&output));
    let text = text_of(&output);
    assert!(text.contains("relative/ledger"), "{text}");
    assert!(text.contains("must be an absolute path"), "{text}");
}
