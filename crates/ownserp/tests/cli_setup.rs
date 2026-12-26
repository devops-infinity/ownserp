//! Tests for the ownserp setup commands and the removed variable warnings.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failed setup step or expectation panics and fails the test"
)]

mod support;

use support::{
    ScratchFolder, isolated, ownserp, parse_json, profile_flags, run_in, run_with_stdin,
    scratch_folder, scratch_with_profile, scratch_with_profile_text, text_of,
};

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
    assert!(text_of(&first).contains("Installed"), "{}", text_of(&first));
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
    let turned_on = isolated(&dir)
        .args(["skill", "auto-install", "on"])
        .output()
        .expect("run");
    assert_eq!(turned_on.status.code(), Some(0), "{}", text_of(&turned_on));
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
        text_of(&kept).starts_with("Kept the existing ownserp entry."),
        "{}",
        text_of(&kept)
    );
    assert_eq!(std::fs::read_to_string(&file).expect("read"), mine);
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
                line.contains("OWNSERP_CACHE_TTL_SECS: is now the cache_ttl_secs profile key")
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
fn a_profile_of_another_version_works_and_names_its_unknown_keys_once() {
    let (dir, profile) = scratch_with_profile_text(
        "profile-version",
        "version = 2\nallowed_tools = [\"usage\"]\nnew_key = 1\nother_key = 2\n",
    );
    let warning = "uses the keys it knows and ignores new_key, other_key";
    for (words, code) in [
        (&["search", "rust"][..], 2),
        (&["token", "create", "ci"], 0),
        (&["token", "remove", "ci", "--yes"], 0),
        (&["config", "show"], 0),
    ] {
        let output = isolated(&dir)
            .env_remove("RUST_LOG")
            .args(words)
            .arg("--profile")
            .arg(&profile)
            .output()
            .expect("run");
        let text = text_of(&output).replace("\n", " ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(output.status.code(), Some(code), "{words:?}: {text}");
        assert_eq!(text.matches(warning).count(), 1, "{words:?}: {text}");
    }
    let doctor = run_in(&dir, &profile, &["doctor", "--json"]);
    let report = parse_json(&doctor.stdout);
    let warnings = report["warnings"].as_array().expect("warnings");
    assert_eq!(
        warnings
            .iter()
            .filter(|line| line.as_str().is_some_and(|line| line.contains(warning)))
            .count(),
        1,
        "{report}"
    );
}

#[test]
fn removed_variables_draw_one_warning_block_and_change_nothing() {
    let (dir, profile) =
        scratch_with_profile_text("journey-renamed", "allowed_tools = [\"usage\"]\n");
    let tool = isolated(&dir)
        .env("OWNSERP_DEFAULT_FRESHNESS", "/elsewhere")
        .env("OWNSERP_CACHE_TTL_SECS", "900")
        .env("OWNSERP_TRUSTED_PROXIES", "10.0.0.0/8")
        .env("OWNSERP_PER_CALL_CREDIT_CEILING", "500")
        .args(["search", "rust"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(tool.status.code(), Some(2), "{}", text_of(&tool));
    let stderr = String::from_utf8_lossy(&tool.stderr).to_string();
    assert!(stderr.contains("ownserp.tool_disabled"), "{stderr}");
    assert_eq!(
        stderr.matches("ignored removed variables").count(),
        1,
        "{stderr}"
    );
    for expected in [
        "  OWNSERP_CACHE_TTL_SECS: is now the cache_ttl_secs profile key\n",
        "  OWNSERP_DEFAULT_FRESHNESS: is now the default_freshness profile key\n",
        "  OWNSERP_TRUSTED_PROXIES: is removed with no replacement\n",
        "  OWNSERP_PER_CALL_CREDIT_CEILING: is now the per_call_credit_ceiling profile key\n",
    ] {
        assert!(stderr.contains(expected), "{expected}: {stderr}");
    }
    assert!(!stderr.contains("10.0.0.0/8"), "{stderr}");
    assert!(!stderr.contains("/elsewhere"), "{stderr}");

    let serve = isolated(&dir)
        .env("OWNSERP_REQUIRE_TOKEN", "false")
        .args(["serve", "--http"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert_eq!(serve.status.code(), Some(1), "{}", text_of(&serve));
    assert!(
        String::from_utf8_lossy(&serve.stderr)
            .contains("OWNSERP_REQUIRE_TOKEN: is removed with no replacement"),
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

#[cfg(target_os = "linux")]
#[test]
fn an_unreachable_keychain_names_the_reason_and_not_the_library_state() {
    let dir = scratch_folder("cli", "no-session-bus");
    let output = isolated(&dir)
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/ownserp-test-bus",
        )
        .args(["config", "delete-api-key"])
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1));
    let told = String::from_utf8_lossy(&output.stderr);
    assert!(told.contains("keychain failure"), "{told}");
    assert_eq!(told.matches("Failed to connect").count(), 1, "{told}");
    assert!(!told.contains("No default store"), "{told}");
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
    let forced = isolated(&dir)
        .args(["skill", "install", "--force", "--to"])
        .arg(&skills)
        .output()
        .expect("run");
    let kept = std::fs::read_to_string(folder.join("SKILL.md")).expect("read");
    assert_eq!(forced.status.code(), Some(2), "{}", text_of(&forced));
    assert_eq!(kept, "# edited by hand\n");
}

#[test]
fn each_change_command_answers_with_one_json_document() {
    let dir = scratch_folder("cli", "json-changes");
    let json_of = |words: &[&str]| {
        let output = isolated(&dir).args(words).output().expect("run");
        assert_eq!(output.status.code(), Some(0), "{}", text_of(&output));
        parse_json(&output.stdout)
    };
    let skills = dir.join("skills").display().to_string();
    let installed = json_of(&["skill", "install", "--to", &skills, "--json"]);
    assert_eq!(installed["copies"][0]["outcome"], "installed");
    let off = json_of(&["skill", "auto-install", "off", "--json"]);
    assert_eq!(off["switch"], "off");
    let turned_on = json_of(&["skill", "auto-install", "on", "--json"]);
    assert_eq!(turned_on["switch"], "on");
    let plan = json_of(&["passage-model", "sync", "--dry-run", "--json"]);
    assert_eq!(plan["files"][0]["needsDownload"], true, "{plan}");
    let written = json_of(&["mcp-config", "--client", "cursor", "--write", "--json"]);
    assert_eq!(written["change"], "created", "{written}");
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
        note.starts_with("Merge it into ~/.cursor/mcp.json"),
        "{note}"
    );
}

#[test]
fn mcp_config_accepts_plain_http_for_every_local_address_and_name_only() {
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
        "http://[fd00::10.0.0.1]:8777/mcp",
        "http://192.168.1.5:8777",
        "http://100.64.0.1:8777",
        "http://nas.lan:8777",
        "http://nas:8777",
        "http://localhost.localdomain:8777/mcp",
        "http://ownserp.local:8777/mcp",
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
        "http://0x08080808",
        "http://134744072",
        "http://nas.lan.example.com",
        "http://010.0.0.1",
        "http://10.1",
        "http://8.8.8.8:8777/mcp",
        "http://[fe80::1%25en0]:8777/mcp",
        "http://user@10.0.0.5:8777/mcp",
    ] {
        let output = run(url);
        assert_eq!(output.status.code(), Some(2), "{url}: {}", text_of(&output));
        assert!(output.stdout.is_empty(), "{url}");
        let text = String::from_utf8_lossy(&output.stderr).to_string();
        assert!(
            text.contains("a local address or a local name"),
            "{url}: {text}"
        );
    }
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
    assert!(text.contains("State:       not installed\n"), "{text}");
    assert!(
        text.contains("Without it:  research picks passages by word match.\n"),
        "{text}"
    );
    assert!(
        text.contains(&format!("Folder:      {}\n", folder.display())),
        "{text}"
    );

    let planned = isolated(&dir)
        .args(["passage-model", "sync", "--dry-run"])
        .output()
        .expect("run");
    assert_eq!(planned.status.code(), Some(0), "{}", text_of(&planned));
    let text = text_of(&planned);
    assert!(
        text.lines().any(|line| line.starts_with("model.onnx ")
            && line.contains("128 MB")
            && line.ends_with("would be downloaded and verified")),
        "{text}"
    );
    assert!(text.contains("Nothing was downloaded"), "{text}");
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
