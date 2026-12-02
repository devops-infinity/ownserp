use std::io::Write;

use anyhow::Context;

use crate::cli;
use crate::exit::CommandExit;
use crate::output::{PrintError, write_output};

pub(crate) fn completions(writer: impl Write, shell: clap_complete::Shell) -> anyhow::Result<()> {
    let mut command = cli::command()?;
    let mut buffer = Vec::new();
    clap_complete::generate(shell, &mut command, "ownserp", &mut buffer);
    write_output(writer, &buffer)
}

pub(crate) fn print_man(writer: impl Write, path: &[String]) -> anyhow::Result<()> {
    let mut buffer = Vec::new();
    render_man(&mut buffer, path)?;
    write_output(writer, &buffer)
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
                CommandExit::usage(format!(
                    "ownserp {} is not a command; run ownserp --help for the list",
                    path.join(" ")
                ))
            })?;
        }
        current
            .clone()
            .display_name(format!("ownserp-{}", path.join("-")))
    };
    clap_mangen::Man::new(page)
        .render(&mut writer)
        .map_err(PrintError::from)
        .context("rendering the manual page")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit;
    use crate::output::fixtures::ClosedPipe;

    fn is_broken_pipe(error: &anyhow::Error) -> bool {
        error
            .downcast_ref::<PrintError>()
            .is_some_and(PrintError::is_broken_pipe)
    }

    #[test]
    fn a_closed_pipe_from_completions_reads_as_success() {
        let error =
            completions(ClosedPipe, clap_complete::Shell::Bash).expect_err("closed pipe");
        assert!(is_broken_pipe(&error), "{error:#}");
    }

    #[test]
    fn a_closed_pipe_from_the_manual_page_reads_as_success() {
        let rendered = render_man(ClosedPipe, &[]).expect_err("closed pipe");
        assert!(is_broken_pipe(&rendered), "{rendered:#}");
        let printed = print_man(ClosedPipe, &[]).expect_err("closed pipe");
        assert!(is_broken_pipe(&printed), "{printed:#}");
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
    fn an_unknown_nested_manual_page_names_the_whole_path() {
        let error = render_man(Vec::new(), &["audit".to_owned(), "nope".to_owned()])
            .expect_err("unknown");
        let exit = error.downcast_ref::<CommandExit>().expect("command exit");
        assert_eq!(exit.code, exit::USAGE);
        assert!(
            exit.message
                .as_deref()
                .is_some_and(|message| message.contains("ownserp audit nope is not a command")),
            "{error:#}"
        );
    }
}
