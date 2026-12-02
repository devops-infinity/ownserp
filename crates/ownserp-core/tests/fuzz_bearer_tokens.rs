#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a fuzz property fails loudly on any value it did not expect"
)]

#[path = "../src/ledger/scratch.rs"]
mod scratch;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use ownserp_core::{Error, Overrides, Settings};
use proptest::prelude::*;
use scratch::ScratchDir;
use secrecy::ExposeSecret;

const CASES: u32 = 2500;
const TOKENS: &str = "OWNSERP_BEARER_TOKENS";
const TOKEN_FILE: &str = "OWNSERP_BEARER_TOKEN_FILE";

static SCRATCH: LazyLock<ScratchDir> = LazyLock::new(|| {
    let dir = ScratchDir::new("fuzz-bearer-tokens");
    std::fs::write(dir.join("profile.toml"), "").expect("profile");
    dir
});

fn overrides(dir: &Path) -> Overrides {
    Overrides {
        profile: Some(dir.join("profile.toml")),
        ledger_dir: Some(dir.join("ledger")),
        ..Overrides::default()
    }
}

fn environment(variable: &'static str, raw: String) -> impl Fn(&str) -> Option<String> {
    move |name| {
        if name == "SERPER_API_KEY" {
            Some("fuzz-key".to_owned())
        } else if name == variable {
            Some(raw.clone())
        } else {
            None
        }
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, bytes).expect("token file");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).expect("token file");
}

fn token_file(label: &str) -> PathBuf {
    SCRATCH.join(format!("tokens-{label}"))
}

fn secret_token(index: usize) -> impl Strategy<Value = String> {
    "[A-Za-z0-9!@#$%^&*_+=./~:-]{12,40}".prop_map(move |body| format!("T{index}x{body}"))
}

fn valid_name() -> impl Strategy<Value = String> {
    "[a-z0-9_-]{1,32}"
}

fn any_name() -> impl Strategy<Value = String> {
    prop_oneof![
        6 => valid_name(),
        1 => Just(String::new()),
        1 => "[a-z]{33,40}",
        1 => "[A-Z][a-z]{0,5}",
        1 => "[a-z]{1,4} [a-z]{1,4}",
        1 => "[\\x{e9}\\x{4e00}-\\x{4e10}]{1,4}",
    ]
}

#[derive(Debug, Clone)]
enum Entry {
    Named(String, usize),
    Bare(usize),
    EmptyToken(String),
    Blank,
}

fn entry() -> impl Strategy<Value = Entry> {
    prop_oneof![
        8 => (any_name(), 0usize..4).prop_map(|(name, token)| Entry::Named(name, token)),
        1 => (0usize..4).prop_map(Entry::Bare),
        1 => any_name().prop_map(Entry::EmptyToken),
        1 => Just(Entry::Blank),
    ]
}

fn mixed_list() -> impl Strategy<Value = (Vec<String>, String)> {
    (
        (
            secret_token(0),
            secret_token(1),
            secret_token(2),
            secret_token(3),
        ),
        prop::collection::vec((entry(), "[ \t]{0,2}"), 1..8),
    )
        .prop_map(|((first, second, third, fourth), entries)| {
            let pool = vec![first, second, third, fourth];
            let parts: Vec<String> = entries
                .into_iter()
                .map(|(entry, pad)| match entry {
                    Entry::Named(name, token) => {
                        format!("{pad}{name}{pad}:{pad}{}{pad}", pool[token])
                    }
                    Entry::Bare(token) => format!("{pad}{}", pool[token]),
                    Entry::EmptyToken(name) => format!("{name}:{pad}"),
                    Entry::Blank => pad,
                })
                .collect();
            (pool, parts.join(","))
        })
}

fn unique_list() -> impl Strategy<Value = Vec<(String, String)>> {
    prop::collection::vec((valid_name(), "[A-Za-z0-9!@#$%^&*_+=./~:-]{1,40}"), 1..8).prop_map(
        |pairs| {
            let mut kept: Vec<(String, String)> = Vec::new();
            for (index, (name, body)) in pairs.into_iter().enumerate() {
                if kept.iter().all(|(known, _)| *known != name) {
                    kept.push((name, format!("T{index}x{body}")));
                }
            }
            kept
        },
    )
}

fn texts_shown(
    settings: &Settings,
    problems: &[String],
    strict: &Result<Settings, Error>,
) -> Vec<String> {
    let mut shown: Vec<String> = problems.to_vec();
    for row in settings.describe() {
        shown.push(row.value);
        shown.extend(row.note);
    }
    for refusal in settings.serve_refusals() {
        shown.push(refusal.to_string());
        shown.push(refusal.to_json().to_string());
    }
    if let Err(error) = strict {
        shown.push(error.to_string());
        shown.push(error.to_json().to_string());
    }
    shown
}

fn assert_no_token(shown: &[String], pool: &[String]) -> Result<(), TestCaseError> {
    for text in shown {
        for token in pool {
            prop_assert!(!text.contains(token.as_str()), "a token reached {text:?}");
        }
    }
    Ok(())
}

fn assert_round_trip(settings: &Settings, pairs: &[(String, String)]) -> Result<(), TestCaseError> {
    let loaded: Vec<(String, String)> = settings
        .bearer_tokens()
        .iter()
        .map(|(name, token)| (name.clone(), token.expose_secret().to_owned()))
        .collect();
    prop_assert_eq!(loaded, pairs.to_vec());
    Ok(())
}

fn http_overrides() -> Overrides {
    Overrides {
        http: Some(true),
        bind: Some("0.0.0.0:8777".to_owned()),
        ..overrides(&SCRATCH)
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn any_variable_text_loads_without_panic(raw in "(?s).{0,200}") {
        let tolerant = Settings::load_tolerant_with(http_overrides(), environment(TOKENS, raw.clone()));
        prop_assert!(tolerant.is_ok());
        match Settings::load_with(http_overrides(), environment(TOKENS, raw)) {
            Ok(_) | Err(Error::Config(_)) => {}
            Err(other) => prop_assert!(false, "unexpected error kind: {other:?}"),
        }
    }

    #[test]
    fn a_problem_never_echoes_a_token_from_the_variable((pool, raw) in mixed_list()) {
        let (settings, problems) =
            Settings::load_tolerant_with(http_overrides(), environment(TOKENS, raw.clone())).unwrap();
        let strict = Settings::load_with(http_overrides(), environment(TOKENS, raw));
        assert_no_token(&texts_shown(&settings, &problems, &strict), &pool)?;
    }

    #[test]
    fn a_valid_variable_list_round_trips_its_names(pairs in unique_list(), spaced in any::<bool>()) {
        let separator = if spaced { " , " } else { "," };
        let raw = pairs
            .iter()
            .map(|(name, token)| format!("{name}:{token}"))
            .collect::<Vec<_>>()
            .join(separator);
        let settings = Settings::load_with(overrides(&SCRATCH), environment(TOKENS, raw)).unwrap();
        assert_round_trip(&settings, &pairs)?;
    }

    #[test]
    fn any_token_file_bytes_load_without_panic_or_echo(
        bytes in prop::collection::vec(any::<u8>(), 0..400),
        (pool, raw) in mixed_list(),
        as_lines in any::<bool>(),
    ) {
        let path = token_file("bytes");
        let body = if as_lines { raw.replace(',', "\n").into_bytes() } else { bytes };
        write_private(&path, &body);
        let file = path.display().to_string();
        let (settings, problems) =
            Settings::load_tolerant_with(http_overrides(), environment(TOKEN_FILE, file.clone())).unwrap();
        let strict = Settings::load_with(http_overrides(), environment(TOKEN_FILE, file));
        if let Err(error) = &strict {
            prop_assert!(matches!(error, Error::Config(_)), "unexpected error kind: {error:?}");
        }
        assert_no_token(&texts_shown(&settings, &problems, &strict), &pool)?;
    }

    #[test]
    fn a_valid_token_file_round_trips_its_names(
        pairs in unique_list(),
        comments in prop::collection::vec("#[^\n]{0,20}", 0..3),
    ) {
        let path = token_file("round-trip");
        let mut body = comments.join("\n");
        for (name, token) in &pairs {
            body.push_str(&format!("\n  {name}:{token}  \n\n"));
        }
        write_private(&path, body.as_bytes());
        let settings = Settings::load_with(
            overrides(&SCRATCH),
            environment(TOKEN_FILE, path.display().to_string()),
        )
        .unwrap();
        assert_round_trip(&settings, &pairs)?;
    }
}
