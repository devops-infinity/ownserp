//! Tests for the ownserp serve, doctor, and token commands.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failed setup step or expectation panics and fails the test"
)]

mod support;

use support::{
    isolated, parse_json, profile_flags, scratch_with_profile, scratch_with_profile_text, text_of,
};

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

#[test]
fn doctor_lists_every_check_and_every_problem_then_exits_one() {
    let (dir, profile) = scratch_with_profile_text(
        "doctor-problems",
        "request_timeout_secs = 0\ncache_max_bytes = 2147483648\nrate_limit_per_minute = 100001\n",
    );
    make_read_only(&profile);
    let output = isolated(&dir)
        .args(["doctor"])
        .args(profile_flags(&dir, &profile))
        .env("OWNSERP_BIND", "127.0.0.1:2222")
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        text.contains("failed: request_timeout_secs is 0\n     fix: Use 1 to 600"),
        "{text}"
    );
    assert!(text.contains("cache_max_bytes is 2147483648"), "{text}");
    assert!(
        text.contains("rate_limit_per_minute, which does nothing any more"),
        "{text}"
    );
    assert!(text.contains("2 problems, see below"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.starts_with("  ok       API key ")
                && line.ends_with("****-key from the environment")),
        "{text}"
    );
    assert!(
        text.lines()
            .last()
            .is_some_and(|line| line.starts_with("Result: failed. ")),
        "{text}"
    );
    assert!(output.stderr.is_empty(), "the verdict is printed once");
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
    assert!(
        text.contains("needs a bearer token on every bind"),
        "{text}"
    );
    assert!(!text.contains("budget"), "{text}");
}

#[test]
fn serve_on_an_open_bind_asks_only_for_a_token() {
    let (dir, profile) = scratch_with_profile("open-bind-serve");
    let output = isolated(&dir)
        .args(["serve", "--http", "--bind", "0.0.0.0:0"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1), "{}", text_of(&output));
    let text = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(text.contains("needs a bearer token"), "{text}");
}

#[cfg(unix)]
#[test]
fn a_stop_signal_ends_a_stdio_server_whose_client_stays() {
    use std::io::{BufRead, Write};
    for signal in ["-INT", "-TERM", "-HUP"] {
        let (dir, profile) = scratch_with_profile("stdio-signal");
        let mut child = isolated(&dir)
            .arg("serve")
            .args(profile_flags(&dir, &profile))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn");
        let mut input = child.stdin.take().expect("stdin");
        input.write_all(b"{not json\n").expect("a line");
        let mut answer = String::new();
        std::io::BufReader::new(child.stdout.take().expect("stdout"))
            .read_line(&mut answer)
            .expect("an answer");
        assert!(answer.contains("-32700"), "{answer}");
        let sent = std::process::Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .expect("kill");
        assert!(sent.success(), "{signal}");
        let ended = child.wait().expect("the server ends");
        assert_eq!(ended.code(), Some(0), "{signal}");
        drop(input);
    }
}

#[test]
fn a_client_that_leaves_during_a_call_ends_a_stdio_server_without_a_problem() {
    use std::io::{BufRead, Write};
    for closes_stdout in [false, true] {
        let (dir, profile) = scratch_with_profile("stdio-client-gone");
        let mut child = isolated(&dir)
            .env("RUST_LOG", "info")
            .arg("serve")
            .args(profile_flags(&dir, &profile))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn");
        let mut input = child.stdin.take().expect("stdin");
        let mut output = std::io::BufReader::new(child.stdout.take().expect("stdout"));
        input
            .write_all(concat!(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","#,
                r#""capabilities":{},"clientInfo":{"name":"gone","version":"0"}}}"#,
                "\n",
            ).as_bytes())
            .expect("initialize");
        let mut answer = String::new();
        output.read_line(&mut answer).expect("an answer");
        assert!(answer.contains("serverInfo"), "{answer}");
        drop(child.stderr.take());
        let output = (!closes_stdout).then_some(output);
        input
            .write_all(concat!(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                "\n",
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"usage","arguments":{}}}"#,
                "\n",
            ).as_bytes())
            .expect("a call");
        drop(input);
        let ended = child.wait().expect("the server ends");
        drop(output);
        assert_eq!(ended.code(), Some(0), "stdout closed: {closes_stdout}");
        let kept = ownserp_core::recorded_problems(&dir.join("ledger"));
        assert!(
            kept.iter().all(|problem| problem.code != "internal.error"),
            "{kept:?}"
        );
    }
}

#[test]
fn serve_refuses_to_start_without_a_token_on_every_bind() {
    let (dir, profile) = scratch_with_profile("serve-require");
    let output = isolated(&dir)
        .args(["serve", "--http"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).expect("utf8");
    for expected in [
        "serve --http needs a bearer token on every bind",
        "ownserp token create <name>",
        "the stdio transport (ownserp serve without --http) needs no token",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(!text.contains("require_token"), "{text}");
    let removed = isolated(&dir)
        .args(["serve", "--http", "--require-token"])
        .output()
        .expect("run");
    assert_eq!(removed.status.code(), Some(2), "{}", text_of(&removed));
}

#[test]
fn a_removed_key_leaves_the_profile_at_the_first_start_and_opens_nothing() {
    let (dir, profile) = scratch_with_profile_text(
        "serve-require-upkeep",
        "require_token = false\npack = \"scale\"\n",
    );
    let serve = isolated(&dir)
        .args(["serve", "--http"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert!(!serve.status.success(), "{}", text_of(&serve));
    assert!(
        text_of(&serve).contains("needs a bearer token on every bind"),
        "{}",
        text_of(&serve)
    );
    assert_eq!(
        std::fs::read_to_string(&profile).expect("profile"),
        "pack = \"scale\"\n"
    );
    let doctor = isolated(&dir)
        .arg("doctor")
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    let text = text_of(&doctor)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for part in [
        "brought profile.toml up to date: removed require_token (line 1)",
        "require_token is gone since 4.0.0",
        "ownserp token create <name>",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

fn make_read_only(profile: &std::path::Path) {
    let mut access = std::fs::metadata(profile).expect("stat").permissions();
    access.set_readonly(true);
    std::fs::set_permissions(profile, access).expect("read-only");
}

#[test]
fn a_read_only_profile_with_the_removed_require_token_key_is_refused_by_serve_and_token_create() {
    let (dir, profile) =
        scratch_with_profile_text("serve-require-removed", "require_token = false\n");
    make_read_only(&profile);
    let expected = "sets require_token, which is removed because serve --http now requires a bearer token on every bind";
    let serve = isolated(&dir)
        .args(["serve", "--http"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert!(!serve.status.success(), "{}", text_of(&serve));
    assert!(text_of(&serve).contains(expected), "{}", text_of(&serve));
    let create = token(&dir, &profile, &["create", "ci"]);
    assert!(!create.status.success(), "{}", text_of(&create));
    assert!(text_of(&create).contains(expected), "{}", text_of(&create));
    assert!(
        text_of(&create).contains("ownserp token create <name>"),
        "{}",
        text_of(&create)
    );
}

#[test]
fn create_refuses_a_name_the_bearer_token_file_already_uses() {
    let (dir, profile) = scratch_with_profile("serve-token-clash");
    let tokens = dir.join("static-tokens");
    std::fs::write(&tokens, "ci:cccccccccccccccccccccccccccccccccccc\n").expect("tokens");
    #[cfg(unix)]
    std::fs::set_permissions(&tokens, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .expect("mode");
    let file = tokens.display().to_string();
    let refused = token(
        &dir,
        &profile,
        &["create", "ci", "--bearer-token-file", &file],
    );
    assert!(!refused.status.success(), "{}", text_of(&refused));
    assert!(
        text_of(&refused).contains("the name ci is already taken"),
        "{}",
        text_of(&refused)
    );
    assert!(!dir.join(".config/ownserp/tokens.json").exists());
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
    assert!(text.starts_with("Name  Status  Id"), "{text}");
    assert!(text.contains("\nci    active  "), "{text}");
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
        text_of(&revoked).starts_with("Revoked the token deploy."),
        "{}",
        text_of(&revoked)
    );
    let again = parse_json(&token(dir, profile, &["revoke", "deploy", "--json"]).stdout);
    assert_eq!(again["alreadyRevoked"], true);
    assert_eq!(again["token"]["status"], "revoked");
    let preview = token(dir, profile, &["remove", "deploy"]);
    assert_eq!(preview.status.code(), Some(2), "{}", text_of(&preview));
    assert!(
        text_of(&preview).starts_with("Would remove the token deploy."),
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
fn serve_names_a_bad_token_entry_and_refuses_only_without_a_good_one() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, profile) = scratch_with_profile("serve-token-file");
    let tokens = dir.join("tokens");
    std::fs::write(
        &tokens,
        "nakedsecret\nci:cccccccccccccccccccccccccccccccccccc\n",
    )
    .expect("tokens");
    std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let output = isolated(&dir)
        .args(["serve", "--http", "--bearer-token-file"])
        .arg(&tokens)
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).expect("utf8");
    assert!(text.contains("entry 1 has no name"), "{text}");
    assert!(text.contains("bearer token ci has fewer than"), "{text}");
    let mode = std::fs::metadata(&tokens)
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!text.contains("cccccccc"), "{text}");
    assert!(!text.contains("nakedsecret"), "{text}");
}

#[test]
fn doctor_names_a_bad_token_entry_as_a_warning() {
    let (dir, profile) = scratch_with_profile("doctor-token-file");
    let tokens = dir.join("tokens");
    std::fs::write(
        &tokens,
        "ci:dddddddddddddddddddddddddddddddddddd\nnakedsecret\n",
    )
    .expect("tokens");
    let output = isolated(&dir)
        .args(["doctor", "--json", "--bearer-token-file"])
        .arg(&tokens)
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    let value = parse_json(&output.stdout);
    let warnings = value["warnings"].to_string();
    assert!(warnings.contains("entry 2 has no name"), "{value}");
    assert!(!text_of(&output).contains("dddddddd"), "{value}");
    assert!(!text_of(&output).contains("nakedsecret"), "{value}");
}
