use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};

use super::resolve::{Resolver, non_empty_env};
use super::{BEARER_TOKEN_FILE_ENV, BEARER_TOKENS_ENV, SettingSource};
use crate::error::Result;
use crate::file_safety::read_private_text;
use crate::token_store::{MAX_TOKEN_NAME_CHARS, valid_token_name};

const MAX_BEARER_FILE_BYTES: u64 = 64 * 1024;
const MIN_BEARER_TOKEN_CHARS: usize = 32;
const MIN_BEARER_TOKEN_DISTINCT_CHARS: usize = 10;
const MAX_BEARER_TOKEN_RUN: usize = 8;

type BearerTokens = Vec<(String, SecretString)>;

pub(super) fn bearer_tokens(
    resolver: &mut Resolver<'_>,
    is_http: bool,
    flag_file: Option<PathBuf>,
    env: &impl Fn(&str) -> Option<String>,
) -> (Option<PathBuf>, BearerTokens) {
    let env_file = non_empty_env(env, BEARER_TOKEN_FILE_ENV).map(PathBuf::from);
    let label_base = if flag_file.is_some() {
        "--bearer-token-file"
    } else {
        BEARER_TOKEN_FILE_ENV
    };
    let file = resolver.choose("bearer_token_file", flag_file, env_file, None);
    if let Some(path) = file {
        resolver.record("bearer_tokens", SettingSource::File);
        let label = format!("{label_base} {}", path.display());
        let tokens = match read_token_file(&path, &label) {
            Ok(raw) => usable_tokens(resolver, is_http, &label, &raw),
            Err(error) => {
                resolver.skip(format!(
                    "{}; no token was read from it",
                    error.problem_text()
                ));
                Vec::new()
            }
        };
        return (Some(path), tokens);
    }
    let Some(raw) = non_empty_env(env, BEARER_TOKENS_ENV) else {
        resolver.record("bearer_tokens", SettingSource::Default);
        return (None, Vec::new());
    };
    resolver.record("bearer_tokens", SettingSource::Environment);
    (
        None,
        usable_tokens(resolver, is_http, BEARER_TOKENS_ENV, &raw),
    )
}

fn read_token_file(path: &Path, label: &str) -> Result<String> {
    let raw = read_private_text(path, label, MAX_BEARER_FILE_BYTES)?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join(","))
}

/// The usable entries of the bearer token file now, and why each other one was skipped; a missing file has none.
pub(crate) fn read_token_file_entries(path: &Path) -> Result<(BearerTokens, Vec<String>)> {
    if let Err(error) = std::fs::symlink_metadata(path)
        && error.kind() == std::io::ErrorKind::NotFound
    {
        return Ok((Vec::new(), Vec::new()));
    }
    let label = format!("the bearer token file {}", path.display());
    let raw = read_token_file(path, &label)?;
    let mut resolver = Resolver::new(None);
    let tokens = usable_tokens(&mut resolver, true, &label, &raw);
    Ok((tokens, resolver.take_skipped_entries()))
}

pub(super) fn readable_static_names(
    flag_file: Option<&Path>,
    env: &impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    let file = flag_file
        .map(Path::to_path_buf)
        .or_else(|| non_empty_env(env, BEARER_TOKEN_FILE_ENV).map(PathBuf::from));
    let raw = match file {
        Some(path) => read_token_file(&path, BEARER_TOKEN_FILE_ENV).ok(),
        None => non_empty_env(env, BEARER_TOKENS_ENV),
    };
    raw.map(|raw| {
        raw.split(',')
            .filter_map(|entry| entry.split_once(':'))
            .map(|(name, _)| name.trim())
            .filter(|name| valid_token_name(name))
            .map(str::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

fn usable_tokens(
    resolver: &mut Resolver<'_>,
    is_http: bool,
    source: &str,
    raw: &str,
) -> BearerTokens {
    let mut tokens: BearerTokens = Vec::new();
    let entries = raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty());
    for (index, entry) in entries.enumerate() {
        match parse_entry(&tokens, is_http, index + 1, entry) {
            Ok(token) => tokens.push(token),
            Err(problem) => resolver.skip(format!(
                "{source} {problem}; that entry is skipped and lets nobody in"
            )),
        }
    }
    tokens
}

fn parse_entry(
    tokens: &[(String, SecretString)],
    is_http: bool,
    position: usize,
    entry: &str,
) -> std::result::Result<(String, SecretString), String> {
    let Some((name, token)) = entry.split_once(':') else {
        return Err(format!(
            "entry {position} has no name; write every entry as name:token, for example ci:<token>"
        ));
    };
    let name = name.trim();
    if !valid_token_name(name) {
        return Err(format!(
            "entry {position} has a name that is not 1 to {MAX_TOKEN_NAME_CHARS} characters of a-z, 0-9, _ and -; write every entry as name:token"
        ));
    }
    if tokens.iter().any(|(known, _)| known == name) {
        return Err(format!(
            "names {name} more than once, and the first one is used; give every token its own name"
        ));
    }
    let token = token.trim();
    if token.is_empty() {
        return Err(format!("entry {name} has no token after the colon"));
    }
    if let Some((other, _)) = tokens
        .iter()
        .find(|(_, known)| known.expose_secret() == token)
    {
        return Err(format!(
            "gives {name} the same token as {other}, and the first one is used; give every name its own token"
        ));
    }
    if let Some(problem) = token_problem(name, token).filter(|_| is_http) {
        return Err(format!("entry {position}: {problem}"));
    }
    Ok((name.to_owned(), SecretString::from(token)))
}

fn token_problem(name: &str, token: &str) -> Option<String> {
    let remedy = "generate one with openssl rand -base64 48";
    if token.chars().count() < MIN_BEARER_TOKEN_CHARS {
        return Some(format!(
            "bearer token {name} is shorter than {MIN_BEARER_TOKEN_CHARS} characters; {remedy}"
        ));
    }
    if !token
        .chars()
        .all(|character| ('\u{21}'..='\u{7e}').contains(&character))
    {
        return Some(format!(
            "bearer token {name} has a character outside the printable ASCII range 0x21 to 0x7E; a header value cannot carry it"
        ));
    }
    let distinct: std::collections::BTreeSet<char> = token.chars().collect();
    if distinct.len() < MIN_BEARER_TOKEN_DISTINCT_CHARS {
        return Some(format!(
            "bearer token {name} has fewer than {MIN_BEARER_TOKEN_DISTINCT_CHARS} distinct characters, so it is easy to guess; {remedy}"
        ));
    }
    let characters: Vec<char> = token.chars().collect();
    if let Some(period) = repeated_block(&characters) {
        return Some(format!(
            "bearer token {name} repeats one block of {period} characters, so it is easy to guess; {remedy}"
        ));
    }
    has_sequential_run(&characters).then(|| {
        format!(
            "bearer token {name} has a run of {MAX_BEARER_TOKEN_RUN} or more consecutive characters, such as abcdefgh or 87654321, so it is easy to guess; {remedy}"
        )
    })
}

fn repeated_block(characters: &[char]) -> Option<usize> {
    let mut borders = vec![0usize; characters.len()];
    for index in 1..characters.len() {
        let mut length = borders.get(index - 1).copied().unwrap_or(0);
        while length > 0 && characters.get(index) != characters.get(length) {
            length = borders.get(length - 1).copied().unwrap_or(0);
        }
        if characters.get(index) == characters.get(length) {
            length = length.saturating_add(1);
        }
        if let Some(border) = borders.get_mut(index) {
            *border = length;
        }
    }
    let longest_border = borders.last().copied().unwrap_or(0);
    let period = characters.len().saturating_sub(longest_border);
    (period <= characters.len() / 2).then_some(period)
}

fn has_sequential_run(characters: &[char]) -> bool {
    let directions: [fn(u32, u32) -> bool; 2] = [
        |first, second| second.checked_sub(first) == Some(1),
        |first, second| first.checked_sub(second) == Some(1),
    ];
    directions.into_iter().any(|follows| {
        let mut length = 1usize;
        characters.windows(2).any(|pair| {
            length = match pair {
                [first, second] if follows(u32::from(*first), u32::from(*second)) => {
                    length.saturating_add(1)
                }
                _ => 1,
            };
            length >= MAX_BEARER_TOKEN_RUN
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::{base_overrides, load};

    #[test]
    fn bearer_tokens_are_split_and_trimmed() {
        let settings = load(
            "tokens",
            "",
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_BEARER_TOKENS", " ci:one , ops-2:t:w:o ,, "),
            ],
            base_overrides(),
        )
        .expect("settings");
        let tokens = settings.bearer_tokens();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].0, "ci");
        assert_eq!(tokens[0].1.expose_secret(), "one");
        assert_eq!(tokens[1].0, "ops-2");
        assert_eq!(tokens[1].1.expose_secret(), "t:w:o");
    }

    #[test]
    fn a_bare_bearer_token_is_skipped_without_echoing_it() {
        let settings = load(
            "tokens-bare",
            "",
            &[("OWNSERP_BEARER_TOKENS", "secretvalue,ci:first")],
            base_overrides(),
        )
        .expect("the good entry loads");
        assert_eq!(settings.static_token_names(), ["ci"]);
        let text = settings.skipped_entries().join("\n");
        assert!(text.contains("entry 1 has no name"), "{text}");
        assert!(text.contains("lets nobody in"), "{text}");
        assert!(!text.contains("secretvalue"), "{text}");
    }

    #[test]
    fn the_static_names_that_can_be_read_survive_a_malformed_entry() {
        let env = |name: &str| {
            (name == BEARER_TOKENS_ENV).then(|| "ci:first,secretvalue,BAD:x, ops : two".to_owned())
        };
        assert_eq!(readable_static_names(None, &env), vec!["ci", "ops"]);
        assert!(readable_static_names(None, &|_: &str| None).is_empty());
    }

    #[test]
    fn a_bad_or_repeated_token_entry_is_skipped_and_named() {
        let long = format!("{}:value", "a".repeat(33));
        for (label, raw, expected, kept) in [
            ("tokens-upper", "CI:value,ok:t", "a-z, 0-9", &["ok"][..]),
            ("tokens-long", long.as_str(), "a-z, 0-9", &[]),
            ("tokens-empty-name", ":value,ok:t", "a-z, 0-9", &["ok"]),
            ("tokens-twice", "ci:one,ci:two", "more than once", &["ci"]),
            ("tokens-same", "ci:one,ops:one", "same token as ci", &["ci"]),
            ("tokens-no-token", "ci:,ok:t", "no token", &["ok"]),
        ] {
            let settings = load(
                label,
                "",
                &[("OWNSERP_BEARER_TOKENS", raw)],
                base_overrides(),
            )
            .expect("settings");
            let skipped_entries = settings.skipped_entries();
            assert_eq!(skipped_entries.len(), 1, "{label}: {skipped_entries:?}");
            assert!(
                skipped_entries[0].contains(expected),
                "{label}: {skipped_entries:?}"
            );
            assert_eq!(settings.static_token_names(), kept, "{label}");
        }
    }
}
