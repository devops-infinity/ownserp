pub(crate) const LABEL_CHARS: usize = 64;
pub(crate) const MESSAGE_CHARS: usize = 300;
pub(crate) const ARGUMENT_ERROR_CHARS: usize = 400;
const LONGEST_SHOWN_WORD: usize = 23;

fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{180B}'..='\u{180F}'
            | '\u{034F}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{E0000}'..='\u{E007F}'
            | '\u{E0100}'..='\u{E01EF}'
            | '\u{0600}'..='\u{0605}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{E0080}'..='\u{E00FF}'
            | '\u{E01F0}'..='\u{E0FFF}'
    ) || matches!(
        character,
        '\u{061C}' | '\u{FFA0}' | '\u{180E}' | '\u{FFF9}'..='\u{FFFB}' | '\u{1D173}'..='\u{1D17A}'
    )
}

// Punctuation, signs and currency marks inside those blocks never need a joiner after them.
fn is_script_symbol(character: char) -> bool {
    matches!(
        character,
        '\u{060C}'..='\u{060D}'
            | '\u{061B}'..='\u{061F}'
            | '\u{066A}'..='\u{066D}'
            | '\u{06D4}'
            | '\u{0700}'..='\u{070D}'
            | '\u{07F6}'..='\u{07F9}'
            | '\u{0964}'..='\u{0965}'
            | '\u{0970}'
            | '\u{09F2}'..='\u{09FB}'
            | '\u{09FD}'
            | '\u{0A76}'
            | '\u{0AF0}'..='\u{0AF1}'
            | '\u{0BF3}'..='\u{0BFA}'
            | '\u{0C77}'
            | '\u{0C84}'
            | '\u{0DF4}'
            | '\u{104A}'..='\u{104F}'
            | '\u{17D4}'..='\u{17D6}'
            | '\u{17D8}'..='\u{17DB}'
            | '\u{1800}'..='\u{180A}'
            | '\u{FD3E}'..='\u{FD3F}'
            | '\u{FDFC}'..='\u{FDFD}'
    )
}

fn uses_joiners(character: char) -> bool {
    if character.is_numeric() || is_script_symbol(character) {
        return false;
    }
    matches!(
        character,
        '\u{0620}'..='\u{06FF}'
            | '\u{0710}'..='\u{07FF}'
            | '\u{08A0}'..='\u{08FF}'
            | '\u{0900}'..='\u{0DFF}'
            | '\u{1000}'..='\u{109F}'
            | '\u{1780}'..='\u{18AF}'
            | '\u{FB50}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFC}'
    )
}

fn takes_emoji_style(character: char) -> bool {
    matches!(
        character,
        '\u{00A9}'
            | '\u{00AE}'
            | '\u{203C}'
            | '\u{2049}'
            | '\u{2122}'
            | '\u{2139}'
            | '\u{2194}'..='\u{21AA}'
            | '\u{2300}'..='\u{23FF}'
            | '\u{24C2}'
            | '\u{25AA}'..='\u{27BF}'
            | '\u{2934}'..='\u{2935}'
            | '\u{2B00}'..='\u{2BFF}'
            | '\u{3030}'
            | '\u{303D}'
            | '\u{3297}'
            | '\u{3299}'
            | '\u{1F000}'..='\u{1FAFF}'
    )
}

// Words in Indic and Arabic scripts and joined emoji read wrong without these; a
// neighbor that does not need one, or a second one in a row, still marks hidden text.
fn is_needed_joiner(previous: Option<char>, character: char, next: Option<char>) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    match character {
        '\u{200C}' => uses_joiners(previous),
        '\u{200D}' => {
            uses_joiners(previous)
                || ((previous == '\u{FE0F}' || takes_emoji_style(previous))
                    && next.is_some_and(takes_emoji_style))
        }
        '\u{FE0F}' => {
            takes_emoji_style(previous)
                || (matches!(previous, '0'..='9' | '#' | '*') && next == Some('\u{20E3}'))
        }
        _ => false,
    }
}

fn is_hidden(previous: Option<char>, character: char, next: Option<char>) -> bool {
    is_invisible(character) && !is_needed_joiner(previous, character, next)
}

fn is_space_like(character: char) -> bool {
    matches!(
        character,
        '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

pub(crate) fn hidden_char_count(text: &str) -> usize {
    let mut hidden_count = 0_usize;
    let mut previous = None;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if is_hidden(previous, character, characters.peek().copied()) {
            hidden_count = hidden_count.saturating_add(1);
        } else {
            previous = Some(character);
        }
    }
    hidden_count
}

fn is_break(character: char) -> bool {
    matches!(
        character,
        '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

fn trimmed(out: String) -> String {
    let trimmed = out.trim();
    if trimmed.len() == out.len() {
        out
    } else {
        trimmed.to_owned()
    }
}

/// Drops control characters and invisible ones that no script or emoji needs, turns line breaks and tabs into spaces, collapses repeated spaces, and trims the ends.
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut ends_with_space = false;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if is_hidden(
            out.chars().next_back(),
            character,
            characters.peek().copied(),
        ) {
            continue;
        }
        let character = if character == '\n'
            || character == '\t'
            || is_break(character)
            || is_space_like(character)
        {
            ' '
        } else if character.is_control() {
            continue;
        } else {
            character
        };
        if character == ' ' {
            if ends_with_space {
                continue;
            }
            ends_with_space = true;
        } else {
            ends_with_space = false;
        }
        out.push(character);
    }
    trimmed(out)
}

pub(crate) fn sanitize_multiline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if is_hidden(
            out.chars().next_back(),
            character,
            characters.peek().copied(),
        ) {
            continue;
        }
        match character {
            '\r' => {
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(character),
            _ if is_break(character) => out.push('\n'),
            _ if is_space_like(character) => out.push(' '),
            _ if character.is_control() => {}
            _ => out.push(character),
        }
    }
    trimmed(out)
}

pub(crate) fn cap(input: &str, max_chars: usize) -> (String, bool) {
    if input.chars().count() <= max_chars {
        return (input.to_owned(), false);
    }
    let keep = max_chars.saturating_sub(3);
    let mut out = String::with_capacity(max_chars.saturating_mul(4).saturating_add(3));
    out.extend(input.chars().take(keep));
    if max_chars >= 3 {
        out.push_str("...");
    }
    (out, true)
}

pub(crate) fn clean(text: &str, max: usize) -> String {
    cap(&sanitize(text), max).0
}

pub(crate) fn tool_label(name: &str) -> String {
    name.chars()
        .filter(|&character| {
            !(character.is_control() || is_invisible(character) || is_break(character))
        })
        .take(LABEL_CHARS)
        .collect()
}

pub(crate) fn counted(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

pub(crate) fn age_text(seconds: u64) -> String {
    let (count, one, many) = match seconds {
        0..120 => (seconds, "second", "seconds"),
        120..7_200 => (seconds / 60, "minute", "minutes"),
        _ => (seconds / 3_600, "hour", "hours"),
    };
    counted(count, one, many)
}

// A config parser's message can quote a pasted value; no key name it may cite is this long.
pub(crate) fn hide_long_words(message: &str) -> String {
    let in_word = |character: char| {
        character.is_alphanumeric() || matches!(character, '_' | '-' | '+' | '/' | '=')
    };
    message
        .split_inclusive(|character: char| !in_word(character))
        .map(|piece| {
            let word = piece.trim_end_matches(|character: char| !in_word(character));
            if word.chars().count() > LONGEST_SHOWN_WORD {
                format!("<hidden>{}", piece.get(word.len()..).unwrap_or_default())
            } else {
                piece.to_owned()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hide_long_words_hides_only_words_longer_than_the_limit() {
        let message =
            "invalid key `pasted_value_far_longer_than_the_limit`, expected `mcp_servers`";
        assert_eq!(
            hide_long_words(message),
            "invalid key `<hidden>`, expected `mcp_servers`"
        );
    }

    #[test]
    fn cap_marks_the_clipped_string() {
        let (capped, truncated) = cap("abcdefgh", 6);
        assert_eq!(capped, "abc...");
        assert!(truncated);
        let (kept, truncated) = cap("abc", 3);
        assert_eq!(kept, "abc");
        assert!(!truncated);
    }

    #[test]
    fn cap_ends_at_exactly_the_requested_length() {
        let (capped, truncated) = cap(&"é".repeat(400), 300);
        assert!(truncated);
        assert_eq!(capped.chars().count(), 300);
        assert!(capped.ends_with("..."));
    }

    #[test]
    fn sanitize_strips_separators_and_variation_supplements() {
        let text = sanitize("a\u{2028}b\u{E0100}c\u{180B}d");
        assert!(!text.contains('\u{2028}'));
        assert!(!text.contains('\u{E0100}'));
        assert!(!text.contains('\u{180B}'));
    }

    #[test]
    fn sanitize_collapses_whitespace_and_keeps_text() {
        assert_eq!(sanitize("  a\n\tb  "), "a b");
    }

    #[test]
    fn sanitize_strips_the_remaining_format_characters() {
        for marker in [
            '\u{1BCA0}',
            '\u{1BCA3}',
            '\u{13430}',
            '\u{1343F}',
            '\u{0600}',
            '\u{0605}',
            '\u{06DD}',
            '\u{070F}',
            '\u{0890}',
            '\u{08E2}',
            '\u{110BD}',
            '\u{110CD}',
            '\u{FFF0}',
            '\u{E0080}',
            '\u{E01F0}',
        ] {
            let text = sanitize(&format!("ign{marker}ore"));
            assert_eq!(text, "ignore", "marker {marker:?} survived");
        }
    }

    #[test]
    fn joiners_that_a_script_needs_are_kept() {
        for word in [
            "\u{09B0}\u{200D}\u{09CD}\u{09AF}\u{09BE}\u{09AC}",
            "\u{0995}\u{09CD}\u{200C} \u{0995}",
            "\u{0645}\u{06CC}\u{200C}\u{062E}",
            "\u{0915}\u{094D}\u{200D}",
        ] {
            assert_eq!(sanitize(word), word, "{}", word.escape_unicode());
            assert_eq!(sanitize_multiline(word), word, "{}", word.escape_unicode());
        }
    }

    #[test]
    fn joined_and_styled_emoji_are_kept_whole() {
        for emoji in [
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
            "\u{2764}\u{FE0F}",
            "\u{2764}\u{FE0F}\u{200D}\u{1F525}",
            "\u{1F3F3}\u{FE0F}\u{200D}\u{1F308}",
            "\u{1F469}\u{1F3FD}\u{200D}\u{1F4BB}",
            "1\u{FE0F}\u{20E3}",
        ] {
            assert_eq!(sanitize(emoji), emoji, "{}", emoji.escape_unicode());
        }
    }

    #[test]
    fn a_joiner_with_no_neighbor_that_needs_it_is_removed() {
        assert_eq!(sanitize("ig\u{200D}no\u{200C}re\u{FE0F}"), "ignore");
        assert_eq!(sanitize("\u{200D}start"), "start");
        assert_eq!(sanitize("1\u{FE0F}2"), "12");
        assert_eq!(sanitize("\u{1F468}\u{200D}a"), "\u{1F468}a");
        assert_eq!(
            sanitize("\u{0995}\u{200D}\u{200D}\u{200C}\u{200D}"),
            "\u{0995}\u{200D}"
        );
        assert_eq!(tool_label("\u{0995}\u{200D}"), "\u{0995}");
        for symbol in ['\u{0964}', '\u{09E7}', '\u{06D4}', '\u{0661}', '\u{09F3}'] {
            let text = format!("{symbol}\u{200C}{symbol}\u{200D}");
            assert_eq!(
                sanitize(&text),
                format!("{symbol}{symbol}"),
                "{}",
                text.escape_unicode()
            );
        }
    }

    #[test]
    fn line_and_paragraph_separators_become_spaces() {
        assert_eq!(sanitize("Apple\u{2028}Inc"), "Apple Inc");
        assert_eq!(sanitize("a\u{2029}b"), "a b");
        assert_eq!(sanitize("a\u{0085}b"), "a b");
        assert_eq!(sanitize("a\u{000B}b"), "a b");
        assert_eq!(sanitize("a\u{000C}b"), "a b");
        assert_eq!(sanitize("a\rb"), "a b");
    }

    #[test]
    fn multiline_text_keeps_line_breaks_and_tabs() {
        assert_eq!(
            sanitize_multiline(" a\r\nb\rc\u{2028}d\te\u{200B} "),
            "a\nb\nc\nd\te"
        );
    }

    #[test]
    fn clean_sanitizes_before_it_caps() {
        assert_eq!(clean("a\u{200B}b\ncdefgh", 6), "ab ...");
        assert_eq!(clean("  short ", 64), "short");
    }

    #[test]
    fn a_tool_label_drops_control_characters_and_keeps_sixty_four() {
        assert_eq!(tool_label("se\u{7}arch\n"), "search");
        let long = "x".repeat(LABEL_CHARS + 10);
        assert_eq!(tool_label(&long).chars().count(), LABEL_CHARS);
    }

    #[test]
    fn a_tool_label_drops_bidirectional_invisible_and_separator_characters() {
        assert_eq!(
            tool_label("se\u{202E}ar\u{2028}c\u{200B}h\u{2029}"),
            "search"
        );
    }

    #[test]
    fn counted_is_singular_only_for_one() {
        assert_eq!(counted(1, "page", "pages"), "1 page");
        assert_eq!(counted(0, "page", "pages"), "0 pages");
        assert_eq!(counted(2, "page", "pages"), "2 pages");
    }

    #[test]
    fn odd_spaces_become_plain_spaces() {
        assert_eq!(sanitize("a\u{00A0}\u{3000}b\u{2009}c"), "a b c");
        assert_eq!(sanitize_multiline("a\u{00A0}b\nc\u{202F}d"), "a b\nc d");
    }

    #[test]
    fn hidden_characters_are_counted_and_needed_joiners_are_not() {
        assert_eq!(hidden_char_count("plain text"), 0);
        assert_eq!(hidden_char_count("ig\u{200B}nore\u{2060}\u{E0041}"), 3);
        let word = "\u{0915}\u{094D}\u{200D}\u{0937}";
        assert_eq!(
            hidden_char_count(word),
            usize::from(sanitize_multiline(word) != word)
        );
    }
}
