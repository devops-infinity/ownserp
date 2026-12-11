use std::fmt;
use std::io::{self, Write};

use ownserp_core::SettingRow;
use ownserp_core::serde_json::Value;

#[derive(Debug)]
pub(crate) enum PrintError {
    BrokenPipe,
    Io(io::Error),
}

impl PrintError {
    pub(crate) const fn is_broken_pipe(&self) -> bool {
        matches!(self, Self::BrokenPipe)
    }
}

impl fmt::Display for PrintError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BrokenPipe => formatter.write_str("the reader closed the output"),
            Self::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for PrintError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BrokenPipe => None,
            Self::Io(error) => Some(error),
        }
    }
}

impl From<io::Error> for PrintError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::BrokenPipe {
            Self::BrokenPipe
        } else {
            Self::Io(error)
        }
    }
}

pub(crate) fn emit(text: &str) -> Result<(), PrintError> {
    writeln!(io::stdout().lock(), "{text}")?;
    Ok(())
}

pub(crate) fn emit_lines(lines: &[String]) -> Result<(), PrintError> {
    lines.iter().try_for_each(|line| emit(line))
}

fn write_bytes(mut writer: impl Write, bytes: &[u8]) -> Result<(), PrintError> {
    writer.write_all(bytes)?;
    writer.flush()?;
    Ok(())
}

pub(crate) fn write_output(writer: impl Write, bytes: &[u8]) -> anyhow::Result<()> {
    Ok(write_bytes(writer, bytes)?)
}

pub(crate) fn json_line(value: &Value, pretty: bool) -> Vec<u8> {
    let mut text = if pretty {
        format!("{value:#}")
    } else {
        value.to_string()
    };
    text.push('\n');
    text.into_bytes()
}

pub(crate) fn rendered(json: bool, value: &Value, lines: &[String]) -> Vec<u8> {
    if json {
        return json_line(value, false);
    }
    lines
        .iter()
        .flat_map(|line| line.bytes().chain(std::iter::once(b'\n')))
        .collect()
}

pub(crate) fn print(json: bool, value: &Value, lines: &[String]) -> Result<(), PrintError> {
    write_bytes(io::stdout().lock(), &rendered(json, value, lines))
}

pub(crate) fn finish_after_print(
    outcome: anyhow::Result<()>,
    printed: Result<(), PrintError>,
) -> anyhow::Result<()> {
    match (outcome, printed) {
        (Err(failure), _) => Err(failure),
        (Ok(()), Err(error)) => Err(anyhow::Error::from(error)),
        (Ok(()), Ok(())) => Ok(()),
    }
}

pub(crate) fn setting_lines(row: &SettingRow) -> Vec<String> {
    let origin = row
        .set_by
        .map_or_else(String::new, |name| format!(", {name}"));
    let mut lines = vec![format!(
        "  {}: {} ({}{origin})",
        row.name,
        row.value,
        row.source.label()
    )];
    if let Some(note) = &row.note {
        lines.push(format!("    note: {note}"));
    }
    lines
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

pub(crate) fn report(message: &str) {
    let _ = writeln!(io::stderr().lock(), "ownserp: {message}");
}

pub(crate) fn warn_removed_variables() {
    if let Some(warning) = removed_variables_warning(&ownserp_core::removed_variables_set()) {
        report(&format!("warning: {warning}"));
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use std::io::{self, Write};

    pub(crate) struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use ownserp_core::serde_json::json;

    use super::*;

    #[test]
    fn a_closed_pipe_is_a_broken_pipe_and_other_failures_stay_io() {
        let error = write_output(fixtures::ClosedPipe, b"text").expect_err("closed pipe");
        assert!(
            error
                .downcast_ref::<PrintError>()
                .is_some_and(PrintError::is_broken_pipe)
        );
        let other = PrintError::from(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        assert!(matches!(other, PrintError::Io(_)), "{other:?}");
        let mut buffer = Vec::new();
        write_output(&mut buffer, b"text").expect("write");
        assert_eq!(buffer, b"text");
    }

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
    fn the_rendering_follows_the_json_flag() {
        let value = json!({"ok": true});
        let lines = ["first".to_owned(), "second".to_owned()];
        assert_eq!(rendered(false, &value, &lines), b"first\nsecond\n");
        assert_eq!(rendered(true, &value, &lines), b"{\"ok\":true}\n");
        assert!(rendered(false, &value, &[]).is_empty());
    }

    #[test]
    fn one_line_names_every_renamed_variable() {
        assert!(removed_variables_warning(&[]).is_none());
        let line = removed_variables_warning(&[
            (
                "OWNSERP_CACHE_TTL_SECS".to_owned(),
                Some("the cache_ttl_secs profile key".to_owned()),
            ),
            (
                "OWNSERP_DEFAULT_FRESHNESS".to_owned(),
                Some("the default_freshness profile key".to_owned()),
            ),
            (
                "OWNSERP_SESSION_BUDGET_CREDITS".to_owned(),
                Some("the session_budget_credits profile key".to_owned()),
            ),
            ("OWNSERP_TRUSTED_PROXIES".to_owned(), None),
        ])
        .expect("warning");
        assert!(!line.contains('\n'));
        assert!(
            line.contains("OWNSERP_CACHE_TTL_SECS is now the cache_ttl_secs profile key"),
            "{line}"
        );
        assert!(
            line.contains("OWNSERP_DEFAULT_FRESHNESS is now the default_freshness profile key"),
            "{line}"
        );
        assert!(
            line.contains(
                "OWNSERP_SESSION_BUDGET_CREDITS is now the session_budget_credits profile key"
            ),
            "{line}"
        );
        assert!(
            line.contains("OWNSERP_TRUSTED_PROXIES is removed with no replacement"),
            "{line}"
        );
        assert!(
            line.ends_with(
                "move each value to the profile key or name shown, then unset the removed variables, because they have no effect"
            ),
            "{line}"
        );
    }

    #[test]
    fn a_print_failure_never_hides_a_failed_outcome() {
        let failed = finish_after_print(
            Err(crate::exit::CommandExit::silent(crate::exit::FAILURE)),
            Err(PrintError::BrokenPipe),
        )
        .expect_err("failure");
        assert_eq!(
            failed
                .downcast_ref::<crate::exit::CommandExit>()
                .map(|exit| exit.code),
            Some(crate::exit::FAILURE)
        );
        let closed = finish_after_print(Ok(()), Err(PrintError::BrokenPipe)).expect_err("pipe");
        assert!(
            closed
                .downcast_ref::<PrintError>()
                .is_some_and(PrintError::is_broken_pipe)
        );
        assert!(finish_after_print(Ok(()), Ok(())).is_ok());
    }
}
