use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config::Settings;
use crate::error::{Error, Result, code};
use crate::file_stamp::{FileStamp, target_stamp_of};
use crate::sync::lock;
use crate::tools::specs::{STATUS_TOOL, USAGE_TOOL};

const TRY_AGAIN_AFTER: Duration = Duration::from_secs(1);
const CLOSED_REMEDY: &str = "Tell the user: the paid tools stay closed until the setting named here is correct, so nothing was sent or billed, and usage and status still work. `ownserp doctor` names the step. A corrected profile counts within a second, and a corrected flag or variable of the client's entry counts after a reconnect (/mcp in Claude Code).";

type Reload = Box<dyn Fn() -> Result<Settings> + Send + Sync>;

/// Why a stdio server cannot use its settings yet, and how it tries again.
pub struct StartFault {
    error: Error,
    reload: Reload,
    tried: Mutex<Tried>,
}

#[derive(Debug, Default)]
struct Tried {
    at: Option<Instant>,
    profile: Option<FileStamp>,
}

impl std::fmt::Debug for StartFault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StartFault")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl StartFault {
    /// A fault that is over as soon as `reload` returns settings.
    pub fn new(
        error: Error,
        reload: impl Fn() -> Result<Settings> + Send + Sync + 'static,
    ) -> Self {
        Self {
            error,
            reload: Box::new(reload),
            tried: Mutex::default(),
        }
    }

    pub(super) fn message(&self) -> String {
        self.error.problem_text()
    }

    /// The refusal of a tool that depends on the settings.
    pub(super) fn refusal_of(&self, tool: &str) -> Option<Error> {
        (!matches!(tool, STATUS_TOOL | USAGE_TOOL)).then(|| Error::Refused {
            code: code::CONFIG_ERROR,
            message: format!("ownserp cannot use its settings: {}", self.message()),
            remedy: CLOSED_REMEDY,
        })
    }

    /// The settings once they can be used; without a call, only a changed profile is worth another try.
    pub(super) fn try_again(&self, settings: &Settings, is_called: bool) -> Option<Settings> {
        let profile = settings
            .profile_path()
            .and_then(|path| target_stamp_of(path).ok().flatten());
        {
            let mut tried = lock(&self.tried);
            let has_changed = tried.at.is_none() || tried.profile != profile;
            let is_due = is_called && tried.at.is_none_or(|at| at.elapsed() >= TRY_AGAIN_AFTER);
            if !has_changed && !is_due {
                return None;
            }
            *tried = Tried {
                at: Some(Instant::now()),
                profile,
            };
        }
        (self.reload)().ok()
    }
}
