use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};

use super::resolve::{Resolver, non_empty_env};
use super::{
    BEARER_TOKEN_FILE_ENV, BEARER_TOKENS_ENV, SettingSource, file_shared_with_others,
    owner_problem, same_file,
};
use crate::error::{Error, Result};

const MAX_BEARER_FILE_BYTES: u64 = 64 * 1024;
const MAX_TOKEN_NAME_CHARS: usize = 32;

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
    use std::io::Read as _;

    let refused = |reason: String| Error::Config(format!("{label} {reason}"));
    let link = std::fs::symlink_metadata(path)
        .map_err(|error| refused(format!("cannot be read: {}", error.kind())))?;
    if link.file_type().is_symlink() {
        return Err(refused(
            "is a symbolic link; point the setting at the real file".to_owned(),
        ));
    }
    if !link.is_file() {
        return Err(refused("is not a regular file".to_owned()));
    }
    let file = std::fs::File::open(path)
        .map_err(|error| refused(format!("cannot be read: {}", error.kind())))?;
    let metadata = file
        .metadata()
        .map_err(|error| refused(format!("cannot be read: {}", error.kind())))?;
    if !same_file(&link, &metadata) {
        return Err(refused(
            "changed while it was opened; check who else writes to it".to_owned(),
        ));
    }
    if file_shared_with_others(&metadata) {
        return Err(refused(
            "is readable or writable by the group or other users; run chmod 600 on it".to_owned(),
        ));
    }
    if let Some(reason) = owner_problem(&metadata, path) {
        return Err(refused(reason));
    }
    if metadata.len() > MAX_BEARER_FILE_BYTES {
        return Err(refused(format!(
            "is larger than {MAX_BEARER_FILE_BYTES} bytes"
        )));
    }
    let mut raw = String::new();
    file.take(MAX_BEARER_FILE_BYTES.saturating_add(1))
        .read_to_string(&mut raw)
        .map_err(|error| refused(format!("cannot be read: {}", error.kind())))?;
    if raw.len() as u64 > MAX_BEARER_FILE_BYTES {
        return Err(refused(format!(
            "grew past {MAX_BEARER_FILE_BYTES} bytes while it was read"
        )));
    }
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join(","))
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

fn valid_token_name(name: &str) -> bool {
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
