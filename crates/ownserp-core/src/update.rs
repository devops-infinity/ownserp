use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::capped_body::{CappedBody, read_body_capped};
use crate::config::{config_dir_from, local_app_data_dir_from, process_env};
use crate::error::{Error, GITHUB_RETRY_REMEDY, Result, code};
use crate::outbound::{AnswerLimit, Outbound};

const OWNER: &str = "devops-infinity";
const REPO: &str = "ownserp";
const IN_CONTAINER_ENV: &str = "OWNSERP_IN_CONTAINER";
const LATEST_URL: &str = "https://api.github.com/repos/{owner}/{repo}/releases/latest";
const TIMEOUT_SECS: u64 = 10;
const CONNECT_TIMEOUT_SECS: u64 = 5;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const SHELL_INSTALLER: &str = "curl --proto '=https' --tlsv1.2 -LsSf https://github.com/devops-infinity/ownserp/releases/latest/download/ownserp-installer.sh | sh";
const WINDOWS_INSTALLER: &str = "powershell -ExecutionPolicy Bypass -c \"irm https://github.com/devops-infinity/ownserp/releases/latest/download/ownserp-installer.ps1 | iex\"";
const UNUSABLE_ANSWER_REMEDY: &str = "Check https://www.githubstatus.com, or read the latest release at https://github.com/devops-infinity/ownserp/releases.";

/// Result of comparing this build with the latest GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateStatus {
    /// Version of this build.
    pub current: String,
    /// Latest released version, when it could be read.
    pub latest: Option<String>,
    /// Whether the latest release is newer than this build.
    pub update_available: bool,
    /// Command that upgrades this install, when the install method is known.
    pub command: Option<&'static str>,
}

impl UpdateStatus {
    /// Status as a JSON object with camelCase keys.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "current": self.current,
            "latest": self.latest,
            "updateAvailable": self.update_available,
            "command": self.command,
        })
    }

    /// One-line summary for the terminal.
    pub fn summary(&self) -> String {
        match (&self.latest, self.update_available) {
            (Some(latest), true) => match self.command {
                Some(command) => format!(
                    "ownserp {} is behind {}, upgrade with: {}",
                    self.current, latest, command
                ),
                None => format!(
                    "ownserp {} is behind {}, download it from https://github.com/{OWNER}/{REPO}/releases",
                    self.current, latest
                ),
            },
            (Some(latest), false) if is_newer(&self.current, latest) => format!(
                "ownserp {} is newer than the latest release ({latest})",
                self.current
            ),
            (Some(latest), false) => {
                format!("ownserp {} is the latest release ({latest})", self.current)
            }
            (None, _) => format!(
                "ownserp {}; the latest release could not be read, so check https://github.com/{OWNER}/{REPO}/releases",
                self.current
            ),
        }
    }
}

/// Asks GitHub for the latest release and compares it with this build.
pub async fn check_for_update() -> Result<UpdateStatus> {
    let url = LATEST_URL.replace("{owner}", OWNER).replace("{repo}", REPO);
    let is_in_container = in_container_from(&process_env) || container_marker_present();
    check_within(&update_client()?, &url, is_in_container).await
}

fn update_client() -> Result<Outbound> {
    Outbound::new(
        AnswerLimit::Total(Duration::from_secs(TIMEOUT_SECS)),
        Duration::from_secs(CONNECT_TIMEOUT_SECS),
        reqwest::redirect::Policy::default,
        "building the update client",
    )
}

async fn check_within(client: &Outbound, url: &str, is_in_container: bool) -> Result<UpdateStatus> {
    let response = client
        .send(true, |http| {
            http.get(url)
                .header("accept", "application/vnd.github+json")
        })
        .await
        .map_err(|error| Error::network("asking GitHub for the latest release", error))?;
    let status = response.status().as_u16();
    if status == 403 || status == 429 {
        return Err(Error::Refused {
            code: code::UPDATE_RATE_LIMITED,
            message: "GitHub declined the release lookup, usually a rate limit".to_owned(),
            remedy: "Wait a few minutes and run the command again.",
        });
    }
    if !(200..300).contains(&status) {
        return Err(lookup_failure(
            status,
            format!("the GitHub release lookup failed with HTTP {status}"),
        ));
    }
    let body = read_capped(response, status).await?;
    let body: Value = serde_json::from_slice(&body).map_err(|_| {
        lookup_failure(
            status,
            format!("the GitHub release lookup answered {status} with a body that is not JSON"),
        )
    })?;
    let tag = body
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(describe(
        tag.as_deref(),
        crate::VERSION,
        &current_exe(),
        is_in_container,
        installer_prefix(&process_env).as_deref(),
    ))
}

fn lookup_failure(status: u16, message: String) -> Error {
    Error::Refused {
        code: code::UPSTREAM_FAILED,
        message,
        remedy: if (500..600).contains(&status) {
            GITHUB_RETRY_REMEDY
        } else {
            UNUSABLE_ANSWER_REMEDY
        },
    }
}

async fn read_capped(response: reqwest::Response, status: u16) -> Result<Vec<u8>> {
    match read_body_capped(response, MAX_BODY_BYTES)
        .await
        .map_err(|error| Error::network("reading the GitHub release", error))?
    {
        CappedBody::Whole(body) => Ok(body),
        CappedBody::Announced(_) | CappedBody::Overran => Err(lookup_failure(
            status,
            format!(
                "the GitHub release answer (HTTP {status}) is larger than {MAX_BODY_BYTES} bytes"
            ),
        )),
    }
}

fn release_tag(tag: &str) -> Option<String> {
    let version = normalize_version(tag);
    let is_numeric =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    (version.split('.').count() == 3 && version.split('.').all(is_numeric)).then_some(version)
}

fn describe(
    tag: Option<&str>,
    current: &str,
    executable: &Path,
    is_in_container: bool,
    installer_prefix: Option<&Path>,
) -> UpdateStatus {
    let latest = tag.and_then(release_tag);
    let update_available = latest
        .as_deref()
        .is_some_and(|latest| is_newer(latest, current));
    UpdateStatus {
        current: current.to_owned(),
        latest,
        update_available,
        command: upgrade_command(executable, is_in_container, installer_prefix),
    }
}

fn normalize_version(tag: &str) -> String {
    let tag = tag.trim();
    let tag = tag.strip_prefix('v').unwrap_or(tag);
    tag.split(['+', '-']).next().unwrap_or(tag).to_owned()
}

pub(crate) fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

// The shell and PowerShell installers record where they put the binary in this receipt.
fn installer_prefix(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let folder = if cfg!(windows) {
        local_app_data_dir_from(env)
    } else {
        config_dir_from(env)
    }?;
    let receipt = std::fs::read(folder.join("ownserp-receipt.json")).ok()?;
    let receipt: Value = serde_json::from_slice(&receipt).ok()?;
    receipt
        .get("install_prefix")
        .and_then(Value::as_str)
        .map(PathBuf::from)
}

fn put_there_by_installer(executable: &Path, prefix: &Path) -> bool {
    let folder = executable.parent();
    folder == Some(prefix)
        || folder.is_some_and(|folder| folder.ends_with("bin") && folder.parent() == Some(prefix))
}

fn upgrade_command(
    executable: &Path,
    is_in_container: bool,
    installer_prefix: Option<&Path>,
) -> Option<&'static str> {
    if is_in_container {
        return Some(
            "docker pull ghcr.io/devops-infinity/ownserp:latest, then restart the container",
        );
    }
    let resolved = std::fs::canonicalize(executable).ok();
    std::iter::once(executable)
        .chain(resolved.as_deref())
        .find_map(|path| channel_command(path, installer_prefix))
}

fn channel_command(executable: &Path, installer_prefix: Option<&Path>) -> Option<&'static str> {
    let path = executable.to_string_lossy().replace('\\', "/");
    if path.contains("/Cellar/") || path.contains("homebrew") || path.contains("linuxbrew") {
        return Some("brew upgrade ownserp");
    }
    if installer_prefix.is_some_and(|prefix| put_there_by_installer(executable, prefix)) {
        return Some(if cfg!(windows) {
            WINDOWS_INSTALLER
        } else {
            SHELL_INSTALLER
        });
    }
    if path.contains("/.cargo/bin/") {
        return Some("cargo install --locked ownserp");
    }
    if path.contains("/node_modules/") || path.contains("/_npx/") || path.contains("/.npm/") {
        return Some("npm install -g @devops-infinity/ownserp");
    }
    None
}

fn in_container_from(env: &impl Fn(&str) -> Option<String>) -> bool {
    env(IN_CONTAINER_ENV).as_deref() == Some("1")
}

fn container_marker_present() -> bool {
    Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists()
}

fn current_exe() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn status_for(tag: &str, current: &str) -> UpdateStatus {
        describe(
            Some(tag),
            current,
            Path::new("/usr/local/bin/ownserp"),
            false,
            None,
        )
    }

    async fn release_answering(template: ResponseTemplate) -> (MockServer, String) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/releases/latest"))
            .and(header("accept", "application/vnd.github+json"))
            .respond_with(template)
            .mount(&server)
            .await;
        let url = format!("{}/releases/latest", server.uri());
        (server, url)
    }

    async fn check(template: ResponseTemplate, is_in_container: bool) -> Result<UpdateStatus> {
        let (_server, url) = release_answering(template).await;
        check_within(&update_client()?, &url, is_in_container).await
    }

    #[tokio::test]
    async fn the_update_client_connects_directly_while_a_proxy_is_set() {
        use crate::outbound::proxy_probe;

        if let Some(url) = proxy_probe::child_upstream() {
            proxy_probe::assert_a_proxied_client_fails(&url).await;
            let status = check_within(&update_client().expect("client"), &url, false)
                .await
                .expect("the direct lookup succeeds");
            assert_eq!(status.latest.as_deref(), Some("99.0.0"));
            return;
        }
        let (server, url) = release_answering(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"tag_name": "v99.0.0"})),
        )
        .await;
        let output = tokio::task::spawn_blocking(move || {
            proxy_probe::run_child(
                "update::tests::the_update_client_connects_directly_while_a_proxy_is_set",
                &url,
                &proxy_probe::closed_port_url(),
            )
        })
        .await
        .expect("join");
        proxy_probe::assert_child_passed(&output);
        let seen = server.received_requests().await.unwrap_or_default();
        assert_eq!(
            seen.len(),
            1,
            "only the direct request reaches the upstream"
        );
    }

    #[tokio::test]
    async fn the_release_lookup_does_not_name_this_tool() {
        let (server, url) = release_answering(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"tag_name": "v1.0.0"})),
        )
        .await;
        check_within(&update_client().expect("client"), &url, false)
            .await
            .expect("the lookup is answered");
        assert_eq!(
            crate::test_upstream::assert_requests_name_no_tool(&server).await,
            1
        );
    }

    #[tokio::test]
    async fn a_refused_or_throttled_lookup_is_a_rate_limit() {
        for status in [403, 429] {
            let error = check(ResponseTemplate::new(status), false)
                .await
                .expect_err("refused");
            assert_eq!(error.code(), code::UPDATE_RATE_LIMITED, "{status}");
        }
    }

    #[tokio::test]
    async fn another_failed_status_is_an_upstream_failure() {
        for (status, retryable) in [(500, true), (503, true), (404, false)] {
            let error = check(ResponseTemplate::new(status), false)
                .await
                .expect_err("failed");
            assert_eq!(error.code(), code::UPSTREAM_FAILED, "{status}");
            assert_eq!(
                error.to_string(),
                format!("the GitHub release lookup failed with HTTP {status}")
            );
            assert_eq!(error.is_retryable(), retryable, "{status}");
            assert!(
                error.remedy().contains("githubstatus.com"),
                "{}",
                error.remedy()
            );
            assert!(!error.remedy().contains("API key"), "{}", error.remedy());
        }
    }

    #[tokio::test]
    async fn an_answer_past_the_size_cap_is_refused() {
        let body = format!("{{\"tag_name\":\"{}\"}}", "9".repeat(MAX_BODY_BYTES));
        let error = check(ResponseTemplate::new(200).set_body_string(body), false)
            .await
            .expect_err("too large");
        assert!(error.to_string().contains("larger than"), "{error}");
    }

    #[tokio::test]
    async fn a_release_answer_with_a_long_body_and_many_assets_is_read() {
        let answer = serde_json::json!({
            "tag_name": "v999.0.0",
            "body": "x".repeat(120 * 1024),
        });
        let status = check(ResponseTemplate::new(200).set_body_json(answer), false)
            .await
            .expect("status");
        assert_eq!(status.latest.as_deref(), Some("999.0.0"));
    }

    #[tokio::test]
    async fn an_answer_that_is_not_json_is_refused() {
        let error = check(ResponseTemplate::new(200).set_body_string("<html>"), false)
            .await
            .expect_err("not json");
        assert!(error.to_string().contains("not JSON"), "{error}");
    }

    #[tokio::test]
    async fn a_release_answer_names_the_latest_version() {
        let answer = serde_json::json!({ "tag_name": "v999.0.0" });
        let status = check(ResponseTemplate::new(200).set_body_json(answer), true)
            .await
            .expect("status");
        assert_eq!(status.current, crate::VERSION);
        assert_eq!(status.latest.as_deref(), Some("999.0.0"));
        assert!(status.update_available);
        assert_eq!(
            status.command,
            Some("docker pull ghcr.io/devops-infinity/ownserp:latest, then restart the container")
        );
        let untagged = check(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({})),
            false,
        )
        .await
        .expect("status");
        assert!(untagged.latest.is_none());
        assert!(!untagged.update_available);
    }

    #[test]
    fn the_json_status_carries_every_field() {
        let json = status_for("v2.0.1", "2.0.0").to_json();
        assert_eq!(
            json,
            serde_json::json!({
                "current": "2.0.0",
                "latest": "2.0.1",
                "updateAvailable": true,
                "command": null,
            })
        );
        let unread = describe(
            None,
            "2.0.0",
            Path::new("/usr/local/bin/ownserp"),
            true,
            None,
        )
        .to_json();
        assert_eq!(unread["latest"], Value::Null);
        assert_eq!(unread["updateAvailable"], false);
        assert_eq!(
            unread["command"],
            "docker pull ghcr.io/devops-infinity/ownserp:latest, then restart the container"
        );
    }

    #[test]
    fn a_tag_is_read_without_its_prefix_or_suffix() {
        assert_eq!(normalize_version("v2.1.0"), "2.1.0");
        assert_eq!(normalize_version("2.0.1"), "2.0.1");
        assert_eq!(normalize_version("v2.0.1-rc.1"), "2.0.1");
        assert_eq!(normalize_version(" 2.0.1 "), "2.0.1");
    }

    #[test]
    fn a_higher_version_is_newer_and_an_equal_one_is_not() {
        assert!(is_newer("2.0.1", "2.0.0"));
        assert!(is_newer("2.1.0", "2.0.9"));
        assert!(is_newer("10.0.0", "9.9.9"));
        assert!(!is_newer("2.0.0", "2.0.0"));
        assert!(!is_newer("1.9.9", "2.0.0"));
    }

    #[test]
    fn only_a_version_tag_counts_as_a_release() {
        assert_eq!(release_tag("v2.1.0").as_deref(), Some("2.1.0"));
        assert_eq!(release_tag("2.1.0").as_deref(), Some("2.1.0"));
        assert_eq!(release_tag("v2.1.0-rc.1").as_deref(), Some("2.1.0"));
        for bad in [
            "nightly",
            "v2.1",
            "v.2.1.0",
            "2.x.0",
            "v2.1.x",
            "\u{1b}[31mv9.9.9",
            "999.0.0\u{1b}[31m",
            "999.0.0\u{9b}31m",
            "v999.0.0.1",
            "999.0.0rc1",
            "release-2.1.0",
            "",
        ] {
            assert_eq!(release_tag(bad), None, "{bad:?}");
        }
        let status = status_for("nightly", "2.0.0");
        assert!(status.latest.is_none());
        assert!(!status.update_available);
        assert!(status.summary().contains("could not be read"));
        assert!(
            status.summary().contains("/releases"),
            "{}",
            status.summary()
        );
        assert!(!is_newer("nightly", "2.0.0"));
    }

    #[test]
    fn a_build_ahead_of_the_release_says_so() {
        let status = status_for("v2.0.0", "2.1.0");
        assert!(!status.update_available);
        assert_eq!(
            status.summary(),
            "ownserp 2.1.0 is newer than the latest release (2.0.0)"
        );
    }

    #[test]
    fn the_container_variable_counts_only_with_the_value_one() {
        for (value, expected) in [
            (Some("1"), true),
            (Some("true"), false),
            (Some(" 1"), false),
            (None, false),
        ] {
            let env = |name: &str| {
                value
                    .filter(|_| name == IN_CONTAINER_ENV)
                    .map(str::to_owned)
            };
            assert_eq!(in_container_from(&env), expected, "{value:?}");
        }
    }

    #[test]
    fn the_channel_decides_the_upgrade_command() {
        assert_eq!(
            upgrade_command(
                Path::new("/opt/homebrew/Cellar/ownserp/2.0.0/bin/ownserp"),
                false,
                None
            ),
            Some("brew upgrade ownserp")
        );
        assert_eq!(
            upgrade_command(Path::new("/home/someone/.cargo/bin/ownserp"), false, None),
            Some("cargo install --locked ownserp")
        );
        assert_eq!(
            upgrade_command(Path::new("/usr/lib/node_modules/.bin/ownserp"), false, None),
            Some("npm install -g @devops-infinity/ownserp")
        );
        assert_eq!(
            upgrade_command(Path::new("/usr/local/bin/ownserp"), false, None),
            None
        );
        assert_eq!(
            upgrade_command(Path::new("/usr/local/bin/ownserp"), true, None),
            Some("docker pull ghcr.io/devops-infinity/ownserp:latest, then restart the container")
        );
    }

    #[test]
    fn a_windows_path_finds_its_channel() {
        assert_eq!(
            upgrade_command(
                Path::new(r"C:\Users\someone\.cargo\bin\ownserp.exe"),
                false,
                None
            ),
            Some("cargo install --locked ownserp")
        );
        assert_eq!(
            upgrade_command(
                Path::new(
                    r"C:\Users\someone\AppData\Roaming\npm\node_modules\@devops-infinity\ownserp\ownserp.exe"
                ),
                false,
                None
            ),
            Some("npm install -g @devops-infinity/ownserp")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_the_homebrew_cellar_is_upgraded_by_homebrew() {
        let scratch = crate::scratch_dir::ScratchDir::new("update-brew-link");
        let cellar = scratch
            .path()
            .join("Cellar")
            .join("ownserp")
            .join("3.0.0")
            .join("bin");
        std::fs::create_dir_all(&cellar).expect("cellar");
        let binary = cellar.join("ownserp");
        std::fs::write(&binary, b"").expect("binary");
        let bin = scratch.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        let link = bin.join("ownserp");
        std::os::unix::fs::symlink(&binary, &link).expect("link");
        assert_eq!(
            upgrade_command(&link, false, None),
            Some("brew upgrade ownserp")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_the_installer_put_there_is_upgraded_by_the_installer() {
        let executable = Path::new("/home/someone/.cargo/bin/ownserp");
        for prefix in ["/home/someone/.cargo", "/home/someone/.cargo/bin"] {
            assert_eq!(
                upgrade_command(executable, false, Some(Path::new(prefix))),
                Some(SHELL_INSTALLER),
                "{prefix}"
            );
        }
        assert_eq!(
            upgrade_command(executable, false, Some(Path::new("/opt/elsewhere"))),
            Some("cargo install --locked ownserp")
        );
        let scratch = crate::scratch_dir::ScratchDir::new("install-receipt");
        let folder = scratch.path().join("ownserp");
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(
            folder.join("ownserp-receipt.json"),
            r#"{"install_prefix":"/home/someone/.cargo"}"#,
        )
        .expect("receipt");
        let home = scratch.path().display().to_string();
        let env = move |name: &str| (name == "XDG_CONFIG_HOME").then(|| home.clone());
        assert_eq!(
            installer_prefix(&env),
            Some(PathBuf::from("/home/someone/.cargo"))
        );
        assert_eq!(installer_prefix(&|_| None), None);
    }

    #[test]
    fn an_up_to_date_status_says_so() {
        let status = status_for("v2.0.0", "2.0.0");
        assert!(!status.update_available);
        assert!(status.summary().contains("is the latest release"));
    }

    #[test]
    fn a_newer_release_names_the_command() {
        let status = status_for("v2.0.1", "2.0.0");
        assert!(status.update_available);
        assert!(status.summary().contains("releases"));
    }
}
