//! Tests for the ownserp command line.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failed setup step or expectation panics and fails the test"
)]

#[path = "../src/scratch.rs"]
mod scratch;

use std::process::Command;

use scratch::{ScratchFolder, scratch_folder};

fn ownserp() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ownserp"));
    command.env_remove("CLICOLOR_FORCE");
    command
}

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
fn a_disabled_batch_tool_exits_with_the_tool_disabled_code() {
    let (dir, profile) = scratch_with_profile("batch");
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

fn listed_tools(dir: &std::path::Path, profile: &std::path::Path, batch: bool) -> Vec<String> {
    std::fs::write(profile, format!("enable_batch = {batch}\n")).expect("profile");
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
fn tools_prints_one_readable_line_per_enabled_tool() {
    let (dir, profile) = scratch_with_profile("tools-text");
    let output = isolated(&dir)
        .args(["tools", "--profile"])
        .arg(&profile)
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    let text = String::from_utf8(output.stdout).expect("utf8");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), ownserp_core::SPECS.len() - 1, "{text}");
    for line in &lines {
        let name = line.split(':').next().expect("name");
        assert!(line.contains(&format!(" /v1/{name}. ")), "{line}");
        assert!(line.contains(" Arguments: "), "{line}");
    }
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("search: ") && line.contains("--num <integer>")),
        "{text}"
    );
}

#[test]
fn conflicting_transport_flags_are_refused() {
    let (dir, profile) = scratch_with_profile("transport-conflict");
    let output = isolated(&dir)
        .args(["serve", "--http", "--no-http", "--bind", "127.0.0.1:0"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(2));
}

fn isolated(dir: &std::path::Path) -> Command {
    let mut command = ownserp();
    command
        .env_clear()
        .env("HOME", dir)
        .env("RUST_LOG", "off")
        .env("SERPER_API_KEY", "abcdefgh-test-key");
    command
}

fn profile_flags(dir: &std::path::Path, profile: &std::path::Path) -> [std::ffi::OsString; 4] {
    [
        "--profile".into(),
        profile.into(),
        "--ledger-dir".into(),
        dir.join("ledger").into(),
    ]
}

fn scratch_with_profile(name: &str) -> (ScratchFolder, std::path::PathBuf) {
    scratch_with_profile_text(name, "")
}

fn scratch_with_profile_text(name: &str, text: &str) -> (ScratchFolder, std::path::PathBuf) {
    let dir = scratch_folder("cli", name);
    let profile = dir.join("profile.toml");
    std::fs::write(&profile, text).expect("profile");
    (dir, profile)
}

fn parse_json(bytes: &[u8]) -> ownserp_core::serde_json::Value {
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    assert_eq!(text.trim().lines().count(), 1, "one document: {text}");
    ownserp_core::serde_json::from_str(&text).expect("json")
}

#[test]
fn doctor_lists_every_row_and_every_problem_then_exits_one() {
    let (dir, profile) = scratch_with_profile_text(
        "doctor-problems",
        "request_timeout_secs = 0\nrate_limit_per_minute = 100001\n",
    );
    let output = isolated(&dir)
        .args(["doctor"])
        .args(profile_flags(&dir, &profile))
        .env("OWNSERP_BIND", "127.0.0.1:2222")
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        text.contains("bind: 127.0.0.1:2222 (environment, OWNSERP_BIND)"),
        "{text}"
    );
    assert!(
        text.contains("request_timeout_secs is 0; use 1 to 600"),
        "{text}"
    );
    assert!(text.contains("rate_limit_per_minute is 100001"), "{text}");
    assert!(text.contains("problems: 2"), "{text}");
    assert!(
        text.contains("api_key: ****-key (environment, SERPER_API_KEY)"),
        "{text}"
    );
    assert!(!text.contains("abcdefgh-test-key"), "{text}");
}

#[test]
fn doctor_json_is_one_document_with_rows_problems_and_the_probe() {
    let (dir, profile) = scratch_with_profile_text("doctor-json", "enable_batch = \"maybe\"\n");
    let output = isolated(&dir)
        .args(["doctor", "--json"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let value = parse_json(&output.stdout);
    assert_eq!(value["ok"], false);
    assert_eq!(value["problems"].as_array().map(Vec::len), Some(1));
    assert!(
        value["problems"][0]
            .as_str()
            .is_some_and(|problem| problem.contains("in enable_batch")),
        "{value}"
    );
    assert_eq!(value["upstream"]["probed"], false);
    let rows = value["settings"].as_array().expect("rows");
    assert!(
        rows.iter()
            .any(|row| row["name"] == "enable_batch" && row["source"] == "fallback")
    );
}

#[test]
fn doctor_previews_the_http_refusals() {
    let (dir, profile) = scratch_with_profile("doctor-http");
    let output = isolated(&dir)
        .args(["doctor", "--bind", "0.0.0.0:8777"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(text.contains("reaches beyond this machine"), "{text}");
    assert!(text.contains("needs a spending cap"), "{text}");
    assert!(
        text.contains("set the session_budget_credits profile key"),
        "{text}"
    );
    assert!(
        text.contains("http: true (flag, --http/--no-http)"),
        "{text}"
    );
}

#[test]
fn spend_cap_serve_refuses_an_open_bind_with_every_problem_in_one_error() {
    let (dir, profile) = scratch_with_profile("spend-cap-serve");
    let output = isolated(&dir)
        .args(["serve", "--http", "--bind", "0.0.0.0:0"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1), "{}", text_of(&output));
    let text = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(text.contains("needs a bearer token"), "{text}");
    assert!(text.contains("needs a spending cap"), "{text}");
    assert!(
        text.contains("set the session_budget_credits profile key"),
        "{text}"
    );
    assert!(
        text.contains("the per_call_credit_ceiling profile key to cap one call"),
        "{text}"
    );
    assert!(
        text.contains("ownserp doctor --http --bind 0.0.0.0:0"),
        "{text}"
    );
}

#[test]
fn spend_cap_serve_on_loopback_starts_uncapped_and_warns() {
    use std::io::{BufRead, BufReader};
    let (dir, profile) = scratch_with_profile("spend-cap-loopback");
    let created = token(&dir, &profile, &["create", "loopback"]);
    assert_eq!(created.status.code(), Some(0), "{}", text_of(&created));
    let mut child = isolated(&dir)
        .env("RUST_LOG", "warn")
        .args(["serve", "--http", "--bind", "127.0.0.1:0"])
        .args(profile_flags(&dir, &profile))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    let stderr = child.stderr.take().expect("stderr");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut seen = Vec::new();
    let mut warned = false;
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        match receiver.recv_timeout(left) {
            Ok(line) => {
                warned = line.contains("spending is not capped");
                seen.push(line);
                if warned {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(warned, "{}", seen.join("\n"));
}

#[test]
fn serve_refuses_to_start_without_a_token_by_default() {
    let (dir, profile) = scratch_with_profile("serve-require");
    let output = isolated(&dir)
        .args(["serve", "--http"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).expect("utf8");
    for expected in [
        "require_token is on by default and no usable bearer token is configured",
        "ownserp token create <name>",
        "set require_token = false in the profile",
        "the stdio transport needs no token",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    let removed = isolated(&dir)
        .args(["serve", "--http", "--require-token"])
        .output()
        .expect("run");
    assert_eq!(removed.status.code(), Some(2), "{}", text_of(&removed));
}

fn token(dir: &std::path::Path, profile: &std::path::Path, words: &[&str]) -> std::process::Output {
    isolated(dir)
        .arg("token")
        .args(words)
        .arg("--profile")
        .arg(profile)
        .output()
        .expect("run")
}

fn assert_created_token_is_shown_once_and_stored_as_a_hash(
    dir: &std::path::Path,
    profile: &std::path::Path,
) {
    let store = dir.join(".config").join("ownserp").join("tokens.json");
    let created = token(dir, profile, &["create", "ci", "--expires-in-days", "30"]);
    assert_eq!(created.status.code(), Some(0), "{}", text_of(&created));
    let secret = String::from_utf8(created.stdout.clone()).expect("utf8");
    let secret = secret.trim();
    assert_eq!(secret.lines().count(), 1, "{secret}");
    assert!(secret.starts_with("ownserp_"), "{secret}");
    assert_eq!(secret.len(), "ownserp_".len() + 8 + 1 + 43, "{secret}");
    let notice = String::from_utf8_lossy(&created.stderr);
    assert!(
        notice.contains("this is the only time the token is shown"),
        "{notice}"
    );
    assert!(!notice.contains(secret), "{notice}");
    let stored = std::fs::read_to_string(&store).expect("store");
    assert!(!stored.contains(secret), "{stored}");
    assert!(
        !stored.contains(secret.splitn(3, '_').nth(2).expect("secret part")),
        "{stored}"
    );
    let listed = token(dir, profile, &["list"]);
    assert_eq!(listed.status.code(), Some(0), "{}", text_of(&listed));
    let text = String::from_utf8(listed.stdout).expect("utf8");
    assert!(text.starts_with("ID        NAME  STATUS"), "{text}");
    assert!(text.contains("ci    active"), "{text}");
    assert!(!text.contains(secret), "{text}");
}

fn create_deploy_token_as_json(dir: &std::path::Path, profile: &std::path::Path) -> String {
    let json = token(dir, profile, &["create", "deploy", "--json"]);
    assert_eq!(json.status.code(), Some(0), "{}", text_of(&json));
    let value = parse_json(&json.stdout);
    let deploy_id = value["id"].as_str().expect("id").to_owned();
    assert_eq!(value["name"], "deploy");
    assert_eq!(value["status"], "active");
    assert!(value["expiresAt"].is_null());
    assert!(
        value["token"]
            .as_str()
            .is_some_and(|token| token.contains(&deploy_id))
    );
    let listed = parse_json(&token(dir, profile, &["list", "--json"]).stdout);
    assert_eq!(listed["tokens"].as_array().map(Vec::len), Some(2));
    assert!(listed["tokens"][0].get("hash").is_none(), "{listed}");
    deploy_id
}

fn revoke_then_remove_the_deploy_token(
    dir: &std::path::Path,
    profile: &std::path::Path,
    deploy_id: &str,
) {
    let revoked = token(dir, profile, &["revoke", deploy_id]);
    assert_eq!(revoked.status.code(), Some(0), "{}", text_of(&revoked));
    assert!(
        text_of(&revoked).contains("revoked token deploy"),
        "{}",
        text_of(&revoked)
    );
    let again = parse_json(&token(dir, profile, &["revoke", "deploy", "--json"]).stdout);
    assert_eq!(again["alreadyRevoked"], true);
    assert_eq!(again["token"]["status"], "revoked");
    let preview = token(dir, profile, &["remove", "deploy"]);
    assert_eq!(preview.status.code(), Some(2), "{}", text_of(&preview));
    assert!(
        text_of(&preview).contains("would remove token deploy"),
        "{}",
        text_of(&preview)
    );
    let removed = token(dir, profile, &["remove", "deploy", "--yes"]);
    assert_eq!(removed.status.code(), Some(0), "{}", text_of(&removed));
    let missing = token(dir, profile, &["remove", "deploy", "--yes"]);
    assert_eq!(missing.status.code(), Some(2), "{}", text_of(&missing));
    assert!(
        text_of(&missing).contains("ownserp token list"),
        "{}",
        text_of(&missing)
    );
    let missing = token(dir, profile, &["revoke", "nobody"]);
    assert_eq!(missing.status.code(), Some(2), "{}", text_of(&missing));
    let listed = parse_json(&token(dir, profile, &["list", "--json"]).stdout);
    assert_eq!(listed["tokens"].as_array().map(Vec::len), Some(1));
}

#[test]
fn token_create_list_revoke_and_remove_work_against_an_isolated_store() {
    let (dir, profile) = scratch_with_profile("token-journey");
    assert_created_token_is_shown_once_and_stored_as_a_hash(&dir, &profile);
    let deploy_id = create_deploy_token_as_json(&dir, &profile);
    revoke_then_remove_the_deploy_token(&dir, &profile, &deploy_id);
}

#[test]
fn token_create_refuses_a_taken_or_bad_name_and_a_bad_expiry_with_exit_two() {
    let (dir, profile) = scratch_with_profile("token-refusals");
    assert_eq!(
        token(&dir, &profile, &["create", "ci"]).status.code(),
        Some(0)
    );
    let taken = token(&dir, &profile, &["create", "ci"]);
    assert_eq!(taken.status.code(), Some(2), "{}", text_of(&taken));
    assert!(
        text_of(&taken).contains("already holds a token named ci"),
        "{}",
        text_of(&taken)
    );
    let bad = token(&dir, &profile, &["create", "Not Valid"]);
    assert_eq!(bad.status.code(), Some(2), "{}", text_of(&bad));
    let expiry = token(
        &dir,
        &profile,
        &["create", "later", "--expires-in-days", "0"],
    );
    assert_eq!(expiry.status.code(), Some(2), "{}", text_of(&expiry));
    let clash = isolated(&dir)
        .env(
            "OWNSERP_BEARER_TOKENS",
            "deploy:llllllll-0918273645AKBLCMDNEOFPGQHR",
        )
        .args(["token", "create", "deploy", "--profile"])
        .arg(&profile)
        .output()
        .expect("run");
    assert_eq!(clash.status.code(), Some(2), "{}", text_of(&clash));
    assert!(
        text_of(&clash).contains("OWNSERP_BEARER_TOKENS"),
        "{}",
        text_of(&clash)
    );
    assert!(!text_of(&clash).contains("llllllll"), "{}", text_of(&clash));
    let explicit = dir.join("elsewhere").join("tokens.json");
    let output = isolated(&dir)
        .args(["token", "create", "ci", "--token-store"])
        .arg(&explicit)
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    assert!(explicit.exists());
}

#[test]
fn a_malformed_static_token_variable_never_blocks_revoking_a_store_token() {
    let (dir, profile) = scratch_with_profile("token-malformed-static");
    let malformed = "ci:llllllll-0918273645AKBLCMDNEOFPGQHR,leakedsecret";
    let with_bad_env = |words: &[&str]| {
        isolated(&dir)
            .env("OWNSERP_BEARER_TOKENS", malformed)
            .arg("token")
            .args(words)
            .arg("--profile")
            .arg(&profile)
            .output()
            .expect("run")
    };
    let created = with_bad_env(&["create", "deploy"]);
    assert_eq!(created.status.code(), Some(0), "{}", text_of(&created));
    let notice = String::from_utf8_lossy(&created.stderr);
    assert!(notice.contains("warning:"), "{notice}");
    assert!(notice.contains("entry 2 has no name"), "{notice}");
    assert!(!notice.contains("leakedsecret"), "{notice}");
    let clash = with_bad_env(&["create", "ci"]);
    assert_eq!(clash.status.code(), Some(2), "{}", text_of(&clash));
    assert!(
        text_of(&clash).contains("OWNSERP_BEARER_TOKENS"),
        "{}",
        text_of(&clash)
    );
    let listed = with_bad_env(&["list"]);
    assert_eq!(listed.status.code(), Some(0), "{}", text_of(&listed));
    assert!(!String::from_utf8_lossy(&listed.stderr).contains("warning"));
    let revoked = with_bad_env(&["revoke", "deploy"]);
    assert_eq!(revoked.status.code(), Some(0), "{}", text_of(&revoked));
    assert!(
        text_of(&revoked).contains("once it can read the store"),
        "{}",
        text_of(&revoked)
    );
    let removed = with_bad_env(&["remove", "deploy", "--yes"]);
    assert_eq!(removed.status.code(), Some(0), "{}", text_of(&removed));
}

#[cfg(unix)]
#[test]
fn a_created_token_that_cannot_be_printed_fails_and_names_the_cleanup() {
    let (dir, profile) = scratch_with_profile("token-closed-stdout");
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let output = isolated(&dir)
        .args(["token", "create", "ci", "--profile"])
        .arg(&profile)
        .stdout(writer)
        .output()
        .expect("run");
    assert_ne!(output.status.code(), Some(0));
    let notice = String::from_utf8_lossy(&output.stderr);
    assert!(notice.contains("ownserp token remove ci --yes"), "{notice}");
    assert!(!notice.contains("ownserp_"), "{notice}");
}

#[cfg(unix)]
#[test]
fn serve_refuses_a_token_file_others_can_read() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, profile) = scratch_with_profile("serve-token-file");
    let tokens = dir.join("tokens");
    std::fs::write(&tokens, "ci:cccccccccccccccccccccccccccccccccccc\n").expect("tokens");
    std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let output = isolated(&dir)
        .args(["serve", "--http", "--bearer-token-file"])
        .arg(&tokens)
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).expect("utf8");
    assert!(text.contains("chmod 600"), "{text}");
    assert!(!text.contains("cccccccc"), "{text}");
}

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

fn ledger_record(tool: &str) -> ownserp_core::CallRecord {
    let mut record = ownserp_core::CallRecord::default();
    record.tool = tool.to_owned();
    record.endpoint = "/search".to_owned();
    record.args_hash = "0".repeat(64);
    record.credits_estimated = 1;
    record.batch_multiplier = 1;
    record.duration_ms = 2;
    record.status = "ok".to_owned();
    record.response_bytes = 10;
    record.tokens = 2;
    record.tokens_saved = 1;
    record
}

fn seed_ledger(ledger_dir: &std::path::Path, rows: usize) -> std::path::PathBuf {
    std::fs::create_dir_all(ledger_dir).expect("ledger dir");
    let path = ledger_dir.join("calls.jsonl");
    let ledger = ownserp_core::Ledger::open(&path).expect("ledger");
    for _ in 0..rows {
        ledger.append(ledger_record("search")).expect("append");
    }
    drop(ledger);
    path
}

fn run_in(
    dir: &std::path::Path,
    profile: &std::path::Path,
    words: &[&str],
) -> std::process::Output {
    isolated(dir)
        .args(words)
        .args(profile_flags(dir, profile))
        .output()
        .expect("run")
}

fn text_of(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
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
        text_of(&rotate).contains("archived to"),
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
        String::from_utf8_lossy(&dry.stdout).contains(&format!("would remove {}", board.display())),
        "{}",
        text_of(&dry)
    );
    assert!(board.exists());

    let cleared = run_in(&dir, &profile, &["audit", "clear-reservations", "--yes"]);
    assert_eq!(cleared.status.code(), Some(0), "{}", text_of(&cleared));
    let text = text_of(&cleared);
    assert!(
        text.contains(&format!("removed {}", board.display())),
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
        listing.contains(&format!("would remove {}", path.display())),
        "{listing}"
    );
    assert!(path.exists(), "a dry run removed the ledger");

    let first = run_in(&dir, &profile, &["audit", "remove", "--yes"]);
    assert_eq!(first.status.code(), Some(0), "{}", text_of(&first));
    assert!(
        String::from_utf8_lossy(&first.stdout).contains(&format!("removed {}", path.display())),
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
            "The session budget counts per ledger chain, so the fresh chain starts the budget at zero"
        ),
        "{text}"
    );
    let second = run_in(&dir, &profile, &["audit", "rotate"]);
    assert_eq!(second.status.code(), Some(1), "{}", text_of(&second));
}

#[test]
fn installing_the_skill_twice_leaves_one_current_file() {
    let dir = scratch_folder("cli", "journey-skill");
    let folder = dir.join("skills").join("ownserp");
    let install = || {
        isolated(&dir)
            .args(["skill", "install", "--to"])
            .arg(dir.join("skills"))
            .output()
            .expect("run")
    };
    let first = install();
    assert_eq!(first.status.code(), Some(0), "{}", text_of(&first));
    assert!(text_of(&first).contains("installed"), "{}", text_of(&first));
    let second = install();
    assert_eq!(second.status.code(), Some(0), "{}", text_of(&second));
    assert!(
        text_of(&second).contains("already current"),
        "{}",
        text_of(&second)
    );
    let mut files: Vec<_> = std::fs::read_dir(&folder)
        .expect("folder")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect();
    files.sort();
    assert_eq!(files, ["SKILL.md"]);
}

#[test]
fn skill_install_if_enabled_writes_nothing_while_the_switch_is_off() {
    let dir = scratch_folder("cli", "skill-if-enabled");
    let skills = dir.join("skills");
    let install = || {
        isolated(&dir)
            .args(["skill", "install", "--if-enabled", "--to"])
            .arg(&skills)
            .output()
            .expect("run")
    };
    let off = isolated(&dir)
        .args(["skill", "auto-install", "off"])
        .output()
        .expect("run");
    assert_eq!(off.status.code(), Some(0), "{}", text_of(&off));
    let skipped = install();
    assert_eq!(skipped.status.code(), Some(0), "{}", text_of(&skipped));
    assert!(
        text_of(&skipped).contains("--if-enabled wrote nothing"),
        "{}",
        text_of(&skipped)
    );
    assert!(!skills.exists());
    let on = isolated(&dir)
        .args(["skill", "auto-install", "on"])
        .output()
        .expect("run");
    assert_eq!(on.status.code(), Some(0), "{}", text_of(&on));
    let written = install();
    assert_eq!(written.status.code(), Some(0), "{}", text_of(&written));
    assert!(skills.join("ownserp").join("SKILL.md").is_file());
}

#[test]
fn mcp_config_only_if_missing_keeps_an_entry_the_user_wrote() {
    let dir = scratch_folder("cli", "mcp-config-only-if-missing");
    let file = dir.join(".codex").join("config.toml");
    std::fs::create_dir_all(dir.join(".codex")).expect("folder");
    let installed = dir.join("my-ownserp");
    std::fs::write(&installed, "#!/bin/sh\n").expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&installed, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
    }
    let mine = format!(
        "[mcp_servers.ownserp]\ncommand = '{}'\nargs = [\"serve\"]\n",
        installed.display()
    );
    std::fs::write(&file, &mine).expect("seed");
    let kept = isolated(&dir)
        .args([
            "mcp-config",
            "--client",
            "codex",
            "--write",
            "--only-if-missing",
            "--command",
            "/new/ownserp",
        ])
        .output()
        .expect("run");
    assert_eq!(kept.status.code(), Some(0), "{}", text_of(&kept));
    assert!(
        text_of(&kept).contains("kept the existing ownserp entry"),
        "{}",
        text_of(&kept)
    );
    assert_eq!(std::fs::read_to_string(&file).expect("read"), mine);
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
fn every_command_that_reads_settings_warns_about_a_removed_variable_once() {
    let dir = scratch_folder("cli", "removed-everywhere");
    let ledger = dir.join("calls.jsonl");
    let ledger_text = ledger.to_string_lossy().to_string();
    for words in [
        vec!["token", "list"],
        vec!["audit", "verify", "--ledger-file", ledger_text.as_str()],
        vec!["config", "show"],
    ] {
        let output = isolated(&dir)
            .env("OWNSERP_CACHE_TTL_SECS", "900")
            .args(&words)
            .output()
            .expect("run");
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let warnings = stderr
            .lines()
            .filter(|line| {
                line.contains("OWNSERP_CACHE_TTL_SECS is now the cache_ttl_secs profile key")
            })
            .count();
        assert_eq!(warnings, 1, "{words:?}: {stderr}");
    }
    let quiet = isolated(&dir)
        .env("OWNSERP_CACHE_TTL_SECS", "900")
        .args(["completions", "bash"])
        .output()
        .expect("run");
    assert!(
        !String::from_utf8_lossy(&quiet.stderr).contains("ignored removed variables"),
        "a command that reads no setting stays quiet"
    );
}

#[test]
fn removed_variables_draw_one_warning_line_and_change_nothing() {
    let (dir, profile) =
        scratch_with_profile_text("journey-renamed", "per_call_credit_ceiling = 0\n");
    let tool = isolated(&dir)
        .env("OWNSERP_DEFAULT_FRESHNESS", "/elsewhere")
        .env("OWNSERP_CACHE_TTL_SECS", "900")
        .env("OWNSERP_TRUSTED_PROXIES", "10.0.0.0/8")
        .env("OWNSERP_PER_CALL_CREDIT_CEILING", "500")
        .args(["search", "rust"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(tool.status.code(), Some(4), "{}", text_of(&tool));
    let stderr = String::from_utf8_lossy(&tool.stderr).to_string();
    assert!(
        stderr.contains("1 credits is above the per-call ceiling of 0"),
        "{stderr}"
    );
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains("ignored removed variables"))
        .collect();
    assert_eq!(warnings.len(), 1, "{stderr}");
    assert!(
        warnings[0].contains("OWNSERP_CACHE_TTL_SECS is now the cache_ttl_secs profile key"),
        "{stderr}"
    );
    assert!(
        warnings[0].contains("OWNSERP_DEFAULT_FRESHNESS is now the default_freshness profile key"),
        "{stderr}"
    );
    assert!(
        warnings[0].contains("OWNSERP_TRUSTED_PROXIES is removed with no replacement"),
        "{stderr}"
    );
    assert!(
        warnings[0].contains(
            "OWNSERP_PER_CALL_CREDIT_CEILING is now the per_call_credit_ceiling profile key"
        ),
        "{stderr}"
    );
    assert!(!warnings[0].contains("10.0.0.0/8"), "{stderr}");
    assert!(!warnings[0].contains("/elsewhere"), "{stderr}");

    let serve = isolated(&dir)
        .env("OWNSERP_REQUIRE_TOKEN", "false")
        .args(["serve", "--http"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(serve.status.code(), Some(1), "{}", text_of(&serve));
    assert!(
        String::from_utf8_lossy(&serve.stderr)
            .contains("OWNSERP_REQUIRE_TOKEN is now the require_token profile key"),
        "{}",
        text_of(&serve)
    );

    let doctor_profile = dir.join("doctor-profile.toml");
    std::fs::write(
        &doctor_profile,
        "session_budget_credits = 50\nrequest_timeout_secs = 0\n",
    )
    .expect("profile");
    let doctor = isolated(&dir)
        .env("OWNSERP_CACHE_TTL_SECS", "900")
        .env("OWNSERP_SESSION_BUDGET_CREDITS", "0")
        .env("OWNSERP_PACK", "gold")
        .args(["doctor", "--json"])
        .args(profile_flags(&dir, &doctor_profile))
        .output()
        .expect("run");
    let value = parse_json(&doctor.stdout);
    assert_eq!(
        value["problems"].as_array().map(Vec::len),
        Some(1),
        "{value}"
    );
    assert!(
        value["problems"][0]
            .as_str()
            .is_some_and(|problem| problem.contains("request_timeout_secs is 0")),
        "{value}"
    );
    assert_eq!(
        value["warnings"].as_array().map(Vec::len),
        Some(1),
        "{value}"
    );
    let warning = value["warnings"][0].as_str().expect("warning");
    assert!(
        warning.contains("OWNSERP_PACK is now the pack profile key"),
        "{warning}"
    );
    assert!(
        warning.contains(
            "OWNSERP_SESSION_BUDGET_CREDITS is now the session_budget_credits profile key"
        ),
        "{warning}"
    );
    let rows = value["settings"].as_array().expect("rows");
    let budget = rows
        .iter()
        .find(|row| row["name"] == "session_budget_credits")
        .expect("budget row");
    assert_eq!(budget["value"], "50", "{budget}");
    assert_eq!(budget["source"], "profile", "{budget}");
}

#[test]
fn an_existing_bill_of_materials_is_kept_without_force() {
    let dir = scratch_folder("cli", "journey-sbom");
    let output = dir.join("ownserp.cdx.json");
    std::fs::write(&output, "keep\n").expect("seed");
    let lockfile = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    let refused = ownserp()
        .args(["sbom", "--lockfile"])
        .arg(&lockfile)
        .arg("--output")
        .arg(&output)
        .output()
        .expect("run");
    assert_eq!(refused.status.code(), Some(2), "{}", text_of(&refused));
    assert_eq!(std::fs::read(&output).expect("read"), b"keep\n");
    let forced = ownserp()
        .args(["sbom", "--force", "--lockfile"])
        .arg(&lockfile)
        .arg("--output")
        .arg(&output)
        .output()
        .expect("run");
    let written = std::fs::read_to_string(&output).expect("read");
    assert_eq!(forced.status.code(), Some(0), "{}", text_of(&forced));
    assert!(written.contains("CycloneDX"));
}

fn run_with_stdin(command: &mut Command, input: &[u8]) -> std::process::Output {
    use std::io::Write;
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input)
        .expect("write stdin");
    child.wait_with_output().expect("wait")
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

#[test]
fn a_caller_fixable_invocation_exits_with_the_usage_code() {
    let dir = scratch_folder("cli", "usage-codes");
    let empty_key = run_with_stdin(isolated(&dir).args(["config", "set-api-key"]), b"  \n");
    assert_eq!(empty_key.status.code(), Some(2), "{}", text_of(&empty_key));
    assert!(
        text_of(&empty_key).contains("no key on stdin"),
        "{}",
        text_of(&empty_key)
    );

    let spaced_key = run_with_stdin(isolated(&dir).args(["config", "set-api-key"]), b"abc def\n");
    assert_eq!(
        spaced_key.status.code(),
        Some(2),
        "{}",
        text_of(&spaced_key)
    );

    let relative_home = isolated(&dir)
        .env("HOME", "relative/home")
        .args(["skill", "install"])
        .output()
        .expect("run");
    assert_eq!(
        relative_home.status.code(),
        Some(2),
        "{}",
        text_of(&relative_home)
    );

    let skills = dir.join("skill");
    let folder = skills.join("ownserp");
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::write(folder.join("SKILL.md"), "# edited by hand\n").expect("seed");
    let differs = isolated(&dir)
        .args(["skill", "install", "--to"])
        .arg(&skills)
        .output()
        .expect("run");
    let kept = std::fs::read_to_string(folder.join("SKILL.md")).expect("read");
    assert_eq!(differs.status.code(), Some(2), "{}", text_of(&differs));
    assert_eq!(kept, "# edited by hand\n");
}

#[test]
fn skill_show_prints_the_built_in_skill_file() {
    let dir = scratch_folder("cli", "skill-show");
    let output = isolated(&dir)
        .args(["skill", "show"])
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    assert_eq!(output.stdout, ownserp_core::skill_markdown().as_bytes());
}

fn sbom_fixture(name: &str) -> ScratchFolder {
    let dir = scratch_folder("cli", name);
    let version = env!("CARGO_PKG_VERSION");
    std::fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"ownserp\"\nversion = \"{version}\"\nlicense = \"MIT\"\n\n[dependencies]\nserde = \"1\"\n"
        ),
    )
    .expect("manifest");
    std::fs::write(
        dir.join("Cargo.lock"),
        format!(
            "version = 4\n\n[[package]]\nname = \"ownserp\"\nversion = \"{version}\"\ndependencies = [\"serde\"]\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.200\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
        ),
    )
    .expect("lockfile");
    dir
}

#[test]
fn sbom_prints_a_cyclonedx_document_to_stdout() {
    let dir = sbom_fixture("sbom-stdout");
    let output = isolated(&dir)
        .env("SOURCE_DATE_EPOCH", "0")
        .args(["sbom", "--lockfile"])
        .arg(dir.join("Cargo.lock"))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    let value: ownserp_core::serde_json::Value =
        ownserp_core::serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(value["bomFormat"], "CycloneDX");
    assert_eq!(value["metadata"]["timestamp"], "1970-01-01T00:00:00Z");
    assert_eq!(
        value["metadata"]["component"]["purl"],
        format!("pkg:cargo/ownserp@{}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(value["components"][0]["purl"], "pkg:cargo/serde@1.0.200");
}

#[test]
fn sbom_with_a_missing_lockfile_is_a_usage_error_that_names_the_flag() {
    let dir = scratch_folder("cli", "sbom-missing");
    let output = isolated(&dir)
        .args(["sbom", "--lockfile"])
        .arg(dir.join("absent").join("Cargo.lock"))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(2), "{}", text_of(&output));
    assert!(output.stdout.is_empty());
    let text = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(text.contains("--lockfile"), "{text}");
    assert!(text.contains("is not a file"), "{text}");
}

#[test]
fn mcp_config_for_cursor_prints_json_and_a_note() {
    let dir = scratch_folder("cli", "mcp-config-cursor");
    let output = isolated(&dir)
        .args(["mcp-config", "--client", "cursor"])
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
    let value: ownserp_core::serde_json::Value =
        ownserp_core::serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(value["mcpServers"]["ownserp"]["command"], "ownserp");
    assert_eq!(value["mcpServers"]["ownserp"]["args"][0], "serve");
    let note = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        note.starts_with("ownserp: merge it into ~/.cursor/mcp.json"),
        "{note}"
    );
}

#[test]
fn mcp_config_accepts_plain_http_only_for_loopback_and_private_ip_literals() {
    let dir = scratch_folder("cli", "mcp-config-private-http");
    let run = |url: &str| {
        isolated(&dir)
            .args(["mcp-config", "--client", "cursor", "--url", url])
            .output()
            .expect("run")
    };
    for url in [
        "http://127.0.0.1:8777/mcp",
        "http://[::1]:8777/mcp",
        "http://10.0.0.5:8777",
        "http://10.0.0.5:8777/mcp",
        "http://192.168.1.2",
        "http://172.16.0.1",
        "http://172.31.0.1:8777/mcp",
        "http://169.254.1.1",
        "http://[fd00::1]:8777",
        "http://[fc00::1]/mcp",
        "http://[fe80::1]:8777/mcp",
        "https://search.example.com/mcp",
    ] {
        let output = run(url);
        assert_eq!(output.status.code(), Some(0), "{url}: {}", text_of(&output));
        let value: ownserp_core::serde_json::Value =
            ownserp_core::serde_json::from_slice(&output.stdout).expect("json");
        assert_eq!(value["mcpServers"]["ownserp"]["url"], url, "{url}");
    }
    for url in [
        "http://172.32.0.1",
        "http://172.15.0.1",
        "http://[2001:db8::1]",
        "http://example.com",
        "http://10.0.0.1.evil.com",
        "http://0x0a000001",
        "http://010.0.0.1",
        "http://10.1",
        "http://8.8.8.8:8777/mcp",
        "http://localhost.localdomain:8777/mcp",
        "http://ownserp.local:8777/mcp",
        "http://[fe80::1%25en0]:8777/mcp",
        "http://[fd00::10.0.0.1]:8777/mcp",
        "http://user@10.0.0.5:8777/mcp",
    ] {
        let output = run(url);
        assert_eq!(output.status.code(), Some(2), "{url}: {}", text_of(&output));
        assert!(output.stdout.is_empty(), "{url}");
        let text = String::from_utf8_lossy(&output.stderr).to_string();
        assert!(text.contains("private IP literal"), "{url}: {text}");
    }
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

#[cfg(unix)]
#[test]
fn doctor_lists_a_token_file_others_can_read_as_a_problem() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, profile) = scratch_with_profile("doctor-token-file");
    let tokens = dir.join("tokens");
    std::fs::write(&tokens, "ci:dddddddddddddddddddddddddddddddddddd\n").expect("tokens");
    std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let output = isolated(&dir)
        .args(["doctor", "--bearer-token-file"])
        .arg(&tokens)
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1), "{}", text_of(&output));
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(text.contains("chmod 600"), "{text}");
    assert!(text.contains("problems: "), "{text}");
    assert!(!text_of(&output).contains("dddddddd"), "{text}");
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

#[test]
fn passage_model_status_a_dry_run_sync_and_doctor_name_the_folder_and_download_nothing() {
    let (dir, profile) = scratch_with_profile("passage-model");
    let folder = dir
        .join(".local/share")
        .join("ownserp")
        .join("passage-model");
    let status = isolated(&dir)
        .args(["passage-model", "status"])
        .output()
        .expect("run");
    assert_eq!(status.status.code(), Some(0), "{}", text_of(&status));
    let text = text_of(&status);
    assert!(
        text.contains("state: not installed; research picks passages by word match"),
        "{text}"
    );
    assert!(
        text.contains(&format!("folder: {}", folder.display())),
        "{text}"
    );

    let planned = isolated(&dir)
        .args(["passage-model", "sync", "--dry-run"])
        .output()
        .expect("run");
    assert_eq!(planned.status.code(), Some(0), "{}", text_of(&planned));
    let text = text_of(&planned);
    assert!(
        text.contains("model.onnx: would be downloaded and verified (127737036 bytes)"),
        "{text}"
    );
    assert!(text.contains("dry run: nothing was downloaded"), "{text}");
    assert!(!folder.exists(), "a dry run creates nothing");

    std::fs::write(&profile, "enable_batch = \"maybe\"\n").expect("profile");
    let doctor = isolated(&dir)
        .args(["doctor", "--json"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    let value = parse_json(&doctor.stdout);
    assert_eq!(value["passageModel"]["state"], "notInstalled", "{value}");
    assert_eq!(
        value["passageModel"]["folder"],
        folder.display().to_string(),
        "{value}"
    );
}
