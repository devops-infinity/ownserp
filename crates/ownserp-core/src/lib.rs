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
mod client;
mod config;
mod cost;
mod error;
mod fs_read;
mod hash_key;
mod ledger;
mod projection;
mod prompts;
mod response;
#[cfg(test)]
mod scratch_dir;
mod server;
mod skill;
#[cfg(test)]
mod test_upstream;
mod text;
mod token_store;
mod tools;
mod trace;
mod types;
mod update;
mod utc;

pub use audit::{CallIdentity, Surface};
pub use cache::{CachedBody, ResponseCache};
pub use client::SerperClient;
pub use config::{
    KEYRING_SERVICE, KEYRING_USER, KeychainDeletion, KeychainLookup, Overrides, SettingRow,
    SettingSource, Settings, TokenSources, bind_is_loopback, default_config_dir, default_data_dir,
    keychain_delete, keychain_get, keychain_lookup, keychain_set, mask, parse_pack_name,
};
pub use cost::{BATCH_MULTIPLIER, Endpoint, Host, usd_for_call, usd_for_credits};
pub use error::{ERROR_CODES, Error, Result};
pub use ledger::{
    BudgetView, CallRecord, CallStatus, Ledger, LedgerCheck, LedgerInspection, LedgerRow,
    LedgerState, PendingRow, Reservation, ReservationState, ToolTotals, Totals, args_key_path,
    clear_reservations, ledger_file_path, removable_files, remove, reservation_files, rotate,
    rotate_damaged, verify,
};
pub use projection::{
    MAX_RESULT_BYTES, SearchSections, fit_to_budget, search_sections, summary_text,
};
pub use response::{
    AnswerBox, BatchEntry, BatchOutput, CostInfo, Envelope, ImageItem, KnowledgeGraph,
    LedgerHealth, LensItem, ListOutput, LocationItem, NewsItem, OrganicItem, PatentItem,
    PeopleAlsoAsk, PlaceItem, ResolveOutput, ResolvedLink, ReviewItem, ScholarItem, ScrapeOutput,
    ShoppingItem, StatusOutput, Suggestion, ToolUsage, UsageOutput, VideoItem,
};
pub use secrecy::{ExposeSecret, SecretString};
pub use serde_json;
pub use server::{Metrics, OwnserpHandler, serve_http, serve_stdio};
#[doc(hidden)]
pub use server::{serve_http_on, serve_io};
pub use skill::{SKILL_NAME, SKILL_URI, read_skill_resource, skill_markdown, skill_resources};
pub use text::sanitize;
pub use token_store::{
    CreatedToken, MAX_EXPIRY_DAYS, Revocation, StoredToken, TOKEN_PREFIX, TOKEN_STORE_FILE,
    TokenStatus, TokenStore, create_token, remove_token, revoke_token,
};
pub use tokio_util::sync::CancellationToken;
pub use tools::specs::{SPECS, ToolKind, ToolSpec};
pub use tools::{
    ToolContext, args, call as call_tool, catalog as tool_catalog, definitions as tool_definitions,
};
pub use trace::TraceContext;
pub use types::{
    ApiKeySource, CreditCost, LocationQuery, MapViewport, PackTier, Preset, TextMode, TimeFilter,
};
pub use update::{UpdateStatus, check_for_update};
pub use utc::{parse_rfc3339, rfc3339, unix_now};

pub const APP_NAME: &str = "OwnSERP";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
