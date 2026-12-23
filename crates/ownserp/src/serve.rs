use anyhow::Context;
use ownserp_core::{Error, Overrides, Settings, StartFault, serve_http, serve_stdio};

use crate::cli::{ServeArgs, UnknownWords};
use crate::exit::{self, CommandExit};
use crate::output::{core_problem, tell};
use crate::runtime;
use crate::ui::{Page, Problem};

fn refused_start(settings: &Settings) -> anyhow::Result<()> {
    let refusals = settings.serve_refusals();
    let Some(first) = refusals.first() else {
        return Ok(());
    };
    let code = exit::code_for_error(first);
    let problems: Vec<Problem> = refusals.iter().map(core_problem).collect();
    tell(|page| draw_refusals(page, problems));
    Err(CommandExit::silent(code))
}

fn draw_refusals(page: &mut Page, problems: Vec<Problem>) {
    let problem_count = problems.len();
    for (index, mut problem) in problems.into_iter().enumerate() {
        if problem_count > 1 {
            problem.what = format!("{} of {problem_count}: {}", index + 1, problem.what);
        }
        page.blank();
        page.error(&problem);
    }
}

/// Loads the settings again for a stdio server, and fails until all that its paid tools need is known.
fn stdio_settings(
    overrides: &Overrides,
    unknown_words: &[String],
) -> ownserp_core::Result<Settings> {
    match Settings::load_for_stdio(overrides.clone())? {
        (settings, None) => Ok(settings.with_ignored_words(unknown_words.to_vec())),
        (_, Some(error)) => Err(error),
    }
}

/// The settings to start with. A stdio server that a client started also starts with a fault, and tells it.
fn settings_to_start(
    overrides: Overrides,
    unknown_words: Vec<String>,
    has_client: bool,
) -> anyhow::Result<(Settings, Option<StartFault>)> {
    let refused = match Settings::load(overrides.clone()) {
        Ok(settings) => return Ok((settings.with_ignored_words(unknown_words), None)),
        Err(error) => error,
    };
    if !has_client || overrides.http == Some(true) {
        return Err(refused).context("resolving settings");
    }
    let (settings, fault) = Settings::load_for_stdio(overrides.clone())?;
    // A server for other machines never starts on guessed access rules.
    if settings.http() {
        return Err(refused).context("resolving settings");
    }
    tracing::error!(error = %refused, "the settings have a fault; the server starts and tells its client");
    let settings = settings.with_ignored_words(unknown_words.clone());
    let fault = fault
        .map(|error| StartFault::new(error, move || stdio_settings(&overrides, &unknown_words)));
    Ok((settings, fault))
}

/// A fault that lasts until the client starts the server with a corrected command.
fn fault_of_the_command(misspelled: String) -> StartFault {
    let fault = move || Error::Config(misspelled.clone());
    StartFault::new(fault(), move || Err(fault()))
}

pub(crate) fn run(mut args: ServeArgs) -> anyhow::Result<()> {
    let is_bind_given = args.bind.is_some();
    let UnknownWords { names, misspelled } = std::mem::take(&mut args.unknown_words);
    ownserp_core::watch_program_file(crate::build_info::version_line());
    let named = names.join(", ");
    let (settings, fault) = settings_to_start(args.into_overrides(), names, runtime::has_client())?;
    let fault = misspelled.map(fault_of_the_command).or(fault);
    if settings.http() && !named.is_empty() {
        return Err(CommandExit::usage(format!(
            "serve does not know {named}; remove it, because an HTTP server starts only with a command line that it understands whole"
        )));
    }
    refused_start(&settings)?;
    let http = settings.http();
    if bind_is_ignored(is_bind_given, http) {
        tracing::warn!(
            "--bind is ignored because the transport is stdio; pass --http to serve Streamable HTTP"
        );
    }
    crate::skill::auto_install_on_serve(settings.ledger_dir());
    if let Ok(directory) = ownserp_core::passage_model_directory() {
        ownserp_core::remove_stale_passage_model_downloads(&directory);
    }
    let runtime = if http {
        runtime::multi_thread()?
    } else {
        runtime::current_thread()?
    };
    runtime::block_on_and_stop(runtime, async move {
        ownserp_core::resume_passage_model_download(settings.ledger_dir());
        if http {
            serve_http(settings).await?;
        } else {
            serve_stdio(settings, fault).await?;
        }
        Ok(())
    })
}

const fn bind_is_ignored(is_bind_given: bool, is_http: bool) -> bool {
    is_bind_given && !is_http
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_not_to_start_is_one_numbered_problem() {
        let problems = |count: usize| -> Vec<Problem> {
            ["needs a bearer token", "the token store cannot be read"]
                .iter()
                .take(count)
                .map(|what| core_problem(&ownserp_core::Error::Config((*what).to_owned())))
                .collect()
        };
        let shown = |count| {
            crate::output::fixtures::drawn(None, |page| {
                draw_refusals(page, problems(count));
            })
        };
        let one = shown(1);
        assert!(one.starts_with("error: needs a bearer token\n"), "{one}");
        assert!(one.contains("  code: ownserp.config_error\n"), "{one}");
        let both = shown(2);
        assert!(both.starts_with("error: 1 of 2: "), "{both}");
        assert!(
            both.contains("\n\nerror: 2 of 2: the token store cannot be read\n"),
            "{both}"
        );
    }

    #[test]
    fn the_bind_flag_is_reported_unused_only_for_stdio() {
        assert!(bind_is_ignored(true, false));
        assert!(!bind_is_ignored(true, true));
        assert!(!bind_is_ignored(false, false));
    }
}
