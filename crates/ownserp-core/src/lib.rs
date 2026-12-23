//! Engine for the OwnSERP server: the Serper client, the tools, the cost ledger, and the stdio, HTTP, and REST servers.
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )
)]

mod audit;
mod cache;
mod caller_policy;
mod capped_body;
mod client;
mod client_setup;
mod config;
mod cost;
mod credits;
mod error;
mod eval;
mod file_safety;
mod file_stamp;
mod fs_read;
mod hash_key;
mod holds;
mod ledger;
mod live_key;
mod numbers;
mod outbound;
mod page;
mod passage_model;
mod projection;
mod prompts;
mod redact;
mod response;
#[cfg(test)]
mod scratch_dir;
mod server;
mod skill;
mod stale_files;
mod static_tokens;
mod sync;
#[cfg(test)]
mod test_upstream;
mod text;
mod token_store;
mod tools;
mod trace;
mod types;
mod update;
mod urls;
mod utc;
mod work_states;

pub use audit::CallIdentity;
pub use caller_policy::{caller_policy_naming, caller_policy_note, caller_policy_problems};
pub use client::{AccountProbe, HealthProbe, SerperClient};
pub use client_setup::{
    ClientScope, ClientTool, ConfigEditRefusal, SKILL_BUILD_RECORD, SKILL_FILE_NAME,
    SkillAutoInstall, SkillAutoInstallReading, SkillCopy, auto_install_folders, client_home,
    inspect_skill_copy, is_newer_build, json_server_entry, linked_skill_file, merge_json_server,
    merge_toml_table, read_skill_auto_install, recorded_skill_build, skill_auto_install_file,
    skill_build_record, skill_record_folders, switch_file_obstacle, without_table,
};
pub use config::{
    API_KEY_ENV, KeychainDeletion, KeychainLookup, Overrides, SettingRow, SettingSource, Settings,
    TokenSources, api_key_problem, is_local_host, keychain_delete, keychain_lookup, keychain_set,
    parse_pack_name, removed_variables_set,
};
pub use credits::Credits;
pub use error::{ERROR_CODES, Error, Result};
pub use eval::{
    CaseScore, EvalSummary, EvalThresholds, GoldenCase, load_golden, planned_credits, run_case,
    summarize,
};
#[doc(hidden)]
pub use file_safety::create_private_dir;
pub use hash_key::{args_key_damage, args_key_refusal};
pub use ledger::{
    CallRecord, Ledger, LedgerCheck, LedgerInspection, LedgerRow, LedgerState, PendingRow,
    Reservation, ReservationState, ToolTotals, Totals, args_key_path, clear_reservations,
    damaged_ledgers, ledger_file_path, removable_files, remove, reservation_files, rotate,
    rotate_damaged, verify,
};
pub use numbers::reference_numbers_text;
pub use passage_model::{
    PassageModelDownload, PassageModelFileReport, PassageModelState, passage_model_directory,
    passage_model_download, passage_model_download_is_unfinished, passage_model_plan,
    passage_model_state, remove_stale_passage_model_downloads, resume_passage_model_download,
    sync_passage_model,
};
pub use projection::MAX_RESULT_BYTES;
pub use response::{AnswerBox, KnowledgeGraph, OrganicItem, PeopleAlsoAsk};
pub use secrecy::{ExposeSecret, SecretString};
pub use serde_json;
#[doc(hidden)]
pub use server::signals::ShutdownSignals;
pub use server::{
    Metrics, OwnserpHandler, StartFault, program_file, serve_http, serve_stdio, watch_program_file,
};
#[doc(hidden)]
pub use server::{serve_http_on, serve_io};
pub use skill::{SKILL_NAME, SKILL_URI, read_skill_resource, skill_markdown, skill_resources};
pub use stale_files::{is_temporary_of, remove_stale_files, temporary_name};
pub use text::sanitize;
pub use token_store::{
    CreatedToken, MAX_EXPIRY_DAYS, Revocation, StoredToken, TOKEN_PREFIX, TokenStatus, TokenStore,
    create_token, remove_token, revoke_token,
};
pub use tokio_util::sync::CancellationToken;
pub use tools::progress::ProgressSink;
pub use tools::specs::{SPECS, ToolSpec};
pub use tools::{
    ToolContext, call as call_tool, catalog as tool_catalog, definitions as tool_definitions,
};
pub use trace::TraceContext;
pub use types::{ApiKeySource, PackTier, TimeFilter};
pub use update::{UpdateStatus, check_for_update};
pub use utc::{rfc3339, unix_now};
pub use work_states::{
    PROBLEM_CODES, Problem, ProblemLevel, WhoCanFix, note_panic, note_skill_copy, recorded_problems,
};

pub(crate) const APP_NAME: &str = "OwnSERP";
/// Package version of this crate, from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
