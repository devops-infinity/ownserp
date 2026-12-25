use std::io::{IsTerminal, Write};
use std::panic::PanicHookInfo;
use std::sync::OnceLock;

use anstream::ColorChoice;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{rfc3339, unix_now};

use crate::ui::Problem;
use crate::{build_info, output};

static LOG_FORMAT: OnceLock<LogFormat> = OnceLock::new();

pub(crate) fn init_tracing(fallback: &str) {
    let rust_log = std::env::var("RUST_LOG").ok();
    let (filter, filter_warning) = tracing_filter(rust_log.as_deref(), fallback);
    if let Some(warning) = filter_warning {
        output::warn(&warning);
    }
    let raw_format = std::env::var("OWNSERP_LOG_FORMAT").ok();
    let (format, warning) = parse_log_format(raw_format.as_deref());
    if let Some(warning) = warning {
        output::warn(&warning);
    }
    let _ = LOG_FORMAT.set(format);
    if format == LogFormat::Json {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .log_internal_errors(false)
            .json()
            .init();
    } else {
        let has_color = log_color(ColorChoice::global(), std::io::stderr().is_terminal());
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .log_internal_errors(false)
            .with_ansi(has_color)
            .init();
    }
}

pub(crate) fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_details| {
        if let Some(place) = panic_details.location() {
            let message = panic_details.payload_as_str().unwrap_or_default();
            ownserp_core::note_panic(place.file(), place.line(), message);
        }
        let has_backtrace = backtrace_requested();
        if LOG_FORMAT.get() == Some(&LogFormat::Json) {
            let backtrace =
                has_backtrace.then(|| std::backtrace::Backtrace::force_capture().to_string());
            let line = output::json_line(&panic_entry(panic_details, backtrace.as_deref()), false);
            let _ = std::io::stderr().lock().write_all(&line);
            return;
        }
        output::tell(|page| page.error(&panic_problem(panic_details, has_backtrace)));
        if has_backtrace {
            previous(panic_details);
        }
    }));
}

fn panic_message() -> String {
    format!(
        "ownserp {} stopped unexpectedly; this is a bug",
        build_info::version_line()
    )
}

fn panic_entry(panic_details: &PanicHookInfo<'_>, backtrace: Option<&str>) -> Value {
    let mut fields = json!({
        "message": format!("{}; report it at {}", panic_message(), build_info::ISSUES_URL),
        "panic": panic_details.to_string(),
    });
    if let (Some(members), Some(backtrace)) = (fields.as_object_mut(), backtrace) {
        members.insert("backtrace".to_owned(), json!(backtrace));
    }
    json!({
        "timestamp": rfc3339(unix_now()),
        "level": "ERROR",
        "fields": fields,
        "target": "ownserp",
    })
}

fn panic_problem(panic_details: &PanicHookInfo<'_>, has_backtrace: bool) -> Problem {
    Problem {
        what: panic_message(),
        causes: if has_backtrace {
            Vec::new()
        } else {
            vec![panic_details.to_string()]
        },
        fix: "Report it with these lines at:".to_owned(),
        commands: vec![build_info::ISSUES_URL.to_owned()],
        ..Problem::default()
    }
}

fn backtrace_requested() -> bool {
    std::env::var("RUST_BACKTRACE").is_ok_and(|setting| setting != "0")
}

fn flag_filter(level: &str) -> tracing_subscriber::EnvFilter {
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
                    "RUST_LOG is not a valid filter ({error}); fix or unset it, because this run logs at {fallback}"
                )),
            ),
        },
    }
}

fn log_color(chosen: ColorChoice, stderr_is_terminal: bool) -> bool {
    match chosen {
        ColorChoice::Auto => stderr_is_terminal,
        ColorChoice::Never => false,
        ColorChoice::Always | ColorChoice::AlwaysAnsi => true,
    }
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
                "OWNSERP_LOG_FORMAT is {value:?}; use json or text, because this run logs as text"
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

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
        assert!(warning.is_some_and(|warning| warning.contains("logs at trace")));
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
    fn the_log_color_follows_the_one_color_choice() {
        for (chosen, is_terminal, expected) in [
            (ColorChoice::Auto, true, true),
            (ColorChoice::Auto, false, false),
            (ColorChoice::Always, false, true),
            (ColorChoice::Never, true, false),
        ] {
            assert_eq!(log_color(chosen, is_terminal), expected, "{chosen:?}");
        }
    }

    fn shown_for(
        message: &'static str,
        show: impl Fn(&PanicHookInfo<'_>) -> String + Send + Sync + 'static,
    ) -> String {
        let _guard = PANIC_HOOK_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let captured = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let captured_for_hook = std::sync::Arc::clone(&captured);
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic_details| {
            if panic_details.to_string().contains("deliberate test panic")
                && let Ok(mut text) = captured_for_hook.lock()
            {
                text.push_str(&show(panic_details));
            }
        }));
        let caught = std::panic::catch_unwind(|| panic!("{message}"));
        std::panic::set_hook(previous);
        assert!(caught.is_err());
        let text = captured.lock().expect("lock");
        text.clone()
    }

    fn report_of(has_backtrace: bool, message: &'static str) -> String {
        shown_for(message, move |panic_details| {
            crate::output::fixtures::drawn(None, |page| {
                page.error(&panic_problem(panic_details, has_backtrace));
            })
        })
    }

    #[test]
    fn a_panic_under_json_logs_is_one_json_line_like_the_others() {
        for backtrace in [None, Some("0: main\n1: start")] {
            let line = shown_for("a deliberate test panic\nover two lines", move |details| {
                String::from_utf8(output::json_line(&panic_entry(details, backtrace), false))
                    .expect("utf8")
            });
            assert_eq!(line.lines().count(), 1, "{line}");
            let entry: Value = ownserp_core::serde_json::from_str(&line).expect("json");
            assert_eq!(entry["level"], "ERROR");
            assert_eq!(entry["target"], "ownserp");
            let fields = &entry["fields"];
            assert!(
                fields["panic"]
                    .as_str()
                    .is_some_and(|text| text.contains("deliberate test panic\nover")),
                "{line}"
            );
            assert!(
                fields["message"]
                    .as_str()
                    .is_some_and(|text| text.contains(build_info::ISSUES_URL)),
                "{line}"
            );
            assert_eq!(fields["backtrace"].as_str(), backtrace);
        }
    }

    #[test]
    fn the_panic_report_is_one_error_that_names_where_to_report_it() {
        let plain = report_of(false, "a deliberate test panic");
        assert!(plain.starts_with("error: ownserp "), "{plain}");
        assert_eq!(
            plain.matches("a deliberate test panic").count(),
            1,
            "{plain}"
        );
        assert!(plain.contains(build_info::ISSUES_URL), "{plain}");
        let traced = report_of(true, "a second deliberate test panic");
        assert!(traced.contains("stopped unexpectedly"), "{traced}");
        assert!(!traced.contains("panicked at"), "{traced}");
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
