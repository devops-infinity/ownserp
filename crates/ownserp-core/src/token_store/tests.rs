use std::time::{Duration, Instant, SystemTime};

use rmcp::model::CallToolResult;
use serde_json::json;

use super::*;
use crate::scratch_dir::ScratchDir;
use crate::server::run_once::{Claim, RunOnceStore};

const NOW: u64 = 1_800_000_000;
const DAY: u64 = 86_400;

fn store_in(scratch: &ScratchDir) -> std::path::PathBuf {
    scratch.join("config").join(TOKEN_STORE_FILE)
}

fn create(path: &Path, name: &str, days: Option<u32>) -> CreatedToken {
    create_token(path, name, days, NOW, &[]).expect("create")
}

fn secret_of(created: &CreatedToken) -> String {
    created.token().expose_secret().to_owned()
}

#[test]
fn a_new_token_has_the_prefix_an_eight_hex_id_and_a_43_character_secret() {
    let scratch = ScratchDir::new("store-format");
    let path = store_in(&scratch);
    let first = create(&path, "ci", None);
    let second = create(&path, "ops", None);
    for created in [&first, &second] {
        let token = secret_of(created);
        let rest = token.strip_prefix("ownserp_").expect("prefix");
        let (id, secret) = rest.split_once('_').expect("separator");
        assert_eq!(id, created.entry().id());
        assert!(valid_id(id), "{id}");
        assert_eq!(secret.len(), 43);
        assert!(
            secret
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
            "the secret is base64url without padding"
        );
        assert_eq!(token_id(&token), Some(id));
    }
    assert_ne!(first.entry().id(), second.entry().id());
    assert_ne!(secret_of(&first), secret_of(&second));
    assert!(format!("{first:?}").contains("<hidden>"));
    assert!(!format!("{first:?}").contains(&secret_of(&first)));
}

#[test]
fn the_store_keeps_only_the_hash_and_never_the_secret() {
    let scratch = ScratchDir::new("store-hash-only");
    let path = store_in(&scratch);
    let created = create(&path, "ci", Some(30));
    let token = secret_of(&created);
    let text = std::fs::read_to_string(&path).expect("store");
    let secret = token.splitn(3, '_').nth(2).expect("secret");
    assert_eq!(secret.len(), 43, "{token}");
    assert!(!text.contains(secret), "{text}");
    assert!(!text.contains(&token), "{text}");
    assert!(text.contains(&hex::encode(digest_of(&token))), "{text}");
    let value: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(value["version"], 1);
    let entry = &value["tokens"][0];
    assert_eq!(entry["name"], "ci");
    assert_eq!(entry["createdAt"], rfc("2027-01-15T08:00:00Z"));
    assert_eq!(entry["expiresAt"], rfc("2027-02-14T08:00:00Z"));
    assert!(entry["revokedAt"].is_null());
    let debug = format!("{:?}", created.entry());
    assert!(!debug.contains(&hex::encode(digest_of(&token))), "{debug}");
}

fn rfc(text: &str) -> serde_json::Value {
    serde_json::Value::String(text.to_owned())
}

#[cfg(unix)]
#[test]
fn the_store_file_is_owner_only_and_a_new_folder_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = ScratchDir::new("store-modes");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let file_mode = std::fs::metadata(&path).expect("file").permissions().mode() & 0o777;
    let folder = path.parent().expect("folder");
    let folder_mode = std::fs::metadata(folder)
        .expect("folder")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600);
    assert_eq!(folder_mode, 0o700);
    let leftovers = std::fs::read_dir(folder)
        .expect("list")
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    assert_eq!(leftovers, 0);
}

#[cfg(unix)]
#[test]
fn a_symlinked_store_is_refused_and_a_shared_one_is_closed_with_its_folder() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let scratch = ScratchDir::new("store-refusals");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let link = path.with_file_name("linked.json");
    symlink(&path, &link).expect("link");
    let error = TokenStore::load(&link).expect_err("a link is refused");
    assert!(error.to_string().contains("is a symbolic link"), "{error}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
    let store = TokenStore::load(&path).expect("a shared file is closed and read");
    assert_eq!(store.tokens().len(), 1);
    let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let folder = path.parent().expect("folder");
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o777)).expect("chmod");
    assert_eq!(TokenStore::load(&path).expect("load").tokens().len(), 1);
    let mode = std::fs::metadata(folder)
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn a_missing_store_is_empty() {
    let scratch = ScratchDir::new("store-missing");
    let store = TokenStore::load(&store_in(&scratch)).expect("empty");
    assert!(store.is_empty());
    assert_eq!(store.usable(NOW), 0);
}

#[test]
fn names_must_be_valid_and_unique_across_the_store_and_the_static_sources() {
    let scratch = ScratchDir::new("store-names");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let error = create_token(&path, "ci", None, NOW, &[]).expect_err("taken");
    assert!(
        error.to_string().contains("already holds a token named ci"),
        "{error}"
    );
    let statics = vec!["deploy".to_owned()];
    let error = create_token(&path, "deploy", None, NOW, &statics).expect_err("static");
    assert!(
        error.to_string().contains("OWNSERP_BEARER_TOKENS"),
        "{error}"
    );
    for bad in ["", "CI", "has space", &"a".repeat(33)] {
        let error = create_token(&path, bad, None, NOW, &[]).expect_err("bad name");
        assert!(error.to_string().contains("a-z, 0-9"), "{bad}: {error}");
    }
    for days in [0, MAX_EXPIRY_DAYS + 1] {
        let error = create_token(&path, "later", Some(days), NOW, &[]).expect_err("bad expiry");
        assert!(error.to_string().contains("--expires-in-days"), "{error}");
    }
    let store = TokenStore::load(&path).expect("load");
    assert_eq!(store.tokens().len(), 1);
    let mut store = store;
    store.skip_static_names(&path, &["deploy".to_owned()]);
    assert_eq!(store.skipped().count(), 0);
    store.skip_static_names(&path, &["deploy".to_owned(), "ci".to_owned()]);
    assert_eq!(store.skipped().count(), 1);
    assert!(store.find("ci").is_none());
}

#[test]
fn revoke_and_remove_find_a_token_by_id_or_name() {
    let scratch = ScratchDir::new("store-revoke");
    let path = store_in(&scratch);
    let ci_token = create(&path, "ci", None);
    create(&path, "ops", None);
    let revoked = revoke_token(&path, ci_token.entry().id(), NOW + 5).expect("revoke");
    assert!(
        matches!(&revoked, Revocation::Revoked(token) if token.revoked_at() == Some(NOW + 5)),
        "{revoked:?}"
    );
    let again = revoke_token(&path, "ci", NOW + 9).expect("revoke again");
    assert!(
        matches!(&again, Revocation::AlreadyRevoked(token) if token.revoked_at() == Some(NOW + 5)),
        "{again:?}"
    );
    assert_eq!(
        revoke_token(&path, "nobody", NOW).expect("missing"),
        Revocation::NotFound
    );
    let store = TokenStore::load(&path).expect("load");
    assert_eq!(
        store.find("ci").map(|token| token.status(NOW)),
        Some(TokenStatus::Revoked)
    );
    assert_eq!(store.usable(NOW), 1);
    let removed = remove_token(&path, "ops").expect("remove");
    assert_eq!(
        removed.map(|token| token.name().to_owned()),
        Some("ops".to_owned())
    );
    assert_eq!(remove_token(&path, "ops").expect("gone"), None);
    assert_eq!(TokenStore::load(&path).expect("load").tokens().len(), 1);
    let scratch = ScratchDir::new("store-revoke-none");
    let absent = store_in(&scratch);
    assert_eq!(
        revoke_token(&absent, "ci", NOW).expect("no store"),
        Revocation::NotFound
    );
    assert_eq!(remove_token(&absent, "ci").expect("no store"), None);
    assert!(
        !absent.exists(),
        "a lookup in a missing store writes nothing"
    );
}

#[test]
fn verification_accepts_active_tokens_and_refuses_revoked_expired_and_unknown_ones() {
    let scratch = ScratchDir::new("store-verify");
    let path = store_in(&scratch);
    let active = create(&path, "active", None);
    let expiring = create(&path, "expiring", Some(1));
    let revoked = create(&path, "revoked", None);
    revoke_token(&path, "revoked", NOW).expect("revoke");
    let store = TokenStore::load(&path).expect("load");
    assert_eq!(
        store.verify(&secret_of(&active), NOW),
        StoreVerdict::Accepted(Arc::from("active"))
    );
    assert_eq!(
        store.verify(&secret_of(&expiring), NOW + DAY - 1),
        StoreVerdict::Accepted(Arc::from("expiring"))
    );
    assert_eq!(
        store.verify(&secret_of(&expiring), NOW + DAY),
        StoreVerdict::Refused {
            id: expiring.entry().id().to_owned(),
            status: TokenStatus::Expired
        }
    );
    assert_eq!(
        store.verify(&secret_of(&revoked), NOW),
        StoreVerdict::Refused {
            id: revoked.entry().id().to_owned(),
            status: TokenStatus::Revoked
        }
    );
    let wrong_secret = format!("ownserp_{}_{}", active.entry().id(), "A".repeat(43));
    let unknown_id = format!("ownserp_00000000_{}", "A".repeat(43));
    for presented in [
        wrong_secret.as_str(),
        unknown_id.as_str(),
        "ownserp_zz_short",
        "not-a-store-token",
        "",
    ] {
        assert_eq!(
            store.verify(presented, NOW),
            StoreVerdict::Unknown,
            "{presented}"
        );
    }
    assert!(expiring.entry().expires_within(NOW, 7 * DAY));
    assert!(!active.entry().expires_within(NOW, 7 * DAY));
}

#[test]
fn a_bad_entry_is_skipped_with_its_reason_and_the_good_one_works() {
    let path = Path::new("/store/tokens.json");
    let entry = |id: &str, name: &str, hash: &str, created: &str| {
        format!(
            r#"{{"id":"{id}","name":"{name}","hash":"{hash}","createdAt":"{created}","expiresAt":null,"revokedAt":null}}"#
        )
    };
    let hash = "a".repeat(64);
    let good = entry("0a1b2c3d", "ci", &hash, "2027-01-15T08:00:00Z");
    let parse = |tokens: &str, version: u32| {
        file::parse_for_test(
            path,
            &format!(r#"{{"version":{version},"tokens":[{tokens}]}}"#),
        )
    };
    assert_eq!(parse(&good, 1).expect("good").tokens().len(), 1);
    let error = parse(&good, 2).expect_err("a newer store");
    assert!(error.to_string().contains("is version 2"), "{error}");
    let ops = entry("1a1b2c3d", "ops", &hash, "2027-01-15T08:00:00Z");
    for (tokens, expected) in [
        (good.clone(), "repeats the id 0a1b2c3d"),
        (
            entry("2a1b2c3d", "ci", &hash, "2027-01-15T08:00:00Z"),
            "repeats the name ci",
        ),
        ("{\"secret-looking\": 5}".to_owned(), "is not a token entry"),
        (
            entry("0A1B2C3D", "ci", &hash, "2027-01-15T08:00:00Z"),
            "8 lowercase hex",
        ),
        (
            entry("0a1b2c3d", "CI", &hash, "2027-01-15T08:00:00Z"),
            "a-z, 0-9",
        ),
        (
            entry("0a1b2c3d", "ci", &"A".repeat(64), "2027-01-15T08:00:00Z"),
            "64 lowercase hex",
        ),
        (entry("0a1b2c3d", "ci", &hash, "yesterday"), "createdAt"),
    ] {
        let store = parse(&format!("{good},{tokens},{ops}"), 1).expect("the good ones load");
        let names: Vec<&str> = store.tokens().iter().map(StoredToken::name).collect();
        assert_eq!(names, ["ci", "ops"], "{expected}");
        let skip_reasons: Vec<&str> = store.skipped().collect();
        assert_eq!(skip_reasons.len(), 1, "{expected}: {skip_reasons:?}");
        assert!(
            skip_reasons[0].contains(expected),
            "{expected}: {skip_reasons:?}"
        );
        assert!(skip_reasons[0].contains("entry 2"), "{skip_reasons:?}");
        assert!(!skip_reasons[0].contains(&hash), "{skip_reasons:?}");
        assert!(
            !skip_reasons[0].contains("secret-looking"),
            "{skip_reasons:?}"
        );
    }
    let error = file::parse_for_test(path, "{\"version\":1}").expect_err("no tokens");
    assert!(
        error.to_string().contains("not valid token store JSON"),
        "{error}"
    );
}

#[test]
fn base64url_matches_the_rfc_4648_vectors_without_padding() {
    for (input, expected) in [
        (&b""[..], ""),
        (b"f", "Zg"),
        (b"fo", "Zm8"),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg"),
        (b"fooba", "Zm9vYmE"),
        (b"foobar", "Zm9vYmFy"),
        (&[0xfb, 0xff][..], "-_8"),
    ] {
        assert_eq!(base64url(input), expected);
    }
    assert_eq!(base64url_len(SECRET_BYTES), 43);
}

#[test]
fn a_live_store_sees_a_revocation_within_one_second_and_keeps_the_last_good_copy() {
    let scratch = ScratchDir::new("store-live");
    let path = store_in(&scratch);
    let ci_token = create(&path, "ci", None);
    let live = LiveTokens::new(&path, Vec::new());
    let start = Instant::now();
    let token = secret_of(&ci_token);
    let verdict = |elapsed: Duration| live.current(start + elapsed).store.verify(&token, NOW);
    assert_eq!(
        verdict(Duration::ZERO),
        StoreVerdict::Accepted(Arc::from("ci"))
    );
    revoke_token(&path, "ci", NOW).expect("revoke");
    assert_eq!(
        verdict(Duration::from_millis(999)),
        StoreVerdict::Accepted(Arc::from("ci")),
        "the file is checked at most once a second"
    );
    assert!(matches!(
        verdict(Duration::from_secs(1)),
        StoreVerdict::Refused {
            status: TokenStatus::Revoked,
            ..
        }
    ));
    let ops = create(&path, "ops", None);
    assert_eq!(
        live.current(start + Duration::from_secs(2))
            .store
            .verify(&secret_of(&ops), NOW),
        StoreVerdict::Accepted(Arc::from("ops"))
    );
    std::fs::write(&path, "{broken").expect("damage");
    let kept = live.current(start + Duration::from_secs(3));
    assert_eq!(
        kept.store.tokens().len(),
        2,
        "the last good copy stays in use"
    );
    std::fs::remove_file(&path).expect("remove");
    assert!(
        live.current(start + Duration::from_secs(4))
            .store
            .is_empty()
    );
}

#[test]
fn a_store_token_whose_name_a_static_token_has_is_skipped_and_the_others_stay_live() {
    let scratch = ScratchDir::new("store-live-clash");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let live = LiveTokens::new(&path, vec!["deploy".to_owned()]);
    let start = Instant::now();
    assert_eq!(live.current(start).store.tokens().len(), 1);
    create(&path, "deploy", None);
    assert_eq!(
        live.current(start + Duration::from_secs(1))
            .store
            .tokens()
            .len(),
        1,
        "the clashing token is skipped"
    );
    revoke_token(&path, "ci", NOW).expect("revoke");
    let view = live.current(start + Duration::from_secs(2));
    assert!(
        !view.is_reload_failing,
        "a clash never blocks a later change"
    );
    assert_eq!(view.usable_store_tokens, 0);
}

#[test]
fn a_repeated_entry_never_lets_a_revoked_or_removed_token_in() {
    let scratch = ScratchDir::new("store-repeated");
    let path = store_in(&scratch);
    let first = create(&path, "ci", None);
    let text = std::fs::read_to_string(&path).expect("store");
    revoke_token(&path, "ci", NOW).expect("revoke");
    let mut revoked: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("store")).expect("json");
    let mut both: serde_json::Value = serde_json::from_str(&text).expect("json");
    let mut twin = both["tokens"][0].clone();
    twin["id"] = "0a1b2c3d".into();
    let copies = revoked["tokens"].as_array_mut().expect("tokens");
    let entries = both["tokens"].as_array_mut().expect("tokens");
    entries.append(copies);
    entries.push(twin);
    std::fs::write(&path, both.to_string()).expect("a merged file");
    let store = TokenStore::load(&path).expect("load");
    assert_eq!(store.tokens().len(), 1);
    assert_eq!(store.skipped().count(), 2);
    assert!(
        matches!(
            store.verify(&secret_of(&first), NOW),
            StoreVerdict::Refused {
                status: TokenStatus::Revoked,
                ..
            }
        ),
        "the revoked copy wins"
    );
    create(&path, "ops", None);
    let kept = TokenStore::load(&path).expect("load");
    assert_eq!(
        kept.skipped().count(),
        2,
        "a write keeps the skipped entries"
    );
    remove_token(&path, "ci").expect("remove").expect("found");
    let left = TokenStore::load(&path).expect("load");
    assert!(left.find("ci").is_none(), "no twin takes its place");
    assert_eq!((left.tokens().len(), left.skipped().count()), (1, 0));
}

#[test]
fn a_reload_that_keeps_failing_refuses_store_tokens_after_sixty_seconds_and_heals() {
    let scratch = ScratchDir::new("store-live-fail-closed");
    let path = store_in(&scratch);
    let ci_token = create(&path, "ci", None);
    let good = std::fs::read(&path).expect("store");
    let live = LiveTokens::new(&path, Vec::new());
    let start = Instant::now();
    let view = live.current(start);
    assert!(!view.is_reload_failing && !view.should_refuse_store_tokens);
    assert_eq!(view.last_good_age, Some(Duration::ZERO));
    std::fs::write(&path, "{broken").expect("damage");
    let failing = live.current(start + Duration::from_secs(1));
    assert!(failing.is_reload_failing);
    assert!(
        !failing.should_refuse_store_tokens,
        "the last good copy serves for a minute"
    );
    assert_eq!(
        failing.store.verify(&secret_of(&ci_token), NOW),
        StoreVerdict::Accepted(Arc::from("ci"))
    );
    let minute = live.current(start + Duration::from_secs(61));
    assert!(minute.is_reload_failing && !minute.should_refuse_store_tokens);
    assert_eq!(minute.last_good_age, Some(Duration::from_secs(61)));
    let closed = live.current(start + Duration::from_secs(62));
    assert!(
        closed.should_refuse_store_tokens,
        "over 60 seconds of failure fails closed"
    );
    std::fs::write(&path, &good).expect("repair");
    let healed = live.current(start + Duration::from_secs(63));
    assert!(!healed.is_reload_failing && !healed.should_refuse_store_tokens);
    assert_eq!(healed.last_good_age, Some(Duration::ZERO));
}

#[test]
fn every_recheck_counts_the_usable_store_tokens_and_a_refused_store_counts_none() {
    let scratch = ScratchDir::new("store-live-usable");
    let path = store_in(&scratch);
    let now = crate::utc::unix_now();
    create_token(&path, "ci", None, now, &[]).expect("create");
    create_token(&path, "ops", None, now, &[]).expect("create");
    let live = LiveTokens::new(&path, Vec::new());
    let start = Instant::now();
    assert_eq!(live.current(start).usable_store_tokens, 2);
    revoke_token(&path, "ops", now).expect("revoke");
    create_token(&path, "short", Some(1), now.saturating_sub(2 * DAY), &[]).expect("create");
    assert_eq!(
        live.current(start + Duration::from_secs(1))
            .usable_store_tokens,
        1,
        "revoked and expired tokens are not usable"
    );
    std::fs::write(&path, "{broken").expect("damage");
    assert_eq!(
        live.current(start + Duration::from_secs(2))
            .usable_store_tokens,
        1,
        "the last good copy still serves"
    );
    let closed = live.current(start + Duration::from_secs(63));
    assert!(closed.should_refuse_store_tokens);
    assert_eq!(closed.usable_store_tokens, 0);
}

#[test]
fn reaching_zero_usable_tokens_warns_at_most_once_a_minute_and_names_token_create() {
    let scratch = ScratchDir::new("store-live-zero");
    let path = store_in(&scratch);
    let now = crate::utc::unix_now();
    create_token(&path, "ci", None, now, &[]).expect("create");
    let live = LiveTokens::new(&path, Vec::new());
    let start = Instant::now();
    assert_eq!(live.current(start).usable_store_tokens, 1);
    revoke_token(&path, "ci", now).expect("revoke");
    let first = crate::audit::capture::warnings_during(|| {
        let _view = live.current(start + Duration::from_secs(1));
        let _view = live.current(start + Duration::from_secs(2));
    });
    let messages: Vec<&String> = first
        .iter()
        .filter_map(|fields| fields.get("message"))
        .filter(|message| message.contains("no usable bearer token is left"))
        .collect();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages
            .iter()
            .all(|message| message.contains("ownserp token create <name>")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .all(|message| !message.contains("require_token")),
        "{messages:?}"
    );
    let later = crate::audit::capture::warnings_during(|| {
        let _view = live.current(start + Duration::from_secs(61));
    });
    assert!(
        later
            .iter()
            .filter_map(|fields| fields.get("message"))
            .any(|message| message.contains("no usable bearer token is left")),
        "{later:?}"
    );
    let with_static = LiveTokens::new(&path, vec!["deploy".to_owned()]);
    let quiet = crate::audit::capture::warnings_during(|| {
        let _view = with_static.current(start);
    });
    assert!(
        quiet
            .iter()
            .filter_map(|fields| fields.get("message"))
            .all(|message| !message.contains("no usable bearer token is left")),
        "{quiet:?}"
    );
}

#[test]
fn a_write_past_the_size_cap_is_refused_and_remove_repairs_an_oversized_store() {
    let scratch = ScratchDir::new("store-size-cap");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let entry = |index: usize| {
        format!(
            r#"{{"id":"{index:08x}","name":"t{index}","hash":"{}","createdAt":"2027-01-15T08:00:00Z","expiresAt":null,"revokedAt":null}}"#,
            "a".repeat(64)
        )
    };
    let entries: Vec<String> = (0..7_000).map(entry).collect();
    let oversized = format!(r#"{{"version":1,"tokens":[{}]}}"#, entries.join(","));
    assert!(oversized.len() as u64 > file::MAX_STORE_BYTES);
    assert!((oversized.len() as u64) < file::REPAIR_READ_CAP);
    std::fs::write(&path, &oversized).expect("hand edit");
    let error = TokenStore::load(&path).expect_err("too large to serve");
    assert!(
        error.to_string().contains("ownserp token remove"),
        "{error}"
    );
    let error = create_token(&path, "more", None, NOW, &[]).expect_err("no read either");
    assert!(error.to_string().contains("larger than"), "{error}");
    let error = revoke_token(&path, "t1", NOW).expect_err("a revoke grows the file");
    assert!(
        error.to_string().contains("ownserp token remove"),
        "{error}"
    );
    assert!(error.to_string().contains("1048576"), "{error}");
    assert_eq!(std::fs::read_to_string(&path).expect("store"), oversized);
    let removed = remove_token(&path, "t1").expect("remove shrinks it");
    assert_eq!(
        removed.map(|token| token.name().to_owned()),
        Some("t1".to_owned())
    );
    let text = std::fs::read_to_string(&path).expect("store");
    let store = file::parse_for_test(&path, &text).expect("parse");
    assert_eq!(store.tokens().len(), 6_999);
    assert!(store.find("t1").is_none());
}

#[test]
fn a_create_that_would_cross_the_size_cap_writes_nothing() {
    let scratch = ScratchDir::new("store-size-create");
    let path = store_in(&scratch);
    create(&path, "seed-0", None);
    let store_of = |count: usize| {
        let entries: Vec<String> = (0..count)
            .map(|index| {
                format!(
                    r#"{{"id":"{index:08x}","name":"t{index:05}","hash":"{}","createdAt":"2027-01-15T08:00:00Z","expiresAt":null,"revokedAt":null}}"#,
                    "b".repeat(64)
                )
            })
            .collect();
        file::parse_for_test(
            &path,
            &format!(r#"{{"version":1,"tokens":[{}]}}"#, entries.join(",")),
        )
        .expect("parse")
    };
    let length_of = |count: usize| {
        file::write_for_test(&path, &store_of(count), u64::MAX).expect("write");
        std::fs::metadata(&path).expect("store").len()
    };
    let (one, two) = (length_of(1), length_of(2));
    let entry = two - one;
    let fitting = (file::MAX_STORE_BYTES - (one - entry)) / entry;
    let count = usize::try_from(fitting).expect("count");
    assert!(length_of(count) <= file::MAX_STORE_BYTES);
    let before = std::fs::read(&path).expect("store");
    let error = create_token(&path, "more-1", None, NOW, &[]).expect_err("would cross the cap");
    assert!(error.to_string().contains("would grow to"), "{error}");
    assert!(
        error.to_string().contains("ownserp token remove"),
        "{error}"
    );
    assert_eq!(std::fs::read(&path).expect("store"), before);
    let error = file::write_for_test(&path, &store_of(count + 1), file::MAX_STORE_BYTES)
        .expect_err("past the cap");
    assert!(error.to_string().contains("would grow to"), "{error}");
}

#[cfg(unix)]
#[test]
fn the_first_write_into_a_folder_others_can_write_closes_the_folder() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = ScratchDir::new("store-first-write");
    let path = store_in(&scratch);
    let folder = path.parent().expect("folder").to_path_buf();
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o777)).expect("chmod");
    create(&path, "ci", None);
    let mode = std::fs::metadata(&folder)
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
    let foreign = Path::new("/tmp/ownserp-test-never-written.json");
    let shared = std::fs::metadata("/tmp").expect("stat");
    let is_foreign =
        std::os::unix::fs::MetadataExt::uid(&shared) != crate::file_safety::effective_uid();
    if is_foreign && crate::file_safety::writable_by_others(&shared) {
        let error = create_token(foreign, "ci", None, NOW, &[]).expect_err("another owner");
        assert!(error.to_string().contains("chmod 700"), "{error}");
        assert!(!foreign.exists(), "nothing was written");
    }
}

#[test]
fn a_name_shaped_like_an_id_is_refused_and_an_exact_id_wins_a_lookup() {
    let scratch = ScratchDir::new("store-id-names");
    let path = store_in(&scratch);
    let error = create_token(&path, "1a2b3c4d", None, NOW, &[]).expect_err("id-shaped");
    assert!(error.to_string().contains("shape of a token id"), "{error}");
    assert!(create_token(&path, "1a2b3c4g", None, NOW, &[]).is_ok());
    let hash = "a".repeat(64);
    let raw = |first_name: &str| {
        format!(
            r#"{{"version":1,"tokens":[{{"id":"0a1b2c3d","name":"{first_name}","hash":"{hash}","createdAt":"2027-01-15T08:00:00Z","expiresAt":null,"revokedAt":null}},{{"id":"9f8e7d6c","name":"second","hash":"{hash}","createdAt":"2027-01-15T08:00:00Z","expiresAt":null,"revokedAt":null}}]}}"#
        )
    };
    let skipping = file::parse_for_test(&path, &raw("9f8e7d6c")).expect("the good entry loads");
    assert_eq!(skipping.tokens().len(), 1);
    assert!(
        skipping
            .skipped()
            .all(|reason| reason.contains("shape of a token id"))
    );
    let store = file::parse_for_test(&path, &raw("first")).expect("parse");
    assert_eq!(
        store.find("9f8e7d6c").map(StoredToken::name),
        Some("second")
    );
    assert_eq!(store.find("first").map(StoredToken::id), Some("0a1b2c3d"));
}

#[test]
fn an_expiry_past_year_9999_is_refused() {
    let scratch = ScratchDir::new("store-far-future");
    let path = store_in(&scratch);
    let late = crate::utc::LATEST_RFC3339_SECS - 10 * DAY;
    let error = create_token(&path, "ci", Some(30), late, &[]).expect_err("past 9999");
    assert!(
        error.to_string().contains("9999-12-31T23:59:59Z"),
        "{error}"
    );
    assert!(!path.exists());
    let created = create_token(&path, "ci", Some(5), late, &[]).expect("inside 9999");
    let store = TokenStore::load(&path).expect("the store still reads");
    assert_eq!(
        store.find("ci").and_then(StoredToken::expires_at),
        created.entry().expires_at()
    );
}

#[cfg(unix)]
#[test]
fn a_change_that_changes_nothing_leaves_the_file_alone_and_stale_temporaries_go() {
    use std::os::unix::fs::MetadataExt;
    let scratch = ScratchDir::new("store-no-op");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    revoke_token(&path, "ci", NOW).expect("revoke");
    let inode = || std::fs::metadata(&path).expect("store").ino();
    let before = inode();
    assert!(matches!(
        revoke_token(&path, "ci", NOW + 1).expect("again"),
        Revocation::AlreadyRevoked(_)
    ));
    assert_eq!(
        revoke_token(&path, "nobody", NOW).expect("missing"),
        Revocation::NotFound
    );
    assert_eq!(remove_token(&path, "nobody").expect("missing"), None);
    assert_eq!(inode(), before, "a no-op change does not rewrite the store");
    let folder = path.parent().expect("folder");
    let stale = folder.join(".tokens.json.1.2.tmp");
    let fresh = folder.join(".tokens.json.3.4.tmp");
    let other = folder.join("notes.tmp");
    for file in [&stale, &fresh, &other] {
        std::fs::write(file, b"x").expect("leftover");
    }
    let old = std::time::SystemTime::now() - Duration::from_secs(120);
    std::fs::File::options()
        .write(true)
        .open(&stale)
        .expect("open")
        .set_modified(old)
        .expect("age it");
    create(&path, "ops", None);
    assert!(
        !stale.exists(),
        "a temporary older than a minute is removed"
    );
    assert!(
        fresh.exists(),
        "a fresh temporary may belong to a running writer"
    );
    assert!(other.exists());
}

#[test]
fn a_change_waits_for_the_store_write_lock() {
    let scratch = ScratchDir::new("store-write-lock");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let before = std::fs::read(&path).expect("store");
    let held = std::fs::OpenOptions::new()
        .write(true)
        .open(path.with_file_name(format!("{TOKEN_STORE_FILE}.lock")))
        .expect("lock file");
    held.lock().expect("hold the lock");
    let writer = std::thread::spawn({
        let path = path.clone();
        move || revoke_token(&path, "ci", NOW + 1)
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(!writer.is_finished(), "the revoke must wait for the lock");
    assert_eq!(std::fs::read(&path).expect("store"), before);
    held.unlock().expect("release");
    let outcome = writer.join().expect("writer").expect("revoke");
    assert!(matches!(outcome, Revocation::Revoked(_)), "{outcome:?}");
    assert_ne!(std::fs::read(&path).expect("store"), before);
}

#[test]
fn a_store_broken_before_the_first_check_still_reports_the_startup_copy_age() {
    let scratch = ScratchDir::new("store-live-startup-age");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let live = LiveTokens::new(&path, Vec::new());
    std::fs::write(&path, "{broken").expect("damage");
    let view = live.current(Instant::now() + Duration::from_secs(5));
    assert!(view.is_reload_failing);
    assert_eq!(view.store.tokens().len(), 1);
    assert!(
        view.last_good_age
            .is_some_and(|age| age >= Duration::from_secs(5)),
        "{:?}",
        view.last_good_age
    );
}

#[cfg(unix)]
#[test]
fn a_stat_error_other_than_not_found_is_a_failed_reload() {
    let scratch = ScratchDir::new("store-live-stat-error");
    let path = store_in(&scratch);
    let live = LiveTokens::new(&path, Vec::new());
    let start = Instant::now();
    let absent = live.current(start);
    assert!(!absent.is_reload_failing);
    std::fs::write(path.parent().expect("folder"), "not a folder").expect("block the folder");
    let blocked = live.current(start + Duration::from_secs(1));
    assert!(blocked.is_reload_failing);
    let at_startup = LiveTokens::new(&path, Vec::new()).current(start);
    assert!(at_startup.is_reload_failing);
}

#[cfg(unix)]
#[test]
fn a_permission_change_on_a_healthy_store_or_its_folder_is_noticed() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = ScratchDir::new("store-live-mode");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let folder = path.parent().expect("folder").to_path_buf();
    let live = LiveTokens::new(&path, Vec::new());
    let start = Instant::now();
    assert!(!live.current(start).is_reload_failing);
    let chmod = |target: &Path, mode: u32| {
        // Linux file times are coarse, so a change in the same tick keeps the old ctime.
        std::thread::sleep(Duration::from_millis(50));
        std::fs::set_permissions(target, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    chmod(&path, 0o644);
    let closed = live.current(start + Duration::from_secs(1));
    assert!(!closed.is_reload_failing);
    let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "the reload closes the file");
    chmod(&folder, 0o777);
    let closed = live.current(start + Duration::from_secs(3));
    assert!(!closed.is_reload_failing);
    let mode = std::fs::metadata(&folder)
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755, "the reload closes the folder");
}

#[test]
fn a_store_too_large_to_repair_names_a_way_out_other_than_remove() {
    let scratch = ScratchDir::new("store-repair-cap");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let padded = " ".repeat(usize::try_from(file::REPAIR_READ_CAP).expect("cap") + 1);
    std::fs::write(&path, padded).expect("hand edit");
    let error = remove_token(&path, "ci").expect_err("too large to edit");
    let text = error.to_string();
    assert!(text.contains("too large to edit"), "{text}");
    assert!(text.contains("ownserp token create"), "{text}");
    assert!(!text.contains("ownserp token remove"), "{text}");
}

#[test]
fn the_emptied_store_warning_names_the_tokens_that_still_work() {
    for (static_names, expected) in [
        (Vec::new(), "refuses every request"),
        (vec!["ops".to_owned()], "only a static token is accepted"),
    ] {
        let scratch = ScratchDir::new("store-emptied-warning");
        let path = store_in(&scratch);
        create(&path, "ci", None);
        let live = LiveTokens::new(&path, static_names);
        let start = Instant::now();
        assert_eq!(live.current(start).usable_store_tokens, 1);
        remove_token(&path, "ci").expect("remove");
        let warnings = crate::audit::capture::warnings_during(|| {
            let _view = live.current(start + Duration::from_secs(1));
        });
        let messages: Vec<&String> = warnings
            .iter()
            .filter_map(|fields| fields.get("message"))
            .collect();
        assert!(
            messages.iter().any(|message| message.contains(expected)),
            "{messages:?}"
        );
    }
}

#[test]
fn a_name_no_token_keeps_loses_its_run_once_answers() {
    let scratch = ScratchDir::new("store-forget-answers");
    let path = store_in(&scratch);
    let ledger = scratch.join("ledger");
    create(&path, "ci", None);
    create(&path, "ops", None);
    let answers = RunOnceStore::in_ledger_dir(&ledger);
    let now = SystemTime::now();
    let running = Duration::from_secs(60);
    for name in ["ci", "ops"] {
        let claimed = answers.claim(Some(name), "scrape", "token-0001", None, now, running);
        let Ok(Claim::Run(ticket)) = claimed else {
            panic!("the key of {name} must be free");
        };
        let body = CallToolResult::structured(json!({"answer": name}));
        answers.settle(ticket, &body);
    }
    let forget = |name: &str, static_names: &[String]| {
        TokenStore::load(&path)
            .expect("load")
            .forget_run_once_answers(name, &ledger, static_names, NOW)
            .expect("forget")
    };
    assert_eq!(forget("ci", &[]), 0, "an active token keeps them");
    remove_token(&path, "ci").expect("remove");
    assert_eq!(forget("ci", &["ci".to_owned()]), 0);
    assert_eq!(forget("ci", &[]), 1);
    let again = answers.claim(Some("ci"), "scrape", "token-0001", None, now, running);
    assert!(matches!(again, Ok(Claim::Run(_))), "{again:?}");
    drop(again);
    let kept = answers.claim(Some("ops"), "scrape", "token-0001", None, now, running);
    assert!(matches!(kept, Ok(Claim::Replay(_))), "{kept:?}");
    revoke_token(&path, "ops", NOW).expect("revoke");
    assert_eq!(forget("ops", &[]), 1, "a revoked token keeps nothing");
}
