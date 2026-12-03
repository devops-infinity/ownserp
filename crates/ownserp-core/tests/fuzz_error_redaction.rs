//! Property tests that client error bodies never carry a directory or a URL query.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a fuzz property fails loudly on any value it did not expect"
)]

use ownserp_core::Error;
use ownserp_core::serde_json::Value;
use proptest::prelude::*;

const CASES: u32 = 2000;
const MESSAGE_CAP: usize = 500;
const CAUSE_CAP: usize = 300;
const DIRECTORY_MARK: &str = "qzx";
const QUERY_MARK: &str = "vqz";

fn component() -> impl Strategy<Value = String> {
    "[a-z0-9_-]{1,8}".prop_map(|tail| format!("{DIRECTORY_MARK}{tail}"))
}

fn punctuated_component() -> impl Strategy<Value = String> {
    (
        component(),
        prop_oneof![
            Just("'s"),
            Just("'"),
            Just(", 2024"),
            Just(", old"),
            Just("; kept"),
            Just(": two"),
            Just(")"),
            Just("]"),
            Just("}"),
            Just(")x"),
            Just(" (copy"),
        ],
        "[a-z0-9]{0,4}",
    )
        .prop_map(|(name, punctuation, tail)| format!("{name}{punctuation}{tail}"))
}

fn punctuated_directories() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(prop_oneof![component(), punctuated_component()], 1..4)
}

fn punctuated_path() -> impl Strategy<Value = String> {
    (
        punctuated_directories(),
        punctuated_component(),
        file_name(),
        "[A-Za-z]",
        0u8..4,
    )
        .prop_map(|(mut dirs, odd, file, letter, form)| {
            dirs.push(odd);
            match form {
                0 => format!("/{}/{file}", dirs.join("/")),
                1 => format!("{letter}:\\{}\\{file}", dirs.join("\\")),
                2 => format!("~/{}/{file}", dirs.join("/")),
                _ => format!("\\\\{DIRECTORY_MARK}host\\{}\\{file}", dirs.join("\\")),
            }
        })
}

fn glued_path() -> impl Strategy<Value = String> {
    (
        "[A-Z]{1,6}",
        prop_oneof![Just(":"), Just(","), Just("{"), Just(";"), Just("=")],
        prop_oneof![bare_path(), punctuated_path()],
    )
        .prop_map(|(word, glue, path)| format!("{word}{glue}{path}"))
}

fn file_name() -> impl Strategy<Value = String> {
    "[a-pr-uw-z0-9_-]{1,8}(\\.[a-pr-uw-z]{1,4})?".prop_map(|name| format!("F{name}"))
}

fn directories() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(component(), 1..4)
}

fn unix_path() -> impl Strategy<Value = String> {
    (directories(), file_name()).prop_map(|(dirs, file)| format!("/{}/{file}", dirs.join("/")))
}

fn home_path() -> impl Strategy<Value = String> {
    (directories(), file_name()).prop_map(|(dirs, file)| format!("~/{}/{file}", dirs.join("/")))
}

fn drive_path() -> impl Strategy<Value = String> {
    ("[A-Za-z]", directories(), file_name(), any::<bool>()).prop_map(
        |(letter, dirs, file, backslash)| {
            let separator = if backslash { "\\" } else { "/" };
            format!(
                "{letter}:{separator}{}{separator}{file}",
                dirs.join(separator)
            )
        },
    )
}

fn unc_path() -> impl Strategy<Value = String> {
    (component(), directories(), file_name())
        .prop_map(|(server, dirs, file)| format!("\\\\{server}\\{}\\{file}", dirs.join("\\")))
}

fn quoted_path_with_spaces() -> impl Strategy<Value = String> {
    (
        prop::collection::vec((component(), "( [A-Z]{1,5})?"), 1..4),
        file_name(),
        any::<bool>(),
    )
        .prop_map(|(dirs, file, windows)| {
            let joined: Vec<String> = dirs
                .into_iter()
                .map(|(name, suffix)| format!("{name}{suffix}"))
                .collect();
            if windows {
                format!("\"C:\\{}\\{file}\"", joined.join("\\"))
            } else {
                format!("\"/{}/{file}\"", joined.join("/"))
            }
        })
}

fn spaced_directories() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(
        (component(), prop::option::of(component())).prop_map(|(name, second)| {
            second.map_or_else(|| name.clone(), |second| format!("{name} {second}"))
        }),
        1..4,
    )
}

fn unquoted_path_with_spaces() -> impl Strategy<Value = String> {
    (spaced_directories(), file_name(), "[A-Za-z]", 0u8..3).prop_map(
        |(dirs, file, letter, form)| match form {
            0 => format!("/{}/{file}", dirs.join("/")),
            1 => format!("{letter}:\\{}\\{file}", dirs.join("\\")),
            _ => format!("\\\\{DIRECTORY_MARK}host\\{}\\{file}", dirs.join("\\")),
        },
    )
}

fn comma_joined_paths() -> impl Strategy<Value = String> {
    (unquoted_path_with_spaces(), unquoted_path_with_spaces())
        .prop_map(|(first, second)| format!("{first}, {second}"))
}

fn bare_path() -> impl Strategy<Value = String> {
    prop_oneof![unix_path(), home_path(), drive_path(), unc_path()]
}

fn framed_path() -> impl Strategy<Value = String> {
    (
        bare_path(),
        prop_oneof![
            Just(""),
            Just("("),
            Just("["),
            Just("'"),
            Just("<"),
            Just("path="),
            Just("file=("),
        ],
        prop_oneof![
            Just(""),
            Just(")"),
            Just("]"),
            Just("'"),
            Just(">"),
            Just(","),
            Just(";"),
            Just(":"),
            Just("."),
            Just(")."),
        ],
    )
        .prop_map(|(path, opener, closer)| format!("{opener}{path}{closer}"))
}

fn url_with_query() -> impl Strategy<Value = String> {
    (
        "[a-pr-uw-z]{1,10}",
        "[a-pr-uw-z0-9/]{0,12}",
        "[A-Za-z0-9=&%_.-]{0,20}",
        any::<bool>(),
    )
        .prop_map(|(host, path, query, wrapped)| {
            let url = format!("https://{host}.example/{path}?key={QUERY_MARK}{query}");
            if wrapped { format!("({url})") } else { url }
        })
}

fn filler_word() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => "[A-Z]{1,8}",
        1 => "[A-Z]{0,3}[\\x00-\\x08\\x0e-\\x1f\\x7f\\x{200b}\\x{feff}\\x{202e}][A-Z]{0,3}",
        1 => "[\\x{4e00}-\\x{4e20}\\x{1f600}-\\x{1f610}]{1,4}",
    ]
}

fn piece() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => filler_word(),
        2 => framed_path(),
        1 => quoted_path_with_spaces(),
        1 => unquoted_path_with_spaces(),
        1 => comma_joined_paths(),
        2 => punctuated_path(),
        1 => glued_path(),
        2 => url_with_query(),
        1 => hidden_url_with_query(),
    ]
}

fn hidden_url_with_query() -> impl Strategy<Value = String> {
    (
        "[a-pr-uw-z]{1,10}",
        prop_oneof![
            Just("\u{200b}"),
            Just("\u{feff}"),
            Just("\u{2060}"),
            Just("\u{ad}")
        ],
        0u8..3,
    )
        .prop_map(|(host, hidden, place)| match place {
            0 => format!("https:{hidden}//{host}.example/p?key={QUERY_MARK}"),
            1 => format!("https:/{hidden}/{host}.example/p?key={QUERY_MARK}"),
            _ => format!("https{hidden}://{host}.example/p?key={QUERY_MARK}"),
        })
}

fn separator() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        6 => Just(" "),
        1 => Just("\n"),
        1 => Just("\t"),
        1 => Just("\r"),
        1 => Just("\r\n"),
        1 => Just("\u{2028}"),
        1 => Just("\u{85}"),
        1 => Just("\u{b}"),
        1 => Just(" \u{200b}"),
        1 => Just(" \u{feff}"),
        1 => Just("  "),
    ]
}

fn message() -> impl Strategy<Value = String> {
    prop::collection::vec((piece(), separator()), 0..24).prop_map(|parts| {
        let mut text = String::new();
        for (piece, separator) in parts {
            text.push_str(&piece);
            text.push_str(separator);
        }
        text
    })
}

fn every_shape(text: &str) -> Vec<Error> {
    vec![
        Error::Ledger(text.to_owned()),
        Error::Config(text.to_owned()),
        Error::InvalidArgs(text.to_owned()),
        Error::Projection(text.to_owned()),
        Error::Upstream {
            status: 502,
            message: text.to_owned(),
        },
        Error::RateLimited {
            message: text.to_owned(),
        },
        Error::Refused {
            code: "ownserp.bad_request",
            message: text.to_owned(),
            remedy: "Fix the request.",
        },
        Error::MissingApiKey {
            cause: Some(text.to_owned()),
        },
        Error::network("calling Serper", std::io::Error::other(text.to_owned())),
    ]
}

fn invisible(character: char) -> bool {
    matches!(
        character,
        '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

fn check_body(error: &Error, input: &str) -> Result<(), TestCaseError> {
    let body = error.to_json();
    let encoded = body.to_string();
    let message = body.get("message").and_then(Value::as_str).unwrap();
    prop_assert!(
        message.chars().count() <= MESSAGE_CAP,
        "message has {} chars",
        message.chars().count()
    );
    prop_assert!(
        !message
            .chars()
            .any(|character| character.is_control() || invisible(character)),
        "message kept a control or invisible character: {message:?}"
    );
    if let Some(causes) = body.get("causes").and_then(Value::as_array) {
        prop_assert!(causes.len() <= 3);
        for cause in causes {
            let cause = cause.as_str().unwrap();
            prop_assert!(cause.chars().count() <= CAUSE_CAP);
        }
    }
    prop_assert!(
        !encoded.contains(DIRECTORY_MARK),
        "an absolute path directory reached the client\ninput: {input:?}\nbody: {encoded}"
    );
    prop_assert!(
        !encoded.contains(QUERY_MARK),
        "a URL query reached the client\ninput: {input:?}\nbody: {encoded}"
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn a_client_body_never_carries_a_directory_or_a_query(text in message()) {
        for error in every_shape(&text) {
            check_body(&error, &text)?;
        }
    }

    #[test]
    fn an_unquoted_path_with_spaces_keeps_only_its_file_name(path in comma_joined_paths()) {
        for error in every_shape(&path) {
            check_body(&error, &path)?;
        }
    }

    #[test]
    fn a_directory_with_prose_punctuation_never_reaches_the_client(
        path in prop_oneof![punctuated_path(), glued_path()],
        tail in prop_oneof![
            Just(""),
            Just(" is a symbolic link"),
            Just(": denied"),
            Just(", retry"),
            Just("; retry"),
            Just(")."),
        ],
    ) {
        let text = format!("cannot open {path}{tail}");
        for error in every_shape(&text) {
            check_body(&error, &text)?;
        }
    }

    #[test]
    fn a_hidden_character_never_shields_a_url_query(url in hidden_url_with_query()) {
        let text = format!("request to {url} failed");
        for error in every_shape(&text) {
            check_body(&error, &text)?;
        }
    }

    #[test]
    fn arbitrary_text_never_panics_and_stays_within_the_caps(text in "(?s).{0,700}") {
        for error in every_shape(&text) {
            let body = error.to_json();
            let message = body.get("message").and_then(Value::as_str).unwrap();
            prop_assert!(message.chars().count() <= MESSAGE_CAP);
            prop_assert!(!message.chars().any(char::is_control));
            prop_assert!(body.get("code").and_then(Value::as_str).is_some());
            prop_assert!(body.get("remedy").and_then(Value::as_str).is_some());
        }
    }
}
