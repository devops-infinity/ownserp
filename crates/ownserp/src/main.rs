//! Command-line entry point for the OwnSERP MCP server.

use std::process::ExitCode;

mod atomic_file;
mod audit;
mod build_info;
mod cli;
mod config;
mod doctor;
mod eval;
mod exit;
mod guide;
mod help_text;
mod hidden_input;
mod logging;
mod man;
mod mcp_client;
mod mcp_config;
mod mcp_write;
mod old_builds;
mod output;
mod passage_model;
mod results;
mod runtime;
mod sbom;
#[cfg(test)]
mod scratch;
mod serve;
mod skill;
mod skill_state;
mod token;
mod tool;
mod tool_flags;
mod ui;
mod update;

fn main() -> ExitCode {
    logging::install_panic_hook();
    let invocation = match cli::parse() {
        Ok(invocation) => invocation,
        Err(error) => return exit_code(Err(error)),
    };
    let fallback = invocation
        .global_args()
        .default_filter(invocation.is_server());
    logging::init_tracing(fallback);
    let result = run(invocation);
    passage_model::finish_download_detached();
    exit_code(result)
}

fn exit_code(result: anyhow::Result<()>) -> ExitCode {
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    let is_told = error
        .downcast_ref::<exit::CommandExit>()
        .is_some_and(|command_exit| command_exit.message.is_none());
    if !is_told {
        output::report_failure(&error);
    }
    ExitCode::from(exit::code_of(&error))
}

fn run(invocation: cli::Invocation) -> anyhow::Result<()> {
    let parsed = match invocation {
        cli::Invocation::Tool { name, matches, .. } => {
            output::warn_removed_variables();
            return tool::run(&name, &matches);
        }
        cli::Invocation::Builtin(parsed) => parsed,
    };
    if reads_settings(&parsed.command) {
        output::warn_removed_variables();
    }
    run_builtin(parsed.command)
}

fn run_builtin(command: cli::Command) -> anyhow::Result<()> {
    match command {
        cli::Command::Serve(args) => serve::run(args),
        cli::Command::Tools(args) => tool::list(args),
        cli::Command::Eval(args) => eval::run(args),
        cli::Command::Doctor(args) => doctor::run(args),
        cli::Command::Config(args) => config::run(args),
        cli::Command::Audit(args) => audit::run(args),
        cli::Command::Token(args) => token::run(args),
        cli::Command::Update { json } => update::run(json),
        cli::Command::Completions { shell } => man::completions(shell),
        cli::Command::Skill(args) => skill::run(args),
        cli::Command::Sbom(args) => sbom::run(args),
        cli::Command::McpConfig(args) => mcp_config::run(args),
        cli::Command::PassageModel(args) => passage_model::run(args),
        cli::Command::Man { command } => man::print_man(&command),
    }
}

fn reads_settings(command: &cli::Command) -> bool {
    match command {
        cli::Command::Serve(_)
        | cli::Command::Tools(_)
        | cli::Command::Eval(_)
        | cli::Command::Config(_)
        | cli::Command::Audit(_)
        | cli::Command::Token(_) => true,
        cli::Command::Doctor(_)
        | cli::Command::Update { .. }
        | cli::Command::Completions { .. }
        | cli::Command::Man { .. }
        | cli::Command::Skill(_)
        | cli::Command::Sbom(_)
        | cli::Command::McpConfig(_)
        | cli::Command::PassageModel(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::*;

    #[test]
    fn a_command_failure_keeps_its_exit_code() {
        let failure = exit::CommandExit::silent(4);
        assert_eq!(exit_code(Err(failure)), ExitCode::from(4));
        assert_eq!(exit_code(Ok(())), ExitCode::SUCCESS);
    }

    #[test]
    fn a_core_error_on_any_command_exits_with_its_mapped_code() {
        let cases: Vec<(ownserp_core::Error, u8)> = vec![
            (ownserp_core::Error::Config("bad".to_owned()), 1),
            (ownserp_core::Error::Ledger("broken".to_owned()), 1),
            (ownserp_core::Error::InvalidArgs("num".to_owned()), 2),
            (ownserp_core::Error::MissingApiKey { cause: None }, 3),
            (
                ownserp_core::Error::RateLimited {
                    message: String::new(),
                },
                4,
            ),
            (ownserp_core::Error::DeadlineExceeded, 5),
            (ownserp_core::Error::Cancelled, 130),
        ];
        for (error, expected) in cases {
            let code = error.code();
            let wrapped: anyhow::Result<()> = Err(error).context("resolving settings");
            assert_eq!(exit_code(wrapped), ExitCode::from(expected), "{code}");
        }
        let plain: anyhow::Result<()> = Err(anyhow::anyhow!("not a core error"));
        assert_eq!(exit_code(plain), ExitCode::FAILURE);
    }
}
