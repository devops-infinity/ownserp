use anyhow::Context;
use ownserp_core::serde_json::Value;

use crate::exit::CommandExit;
use crate::ui::{self, Page, Problem, Row, Stream};

const COMMAND_START: &str = "ownserp ";
const PROGRAMS: [&str; 4] = ["ownserp", "chmod", "chown", "scripts/install.sh"];
const COMMAND_LEADS: [&str; 3] = ["run ownserp ", "Run ownserp ", "with ownserp "];
const AFTER_A_COMMAND: &[&str] = &[
    "to", "and", "then", "or", "if", "so", "because", "again", "when", "for", "instead", "is",
    "with", "in", "by", "first",
];

pub(crate) fn page() -> Page {
    Page::new(ui::width(Stream::Stdout))
}

pub(crate) fn show(page: Page) -> anyhow::Result<()> {
    ui::print(&page.finish()).context("writing to standard output")
}

pub(crate) fn show_raw(bytes: &[u8]) -> anyhow::Result<()> {
    ui::print_raw(bytes).context("writing to standard output")
}

pub(crate) fn json_line(value: &Value, is_pretty: bool) -> Vec<u8> {
    let mut text = if is_pretty {
        format!("{value:#}")
    } else {
        value.to_string()
    };
    text.push('\n');
    text.into_bytes()
}

pub(crate) fn print(json: bool, value: &Value, draw: impl FnOnce(&mut Page)) -> anyhow::Result<()> {
    if json {
        return show_raw(&json_line(value, false));
    }
    let mut page = page();
    draw(&mut page);
    show(page)
}

pub(crate) fn finish_after_print(
    outcome: anyhow::Result<()>,
    printed: anyhow::Result<()>,
) -> anyhow::Result<()> {
    outcome.and(printed)
}

pub(crate) fn tell(draw: impl FnOnce(&mut Page)) {
    let mut page = Page::new(ui::width(Stream::Stderr));
    draw(&mut page);
    ui::note(&page.finish());
}

pub(crate) fn warn(message: &str) {
    tell(|page| draw_warning(page, message));
}

pub(crate) fn draw_warning(page: &mut Page, message: &str) {
    let (what, fix) = split_advice(message);
    let details = if fix.is_empty() {
        Vec::new()
    } else {
        vec![Row::new("fix", &fix)]
    };
    page.change(&format!("warning: {what}"), details);
    for command in commands_in(message) {
        page.command(4, &command);
    }
}

pub(crate) fn report_failure(error: &anyhow::Error) {
    tell(|page| page.error(&problem_of(error)));
}

pub(crate) fn problem_of(error: &anyhow::Error) -> Problem {
    if let Some(command_exit) = error.downcast_ref::<CommandExit>() {
        let mut problem = problem_from(command_exit.message.as_deref().unwrap_or_default());
        if !command_exit.commands.is_empty() {
            problem.commands.clone_from(&command_exit.commands);
        }
        return problem;
    }
    match error.downcast_ref::<ownserp_core::Error>() {
        Some(core_error) => Problem {
            tried: contexts_of(error, core_error),
            ..core_problem(core_error)
        },
        None => Problem {
            what: error.to_string(),
            causes: error.chain().skip(1).map(ToString::to_string).collect(),
            ..Problem::default()
        },
    }
}

pub(crate) fn core_problem(error: &ownserp_core::Error) -> Problem {
    let remedy = error.remedy();
    let (what, fix) = match error {
        ownserp_core::Error::Config(message) => {
            let (what, advice) = split_advice(message);
            (what, format!("{advice} {remedy}").trim_start().to_owned())
        }
        _ => (error.to_string(), remedy.to_owned()),
    };
    let first_cause = std::error::Error::source(error);
    Problem {
        what,
        causes: std::iter::successors(first_cause, |cause| cause.source())
            .map(ToString::to_string)
            .collect(),
        commands: commands_in(&fix),
        fix,
        code: error.code().to_owned(),
        ..Problem::default()
    }
}

/// A message in the form `what is wrong; what to do` becomes a problem with both parts.
pub(crate) fn problem_from(message: &str) -> Problem {
    let (what, fix) = split_advice(message);
    Problem {
        what,
        fix,
        commands: commands_in(message),
        ..Problem::default()
    }
}

fn contexts_of(error: &anyhow::Error, core_error: &ownserp_core::Error) -> Vec<String> {
    let message = core_error.to_string();
    error
        .chain()
        .map(ToString::to_string)
        .take_while(|line| *line != message)
        .collect()
}

pub(crate) fn split_advice(message: &str) -> (String, String) {
    let Some((what, advice)) = message.split_once("; ") else {
        return (message.to_owned(), String::new());
    };
    (what.to_owned(), as_sentence(advice))
}

pub(crate) fn as_sentence(words: &str) -> String {
    let first_word = words.split_whitespace().next().unwrap_or_default();
    let is_name = PROGRAMS.contains(&first_word) || first_word.contains('_');
    let mut characters = words.chars();
    let first = characters.next().map_or_else(String::new, |first| {
        if is_name {
            first.to_string()
        } else {
            first.to_uppercase().collect()
        }
    });
    let rest = characters.as_str().trim_end_matches('.');
    let end = if rest.ends_with(':') { "" } else { "." };
    format!("{first}{rest}{end}")
}

/// The ownserp commands a sentence tells the reader to run: those in backticks, or else those after `run` or `with`.
pub(crate) fn commands_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = text
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|piece| piece.starts_with(COMMAND_START))
        .map(str::to_owned)
        .collect();
    if found.is_empty() {
        found = COMMAND_LEADS
            .iter()
            .flat_map(|lead| text.split(lead).skip(1))
            .map(plain_command)
            .filter(|command| command.starts_with(COMMAND_START))
            .collect();
    }
    let mut unique: Vec<String> = Vec::new();
    for command in found {
        if !unique.contains(&command) {
            unique.push(command);
        }
    }
    unique
}

fn plain_command(rest: &str) -> String {
    let mut words = vec!["ownserp"];
    let mut following = rest.split_whitespace().peekable();
    while let Some(word) = following.next() {
        let names_a_place = word == "on" && following.peek() == Some(&"the");
        if names_a_place || AFTER_A_COMMAND.contains(&word) || word.starts_with('(') {
            break;
        }
        let bare = word.trim_end_matches([',', ';', '.', ':', ')']);
        words.push(bare);
        if bare.len() < word.len() {
            break;
        }
    }
    words.join(" ")
}

/// A count with its word, such as `1 credit` or `3 credits`.
pub(crate) fn plural<N: std::fmt::Display + PartialEq + From<u8>>(count: N, one: &str) -> String {
    counted(count, one, &format!("{one}s"))
}

pub(crate) fn counted<N: std::fmt::Display + PartialEq + From<u8>>(
    count: N,
    one: &str,
    many: &str,
) -> String {
    let word = if count == N::from(1) { one } else { many };
    format!("{count} {word}")
}

pub(crate) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

pub(crate) fn shell_word(text: &str) -> String {
    let is_plain =
        |character: char| character.is_ascii_alphanumeric() || "/._-+:@%=,".contains(character);
    if !text.is_empty() && text.chars().all(is_plain) {
        text.to_owned()
    } else {
        shell_quote(text)
    }
}

pub(crate) fn removed_variables_warning(removed: &[(String, Option<String>)]) -> Option<String> {
    if removed.is_empty() {
        return None;
    }
    let pairs: Vec<String> = removed
        .iter()
        .map(|(old, new)| match new {
            Some(new) => format!("{old} is now {new}"),
            None => format!("{old} is removed with no replacement"),
        })
        .collect();
    Some(format!(
        "ignored removed variables: {}; move each value to the profile key or name shown, then unset the removed variables, because they have no effect",
        pairs.join(", ")
    ))
}

fn draw_removed_variables(page: &mut Page, removed: &[(String, Option<String>)]) {
    let rows = removed
        .iter()
        .map(|(old, new)| match new {
            Some(new) => Row::new(old, &format!("is now {new}")),
            None => Row::new(old, "is removed with no replacement"),
        })
        .chain([Row::new(
            "fix",
            "Move each value to the profile key shown, then unset the variable.",
        )])
        .collect();
    page.change("warning: ignored removed variables", rows);
}

pub(crate) fn warn_removed_variables() {
    let removed = ownserp_core::removed_variables_set();
    if !removed.is_empty() {
        tell(|page| draw_removed_variables(page, &removed));
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use crate::ui::Page;

    pub(crate) fn drawn(width: Option<usize>, draw: impl FnOnce(&mut Page)) -> String {
        let mut page = Page::new(width);
        draw(&mut page);
        anstream::adapter::strip_str(&page.finish()).to_string()
    }

    pub(crate) fn at_both_widths(draw: impl Fn(&mut Page)) -> String {
        [80, 40]
            .map(|width| {
                format!(
                    "===== {width} columns =====\n{}",
                    drawn(Some(width), |page| draw(page))
                )
            })
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use ownserp_core::serde_json::json;

    use super::fixtures::drawn;
    use super::*;

    #[test]
    fn a_json_line_is_one_document_and_a_newline() {
        let value = json!({"ok": true, "rows": [1, 2]});
        let compact = String::from_utf8(json_line(&value, false)).expect("utf8");
        assert_eq!(compact, "{\"ok\":true,\"rows\":[1,2]}\n");
        let pretty = String::from_utf8(json_line(&value, true)).expect("utf8");
        assert!(pretty.ends_with("}\n"), "{pretty}");
        assert!(pretty.lines().count() > 1, "{pretty}");
        assert_eq!(
            ownserp_core::serde_json::from_str::<Value>(&pretty).expect("json"),
            value
        );
    }

    #[test]
    fn each_removed_variable_has_its_own_row_and_one_json_line_names_them_all() {
        assert!(removed_variables_warning(&[]).is_none());
        let removed = [
            (
                "OWNSERP_CACHE_TTL_SECS".to_owned(),
                Some("the cache_ttl_secs profile key".to_owned()),
            ),
            ("OWNSERP_TRUSTED_PROXIES".to_owned(), None),
        ];
        let line = removed_variables_warning(&removed).expect("warning");
        assert!(!line.contains('\n'));
        assert_eq!(
            line,
            "ignored removed variables: OWNSERP_CACHE_TTL_SECS is now the cache_ttl_secs profile key, OWNSERP_TRUSTED_PROXIES is removed with no replacement; move each value to the profile key or name shown, then unset the removed variables, because they have no effect"
        );
        assert_eq!(
            drawn(None, |page| draw_removed_variables(page, &removed)),
            "warning: ignored removed variables\n  OWNSERP_CACHE_TTL_SECS: is now the cache_ttl_secs profile key\n  OWNSERP_TRUSTED_PROXIES: is removed with no replacement\n  fix: Move each value to the profile key shown, then unset the variable.\n"
        );
    }

    #[test]
    fn a_print_failure_never_hides_a_failed_outcome() {
        let failed = finish_after_print(
            Err(CommandExit::silent(crate::exit::REFUSED)),
            Err(anyhow::anyhow!("closed")),
        )
        .expect_err("failure");
        assert_eq!(
            failed.downcast_ref::<CommandExit>().map(|exit| exit.code),
            Some(crate::exit::REFUSED)
        );
        assert!(finish_after_print(Ok(()), Err(anyhow::anyhow!("full"))).is_err());
        assert!(finish_after_print(Ok(()), Ok(())).is_ok());
    }

    #[test]
    fn a_message_with_advice_becomes_what_and_fix_with_its_command_alone() {
        let error = CommandExit::usage(
            "the store holds no token named ci; run `ownserp token list` to see them",
        );
        assert_eq!(
            drawn(None, |page| page.error(&problem_of(&error))),
            "error: the store holds no token named ci\n  fix: Run `ownserp token list` to see them.\n    ownserp token list\n"
        );
        let named = CommandExit::with_commands(
            crate::exit::USAGE,
            "nothing was removed; run it with --yes",
            vec!["ownserp audit remove --yes".to_owned()],
        );
        assert_eq!(problem_of(&named).commands, ["ownserp audit remove --yes"]);
    }

    #[test]
    fn a_command_is_found_in_backticks_or_after_the_word_run() {
        for (text, expected) in [
            (
                "Set it, or run `ownserp config set-api-key`, then restart; `lsof` helps too.",
                &["ownserp config set-api-key"][..],
            ),
            (
                "run ownserp skill auto-install on to turn it on again",
                &["ownserp skill auto-install on"],
            ),
            (
                "run ownserp passage-model sync on the server to install the passage model",
                &["ownserp passage-model sync"],
            ),
            (
                "use that build, or run ownserp skill install --tool codex",
                &["ownserp skill install --tool codex"],
            ),
            (
                "create a replacement with ownserp token create, then run ownserp token revoke 1a2b3c4d",
                &["ownserp token revoke 1a2b3c4d", "ownserp token create"],
            ),
            (
                "pick another name, or run ownserp token remove ci --yes first",
                &["ownserp token remove ci --yes"],
            ),
            (
                "restart the server, because ownserp serve reads it once",
                &[],
            ),
        ] {
            assert_eq!(commands_in(text), expected, "{text}");
        }
    }

    #[test]
    fn a_core_error_names_its_context_its_cause_its_fix_and_its_code() {
        let error = anyhow::Error::from(ownserp_core::Error::MissingApiKey { cause: None })
            .context("resolving settings");
        let problem = problem_of(&error);
        assert_eq!(problem.what, "missing Serper API key");
        assert_eq!(problem.tried, ["resolving settings"]);
        assert_eq!(problem.commands, ["ownserp config set-api-key"]);
        assert_eq!(problem.code, "ownserp.auth_missing");
        let refused =
            ownserp_core::Error::connect_failed(std::io::Error::other("connection refused"));
        assert_eq!(core_problem(&refused).causes, ["connection refused"]);
        let plain = anyhow::anyhow!("disk full").context("writing the file");
        let problem = problem_of(&plain);
        assert_eq!(problem.what, "writing the file");
        assert_eq!(problem.causes, ["disk full"]);
    }

    #[test]
    fn a_sentence_starts_with_a_capital_unless_it_starts_with_a_name() {
        assert_eq!(as_sentence("top up the account"), "Top up the account.");
        assert_eq!(as_sentence("env_vars passes it"), "env_vars passes it.");
        assert_eq!(
            as_sentence("ownserp doctor shows it."),
            "ownserp doctor shows it."
        );
    }

    #[test]
    fn a_shell_word_is_quoted_only_when_it_has_to_be() {
        assert_eq!(shell_word("/home/sam/a-b.toml"), "/home/sam/a-b.toml");
        assert_eq!(shell_word("/home/sam o'neil/a"), r"'/home/sam o'\''neil/a'");
        assert_eq!(shell_word("$(id)"), "'$(id)'");
        assert_eq!(shell_word(""), "''");
        assert_eq!(shell_quote("/home/sam/a-b.toml"), "'/home/sam/a-b.toml'");
    }
}
