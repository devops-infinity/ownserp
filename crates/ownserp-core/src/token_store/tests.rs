use std::time::{Duration, Instant};

use super::*;
use crate::scratch_dir::ScratchDir;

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
    let secret = token.rsplit('_').next().expect("secret");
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
fn a_symlinked_shared_or_exposed_store_is_refused() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let scratch = ScratchDir::new("store-refusals");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let link = path.with_file_name("linked.json");
    symlink(&path, &link).expect("link");
    let error = TokenStore::load(&link).expect_err("a link is refused");
    assert!(error.to_string().contains("is a symbolic link"), "{error}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
    let error = TokenStore::load(&path).expect_err("a shared file is refused");
    assert!(error.to_string().contains("chmod 600"), "{error}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let folder = path.parent().expect("folder");
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o777)).expect("chmod");
    let error = TokenStore::load(&path).expect_err("a writable folder is refused");
    assert!(error.to_string().contains("chmod 700"), "{error}");
    let error = create_token(&path, "ops", None, NOW, &[]).expect_err("no write either");
    assert!(error.to_string().contains("chmod 700"), "{error}");
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    assert_eq!(TokenStore::load(&path).expect("load").tokens().len(), 1);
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
    assert_eq!(store.name_clash(["deploy", "ci"]), Some("ci".to_owned()));
    assert_eq!(store.name_clash(["deploy"]), None);
}

#[test]
fn revoke_and_remove_find_a_token_by_id_or_name() {
    let scratch = ScratchDir::new("store-revoke");
    let path = store_in(&scratch);
    let ci = create(&path, "ci", None);
    create(&path, "ops", None);
    let revoked = revoke_token(&path, ci.entry().id(), NOW + 5).expect("revoke");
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
fn a_malformed_store_is_refused_with_its_reason() {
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
    for (tokens, version, expected) in [
        (good.clone(), 2, "is version 2"),
        (format!("{good},{good}"), 1, "holds the id 0a1b2c3d twice"),
        (
            entry("0A1B2C3D", "ci", &hash, "2027-01-15T08:00:00Z"),
            1,
            "8 lowercase hex",
        ),
        (
            entry("0a1b2c3d", "CI", &hash, "2027-01-15T08:00:00Z"),
            1,
            "a-z, 0-9",
        ),
        (
            entry("0a1b2c3d", "ci", &"A".repeat(64), "2027-01-15T08:00:00Z"),
            1,
            "64 lowercase hex",
        ),
        (entry("0a1b2c3d", "ci", &hash, "yesterday"), 1, "createdAt"),
    ] {
        let error = parse(&tokens, version).expect_err("refused");
        assert!(error.to_string().contains(expected), "{expected}: {error}");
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
    let ci = create(&path, "ci", None);
    let live = LiveTokens::new(&path, Vec::new());
    let start = Instant::now();
    let token = secret_of(&ci);
    let verdict = |at: Duration| live.current(start + at).verify(&token, NOW);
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
            .verify(&secret_of(&ops), NOW),
        StoreVerdict::Accepted(Arc::from("ops"))
    );
    std::fs::write(&path, "{broken").expect("damage");
    let kept = live.current(start + Duration::from_secs(3));
    assert_eq!(kept.tokens().len(), 2, "the last good copy stays in use");
    std::fs::remove_file(&path).expect("remove");
    assert!(live.current(start + Duration::from_secs(4)).is_empty());
}

#[test]
fn a_live_store_refuses_a_reload_whose_name_clashes_with_a_static_token() {
    let scratch = ScratchDir::new("store-live-clash");
    let path = store_in(&scratch);
    create(&path, "ci", None);
    let live = LiveTokens::new(&path, vec!["deploy".to_owned()]);
    let start = Instant::now();
    assert_eq!(live.current(start).tokens().len(), 1);
    create(&path, "deploy", None);
    assert_eq!(
        live.current(start + Duration::from_secs(1)).tokens().len(),
        1,
        "the clashing copy is not loaded"
    );
}
