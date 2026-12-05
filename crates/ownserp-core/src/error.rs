use std::error::Error as StdError;

use serde_json::{Value, json};

use crate::text;

const ERROR_MESSAGE_CHARS: usize = 500;
const RATE_LIMIT_RETRY_SECS: u64 = 60;
const RUN_ONCE_RETRY_SECS: u64 = 2;
pub(crate) const CALLING_SERPER: &str = "calling Serper";
pub(crate) const READING_SERPER: &str = "reading the Serper response";
pub(crate) const HEALTH_RETRY_REMEDY: &str = "The health route is free, so nothing was billed. Wait, call `status` again, and check https://serper.betteruptime.com if it repeats.";
pub(crate) const GITHUB_RETRY_REMEDY: &str = "The lookup is free and nothing was changed. Wait a minute and run the command again, and check https://www.githubstatus.com if it repeats.";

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

const HELD_HERE_RETRY_SECS: u64 = 5;
const HELD_ELSEWHERE_RETRY_CAP_SECS: u64 = 600;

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
                "The call's reserved price is above per_call_credit_ceiling, so nothing was sent. The ceiling is compared with the reservation, which is the worst price: a scrape reserves 10 credits although it usually costs 2. The caller can lower num, split the batch, or pick a cheaper tool. Only the operator can raise per_call_credit_ceiling in the profile or the server's environment and restart the server; a caller that cannot change the settings tells the operator."
            }
            Self::Spent => {
                "The credits recorded in the current ledger chain use up session_budget_credits, and waiting does not free them. The caller cannot act on this beyond a cheaper call: tell the operator. The operator raises session_budget_credits in the profile or the server's environment and restarts the server. Abandoned rows, written for calls whose process stopped before they finished, count like any other row: only `ownserp audit rotate` clears them, and it archives the chain and starts the whole count again at zero, so the operator runs it only when a fresh budget is intended."
            }
            Self::AboveBudget => {
                "This call alone reserves more credits than session_budget_credits allows in total, so it can never run under this budget, whatever was spent. Pick a cheaper call: a lower num, a smaller batch, or research with maxPages 0. Only the operator can raise session_budget_credits in the profile or the server's environment and restart the server; a caller that cannot change the settings tells the operator."
            }
            Self::HeldHere => {
                "Calls still in flight in this process hold the rest of the budget. Wait the seconds in retryAfterSecs for them to finish, then call again; a held credit is freed or recorded when its call ends."
            }
            Self::HeldElsewhere => {
                "Another ownserp process on the same ledger holds the rest of the budget for its calls in flight. Wait the seconds the message names and call again: the credits come back when those calls end, or when the claim expires if that process died. Only the operator can stop the other process or give each server its own ledger directory."
            }
        }
    }
}

pub(crate) fn budget_refused(
    cause: BudgetCause,
    detail: &str,
    held_for_secs: Option<u64>,
) -> Error {
    let retry_after_secs = match cause {
        BudgetCause::HeldHere => Some(HELD_HERE_RETRY_SECS),
        BudgetCause::HeldElsewhere => Some(
            held_for_secs
                .unwrap_or(HELD_HERE_RETRY_SECS)
                .clamp(1, HELD_ELSEWHERE_RETRY_CAP_SECS),
        ),
        _ => None,
    };
    Error::BudgetRefused {
        cause,
        message: format!("{}{detail}", cause.lead()),
        retry_after_secs,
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
    #[error("tool {name} is disabled until {switch} is set")]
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

impl Error {
    /// A budget refusal for `cause` with `detail` as its message.
    pub fn budget(cause: BudgetCause, detail: &str) -> Self {
        budget_refused(cause, detail, None)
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
                ) || matches!(*remedy, HEALTH_RETRY_REMEDY | GITHUB_RETRY_REMEDY)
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

    pub(crate) fn billed_credits(&self, estimate: u32) -> u32 {
        if self.may_be_billed() { estimate } else { 0 }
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
                "Set SERPER_API_KEY in the server's environment, or run `ownserp config set-api-key`, then restart the server; a CLI command reads the key on its next run."
            }
            Self::MissingApiKey { cause: Some(_) } => {
                "The OS keychain could not be read. Set SERPER_API_KEY in the server's environment, or start a keyring service and run `ownserp config set-api-key`, then restart the server; a CLI command reads the key on its next run."
            }
            Self::InvalidArgs(_) | Self::InvalidField { .. } => {
                "Fix the argument the message describes and call the tool again."
            }
            Self::Upstream { status, .. } => match status {
                400 | 422 => "Fix the request the message names, then try again.",
                401 | 403 => {
                    "Check the API key at https://serper.dev/api-keys and set a valid one. The server reads the key when it starts, so restart it after changing the key."
                }
                429 => {
                    "Wait for the rate window to pass, or check the credit balance on the dashboard."
                }
                500 | 503 => "Retry later; if it repeats, check https://serper.betteruptime.com.",
                status if refused_before_processing(*status) => {
                    "Serper refused the request before processing it, so nothing was billed, and a redirect or a missing endpoint does not clear on retry. Run `ownserp update` to check for a newer release, and check https://serper.betteruptime.com if it persists."
                }
                _ => {
                    "The answer does not prove Serper refused the request before processing it, so the call may already have been billed and counts against the budget. Do not repeat it unchanged: call `usage` first, then retry later, and check https://serper.betteruptime.com if it repeats."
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
                CALLING_SERPER | READING_SERPER => {
                    "The request had already left for Serper, so the call may already have been billed. Do not repeat it unchanged: call `usage` first, then check network reachability and retry."
                }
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
                "The cost ledger cannot be read or written, so paid calls stop until it can. A caller cannot fix this: tell the operator. The operator runs `ownserp audit verify`, which names the ledger's state and the exact next step; common causes are directory permissions, a full disk, or a damaged hash chain."
            }
            Self::Io { context, .. } => io_remedy(context),
            Self::UnknownTool { .. } => {
                "List the tools this server offers with tools/list over MCP or GET /v1/tools over REST, and use only the names it returns."
            }
            Self::ToolDisabled { .. } => {
                "The server operator turns this tool on by setting the named profile key or environment variable and restarting the server; from the command line, set it and run the command again."
            }
            Self::CallerRefused(_) => {
                "Call only the tools that tools/list or GET /v1/tools shows for this bearer token. The operator sets each caller's tools in callers.json, in the folder of tokens.json, and the server reads a changed file within a second."
            }
            Self::CallerRateLimited { .. } => {
                "Wait the seconds in retryAfterSecs, then call again. This server process counts the windows in memory: they start again when it restarts and are not shared with other ownserp processes. The operator raises callsPerMinute, callsPerDay, or creditsPerDay for this caller in callers.json, and the server reads a changed file within a second."
            }
            Self::Cancelled => {
                "The call may already have been billed. Check `usage` first, and call the tool again only if the work is still needed."
            }
            Self::DeadlineExceeded => {
                "The call may already have been billed, so do not repeat it unchanged. Check `usage` first, then retry with a narrower request, or raise request_timeout_secs and restart the server or run the command again."
            }
            Self::ConnectFailed { .. } => "Check network reachability, then retry.",
            Self::Busy { remedy, .. } | Self::Refused { remedy, .. } => remedy,
        }
    }

    /// Error body for clients: code, message, remedy, retry hints, and for some errors the causes.
    pub fn to_json(&self) -> Value {
        let message = client_text(&self.to_string(), ERROR_MESSAGE_CHARS);
        let mut body = serde_json::Map::new();
        body.insert("code".to_owned(), json!(self.code()));
        body.insert("message".to_owned(), json!(message));
        body.insert("remedy".to_owned(), json!(self.remedy()));
        body.insert("isRetryable".to_owned(), json!(self.is_retryable()));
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

// Reads an error body back, for a caller that sees only the JSON a tool call returned.
pub(crate) fn body_may_be_billed(body: &Value) -> bool {
    let status = body
        .get("upstreamStatus")
        .and_then(Value::as_u64)
        .and_then(|status| u16::try_from(status).ok());
    match body.get("code").and_then(Value::as_str) {
        Some(code::CANCELLED | code::DEADLINE_EXCEEDED) => true,
        Some(code::UPSTREAM_FAILED) => status.map_or_else(
            || body.get("isRetryable").and_then(Value::as_bool) == Some(false),
            |status| !refused_before_processing(status),
        ),
        _ => false,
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
        "The reservation file calls.reservations.jsonl, which shares held credits between ownserp processes, could not be read or written. Check the ledger directory's permissions and free space. If the file is damaged, run `ownserp audit clear-reservations --yes`, which deletes it under the ledger lock, or stop the other ownserp processes on that ledger and delete calls.reservations.jsonl by hand."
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

fn client_text(raw: &str, max_chars: usize) -> String {
    let visible = redact_url_queries(&text::sanitize(raw));
    text::clean(&redact_paths(&visible), max_chars)
}

const PATH_OPENERS: [char; 12] = ['"', '\'', '`', '(', '[', '{', '<', '=', ':', ',', ';', '|'];

fn redact_paths(text: &str) -> String {
    let mut redacted = String::with_capacity(text.len());
    let mut position = 0usize;
    let mut previous: Option<char> = None;
    while let Some(rest) = text.get(position..) {
        let Some(character) = rest.chars().next() else {
            break;
        };
        if at_path_boundary(previous, rest)
            && looks_like_path(rest)
            && let Some(directory) = directory_prefix_len(rest)
        {
            previous = rest
                .get(..directory)
                .and_then(|prefix| prefix.chars().next_back());
            position = position.saturating_add(directory);
            continue;
        }
        redacted.push(character);
        previous = Some(character);
        position = position.saturating_add(character.len_utf8());
    }
    redacted
}

fn at_path_boundary(previous: Option<char>, rest: &str) -> bool {
    previous.is_none_or(|before| {
        before.is_whitespace()
            || (PATH_OPENERS.contains(&before) && !(before == ':' && rest.starts_with("//")))
    })
}

fn directory_prefix_len(path: &str) -> Option<usize> {
    let run = path.get(..path_run_end(path))?;
    run.rfind(is_separator).map(|last| last.saturating_add(1))
}

fn path_run_end(path: &str) -> usize {
    let root_end = path
        .find(is_separator)
        .map_or(path.len(), |root| root.saturating_add(1));
    let mut word_start = 0usize;
    let mut previous: Option<char> = None;
    for (index, character) in path.char_indices() {
        let rest = path.get(index..).unwrap_or_default();
        if ends_path(character) {
            return index;
        }
        if rest.starts_with("://") {
            return word_start;
        }
        if index >= root_end && ends_run_inside(previous, character, rest) {
            return index;
        }
        if character.is_whitespace() {
            word_start = index.saturating_add(character.len_utf8());
        }
        previous = Some(character);
    }
    path.len()
}

fn ends_run_inside(previous: Option<char>, character: char, rest: &str) -> bool {
    let separator_before_space =
        is_separator(character) && rest.chars().nth(1).is_none_or(|next| next.is_whitespace());
    let after_space = previous.is_some_and(char::is_whitespace);
    separator_before_space || (after_space && starts_absolute_path(rest))
}

const fn is_separator(character: char) -> bool {
    matches!(character, '/' | '\\')
}

fn ends_path(character: char) -> bool {
    character.is_control() || matches!(character, '"' | '`' | '<' | '>' | '|' | '*' | '?')
}

fn starts_absolute_path(text: &str) -> bool {
    let mut characters = text.chars();
    let (first, second, third) = (characters.next(), characters.next(), characters.next());
    let drive = matches!(
        (first, second, third),
        (Some(letter), Some(':'), Some('/' | '\\')) if letter.is_ascii_alphabetic()
    );
    let rooted =
        matches!(first, Some('/' | '\\')) && second.is_some_and(|next| !next.is_whitespace());
    drive || rooted || text.starts_with("~/")
}

fn looks_like_path(text: &str) -> bool {
    let word = text.split(char::is_whitespace).next().unwrap_or_default();
    starts_absolute_path(text) || word.contains('\\')
}

fn redact_url_queries(text: &str) -> String {
    let mut redacted_text = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(query) = rest.find('?') {
        if !rest.get(..query).is_some_and(|head| head.contains("://")) {
            redacted_text.push_str(rest.get(..=query).unwrap_or_default());
            rest = rest.get(query.saturating_add(1)..).unwrap_or_default();
            continue;
        }
        redacted_text.push_str(rest.get(..query).unwrap_or_default());
        redacted_text.push_str("?<redacted>");
        let tail = rest.get(query.saturating_add(1)..).unwrap_or_default();
        let end = tail
            .find(|character: char| character.is_whitespace() || character == ')')
            .unwrap_or(tail.len());
        rest = tail.get(end..).unwrap_or_default();
    }
    redacted_text.push_str(rest);
    redacted_text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_text_redacts_a_url_query() {
        let text = redact_url_queries(
            "error sending request for url (https://api.serper.dev/locations?q=dhaka&limit=3)",
        );
        assert!(text.contains("?<redacted>)"));
        assert!(!text.contains("dhaka"));
    }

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
                "The request had already left for Serper, so the call may already have been billed. Do not repeat it unchanged: call `usage` first, then check network reachability and retry.",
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
        assert_eq!(
            Error::Cancelled.remedy(),
            "The call may already have been billed. Check `usage` first, and call the tool again only if the work is still needed."
        );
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
    fn an_error_body_tells_whether_the_call_may_have_been_billed() {
        for (error, _) in every_variant() {
            assert_eq!(
                body_may_be_billed(&error.to_json()),
                error.may_be_billed(),
                "{error:?}"
            );
        }
        assert!(!body_may_be_billed(&json!({"cost": {"credits": 1}})));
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
            let error = budget_refused(cause, "6 more", None);
            assert_eq!(error.code(), "ownserp.budget_refused");
            assert_eq!(error.remedy(), cause.remedy(), "{cause:?}");
            assert!(error.to_string().contains("6 more"), "{error}");
        }
        let ceiling = budget_refused(BudgetCause::Ceiling, "x", None).remedy();
        assert!(ceiling.contains("10 credits") && ceiling.contains("usually costs 2"));
        let spent = budget_refused(BudgetCause::Spent, "x", None).remedy();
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
        let elsewhere = budget_refused(BudgetCause::HeldElsewhere, "x", None).remedy();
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
            let error = budget_refused(cause, "x", Some(42));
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
            budget_refused(BudgetCause::HeldElsewhere, "x", Some(42)).retry_after_secs(),
            Some(42)
        );
        assert_eq!(
            budget_refused(BudgetCause::HeldElsewhere, "x", Some(100_000)).retry_after_secs(),
            Some(600)
        );
        assert_eq!(
            budget_refused(BudgetCause::HeldHere, "x", None).retry_after_secs(),
            Some(5)
        );
        let above = budget_refused(BudgetCause::AboveBudget, "x", None).remedy();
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
    fn the_damaged_reservation_remedy_offers_the_clear_command_first() {
        let remedy = io_remedy("reading the reservation file");
        let command = remedy
            .find("ownserp audit clear-reservations")
            .expect("command");
        let by_hand = remedy.find("by hand").expect("by hand");
        assert!(command < by_hand, "{remedy}");
        assert!(!remedy.contains("audit rotate"), "{remedy}");
        let key = io_remedy("reading the ledger's arguments key");
        assert!(!key.contains("starts a new ledger chain"), "{key}");
    }

    #[test]
    fn a_rejected_key_says_the_key_is_read_at_start() {
        for status in [401, 403] {
            let remedy = Error::Upstream {
                status,
                message: String::new(),
            }
            .remedy();
            assert!(remedy.contains("restart"), "{remedy}");
            assert!(remedy.contains("when it starts"), "{remedy}");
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
    fn every_path_form_is_cut_to_its_file_name() {
        let cases = [
            (
                r"cannot open C:\Users\me\AppData\ownserp\calls.jsonl: denied",
                "cannot open calls.jsonl: denied",
            ),
            (
                "cannot open C:/Users/me/calls.jsonl",
                "cannot open calls.jsonl",
            ),
            (
                r"share \\server\share\ledger\calls.jsonl failed",
                "share calls.jsonl failed",
            ),
            (
                r#"cannot open "/home/me/my ledger/calls.jsonl" now"#,
                r#"cannot open "calls.jsonl" now"#,
            ),
            (
                r#"cannot open "C:\Program Files\ownserp\calls.jsonl""#,
                r#"cannot open "calls.jsonl""#,
            ),
            ("in (/home/me/ledger/calls.jsonl).", "in (calls.jsonl)."),
            ("in '/home/me/ledger/calls.jsonl',", "in 'calls.jsonl',"),
            ("path=/srv/ownserp/calls.jsonl", "path=calls.jsonl"),
            ("see ~/ledger/calls.jsonl", "see calls.jsonl"),
            (
                "see https://serper.dev/api-keys now",
                "see https://serper.dev/api-keys now",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(redact_paths(input), expected, "{input}");
        }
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
    fn an_unquoted_path_with_spaces_is_cut_to_its_file_name() {
        let cases = [
            (
                "cannot open /Users/Jane Doe/.local/ledger/calls.jsonl: denied",
                "cannot open calls.jsonl: denied",
            ),
            (
                r"cannot open C:\Users\Jane Doe\AppData\ownserp\calls.jsonl",
                "cannot open calls.jsonl",
            ),
            (
                r"share \\server\Jane Doe\ledger\calls.jsonl failed",
                "share calls.jsonl failed",
            ),
            (
                "cannot rename /Users/Jane Doe/a.jsonl, /Users/Jane Doe/b.jsonl",
                "cannot rename a.jsonl, b.jsonl",
            ),
            (
                r"cannot open C:\Program Files (x86)\ownserp\calls.jsonl; retry",
                "cannot open calls.jsonl; retry",
            ),
            ("status 5xx / retry", "status 5xx / retry"),
        ];
        for (input, expected) in cases {
            let redacted = redact_paths(input);
            assert_eq!(redacted, expected, "{input}");
            assert!(!redacted.contains("Jane"), "{redacted}");
            assert!(!redacted.contains("Doe"), "{redacted}");
        }
    }

    #[test]
    fn a_directory_with_prose_punctuation_is_cut_to_its_file_name() {
        let cases = [
            (
                "/home/O'Brien/.local/share/ownserp/ledger/calls.jsonl is a symbolic link",
                "calls.jsonl is a symbolic link",
            ),
            (
                "cannot open /mnt/Backups, 2024/ledger/calls.jsonl",
                "cannot open calls.jsonl",
            ),
            (
                "cannot open /mnt/old; kept/ledger/calls.jsonl now",
                "cannot open calls.jsonl now",
            ),
            (
                "cannot open /mnt/Disk: two/ledger/calls.jsonl: denied",
                "cannot open calls.jsonl: denied",
            ),
            (
                "cannot open /mnt/odd)name/ledger/calls.jsonl",
                "cannot open calls.jsonl",
            ),
            (
                r"cannot open C:\Users\odd]name\calls.jsonl",
                "cannot open calls.jsonl",
            ),
            ("error:/home/hidden/calls.jsonl", "error:calls.jsonl"),
            ("files,/home/hidden/calls.jsonl", "files,calls.jsonl"),
            ("{/home/hidden/calls.jsonl}", "{calls.jsonl}"),
            (
                "cannot open /home/hidden/calls.jsonl failed / retry",
                "cannot open calls.jsonl failed / retry",
            ),
            (
                "see /home/hidden/calls.jsonl at https://serper.dev/api-keys",
                "see calls.jsonl at https://serper.dev/api-keys",
            ),
        ];
        for (input, expected) in cases {
            let redacted = redact_paths(input);
            assert_eq!(redacted, expected, "{input}");
            for directory in ["O'Brien", "Backups", "2024", "kept", "two", "odd", "hidden"] {
                assert!(!redacted.contains(directory), "{redacted}");
            }
        }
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
        assert_eq!(ERROR_CODES.len(), 28);
        let unique: std::collections::BTreeSet<&str> = ERROR_CODES.iter().copied().collect();
        assert_eq!(unique.len(), ERROR_CODES.len());
        assert!(ERROR_CODES.iter().all(|code| code.starts_with("ownserp.")));
    }
}
