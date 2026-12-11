//! Tests the start refusals, bearer token strength, and spend caps.
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "the helpers outside the test functions fail loudly on a value they did not expect"
)]

mod common;
#[path = "common/setting_loads.rs"]
mod setting_loads;

use std::path::Path;

use common::ScratchDir;
use ownserp_core::{Overrides, SettingSource, Settings};
use setting_loads::{SPEND_CAP_TOKEN, overrides, refusal_texts, row, strict, tolerant};

const SPEND_CAP_PROFILE: &str = "session_budget_credits = 500\n";

#[cfg(unix)]
fn write_private(path: &Path, body: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).expect("write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[test]
fn the_serve_checks_refuse_a_missing_token_on_every_bind_and_a_short_token() {
    let dir = ScratchDir::new("refusals");
    let base = overrides(&dir, SPEND_CAP_PROFILE);
    let open = strict(
        {
            let mut overrides = base.clone();
            overrides.http = Some(true);
            overrides.bind = Some("0.0.0.0:8777".to_owned());
            overrides
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect("settings");
    let refusals = open.serve_refusals();
    assert_eq!(refusals.len(), 1);
    assert!(
        refusals[0]
            .to_string()
            .contains("serve --http needs a bearer token on every bind")
    );

    let short = strict(
        {
            let mut overrides = base.clone();
            overrides.http = Some(true);
            overrides
        },
        &[("OWNSERP_BEARER_TOKENS", "ci:tiny-secret")],
    )
    .expect("settings");
    let refusals = short.serve_refusals();
    assert_eq!(refusals.len(), 1);
    let text = refusals[0].to_string();
    assert!(
        text.contains("bearer token ci is shorter than 32"),
        "{text}"
    );
    assert!(!text.contains("tiny-secret"), "{text}");

    let required = strict(
        {
            let mut overrides = base.clone();
            overrides.http = Some(true);
            overrides
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect("settings");
    let refusals = required.serve_refusals();
    assert_eq!(refusals.len(), 1);
    let text = refusals[0].to_string();
    assert!(
        text.contains("serve --http needs a bearer token on every bind"),
        "{text}"
    );
    assert!(text.contains("ownserp token create <name>"), "{text}");
    assert!(
        text.contains("the stdio transport (ownserp serve without --http) needs no token"),
        "{text}"
    );
    assert!(!text.contains("require_token"), "{text}");

    let stdio = strict(base, &[("OWNSERP_BEARER_TOKENS", "ci:tiny-secret")]).expect("settings");
    assert!(stdio.serve_refusals().is_empty());

    let ipv6_loopback = || {
        let mut overrides = overrides(&dir, SPEND_CAP_PROFILE);
        overrides.http = Some(true);
        overrides.bind = Some("[::1]:8777".to_owned());
        overrides
    };
    let tokenless = strict(ipv6_loopback(), &[("SERPER_API_KEY", "test-key")]).expect("settings");
    let refusals = refusal_texts(&tokenless);
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert!(
        refusals[0].contains("needs a bearer token on every bind"),
        "{refusals:?}"
    );
    let with_token = strict(
        ipv6_loopback(),
        &[("SERPER_API_KEY", "test-key"), SPEND_CAP_TOKEN],
    )
    .expect("settings");
    assert!(with_token.serve_refusals().is_empty());
}

#[test]
fn a_non_ascii_bearer_token_is_refused_at_startup() {
    let dir = ScratchDir::new("non-ascii-token");
    let token = format!("ci:{}", "é".repeat(32));
    let settings = strict(
        {
            let mut built = overrides(&dir, "");
            built.http = Some(true);
            built
        },
        &[("OWNSERP_BEARER_TOKENS", token.as_str())],
    )
    .expect("settings");
    let refusals = settings.serve_refusals();
    assert_eq!(refusals.len(), 1);
    let text = refusals[0].to_string();
    assert!(text.contains("0x21"), "{text}");
    assert!(text.contains("bearer token ci"), "{text}");
}

#[cfg(unix)]
#[test]
fn a_token_file_ranks_above_the_token_variable() {
    let dir = ScratchDir::new("token-file");
    let file = dir.join("tokens");
    write_private(
        &file,
        "# deploy tokens\n\nci:cccccccccccccccccccccccccccccccccccc\nops:dddddddddddddddddddddddddddddddd, web:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\n",
        0o600,
    );
    let env = [
        ("SERPER_API_KEY", "test-key"),
        (
            "OWNSERP_BEARER_TOKENS",
            "env:ffffffffffffffffffffffffffffffffffff",
        ),
    ];
    let settings = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(file.clone());
            built
        },
        &env,
    )
    .expect("settings");
    let names: Vec<&str> = settings
        .bearer_tokens()
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["ci", "ops", "web"]);
    assert_eq!(settings.bearer_token_file(), Some(file.as_path()));
    assert_eq!(settings.source("bearer_tokens"), SettingSource::File);
    assert_eq!(settings.source("bearer_token_file"), SettingSource::Flag);

    let file_text = file.display().to_string();
    let from_env = strict(
        overrides(&dir, ""),
        &[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_BEARER_TOKEN_FILE", file_text.as_str()),
            (
                "OWNSERP_BEARER_TOKENS",
                "env:ffffffffffffffffffffffffffffffffffff",
            ),
        ],
    )
    .expect("settings");
    assert_eq!(from_env.bearer_tokens().len(), 3);
    assert_eq!(
        from_env.source("bearer_token_file"),
        SettingSource::Environment
    );
}

#[cfg(unix)]
#[test]
fn a_shared_or_linked_token_file_is_refused() {
    let dir = ScratchDir::new("token-file-refused");
    let file = dir.join("tokens");
    write_private(&file, "ci:cccccccccccccccccccccccccccccccccccc\n", 0o640);
    let error = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(file.clone());
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect_err("group readable");
    let text = error.to_string();
    assert!(text.contains("--bearer-token-file"), "{text}");
    assert!(text.contains("chmod 600"), "{text}");
    assert!(!text.contains("cccccccc"), "{text}");

    write_private(&file, "ci:cccccccccccccccccccccccccccccccccccc\n", 0o600);
    let link = dir.join("tokens-link");
    std::os::unix::fs::symlink(&file, &link).expect("link");
    let error = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(link);
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect_err("symlink");
    assert!(error.to_string().contains("symbolic link"), "{error}");

    write_private(
        &file,
        "ci:cccccccccccccccccccccccccccccccccccc\nnaked-secret\n",
        0o600,
    );
    let error = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(file);
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect_err("bad entry");
    let text = error.to_string();
    assert!(text.contains("entry 2 has no name"), "{text}");
    assert!(!text.contains("naked-secret"), "{text}");

    let missing = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(dir.join("absent"));
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect_err("missing");
    assert!(missing.to_string().contains("cannot be read"), "{missing}");
}

#[test]
fn two_names_with_one_token_are_refused_without_echoing_it() {
    let dir = ScratchDir::new("duplicate-secret");
    let error = strict(
        overrides(&dir, ""),
        &[(
            "OWNSERP_BEARER_TOKENS",
            "ci:gggggggggggggggggggggggggggggggggggg,ops:gggggggggggggggggggggggggggggggggggg",
        )],
    )
    .expect_err("duplicate secret");
    let text = error.to_string();
    assert!(text.contains("gives ops the same token as ci"), "{text}");
    assert!(!text.contains("gggggggg"), "{text}");
}

#[test]
fn the_removed_require_token_key_is_refused_and_its_variable_is_named_without_a_replacement() {
    let dir = ScratchDir::new("require-token-removed");
    let http = |body: &str| {
        let mut built = overrides(&dir, body);
        built.http = Some(true);
        built
    };
    for body in ["require_token = true\n", "require_token = false\n"] {
        let error = strict(http(body), &[]).expect_err("the removed key is refused");
        assert_eq!(error.code(), "ownserp.config_error");
        let text = error.to_string();
        assert!(
            text.contains("sets require_token, which is removed because serve --http now requires a bearer token on every bind"),
            "{text}"
        );
        assert!(text.contains("ownserp token create <name>"), "{text}");
    }
    let ignored = strict(http(""), &[("OWNSERP_REQUIRE_TOKEN", "false")]).expect("settings");
    assert_eq!(
        ignored.removed_variables(),
        vec![("OWNSERP_REQUIRE_TOKEN".to_owned(), None)]
    );
    let refusals = refusal_texts(&ignored);
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert!(
        refusals[0].contains("needs a bearer token on every bind"),
        "{refusals:?}"
    );
    let rows = ignored.describe();
    assert!(rows.iter().all(|row| row.name != "require_token"));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenSet {
    None,
    Variable,
    File,
    FileAndVariable,
    EmptyFile,
    FailedFile,
}

#[cfg(unix)]
#[test]
fn every_token_set_meets_every_bind() {
    const TOKEN: &str = "ci:hhhhhhhh-0918273645AKBLCMDNEOFPGQHR";
    for set in [
        TokenSet::None,
        TokenSet::Variable,
        TokenSet::File,
        TokenSet::FileAndVariable,
        TokenSet::EmptyFile,
        TokenSet::FailedFile,
    ] {
        for bind in ["127.0.0.1:8777", "0.0.0.0:8777"] {
            let dir = ScratchDir::new(&format!("token-set-{set:?}-{}", bind.len()));
            let file = dir.join("tokens");
            match set {
                TokenSet::File | TokenSet::FileAndVariable => {
                    write_private(&file, &format!("{TOKEN}\n"), 0o600);
                }
                TokenSet::EmptyFile => write_private(&file, "# none yet\n", 0o600),
                TokenSet::FailedFile => write_private(&file, &format!("{TOKEN}\n"), 0o644),
                TokenSet::None | TokenSet::Variable => {}
            }
            let mut env = vec![("SERPER_API_KEY", "test-key")];
            if matches!(set, TokenSet::Variable | TokenSet::FileAndVariable) {
                env.push((
                    "OWNSERP_BEARER_TOKENS",
                    "env:iiiiiiii-0918273645AKBLCMDNEOFPGQHR",
                ));
            }
            let uses_file = !matches!(set, TokenSet::None | TokenSet::Variable);
            let (settings, problems) = tolerant(
                {
                    let mut built = overrides(&dir, SPEND_CAP_PROFILE);
                    built.http = Some(true);
                    built.bind = Some(bind.to_owned());
                    built.bearer_token_file = uses_file.then(|| file.clone());
                    built
                },
                &env,
            );
            let label = format!("{set:?} {bind}");
            assert_eq!(
                problems.len(),
                usize::from(set == TokenSet::FailedFile),
                "{label}: {problems:?}"
            );
            let has_tokens = matches!(
                set,
                TokenSet::Variable | TokenSet::File | TokenSet::FileAndVariable
            );
            assert_eq!(settings.bearer_tokens().is_empty(), !has_tokens, "{label}");
            if set == TokenSet::FileAndVariable {
                let names: Vec<&str> = settings
                    .bearer_tokens()
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect();
                assert_eq!(names, ["ci"], "{label}");
            }
            let rows = settings.describe();
            let note = row(&rows, "bearer_tokens").note.clone();
            assert_eq!(
                note.is_some(),
                set == TokenSet::FileAndVariable,
                "{label}: {note:?}"
            );
            let refusals: Vec<String> = settings
                .serve_refusals()
                .iter()
                .map(ToString::to_string)
                .collect();
            let expect_refusal = !has_tokens;
            assert_eq!(
                refusals.len(),
                usize::from(expect_refusal),
                "{label}: {refusals:?}"
            );
            for refusal in &refusals {
                assert_eq!(
                    refusal.contains("set OWNSERP_BEARER_TOKENS"),
                    !uses_file,
                    "{label}: {refusal}"
                );
                assert!(
                    refusal.contains("ownserp token create"),
                    "{label}: {refusal}"
                );
                assert!(!refusal.contains("require_token"), "{label}: {refusal}");
            }
            let rendered = format!("{rows:?}{refusals:?}{problems:?}");
            assert!(!rendered.contains("hhhhhhhh"), "{label}");
            assert!(!rendered.contains("iiiiiiii"), "{label}");
        }
    }
}

fn open_bind(dir: &Path, profile_body: &str) -> Overrides {
    let mut built = overrides(dir, profile_body);
    built.http = Some(true);
    built.bind = Some("0.0.0.0:8777".to_owned());
    built
}

#[test]
fn spend_cap_an_open_bind_without_a_budget_is_refused_with_every_way_to_set_one() {
    let dir = ScratchDir::new("spend-cap-refused");
    let settings = strict(
        open_bind(&dir, ""),
        &[("SERPER_API_KEY", "test-key"), SPEND_CAP_TOKEN],
    )
    .expect("settings");
    let refusals: Vec<String> = settings
        .serve_refusals()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let refusal = &refusals[0];
    for expected in [
        "bind 0.0.0.0:8777 reaches beyond this machine, so the server needs a spending cap",
        "set the session_budget_credits profile key to the most credits all callers may spend together",
        "the per_call_credit_ceiling profile key to cap one call",
        "ownserp doctor --http --bind 0.0.0.0:8777",
        "a loopback bind such as 127.0.0.1:8777 may run uncapped with a warning",
    ] {
        assert!(refusal.contains(expected), "{expected}: {refusal}");
    }
    assert!(!refusal.contains("jjjjjjjj"), "{refusal}");
    assert!(
        !refusal.contains("OWNSERP_SESSION_BUDGET_CREDITS"),
        "{refusal}"
    );
    assert!(
        !refusal.contains("OWNSERP_PER_CALL_CREDIT_CEILING"),
        "{refusal}"
    );
}

#[test]
fn spend_cap_an_open_bind_reports_every_problem_together() {
    let dir = ScratchDir::new("spend-cap-all");
    let settings = strict(
        open_bind(&dir, "per_call_credit_ceiling = 100\n"),
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect("settings");
    assert_eq!(
        row(&settings.describe(), "per_call_credit_ceiling").value,
        "100"
    );
    let refusals: Vec<String> = settings
        .serve_refusals()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(refusals.len(), 2, "{refusals:?}");
    assert!(
        refusals[0].contains("serve --http needs a bearer token on every bind"),
        "{refusals:?}"
    );
    assert!(
        refusals[1].contains("the server needs a spending cap"),
        "{refusals:?}"
    );
}

#[test]
fn spend_cap_a_budget_in_the_profile_lets_an_open_bind_serve() {
    let dir = ScratchDir::new("spend-cap-sources");
    let from_profile = strict(
        open_bind(&dir, SPEND_CAP_PROFILE),
        &[("SERPER_API_KEY", "test-key"), SPEND_CAP_TOKEN],
    )
    .expect("settings");
    assert!(from_profile.serve_refusals().is_empty());
    let warning = from_profile.per_call_ceiling_warning().expect("warning");
    assert!(
        warning.contains("set the per_call_credit_ceiling profile key"),
        "{warning}"
    );

    let with_ceiling = strict(
        open_bind(
            &dir,
            "session_budget_credits = 500\nper_call_credit_ceiling = 100\n",
        ),
        &[("SERPER_API_KEY", "test-key"), SPEND_CAP_TOKEN],
    )
    .expect("settings");
    assert!(with_ceiling.serve_refusals().is_empty());
    assert!(with_ceiling.per_call_ceiling_warning().is_none());
    assert_eq!(
        row(&with_ceiling.describe(), "per_call_credit_ceiling").value,
        "100"
    );
}

#[test]
fn spend_cap_a_loopback_bind_and_stdio_may_run_uncapped() {
    let dir = ScratchDir::new("spend-cap-loopback");
    for bind in ["127.0.0.1:8777", "[::1]:8777", "localhost:8777"] {
        let loopback = strict(
            {
                let mut built = overrides(&dir, "");
                built.http = Some(true);
                built.bind = Some(bind.to_owned());
                built
            },
            &[("SERPER_API_KEY", "test-key"), SPEND_CAP_TOKEN],
        )
        .expect("settings");
        assert!(loopback.serve_refusals().is_empty(), "{bind}");
        assert!(!loopback.spending_is_capped(), "{bind}");
        assert!(loopback.per_call_ceiling_warning().is_none(), "{bind}");
    }
    let stdio = strict(
        {
            let mut built = overrides(&dir, "");
            built.bind = Some("0.0.0.0:8777".to_owned());
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect("settings");
    assert!(stdio.serve_refusals().is_empty());
    assert!(stdio.per_call_ceiling_warning().is_none());
}

#[test]
fn review_a_loopback_bind_with_an_outside_host_needs_a_budget_beside_the_token() {
    let dir = ScratchDir::new("review-reach");
    let loopback = |body: &str| {
        let mut built = overrides(&dir, body);
        built.http = Some(true);
        built.bind = Some("127.0.0.1:8777".to_owned());
        built
    };
    let named = "OWNSERP_ALLOWED_HOSTS names the host search.example.com";
    let pairs = [("OWNSERP_ALLOWED_HOSTS", "localhost,search.example.com")];
    let settings = strict(loopback(""), &pairs).expect("settings");
    let refusals = refusal_texts(&settings);
    assert_eq!(refusals.len(), 2, "{refusals:?}");
    assert!(
        refusals[0].contains("serve --http needs a bearer token on every bind"),
        "{refusals:?}"
    );
    assert!(refusals[1].contains(named), "{refusals:?}");
    assert!(
        refusals[1].contains("the server needs a spending cap"),
        "{refusals:?}"
    );
    let mut ready = pairs.to_vec();
    ready.push(SPEND_CAP_TOKEN);
    let settings = strict(loopback(SPEND_CAP_PROFILE), &ready).expect("settings");
    assert!(refusal_texts(&settings).is_empty());
    assert!(settings.per_call_ceiling_warning().is_some());
    let local_hosts = strict(
        loopback(""),
        &[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_ALLOWED_HOSTS", "localhost:8777,127.0.0.1,[::1]"),
            SPEND_CAP_TOKEN,
        ],
    )
    .expect("settings");
    assert!(refusal_texts(&local_hosts).is_empty());
}

#[test]
fn the_removed_trusted_proxies_setting_never_changes_the_access_rules() {
    let dir = ScratchDir::new("removed-proxies");
    let settings = strict(
        {
            let mut built = overrides(&dir, "");
            built.http = Some(true);
            built.bind = Some("127.0.0.1:8777".to_owned());
            built
        },
        &[("OWNSERP_TRUSTED_PROXIES", "10.0.0.0/8"), SPEND_CAP_TOKEN],
    )
    .expect("settings");
    assert!(refusal_texts(&settings).is_empty());
    assert!(settings.per_call_ceiling_warning().is_none());
    assert_eq!(
        settings.removed_variables(),
        vec![("OWNSERP_TRUSTED_PROXIES".to_owned(), None)]
    );
    let error = strict(overrides(&dir, "trusted_proxies = [\"10.0.0.0/8\"]\n"), &[])
        .expect_err("the removed profile key is refused");
    let text = error.to_string();
    assert!(text.contains("trusted_proxies"), "{text}");
    assert!(text.contains("delete the key"), "{text}");
}

#[test]
fn review_a_bearer_token_with_few_distinct_characters_is_refused() {
    let dir = ScratchDir::new("review-weak-token");
    let nine = "abcdefghi".repeat(7);
    let ten = "0918273645AKBLCMDNEOFPGQHRxwyvzu";
    let weak = format!("ci:{nine}");
    let strong = format!("ci:{ten}");
    let http = || {
        let mut built = overrides(&dir, "");
        built.http = Some(true);
        built
    };
    let refusals = refusal_texts(
        &strict(http(), &[("OWNSERP_BEARER_TOKENS", weak.as_str())]).expect("settings"),
    );
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let text = &refusals[0];
    assert!(
        text.contains("bearer token ci has fewer than 10 distinct characters"),
        "{text}"
    );
    assert!(text.contains("openssl rand -base64 48"), "{text}");
    assert!(!text.contains(&nine), "{text}");
    let accepted = strict(http(), &[("OWNSERP_BEARER_TOKENS", strong.as_str())]).expect("settings");
    assert!(refusal_texts(&accepted).is_empty());
}

fn token_refusals(dir: &ScratchDir, token: &str) -> Vec<String> {
    let entry = format!("ci:{token}");
    let settings = strict(
        {
            let mut built = overrides(dir, "");
            built.http = Some(true);
            built
        },
        &[("OWNSERP_BEARER_TOKENS", entry.as_str())],
    )
    .expect("settings");
    refusal_texts(&settings)
}

#[test]
fn review_a_bearer_token_that_repeats_one_block_is_refused() {
    let dir = ScratchDir::new("review-repeated-token");
    for (token, period) in [
        ("0123456789".repeat(4), 10),
        ("Xk9#mQ2$vL".repeat(4), 10),
        ("Rk7#pW2$xN4@".repeat(3), 12),
        (format!("{}Rk7#pW2$xN4", "Rk7#pW2$xN4@".repeat(2)), 12),
    ] {
        let refusals = token_refusals(&dir, &token);
        assert_eq!(refusals.len(), 1, "{token}: {refusals:?}");
        let text = &refusals[0];
        assert!(
            text.contains(&format!(
                "bearer token ci repeats one block of {period} characters"
            )),
            "{text}"
        );
        assert!(text.contains("openssl rand -base64 48"), "{text}");
        assert!(!text.contains(&token), "{text}");
    }
}

#[test]
fn review_a_bearer_token_with_a_sequential_run_is_refused() {
    let dir = ScratchDir::new("review-run-token");
    for token in [
        "abcdefghijklmnopqrstuvwxyz012345",
        "Q7#mK2$pL9@nR4!bzyxwvutsW6&cT8^d",
        "Q7#mK2$pL9@nR4!b01234567W6&cT8^d",
        "Q7#mK2$pL9@nR4!bHGFEDCBAW6&cT8^d",
    ] {
        let refusals = token_refusals(&dir, token);
        assert_eq!(refusals.len(), 1, "{token}: {refusals:?}");
        let text = &refusals[0];
        assert!(
            text.contains("bearer token ci has a run of 8 or more consecutive characters"),
            "{text}"
        );
        assert!(text.contains("openssl rand -base64 48"), "{text}");
        assert!(!text.contains(token), "{text}");
    }
    for token in [
        "Q7#mK2$pL9@nR4!babcdefgW6&cT8^dX",
        "Q7#mK2$pL9@nR4!bgfedcbaW6&cT8^dX",
        "aaaaaaaaQ7#mK2$pL9@nR4!bW6&cT8^d",
    ] {
        assert!(token_refusals(&dir, token).is_empty(), "{token}");
    }
}

#[test]
fn review_a_per_call_ceiling_alone_leaves_spending_uncapped() {
    let dir = ScratchDir::new("review-ceiling-only");
    let ceiling_only =
        strict(overrides(&dir, "per_call_credit_ceiling = 10\n"), &[]).expect("settings");
    assert_eq!(
        row(&ceiling_only.describe(), "per_call_credit_ceiling").value,
        "10"
    );
    assert!(!ceiling_only.spending_is_capped());
    assert!(Settings::UNCAPPED_SPEND_WARNING.contains("session_budget_credits"));
    let budget = strict(overrides(&dir, SPEND_CAP_PROFILE), &[]).expect("settings");
    assert!(budget.spending_is_capped());
}
