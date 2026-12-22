use anyhow::Context;
use ownserp_core::{UpdateStatus, check_for_update};

use crate::output::print;
use crate::runtime;
use crate::ui::{Page, Row};

const RELEASES_URL: &str = "https://github.com/devops-infinity/ownserp/releases";

pub(crate) fn run(json: bool) -> anyhow::Result<()> {
    let status = runtime::block_on_and_stop(runtime::current_thread()?, check_for_update())
        .context("checking for a newer release")?;
    print(json, &status.to_json(), |page| draw(page, &status))
}

fn state_words(status: &UpdateStatus) -> &'static str {
    match &status.latest {
        None => "the latest release could not be read",
        Some(_) if status.update_available => "a newer release is available",
        Some(latest) if *latest == status.current => "none, this is the latest release",
        Some(_) => "none, this build is newer than the latest release",
    }
}

fn draw(page: &mut Page, status: &UpdateStatus) {
    page.record(&[(
        "",
        vec![
            Row::new("Installed", &status.current),
            Row::new("Latest", status.latest.as_deref().unwrap_or("not known")),
            Row::new("Update", state_words(status)),
        ],
    )]);
    let step = match (&status.latest, status.command) {
        (Some(_), Some(command)) if status.update_available => ("Next:", command),
        (Some(_), None) if status.update_available => ("Next: download it from", RELEASES_URL),
        (None, _) => ("Next: read the latest release at", RELEASES_URL),
        _ => return,
    };
    page.blank();
    page.sentence(step.0);
    page.command(2, step.1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::fixtures::{at_both_widths, drawn};

    fn status(latest: Option<&str>, command: Option<&'static str>) -> UpdateStatus {
        UpdateStatus {
            current: "2.0.0".to_owned(),
            latest: latest.map(str::to_owned),
            update_available: latest == Some("2.0.1"),
            command,
        }
    }

    #[test]
    fn an_update_shows_both_versions_and_the_command_alone() {
        let behind = status(Some("2.0.1"), Some("brew upgrade ownserp"));
        let text = drawn(Some(40), |page| draw(page, &behind));
        assert!(text.contains("Next:\n  brew upgrade ownserp\n"), "{text}");
        let shown: Vec<String> = [
            behind,
            status(Some("2.0.1"), None),
            status(Some("2.0.0"), None),
            status(Some("1.9.0"), None),
            status(None, None),
        ]
        .iter()
        .map(|status| at_both_widths(|page| draw(page, status)))
        .collect();
        insta::assert_snapshot!("update", shown.join("\n"));
    }

    #[test]
    fn the_json_answer_keeps_every_field() {
        let value = status(Some("2.0.1"), Some("brew upgrade ownserp")).to_json();
        assert_eq!(value["current"], "2.0.0");
        assert_eq!(value["latest"], "2.0.1");
        assert_eq!(value["updateAvailable"], true);
        assert_eq!(value["command"], "brew upgrade ownserp");
    }
}
