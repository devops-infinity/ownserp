pub(crate) const LABEL_CHARS: usize = 64;
pub(crate) const MESSAGE_CHARS: usize = 300;
pub(crate) const ARGUMENT_ERROR_CHARS: usize = 400;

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

/// Drops invisible and control characters, turns line breaks and tabs into spaces, collapses repeated spaces, and trims the ends.
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = false;
    for character in text.chars() {
        if is_invisible(character) {
            continue;
        }
        let character = if character == '\n' || character == '\t' || is_break(character) {
            ' '
        } else if character.is_control() {
            continue;
        } else {
            character
        };
        if character == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        out.push(character);
    }
    trimmed(out)
}

pub(crate) fn sanitize_multiline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if is_invisible(character) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
