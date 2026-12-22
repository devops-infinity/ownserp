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
    pub(crate) commands: Vec<String>,
}

impl CommandExit {
    pub(crate) fn error(code: u8, message: impl Into<String>) -> anyhow::Error {
        Self::with_commands(code, message, Vec::new())
    }

    pub(crate) fn usage(message: impl Into<String>) -> anyhow::Error {
        Self::error(USAGE, message)
    }

    pub(crate) fn with_commands(
        code: u8,
        message: impl Into<String>,
        commands: Vec<String>,
    ) -> anyhow::Error {
        anyhow::Error::new(Self {
            code,
            message: Some(message.into()),
            commands,
        })
    }

    pub(crate) fn silent(code: u8) -> anyhow::Error {
        anyhow::Error::new(Self {
            code,
            message: None,
            commands: Vec::new(),
        })
    }
}

impl std::fmt::Display for CommandExit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message.as_deref().unwrap_or("the command failed"))
    }
}

impl std::error::Error for CommandExit {}

const MAPPED: &[(&str, u8)] = &[
    ("ownserp.bad_request", USAGE),
    ("ownserp.tool_not_found", USAGE),
    ("ownserp.tool_disabled", USAGE),
    ("ownserp.caller_refused", USAGE),
    ("ownserp.run_once_key_reused", USAGE),
    ("ownserp.auth_missing", AUTH),
    ("ownserp.auth_failed", AUTH),
    ("ownserp.budget_refused", REFUSED),
    ("ownserp.credits_exhausted", REFUSED),
    ("ownserp.rate_limited", REFUSED),
    ("ownserp.caller_rate_limited", REFUSED),
    ("ownserp.auth_rate_limited", REFUSED),
    ("ownserp.update_rate_limited", REFUSED),
    ("ownserp.run_once_in_flight", REFUSED),
    ("ownserp.run_once_unknown", REFUSED),
    ("ownserp.upstream_failed", UPSTREAM),
    ("ownserp.deadline_exceeded", UPSTREAM),
    ("ownserp.cancelled", CANCELLED),
];

pub(crate) fn code_for(code: &str) -> u8 {
    MAPPED
        .iter()
        .find(|(known, _)| *known == code)
        .map_or(FAILURE, |(_, exit)| *exit)
}

pub(crate) fn code_for_error(error: &ownserp_core::Error) -> u8 {
    code_for(error.code())
}

/// The exit code a failed command ends with.
pub(crate) fn code_of(error: &anyhow::Error) -> u8 {
    if let Some(command_exit) = error.downcast_ref::<CommandExit>() {
        return command_exit.code;
    }
    error
        .downcast_ref::<ownserp_core::Error>()
        .map_or(FAILURE, code_for_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ownserp_core::ERROR_CODES;

    const PLAIN_FAILURE: &[&str] = &[
        "ownserp.busy",
        "ownserp.config_error",
        "ownserp.host_refused",
        "ownserp.internal_error",
        "ownserp.keychain_error",
        "ownserp.ledger_busy",
        "ownserp.ledger_fault",
        "ownserp.origin_refused",
        "ownserp.shutting_down",
        "ownserp.token_store_unreadable",
        "ownserp.unauthorized",
    ];

    #[test]
    fn error_codes_map_to_exit_codes() {
        for (code, expected) in MAPPED {
            assert_eq!(code_for(code), *expected, "{code}");
            assert_ne!(*expected, FAILURE, "{code}");
        }
        for code in PLAIN_FAILURE {
            assert_eq!(code_for(code), FAILURE, "{code}");
        }
        let rate_limited = code_for("ownserp.rate_limited");
        assert_eq!(code_for("ownserp.auth_rate_limited"), rate_limited);
        assert_eq!(code_for("ownserp.update_rate_limited"), rate_limited);
        assert_eq!(code_for("ownserp.caller_rate_limited"), rate_limited);
        assert_eq!(
            code_for("ownserp.caller_refused"),
            code_for("ownserp.tool_disabled")
        );
    }

    #[test]
    fn every_registry_code_is_decided_once() {
        for code in ERROR_CODES {
            let is_mapped = MAPPED.iter().any(|(name, _)| name == code);
            let is_plain = PLAIN_FAILURE.contains(code);
            assert!(is_mapped != is_plain, "{code} must sit in exactly one list");
        }
        for (code, _) in MAPPED {
            assert!(ERROR_CODES.contains(code), "{code} is not in the registry");
        }
        for code in PLAIN_FAILURE {
            assert!(ERROR_CODES.contains(code), "{code} is not in the registry");
        }
        assert_eq!(MAPPED.len() + PLAIN_FAILURE.len(), ERROR_CODES.len());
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
