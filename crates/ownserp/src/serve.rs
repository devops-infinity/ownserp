use anyhow::Context;
use ownserp_core::{Settings, serve_http, serve_stdio};

use crate::cli::ServeArgs;
use crate::runtime;

pub(crate) fn run(args: ServeArgs) -> anyhow::Result<()> {
    let bind_given = args.bind.is_some();
    let settings = Settings::load(args.into_overrides()).context("resolving settings")?;
    let http = settings.http();
    if bind_is_ignored(bind_given, http) {
        tracing::warn!(
            "--bind is ignored because the transport is stdio; pass --http to serve Streamable HTTP"
        );
    }
    crate::skill::auto_install_on_serve();
    if let Ok(directory) = ownserp_core::passage_model_directory() {
        ownserp_core::remove_stale_passage_model_downloads(&directory);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bind_flag_is_reported_unused_only_for_stdio() {
        assert!(bind_is_ignored(true, false));
        assert!(!bind_is_ignored(true, true));
        assert!(!bind_is_ignored(false, false));
    }
}
