//! Tests for the ownserp help, version, completions, manual pages, and global flags.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failed setup step or expectation panics and fails the test"
)]

mod support;

use support::{isolated, ownserp, scratch_folder};

#[test]
fn version_prints_the_package_version() {
    let output = ownserp().arg("--version").output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        text.starts_with(&format!("OwnSERP {} (commit ", env!("CARGO_PKG_VERSION"))),
        "got: {text}"
    );
    assert_eq!(text.lines().count(), 1, "got: {text}");
}

#[test]
fn a_program_with_a_clean_environment_keeps_the_place_of_its_coverage_file() {
    let dir = scratch_folder("cli", "coverage-file");
    let command = isolated(&dir);
    let kept = command
        .get_envs()
        .find(|(name, _)| *name == "LLVM_PROFILE_FILE")
        .and_then(|(_, value)| value.map(std::ffi::OsStr::to_owned));
    assert_eq!(kept, std::env::var_os("LLVM_PROFILE_FILE"));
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
        .skip_while(|line| *line != "Search:")
        .take_while(|line| *line != "Global options:")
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
    assert!(text.contains("--json"), "search help lacks --json");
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
fn a_tool_help_names_its_price_its_rest_route_and_its_mcp_tool() {
    let output = ownserp().args(["search", "--help"]).output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        text.contains("\nREST: POST /v1/search\nMCP tool: search\n"),
        "{text}"
    );
    let short = ownserp().args(["search", "-h"]).output().expect("run");
    let short = String::from_utf8(short.stdout).expect("utf8");
    assert!(
        short.starts_with("Google web results (1 credit)\n"),
        "{short}"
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

const ESCAPE: &str = "\u{1b}[";

fn both_streams(output: &std::process::Output) -> String {
    support::text_of(output)
}

#[test]
fn the_color_flag_rules_the_output_the_help_and_the_errors() {
    let dir = scratch_folder("cli", "color");
    let shows_color = |words: &[&str], variables: &[(&str, &str)]| {
        let output = isolated(&dir)
            .envs(variables.iter().copied())
            .args(words)
            .output()
            .expect("run");
        both_streams(&output).contains(ESCAPE)
    };
    let commands: [&[&str]; 6] = [
        &["--help"],
        &["search", "-h"],
        &["config"],
        &["serve", "--htpp"],
        &["man", "nope"],
        &["audit", "verify"],
    ];
    for command in commands {
        let with = |flag: &'static str| [&[flag], command].concat();
        assert!(!shows_color(command, &[]), "{command:?} in a pipe");
        for setting in ["", "0"] {
            let unforced = [("CLICOLOR_FORCE", setting)];
            assert!(!shows_color(command, &unforced), "{command:?} {setting:?}");
        }
        assert!(shows_color(&with("--color=always"), &[]), "{command:?}");
        let forced = [("CLICOLOR_FORCE", "1")];
        assert!(shows_color(command, &forced), "{command:?} with the force");
        assert!(!shows_color(&with("--color=never"), &forced), "{command:?}");
        let refused = [("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")];
        assert!(!shows_color(command, &refused), "{command:?} with NO_COLOR");
        assert!(
            shows_color(&with("--color=always"), &refused),
            "{command:?} with the flag over NO_COLOR"
        );
    }
}

#[test]
fn a_pipe_is_never_wrapped_also_when_the_shell_exports_a_width() {
    let dir = scratch_folder("cli", "pipe-width");
    let run = |words: &[&str], columns: Option<&str>| {
        let mut command = isolated(&dir);
        if let Some(columns) = columns {
            command.env("COLUMNS", columns);
        }
        both_streams(&command.args(words).output().expect("run"))
    };
    for words in [
        &["--help"][..],
        &["audit", "verify"],
        &["config", "show"],
        &["serve", "--htpp"],
    ] {
        assert_eq!(run(words, Some("50")), run(words, None), "{words:?}");
    }
}

#[test]
fn raw_output_carries_no_escape_code_even_when_color_is_forced() {
    let dir = scratch_folder("cli", "raw-output");
    let commands: [&[&str]; 19] = [
        &["--version"],
        &["tools", "--json"],
        &["config", "show", "--json"],
        &["audit", "verify", "--json"],
        &["audit", "remove", "--json"],
        &["token", "list", "--json"],
        &["skill", "show"],
        &["skill", "auto-install", "status", "--json"],
        &["passage-model", "status", "--json"],
        &["passage-model", "sync", "--dry-run", "--json"],
        &["mcp-config", "--client", "cursor"],
        &["man"],
        &["man", "search"],
        &["man", "audit", "verify"],
        &["completions", "bash"],
        &["completions", "elvish"],
        &["completions", "fish"],
        &["completions", "powershell"],
        &["completions", "zsh"],
    ];
    for words in commands {
        let run = |flags: &[&str], force: Option<&str>| {
            let mut command = isolated(&dir);
            if let Some(force) = force {
                command.env("CLICOLOR_FORCE", force);
            }
            command
                .args(flags)
                .args(words)
                .output()
                .expect("run")
                .stdout
        };
        let plain = run(&[], None);
        assert!(!plain.is_empty(), "{words:?}");
        for forced in [run(&[], Some("1")), run(&["--color", "always"], None)] {
            assert!(!forced.contains(&0x1b), "{words:?}");
            assert_eq!(forced, plain, "{words:?}");
        }
    }
}

#[test]
fn a_command_line_mistake_names_the_tip_the_help_and_the_code() {
    let output = ownserp().args(["serve", "--htpp"]).output().expect("run");
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8(output.stderr).expect("utf8");
    assert!(
        text.starts_with("error: unexpected argument '--htpp' found\n  fix: "),
        "{text}"
    );
    assert!(text.contains("\n    ownserp serve --help\n"), "{text}");
    assert!(text.ends_with("  code: ownserp.bad_request\n"), "{text}");
}

#[cfg(unix)]
#[test]
fn a_reader_that_closes_early_is_no_failure() {
    for words in [&["man"][..], &["completions", "bash"], &["--help"]] {
        let (reader, writer) = std::io::pipe().expect("pipe");
        drop(reader);
        let output = ownserp().args(words).stdout(writer).output().expect("run");
        assert_eq!(output.status.code(), Some(0), "{words:?}");
        assert!(output.stderr.is_empty(), "{words:?}");
    }
}
