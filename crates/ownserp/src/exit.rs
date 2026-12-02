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

    pub(crate) fn usage(message: impl Into<String>) -> anyhow::Error {
        Self::error(USAGE, message)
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

    const CORE_CODES: &[&str] = &[
        "ownserp.auth_missing",
        "ownserp.auth_failed",
        "ownserp.auth_rate_limited",
        "ownserp.bad_request",
        "ownserp.budget_refused",
        "ownserp.busy",
        "ownserp.cancelled",
        "ownserp.config_error",
        "ownserp.credits_exhausted",
        "ownserp.deadline_exceeded",
        "ownserp.host_refused",
        "ownserp.internal_error",
        "ownserp.keychain_error",
        "ownserp.ledger_fault",
        "ownserp.origin_refused",
        "ownserp.rate_limited",
        "ownserp.shutting_down",
        "ownserp.tool_disabled",
        "ownserp.tool_not_found",
        "ownserp.unauthorized",
        "ownserp.update_rate_limited",
        "ownserp.upstream_failed",
    ];

    const MAPPED: &[(&str, u8)] = &[
        ("ownserp.bad_request", USAGE),
        ("ownserp.tool_not_found", USAGE),
        ("ownserp.tool_disabled", USAGE),
        ("ownserp.auth_missing", AUTH),
        ("ownserp.auth_failed", AUTH),
        ("ownserp.budget_refused", REFUSED),
        ("ownserp.credits_exhausted", REFUSED),
        ("ownserp.rate_limited", REFUSED),
        ("ownserp.upstream_failed", UPSTREAM),
        ("ownserp.deadline_exceeded", UPSTREAM),
        ("ownserp.cancelled", CANCELLED),
    ];

    const PLAIN_FAILURES: &[&str] = &[
        "ownserp.auth_rate_limited",
        "ownserp.busy",
        "ownserp.config_error",
        "ownserp.host_refused",
        "ownserp.internal_error",
        "ownserp.keychain_error",
        "ownserp.ledger_fault",
        "ownserp.origin_refused",
        "ownserp.shutting_down",
        "ownserp.unauthorized",
        "ownserp.update_rate_limited",
    ];

    #[test]
    fn error_codes_map_to_exit_codes() {
        for (code, expected) in MAPPED {
            assert_eq!(code_for(code), *expected, "{code}");
            assert_ne!(*expected, FAILURE, "{code}");
        }
        for code in PLAIN_FAILURES {
            assert_eq!(code_for(code), FAILURE, "{code}");
        }
    }

    #[test]
    fn every_core_code_is_mapped_or_a_plain_failure() {
        for code in CORE_CODES {
            let mapped = MAPPED.iter().any(|(name, _)| name == code);
            let plain = PLAIN_FAILURES.contains(code);
            assert!(mapped != plain, "{code} must sit in exactly one list");
        }
        assert_eq!(MAPPED.len() + PLAIN_FAILURES.len(), CORE_CODES.len());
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
