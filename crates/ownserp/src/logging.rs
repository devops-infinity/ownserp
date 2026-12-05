use std::io::IsTerminal;

use crate::output;

pub(crate) fn init_tracing(fallback: &str) {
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

pub(crate) fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        tracing::error!(panic = %panic_info, "process panicked");
        previous(panic_info);
    }));
}

fn flag_filter(level: &str) -> tracing_subscriber::EnvFilter {
    // rmcp logs whole requests and results, queries included, below info.
    if matches!(level, "debug" | "trace") {
        tracing_subscriber::EnvFilter::new(format!("{level},rmcp=info"))
    } else {
        tracing_subscriber::EnvFilter::new(level)
    }
}

fn capped_rmcp(directives: &str) -> String {
    let parts = || directives.split(',').map(str::trim);
    let names_rmcp = parts().any(|directive| directive.starts_with("rmcp"));
    let verbose_default = parts().any(|directive| {
        directive.eq_ignore_ascii_case("debug") || directive.eq_ignore_ascii_case("trace")
    });
    if verbose_default && !names_rmcp {
        format!("{directives},rmcp=info")
    } else {
        directives.to_owned()
    }
}

fn tracing_filter(
    rust_log: Option<&str>,
    fallback: &str,
) -> (tracing_subscriber::EnvFilter, Option<String>) {
    match rust_log.map(str::trim).filter(|value| !value.is_empty()) {
        None => (flag_filter(fallback), None),
        Some(directives) => match tracing_subscriber::EnvFilter::try_new(capped_rmcp(directives)) {
            Ok(filter) => (filter, None),
            Err(error) => (
                flag_filter(fallback),
                Some(format!(
                    "RUST_LOG is not a valid filter ({error}); using {fallback}"
                )),
            ),
        },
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    static PANIC_HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn directives(filter: &tracing_subscriber::EnvFilter) -> BTreeSet<String> {
        filter.to_string().split(',').map(str::to_owned).collect()
    }

    fn set_of(expected: &[&str]) -> BTreeSet<String> {
        expected.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn rust_log_wins_over_the_flag_default() {
        let (filter, warning) = tracing_filter(Some("warn"), "debug");
        assert_eq!(filter.to_string(), "warn");
        assert!(warning.is_none());
        let (filter, warning) = tracing_filter(None, "debug");
        assert_eq!(directives(&filter), set_of(&["debug", "rmcp=info"]));
        assert!(warning.is_none());
        let (filter, _) = tracing_filter(Some("debug"), "info");
        assert_eq!(directives(&filter), set_of(&["debug", "rmcp=info"]));
        let (filter, _) = tracing_filter(Some("  "), "error");
        assert_eq!(filter.to_string(), "error");
    }

    #[test]
    fn a_bad_rust_log_falls_back_to_the_flag_default_with_a_warning() {
        let (filter, warning) = tracing_filter(Some("=[bad"), "trace");
        assert_eq!(directives(&filter), set_of(&["trace", "rmcp=info"]));
        assert!(warning.is_some_and(|warning| warning.contains("using trace")));
    }

    #[test]
    fn a_quiet_flag_level_never_raises_rmcp_to_info() {
        for level in ["error", "warn", "info"] {
            let (filter, _) = tracing_filter(None, level);
            assert_eq!(directives(&filter), set_of(&[level]), "{level}");
        }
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

    #[test]
    fn rust_log_keeps_rmcp_at_info_unless_it_names_rmcp() {
        assert_eq!(capped_rmcp("debug"), "debug,rmcp=info");
        assert_eq!(
            capped_rmcp("hyper=warn,TRACE"),
            "hyper=warn,TRACE,rmcp=info"
        );
        assert_eq!(capped_rmcp("warn"), "warn");
        assert_eq!(
            capped_rmcp("ownserp=trace,hyper=warn"),
            "ownserp=trace,hyper=warn"
        );
        assert_eq!(capped_rmcp("debug,rmcp=debug"), "debug,rmcp=debug");
        assert_eq!(capped_rmcp("rmcp::service=trace"), "rmcp::service=trace");
    }
}
