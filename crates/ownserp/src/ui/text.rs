use unicode_width::UnicodeWidthStr as _;

pub(super) fn clean(text: &str) -> String {
    anstream::adapter::strip_str(text)
        .to_string()
        .chars()
        .filter_map(|character| match character {
            '\n' | '\r' | '\t' => Some(' '),
            _ if character.is_control() || is_direction_mark(character) => None,
            _ => Some(character),
        })
        .collect()
}

const fn is_direction_mark(character: char) -> bool {
    matches!(
        character,
        '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

pub(super) fn columns(text: &str) -> usize {
    text.width()
}

pub(super) fn padding(text: &str, target: usize) -> String {
    " ".repeat(target.saturating_sub(columns(text)))
}

pub(super) fn wrap(text: &str, first: Option<usize>, rest: Option<usize>) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut limit = first;
    for word in text.split_inclusive(' ') {
        let is_full = limit.is_some_and(|limit| columns(&line) + columns(word.trim_end()) > limit);
        if is_full && !line.trim().is_empty() {
            lines.push(line.trim_end().to_owned());
            line.clear();
            limit = rest;
        }
        line.push_str(word);
    }
    lines.push(line.trim_end().to_owned());
    lines
}
