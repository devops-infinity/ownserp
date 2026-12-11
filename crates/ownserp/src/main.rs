//! Command-line entry point for the OwnSERP MCP server.

use std::process::ExitCode;

mod atomic_file;
mod audit;
mod cli;
mod config;
mod doctor;
mod eval;
mod exit;
mod help_text;
mod logging;
mod man;
mod mcp_client;
mod mcp_config;
mod mcp_write;
mod old_builds;
mod output;
mod passage_model;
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
mod update;

fn main() -> ExitCode {
    logging::install_panic_hook();
    let invocation = match cli::parse() {
        Ok(invocation) => invocation,
        Err(error) => return exit_code(Err(error)),
    };
    logging::init_tracing(invocation.global_args().default_filter());
    exit_code(run(invocation))
}

fn exit_code(result: anyhow::Result<()>) -> ExitCode {
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    if error
        .downcast_ref::<output::PrintError>()
        .is_some_and(output::PrintError::is_broken_pipe)
    {
        return ExitCode::SUCCESS;
    }
    if let Some(command_exit) = error.downcast_ref::<exit::CommandExit>() {
        if let Some(message) = &command_exit.message {
            output::report(message);
        }
        return ExitCode::from(command_exit.code);
    }
    output::report(&format!("{error:#}"));
    match error.downcast_ref::<ownserp_core::Error>() {
        Some(core_error) => {
            output::report(core_error.remedy());
            ExitCode::from(exit::code_for_error(core_error))
        }
        None => ExitCode::FAILURE,
    }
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
        cli::Command::Completions { shell } => man::completions(std::io::stdout().lock(), shell),
        cli::Command::Skill(args) => skill::run(args),
        cli::Command::Sbom(args) => sbom::run(args),
        cli::Command::McpConfig(args) => mcp_config::run(args),
        cli::Command::PassageModel(args) => passage_model::run(args),
        cli::Command::Man { command } => man::print_man(std::io::stdout().lock(), &command),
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
        let closed = anyhow::Error::from(output::PrintError::BrokenPipe);
        assert_eq!(exit_code(Err(closed)), ExitCode::SUCCESS);
        let wrapped: anyhow::Result<()> =
            Err(output::PrintError::BrokenPipe).context("rendering the manual page");
        assert_eq!(exit_code(wrapped), ExitCode::SUCCESS);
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
                ownserp_core::Error::budget(ownserp_core::BudgetCause::Spent, "10"),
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
