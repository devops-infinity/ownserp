use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};

use super::resolve::{Resolver, non_empty_env};
use super::{
    BEARER_TOKEN_FILE_ENV, BEARER_TOKENS_ENV, SettingSource, file_shared_with_others,
    owner_problem, same_file,
};
use crate::error::{Error, Result};
use crate::fs_read::read_capped_text;

const MAX_BEARER_FILE_BYTES: u64 = 64 * 1024;
pub(crate) const MAX_TOKEN_NAME_CHARS: usize = 32;

type BearerTokens = Vec<(String, SecretString)>;

pub(super) fn bearer_tokens(
    resolver: &mut Resolver<'_>,
    flag_file: Option<PathBuf>,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<(Option<PathBuf>, BearerTokens)> {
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
        let tokens = resolver
            .tolerate(
                "bearer_tokens",
                read_token_file(&path, &label).and_then(|raw| parse_bearer_tokens(&label, &raw)),
            )?
            .unwrap_or_default();
        return Ok((Some(path), tokens));
    }
    let Some(raw) = non_empty_env(env, BEARER_TOKENS_ENV) else {
        resolver.record("bearer_tokens", SettingSource::Default);
        return Ok((None, Vec::new()));
    };
    resolver.record("bearer_tokens", SettingSource::Environment);
    let tokens = resolver
        .tolerate(
            "bearer_tokens",
            parse_bearer_tokens(BEARER_TOKENS_ENV, &raw),
        )?
        .unwrap_or_default();
    Ok((None, tokens))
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

fn read_private_text(path: &Path, label: &str, cap: u64) -> Result<String> {
    read_attempt(path, label, cap).map_err(|failure| failure.into_error(label))
}

pub(crate) fn read_private_text_retrying(path: &Path, label: &str, cap: u64) -> Result<String> {
    retry_once_if_swapped(|| read_attempt(path, label, cap), label)
}

#[derive(Debug)]
pub(crate) enum ReadFailure {
    Swapped,
    Refused(Error),
}

impl ReadFailure {
    fn into_error(self, label: &str) -> Error {
        match self {
            Self::Swapped => Error::Config(format!(
                "{label} changed while it was opened; check who else writes to it"
            )),
            Self::Refused(error) => error,
        }
    }
}

pub(crate) fn retry_once_if_swapped<T>(
    mut attempt: impl FnMut() -> std::result::Result<T, ReadFailure>,
    label: &str,
) -> Result<T> {
    match attempt() {
        Err(ReadFailure::Swapped) => attempt().map_err(|failure| failure.into_error(label)),
        other => other.map_err(|failure| failure.into_error(label)),
    }
}

fn read_attempt(path: &Path, label: &str, cap: u64) -> std::result::Result<String, ReadFailure> {
    let refused = |reason: String| ReadFailure::Refused(Error::Config(format!("{label} {reason}")));
    let unreadable = |error: std::io::Error| refused(format!("cannot be read: {}", error.kind()));
    let link = std::fs::symlink_metadata(path).map_err(unreadable)?;
    if link.file_type().is_symlink() {
        return Err(refused(
            "is a symbolic link; point the setting at the real file".to_owned(),
        ));
    }
    if !link.is_file() {
        return Err(refused("is not a regular file".to_owned()));
    }
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    if !same_file(&link, &metadata) {
        return Err(ReadFailure::Swapped);
    }
    if file_shared_with_others(&metadata) {
        return Err(refused(
            "is readable or writable by the group or other users; run chmod 600 on it".to_owned(),
        ));
    }
    if let Some(reason) = owner_problem(&metadata, path) {
        return Err(refused(reason));
    }
    if metadata.len() > cap {
        return Err(refused(format!("is larger than {cap} bytes")));
    }
    read_capped_text(file, cap)
        .map_err(unreadable)?
        .ok_or_else(|| refused(format!("grew past {cap} bytes while it was read")))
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

fn parse_bearer_tokens(source: &str, raw: &str) -> Result<BearerTokens> {
    let mut tokens: BearerTokens = Vec::new();
    let entries = raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty());
    for (index, entry) in entries.enumerate() {
        let position = index + 1;
        let Some((name, token)) = entry.split_once(':') else {
            return Err(Error::Config(format!(
                "{source} entry {position} has no name; write every entry as name:token, for example ci:<token>"
            )));
        };
        let name = name.trim();
        if !valid_token_name(name) {
            return Err(Error::Config(format!(
                "{source} entry {position} has a name that is not 1 to {MAX_TOKEN_NAME_CHARS} characters of a-z, 0-9, _ and -; write every entry as name:token"
            )));
        }
        if tokens.iter().any(|(known, _)| known == name) {
            return Err(Error::Config(format!(
                "{source} names {name} more than once; give every token its own name"
            )));
        }
        let token = token.trim();
        if token.is_empty() {
            return Err(Error::Config(format!(
                "{source} entry {name} has no token after the colon"
            )));
        }
        if let Some((other, _)) = tokens
            .iter()
            .find(|(_, known)| known.expose_secret() == token)
        {
            return Err(Error::Config(format!(
                "{source} gives {name} the same token as {other}; give every name its own token"
            )));
        }
        tokens.push((name.to_owned(), SecretString::from(token)));
    }
    Ok(tokens)
}

pub(crate) fn valid_token_name(name: &str) -> bool {
    (1..=MAX_TOKEN_NAME_CHARS).contains(&name.chars().count())
        && name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '_' | '-')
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
    fn a_bare_bearer_token_is_refused_without_echoing_it() {
        let error = load(
            "tokens-bare",
            "",
            &[("OWNSERP_BEARER_TOKENS", "ci:first,secretvalue")],
            base_overrides(),
        )
        .expect_err("must fail");
        let text = error.to_string();
        assert!(text.contains("entry 2 has no name"), "{text}");
        assert!(!text.contains("secretvalue"), "{text}");
    }

    #[test]
    fn a_file_swapped_while_it_was_opened_is_read_again_once() {
        let mut attempts = 0;
        let read = retry_once_if_swapped(
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(ReadFailure::Swapped)
                } else {
                    Ok("second read")
                }
            },
            "token store",
        );
        assert_eq!(read.expect("the second read wins"), "second read");
        assert_eq!(attempts, 2);
        let mut attempts = 0;
        let error = retry_once_if_swapped(
            || -> std::result::Result<(), ReadFailure> {
                attempts += 1;
                Err(ReadFailure::Swapped)
            },
            "token store",
        )
        .expect_err("two swaps in a row are reported");
        assert_eq!(attempts, 2);
        assert!(
            error.to_string().contains("changed while it was opened"),
            "{error}"
        );
        let mut attempts = 0;
        let error = retry_once_if_swapped(
            || -> std::result::Result<(), ReadFailure> {
                attempts += 1;
                Err(ReadFailure::Refused(Error::Config("refused".to_owned())))
            },
            "token store",
        )
        .expect_err("other refusals are not retried");
        assert_eq!(attempts, 1);
        assert!(error.to_string().contains("refused"), "{error}");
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
    fn a_bad_or_repeated_token_name_is_refused() {
        let long = format!("{}:value", "a".repeat(33));
        for (label, raw, expected) in [
            ("tokens-upper", "CI:value", "a-z, 0-9"),
            ("tokens-long", long.as_str(), "a-z, 0-9"),
            ("tokens-empty-name", ":value", "a-z, 0-9"),
            ("tokens-twice", "ci:one,ci:two", "more than once"),
            ("tokens-no-token", "ci:", "no token"),
        ] {
            let error = load(
                label,
                "",
                &[("OWNSERP_BEARER_TOKENS", raw)],
                base_overrides(),
            )
            .expect_err("must fail");
            assert!(error.to_string().contains(expected), "{label}: {error}");
        }
    }
}
