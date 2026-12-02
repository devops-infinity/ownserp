use std::fmt;
use std::io::{self, Write};

use ownserp_core::{SettingRow, Settings};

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

pub(crate) fn emit(text: &str) -> Result<(), PrintError> {
    let mut stdout = io::stdout().lock();
    match writeln!(stdout, "{text}") {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Err(PrintError::BrokenPipe),
        Err(error) => Err(PrintError::Io(error)),
    }
}

pub(crate) fn emit_lines(lines: &[String]) -> Result<(), PrintError> {
    lines.iter().try_for_each(|line| emit(line))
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

pub(crate) fn removed_variables_warning(removed: &[(String, String)]) -> Option<String> {
    if removed.is_empty() {
        return None;
    }
    let pairs: Vec<String> = removed
        .iter()
        .map(|(old, new)| format!("{old} is now {new}"))
        .collect();
    Some(format!(
        "ignored renamed variables: {}; set the new names, the old ones have no effect",
        pairs.join(", ")
    ))
}

pub(crate) fn report(message: &str) {
    let _ = writeln!(io::stderr().lock(), "ownserp: {message}");
}

pub(crate) fn warn_removed_variables(settings: &Settings) {
    if let Some(warning) = removed_variables_warning(&settings.removed_variables()) {
        report(&format!("warning: {warning}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_names_every_renamed_variable() {
        assert!(removed_variables_warning(&[]).is_none());
        let line = removed_variables_warning(&[
            ("OWN_SERPER_BIND".to_owned(), "OWNSERP_BIND".to_owned()),
            (
                "OWN_SERPER_LEDGER_DIR".to_owned(),
                "OWNSERP_LEDGER_DIR".to_owned(),
            ),
        ])
        .expect("warning");
        assert!(!line.contains('\n'));
        assert!(
            line.contains("OWN_SERPER_BIND is now OWNSERP_BIND"),
            "{line}"
        );
        assert!(
            line.contains("OWN_SERPER_LEDGER_DIR is now OWNSERP_LEDGER_DIR"),
            "{line}"
        );
        assert!(line.contains("no effect"), "{line}");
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
