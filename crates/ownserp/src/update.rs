use anyhow::Context;
use ownserp_core::{UpdateStatus, check_for_update};

use crate::output::{rendered, write_output};
use crate::runtime;

pub(crate) fn run(json: bool) -> anyhow::Result<()> {
    let status = runtime::block_on_and_stop(runtime::current_thread()?, check_for_update())
        .context("checking for a newer release")?;
    write_output(std::io::stdout().lock(), &rendering(&status, json))
}

fn rendering(status: &UpdateStatus, json: bool) -> Vec<u8> {
    rendered(json, &status.to_json(), &[status.summary()])
}

#[cfg(test)]
mod tests {
    use ownserp_core::serde_json::Value;

    use super::*;

    fn behind() -> UpdateStatus {
        UpdateStatus {
            current: "2.0.0".to_owned(),
            latest: Some("2.0.1".to_owned()),
            update_available: true,
            command: Some("brew upgrade ownserp"),
        }
    }

    #[test]
    fn the_text_answer_is_the_summary_on_one_line() {
        let status = behind();
        let text = String::from_utf8(rendering(&status, false)).expect("utf8");
        assert_eq!(text, format!("{}\n", status.summary()));
        assert!(text.contains("brew upgrade ownserp"), "{text}");
    }

    #[test]
    fn the_json_answer_is_one_line_with_every_field() {
        let text = String::from_utf8(rendering(&behind(), true)).expect("utf8");
        assert_eq!(text.lines().count(), 1, "{text}");
        let value: Value = ownserp_core::serde_json::from_str(&text).expect("json");
        assert_eq!(value["current"], "2.0.0");
        assert_eq!(value["latest"], "2.0.1");
        assert_eq!(value["updateAvailable"], true);
        assert_eq!(value["command"], "brew upgrade ownserp");
    }
}
