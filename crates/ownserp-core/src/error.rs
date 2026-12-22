use std::error::Error as StdError;

use serde_json::{Value, json};

use crate::redact::{client_text, redact_url_queries};
use crate::text;

const ERROR_MESSAGE_CHARS: usize = 500;
const RATE_LIMIT_RETRY_SECS: u64 = 60;
const RUN_ONCE_RETRY_SECS: u64 = 2;
const LEDGER_RECOVERY_RETRY_SECS: u64 = crate::ledger::RECOVERY_INTERVAL.as_secs();
pub(crate) const CALLING_SERPER: &str = "calling Serper";
pub(crate) const READING_SERPER: &str = "reading the Serper response";
pub(crate) const RUNNING_TOOL_CALL: &str = "running a tool call";
pub(crate) const MAY_BE_BILLED: &str = "mayBeBilled";
pub(crate) const HEALTH_RETRY_REMEDY: &str = "The health route is free, so nothing was billed. Wait, call `status` again, and check https://serper.betteruptime.com if it repeats.";
pub(crate) const GITHUB_RETRY_REMEDY: &str = "The lookup is free and nothing was changed. Wait a minute and run the command again, and check https://www.githubstatus.com if it repeats.";
const LEDGER_RECOVERY_REMEDY: &str = "The ledger failed a read or write that ownserp retries by itself, so paid calls resume once it succeeds. Nothing was sent or billed for this call: wait the seconds in retryAfterSecs and call again. If the refusal lasts for minutes, tell the operator, who runs `ownserp audit verify` and checks the ledger directory's permissions and free space.";

/// Result type whose error defaults to this crate's Error.
pub type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) mod code {
    pub(crate) const AUTH_MISSING: &str = "ownserp.auth_missing";
    pub(crate) const AUTH_FAILED: &str = "ownserp.auth_failed";
    pub(crate) const AUTH_RATE_LIMITED: &str = "ownserp.auth_rate_limited";
    pub(crate) const BAD_REQUEST: &str = "ownserp.bad_request";
    pub(crate) const BUDGET_REFUSED: &str = "ownserp.budget_refused";
    pub(crate) const BUSY: &str = "ownserp.busy";
    pub(crate) const CALLER_RATE_LIMITED: &str = "ownserp.caller_rate_limited";
    pub(crate) const CALLER_REFUSED: &str = "ownserp.caller_refused";
    pub(crate) const CANCELLED: &str = "ownserp.cancelled";
    pub(crate) const CONFIG_ERROR: &str = "ownserp.config_error";
    pub(crate) const CREDITS_EXHAUSTED: &str = "ownserp.credits_exhausted";
    pub(crate) const DEADLINE_EXCEEDED: &str = "ownserp.deadline_exceeded";
    pub(crate) const HOST_REFUSED: &str = "ownserp.host_refused";
    pub(crate) const INTERNAL_ERROR: &str = "ownserp.internal_error";
    pub(crate) const KEYCHAIN_ERROR: &str = "ownserp.keychain_error";
    pub(crate) const LEDGER_BUSY: &str = "ownserp.ledger_busy";
    pub(crate) const LEDGER_FAULT: &str = "ownserp.ledger_fault";
    pub(crate) const ORIGIN_REFUSED: &str = "ownserp.origin_refused";
    pub(crate) const RATE_LIMITED: &str = "ownserp.rate_limited";
    pub(crate) const RUN_ONCE_IN_FLIGHT: &str = "ownserp.run_once_in_flight";
    pub(crate) const RUN_ONCE_KEY_REUSED: &str = "ownserp.run_once_key_reused";
    pub(crate) const RUN_ONCE_UNKNOWN: &str = "ownserp.run_once_unknown";
    pub(crate) const SHUTTING_DOWN: &str = "ownserp.shutting_down";
    pub(crate) const TOKEN_STORE_UNREADABLE: &str = "ownserp.token_store_unreadable";
    pub(crate) const TOOL_DISABLED: &str = "ownserp.tool_disabled";
    pub(crate) const TOOL_NOT_FOUND: &str = "ownserp.tool_not_found";
    pub(crate) const UNAUTHORIZED: &str = "ownserp.unauthorized";
    pub(crate) const UPDATE_RATE_LIMITED: &str = "ownserp.update_rate_limited";
    pub(crate) const UPSTREAM_FAILED: &str = "ownserp.upstream_failed";

    pub(crate) const ALL: &[&str] = &[
        AUTH_MISSING,
        AUTH_FAILED,
        AUTH_RATE_LIMITED,
        BAD_REQUEST,
        BUDGET_REFUSED,
        BUSY,
        CALLER_RATE_LIMITED,
        CALLER_REFUSED,
        CANCELLED,
        CONFIG_ERROR,
        CREDITS_EXHAUSTED,
        DEADLINE_EXCEEDED,
        HOST_REFUSED,
        INTERNAL_ERROR,
        KEYCHAIN_ERROR,
        LEDGER_BUSY,
        LEDGER_FAULT,
        ORIGIN_REFUSED,
        RATE_LIMITED,
        RUN_ONCE_IN_FLIGHT,
        RUN_ONCE_KEY_REUSED,
        RUN_ONCE_UNKNOWN,
        SHUTTING_DOWN,
        TOKEN_STORE_UNREADABLE,
        TOOL_DISABLED,
        TOOL_NOT_FOUND,
        UNAUTHORIZED,
        UPDATE_RATE_LIMITED,
        UPSTREAM_FAILED,
    ];
}

/// Every stable ownserp.* error code the crate can return.
pub const ERROR_CODES: &[&str] = code::ALL;

pub(crate) fn io(context: &'static str) -> impl FnOnce(std::io::Error) -> Error {
    move |source| Error::Io { context, source }
}

pub(crate) fn json(context: &'static str) -> impl FnOnce(serde_json::Error) -> Error {
    move |source| Error::Json { context, source }
}

pub(crate) fn file_label(path: &std::path::Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("the ledger")
        .to_owned()
}

/// Which limit refused a paid call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BudgetCause {
    /// The call's reservation is above the per-call ceiling.
    Ceiling,
    /// The recorded spend leaves too little of the session budget.
    Spent,
    /// The call alone reserves more than the whole session budget.
    AboveBudget,
    /// Calls in flight in this process hold the rest of the budget.
    HeldHere,
    /// Calls in flight in other processes hold the rest of the budget.
    HeldElsewhere,
}

pub(crate) const HELD_RETRY_SECS: u64 = 5;

impl BudgetCause {
    /// Every cause, in a fixed order.
    pub const ALL: [Self; 5] = [
        Self::Ceiling,
        Self::Spent,
        Self::AboveBudget,
        Self::HeldHere,
        Self::HeldElsewhere,
    ];

    /// The name of the cause in an error body.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ceiling => "ceiling",
            Self::Spent => "spent",
            Self::AboveBudget => "aboveBudget",
            Self::HeldHere => "heldHere",
            Self::HeldElsewhere => "heldElsewhere",
        }
    }

    /// Whether waiting can free the credits the call needs.
    pub const fn frees_by_waiting(self) -> bool {
        matches!(self, Self::HeldHere | Self::HeldElsewhere)
    }

    const fn lead(self) -> &'static str {
        match self {
            Self::Ceiling => "per-call ceiling: ",
            Self::Spent => "ledger chain spent: ",
            Self::AboveBudget => "above the whole budget: ",
            Self::HeldHere => "held by this process: ",
            Self::HeldElsewhere => "held by other processes: ",
        }
    }

    const fn remedy(self) -> &'static str {
        match self {
            Self::Ceiling => {
                "Lower num, split the batch, or pick a cheaper tool: the call's reserved price is above per_call_credit_ceiling, so nothing was sent. The ceiling is compared with the reservation, which is the worst price: a scrape reserves 10 credits although it usually costs 2. When no cheaper call does the job, tell the operator, who raises per_call_credit_ceiling in the profile and restarts the server."
            }
            Self::Spent => {
                "Send a cheaper call when nextCalls offers one, or work from what you have and tell the operator: the credits recorded in the current ledger chain use up session_budget_credits, and waiting does not free them. The operator raises session_budget_credits in the profile and restarts the server. Abandoned rows, written for calls whose process stopped before they finished, count like any other row: only `ownserp audit rotate` clears them, and it archives the chain and starts the whole count again at zero, so the operator runs it only when a fresh budget is intended."
            }
            Self::AboveBudget => {
                "Pick a cheaper call: a lower num, a smaller batch, or research with maxPages 0. This call alone reserves more credits than session_budget_credits allows in total, so it can never run under this budget, whatever was spent. When no cheaper call does the job, tell the operator, who raises session_budget_credits in the profile and restarts the server."
            }
            Self::HeldHere => {
                "Calls still in flight in this process hold the rest of the budget. Wait the seconds in retryAfterSecs for them to finish, then call again; a held credit is freed or recorded when its call ends."
            }
            Self::HeldElsewhere => {
                "Another ownserp process on the same ledger holds the rest of the budget for its calls in flight. Wait the seconds in retryAfterSecs and call again: the credits come back when those calls end. If that process died, its credits keep counting as spent. Only the operator can stop the other process or give each server its own ledger directory."
            }
        }
    }
}

pub(crate) fn budget_refused(cause: BudgetCause, detail: &str) -> Error {
    Error::BudgetRefused {
        cause,
        message: format!("{}{detail}", cause.lead()),
        retry_after_secs: cause.frees_by_waiting().then_some(HELD_RETRY_SECS),
    }
}

pub(crate) fn ledger_recovering(detail: &str) -> Error {
    Error::Refused {
        code: code::LEDGER_FAULT,
        message: format!("ledger: {detail}"),
        remedy: LEDGER_RECOVERY_REMEDY,
    }
}

/// Every failure in the crate; each maps to a stable ownserp.* code and a remedy.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// No Serper API key was found.
    #[error("missing Serper API key")]
    MissingApiKey {
        /// Why the keychain lookup failed, when it did.
        cause: Option<String>,
    },
    /// The caller's arguments were refused.
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    /// The caller's arguments were refused at a known field.
    #[error("invalid arguments: {message}")]
    InvalidField {
        /// What is wrong with the field.
        message: String,
        /// JSON Pointer to the field in the arguments, such as /num.
        pointer: String,
    },
    /// Serper answered with an error status, or with a 2xx body that cannot be used.
    #[error("upstream returned {status}: {message}")]
    Upstream {
        /// HTTP status from Serper.
        status: u16,
        /// Error text from Serper.
        message: String,
    },
    /// Serper refused the call for its rate limit.
    #[error("upstream rate limit: {message}")]
    RateLimited {
        /// Error text from Serper.
        message: String,
    },
    /// The Serper account has no credits left.
    #[error("Serper credits exhausted: {message}")]
    CreditsExhausted {
        /// Error text from Serper.
        message: String,
    },
    /// The call would pass the per-call ceiling or the session budget.
    #[error("budget refused: {message}")]
    BudgetRefused {
        /// Which limit refused the call.
        cause: BudgetCause,
        /// What was refused and why.
        message: String,
        /// Seconds after which held credits may be free, when waiting can help.
        retry_after_secs: Option<u64>,
    },
    /// A request failed in transit to Serper or in the GitHub release lookup, or an HTTP client could not be built.
    #[error("network failure while {context}")]
    Network {
        /// What the request was doing.
        context: &'static str,
        /// Underlying error.
        #[source]
        source: Box<dyn StdError + Send + Sync + 'static>,
    },
    /// A setting is invalid or missing.
    #[error("configuration: {0}")]
    Config(String),
    /// The OS keychain failed.
    #[error("keychain failure while {context}")]
    Keychain {
        /// What the keychain call was doing.
        context: &'static str,
        /// Underlying error.
        #[source]
        source: Box<dyn StdError + Send + Sync + 'static>,
    },
    /// The cost ledger could not be read or written.
    #[error("ledger: {0}")]
    Ledger(String),
    /// Another process held the ledger lock too long.
    #[error("ledger busy: {0}")]
    LedgerBusy(String),
    /// A file or stream operation failed.
    #[error("input or output failure while {context}")]
    Io {
        /// What the operation was doing.
        context: &'static str,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// JSON could not be read or written.
    #[error("json failure while {context}")]
    Json {
        /// What the operation was doing.
        context: &'static str,
        /// Underlying error.
        #[source]
        source: serde_json::Error,
    },
    /// A result could not be shaped for the caller.
    #[error("result shaping failed: {0}")]
    Projection(String),
    /// No tool has the requested name.
    #[error("tool {name} is not available in this configuration")]
    UnknownTool {
        /// Requested tool name, cleaned for display.
        name: String,
    },
    /// The tool exists but the setting that turns it on is off.
    #[error("tool {name} is turned off by {switch}")]
    ToolDisabled {
        /// Disabled tool.
        name: String,
        /// Setting that turns the tool on.
        switch: &'static str,
    },
    /// The caller policy does not let this bearer token's caller run the tool.
    #[error("{0}")]
    CallerRefused(String),
    /// The caller used up a window of the caller policy.
    #[error("{message}")]
    CallerRateLimited {
        /// Which window was used up and when it opens again.
        message: String,
        /// Seconds until the window opens again.
        retry_after_secs: u64,
    },
    /// The caller cancelled the request.
    #[error("request cancelled")]
    Cancelled,
    /// The call ran past the server's deadline.
    #[error("the call passed the server's deadline")]
    DeadlineExceeded,
    /// Serper could not be reached.
    #[error("could not reach Serper")]
    ConnectFailed {
        /// Underlying error.
        #[source]
        source: Box<dyn StdError + Send + Sync + 'static>,
    },
    /// The server is full, and room frees after a known wait.
    #[error("{message}")]
    Busy {
        /// What is full.
        message: String,
        /// Step that clears the error.
        remedy: &'static str,
        /// Seconds until room is expected to free.
        retry_after_secs: u64,
    },
    /// A request was refused with its own code and remedy.
    #[error("{message}")]
    Refused {
        /// Stable ownserp.* error code.
        code: &'static str,
        /// What was refused and why.
        message: String,
        /// Step that clears the error.
        remedy: &'static str,
    },
}

const LEFT_FOR_SERPER_REMEDY: &str = "The request had already left for Serper, so the call may already have been billed. `usage` already counts it at its price, and Serper does not say whether it billed it. Check network reachability, then send the call again only when its answer is worth paying for twice.";
const CANCELLED_REMEDY: &str = "Call the tool again only if the work is still needed: the cancelled call may already have been billed. `usage` already counts it at its price, and Serper does not say whether it billed it.";
const CANCELLED_WAITING_REMEDY: &str = "Call the tool again if the work is still needed: the cancelled call only waited for an identical call, so it was not sent and nothing was billed for it.";

pub(crate) fn cancelled_waiting() -> Error {
    Error::Refused {
        code: code::CANCELLED,
        message: "request cancelled while it waited for an identical call".to_owned(),
        remedy: CANCELLED_WAITING_REMEDY,
    }
}

impl Error {
    /// A budget refusal for `cause` with `detail` as its message.
    pub fn budget(cause: BudgetCause, detail: &str) -> Self {
        budget_refused(cause, detail)
    }

    /// The limit that refused a paid call, for a budget refusal.
    pub const fn budget_cause(&self) -> Option<BudgetCause> {
        match self {
            Self::BudgetRefused { cause, .. } => Some(*cause),
            _ => None,
        }
    }

    /// Wraps a transport error with what the request was doing.
    pub fn network(context: &'static str, source: impl StdError + Send + Sync + 'static) -> Self {
        Self::Network {
            context,
            source: Box::new(source),
        }
    }

    /// Wraps the error from a failed connection to Serper.
    pub fn connect_failed(source: impl StdError + Send + Sync + 'static) -> Self {
        Self::ConnectFailed {
            source: Box::new(source),
        }
    }

    /// Wraps a keychain error with what the call was doing.
    pub fn keychain(context: &'static str, source: impl StdError + Send + Sync + 'static) -> Self {
        Self::Keychain {
            context,
            source: Box::new(source),
        }
    }

    /// Stable ownserp.* code for this error.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::MissingApiKey { .. } => code::AUTH_MISSING,
            Self::InvalidArgs(_) | Self::InvalidField { .. } => code::BAD_REQUEST,
            Self::Upstream { status, .. } => match status {
                400 | 422 => code::BAD_REQUEST,
                401 | 403 => code::AUTH_FAILED,
                429 => code::RATE_LIMITED,
                _ => code::UPSTREAM_FAILED,
            },
            Self::RateLimited { .. } => code::RATE_LIMITED,
            Self::CreditsExhausted { .. } => code::CREDITS_EXHAUSTED,
            Self::BudgetRefused { .. } => code::BUDGET_REFUSED,
            Self::Network { .. } => code::UPSTREAM_FAILED,
            Self::Config(_) => code::CONFIG_ERROR,
            Self::Keychain { .. } => code::KEYCHAIN_ERROR,
            Self::Ledger(_) => code::LEDGER_FAULT,
            Self::LedgerBusy(_) => code::LEDGER_BUSY,
            Self::Io { .. } => code::INTERNAL_ERROR,
            Self::Json { .. } | Self::Projection(_) => code::INTERNAL_ERROR,
            Self::UnknownTool { .. } => code::TOOL_NOT_FOUND,
            Self::ToolDisabled { .. } => code::TOOL_DISABLED,
            Self::CallerRefused(_) => code::CALLER_REFUSED,
            Self::CallerRateLimited { .. } => code::CALLER_RATE_LIMITED,
            Self::Cancelled => code::CANCELLED,
            Self::DeadlineExceeded => code::DEADLINE_EXCEEDED,
            Self::ConnectFailed { .. } => code::UPSTREAM_FAILED,
            Self::Busy { .. } => code::BUSY,
            Self::Refused { code, .. } => code,
        }
    }

    pub(crate) fn is_unbilled(&self) -> bool {
        match self {
            Self::Upstream { status, .. } => refused_before_processing(*status),
            Self::RateLimited { .. } => true,
            Self::CreditsExhausted { .. } => true,
            Self::ConnectFailed { .. } => true,
            Self::Refused {
                remedy: HEALTH_RETRY_REMEDY,
                ..
            } => true,
            _ => false,
        }
    }

    /// Whether sending the same request again is safe and may succeed.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Upstream { status, .. } => matches!(status, 429 | 500 | 503),
            Self::RateLimited { .. }
            | Self::CallerRateLimited { .. }
            | Self::LedgerBusy(_)
            | Self::Busy { .. }
            | Self::ConnectFailed { .. } => true,
            Self::BudgetRefused { cause, .. } => cause.frees_by_waiting(),
            Self::Refused { code, remedy, .. } => {
                matches!(
                    *code,
                    code::BUSY
                        | code::AUTH_RATE_LIMITED
                        | code::UPDATE_RATE_LIMITED
                        | code::TOKEN_STORE_UNREADABLE
                        | code::RUN_ONCE_IN_FLIGHT
                ) || matches!(
                    *remedy,
                    HEALTH_RETRY_REMEDY | GITHUB_RETRY_REMEDY | LEDGER_RECOVERY_REMEDY
                )
            }
            Self::MissingApiKey { .. }
            | Self::InvalidArgs(_)
            | Self::InvalidField { .. }
            | Self::CreditsExhausted { .. }
            | Self::Network { .. }
            | Self::Config(_)
            | Self::Keychain { .. }
            | Self::Ledger(_)
            | Self::Io { .. }
            | Self::Json { .. }
            | Self::Projection(_)
            | Self::UnknownTool { .. }
            | Self::ToolDisabled { .. }
            | Self::CallerRefused(_)
            | Self::Cancelled
            | Self::DeadlineExceeded => false,
        }
    }

    pub(crate) fn may_be_billed(&self) -> bool {
        matches!(
            self,
            Self::Upstream { .. } | Self::Network { .. } | Self::Cancelled | Self::DeadlineExceeded
        ) && !self.is_unbilled()
    }

    fn may_have_charged(&self) -> bool {
        match self {
            Self::Network { context, .. } => matches!(*context, CALLING_SERPER | READING_SERPER),
            Self::Json { .. } | Self::Projection(_) => true,
            Self::Io { context, .. } => *context == RUNNING_TOOL_CALL,
            _ => self.may_be_billed(),
        }
    }

    pub(crate) fn billed_credits(&self, estimate: u32) -> u32 {
        if self.may_have_charged() { estimate } else { 0 }
    }

    pub(crate) fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::Refused {
                code: code::BUSY, ..
            }
            | Self::LedgerBusy(_) => Some(1),
            Self::Refused {
                code: code::RUN_ONCE_IN_FLIGHT,
                ..
            } => Some(RUN_ONCE_RETRY_SECS),
            Self::Refused {
                code: code::LEDGER_FAULT,
                remedy: LEDGER_RECOVERY_REMEDY,
                ..
            } => Some(LEDGER_RECOVERY_RETRY_SECS),
            Self::BudgetRefused {
                retry_after_secs, ..
            } => *retry_after_secs,
            Self::RateLimited { .. }
            | Self::Upstream { status: 429, .. }
            | Self::Refused {
                code: code::UPDATE_RATE_LIMITED,
                ..
            } => Some(RATE_LIMIT_RETRY_SECS),
            Self::CallerRateLimited {
                retry_after_secs, ..
            }
            | Self::Busy {
                retry_after_secs, ..
            } => Some(*retry_after_secs),
            _ => None,
        }
    }

    /// Step that clears this error.
    pub fn remedy(&self) -> &'static str {
        match self {
            Self::MissingApiKey { cause: None } => {
                "Run `ownserp config set-api-key` as the user that runs ownserp: a running server and a CLI command read the stored key on the next call. Or set SERPER_API_KEY in the server's environment and restart it."
            }
            Self::MissingApiKey { cause: Some(_) } => {
                "The OS keychain could not be read. Start a keyring service and run `ownserp config set-api-key`: a running server and a CLI command read the stored key on the next call. Or set SERPER_API_KEY in the server's environment and restart it."
            }
            Self::InvalidArgs(_) | Self::InvalidField { .. } => {
                "Fix the argument the message describes and call the tool again."
            }
            Self::Upstream { status, .. } => match status {
                400 | 422 => "Fix the request the message names, then try again.",
                401 | 403 => {
                    "Check the API key at https://serper.dev/api-keys and store a valid one with `ownserp config set-api-key`: a running server reads it on the next call, with no restart. A key in SERPER_API_KEY wins over the stored one, and changing it needs a restart."
                }
                429 => {
                    "Wait for the rate window to pass, or check the credit balance on the dashboard."
                }
                500 | 503 => "Retry later; if it repeats, check https://serper.betteruptime.com.",
                status if refused_before_processing(*status) => {
                    "Serper refused the request before processing it, so nothing was billed, and a redirect or a missing endpoint does not clear on retry. Run `ownserp update` to check for a newer release, and check https://serper.betteruptime.com if it persists."
                }
                _ => {
                    "The answer does not prove Serper refused the request before processing it, so the call may already have been billed. `usage` already counts it at its price, and Serper does not say whether it billed it. Call `status`, then send the call again only when its answer is worth paying for twice, and check https://serper.betteruptime.com if it repeats."
                }
            },
            Self::RateLimited { .. } => {
                "Lower the call rate or wait; Serper publishes no retry-after header."
            }
            Self::CreditsExhausted { .. } => {
                "Top up the account at https://serper.dev/dashboard, then call the tool again."
            }
            Self::BudgetRefused { cause, .. } => cause.remedy(),
            Self::Network { context, .. } => match *context {
                CALLING_SERPER | READING_SERPER => LEFT_FOR_SERPER_REMEDY,
                _ => "Check network reachability, then retry.",
            },
            Self::Config(_) => {
                "Fix the setting the message names in the profile or the server's environment; `ownserp doctor` shows each resolved value and where it came from."
            }
            Self::Keychain { .. } => {
                "Use SERPER_API_KEY instead, or start a session bus with a keyring service."
            }
            Self::LedgerBusy(_) => {
                "Another ownserp process or call held the ledger lock for the whole wait. Several servers and commands may share one ledger and each holds the lock only while it reads or writes, so wait and retry. If it stays busy, find the holder with `lsof` on the ledger file (Resource Monitor on Windows)."
            }
            Self::Json { .. } => {
                "ownserp could not encode its own data as JSON, which is a bug in ownserp. The call may already have been billed, so check `usage` before you repeat it, and report the tool, the arguments, and this message."
            }
            Self::Projection(_) => {
                "The answer was read but could not be shaped. Report the tool and the arguments."
            }
            Self::Ledger(_) => {
                "The cost ledger cannot be read or written, so paid calls stop until it can. A caller cannot fix this: tell the operator. The operator runs `ownserp audit verify`, which names the ledger's state and the exact next step; common causes are directory permissions, a full disk, or a file that a newer ownserp build wrote."
            }
            Self::Io { context, .. } => io_remedy(context),
            Self::UnknownTool { .. } => {
                "List the tools this server offers with tools/list over MCP or GET /v1/tools over REST, and use only the names it returns."
            }
            Self::ToolDisabled { .. } => {
                "Use one of the tools that tools/list over MCP or GET /v1/tools over REST shows. When only this one does the job, ask the operator, who changes the named profile key, or the matching serve flag, and restarts the server; from the command line, change the profile key and run the command again."
            }
            Self::CallerRefused(_) => {
                "Call only the tools that tools/list or GET /v1/tools shows for this bearer token. The operator sets each caller's tools in callers.json, in the folder of tokens.json, and the server reads a changed file within a second."
            }
            Self::CallerRateLimited { .. } => {
                "Wait the seconds in retryAfterSecs, then call again. callsPerDay and creditsPerDay count this caller's rows and calls in flight in the shared ledger over the last 24 hours, so they hold across every ownserp process on that ledger and across a restart; callsPerMinute is counted in memory by each server process. The operator raises callsPerMinute, callsPerDay, or creditsPerDay for this caller in callers.json, and the server reads a changed file within a second."
            }
            Self::Cancelled => CANCELLED_REMEDY,
            Self::DeadlineExceeded => {
                "Send a narrower request: fewer pages, a lower num, or a smaller batch. The stopped call may already have been billed: `usage` already counts it at its price, and Serper does not say whether it billed it, so the same call may be paid twice. When every call is too slow, the operator raises request_timeout_secs and restarts the server."
            }
            Self::ConnectFailed { .. } => "Check network reachability, then retry.",
            Self::Busy { remedy, .. } | Self::Refused { remedy, .. } => remedy,
        }
    }

    /// Error body for clients: code, message, remedy, retry and billing facts, and for some errors the causes.
    pub fn to_json(&self) -> Value {
        let message = client_text(&self.to_string(), ERROR_MESSAGE_CHARS);
        let mut body = serde_json::Map::new();
        body.insert("code".to_owned(), json!(self.code()));
        body.insert("message".to_owned(), json!(message));
        body.insert("remedy".to_owned(), json!(self.remedy()));
        body.insert("isRetryable".to_owned(), json!(self.is_retryable()));
        body.insert(MAY_BE_BILLED.to_owned(), json!(self.may_have_charged()));
        if let Some(seconds) = self.retry_after_secs() {
            body.insert("retryAfterSecs".to_owned(), json!(seconds));
        }
        if let Self::Upstream { status, .. } = self {
            body.insert("upstreamStatus".to_owned(), json!(status));
        }
        if let Self::BudgetRefused { cause, .. } = self {
            body.insert("budgetCause".to_owned(), json!(cause.as_str()));
        }
        if let Self::InvalidField { pointer, .. } = self {
            body.insert("pointer".to_owned(), json!(pointer));
        }
        if matches!(
            self,
            Self::Network { .. }
                | Self::ConnectFailed { .. }
                | Self::Io { .. }
                | Self::Keychain { .. }
                | Self::MissingApiKey { cause: Some(_) }
        ) {
            let causes: Vec<String> = self
                .causes()
                .into_iter()
                .take(3)
                .map(|cause| client_text(&cause, text::MESSAGE_CHARS))
                .collect();
            if !causes.is_empty() {
                body.insert("causes".to_owned(), json!(causes));
            }
        }
        Value::Object(body)
    }

    pub(crate) fn causes(&self) -> Vec<String> {
        let mut chain = Vec::new();
        if let Self::MissingApiKey { cause: Some(cause) } = self {
            chain.push(redact_url_queries(&text::sanitize(cause)));
        }
        let mut current: Option<&(dyn StdError + 'static)> = self.source();
        while let Some(error) = current {
            chain.push(redact_url_queries(&text::sanitize(&error.to_string())));
            current = error.source();
        }
        chain
    }
}

const fn refused_before_processing(status: u16) -> bool {
    matches!(
        status,
        300..=399 | 400 | 401 | 403 | 404 | 422 | 429 | 500 | 503
    )
}

fn io_remedy(context: &str) -> &'static str {
    if context.contains("listener") || context.starts_with("binding") {
        "The listen address could not be opened: another program may already use the port, the address may not belong to this host, or a port below 1024 may need privileges. Choose another --bind address or stop the other program, then start the server again."
    } else if context.contains("stdio") {
        "The MCP client closed or broke the stdio session. Reconnect the client to ownserp; nothing on disk needs fixing."
    } else if context.contains("HTTP") {
        "The HTTP server stopped unexpectedly. Check the server log for the cause, then start the server again."
    } else if context.contains("reservation file") {
        "The reservation file calls.reservations.jsonl, which shares held credits between ownserp processes, could not be read or written. Check the ledger directory's permissions and free space. If a folder or a link stands in its way, run `ownserp audit clear-reservations --yes`, which removes it under the ledger lock."
    } else if context.contains("arguments key") {
        "The ledger's arguments key args.key could not be created or read. Check the ledger directory's permissions and free space, and keep args.key owner-only. Remove it only on purpose: the ledger chain goes on, but a new key makes the argument hashes of older rows stop matching new calls."
    } else if context.contains("locking the ledger") {
        "The file system under the ledger directory refused a file lock. Put the ledger on a local disk that supports locks with --ledger-dir or OWNSERP_LEDGER_DIR, then start ownserp again."
    } else if context.contains("ledger") {
        "The ledger file could not be read or written. Check the ledger directory's permissions and free space, then run `ownserp audit verify` for the ledger's state and the next step."
    } else {
        "A file or stream could not be read or written. Check the path, its permissions, and free space, then retry."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_facing_message_keeps_only_the_file_name() {
        let error = Error::Ledger(
            "hash chain broken at sequence 4 in /home/someone/.local/share/ownserp/ledger/calls.jsonl"
                .to_owned(),
        );
        let body = error.to_json();
        let message = body
            .get("message")
            .and_then(Value::as_str)
            .expect("message");
        assert!(!message.contains("/home/"), "{message}");
        assert!(message.contains("calls.jsonl"), "{message}");
    }

    #[test]
    fn a_wrapped_error_keeps_its_cause_off_the_display_line() {
        let error = Error::network(
            "calling Serper",
            std::io::Error::other("connection reset by peer"),
        );
        assert_eq!(error.to_string(), "network failure while calling Serper");
        assert_eq!(error.causes(), vec!["connection reset by peer".to_owned()]);
        assert_eq!(error.code(), "ownserp.upstream_failed");
    }

    #[test]
    fn a_json_error_reports_its_cause_chain() {
        let json = serde_json::from_str::<serde_json::Value>("{").expect_err("invalid json");
        let error = super::json("serializing protocol data")(json);
        assert_eq!(
            error.to_string(),
            "json failure while serializing protocol data"
        );
        assert!(!error.causes().is_empty());
        assert_eq!(error.code(), "ownserp.internal_error");
    }

    #[test]
    fn a_network_error_carries_its_sanitized_cause() {
        let error = Error::network(
            "calling Serper",
            std::io::Error::other("connection reset: https://api.serper.dev/search?q=secret"),
        );
        let body = error.to_json();
        let causes = body
            .get("causes")
            .and_then(Value::as_array)
            .expect("causes");
        let text = causes[0].as_str().expect("cause");
        assert!(text.contains("connection reset"));
        assert!(!body.to_string().contains("secret"));
    }

    #[test]
    fn a_file_and_a_keychain_error_name_their_cleaned_cause() {
        let source = || std::io::Error::other("no space left for /home/someone/ledger/calls.jsonl");
        for error in [
            super::io("writing the ledger")(source()),
            Error::keychain("using the OS keychain", source()),
        ] {
            let body = error.to_json();
            let cause = body["causes"][0].as_str().expect("cause");
            assert!(cause.starts_with("no space left"), "{cause}");
            assert!(cause.contains("calls.jsonl"), "{cause}");
            assert!(!body.to_string().contains("/home/"), "{body}");
        }
        assert!(Error::Cancelled.to_json().get("causes").is_none());
    }

    fn every_variant() -> Vec<(Error, bool)> {
        let json = serde_json::from_str::<Value>("{").expect_err("invalid json");
        let upstream = |status| Error::Upstream {
            status,
            message: String::new(),
        };
        let refused = |code| Error::Refused {
            code,
            message: "refused".to_owned(),
            remedy: "wait",
        };
        vec![
            (Error::MissingApiKey { cause: None }, false),
            (Error::InvalidArgs("num".to_owned()), false),
            (upstream(200), false),
            (upstream(302), false),
            (upstream(400), false),
            (upstream(401), false),
            (upstream(422), false),
            (upstream(429), true),
            (upstream(408), false),
            (upstream(500), true),
            (upstream(501), false),
            (upstream(502), false),
            (upstream(503), true),
            (upstream(504), false),
            (
                Error::RateLimited {
                    message: String::new(),
                },
                true,
            ),
            (
                Error::CreditsExhausted {
                    message: String::new(),
                },
                false,
            ),
            (
                Error::budget(crate::error::BudgetCause::Spent, "10 credits"),
                false,
            ),
            (
                Error::network("calling Serper", std::io::Error::other("timed out")),
                false,
            ),
            (Error::Config("bad".to_owned()), false),
            (
                Error::keychain("reading", std::io::Error::other("denied")),
                false,
            ),
            (Error::Ledger("broken".to_owned()), false),
            (super::ledger_recovering("a row waits in the queue"), true),
            (Error::LedgerBusy("held".to_owned()), true),
            (
                Error::Io {
                    context: "writing",
                    source: std::io::Error::other("full"),
                },
                false,
            ),
            (super::json("serializing protocol data")(json), false),
            (Error::Projection("shape".to_owned()), false),
            (
                Error::UnknownTool {
                    name: "nope".to_owned(),
                },
                false,
            ),
            (
                Error::ToolDisabled {
                    name: "batch".to_owned(),
                    switch: "enable_batch",
                },
                false,
            ),
            (Error::CallerRefused("news".to_owned()), false),
            (
                Error::CallerRateLimited {
                    message: "spent".to_owned(),
                    retry_after_secs: 30,
                },
                true,
            ),
            (Error::Cancelled, false),
            (Error::DeadlineExceeded, false),
            (
                Error::connect_failed(std::io::Error::other("refused")),
                true,
            ),
            (refused("ownserp.busy"), true),
            (refused("ownserp.auth_rate_limited"), true),
            (refused("ownserp.update_rate_limited"), true),
            (refused("ownserp.token_store_unreadable"), true),
            (refused("ownserp.unauthorized"), false),
            (refused("ownserp.origin_refused"), false),
        ]
    }

    #[test]
    fn every_variant_says_whether_a_blind_retry_is_safe() {
        for (error, retryable) in every_variant() {
            assert_eq!(error.is_retryable(), retryable, "{error:?}");
            let body = error.to_json();
            assert_eq!(
                body.get("isRetryable").and_then(Value::as_bool),
                Some(retryable),
                "{error:?}"
            );
            assert!(body.get("code").is_some() && body.get("remedy").is_some());
        }
    }

    #[test]
    fn a_call_that_may_have_been_billed_is_never_retryable() {
        let timeout = Error::network("calling Serper", std::io::Error::other("timed out"));
        for error in [timeout, Error::DeadlineExceeded, Error::Cancelled] {
            assert!(!error.is_unbilled());
            assert!(!error.is_retryable(), "{error:?}");
        }
    }

    #[test]
    fn a_failure_after_the_request_left_for_serper_warns_about_billing() {
        let failed = |context| Error::network(context, std::io::Error::other("reset"));
        for context in [CALLING_SERPER, READING_SERPER] {
            assert_eq!(
                failed(context).remedy(),
                LEFT_FOR_SERPER_REMEDY,
                "{context}"
            );
            assert_eq!(failed(context).code(), "ownserp.upstream_failed");
        }
        for context in [
            "building the HTTP client",
            "building the update client",
            "asking GitHub for the latest release",
            "reading the GitHub release",
        ] {
            assert_eq!(
                failed(context).remedy(),
                "Check network reachability, then retry.",
                "{context}"
            );
        }
        assert!(LEFT_FOR_SERPER_REMEDY.contains("may already have been billed"));
        assert!(LEFT_FOR_SERPER_REMEDY.contains("does not say whether it billed it"));
        assert_eq!(Error::Cancelled.remedy(), CANCELLED_REMEDY);
        assert_eq!(
            Error::connect_failed(std::io::Error::other("refused")).remedy(),
            "Check network reachability, then retry."
        );
    }

    #[test]
    fn only_a_refusal_or_rate_limit_with_a_known_wait_carries_retry_after() {
        let busy = Error::Refused {
            code: "ownserp.busy",
            message: "busy".to_owned(),
            remedy: "Retry after one second.",
        };
        assert_eq!(
            busy.to_json().get("retryAfterSecs").and_then(Value::as_u64),
            Some(1)
        );
        for limited in [
            Error::RateLimited {
                message: String::new(),
            },
            Error::Upstream {
                status: 429,
                message: String::new(),
            },
        ] {
            assert_eq!(
                limited
                    .to_json()
                    .get("retryAfterSecs")
                    .and_then(Value::as_u64),
                Some(RATE_LIMIT_RETRY_SECS),
                "{limited:?}"
            );
        }
        let gateway = Error::Upstream {
            status: 502,
            message: String::new(),
        };
        assert!(gateway.to_json().get("retryAfterSecs").is_none());
        let locked = Error::Refused {
            code: "ownserp.auth_rate_limited",
            message: "locked".to_owned(),
            remedy: "Wait.",
        };
        assert!(
            locked.to_json().get("retryAfterSecs").is_none(),
            "only the server knows the seconds left on a lock"
        );
    }

    #[test]
    fn an_upstream_error_body_names_the_upstream_status() {
        let gateway = Error::Upstream {
            status: 502,
            message: "bad gateway".to_owned(),
        };
        assert_eq!(
            gateway
                .to_json()
                .get("upstreamStatus")
                .and_then(Value::as_u64),
            Some(502)
        );
        let limited = Error::RateLimited {
            message: String::new(),
        };
        assert!(limited.to_json().get("upstreamStatus").is_none());
    }

    #[test]
    fn a_budget_refused_error_carries_a_code_and_a_remedy() {
        let error = Error::budget(crate::error::BudgetCause::Spent, "10 credits");
        let body = error.to_json();
        assert_eq!(
            body.get("code").and_then(Value::as_str),
            Some("ownserp.budget_refused")
        );
        assert!(body.get("remedy").and_then(Value::as_str).is_some());
    }

    #[test]
    fn a_busy_ledger_and_a_bad_request_carry_their_own_advice() {
        let busy = Error::LedgerBusy("held".to_owned());
        assert_eq!(busy.code(), "ownserp.ledger_busy");
        assert!(busy.remedy().contains("Another ownserp process"));

        let bad_request = Error::Upstream {
            status: 400,
            message: String::new(),
        };
        assert_eq!(bad_request.code(), "ownserp.bad_request");
        let unprocessable = Error::Upstream {
            status: 422,
            message: String::new(),
        };
        assert_eq!(unprocessable.code(), "ownserp.bad_request");

        let disk_remedy = Error::Ledger("broken".to_owned()).remedy();
        let json = serde_json::from_str::<serde_json::Value>("{").expect_err("invalid json");
        assert_ne!(
            super::json("serializing protocol data")(json).remedy(),
            disk_remedy
        );
        assert_ne!(Error::Projection("shape".to_owned()).remedy(), disk_remedy);
    }

    #[test]
    fn a_rejected_redirected_or_rate_limited_error_is_unbilled() {
        for status in [301, 302, 400, 401, 403, 404, 422, 429] {
            let error = Error::Upstream {
                status,
                message: String::new(),
            };
            assert!(
                error.is_unbilled(),
                "status {status} must count as unbilled"
            );
        }
        let limited = Error::RateLimited {
            message: String::new(),
        };
        assert!(limited.is_unbilled(), "a rate limit must count as unbilled");
    }

    #[test]
    fn a_server_error_that_refuses_the_request_is_unbilled_and_retryable() {
        for status in [500, 503] {
            let error = Error::Upstream {
                status,
                message: String::new(),
            };
            assert!(
                error.is_unbilled(),
                "status {status} must count as unbilled"
            );
            assert!(error.is_retryable(), "status {status} must be retryable");
            assert!(
                !error.remedy().contains("may already have been billed"),
                "status {status}"
            );
        }
    }

    #[test]
    fn only_a_failure_after_the_request_left_counts_its_estimate() {
        let billed = [
            Error::Upstream {
                status: 502,
                message: String::new(),
            },
            Error::network(CALLING_SERPER, std::io::Error::other("reset")),
            Error::Cancelled,
            Error::DeadlineExceeded,
        ];
        for error in billed {
            assert!(error.may_be_billed(), "{error:?}");
            assert_eq!(error.billed_credits(10), 10, "{error:?}");
        }
        let unbilled = [
            Error::Upstream {
                status: 503,
                message: String::new(),
            },
            Error::RateLimited {
                message: String::new(),
            },
            Error::connect_failed(std::io::Error::other("refused")),
            Error::budget(crate::error::BudgetCause::Spent, "10 credits"),
            Error::InvalidArgs("q".to_owned()),
        ];
        for error in unbilled {
            assert!(!error.may_be_billed(), "{error:?}");
            assert_eq!(error.billed_credits(10), 0, "{error:?}");
        }
    }

    #[test]
    fn an_error_body_says_whether_the_call_may_be_billed() {
        let shown = |error: &Error| error.to_json()[MAY_BE_BILLED].as_bool();
        let refused = Error::connect_failed(std::io::Error::other("refused"));
        let lost = Error::network(CALLING_SERPER, std::io::Error::other("reset"));
        assert_eq!(refused.code(), lost.code());
        assert_eq!(shown(&refused), Some(false));
        assert_eq!(shown(&lost), Some(true));
        let json = serde_json::from_str::<Value>("{").expect_err("invalid json");
        for error in [
            Error::Projection("shape".to_owned()),
            super::json("shaping a result")(json),
            io_error(RUNNING_TOOL_CALL),
            Error::DeadlineExceeded,
        ] {
            assert_eq!(shown(&error), Some(true), "{error:?}");
        }
        for error in [
            Error::network(
                "asking GitHub for the latest release",
                std::io::Error::other("reset"),
            ),
            io_error("binding the HTTP listener"),
            Error::InvalidArgs("q".to_owned()),
            Error::Upstream {
                status: 500,
                message: String::new(),
            },
        ] {
            assert_eq!(shown(&error), Some(false), "{error:?}");
        }
    }

    #[test]
    fn a_gateway_failure_or_request_timeout_may_have_been_billed() {
        for status in [408, 501, 502, 504, 505, 511, 599] {
            let error = Error::Upstream {
                status,
                message: String::new(),
            };
            assert!(
                !error.is_unbilled(),
                "status {status} may follow a billed request"
            );
            assert!(
                !error.is_retryable(),
                "status {status} must not invite a blind retry"
            );
            assert!(
                error.remedy().contains("may already have been billed"),
                "status {status}: {}",
                error.remedy()
            );
            assert_eq!(error.code(), "ownserp.upstream_failed", "status {status}");
        }
    }

    #[test]
    fn an_unknown_client_error_status_may_have_been_billed() {
        for status in [402, 405, 409, 410, 413, 418, 451, 499] {
            let error = Error::Upstream {
                status,
                message: String::new(),
            };
            assert!(
                !error.is_unbilled(),
                "status {status} does not prove a refusal"
            );
            assert!(!error.is_retryable(), "status {status}");
        }
    }

    #[test]
    fn no_upstream_status_is_both_possibly_billed_and_retryable() {
        for status in 100..=999 {
            let error = Error::Upstream {
                status,
                message: String::new(),
            };
            assert!(
                error.is_unbilled() || !error.is_retryable(),
                "status {status} is possibly billed yet retryable"
            );
        }
    }

    #[test]
    fn a_timeout_cancel_or_bad_body_stays_billed() {
        let network = Error::network("calling Serper", std::io::Error::other("timed out"));
        assert!(!network.is_unbilled(), "a timeout may have been billed");
        assert!(
            !Error::Cancelled.is_unbilled(),
            "a cancel may have been billed"
        );
        let answered_with_a_bad_body = Error::Upstream {
            status: 200,
            message: String::new(),
        };
        assert!(
            !answered_with_a_bad_body.is_unbilled(),
            "a 2xx body that will not parse was still billed"
        );
        let json = serde_json::from_str::<serde_json::Value>("{").expect_err("invalid json");
        assert!(
            !super::json("serializing protocol data")(json).is_unbilled(),
            "a bad body may have been billed"
        );
        assert!(
            !Error::Projection("shape".to_owned()).is_unbilled(),
            "a projection failure follows a good response"
        );
    }

    fn io_error(context: &'static str) -> Error {
        Error::Io {
            context,
            source: std::io::Error::other("failed"),
        }
    }

    #[test]
    fn every_io_context_gets_the_remedy_for_its_cause() {
        let away_from_the_ledger = [
            "binding the HTTP listener",
            "serving HTTP",
            "waiting for the HTTP server task",
            "starting the stdio session",
            "running the stdio session",
            "waiting for the stdio session",
            "running a tool call",
            "probing",
            "file access",
        ];
        for context in away_from_the_ledger {
            let remedy = io_error(context).remedy();
            assert!(!remedy.contains("ledger"), "{context}: {remedy}");
            assert!(!remedy.is_empty(), "{context}");
        }
        assert!(
            io_error("binding the HTTP listener")
                .remedy()
                .contains("--bind")
        );
        assert!(
            io_error("running the stdio session")
                .remedy()
                .contains("stdio")
        );
        assert!(io_error("serving HTTP").remedy().contains("HTTP server"));
        let on_the_ledger = [
            "opening the ledger",
            "reading the ledger",
            "reading the ledger's metadata",
            "writing and syncing the ledger",
            "trimming the ledger's partial final line",
            "repairing the ledger's final row",
            "archiving the ledger",
            "creating the ledger directory",
            "listing the ledger directory",
        ];
        for context in on_the_ledger {
            let remedy = io_error(context).remedy();
            assert!(remedy.contains("ledger"), "{context}: {remedy}");
            assert!(!remedy.contains("--archive-damaged"), "{context}: {remedy}");
        }
        let lock = io_error("locking the ledger").remedy();
        assert!(lock.contains("local disk"), "{lock}");
    }

    #[test]
    fn a_budget_refusal_names_rotation_and_the_per_chain_count() {
        let remedy = Error::budget(crate::error::BudgetCause::Spent, "10 credits").remedy();
        assert!(remedy.contains("ownserp audit rotate"), "{remedy}");
        assert!(remedy.contains("ledger chain"), "{remedy}");
        assert!(remedy.contains("operator"), "{remedy}");
    }

    #[test]
    fn a_budget_refusal_remedy_follows_its_cause() {
        for cause in BudgetCause::ALL {
            let error = budget_refused(cause, "6 more");
            assert_eq!(error.code(), "ownserp.budget_refused");
            assert_eq!(error.remedy(), cause.remedy(), "{cause:?}");
            assert!(error.to_string().contains("6 more"), "{error}");
        }
        let ceiling = budget_refused(BudgetCause::Ceiling, "x").remedy();
        assert!(ceiling.contains("10 credits") && ceiling.contains("usually costs 2"));
        let spent = budget_refused(BudgetCause::Spent, "x").remedy();
        assert!(spent.contains("raises session_budget_credits"), "{spent}");
        assert!(
            spent.contains("starts the whole count again at zero"),
            "{spent}"
        );
        assert!(
            spent.contains("Abandoned rows")
                && spent.contains("only `ownserp audit rotate` clears them"),
            "{spent}"
        );
        let elsewhere = budget_refused(BudgetCause::HeldElsewhere, "x").remedy();
        assert!(elsewhere.contains("Wait the seconds"), "{elsewhere}");
        assert!(!elsewhere.contains("audit rotate"), "{elsewhere}");
        for remedy in [ceiling, spent, elsewhere] {
            if remedy.contains("ownserp audit") || remedy.contains("raise") {
                assert!(remedy.contains("operator"), "{remedy}");
            }
        }
    }

    #[test]
    fn only_held_credits_are_worth_waiting_for() {
        for cause in BudgetCause::ALL {
            let error = budget_refused(cause, "x");
            let body = error.to_json();
            assert_eq!(body["budgetCause"], cause.as_str());
            assert_eq!(error.budget_cause(), Some(cause));
            assert_eq!(error.is_retryable(), cause.frees_by_waiting(), "{cause:?}");
            assert_eq!(
                error.retry_after_secs().is_some(),
                cause.frees_by_waiting(),
                "{cause:?}"
            );
        }
        assert_eq!(
            budget_refused(BudgetCause::HeldElsewhere, "x").retry_after_secs(),
            Some(5),
            "a claim renewed every 60 seconds can free at any moment"
        );
        assert_eq!(
            budget_refused(BudgetCause::HeldHere, "x").retry_after_secs(),
            Some(5)
        );
        let above = budget_refused(BudgetCause::AboveBudget, "x").remedy();
        assert!(above.contains("can never run under this budget"), "{above}");
        assert_eq!(
            Error::LedgerBusy("x".to_owned()).code(),
            "ownserp.ledger_busy"
        );
        assert_eq!(
            Error::LedgerBusy("x".to_owned()).retry_after_secs(),
            Some(1)
        );
        let field = Error::InvalidField {
            message: "num must be at most 100".to_owned(),
            pointer: "/num".to_owned(),
        };
        assert_eq!(field.code(), "ownserp.bad_request");
        assert_eq!(field.to_json()["pointer"], "/num");
        assert!(
            Error::InvalidArgs("x".to_owned())
                .to_json()
                .get("pointer")
                .is_none()
        );
    }

    #[test]
    fn the_reservation_remedy_offers_the_clear_command_and_no_rotate() {
        let remedy = io_remedy("reading the reservation file");
        assert!(
            remedy.contains("ownserp audit clear-reservations"),
            "{remedy}"
        );
        assert!(!remedy.contains("audit rotate"), "{remedy}");
        let key = io_remedy("reading the ledger's arguments key");
        assert!(!key.contains("starts a new ledger chain"), "{key}");
    }

    #[test]
    fn a_rejected_or_missing_key_says_that_a_running_server_reads_a_stored_one() {
        let rejected = |status| Error::Upstream {
            status,
            message: String::new(),
        };
        for error in [
            rejected(401),
            rejected(403),
            Error::MissingApiKey { cause: None },
        ] {
            let remedy = error.remedy();
            assert!(remedy.contains("ownserp config set-api-key"), "{remedy}");
            assert!(remedy.contains("on the next call"), "{remedy}");
        }
    }

    #[test]
    fn a_remedy_leads_with_a_step_the_caller_can_take() {
        let remedies = [
            budget_refused(BudgetCause::Ceiling, "x").remedy(),
            budget_refused(BudgetCause::Spent, "x").remedy(),
            budget_refused(BudgetCause::AboveBudget, "x").remedy(),
            Error::DeadlineExceeded.remedy(),
            Error::ToolDisabled {
                name: "batch".to_owned(),
                switch: "enable_batch",
            }
            .remedy(),
        ];
        for remedy in remedies {
            let first = remedy.split_whitespace().next().unwrap_or_default();
            assert!(
                ["Lower", "Send", "Pick", "Use"].contains(&first),
                "{remedy}"
            );
            assert!(remedy.contains("operator"), "{remedy}");
        }
    }

    #[test]
    fn a_busy_ledger_says_others_may_share_it_and_how_to_find_the_holder() {
        let remedy = Error::LedgerBusy("held".to_owned()).remedy();
        assert!(remedy.contains("share one ledger"), "{remedy}");
        assert!(remedy.contains("lsof"), "{remedy}");
        assert!(!remedy.contains("older copy"), "{remedy}");
    }

    #[test]
    fn a_ledger_fault_points_at_verify_instead_of_a_blind_archive() {
        let remedy = Error::Ledger("broken".to_owned()).remedy();
        assert!(remedy.contains("ownserp audit verify"), "{remedy}");
        assert!(!remedy.contains("--archive-damaged"), "{remedy}");
    }

    #[test]
    fn a_ledger_fault_that_heals_by_itself_is_retried_after_the_recovery_interval() {
        let healing = ledger_recovering("a row waits in the queue");
        assert_eq!(healing.code(), "ownserp.ledger_fault");
        assert!(healing.is_retryable());
        assert_eq!(
            healing.retry_after_secs(),
            Some(crate::ledger::RECOVERY_INTERVAL.as_secs())
        );
        assert_eq!(healing.to_string(), "ledger: a row waits in the queue");
        let body = healing.to_json();
        assert_eq!(body["isRetryable"], true, "{body}");
        assert_eq!(
            body["retryAfterSecs"].as_u64(),
            Some(crate::ledger::RECOVERY_INTERVAL.as_secs()),
            "{body}"
        );
        assert!(
            body["remedy"]
                .as_str()
                .is_some_and(|remedy| remedy.contains("retryAfterSecs")),
            "{body}"
        );
        let operator = Error::Ledger("hash chain broken at sequence 3".to_owned());
        assert_eq!(operator.code(), "ownserp.ledger_fault");
        assert!(!operator.is_retryable());
        assert_eq!(operator.retry_after_secs(), None);
        assert!(operator.to_json().get("retryAfterSecs").is_none());
    }

    #[test]
    fn a_client_facing_message_drops_a_windows_path() {
        let error =
            Error::Ledger(r"cannot inspect C:\Users\someone\ownserp\calls.jsonl".to_owned());
        let body = error.to_json();
        let message = body
            .get("message")
            .and_then(Value::as_str)
            .expect("message");
        assert!(!message.contains("someone"), "{message}");
        assert!(message.contains("calls.jsonl"), "{message}");
    }

    #[test]
    fn a_hidden_character_inside_a_url_cannot_shield_its_query() {
        let error = Error::Ledger(
            "fetch failed at https:/\u{200b}/api.serper.dev/search?q=private-term".to_owned(),
        );
        let body = error.to_json().to_string();
        assert!(!body.contains("private-term"), "{body}");
        let cause = Error::network(
            "calling Serper",
            std::io::Error::other("reset at https:\u{2060}//api.serper.dev/search?q=private-term"),
        );
        assert!(!cause.causes().concat().contains("private-term"));
        assert!(!cause.to_json().to_string().contains("private-term"));
    }

    #[test]
    fn a_connect_failure_keeps_its_cause_off_the_display_line() {
        let error = Error::connect_failed(std::io::Error::other(
            "dns error: failed to lookup address for /home/someone/hosts",
        ));
        assert_eq!(error.to_string(), "could not reach Serper");
        assert_eq!(error.code(), "ownserp.upstream_failed");
        assert!(error.is_retryable());
        assert_eq!(error.causes().len(), 1);
        let body = error.to_json();
        let causes = body
            .get("causes")
            .and_then(Value::as_array)
            .expect("causes");
        let cause = causes[0].as_str().expect("cause");
        assert!(cause.contains("dns error"), "{cause}");
        assert!(!cause.contains("someone"), "{cause}");
    }

    fn io_contexts(source: &str) -> Vec<&str> {
        source
            .match_indices("io(\"")
            .filter_map(|(index, opener)| {
                let rest = source.get(index + opener.len()..)?;
                rest.get(..rest.find('"')?)
            })
            .collect()
    }

    #[test]
    fn every_ledger_file_io_context_gets_a_specific_remedy() {
        let generic = io_remedy("file access");
        let sources = [
            include_str!("ledger/reservations.rs"),
            include_str!("ledger/file.rs"),
            include_str!("hash_key.rs"),
        ];
        let mut contexts: Vec<&str> = sources.into_iter().flat_map(io_contexts).collect();
        contexts.sort_unstable();
        contexts.dedup();
        assert!(contexts.len() >= 8, "{contexts:?}");
        for context in contexts {
            let remedy = io_remedy(context);
            assert_ne!(remedy, generic, "{context}");
            if context.contains("reservation file") {
                assert!(remedy.contains("calls.reservations.jsonl"), "{context}");
            } else if context.contains("arguments key") {
                assert!(remedy.contains("args.key"), "{context}");
            } else {
                assert!(remedy.contains("ledger"), "{context}");
            }
        }
    }

    #[test]
    fn a_remedy_never_invites_a_retry_that_cannot_succeed() {
        for status in [
            301, 302, 304, 307, 308, 404, 400, 401, 403, 422, 408, 502, 504,
        ] {
            let error = Error::Upstream {
                status,
                message: String::new(),
            };
            assert!(!error.is_retryable(), "{status}");
            assert!(!error.remedy().starts_with("Retry"), "{status}");
        }
        for status in [500, 503] {
            let error = Error::Upstream {
                status,
                message: String::new(),
            };
            assert!(error.is_retryable(), "{status}");
            assert!(error.remedy().starts_with("Retry"), "{status}");
        }
        let json = serde_json::from_str::<serde_json::Value>("{").expect_err("invalid json");
        let remedy = super::json("shaping a result")(json).remedy();
        assert!(!remedy.contains("betteruptime"), "{remedy}");
        assert!(remedy.contains("usage"), "{remedy}");
    }

    #[test]
    fn a_caller_window_refusal_names_its_wait_and_a_tool_refusal_names_none() {
        let limited = Error::CallerRateLimited {
            message: "the caller ci used all 2 calls per minute".to_owned(),
            retry_after_secs: 42,
        };
        let body = limited.to_json();
        assert_eq!(body["code"], "ownserp.caller_rate_limited");
        assert_eq!(body["retryAfterSecs"], 42);
        assert_eq!(body["isRetryable"], true);
        assert!(
            limited.remedy().contains("in memory"),
            "{}",
            limited.remedy()
        );
        let refused = Error::CallerRefused("the caller ci may not call news".to_owned());
        let body = refused.to_json();
        assert_eq!(body["code"], "ownserp.caller_refused");
        assert!(body.get("retryAfterSecs").is_none(), "{body}");
        assert_eq!(body["isRetryable"], false);
    }

    #[test]
    fn the_public_code_registry_holds_every_code_once() {
        assert_eq!(ERROR_CODES.len(), 29);
        let unique: std::collections::BTreeSet<&str> = ERROR_CODES.iter().copied().collect();
        assert_eq!(unique.len(), ERROR_CODES.len());
        assert!(ERROR_CODES.iter().all(|code| code.starts_with("ownserp.")));
    }
}
