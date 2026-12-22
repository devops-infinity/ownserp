//! Tests for the ownserp tool commands, the tools listing, the usage tool, and eval.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failed setup step or expectation panics and fails the test"
)]

mod support;

use support::{
    isolated, ownserp, parse_json, profile_flags, run_in, run_with_stdin, scratch_with_profile,
    scratch_with_profile_text, seed_ledger, text_of,
};

#[test]
fn a_disabled_batch_tool_exits_with_the_tool_disabled_code() {
    let (dir, profile) = scratch_with_profile_text("batch", "enable_batch = false\n");
    let output = isolated(&dir)
        .args(["batch", "x"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let text = String::from_utf8(output.stderr).expect("utf8");
    assert!(text.contains("ownserp.tool_disabled"), "got: {text}");
}

#[test]
fn the_args_file_is_read_and_a_flag_beside_it_overrides_its_field() {
    let (dir, profile) = scratch_with_profile_text("args-file", "per_call_credit_ceiling = 0\n");
    let file = dir.join("args.json");
    std::fs::write(&file, r#"{"q":"rust","num":20}"#).expect("args file");
    let from_file = format!("@{}", file.display());
    let run = |extra: &[&str]| {
        isolated(&dir)
            .args(["images", "--args", from_file.as_str()])
            .args(extra)
            .args(profile_flags(&dir, &profile))
            .output()
            .expect("run")
    };
    let read = run(&[]);
    assert_eq!(read.status.code(), Some(4), "{}", text_of(&read));
    assert!(
        text_of(&read).contains("2 credits is above the per-call ceiling of 0"),
        "{}",
        text_of(&read)
    );
    let overridden = run(&["--num", "5"]);
    assert_eq!(
        overridden.status.code(),
        Some(4),
        "{}",
        text_of(&overridden)
    );
    assert!(
        text_of(&overridden).contains("1 credits is above the per-call ceiling of 0"),
        "{}",
        text_of(&overridden)
    );
}

fn assert_bad_request_body(output: &std::process::Output) {
    assert_eq!(output.status.code(), Some(2), "{}", text_of(output));
    assert!(output.stdout.is_empty(), "{}", text_of(output));
    let body = parse_json(&output.stderr);
    assert_eq!(body["code"], "ownserp.bad_request", "{body}");
    assert!(body["message"].is_string(), "{body}");
    assert!(body["remedy"].is_string(), "{body}");
    assert_eq!(body["isRetryable"], false, "{body}");
}

#[test]
fn a_tool_usage_refusal_prints_the_json_error_body_and_exits_two() {
    let (dir, profile) = scratch_with_profile("tool-refusal-json");
    let missing = dir.join("absent.json");
    let missing = format!("@{}", missing.display());
    for words in [
        vec!["search", "--args", "{"],
        vec!["search", "--args", missing.as_str()],
        vec!["search", "--args", r#"{"q":"rust","bogus":1}"#],
        vec!["search", "rust", "--num", "many"],
        vec!["search", "rust", "--fields", "huge"],
    ] {
        let output = isolated(&dir)
            .args(&words)
            .args(profile_flags(&dir, &profile))
            .output()
            .expect("run");
        assert_bad_request_body(&output);
    }
}

fn listed_tools(
    dir: &std::path::Path,
    profile: &std::path::Path,
    is_batch_enabled: bool,
) -> Vec<String> {
    std::fs::write(profile, format!("enable_batch = {is_batch_enabled}\n")).expect("profile");
    let output = isolated(dir)
        .args(["tools", "--json", "--profile"])
        .arg(profile)
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    let value = parse_json(&output.stdout);
    let tools = value["tools"].as_array().expect("tools");
    for tool in tools {
        let name = tool["name"].as_str().expect("name");
        let spec = ownserp_core::SPECS
            .iter()
            .find(|spec| spec.name == name)
            .expect("registry tool");
        assert_eq!(tool["restPath"], spec.rest_path(), "{tool}");
        assert_eq!(tool["restPath"], format!("/v1/{name}"), "{tool}");
        assert_eq!(tool["price"], spec.price(), "{tool}");
        assert_eq!(tool["mcpTool"], name, "{tool}");
        assert!(
            tool["restMethods"]
                .as_array()
                .is_some_and(|methods| methods.contains(&"POST".into())),
            "{tool}"
        );
        assert!(tool["inputSchema"].is_object(), "{tool}");
        assert!(tool["arguments"].is_array(), "{tool}");
    }
    let search = tools
        .iter()
        .find(|tool| tool["name"] == "search")
        .expect("search");
    assert_eq!(search["credits"], 1, "{search}");
    assert_eq!(search["price"], "Costs 1 credit.", "{search}");
    let usage = tools
        .iter()
        .find(|tool| tool["name"] == "usage")
        .expect("usage");
    assert_eq!(usage["credits"], 0, "{usage}");
    tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("name").to_owned())
        .collect()
}

#[test]
fn tools_json_lists_every_enabled_tool_with_its_rest_path_and_price() {
    let (dir, profile) = scratch_with_profile("tools-json");
    let enabled = listed_tools(&dir, &profile, false);
    let expected: Vec<&str> = ownserp_core::SPECS
        .iter()
        .map(|spec| spec.name)
        .filter(|name| *name != "batch")
        .collect();
    assert_eq!(enabled, expected);
    let with_batch = listed_tools(&dir, &profile, true);
    let every: Vec<&str> = ownserp_core::SPECS.iter().map(|spec| spec.name).collect();
    assert_eq!(with_batch, every);
}

#[test]
fn tools_prints_a_table_with_the_price_and_purpose_of_each_enabled_tool() {
    let (dir, profile) = scratch_with_profile("tools-text");
    let output = isolated(&dir)
        .args(["tools", "--profile"])
        .arg(&profile)
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    let text = String::from_utf8(output.stdout).expect("utf8");
    let mut lines = text.lines();
    let header = lines.next().expect("a header");
    assert!(header.starts_with("Tool          Price"), "{text}");
    let rows: Vec<&str> = lines.take_while(|line| !line.is_empty()).collect();
    assert_eq!(rows.len(), ownserp_core::SPECS.len(), "{text}");
    assert!(
        rows.iter()
            .any(|row| row.starts_with("search        1 credit")
                && row.ends_with("Google web results")),
        "{text}"
    );
}

#[test]
fn a_tool_command_writes_only_its_error_to_stderr_and_v_brings_the_log_back() {
    let (dir, profile) = scratch_with_profile_text("tool-quiet", "per_call_credit_ceiling = 0\n");
    let run = |flags: &[&str]| {
        isolated(&dir)
            .env_remove("RUST_LOG")
            .args(flags)
            .args(["search", "rust"])
            .args(profile_flags(&dir, &profile))
            .output()
            .expect("run")
    };
    let quiet = run(&[]);
    assert_eq!(quiet.status.code(), Some(4), "{}", text_of(&quiet));
    assert_eq!(parse_json(&quiet.stderr)["code"], "ownserp.budget_refused");
    let loud = run(&["-v"]);
    let text = text_of(&loud);
    assert!(text.contains("tool call failed"), "{text}");
    assert!(text.contains("ownserp::audit"), "{text}");
}

#[test]
fn a_bad_setting_is_the_same_json_error_as_every_other_failure() {
    let (dir, profile) = scratch_with_profile_text("tool-config-json", "pack = 1\n");
    let output = run_in(&dir, &profile, &["search", "rust"]);
    assert_eq!(output.status.code(), Some(1), "{}", text_of(&output));
    let body = parse_json(&output.stderr);
    assert_eq!(body["code"], "ownserp.config_error", "{body}");
    assert_eq!(body["mayBeBilled"], false, "{body}");
}

#[test]
fn a_bad_setting_on_a_tool_command_exits_one() {
    let (dir, profile) = scratch_with_profile_text("tool-config", "request_timeout_secs = 0\n");
    let output = isolated(&dir)
        .args(["search", "rust"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let text = String::from_utf8(output.stderr).expect("utf8");
    assert!(
        text.contains("request_timeout_secs is 0; use 1 to 600"),
        "{text}"
    );
    assert!(text.contains("ownserp doctor"), "{text}");
}

#[test]
fn each_failure_class_exits_with_its_documented_code() {
    let (dir, profile) = scratch_with_profile("journey-exit-codes");
    let usage = run_in(&dir, &profile, &["search", "rust", "--num", "many"]);
    assert_eq!(usage.status.code(), Some(2), "{}", text_of(&usage));

    let bad_pack = dir.join("bad-pack.toml");
    std::fs::write(&bad_pack, "pack = \"gold\"\n").expect("profile");
    let config = isolated(&dir)
        .args(["search", "rust"])
        .args(profile_flags(&dir, &bad_pack))
        .output()
        .expect("run");
    assert_eq!(config.status.code(), Some(1), "{}", text_of(&config));
    assert!(
        text_of(&config).contains("unknown variant `gold`"),
        "{}",
        text_of(&config)
    );

    let zero_ceiling = dir.join("zero-ceiling.toml");
    std::fs::write(&zero_ceiling, "per_call_credit_ceiling = 0\n").expect("profile");
    let refused = isolated(&dir)
        .args(["search", "rust"])
        .args(profile_flags(&dir, &zero_ceiling))
        .output()
        .expect("run");
    assert_eq!(refused.status.code(), Some(4), "{}", text_of(&refused));
    assert!(refused.stdout.is_empty());
    let refusal = String::from_utf8_lossy(&refused.stderr);
    assert!(refusal.contains("ownserp.budget_refused"), "{refusal}");
    assert!(
        refusal.contains(
            "budget refused: per-call ceiling: 1 credits is above the per-call ceiling of 0"
        ),
        "{refusal}"
    );

    let plain = ownserp()
        .args([
            "mcp-config",
            "--client",
            "cursor",
            "--url",
            "http://search.example.com/mcp",
        ])
        .output()
        .expect("run");
    assert_eq!(plain.status.code(), Some(2), "{}", text_of(&plain));
    assert!(plain.stdout.is_empty());

    let missing = run_in(
        &dir,
        &profile,
        &["audit", "verify", "--ledger-file", "/nowhere/calls.jsonl"],
    );
    assert_eq!(missing.status.code(), Some(1), "{}", text_of(&missing));
}

#[test]
fn the_usage_tool_prints_one_compact_json_line() {
    let (dir, profile) = scratch_with_profile("usage-json");
    seed_ledger(&dir.join("ledger"), 2);
    let output = run_in(&dir, &profile, &["usage"]);
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(text.ends_with('\n'), "{text}");
    assert!(!text.contains("\n  "), "{text}");
    let value = parse_json(&output.stdout);
    assert!(
        value["calls"].as_u64().is_some_and(|calls| calls >= 2),
        "{value}"
    );
}

#[test]
fn the_usage_summary_is_one_line() {
    let (dir, profile) = scratch_with_profile("usage-summary");
    seed_ledger(&dir.join("ledger"), 1);
    let output = run_in(&dir, &profile, &["usage", "--summary"]);
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains(" calls; "), "{text}");
    assert!(!text.trim_start().starts_with('{'), "{text}");
}

#[test]
fn the_usage_tool_reads_its_args_object_from_stdin() {
    let (dir, profile) = scratch_with_profile("usage-stdin");
    let output = run_with_stdin(
        isolated(&dir)
            .args(["usage", "--args", "-"])
            .args(profile_flags(&dir, &profile)),
        b"{}",
    );
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    let value = parse_json(&output.stdout);
    assert!(value["calls"].is_u64(), "{value}");
}

fn run_eval(
    dir: &std::path::Path,
    profile: &std::path::Path,
    golden: &str,
    max_credits: &str,
) -> std::process::Output {
    let file = dir.join("golden.json");
    std::fs::write(&file, golden).expect("golden");
    isolated(dir)
        .arg("eval")
        .arg("--file")
        .arg(&file)
        .args(["--max-credits", max_credits])
        .args(profile_flags(dir, profile))
        .output()
        .expect("run")
}

#[test]
fn eval_refuses_to_start_when_the_planned_credits_pass_max_credits() {
    let (dir, profile) = scratch_with_profile("eval-over-cap");
    let golden = r#"[
        {"query": "rust", "expectHosts": ["rust-lang.org"]},
        {"query": "tokio", "expectHosts": ["tokio.rs"]},
        {"query": "serde", "tool": "news", "expectHosts": ["serde.rs"], "maxAgeDays": 30}
    ]"#;
    let output = run_eval(&dir, &profile, golden, "2");
    assert_eq!(output.status.code(), Some(2), "{}", text_of(&output));
    assert!(output.stdout.is_empty(), "{}", text_of(&output));
    let text = text_of(&output);
    assert!(text.contains("plans 3 credits over 3 cases"), "{text}");
    assert!(text.contains("--max-credits 2"), "{text}");
    assert!(
        !dir.join("ledger").join("calls.jsonl").exists(),
        "a refused eval writes no ledger row"
    );
}

#[test]
fn eval_refuses_a_bad_golden_file_with_the_usage_code() {
    let (dir, profile) = scratch_with_profile("eval-bad-golden");
    for (golden, expected) in [
        (
            r#"[{"query": "rust", "expectHosts": ["a.example"], "limit": 5}]"#,
            "unknown field `limit`",
        ),
        (
            r#"[{"query": "rust", "tool": "scrape", "expectHosts": ["a.example"]}]"#,
            "case 1: tool scrape is not a search tool",
        ),
        (
            r#"[{"query": "rust"}]"#,
            "it needs expectUrls or expectHosts",
        ),
        ("[]", "holds no case"),
    ] {
        let output = run_eval(&dir, &profile, golden, "100");
        assert_eq!(output.status.code(), Some(2), "{}", text_of(&output));
        assert!(text_of(&output).contains(expected), "{}", text_of(&output));
        assert!(output.stdout.is_empty(), "{}", text_of(&output));
    }
    assert!(!dir.join("ledger").join("calls.jsonl").exists());
}
