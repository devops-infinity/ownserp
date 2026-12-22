use clap_mangen::Man;
use clap_mangen::roff::{Roff, bold, roman};

use crate::cli;
use crate::exit::CommandExit;
use crate::guide::{EXIT_STATUS, HELP_PAGES};
use crate::output::show_raw;
use crate::ui::Page;

pub(crate) fn exit_code_help() -> String {
    let mut page = Page::new(None);
    page.sentence("Exit codes:");
    let rows: Vec<Vec<String>> = EXIT_STATUS
        .iter()
        .map(|(code, meaning)| vec![code.to_string(), (*meaning).to_owned()])
        .collect();
    page.table(2, &[], &rows);
    page.finish().trim_end().to_owned()
}

pub(crate) fn completions(shell: clap_complete::Shell) -> anyhow::Result<()> {
    show_raw(&completion_script(shell)?)
}

fn completion_script(shell: clap_complete::Shell) -> anyhow::Result<Vec<u8>> {
    let mut command = cli::command(None)?;
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut command, "ownserp", &mut script);
    Ok(script)
}

pub(crate) fn print_man(path: &[String]) -> anyhow::Result<()> {
    show_raw(&manual_page(path)?)
}

fn manual_page(path: &[String]) -> anyhow::Result<Vec<u8>> {
    let mut root = cli::command(None)?;
    root.build();
    let mut current = &root;
    for name in path {
        current = current.find_subcommand(name).ok_or_else(|| {
            CommandExit::usage(format!(
                "ownserp {} is not a command; run `ownserp --help` for the list",
                path.join(" ")
            ))
        })?;
    }
    let command = if path.is_empty() {
        cli::command(None)?
    } else {
        current
            .clone()
            .display_name(format!("ownserp-{}", path.join("-")))
    };
    let mut text = Vec::new();
    render(&command, &path.join(" "), &mut text)?;
    Ok(text)
}

fn render(command: &clap::Command, path: &str, writer: &mut Vec<u8>) -> anyhow::Result<()> {
    let page = Man::new(command.clone());
    page.render_title(writer)?;
    page.render_name_section(writer)?;
    page.render_synopsis_section(writer)?;
    page.render_description_section(writer)?;
    page.render_options_section(writer)?;
    if command.has_subcommands() {
        page.render_subcommands_section(writer)?;
    }
    render_examples(path, writer)?;
    render_exit_status(writer)?;
    page.render_version_section(writer)?;
    Ok(())
}

fn render_examples(path: &str, writer: &mut Vec<u8>) -> std::io::Result<()> {
    let examples = HELP_PAGES
        .iter()
        .find(|page| page.path == path)
        .map_or(&[] as &[&str], |page| page.examples);
    if examples.is_empty() {
        return Ok(());
    }
    let mut roff = Roff::default();
    roff.control("SH", ["EXAMPLES"]);
    for example in examples {
        roff.control("PP", []);
        roff.text([roman(*example)]);
    }
    roff.to_writer(writer)
}

fn render_exit_status(writer: &mut Vec<u8>) -> std::io::Result<()> {
    let mut roff = Roff::default();
    roff.control("SH", ["EXIT STATUS"]);
    for (code, meaning) in EXIT_STATUS {
        roff.control("TP", []);
        roff.text([bold(code.to_string())]);
        roff.text([roman(*meaning)]);
    }
    roff.to_writer(writer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit;

    fn page_of(words: &[&str]) -> String {
        let path: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        String::from_utf8(manual_page(&path).expect("page")).expect("utf8")
    }

    #[test]
    fn a_subcommand_gets_its_own_manual_page() {
        assert_eq!(page_of(&[]).matches(".TH ").count(), 1);
        let nested = page_of(&["audit", "verify"]);
        assert_eq!(nested.matches(".TH ").count(), 1);
        assert!(nested.contains("ownserp\\-audit\\-verify"), "{nested}");
        assert!(nested.contains("\\-\\-json"), "{nested}");
        assert!(page_of(&["search"]).contains("\\-\\-num"));
    }

    #[test]
    fn every_page_carries_its_examples_and_the_exit_status() {
        for words in [&[][..], &["search"], &["audit", "verify"]] {
            let page = page_of(words);
            assert!(page.contains(".SH EXAMPLES"), "{words:?}");
            assert!(page.contains(".SH \"EXIT STATUS\""), "{words:?}");
            assert!(page.contains("143"), "{words:?}");
            assert!(!page.contains('\u{1b}'), "{words:?}");
        }
    }

    #[test]
    fn an_unknown_nested_manual_page_names_the_whole_path() {
        let error = manual_page(&["audit".to_owned(), "nope".to_owned()]).expect_err("unknown");
        let exit = error.downcast_ref::<CommandExit>().expect("command exit");
        assert_eq!(exit.code, exit::USAGE);
        assert!(
            exit.message
                .as_deref()
                .is_some_and(|message| message.contains("ownserp audit nope is not a command")),
            "{error:#}"
        );
    }

    #[test]
    fn the_completion_script_names_the_tools_and_holds_no_color() {
        let script = completion_script(clap_complete::Shell::Bash).expect("script");
        let script = String::from_utf8(script).expect("utf8");
        assert!(script.contains("autocomplete"));
        assert!(!script.contains('\u{1b}'));
    }
}
