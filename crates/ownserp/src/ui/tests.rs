use std::ffi::OsString;
use std::io;
use std::path::Path;

use anstream::ColorChoice;

use super::stream::{choose_width, settle, settled_color};
use super::text::{clean, columns, wrap};
use super::*;

fn sample_report() -> Report {
    let check = |status: Status, name: &str, value: &str| Check {
        status,
        name: name.to_owned(),
        value: value.to_owned(),
    };
    let section = |heading: &'static str, checks: Vec<Check>, note: &str| Section {
        heading,
        checks,
        note: note.to_owned(),
    };
    Report {
        title: "sample 1.0.0 doctor".to_owned(),
        sections: vec![
            section(
                "Setup",
                vec![
                    check(
                        Status::Ok,
                        "profile file",
                        "/home/sam/.config/sample/profiles.toml",
                    ),
                    check(
                        Status::Failed,
                        "connection",
                        "app at 127.0.0.1:6543 did not answer",
                    ),
                ],
                "",
            ),
            section("Tools", Vec::new(), ""),
            section(
                "Agent skill",
                vec![
                    check(Status::Warning, "claude", "differs from this build"),
                    check(Status::Ok, "agents", ""),
                ],
                "No folder here for: commandcode, and nothing was checked there.",
            ),
        ],
        not_run: vec![
            "TLS".to_owned(),
            "server version".to_owned(),
            "role".to_owned(),
        ],
        not_run_reason: "the connection failed".to_owned(),
        problems: vec![
            (
                Status::Failed,
                Problem {
                    what: "the server could not be reached".to_owned(),
                    causes: vec![
                        "error connecting to server".to_owned(),
                        "connection refused".to_owned(),
                    ],
                    tried: vec![
                        "127.0.0.1:6543 as app".to_owned(),
                        "[::1]:6543 as app".to_owned(),
                    ],
                    fix:
                        "Start the server on that port, or pass the port that it really listens on:"
                            .to_owned(),
                    commands: vec![
                        "sample doctor --database app --host 127.0.0.1 --port 5432 --format json"
                            .to_owned(),
                    ],
                    code: "connect.failed".to_owned(),
                    ..Problem::default()
                },
            ),
            (
                Status::Warning,
                Problem {
                    what: "the claude copy of the skill is not this build's copy".to_owned(),
                    file: "/home/sam/.claude/skills/sample/SKILL.md".to_owned(),
                    fix: "Replace it:".to_owned(),
                    commands: vec!["sample skill install --to claude --force".to_owned()],
                    ..Problem::default()
                },
            ),
        ],
        result: Status::Failed,
    }
}

fn sample_record() -> Vec<(&'static str, Vec<Row>)> {
    vec![
        (
            "Connection",
            vec![
                Row::new("database", "app").with_source("flag"),
                Row::new(
                    "allowed hosts",
                    "localhost, 127.0.0.1, db.example.com, api.example.com",
                )
                .with_source("environment"),
                Row::path(
                    "config file",
                    Path::new("/home/sam/My Files/a long folder/sample/profiles.toml"),
                )
                .with_source("built-in default"),
            ],
        ),
        (
            "Limits",
            vec![Row::new("row cap", "100").with_source("profile")],
        ),
    ]
}

fn sample_rows() -> Vec<Vec<String>> {
    [
        ["search", "1 credit", "Google web results for one question"],
        [
            "scrape",
            "2 to 10 credits",
            "The readable text of one public page, without its menus",
        ],
        ["\u{ff21}\u{ff22}", "3 credits", "Google maps results"],
    ]
    .iter()
    .map(|row| row.iter().map(|cell| (*cell).to_owned()).collect())
    .collect()
}

fn drawn(width: Option<usize>, draw: impl FnOnce(&mut Page)) -> String {
    let mut page = Page::new(width);
    draw(&mut page);
    page.finish()
}

fn plain(text: &str) -> String {
    anstream::adapter::strip_str(text).to_string()
}

fn every_shape(width: Option<usize>) -> Vec<(&'static str, String)> {
    vec![
        ("report", drawn(width, |page| page.report(&sample_report()))),
        ("record", drawn(width, |page| page.record(&sample_record()))),
        (
            "list",
            drawn(width, |page| {
                page.table(0, &["Tool", "Price", "Purpose"], &sample_rows())
            }),
        ),
        (
            "change",
            drawn(width, |page| {
                page.change(
                    "Replaced the claude copy of the sample skill.",
                    vec![
                        Row::path(
                            "File",
                            Path::new("/home/sam/.claude/skills/sample/SKILL.md"),
                        ),
                        Row::new("Next", "restart the client so that it reads the new copy."),
                    ],
                );
            }),
        ),
        (
            "error",
            drawn(width, |page| {
                if let Some((_, problem)) = sample_report().problems.first() {
                    page.error(problem);
                }
            }),
        ),
        (
            "empty",
            drawn(width, |page| {
                page.sentence("No profile is stored yet, so there is nothing to show.");
                page.sentence("Write a first one:");
                page.command(2, "sample config init");
            }),
        ),
    ]
}

#[test]
fn every_shape_is_pinned_at_80_and_40_columns_and_without_a_terminal() {
    for (label, width) in [("80", Some(80)), ("40", Some(40)), ("pipe", None)] {
        let shown: Vec<String> = every_shape(width)
            .iter()
            .map(|(name, text)| format!("===== {name} =====\n{}", plain(text)))
            .collect();
        insta::assert_snapshot!(format!("shapes-{label}"), shown.join("\n"));
    }
}

#[test]
fn the_colored_shapes_are_pinned() {
    let shown: Vec<String> = every_shape(Some(80))
        .iter()
        .map(|(name, text)| format!("===== {name} =====\n{}", text.replace('\u{1b}', "ESC")))
        .collect();
    insta::assert_snapshot!("shapes-color", shown.join("\n"));
}

#[test]
fn no_width_loses_a_word_and_every_width_says_the_same_words() {
    let words = |text: &str| -> Vec<String> {
        let mut words: Vec<String> = plain(text).split_whitespace().map(str::to_owned).collect();
        words.sort_unstable();
        words
    };
    for ((name, wide), (_, narrow)) in every_shape(None).iter().zip(every_shape(Some(40))) {
        if !["list", "record"].contains(name) {
            assert_eq!(words(wide), words(&narrow), "{name}");
        }
        for word in words(wide) {
            let is_first_header = *name == "list" && word == "Tool";
            let is_found = plain(&narrow).to_lowercase().contains(&word.to_lowercase());
            assert!(is_found || is_first_header, "{name} lost {word}");
        }
    }
}

#[test]
fn a_line_is_longer_than_the_width_only_for_one_path_or_one_command() {
    for width in [40, 60, 80, 120] {
        for (name, text) in every_shape(Some(width)) {
            for line in plain(&text).lines().filter(|line| columns(line) > width) {
                let rest = line.trim_start();
                let is_whole = rest.starts_with("sample ") || rest.contains("/home/sam/");
                assert!(is_whole, "{name} at {width}: {line}");
            }
        }
    }
}

#[test]
fn a_command_stands_alone_on_its_line_at_any_width() {
    let command = "sample doctor --database app --host 127.0.0.1 --port 5432 --format json";
    for width in [Some(40), Some(80), None] {
        let text = plain(&drawn(width, |page| page.report(&sample_report())));
        assert!(text.lines().any(|line| line.trim() == command), "{text}");
    }
}

#[test]
fn wrapping_counts_display_columns_and_keeps_inner_spaces() {
    assert_eq!(
        wrap("one two three", Some(7), Some(5)),
        ["one two", "three"]
    );
    assert_eq!(
        wrap(
            "\u{ff21}\u{ff22} \u{ff21}\u{ff22} \u{ff21}\u{ff22}",
            Some(9),
            Some(9)
        ),
        ["\u{ff21}\u{ff22} \u{ff21}\u{ff22}", "\u{ff21}\u{ff22}"]
    );
    assert_eq!(wrap("a  b", Some(9), Some(9)), ["a  b"]);
    assert_eq!(wrap("unbreakable", Some(3), Some(3)), ["unbreakable"]);
    assert_eq!(wrap("one two", None, None), ["one two"]);
    assert_eq!(wrap("", Some(9), Some(9)), [""]);
}

#[test]
fn text_from_outside_cannot_color_move_or_reorder_the_output() {
    assert_eq!(clean("a\u{1b}[31mb\u{1b}[0m\u{7}c"), "abc");
    assert_eq!(clean("one\r\ntwo\tthree"), "one  two three");
    assert_eq!(clean("safe\u{202e}txt.exe\u{2066}"), "safetxt.exe");
    let forged = "app\nResult: ok. 9 ok.\u{1b}[2J";
    let text = drawn(Some(80), |page| {
        page.error(&Problem {
            what: forged.to_owned(),
            file: forged.to_owned(),
            causes: vec![forged.to_owned()],
            commands: vec![forged.to_owned()],
            ..Problem::default()
        });
        page.record(&[("", vec![Row::new("name", forged).with_source(forged)])]);
        page.table(0, &[], &[vec![forged.to_owned(), forged.to_owned()]]);
    });
    assert!(!plain(&text).contains("[2J"), "{text}");
    assert!(
        !text.lines().any(|line| line.starts_with("Result:")),
        "{text}"
    );
}

#[test]
fn the_color_flag_wins_then_no_color_then_the_force_then_a_dumb_terminal() {
    let choose = |requested: ColorWhen, set: &[(&str, &str)]| {
        choose_color(requested, |name| {
            set.iter()
                .find(|(found, _)| *found == name)
                .map(|(_, setting)| (*setting).to_owned())
        })
    };
    let everything = [("NO_COLOR", "1"), ("CLICOLOR_FORCE", "1"), ("TERM", "dumb")];
    assert_eq!(choose(ColorWhen::Always, &everything), ColorChoice::Always);
    assert_eq!(
        choose(ColorWhen::Never, &[("CLICOLOR_FORCE", "1")]),
        ColorChoice::Never
    );
    assert_eq!(choose(ColorWhen::Auto, &everything), ColorChoice::Never);
    let forced = [("NO_COLOR", ""), ("CLICOLOR_FORCE", "1"), ("TERM", "dumb")];
    assert_eq!(choose(ColorWhen::Auto, &forced), ColorChoice::Always);
    for unforced in ["", "0"] {
        let set = [("CLICOLOR_FORCE", unforced), ("TERM", "xterm")];
        assert_eq!(choose(ColorWhen::Auto, &set), ColorChoice::Auto);
        let dumb = [("CLICOLOR_FORCE", unforced), ("TERM", "dumb")];
        assert_eq!(choose(ColorWhen::Auto, &dumb), ColorChoice::Never);
    }
    assert_eq!(
        choose(ColorWhen::Auto, &[("TERM", "xterm")]),
        ColorChoice::Auto
    );
}

#[test]
fn an_open_color_choice_follows_the_terminal_and_nothing_else() {
    for (chosen, is_terminal, settled) in [
        (ColorChoice::Auto, true, ColorChoice::Always),
        (ColorChoice::Auto, false, ColorChoice::Never),
        (ColorChoice::Always, false, ColorChoice::Always),
        (ColorChoice::Never, true, ColorChoice::Never),
    ] {
        assert_eq!(settled_color(chosen, is_terminal), settled, "{chosen:?}");
    }
}

#[test]
fn the_width_variable_counts_only_on_a_terminal_that_reports_no_size() {
    assert_eq!(choose_width(false, None, Some("50")), None);
    assert_eq!(choose_width(false, None, None), None);
    assert_eq!(choose_width(true, Some(80), Some("50")), Some(80));
    assert_eq!(choose_width(true, None, Some("50")), Some(50));
    assert_eq!(choose_width(true, None, Some("wide")), None);
    assert_eq!(choose_width(true, None, Some("0")), None);
    assert_eq!(choose_width(true, None, None), None);
}

#[test]
fn a_section_with_only_a_note_is_shown_and_adds_nothing_to_the_counts() {
    let text = plain(&drawn(Some(80), |page| {
        page.report(&Report {
            title: "sample doctor".to_owned(),
            sections: vec![
                Section {
                    heading: "Setup",
                    checks: vec![Check {
                        status: Status::Ok,
                        name: "settings".to_owned(),
                        value: "app".to_owned(),
                    }],
                    note: String::new(),
                },
                Section {
                    heading: "Agent skill",
                    checks: Vec::new(),
                    note: "No folder here for: claude.".to_owned(),
                },
            ],
            not_run: Vec::new(),
            not_run_reason: String::new(),
            problems: Vec::new(),
            result: Status::Ok,
        });
    }));
    assert_eq!(
        text,
        "sample doctor: 1 ok\n\nSetup:\n  ok       settings  app\n\nAgent skill:\n  No folder here for: claude.\n\nResult: ok. 1 ok.\n"
    );
}

#[test]
fn the_color_flag_is_found_before_the_command_line_is_parsed() {
    let found = |words: &[&str]| {
        let words: Vec<OsString> = words.iter().map(OsString::from).collect();
        requested_color(&words)
    };
    assert_eq!(
        found(&["sample", "serve", "--color", "always"]),
        ColorWhen::Always
    );
    assert_eq!(
        found(&["sample", "--color=never", "serve"]),
        ColorWhen::Never
    );
    assert_eq!(found(&["sample", "--color", "pink"]), ColorWhen::Auto);
    assert_eq!(found(&["sample", "--", "--color=never"]), ColorWhen::Auto);
    assert_eq!(found(&["--color=never"]), ColorWhen::Auto);
}

#[test]
fn a_closed_pipe_is_no_failure_and_any_other_write_error_is() {
    assert!(settle(Err(io::ErrorKind::BrokenPipe.into())).is_ok());
    let refused = settle(Err(io::ErrorKind::PermissionDenied.into()));
    assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
}
