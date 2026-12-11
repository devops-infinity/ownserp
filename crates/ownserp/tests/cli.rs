//! Tests for the ownserp help, version, completions, manual pages, and global flags.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failed setup step or expectation panics and fails the test"
)]

mod support;

use support::ownserp;

#[test]
fn version_prints_the_package_version() {
    let output = ownserp().arg("--version").output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "got: {text}");
}

#[test]
fn a_subcommand_accepts_version_too() {
    let output = ownserp()
        .args(["serve", "--version"])
        .output()
        .expect("run");
    assert!(output.status.success());
}

fn listed_commands(help: &str) -> Vec<&str> {
    help.lines()
        .skip_while(|line| *line != "Commands:")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|entry| !entry.starts_with(' '))
        .filter_map(|entry| entry.split_whitespace().next())
        .collect()
}

#[test]
fn help_lists_every_subcommand() {
    let output = ownserp().arg("--help").output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    let listed = listed_commands(&text);
    for name in ["serve", "doctor", "config", "audit", "completions", "man"] {
        assert!(listed.contains(&name), "{name} is missing from {listed:?}");
    }
}

#[test]
fn completions_are_generated_for_bash() {
    let output = ownserp()
        .args(["completions", "bash"])
        .output()
        .expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(text.contains("ownserp"));
}

#[test]
fn the_manual_page_is_generated() {
    let output = ownserp().arg("man").output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(text.contains(".TH"));
}

#[test]
fn an_unknown_flag_is_a_usage_error() {
    let output = ownserp().args(["serve", "--bogus"]).output().expect("run");
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn a_missing_subcommand_is_a_usage_error() {
    let output = ownserp().output().expect("run");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn help_lists_every_registry_tool_as_a_command() {
    let output = ownserp().arg("--help").output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    let listed = listed_commands(&text);
    for spec in ownserp_core::SPECS {
        assert!(
            listed.contains(&spec.name),
            "{} is missing from {listed:?}",
            spec.name
        );
    }
}

#[test]
fn a_tool_help_lists_its_schema_flags() {
    let output = ownserp().args(["search", "--help"]).output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    for flag in [
        "--num",
        "--gl",
        "--args",
        "--summary",
        "--profile",
        "--ledger-dir",
    ] {
        assert!(text.contains(flag), "{flag} is missing from search help");
    }
    assert!(!text.contains("--json"), "search help still lists --json");
}

#[test]
fn a_search_without_a_query_is_a_usage_error() {
    let output = ownserp().arg("search").output().expect("run");
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn the_completions_list_the_tool_commands() {
    let output = ownserp()
        .args(["completions", "bash"])
        .output()
        .expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(text.contains("autocomplete"));
}

#[test]
fn a_tool_help_ends_with_its_rest_route_and_mcp_tool() {
    let output = ownserp().args(["search", "--help"]).output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        text.trim_end()
            .ends_with("REST: POST /v1/search\nMCP tool: search"),
        "{text}"
    );
}

#[test]
fn a_subcommand_has_its_own_manual_page() {
    let output = ownserp().args(["man", "serve"]).output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(text.contains(".TH ownserp-serve "), "{text}");
    assert!(text.contains("token\\-store"), "{text}");
    let page = ownserp()
        .args(["man", "token", "create"])
        .output()
        .expect("run");
    assert!(page.status.success());
    let text = String::from_utf8(page.stdout).expect("utf8");
    assert!(text.contains("expires\\-in\\-days"), "{text}");
    let unknown = ownserp().args(["man", "nope"]).output().expect("run");
    assert_eq!(unknown.status.code(), Some(2));
}

#[test]
fn the_completions_help_says_where_each_shell_reads() {
    let output = ownserp()
        .args(["completions", "--help"])
        .output()
        .expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
        assert!(
            text.contains(&format!("ownserp completions {shell}")),
            "{shell}"
        );
    }
}

#[test]
fn the_log_flags_are_global_and_exclusive() {
    let quiet = ownserp().args(["-q", "man"]).output().expect("run");
    assert!(quiet.status.success());
    let level = ownserp()
        .args(["man", "--log-level", "trace"])
        .output()
        .expect("run");
    assert!(level.status.success());
    let both = ownserp().args(["-v", "-q", "man"]).output().expect("run");
    assert_eq!(both.status.code(), Some(2));
    let bad = ownserp()
        .args(["--log-level", "loud", "man"])
        .output()
        .expect("run");
    assert_eq!(bad.status.code(), Some(2));
}
