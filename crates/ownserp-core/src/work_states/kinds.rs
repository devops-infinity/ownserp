use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How bad a problem is, the worst first.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProblemLevel {
    /// Something that was kept is gone.
    DataLost,
    /// A file could not be read, so it does not count or was replaced.
    Damaged,
    /// Something does not work.
    Failed,
    /// Something works in a lesser way.
    Reduced,
    /// It works again, or ownserp repaired it.
    Recovered,
}

impl ProblemLevel {
    /// The word for the level, as every report shows it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DataLost => "data_lost",
            Self::Damaged => "damaged",
            Self::Failed => "failed",
            Self::Reduced => "reduced",
            Self::Recovered => "recovered",
        }
    }
}

/// Who can solve a problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WhoCanFix {
    /// The one that calls the tools.
    Agent,
    /// The person that runs ownserp.
    Operator,
    /// ownserp, by itself.
    ToolItself,
    /// Whoever maintains ownserp.
    Developer,
}

impl WhoCanFix {
    /// The word for the one who can fix it, as every report shows it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Operator => "operator",
            Self::ToolItself => "tool_itself",
            Self::Developer => "developer",
        }
    }
}

/// How long a problem counts as open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lifetime {
    /// Until the same thing works again.
    UntilSolved,
    /// It happened and nothing solves it, so it is told for a day.
    OneDay,
    /// It concerns one call, so its caller hears of it once.
    ToldOnce,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProblemKind {
    pub(super) code: &'static str,
    pub(super) area: &'static str,
    pub(super) level: ProblemLevel,
    pub(super) who_can_fix: WhoCanFix,
    pub(super) effect: &'static str,
    pub(super) remedy: &'static str,
    pub(super) lifetime: Lifetime,
}

impl ProblemKind {
    pub(crate) const fn code(&self) -> &'static str {
        self.code
    }
}

use Lifetime::{OneDay, ToldOnce, UntilSolved};
use ProblemLevel::{Damaged, DataLost, Failed, Recovered, Reduced};
use WhoCanFix::{Agent, Developer, Operator, ToolItself};

macro_rules! problem_kinds {
    ($($name:ident: $code:literal, $area:literal, $level:ident, $who:ident, $lifetime:ident, $effect:literal, $remedy:literal;)*) => {
        $(pub(crate) static $name: ProblemKind = ProblemKind {
            code: $code,
            area: $area,
            level: $level,
            who_can_fix: $who,
            effect: $effect,
            remedy: $remedy,
            lifetime: $lifetime,
        };)*
        /// The code of every problem that ownserp records and tells.
        pub const PROBLEM_CODES: &[&str] = &[$($code),*];
    };
}

problem_kinds! {
    ARGS_KEY: "args_key.unusable", "ledger", Reduced, Operator, UntilSolved,
        "a key in memory is used until then, so the argument hashes of these calls match no other process",
        "make the file args.key in the ledger folder readable for the user that runs ownserp; ownserp doctor names the cause";
    API_KEY_REFUSED: "api_key.refused", "API key", Failed, Operator, UntilSolved,
        "every paid call fails, and nothing is billed",
        "store a valid key with ownserp config set-api-key; the next call uses it";
    API_KEY_UNUSABLE: "api_key.unusable", "API key", Failed, Operator, UntilSolved,
        "every paid call fails, and nothing is sent or billed",
        "store a key with ownserp config set-api-key, which the next call uses, or correct SERPER_API_KEY in the client's entry for ownserp and reconnect";
    CALL_CUT_OFF: "call.cut_off", "paid calls", Failed, Agent, ToldOnce,
        "its answer is lost, and it may have been billed",
        "send the call again only when its answer is worth paying for; usage shows what the ledger counts";
    CALL_FINISHED_LATE: "call.finished_late", "paid calls", Recovered, Agent, ToldOnce,
        "its answer is stored for 24 hours after the call",
        "send the same call with the same runOnceKey to get the answer for 0 credits";
    CALLER_POLICY: "caller_policy.unreadable", "caller policy", Failed, Operator, UntilSolved,
        "every caller keeps the tools it had, and a caller that is new since then has none",
        "correct callers.json, which ownserp doctor checks; it counts within a second";
    CALLER_POLICY_ENTRY: "caller_policy.entry_unusable", "caller policy", Failed, Operator, UntilSolved,
        "the caller may call only the tools that tools/list or GET /v1/tools shows",
        "correct the entry, which ownserp doctor names; it counts within a second";
    CONNECTION_PROXY: "connection.proxy", "connection", Reduced, ToolItself, UntilSolved,
        "requests go through the proxy that this machine sets, and are slower",
        "go on as usual; a direct connection is tried again every 10 minutes";
    FILE_CONVERTED: "file.converted", "stored files", Recovered, ToolItself, ToldOnce,
        "nothing is lost",
        "go on as usual";
    FILE_MOVED_ASIDE: "file.moved_aside", "stored files", Damaged, ToolItself, OneDay,
        "ownserp goes on with a new file",
        "nothing has to be done by hand; keep the copy as long as somebody may need it";
    FILE_WAS_SHARED: "file.was_shared", "access", Damaged, Operator, OneDay,
        "ownserp closed the file to them, and what they read or wrote before is not known",
        "check what it says, and when it holds tokens or keys, replace each one that another user may have read";
    INTERNAL_ERROR: "internal.error", "ownserp itself", Failed, Developer, OneDay,
        "the call that hit it did not do its work to the end; other calls go on",
        "report it at https://github.com/devops-infinity/ownserp/issues with the code, the version, the times, the count, and the place";
    LEDGER_BUSY: "ledger.busy", "ledger", Reduced, Operator, UntilSolved,
        "calls go on, and their rows wait in memory",
        "go on as usual; when it lasts, find the process that holds the ledger with lsof";
    LEDGER_REPLACED: "ledger.replaced", "ledger", DataLost, Operator, OneDay,
        "the credits and calls counted before are gone, and the totals start from what is left",
        "find out who removed or replaced calls.jsonl, and keep a copy of it outside the folder when its history matters";
    LEDGER_ROW_CUT: "ledger.row_cut", "ledger", DataLost, ToolItself, OneDay,
        "one call is missing from the ledger; its credits usually come back as an abandoned row",
        "nothing has to be done by hand";
    LEDGER_ROWS_LOST: "ledger.rows_lost", "ledger", DataLost, Operator, OneDay,
        "these calls are missing from the ledger, so its totals can be too low",
        "compare with the usage page at https://serper.dev/dashboard, and make sure that the ledger folder can be written";
    LEDGER_UNROTATED: "ledger.unrotated", "ledger", Reduced, Operator, UntilSolved,
        "calls are recorded, and the ledger file grows past its size limit",
        "check the permissions and the free space of the ledger folder; the next write tries again";
    LEDGER_UNWRITTEN: "ledger.unwritten", "ledger", Failed, Operator, UntilSolved,
        "calls go on, and up to 256 rows wait in memory; they are written once the file can be",
        "run ownserp doctor, which names the state of the ledger and the step";
    PASSAGE_MODEL: "passage_model.download", "passage model", Reduced, ToolItself, UntilSolved,
        "research picks passages by word match until then",
        "go on as usual; the download starts again by itself";
    PROBLEM_LIST: "problem_list.unsaved", "problem list", Reduced, Operator, UntilSolved,
        "problems are kept in the memory of this process, so another session does not hear of them",
        "check the owner, the permissions, and the free space of the folder work-states in the ledger folder";
    PROFILE: "profile.unusable", "settings", Failed, Operator, UntilSolved,
        "the last good version of it, or the default of a key that cannot be used, stays in force",
        "correct the profile, which ownserp doctor checks; it counts within a second";
    PROGRAM_REPLACED: "program.replaced", "ownserp itself", Reduced, Operator, UntilSolved,
        "this session goes on with the version it started with",
        "reconnect ownserp to load the new one (/mcp in Claude Code)";
    RUN_ONCE_DROPPED: "run_once.answer_dropped", "run-once store", DataLost, Agent, OneDay,
        "a repeat of such a call with its runOnceKey is sent and paid again",
        "keep the answers you still need, and repeat no call with one of these keys";
    RUN_ONCE_UNWRITTEN: "run_once.unwritten", "run-once store", Failed, Operator, UntilSolved,
        "a paid answer cannot be stored, so its runOnceKey cannot replay it",
        "check the permissions, the owner, and the free space of the ledger folder";
    SERPER_FAILING: "serper.failing", "Serper", Failed, Agent, UntilSolved,
        "searches and page reads can fail, and a failed call can be billed",
        "call status, which is free, and use another source until Serper answers again";
    SERPER_NO_CREDITS: "serper.no_credits", "Serper", Failed, Operator, UntilSolved,
        "every paid call fails, and nothing is billed",
        "top up the account at https://serper.dev/dashboard; the next call works";
    SERPER_UNKNOWN_FORM: "serper.unknown_form", "Serper", Failed, Developer, UntilSolved,
        "results can be missing although Serper found some, and the call is billed",
        "run ownserp update for a newer release, and report the code, the version, the times, the count, and the place";
    SERVER_HUNG: "server.hung", "ownserp itself", Failed, Developer, OneDay,
        "calls that ran then got their answer late or never",
        "report the version, the times, and the count at https://github.com/devops-infinity/ownserp/issues";
    SETTING_WITHOUT_EFFECT: "setting.without_effect", "settings", Reduced, Operator, UntilSolved,
        "the rest of the settings counts",
        "correct or remove what is named here; ownserp doctor lists every setting";
    SETTINGS_UPDATED: "settings.updated", "settings", Recovered, ToolItself, ToldOnce,
        "the rest of the settings counts as before",
        "nothing has to be done by hand; a line that you write again stays";
    SETTINGS_UNUSABLE: "settings.unusable", "settings", Failed, Operator, UntilSolved,
        "only usage and status work until then, and nothing is sent or billed",
        "correct what is named here; ownserp doctor lists every setting";
    SKILL_COPY: "skill_copy.unwritten", "agent skill", Reduced, Operator, UntilSolved,
        "an agent can read an older copy of the skill; the resource skill://ownserp/SKILL.md is always current",
        "run ownserp skill install, which names the cause";
    TOKEN_FILE: "token_file.unreadable", "bearer tokens", Failed, Operator, UntilSolved,
        "its last good version stays in force, and nobody else gets in",
        "correct the file, which ownserp doctor checks; it counts at once";
    TOKEN_STORE: "token_store.unreadable", "bearer tokens", Failed, Operator, UntilSolved,
        "its last good version stays in force, and nobody else gets in",
        "correct tokens.json, which ownserp doctor checks; it counts at once";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_is_one_area_and_one_word_and_stands_once() {
        let mut seen = std::collections::BTreeSet::new();
        for code in PROBLEM_CODES {
            let (area, what) = code.split_once('.').expect("area.what");
            for part in [area, what] {
                assert!(
                    !part.is_empty()
                        && part
                            .chars()
                            .all(|letter| letter.is_ascii_lowercase() || letter == '_'),
                    "{code}"
                );
            }
            assert!(seen.insert(code), "{code} stands twice");
        }
    }
}
