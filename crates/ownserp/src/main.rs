#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )
)]

use std::io::{IsTerminal, Write};
use std::process::ExitCode;

mod atomic_file;
mod audit;
mod cli;
mod config;
mod doctor;
mod exit;
mod mcp_config;
mod output;
mod runtime;
mod sbom;
#[cfg(test)]
mod scratch;
mod serve;
mod skill;
mod tool;
mod update;

fn main() -> ExitCode {
    install_panic_hook();
    let invocation = match cli::parse() {
        Ok(invocation) => invocation,
        Err(error) => return exit_code(Err(error)),
    };
    init_tracing(invocation.global_args().default_filter());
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
        cli::Invocation::Tool { name, matches, .. } => return tool::run(&name, &matches),
        cli::Invocation::Builtin(parsed) => parsed,
    };
    match parsed.command {
        cli::Command::Serve(args) => serve::run(args),
        cli::Command::Doctor(args) => doctor::run(args),
        cli::Command::Config(args) => config::run(args),
        cli::Command::Audit(args) => audit::run(args),
        cli::Command::Update { json } => update::run(json),
        cli::Command::Completions { shell } => {
            let mut command = cli::command()?;
            let mut buffer = Vec::new();
            clap_complete::generate(shell, &mut command, "ownserp", &mut buffer);
            write_output(std::io::stdout().lock(), &buffer)
        }
        cli::Command::Skill(args) => skill::run(args),
        cli::Command::Sbom(args) => sbom::run(args),
        cli::Command::McpConfig(args) => mcp_config::run(args),
        cli::Command::Man { command } => {
            let mut buffer = Vec::new();
            render_man(&mut buffer, &command)?;
            write_output(std::io::stdout().lock(), &buffer)
        }
    }
}

pub(crate) fn write_output(mut writer: impl Write, bytes: &[u8]) -> anyhow::Result<()> {
    match writer.write_all(bytes).and_then(|()| writer.flush()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {
            Err(anyhow::Error::from(output::PrintError::BrokenPipe))
        }
        Err(error) => Err(anyhow::Error::from(output::PrintError::Io(error))),
    }
}

fn render_man(mut writer: impl Write, path: &[String]) -> anyhow::Result<()> {
    let page = if path.is_empty() {
        cli::command()?
    } else {
        let mut root = cli::command()?;
        root.build();
        let mut current = &root;
        for name in path {
            current = current.find_subcommand(name).ok_or_else(|| {
                exit::CommandExit::error(
                    exit::USAGE,
                    format!(
                        "ownserp {} is not a command; run ownserp --help for the list",
                        path.join(" ")
                    ),
                )
            })?;
        }
        current
            .clone()
            .display_name(format!("ownserp-{}", path.join("-")))
    };
    clap_mangen::Man::new(page)
        .render(&mut writer)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::BrokenPipe => anyhow::Error::from(output::PrintError::BrokenPipe),
            _ => anyhow::Error::from(output::PrintError::Io(error))
                .context("rendering the manual page"),
        })
}

fn tracing_filter(
    rust_log: Option<&str>,
    fallback: &str,
) -> (tracing_subscriber::EnvFilter, Option<String>) {
    match rust_log.map(str::trim).filter(|value| !value.is_empty()) {
        None => (tracing_subscriber::EnvFilter::new(fallback), None),
        Some(directives) => match tracing_subscriber::EnvFilter::try_new(directives) {
            Ok(filter) => (filter, None),
            Err(error) => (
                tracing_subscriber::EnvFilter::new(fallback),
                Some(format!(
                    "RUST_LOG is not a valid filter ({error}); using {fallback}"
                )),
            ),
        },
    }
}

fn init_tracing(fallback: &str) {
    let rust_log = std::env::var("RUST_LOG").ok();
    let (filter, filter_warning) = tracing_filter(rust_log.as_deref(), fallback);
    if let Some(warning) = filter_warning {
        output::report(&warning);
    }
    let raw_format = std::env::var("OWNSERP_LOG_FORMAT").ok();
    let (format, warning) = parse_log_format(raw_format.as_deref());
    if let Some(warning) = warning {
        output::report(&warning);
    }
    if format == LogFormat::Json {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .json()
            .init();
    } else {
        let ansi = log_color(
            std::io::stderr().is_terminal(),
            std::env::var_os("NO_COLOR").as_deref(),
            std::env::var_os("CLICOLOR_FORCE").as_deref(),
        );
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .with_ansi(ansi)
            .init();
    }
}

fn log_color(
    stderr_is_terminal: bool,
    no_color: Option<&std::ffi::OsStr>,
    clicolor_force: Option<&std::ffi::OsStr>,
) -> bool {
    if no_color.is_some_and(|value| !value.is_empty()) {
        return false;
    }
    if clicolor_force.is_some_and(|value| !value.is_empty() && value.to_str() != Some("0")) {
        return true;
    }
    stderr_is_terminal
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LogFormat {
    Json,
    Text,
}

fn parse_log_format(raw: Option<&str>) -> (LogFormat, Option<String>) {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => (LogFormat::Text, None),
        Some(value) if value.eq_ignore_ascii_case("json") => (LogFormat::Json, None),
        Some(value) if value.eq_ignore_ascii_case("text") => (LogFormat::Text, None),
        Some(value) => (
            LogFormat::Text,
            Some(format!(
                "OWNSERP_LOG_FORMAT is {value:?}; use json or text. Using text."
            )),
        ),
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        tracing::error!(panic = %panic_info, "process panicked");
        previous(panic_info);
    }));
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use anyhow::Context;

    use super::*;

    static PANIC_HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _buffer: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "closed",
            ))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_closed_pipe_from_completions_reads_as_success() {
        let error = write_output(ClosedPipe, b"completion").expect_err("closed pipe");
        assert!(
            error
                .downcast_ref::<output::PrintError>()
                .is_some_and(output::PrintError::is_broken_pipe)
        );
    }

    #[test]
    fn a_closed_pipe_from_the_manual_page_reads_as_success() {
        let error = render_man(ClosedPipe, &[]).expect_err("closed pipe");
        assert!(
            error
                .downcast_ref::<output::PrintError>()
                .is_some_and(output::PrintError::is_broken_pipe)
        );
    }

    #[test]
    fn a_subcommand_gets_its_own_manual_page() {
        let mut top = Vec::new();
        render_man(&mut top, &[]).expect("top page");
        let top = String::from_utf8(top).expect("utf8");
        assert_eq!(top.matches(".TH ").count(), 1);
        let mut nested = Vec::new();
        render_man(&mut nested, &["audit".to_owned(), "verify".to_owned()]).expect("page");
        let nested = String::from_utf8(nested).expect("utf8");
        assert_eq!(nested.matches(".TH ").count(), 1);
        assert!(nested.contains("ownserp\\-audit\\-verify"), "{nested}");
        assert!(nested.contains("\\-\\-json"), "{nested}");
        let mut tool = Vec::new();
        render_man(&mut tool, &["search".to_owned()]).expect("tool page");
        assert!(String::from_utf8(tool).expect("utf8").contains("\\-\\-num"));
    }

    #[test]
    fn an_unknown_manual_page_is_a_usage_error() {
        let error = render_man(Vec::new(), &["nope".to_owned()]).expect_err("unknown");
        assert_eq!(exit_code(Err(error)), ExitCode::from(exit::USAGE));
    }

    #[test]
    fn a_command_failure_keeps_its_exit_code() {
        let failure = exit::CommandExit::silent(4);
        assert_eq!(exit_code(Err(failure)), ExitCode::from(4));
        let closed = anyhow::Error::from(output::PrintError::BrokenPipe);
        assert_eq!(exit_code(Err(closed)), ExitCode::SUCCESS);
        assert_eq!(exit_code(Ok(())), ExitCode::SUCCESS);
    }

    #[test]
    fn a_core_error_on_any_command_exits_with_its_mapped_code() {
        let cases: Vec<(ownserp_core::Error, u8)> = vec![
            (ownserp_core::Error::Config("bad".to_owned()), 1),
            (ownserp_core::Error::Ledger("broken".to_owned()), 1),
            (ownserp_core::Error::InvalidArgs("num".to_owned()), 2),
            (ownserp_core::Error::MissingApiKey { cause: None }, 3),
            (ownserp_core::Error::BudgetRefused("10".to_owned()), 4),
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

    #[test]
    fn rust_log_wins_over_the_flag_default() {
        let (filter, warning) = tracing_filter(Some("warn"), "debug");
        assert_eq!(filter.to_string(), "warn");
        assert!(warning.is_none());
        let (filter, warning) = tracing_filter(None, "debug");
        assert_eq!(filter.to_string(), "debug");
        assert!(warning.is_none());
        let (filter, _) = tracing_filter(Some("  "), "error");
        assert_eq!(filter.to_string(), "error");
    }

    #[test]
    fn a_bad_rust_log_falls_back_to_the_flag_default_with_a_warning() {
        let (filter, warning) = tracing_filter(Some("=[bad"), "trace");
        assert_eq!(filter.to_string(), "trace");
        assert!(warning.is_some_and(|warning| warning.contains("using trace")));
    }

    #[test]
    fn a_case_insensitive_json_format_is_read() {
        assert_eq!(parse_log_format(Some("JSON")).0, LogFormat::Json);
        assert_eq!(parse_log_format(Some("json")).0, LogFormat::Json);
        assert_eq!(parse_log_format(Some("text")).0, LogFormat::Text);
        assert_eq!(parse_log_format(None).0, LogFormat::Text);
    }

    #[test]
    fn an_unknown_log_format_falls_back_to_text_with_a_warning() {
        let (format, warning) = parse_log_format(Some("yaml"));
        assert_eq!(format, LogFormat::Text);
        assert!(warning.is_some_and(|warning| warning.contains("json or text")));
    }

    #[test]
    fn the_log_color_follows_no_color_and_clicolor_force() {
        let set = |value: &'static str| Some(std::ffi::OsStr::new(value));
        assert!(log_color(true, None, None));
        assert!(!log_color(false, None, None));
        assert!(log_color(true, set(""), None));
        assert!(!log_color(true, set("1"), None));
        assert!(log_color(false, None, set("1")));
        assert!(!log_color(false, None, set("0")));
        assert!(!log_color(false, None, set("")));
        assert!(!log_color(false, set("1"), set("1")));
        assert!(log_color(false, set(""), set("1")));
    }

    #[test]
    fn the_panic_hook_keeps_the_previous_one() {
        static CALLED: AtomicBool = AtomicBool::new(false);
        let _guard = PANIC_HOOK_LOCK.lock().expect("lock");
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| CALLED.store(true, Ordering::SeqCst)));
        install_panic_hook();
        let _ = std::panic::catch_unwind(|| panic!("hook test"));
        std::panic::set_hook(previous);
        assert!(CALLED.load(Ordering::SeqCst));
    }
}
