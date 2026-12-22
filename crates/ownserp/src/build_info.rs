use std::sync::OnceLock;

pub(crate) const ISSUES_URL: &str = "https://github.com/devops-infinity/ownserp/issues/new";

const COMMIT: &str = env!("OWNSERP_BUILD_COMMIT");
const DATE: &str = env!("OWNSERP_BUILD_DATE");

pub(crate) fn version_line() -> &'static str {
    static LINE: OnceLock<String> = OnceLock::new();
    LINE.get_or_init(|| {
        format!(
            "{} (commit {COMMIT}, built {DATE})",
            env!("CARGO_PKG_VERSION")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_line_is_one_line_with_the_commit_and_a_calendar_date() {
        let line = version_line();
        assert!(line.starts_with(env!("CARGO_PKG_VERSION")), "{line}");
        assert!(line.contains("(commit "), "{line}");
        assert!(!line.contains('\n'), "{line}");
        let widths: Vec<usize> = DATE.split('-').map(str::len).collect();
        assert_eq!(widths, [4, 2, 2], "{DATE}");
    }
}
