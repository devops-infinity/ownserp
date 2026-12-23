use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use secrecy::SecretString;

use crate::config::{Settings, read_token_file_entries};
use crate::file_stamp::{FileStamp, stamp_of};
use crate::sync::lock;

pub(crate) struct NamedToken {
    pub(crate) name: Arc<str>,
    pub(crate) secret: SecretString,
}

impl NamedToken {
    pub(crate) fn new(name: &str, secret: SecretString) -> Self {
        Self {
            name: Arc::from(name),
            secret,
        }
    }
}

type Tokens = Arc<Vec<NamedToken>>;

#[derive(Default)]
struct FileState {
    tokens: Tokens,
    stamp: Option<FileStamp>,
    has_been_reread: bool,
    problem: Option<String>,
}

/// The tokens of `OWNSERP_BEARER_TOKENS`, or of the bearer token file, which is read again when it changes.
pub(crate) struct StaticTokens {
    file: Option<PathBuf>,
    state: Mutex<FileState>,
}

impl StaticTokens {
    pub(crate) fn from_settings(settings: &Settings) -> Self {
        Self {
            file: settings.bearer_token_file().map(Path::to_path_buf),
            state: Mutex::new(FileState {
                tokens: named(settings.bearer_tokens().to_vec()),
                ..FileState::default()
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn fixed(tokens: Vec<NamedToken>) -> Self {
        Self {
            file: None,
            state: Mutex::new(FileState {
                tokens: Arc::new(tokens),
                ..FileState::default()
            }),
        }
    }

    pub(crate) const fn is_watched(&self) -> bool {
        self.file.is_some()
    }

    pub(crate) fn current(&self) -> Tokens {
        Arc::clone(&lock(&self.state).tokens)
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.current()
            .iter()
            .map(|token| token.name.to_string())
            .collect()
    }

    /// Why the file cannot be read now, while the last good version stays in force.
    pub(crate) fn problem(&self) -> Option<String> {
        lock(&self.state).problem.clone()
    }

    /// Reads the file again when it changed; a file that is gone holds no token any more.
    pub(crate) fn refresh(&self) {
        let Some(path) = &self.file else {
            return;
        };
        let stamp = stamp_of(path);
        let mut state = lock(&self.state);
        let is_current = state.has_been_reread
            && state.problem.is_none()
            && stamp.as_ref().is_ok_and(|stamp| *stamp == state.stamp);
        if is_current {
            return;
        }
        state.has_been_reread = true;
        match read_token_file_entries(path) {
            Ok((tokens, skipped)) => {
                if !skipped.is_empty() {
                    tracing::warn!("{}", skipped.join("; "));
                }
                tracing::info!(tokens = tokens.len(), "read the bearer token file again");
                state.tokens = named(tokens);
                state.stamp = stamp.ok().flatten();
                state.problem = None;
            }
            Err(error) => {
                let problem = error.problem_text();
                if state.problem.as_ref() != Some(&problem) {
                    tracing::warn!(
                        %problem,
                        "the bearer token file cannot be read, so its last good version stays in force"
                    );
                }
                state.problem = Some(problem);
            }
        }
    }
}

fn named(tokens: Vec<(String, SecretString)>) -> Tokens {
    Arc::new(
        tokens
            .into_iter()
            .map(|(name, secret)| NamedToken::new(&name, secret))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::settings_in;
    use crate::scratch_dir::ScratchDir;

    const ALPHA: &str = "alpha:alpha-token-0918273645akblcmdneofpgqhr";
    const BETA: &str = "beta:beta-token-0918273645akblcmdneofpgqhri";

    fn watching(scratch: &ScratchDir) -> StaticTokens {
        let path = scratch.join("tokens.txt");
        std::fs::write(&path, format!("{ALPHA}\n{BETA}\n")).expect("token file");
        let path = path.to_str().expect("utf-8 path");
        let settings = settings_in(
            scratch,
            &[("OWNSERP_BEARER_TOKEN_FILE", path)],
            |overrides| crate::config::Overrides {
                http: Some(true),
                ..overrides
            },
        );
        StaticTokens::from_settings(&settings)
    }

    #[test]
    fn an_edited_token_file_counts_at_once_and_a_bad_line_lets_nobody_in() {
        let scratch = ScratchDir::new("static-tokens-edit");
        let tokens = watching(&scratch);
        tokens.refresh();
        assert_eq!(tokens.names(), ["alpha", "beta"]);
        let path = scratch.join("tokens.txt");
        std::fs::write(&path, format!("{BETA}\ngamma:short\n")).expect("edit");
        tokens.refresh();
        assert_eq!(tokens.names(), ["beta"]);
        assert_eq!(tokens.problem(), None);
        std::fs::remove_file(&path).expect("remove");
        tokens.refresh();
        assert!(tokens.names().is_empty(), "a removed file holds no token");
    }

    #[test]
    fn a_token_file_that_cannot_be_read_keeps_its_last_good_version_until_it_can() {
        let scratch = ScratchDir::new("static-tokens-broken");
        let tokens = watching(&scratch);
        tokens.refresh();
        let path = scratch.join("tokens.txt");
        std::fs::remove_file(&path).expect("remove");
        std::fs::create_dir(&path).expect("a folder in its place");
        tokens.refresh();
        assert_eq!(tokens.names(), ["alpha", "beta"]);
        assert!(
            tokens
                .problem()
                .is_some_and(|problem| problem.contains("not a regular file"))
        );
        std::fs::remove_dir(&path).expect("remove the folder");
        std::fs::write(&path, format!("{ALPHA}\n")).expect("repair");
        tokens.refresh();
        assert_eq!(
            (tokens.names(), tokens.problem()),
            (vec!["alpha".to_owned()], None)
        );
    }
}
