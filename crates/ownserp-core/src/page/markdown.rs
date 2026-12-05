use url::Url;

use crate::response::OutlineEntry;
use crate::text::clean;
use crate::urls::{LinkTarget, link_target};

const MAX_LABEL_BYTES: usize = 2_000;
const MAX_TARGET_BYTES: usize = 4_096;
const MAX_OUTLINE_ENTRIES: usize = 200;
const MAX_HEADING_CHARS: usize = 200;
const MAX_FENCE_INDENT: usize = 3;

#[derive(Debug, Clone, Copy)]
struct Fence {
    marker: u8,
    length: usize,
}

fn fence_run(line: &str) -> Option<(u8, usize, &str)> {
    let rest = line.trim_start_matches(' ');
    if line.len().saturating_sub(rest.len()) > MAX_FENCE_INDENT {
        return None;
    }
    let marker = *rest.as_bytes().first()?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let length = rest.bytes().take_while(|byte| *byte == marker).count();
    (length >= 3).then(|| (marker, length, rest.get(length..).unwrap_or_default()))
}

impl Fence {
    fn opened_by(line: &str) -> Option<Self> {
        let (marker, length, info) = fence_run(line)?;
        if marker == b'`' && info.contains('`') {
            return None;
        }
        Some(Self { marker, length })
    }

    fn is_closed_by(self, line: &str) -> bool {
        fence_run(line).is_some_and(|(marker, length, rest)| {
            marker == self.marker && length >= self.length && rest.trim().is_empty()
        })
    }
}

fn lines_with_fences(markdown: &str) -> Vec<(&str, bool)> {
    let mut open: Option<Fence> = None;
    markdown
        .split('\n')
        .map(|line| match open {
            Some(fence) => {
                if fence.is_closed_by(line) {
                    open = None;
                }
                (line, true)
            }
            None => {
                open = Fence::opened_by(line);
                (line, open.is_some())
            }
        })
        .collect()
}

fn front_matter(markdown: &str) -> Option<(&str, &str)> {
    let text = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let body = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let mut offset = 0_usize;
    for line in body.split_inclusive('\n') {
        if matches!(line.trim_end(), "---" | "...") {
            let block = body.get(..offset)?;
            let rest = body.get(offset.saturating_add(line.len())..)?;
            return block
                .lines()
                .any(|entry| entry.contains(':'))
                .then_some((block, rest));
        }
        offset = offset.saturating_add(line.len());
    }
    None
}

pub(crate) fn front_matter_tags(markdown: &str) -> Vec<(String, String)> {
    let Some((block, _)) = front_matter(markdown) else {
        return Vec::new();
    };
    block
        .lines()
        .filter_map(|line| {
            let (key, value) = line
                .split_once(": ")
                .or_else(|| Some((line.trim_end().strip_suffix(':')?, "")))?;
            let key = key.trim().to_ascii_lowercase();
            let key = key.strip_prefix("meta-").map_or(key.clone(), str::to_owned);
            let value = value.trim().trim_matches(['"', '\'']);
            (!key.is_empty() && !value.is_empty()).then(|| (key, value.to_owned()))
        })
        .collect()
}

pub(crate) fn tidy(markdown: &str, page: Option<&Url>, keep_images: bool) -> String {
    let markdown = front_matter(markdown).map_or(markdown, |(_, rest)| rest);
    let mut out = String::with_capacity(markdown.len());
    let mut after_blank = true;
    for (line, in_code) in lines_with_fences(markdown) {
        if in_code {
            out.push_str(line);
            out.push('\n');
            after_blank = false;
            continue;
        }
        if is_skip_link(line) {
            continue;
        }
        let rewritten = if line.contains('[') {
            rewrite_prose(line, page, keep_images)
        } else {
            line.to_owned()
        };
        if rewritten.trim().is_empty() {
            if !after_blank {
                out.push('\n');
            }
            after_blank = true;
            continue;
        }
        out.push_str(&rewritten);
        out.push('\n');
        after_blank = false;
    }
    out.truncate(out.trim_end().len());
    out
}

fn is_skip_link(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed
        .get(..9)
        .is_some_and(|head| head.eq_ignore_ascii_case("[skip to "))
        && parse_link(trimmed, 0).is_some_and(|link| link.end == trimmed.len())
}

#[derive(Debug)]
struct Link<'a> {
    label: &'a str,
    target: &'a str,
    end: usize,
}

fn matching(bytes: &[u8], start: usize, open: u8, close: u8, limit: usize) -> Option<usize> {
    let limit = start.saturating_add(limit).min(bytes.len());
    let mut depth = 0_usize;
    let mut index = start;
    while index < limit {
        match *bytes.get(index)? {
            b'\\' => index = index.saturating_add(1),
            byte if byte == open => depth = depth.saturating_add(1),
            byte if byte == close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index = index.saturating_add(1);
    }
    None
}

fn parse_link(text: &str, open: usize) -> Option<Link<'_>> {
    let bytes = text.as_bytes();
    let close = matching(bytes, open, b'[', b']', MAX_LABEL_BYTES)?;
    let paren = close.saturating_add(1);
    if bytes.get(paren) != Some(&b'(') {
        return None;
    }
    let end = matching(bytes, paren, b'(', b')', MAX_TARGET_BYTES)?;
    Some(Link {
        label: text.get(open.saturating_add(1)..close)?,
        target: text.get(paren.saturating_add(1)..end)?,
        end: end.saturating_add(1),
    })
}

fn code_span_end(bytes: &[u8], start: usize) -> Option<usize> {
    let run = bytes
        .get(start..)?
        .iter()
        .take_while(|byte| **byte == b'`')
        .count();
    let mut index = start.saturating_add(run);
    while index < bytes.len() {
        if bytes.get(index) == Some(&b'`') {
            let next = bytes
                .get(index..)?
                .iter()
                .take_while(|byte| **byte == b'`')
                .count();
            if next == run {
                return Some(index.saturating_add(next));
            }
            index = index.saturating_add(next);
        } else {
            index = index.saturating_add(1);
        }
    }
    None
}

fn rewrite_prose(text: &str, page: Option<&Url>, keep_images: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0_usize;
    let mut index = 0_usize;
    while index < bytes.len() {
        match bytes.get(index) {
            Some(b'\\') => index = index.saturating_add(2),
            Some(b'`') => {
                let run = bytes.get(index..).map_or(1, |rest| {
                    rest.iter().take_while(|byte| **byte == b'`').count()
                });
                index = code_span_end(bytes, index).unwrap_or(index.saturating_add(run));
            }
            Some(b'[') => {
                let Some(link) = parse_link(text, index) else {
                    index = index.saturating_add(1);
                    continue;
                };
                let is_image = index > 0 && bytes.get(index.saturating_sub(1)) == Some(&b'!');
                let start = if is_image {
                    index.saturating_sub(1)
                } else {
                    index
                };
                out.push_str(text.get(copied..start).unwrap_or_default());
                out.push_str(&rewrite_link(&link, is_image, page, keep_images));
                copied = link.end;
                index = link.end;
            }
            _ => index = index.saturating_add(1),
        }
    }
    out.push_str(text.get(copied..).unwrap_or_default());
    out
}

fn rewrite_link(link: &Link<'_>, is_image: bool, page: Option<&Url>, keep_images: bool) -> String {
    if is_image && !keep_images {
        return String::new();
    }
    let label = rewrite_prose(link.label, page, keep_images);
    let (address, title) = split_target(link.target);
    let target = match link_target(address, page) {
        LinkTarget::Web(absolute) => format!(
            "{}{title}",
            absolute.replace('(', "%28").replace(')', "%29")
        ),
        LinkTarget::Other => link.target.trim().to_owned(),
        LinkTarget::Blocked => return label,
    };
    if label.trim().is_empty() && !is_image {
        return String::new();
    }
    let bang = if is_image { "!" } else { "" };
    format!("{bang}[{label}]({target})")
}

fn split_target(target: &str) -> (&str, &str) {
    let trimmed = target.trim();
    if let Some(rest) = trimmed.strip_prefix('<')
        && let Some(close) = rest.find('>')
    {
        return (
            rest.get(..close).unwrap_or_default(),
            rest.get(close.saturating_add(1)..).unwrap_or_default(),
        );
    }
    match trimmed.find(char::is_whitespace) {
        Some(at) => (
            trimmed.get(..at).unwrap_or_default(),
            trimmed.get(at..).unwrap_or_default(),
        ),
        None => (trimmed, ""),
    }
}

fn heading(line: &str) -> Option<(u8, String)> {
    let rest = line.trim_start_matches(' ');
    if line.len().saturating_sub(rest.len()) > MAX_FENCE_INDENT {
        return None;
    }
    let marks = rest.bytes().take_while(|byte| *byte == b'#').count();
    let level = u8::try_from(marks)
        .ok()
        .filter(|level| (1..=6).contains(level))?;
    let after = rest.get(marks..)?;
    if !after.is_empty() && !after.starts_with([' ', '\t']) {
        return None;
    }
    let body = after.trim();
    let open = body.trim_end_matches('#');
    let body = if open.is_empty() || open.ends_with([' ', '\t']) {
        open.trim_end()
    } else {
        body
    };
    let text = plain_heading(body);
    (!text.is_empty()).then_some((level, text))
}

fn plain_heading(body: &str) -> String {
    let body = match body.rfind("{#") {
        Some(at) if body.ends_with('}') => body.get(..at).unwrap_or(body),
        _ => body,
    };
    let mut plain = String::with_capacity(body.len());
    let bytes = body.as_bytes();
    let mut copied = 0_usize;
    let mut index = 0_usize;
    while index < bytes.len() {
        if bytes.get(index) == Some(&b'[')
            && let Some(link) = parse_link(body, index)
        {
            let start = if index > 0 && bytes.get(index.saturating_sub(1)) == Some(&b'!') {
                index.saturating_sub(1)
            } else {
                index
            };
            plain.push_str(body.get(copied..start).unwrap_or_default());
            plain.push_str(&plain_heading(link.label));
            copied = link.end;
            index = link.end;
        } else {
            index = index.saturating_add(1);
        }
    }
    plain.push_str(body.get(copied..).unwrap_or_default());
    let plain: String = plain
        .chars()
        .filter(|character| !matches!(character, '*' | '`' | '\\'))
        .collect();
    clean(&plain, MAX_HEADING_CHARS)
}

pub(crate) fn outline(markdown: &str) -> Vec<OutlineEntry> {
    let mut headings: Vec<(u8, String, usize)> = Vec::new();
    let mut offset = 0_usize;
    for (line, in_code) in lines_with_fences(markdown) {
        if !in_code && let Some((level, text)) = heading(line) {
            headings.push((level, text, offset));
        }
        offset = offset
            .saturating_add(line.chars().count())
            .saturating_add(1);
    }
    let total = markdown.chars().count();
    let as_count = |value: usize| u64::try_from(value).unwrap_or(u64::MAX);
    headings
        .iter()
        .enumerate()
        .take(MAX_OUTLINE_ENTRIES)
        .map(|(position, (level, text, start))| {
            let end = headings
                .iter()
                .skip(position.saturating_add(1))
                .find(|(next, _, _)| next <= level)
                .map_or(total, |(_, _, at)| *at);
            OutlineEntry {
                level: *level,
                text: text.clone(),
                offset: as_count(*start),
                char_count: as_count(end.saturating_sub(*start)),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Option<Url> {
        Url::parse("https://example.com/docs/guide").ok()
    }

    #[test]
    fn blank_runs_collapse_outside_code_and_stay_inside_it() {
        let markdown = "\n\n# Title\n\n\n\nbody\n```\na\n\n\n[x](y?utm_source=1)\n```\n\n\nend\n\n";
        assert_eq!(
            tidy(markdown, page().as_ref(), false),
            "# Title\n\nbody\n```\na\n\n\n[x](y?utm_source=1)\n```\n\nend"
        );
    }

    #[test]
    fn links_become_absolute_and_lose_tracking_parameters() {
        let markdown =
            "See [the guide](../start?utm_source=x \"Start\") and [mail](mailto:a@example.com).";
        assert_eq!(
            tidy(markdown, page().as_ref(), false),
            "See [the guide](https://example.com/start \"Start\") and [mail](mailto:a@example.com)."
        );
        assert_eq!(
            tidy(
                "[wiki](<https://en.wikipedia.org/wiki/Rust_(language)>)",
                None,
                false
            ),
            "[wiki](https://en.wikipedia.org/wiki/Rust_%28language%29)"
        );
    }

    #[test]
    fn images_go_unless_kept_and_an_emptied_link_goes_with_them() {
        let markdown = "Logo [![logo](/logo.png)](/home) text ![chart](chart.png)";
        assert_eq!(tidy(markdown, page().as_ref(), false), "Logo  text");
        assert_eq!(
            tidy(markdown, page().as_ref(), true),
            "Logo [![logo](https://example.com/logo.png)](https://example.com/home) text ![chart](https://example.com/docs/chart.png)"
        );
        assert_eq!(tidy("![](only.png)\n\nnext", None, false), "next");
    }

    #[test]
    fn skip_links_empty_links_and_unsafe_targets_are_dropped() {
        let markdown = "[Skip to main content](#main)\n[](https://example.com/x)\n[run](javascript:alert(1)) stays as text\n`[code](javascript:x)`";
        assert_eq!(
            tidy(markdown, None, false),
            "run stays as text\n`[code](javascript:x)`"
        );
    }

    #[test]
    fn escaped_and_unclosed_brackets_are_left_alone() {
        for kept in [
            "\\[not](a link)",
            "[open bracket",
            "[label] (spaced)",
            "a ] b [ c",
        ] {
            assert_eq!(tidy(kept, page().as_ref(), false), kept);
        }
    }

    #[test]
    fn the_outline_names_each_section_with_its_offset_and_span() {
        let markdown = "# Guide\nintro\n## Install `cargo`\nsteps\n```\n# not a heading\n```\n### [Linux](/linux) {#linux}\nmore\n## Use ##\nend";
        let outline = outline(markdown);
        let shape: Vec<(u8, &str)> = outline
            .iter()
            .map(|entry| (entry.level, entry.text.as_str()))
            .collect();
        assert_eq!(
            shape,
            [(1, "Guide"), (2, "Install cargo"), (3, "Linux"), (2, "Use")]
        );
        let total = u64::try_from(markdown.chars().count()).unwrap_or_default();
        let guide = &outline[0];
        assert_eq!((guide.offset, guide.char_count), (0, total));
        let install = &outline[1];
        let use_section = &outline[3];
        assert_eq!(install.offset, 14);
        assert_eq!(install.offset + install.char_count, use_section.offset);
        let section: String = markdown
            .chars()
            .skip(usize::try_from(use_section.offset).unwrap_or_default())
            .collect();
        assert_eq!(section, "## Use ##\nend");
        assert!(super::outline("no headings\n#hashtag").is_empty());
    }

    #[test]
    fn a_leading_front_matter_block_leaves_the_text_and_gives_its_tags() {
        let markdown = "---\nmeta-description:\nmeta-og:type: article\ntitle: \"Threads\"\n---\n\n## Keyboard shortcuts\nbody";
        assert_eq!(tidy(markdown, None, false), "## Keyboard shortcuts\nbody");
        assert_eq!(
            front_matter_tags(markdown),
            [
                ("og:type".to_owned(), "article".to_owned()),
                ("title".to_owned(), "Threads".to_owned())
            ]
        );
        let rule = "---\nplain text\n---\nmore";
        assert_eq!(tidy(rule, None, false), rule);
        assert!(front_matter_tags(rule).is_empty());
        assert_eq!(
            tidy("---\nkey: never closed", None, false),
            "---\nkey: never closed"
        );
    }
}
