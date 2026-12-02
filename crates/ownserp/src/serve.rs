use anyhow::Context;
use ownserp_core::{Error, Settings, serve_http, serve_stdio};

use crate::cli::ServeArgs;
use crate::runtime;

pub(crate) fn run(args: ServeArgs) -> anyhow::Result<()> {
    let bind_given = args.bind.is_some();
    let settings = Settings::load(args.into_overrides()).context("resolving settings")?;
    crate::output::warn_removed_variables(&settings);
    if let Some(refusal) = joined_refusal(settings.serve_refusals()) {
        return Err(anyhow::Error::from(refusal).context("checking the HTTP settings"));
    }
    let http = settings.http();
    if bind_is_ignored(bind_given, http) {
        tracing::warn!(
            "--bind is ignored because the transport is stdio; pass --http to serve Streamable HTTP"
        );
    }
    let runtime = if http {
        runtime::multi_thread()?
    } else {
        runtime::current_thread()?
    };
    runtime::block_on_and_stop(runtime, async move {
        if http {
            serve_http(settings).await?;
        } else {
            serve_stdio(settings).await?;
        }
        Ok(())
    })
}

const fn bind_is_ignored(bind_given: bool, http: bool) -> bool {
    bind_given && !http
}

fn joined_refusal(refusals: Vec<Error>) -> Option<Error> {
    match refusals.len() {
        0 => None,
        1 => refusals.into_iter().next(),
        _ => Some(Error::Config(
            refusals
                .iter()
                .map(|refusal| match refusal {
                    Error::Config(message) => message.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join("; "),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_is_reported_in_one_error() {
        assert!(joined_refusal(Vec::new()).is_none());
        let joined = joined_refusal(vec![
            Error::Config("first".to_owned()),
            Error::Config("second".to_owned()),
        ])
        .expect("refusal");
        assert_eq!(joined.to_string(), "configuration: first; second");
        assert_eq!(joined.code(), "ownserp.config_error");
    }

    #[test]
    fn the_bind_flag_is_reported_unused_only_for_stdio() {
        assert!(bind_is_ignored(true, false));
        assert!(!bind_is_ignored(true, true));
        assert!(!bind_is_ignored(false, false));
    }
}
