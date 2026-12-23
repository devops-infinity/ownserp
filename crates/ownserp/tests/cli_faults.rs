//! Tests for a stdio server that starts although something is wrong.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failed setup step or expectation panics and fails the test"
)]

mod support;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use ownserp_core::serde_json::{self, Value, json};
use support::{
    clear_environment, isolated, profile_flags, scratch_with_profile, scratch_with_profile_text,
    text_of,
};

const ANSWER_WAIT: Duration = Duration::from_secs(20);
const HEAL_WAIT: Duration = Duration::from_secs(15);

struct Client {
    child: Child,
    input: Option<ChildStdin>,
    lines: Receiver<String>,
    last_id: u64,
    instructions: String,
    messages: Vec<Value>,
}

impl Client {
    fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn");
        let output = child.stdout.take().expect("stdout");
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        let mut client = Self {
            input: child.stdin.take(),
            child,
            lines,
            last_id: 0,
            instructions: String::new(),
            messages: Vec::new(),
        };
        let opened = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "fault-test", "version": "1"}
            }),
        );
        client.instructions = opened["result"]["instructions"]
            .as_str()
            .unwrap_or_else(|| panic!("no instructions: {opened}"))
            .to_owned();
        client.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        client
    }

    fn send(&mut self, message: &Value) {
        let input = self.input.as_mut().expect("open input");
        writeln!(input, "{message}").expect("write");
        input.flush().expect("flush");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.last_id += 1;
        let id = self.last_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self.lines.recv_timeout(ANSWER_WAIT).expect("an answer");
            let message: Value = serde_json::from_str(&line).expect("a JSON line");
            if message["id"] == json!(id) {
                return message;
            }
            self.messages.push(message);
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let answer = self.request("tools/call", json!({"name": tool, "arguments": arguments}));
        answer["result"].clone()
    }

    fn usage(&mut self) -> Value {
        self.call("usage", json!({}))["structuredContent"].clone()
    }

    fn problem(&mut self, code: &str) -> Option<Value> {
        self.usage()["problems"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|problem| problem["code"] == code)
            .cloned()
    }

    fn until_solved(&mut self, code: &str) {
        let started = Instant::now();
        while self
            .problem(code)
            .is_none_or(|problem| problem["isOpen"] == true)
        {
            assert!(
                started.elapsed() < HEAL_WAIT,
                "{code} stays open: {}",
                self.usage()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Waits for a message that the server sends right after the answer that already shows the change.
    fn until_told(&mut self, is_wanted: impl Fn(&Value) -> bool) {
        let started = Instant::now();
        while !self.messages.iter().any(&is_wanted) {
            assert!(started.elapsed() < HEAL_WAIT, "{:?}", self.messages);
            std::thread::sleep(Duration::from_millis(50));
            self.usage();
        }
    }

    fn tool_names(&mut self) -> Vec<String> {
        self.request("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("a name").to_owned())
            .collect()
    }

    fn close(mut self) -> Option<i32> {
        drop(self.input.take());
        self.child.wait().expect("wait").code()
    }
}

fn serve(dir: &Path, profile: &Path) -> Command {
    let mut command = isolated(dir);
    command.arg("serve").args(profile_flags(dir, profile));
    command
}

#[test]
fn a_broken_profile_closes_the_paid_tools_names_the_fix_and_opens_them_again_once_it_is_good() {
    let (dir, profile) = scratch_with_profile_text("fault-profile", "allowed_tools = [\"usa\n");
    let mut client = Client::start(&mut serve(&dir, &profile));
    for part in [
        "settings.unusable",
        "TOML error",
        "ownserp doctor",
        "usage lists all",
    ] {
        assert!(
            client.instructions.contains(part),
            "{part}: {}",
            client.instructions
        );
    }
    let refused = client.call("search", json!({"q": "tides"}));
    assert_eq!(refused["isError"], true, "{refused}");
    let body = &refused["structuredContent"];
    assert_eq!(body["code"], "ownserp.config_error", "{body}");
    assert_eq!(body["mayBeBilled"], false, "{body}");
    assert!(body.to_string().contains("settings.unusable"), "{body}");
    assert!(
        !body.to_string().contains("ledger.unwritten"),
        "one fault is one problem: {body}"
    );
    assert!(client.problem("settings.unusable").is_some());
    std::fs::write(&profile, "allowed_tools = [\"usage\"]\n").expect("a good profile");
    client.until_solved("settings.unusable");
    assert_eq!(client.tool_names(), ["usage"], "the corrected list counts");
    client.until_told(|message| message["method"] == "notifications/tools/list_changed");
    client.until_told(|message| {
        message["method"] == "notifications/message"
            && message["params"]["data"]["code"] == "settings.unusable"
    });
    assert_eq!(client.close(), Some(0));
}

#[test]
fn a_fault_that_was_never_solved_ends_with_an_error_code() {
    let (dir, profile) = scratch_with_profile_text("fault-exit", "allowed_tools = [\"usa\n");
    let client = Client::start(&mut serve(&dir, &profile));
    assert_eq!(client.close(), Some(1));
}

#[test]
fn a_malformed_key_closes_only_the_paid_tools() {
    let (dir, profile) = scratch_with_profile("fault-key");
    let mut client = Client::start(serve(&dir, &profile).env("SERPER_API_KEY", "abc\ndef-secret"));
    assert!(
        client.instructions.contains("api_key.unusable"),
        "{}",
        client.instructions
    );
    assert!(!client.instructions.contains("def-secret"));
    let refused = client.call("search", json!({"q": "tides"}));
    assert_eq!(refused["structuredContent"]["code"], "ownserp.auth_missing");
    let plan = client.call(
        "research",
        json!({"question": "how do tides work", "isPlanOnly": true}),
    );
    assert!(!plan.to_string().contains("def-secret"), "{plan}");
    assert!(client.problem("api_key.unusable").is_some());
    assert_eq!(client.close(), Some(0));
}

#[test]
fn a_ledger_of_a_newer_build_does_not_stop_the_start_and_counts_once_it_is_gone() {
    let (dir, profile) = scratch_with_profile("fault-ledger");
    let ledger = dir.join("ledger");
    std::fs::create_dir_all(&ledger).expect("folder");
    let file = ledger.join("calls.jsonl");
    std::fs::write(&file, "{\"v\":99}\n").expect("a newer ledger");
    let mut client = Client::start(&mut serve(&dir, &profile));
    assert!(
        client.instructions.contains("ledger.unwritten"),
        "{}",
        client.instructions
    );
    let problem = client.problem("ledger.unwritten").expect("the problem");
    assert_eq!(problem["isOpen"], true, "{problem}");
    assert_eq!(
        std::fs::read_to_string(&file).expect("read"),
        "{\"v\":99}\n",
        "a newer file is never touched"
    );
    std::fs::rename(&file, dir.join("newer.jsonl")).expect("moved away");
    client.until_solved("ledger.unwritten");
    assert_eq!(client.close(), Some(0));
}

#[test]
fn a_flag_that_an_update_removed_is_told_without_its_value_and_does_not_end_the_server() {
    let (dir, profile) = scratch_with_profile("fault-flag");
    let mut client =
        Client::start(serve(&dir, &profile).args(["--old-flag=hush-hush", "--gone", "hush-hush"]));
    let told = client.usage().to_string();
    for part in ["setting.without_effect", "--old-flag", "--gone"] {
        assert!(told.contains(part), "{part}: {told}");
    }
    assert!(!told.contains("hush-hush"), "{told}");
    assert_eq!(client.close(), Some(0));
    let http = isolated(&dir)
        .args(["serve", "--http", "--old-flag"])
        .args(profile_flags(&dir, &profile))
        .stdin(Stdio::null())
        .output()
        .expect("run");
    assert_eq!(http.status.code(), Some(2), "{}", text_of(&http));
}

#[test]
fn a_misspelled_flag_that_closes_tools_never_opens_them() {
    let (dir, profile) = scratch_with_profile("fault-misspelled");
    let mut client = Client::start(serve(&dir, &profile).args(["--allowed-tool", "search"]));
    assert!(
        client.instructions.contains("settings.unusable"),
        "{}",
        client.instructions
    );
    let refused = client.call("scrape", json!({"url": "https://example.com/"}));
    let body = &refused["structuredContent"];
    assert_eq!(body["code"], "ownserp.config_error", "{refused}");
    for part in ["--allowed-tool in", "--allowed-tools"] {
        assert!(body["message"].to_string().contains(part), "{part}: {body}");
    }
    assert!(client.usage()["calls"].is_number());
    assert_eq!(client.close(), Some(1));
}

#[test]
fn an_http_server_with_a_broken_profile_does_not_start_on_guessed_rules() {
    let (dir, profile) =
        scratch_with_profile_text("fault-http", "http = true\nrequest_timeout_secs = 0\n");
    let output = serve(&dir, &profile)
        .stdin(Stdio::null())
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1), "{}", text_of(&output));
    assert!(
        text_of(&output).contains("request_timeout_secs is 0"),
        "{}",
        text_of(&output)
    );
}

#[test]
fn without_a_home_folder_the_server_answers_and_only_usage_and_status_are_open() {
    let (dir, _profile) = scratch_with_profile("fault-home");
    let mut client = Client::start(isolated(&dir).env_remove("HOME").arg("serve"));
    assert!(
        client.instructions.contains("settings.unusable"),
        "{}",
        client.instructions
    );
    let refused = client.call("search", json!({"q": "tides"}));
    assert_eq!(refused["structuredContent"]["code"], "ownserp.config_error");
    assert!(client.usage()["calls"].is_number());
    assert_eq!(client.close(), Some(1));
}

#[cfg(unix)]
#[test]
fn a_program_that_another_version_replaced_is_told_and_goes_on() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, profile) = scratch_with_profile("fault-program");
    let program = dir.join("ownserp");
    std::fs::copy(env!("CARGO_BIN_EXE_ownserp"), &program).expect("copy");
    let mut command = Command::new(&program);
    clear_environment(&mut command)
        .env("HOME", dir.join("home"))
        .env("RUST_LOG", "off")
        .env("SERPER_API_KEY", "abcdefgh-test-key")
        .arg("serve")
        .args(profile_flags(&dir, &profile));
    let mut client = Client::start(&mut command);
    let fresh = dir.join("fresh");
    std::fs::write(
        &fresh,
        "#!/bin/sh\necho 'OwnSERP 99.0.0 (commit x, built 2026-12-24)'\n",
    )
    .expect("a new program");
    std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o755)).expect("mode");
    std::fs::rename(&fresh, &program).expect("install");
    let started = Instant::now();
    let told = loop {
        if let Some(problem) = client.problem("program.replaced") {
            break problem;
        }
        assert!(started.elapsed() < HEAL_WAIT, "{}", client.usage());
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(
        told["message"]
            .as_str()
            .is_some_and(|message| message.contains("99.0.0")),
        "{told}"
    );
    assert!(
        told["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("/mcp")),
        "{told}"
    );
    assert_eq!(client.close(), Some(0));
}

#[test]
fn doctor_lists_the_recorded_problems_in_its_page_and_its_json() {
    let (dir, profile) = scratch_with_profile("fault-doctor");
    ownserp_core::note_skill_copy(&dir.join("ledger"), Some("the folder is read-only"));
    let page = isolated(&dir)
        .arg("doctor")
        .args(profile_flags(&dir, &profile))
        .env_remove("SERPER_API_KEY")
        .output()
        .expect("run");
    let text = text_of(&page);
    assert!(text.contains("code: skill_copy.unwritten"), "{text}");
    assert!(
        text.contains("fix: Run ownserp skill install, which names the cause."),
        "{text}"
    );
    let report = isolated(&dir)
        .args(["doctor", "--json"])
        .args(profile_flags(&dir, &profile))
        .env_remove("SERPER_API_KEY")
        .output()
        .expect("run");
    let body: Value = serde_json::from_slice(&report.stdout).expect("json");
    let problem = &body["recordedProblems"][0];
    assert_eq!(problem["code"], "skill_copy.unwritten", "{body}");
    assert_eq!(problem["whoCanFix"], "operator", "{body}");
}

const OLD_PROFILE: &str = "version = 1\n# my prices\npack = \"standard\"\ncache_ttl_secs = 900\nqps = 50\nenable_batch = false\n";
const PROFILE_OF_TODAY: &str =
    "version = 1\n# my prices\npack = \"standard\"\nenable_batch = false\n";

fn old_profile(name: &str) -> (support::ScratchFolder, std::path::PathBuf) {
    let (dir, profile) = scratch_with_profile_text(name, OLD_PROFILE);
    make_old(&profile);
    (dir, profile)
}

fn make_old(profile: &Path) {
    let before_the_change = std::time::UNIX_EPOCH + Duration::from_secs(1_793_000_000);
    std::fs::File::options()
        .write(true)
        .open(profile)
        .and_then(|file| file.set_modified(before_the_change))
        .expect("an old file");
}

#[test]
fn a_server_brings_an_old_profile_up_to_date_and_tells_it_once() {
    let (dir, profile) = old_profile("upkeep-serve");
    let mut client = Client::start(&mut serve(&dir, &profile));
    assert_eq!(
        std::fs::read_to_string(&profile).expect("profile"),
        PROFILE_OF_TODAY
    );
    let told = |answer: &Value| {
        answer["structuredContent"]["problems"]
            .to_string()
            .matches("removed cache_ttl_secs = 900 (line 4), removed qps (line 5)")
            .count()
    };
    let first = client.call("locations", json!({}));
    assert_eq!(told(&first), 1, "{first}");
    let second = client.call("locations", json!({}));
    assert_eq!(told(&second), 0, "{second}");
    assert!(client.problem("settings.updated").is_some());
    client.close();

    std::fs::write(&profile, "cache_ttl_secs = 900\n").expect("written again");
    let mut client = Client::start(&mut serve(&dir, &profile));
    client.usage();
    client.close();
    assert_eq!(
        std::fs::read_to_string(&profile).expect("profile"),
        "cache_ttl_secs = 900\n"
    );
}

#[test]
fn a_start_that_is_killed_at_any_moment_leaves_a_whole_profile() {
    let (dir, profile) = old_profile("upkeep-kill");
    for round in 0..40_u64 {
        std::fs::write(&profile, OLD_PROFILE).expect("profile");
        make_old(&profile);
        let _ = std::fs::remove_dir_all(dir.join(".local"));
        let mut start = isolated(&dir)
            .args(["config", "show"])
            .args(profile_flags(&dir, &profile))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn");
        std::thread::sleep(Duration::from_millis(round % 20));
        let _ = start.kill();
        start.wait().expect("ended");
        let found = std::fs::read_to_string(&profile).expect("profile");
        assert!(
            found == OLD_PROFILE || found == PROFILE_OF_TODAY,
            "round {round}: {found}"
        );
    }
    let output = isolated(&dir)
        .args(["config", "show"])
        .args(profile_flags(&dir, &profile))
        .output()
        .expect("run");
    assert!(output.status.success(), "{}", text_of(&output));
    assert_eq!(
        std::fs::read_to_string(&profile).expect("profile"),
        PROFILE_OF_TODAY
    );
}
