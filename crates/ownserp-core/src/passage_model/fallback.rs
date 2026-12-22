use std::time::Duration;

use super::PassageModelState;

const INSTALL_STEP: &str = "run ownserp passage-model sync to download it now; the next research call that reads pages also downloads it by itself";
const RESYNC_STEP: &str = "run ownserp passage-model sync to download its files again now; the next research call that reads pages also does that by itself";
const DOWNLOADING_STEP: &str = "use this answer, and call research as usual: later calls use the passage model once its download ends";
const DOWNLOAD_FAILED_STEP: &str = "use this answer: a later research call tries the download again by itself, and ownserp passage-model status on the server shows the last failure";
const DATA_FOLDER_STEP: &str = "set HOME or XDG_DATA_HOME (LOCALAPPDATA on Windows) for the server so it has a data folder for the passage model";
const SCORING_TIME_STEP: &str =
    "call research again with a lower effort or maxPages, so scoring the passages fits its time";
const CANCELLED_STEP: &str = "call research again and let it finish";
const ISSUES_URL: &str = "https://github.com/devops-infinity/ownserp/issues";

/// Why research picked passages by word match instead of the passage model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fallback {
    Model(PassageModelState),
    Downloading,
    DownloadFailed(String),
    NoDataFolder,
    BudgetSpent(Duration),
    Cancelled,
    RuntimeFailed(String),
}

impl Fallback {
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Model(state) => state.reason(),
            Self::Downloading => {
                "the passage model, about 132 MB, is being downloaded in the background".to_owned()
            }
            Self::DownloadFailed(reason) => {
                format!("the passage model could not be downloaded: {reason}")
            }
            Self::NoDataFolder => "no absolute data folder holds the passage model".to_owned(),
            Self::BudgetSpent(budget) => format!(
                "scoring passages passed its {} second budget",
                budget.as_secs()
            ),
            Self::Cancelled => "the call was cancelled".to_owned(),
            Self::RuntimeFailed(reason) => format!("the passage model failed: {reason}"),
        }
    }

    pub(crate) fn next_step(&self) -> String {
        match self {
            Self::Model(state) => state.next_step().unwrap_or_else(report_step),
            Self::Downloading => DOWNLOADING_STEP.to_owned(),
            Self::DownloadFailed(_) => DOWNLOAD_FAILED_STEP.to_owned(),
            Self::NoDataFolder => DATA_FOLDER_STEP.to_owned(),
            Self::BudgetSpent(_) => SCORING_TIME_STEP.to_owned(),
            Self::Cancelled => CANCELLED_STEP.to_owned(),
            Self::RuntimeFailed(_) => report_step(),
        }
    }
}

fn report_step() -> String {
    format!(
        "ownserp {} cannot use the verified passage model; report it at {ISSUES_URL} with the output of ownserp doctor",
        crate::VERSION
    )
}

impl PassageModelState {
    /// The camelCase name of the state, as doctor and status report it.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Absent => "notInstalled",
            Self::Partial => "incomplete",
            Self::Damaged { .. } => "damaged",
            Self::Outdated => "olderRevision",
            Self::Unloadable { .. } => "cannotLoad",
            Self::Ready => "installed",
        }
    }

    /// A short phrase for the state, such as `incomplete` or `damaged (the reason)`.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Self::Absent => "not installed".to_owned(),
            Self::Partial => "incomplete".to_owned(),
            Self::Damaged { reason } => format!("damaged ({reason})"),
            Self::Outdated => "from an older pinned revision".to_owned(),
            Self::Unloadable { reason } => format!("verified but cannot load ({reason})"),
            Self::Ready => "installed".to_owned(),
        }
    }

    /// The step that lets research use the model, or None when it already can.
    #[must_use]
    pub fn next_step(&self) -> Option<String> {
        match self {
            Self::Absent => Some(INSTALL_STEP.to_owned()),
            Self::Partial | Self::Damaged { .. } | Self::Outdated => Some(RESYNC_STEP.to_owned()),
            Self::Unloadable { .. } => Some(report_step()),
            Self::Ready => None,
        }
    }

    fn reason(&self) -> String {
        match self {
            Self::Absent => "the passage model is not installed".to_owned(),
            Self::Ready => "the passage model is installed".to_owned(),
            other => format!("the passage model is {}", other.detail()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_state() -> Vec<PassageModelState> {
        vec![
            PassageModelState::Absent,
            PassageModelState::Partial,
            PassageModelState::Damaged {
                reason: "model.onnx does not match its pinned SHA-256".to_owned(),
            },
            PassageModelState::Outdated,
            PassageModelState::Unloadable {
                reason: "the network cannot be loaded".to_owned(),
            },
            PassageModelState::Ready,
        ]
    }

    #[test]
    fn every_model_state_has_a_unique_name_a_detail_and_a_step_unless_ready() {
        let states = every_state();
        let names: std::collections::BTreeSet<&str> =
            states.iter().map(PassageModelState::name).collect();
        assert_eq!(names.len(), states.len());
        for state in &states {
            assert!(!state.detail().is_empty(), "{state:?}");
            assert_eq!(
                state.next_step().is_none(),
                *state == PassageModelState::Ready,
                "{state:?}"
            );
        }
    }

    #[test]
    fn only_missing_or_damaged_files_send_the_caller_to_sync() {
        let sync = "ownserp passage-model sync";
        let cases = [
            (Fallback::Model(PassageModelState::Absent), true),
            (Fallback::Model(PassageModelState::Partial), true),
            (
                Fallback::Model(PassageModelState::Damaged {
                    reason: "x".to_owned(),
                }),
                true,
            ),
            (Fallback::Model(PassageModelState::Outdated), true),
            (
                Fallback::Model(PassageModelState::Unloadable {
                    reason: "x".to_owned(),
                }),
                false,
            ),
            (Fallback::BudgetSpent(Duration::from_secs(30)), false),
            (Fallback::Cancelled, false),
            (Fallback::Downloading, false),
            (Fallback::DownloadFailed("x".to_owned()), false),
            (Fallback::RuntimeFailed("x".to_owned()), false),
        ];
        for (fallback, names_sync) in cases {
            let step = fallback.next_step();
            assert_eq!(
                step.starts_with(&format!("run {sync}")),
                names_sync,
                "{step}"
            );
        }
        let data_folder_step = Fallback::NoDataFolder.next_step();
        assert!(
            data_folder_step.starts_with("set HOME"),
            "{data_folder_step}"
        );
        for fallback in [
            Fallback::Model(PassageModelState::Unloadable {
                reason: "x".to_owned(),
            }),
            Fallback::RuntimeFailed("x".to_owned()),
        ] {
            let step = fallback.next_step();
            assert!(step.contains(crate::VERSION), "{step}");
            assert!(step.contains(ISSUES_URL), "{step}");
        }
        assert_eq!(
            Fallback::Model(PassageModelState::Absent).reason(),
            "the passage model is not installed"
        );
        assert_eq!(Fallback::Cancelled.reason(), "the call was cancelled");
    }
}
