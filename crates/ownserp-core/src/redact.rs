use crate::text;

pub(crate) fn client_text(raw: &str, max_chars: usize) -> String {
    let visible = redact_url_queries(&text::sanitize(raw));
    text::clean(&redact_paths(&visible), max_chars)
}

const PATH_OPENERS: [char; 12] = ['"', '\'', '`', '(', '[', '{', '<', '=', ':', ',', ';', '|'];

fn redact_paths(text: &str) -> String {
    let mut redacted = String::with_capacity(text.len());
    let mut position = 0usize;
    let mut previous: Option<char> = None;
    while let Some(rest) = text.get(position..) {
        let Some(character) = rest.chars().next() else {
            break;
        };
        if at_path_boundary(previous, rest)
            && looks_like_path(rest)
            && let Some(directory) = directory_prefix_len(rest)
        {
            previous = rest
                .get(..directory)
                .and_then(|prefix| prefix.chars().next_back());
            position = position.saturating_add(directory);
            continue;
        }
        redacted.push(character);
        previous = Some(character);
        position = position.saturating_add(character.len_utf8());
    }
    redacted
}

fn at_path_boundary(previous: Option<char>, rest: &str) -> bool {
    previous.is_none_or(|before| {
        before.is_whitespace()
            || (PATH_OPENERS.contains(&before) && !(before == ':' && rest.starts_with("//")))
    })
}

fn directory_prefix_len(path: &str) -> Option<usize> {
    let run = path.get(..path_run_end(path))?;
    run.rfind(is_separator).map(|last| last.saturating_add(1))
}

fn path_run_end(path: &str) -> usize {
    let root_end = path
        .find(is_separator)
        .map_or(path.len(), |root| root.saturating_add(1));
    let mut word_start = 0usize;
    let mut previous: Option<char> = None;
    for (index, character) in path.char_indices() {
        let rest = path.get(index..).unwrap_or_default();
        if ends_path(character) {
            return index;
        }
        if rest.starts_with("://") {
            return word_start;
        }
        if index >= root_end && ends_run_inside(previous, character, rest) {
            return index;
        }
        if character.is_whitespace() {
            word_start = index.saturating_add(character.len_utf8());
        }
        previous = Some(character);
    }
    path.len()
}

fn ends_run_inside(previous: Option<char>, character: char, rest: &str) -> bool {
    let separator_before_space =
        is_separator(character) && rest.chars().nth(1).is_none_or(|next| next.is_whitespace());
    let after_space = previous.is_some_and(char::is_whitespace);
    separator_before_space || (after_space && starts_absolute_path(rest))
}

const fn is_separator(character: char) -> bool {
    matches!(character, '/' | '\\')
}

fn ends_path(character: char) -> bool {
    character.is_control() || matches!(character, '"' | '`' | '<' | '>' | '|' | '*' | '?')
}

fn starts_absolute_path(text: &str) -> bool {
    let mut characters = text.chars();
    let (first, second, third) = (characters.next(), characters.next(), characters.next());
    let drive = matches!(
        (first, second, third),
        (Some(letter), Some(':'), Some('/' | '\\')) if letter.is_ascii_alphabetic()
    );
    let rooted =
        matches!(first, Some('/' | '\\')) && second.is_some_and(|next| !next.is_whitespace());
    drive || rooted || text.starts_with("~/")
}

fn looks_like_path(text: &str) -> bool {
    let word = text.split(char::is_whitespace).next().unwrap_or_default();
    starts_absolute_path(text) || word.contains('\\')
}

pub(crate) fn redact_url_queries(text: &str) -> String {
    let mut redacted_text = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(query) = rest.find('?') {
        if !rest.get(..query).is_some_and(|head| head.contains("://")) {
            redacted_text.push_str(rest.get(..=query).unwrap_or_default());
            rest = rest.get(query.saturating_add(1)..).unwrap_or_default();
            continue;
        }
        redacted_text.push_str(rest.get(..query).unwrap_or_default());
        redacted_text.push_str("?<redacted>");
        let tail = rest.get(query.saturating_add(1)..).unwrap_or_default();
        let end = tail
            .find(|character: char| character.is_whitespace() || character == ')')
            .unwrap_or(tail.len());
        rest = tail.get(end..).unwrap_or_default();
    }
    redacted_text.push_str(rest);
    redacted_text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_text_redacts_a_url_query() {
        let text = redact_url_queries(
            "error sending request for url (https://api.serper.dev/locations?q=dhaka&limit=3)",
        );
        assert!(text.contains("?<redacted>)"));
        assert!(!text.contains("dhaka"));
    }

    #[test]
    fn every_path_form_is_cut_to_its_file_name() {
        let cases = [
            (
                r"cannot open C:\Users\me\AppData\ownserp\calls.jsonl: denied",
                "cannot open calls.jsonl: denied",
            ),
            (
                "cannot open C:/Users/me/calls.jsonl",
                "cannot open calls.jsonl",
            ),
            (
                r"share \\server\share\ledger\calls.jsonl failed",
                "share calls.jsonl failed",
            ),
            (
                r#"cannot open "/home/me/my ledger/calls.jsonl" now"#,
                r#"cannot open "calls.jsonl" now"#,
            ),
            (
                r#"cannot open "C:\Program Files\ownserp\calls.jsonl""#,
                r#"cannot open "calls.jsonl""#,
            ),
            ("in (/home/me/ledger/calls.jsonl).", "in (calls.jsonl)."),
            ("in '/home/me/ledger/calls.jsonl',", "in 'calls.jsonl',"),
            ("path=/srv/ownserp/calls.jsonl", "path=calls.jsonl"),
            ("see ~/ledger/calls.jsonl", "see calls.jsonl"),
            (
                "see https://serper.dev/api-keys now",
                "see https://serper.dev/api-keys now",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(redact_paths(input), expected, "{input}");
        }
    }

    #[test]
    fn an_unquoted_path_with_spaces_is_cut_to_its_file_name() {
        let cases = [
            (
                "cannot open /Users/Jane Doe/.local/ledger/calls.jsonl: denied",
                "cannot open calls.jsonl: denied",
            ),
            (
                r"cannot open C:\Users\Jane Doe\AppData\ownserp\calls.jsonl",
                "cannot open calls.jsonl",
            ),
            (
                r"share \\server\Jane Doe\ledger\calls.jsonl failed",
                "share calls.jsonl failed",
            ),
            (
                "cannot rename /Users/Jane Doe/a.jsonl, /Users/Jane Doe/b.jsonl",
                "cannot rename a.jsonl, b.jsonl",
            ),
            (
                r"cannot open C:\Program Files (x86)\ownserp\calls.jsonl; retry",
                "cannot open calls.jsonl; retry",
            ),
            ("status 5xx / retry", "status 5xx / retry"),
        ];
        for (input, expected) in cases {
            let redacted = redact_paths(input);
            assert_eq!(redacted, expected, "{input}");
            assert!(!redacted.contains("Jane"), "{redacted}");
            assert!(!redacted.contains("Doe"), "{redacted}");
        }
    }

    #[test]
    fn a_directory_with_prose_punctuation_is_cut_to_its_file_name() {
        let cases = [
            (
                "/home/O'Brien/.local/share/ownserp/ledger/calls.jsonl is a symbolic link",
                "calls.jsonl is a symbolic link",
            ),
            (
                "cannot open /mnt/Backups, 2024/ledger/calls.jsonl",
                "cannot open calls.jsonl",
            ),
            (
                "cannot open /mnt/old; kept/ledger/calls.jsonl now",
                "cannot open calls.jsonl now",
            ),
            (
                "cannot open /mnt/Disk: two/ledger/calls.jsonl: denied",
                "cannot open calls.jsonl: denied",
            ),
            (
                "cannot open /mnt/odd)name/ledger/calls.jsonl",
                "cannot open calls.jsonl",
            ),
            (
                r"cannot open C:\Users\odd]name\calls.jsonl",
                "cannot open calls.jsonl",
            ),
            ("error:/home/hidden/calls.jsonl", "error:calls.jsonl"),
            ("files,/home/hidden/calls.jsonl", "files,calls.jsonl"),
            ("{/home/hidden/calls.jsonl}", "{calls.jsonl}"),
            (
                "cannot open /home/hidden/calls.jsonl failed / retry",
                "cannot open calls.jsonl failed / retry",
            ),
            (
                "see /home/hidden/calls.jsonl at https://serper.dev/api-keys",
                "see calls.jsonl at https://serper.dev/api-keys",
            ),
        ];
        for (input, expected) in cases {
            let redacted = redact_paths(input);
            assert_eq!(redacted, expected, "{input}");
            for directory in ["O'Brien", "Backups", "2024", "kept", "two", "odd", "hidden"] {
                assert!(!redacted.contains(directory), "{redacted}");
            }
        }
    }
}
