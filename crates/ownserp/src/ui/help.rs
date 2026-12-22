use clap::builder::styling::Styles;
use clap::{Arg, Command};

use super::page::{BOLD, BOLD_RED, GREEN, Page, Problem, YELLOW};
use super::stream::{note, print};

pub(crate) const GLOBAL_OPTIONS: &str = "Global options";
const STYLES: Styles = Styles::plain()
    .header(BOLD)
    .usage(BOLD)
    .literal(BOLD)
    .error(BOLD_RED)
    .valid(GREEN)
    .invalid(YELLOW);

const HELP_LIMIT: usize = 100;
const SHORT_FOOTER: &str = "Use --help for the full text, the defaults, and the variables.";
const TIP: &str = "tip: ";

type CommandGroup = (&'static str, &'static [&'static str]);

#[derive(Debug, Clone, Copy)]
pub(crate) struct HelpPage {
    pub path: &'static str,
    pub examples: &'static [&'static str],
    pub groups: &'static [CommandGroup],
    pub note: &'static str,
}

struct HelpLayout<'a> {
    pages: &'a [HelpPage],
    variables: &'a [(&'a str, &'a str)],
    long_footer: &'a str,
    width: Option<usize>,
}

pub(crate) fn lay_out_help(
    command: Command,
    pages: &[HelpPage],
    variables: &[(&str, &str)],
    long_footer: &str,
    width: Option<usize>,
) -> Command {
    let width = width.map(|width| width.min(HELP_LIMIT));
    let layout = HelpLayout {
        pages,
        variables,
        long_footer,
        width,
    };
    layout
        .apply(command, String::new())
        .styles(STYLES)
        .term_width(width.unwrap_or_default())
}

impl HelpLayout<'_> {
    fn apply(&self, command: Command, path: String) -> Command {
        let page = self.pages.iter().find(|page| page.path == path);
        let template = self.template(&command, page);
        let mut command = command
            .help_template(template)
            .mut_args(|arg| self.explain(arg));
        let note = page.map_or("", |page| page.note);
        command = command
            .after_help(format!("{note}\n{SHORT_FOOTER}").trim_start().to_owned())
            .after_long_help(
                format!("{note}\n\n{}", self.long_footer)
                    .trim_start()
                    .to_owned(),
            );
        let names: Vec<String> = command
            .get_subcommands()
            .map(|subcommand| subcommand.get_name().to_owned())
            .collect();
        names.into_iter().fold(command, |command, name| {
            let nested = format!("{path} {name}").trim_start().to_owned();
            command.mut_subcommand(name, |subcommand| self.apply(subcommand, nested))
        })
    }

    fn template(&self, command: &Command, page: Option<&HelpPage>) -> String {
        let mut body = Page::new(self.width);
        if let Some(page) = page {
            if !page.examples.is_empty() {
                body.heading("Examples");
                for example in page.examples {
                    body.command(2, example);
                }
            }
            command_groups(&mut body, command, page.groups);
        }
        let arguments = if command.has_subcommands() {
            body.heading(GLOBAL_OPTIONS);
            "{options}"
        } else {
            body.blank();
            "{all-args}"
        };
        format!(
            "{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n{}{arguments}{{after-help}}",
            body.finish()
        )
    }

    fn explain(&self, arg: Arg) -> Arg {
        let mut facts = Vec::new();
        let takes_value = arg.get_action().takes_values();
        if takes_value {
            let defaults = joined(
                arg.get_default_values()
                    .iter()
                    .map(|value| value.to_string_lossy().into_owned())
                    .filter(|value| !value.is_empty()),
            );
            if !defaults.is_empty() {
                facts.push(format!("Default: {defaults}."));
            }
            let accepted = joined(
                arg.get_possible_values()
                    .iter()
                    .filter(|value| !value.is_hide_set())
                    .map(|value| value.get_name().to_owned()),
            );
            if !accepted.is_empty() {
                facts.push(format!("Values: {accepted}."));
            }
        }
        let variable = self
            .variables
            .iter()
            .find(|(long, _)| arg.get_long() == Some(long));
        if let Some((_, variable)) = variable {
            facts.push(format!("Variable: {variable}."));
        }
        let text = arg
            .get_long_help()
            .or_else(|| arg.get_help())
            .map(ToString::to_string)
            .unwrap_or_default();
        let arg = if takes_value {
            arg.hide_default_value(true).hide_possible_values(true)
        } else {
            arg
        };
        let end = if text.ends_with('.') { "" } else { "." };
        arg.long_help(
            format!("{text}{end}\n{}", facts.join(" "))
                .trim_end()
                .to_owned(),
        )
    }
}

fn joined(values: impl Iterator<Item = String>) -> String {
    values.collect::<Vec<_>>().join(", ")
}

fn command_groups(body: &mut Page, command: &Command, groups: &[CommandGroup]) {
    let widest = groups
        .iter()
        .flat_map(|(_, names)| names.iter())
        .map(|name| name.len())
        .max()
        .unwrap_or_default();
    for (heading, names) in groups {
        body.heading(heading);
        let rows: Vec<Vec<String>> = names
            .iter()
            .filter_map(|name| command.find_subcommand(name))
            .map(|subcommand| {
                let about = subcommand.get_about().map(ToString::to_string);
                vec![
                    format!("{:<widest$}", subcommand.get_name()),
                    about.unwrap_or_default(),
                ]
            })
            .collect();
        body.table(2, &[], &rows);
    }
}

pub(crate) fn show_help(answer: &clap::Error) -> std::io::Result<()> {
    let text = answer.render().ansi().to_string();
    if answer.use_stderr() {
        note(&text);
        Ok(())
    } else {
        print(&text)
    }
}

pub(crate) fn usage_problem(error: &clap::Error, code: &str) -> Problem {
    let rendered = error.render().to_string();
    let mut what = Vec::new();
    let mut advice = Vec::new();
    let mut is_message = true;
    let mut program = String::new();
    for line in rendered.lines().map(str::trim) {
        if line.is_empty() {
            is_message = false;
        } else if let Some(usage) = line.strip_prefix("Usage: ") {
            program = usage
                .split_whitespace()
                .take_while(|word| !word.starts_with(['[', '<', '-', '(']))
                .collect::<Vec<_>>()
                .join(" ");
        } else if let Some(tip) = line.strip_prefix(TIP) {
            advice.push(sentence(tip));
        } else if let Some(values) = line
            .strip_prefix("[possible values: ")
            .and_then(|values| values.strip_suffix(']'))
        {
            advice.push(format!("Use one of: {values}."));
        } else if is_message {
            what.push(line.strip_prefix("error: ").unwrap_or(line));
        }
    }
    let mut commands = Vec::new();
    if !program.is_empty() {
        advice.push("See what the command accepts:".to_owned());
        commands.push(format!("{program} --help"));
    }
    Problem {
        what: what.join(" "),
        fix: advice.join(" "),
        commands,
        code: code.to_owned(),
        ..Problem::default()
    }
}

fn sentence(words: &str) -> String {
    let mut characters = words.chars();
    let first = characters.next().map(|first| first.to_uppercase());
    let rest = characters.as_str().trim_end_matches('.');
    format!(
        "{}{rest}.",
        first.map(String::from_iter).unwrap_or_default()
    )
}
