pub(crate) const FAILURE: u8 = 1;
pub(crate) const USAGE: u8 = 2;
pub(crate) const AUTH: u8 = 3;
pub(crate) const REFUSED: u8 = 4;
pub(crate) const UPSTREAM: u8 = 5;
pub(crate) const CANCELLED: u8 = 130;

#[derive(Debug)]
pub(crate) struct CommandExit {
    pub(crate) code: u8,
    pub(crate) message: Option<String>,
}

impl CommandExit {
    pub(crate) fn error(code: u8, message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            code,
            message: Some(message.into()),
        })
    }

    pub(crate) fn silent(code: u8) -> anyhow::Error {
        anyhow::Error::new(Self {
            code,
            message: None,
        })
    }
}

impl std::fmt::Display for CommandExit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message.as_deref().unwrap_or("the command failed"))
    }
}

impl std::error::Error for CommandExit {}

pub(crate) fn code_for(code: &str) -> u8 {
    match code {
        "ownserp.bad_request" | "ownserp.tool_not_found" | "ownserp.tool_disabled" => USAGE,
        "ownserp.auth_missing" | "ownserp.auth_failed" => AUTH,
        "ownserp.budget_refused" | "ownserp.credits_exhausted" | "ownserp.rate_limited" => REFUSED,
        "ownserp.upstream_failed" | "ownserp.deadline_exceeded" => UPSTREAM,
        "ownserp.cancelled" => CANCELLED,
        _ => FAILURE,
    }
}

pub(crate) fn code_for_error(error: &ownserp_core::Error) -> u8 {
    code_for(error.code())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_map_to_exit_codes() {
        for (code, expected) in [
            ("ownserp.bad_request", 2),
            ("ownserp.tool_not_found", 2),
            ("ownserp.tool_disabled", 2),
            ("ownserp.auth_missing", 3),
            ("ownserp.auth_failed", 3),
            ("ownserp.budget_refused", 4),
            ("ownserp.credits_exhausted", 4),
            ("ownserp.rate_limited", 4),
            ("ownserp.upstream_failed", 5),
            ("ownserp.deadline_exceeded", 5),
            ("ownserp.cancelled", 130),
            ("ownserp.config_error", 1),
            ("ownserp.ledger_fault", 1),
            ("ownserp.internal_error", 1),
        ] {
            assert_eq!(code_for(code), expected, "{code}");
        }
    }

    #[test]
    fn a_core_error_maps_through_its_code() {
        assert_eq!(
            code_for_error(&ownserp_core::Error::MissingApiKey { cause: None }),
            AUTH
        );
        assert_eq!(code_for_error(&ownserp_core::Error::Cancelled), CANCELLED);
        assert_eq!(
            code_for_error(&ownserp_core::Error::Config("bad".to_owned())),
            FAILURE
        );
    }
}
