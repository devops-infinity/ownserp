use std::cell::OnceCell;
use std::collections::{HashMap, VecDeque};

use url::Url;

use crate::response::OutlineEntry;
use crate::text::clean;
use crate::urls::{LinkTarget, link_target};

const MAX_LABEL_BYTES: usize = 2_000;
const MAX_TARGET_BYTES: usize = 4_096;
const MIN_SCHEME_BYTES: usize = 2;
const MAX_SCHEME_BYTES: usize = 32;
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
    let marker_count = rest.bytes().take_while(|byte| *byte == marker).count();
    (marker_count >= 3).then(|| {
        (
            marker,
            marker_count,
            rest.get(marker_count..).unwrap_or_default(),
        )
    })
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

pub(crate) fn tidy(markdown: &str, page: Option<&Url>, should_keep_images: bool) -> String {
    let markdown = front_matter(markdown).map_or(markdown, |(_, rest)| rest);
    let mut out = String::with_capacity(markdown.len());
    let mut is_after_blank = true;
    for (line, in_code) in lines_with_fences(markdown) {
        if in_code {
            out.push_str(line);
            out.push('\n');
            is_after_blank = false;
            continue;
        }
        if is_skip_link(line) || is_blocked_definition(line, page) {
            continue;
        }
        let rewritten = if line.contains(['[', '<']) {
            rewrite_prose(line, page, should_keep_images)
        } else {
            line.to_owned()
        };
        if rewritten.trim().is_empty() {
            if !is_after_blank {
                out.push('\n');
            }
            is_after_blank = true;
            continue;
        }
        out.push_str(&rewritten);
        out.push('\n');
        is_after_blank = false;
    }
    out.truncate(out.trim_end().len());
    out
}

fn is_skip_link(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed
        .get(..9)
        .is_some_and(|head| head.eq_ignore_ascii_case("[skip to "))
        && Scan::new(trimmed)
            .link(0, trimmed.len())
            .is_some_and(|link| link.end == trimmed.len())
}

fn is_blocked_definition(line: &str, page: Option<&Url>) -> bool {
    let Some(target) = definition_target(line) else {
        return false;
    };
    let (address, _) = split_target(target);
    matches!(link_target(address, page), LinkTarget::Blocked)
}

fn definition_target(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    if line.len().saturating_sub(rest.len()) > MAX_FENCE_INDENT
        || !rest.starts_with('[')
        || rest.starts_with("[^")
    {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut index = 1_usize;
    let close = loop {
        match *bytes.get(index)? {
            b'\\' => index = index.saturating_add(1),
            b'[' => return None,
            b']' => break index,
            _ => {}
        }
        if index >= MAX_LABEL_BYTES {
            return None;
        }
        index = index.saturating_add(1);
    };
    let label = rest.get(1..close)?;
    let after = rest.get(close.saturating_add(1)..)?;
    let target = after.strip_prefix(':')?.trim();
    (!label.trim().is_empty() && !target.is_empty()).then_some(target)
}

#[derive(Debug)]
struct Link<'a> {
    label: (usize, usize),
    target: &'a str,
    end: usize,
}

fn pairs(bytes: &[u8], open: u8, close: u8, limit: usize) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut opened: VecDeque<usize> = VecDeque::new();
    let mut index = 0_usize;
    while index < bytes.len() {
        while opened
            .front()
            .is_some_and(|front| index.saturating_sub(*front) >= limit)
        {
            opened.pop_front();
        }
        match bytes.get(index) {
            Some(b'\\') => index = index.saturating_add(1),
            Some(byte) if *byte == open => opened.push_back(index),
            Some(byte) if *byte == close => {
                if let Some(at) = opened.pop_back() {
                    found.push((at, index));
                }
            }
            _ => {}
        }
        index = index.saturating_add(1);
    }
    found.sort_unstable();
    found
}

fn closer(found: &[(usize, usize)], open: usize, end: usize) -> Option<usize> {
    let position = found.binary_search_by_key(&open, |pair| pair.0).ok()?;
    found
        .get(position)
        .map(|(_, close)| *close)
        .filter(|close| *close < end)
}

fn backtick_runs(bytes: &[u8]) -> HashMap<usize, Vec<usize>> {
    let mut runs: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut index = 0_usize;
    while index < bytes.len() {
        let run = run_length(bytes, index, bytes.len());
        if run == 0 {
            index = index.saturating_add(1);
        } else {
            runs.entry(run).or_default().push(index);
            index = index.saturating_add(run);
        }
    }
    runs
}

fn run_length(bytes: &[u8], start: usize, end: usize) -> usize {
    bytes.get(start..end).map_or(0, |rest| {
        rest.iter().take_while(|byte| **byte == b'`').count()
    })
}

fn is_scheme_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-')
}

fn stops_autolink(byte: &u8) -> bool {
    matches!(*byte, b'<' | b'>' | b' ') || byte.is_ascii_control()
}

#[derive(Debug)]
struct Scan<'a> {
    text: &'a str,
    brackets: OnceCell<Vec<(usize, usize)>>,
    parens: OnceCell<Vec<(usize, usize)>>,
    backticks: OnceCell<HashMap<usize, Vec<usize>>>,
}

impl<'a> Scan<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            brackets: OnceCell::new(),
            parens: OnceCell::new(),
            backticks: OnceCell::new(),
        }
    }

    fn link(&self, open: usize, end: usize) -> Option<Link<'a>> {
        let bytes = self.text.as_bytes();
        let brackets = self
            .brackets
            .get_or_init(|| pairs(bytes, b'[', b']', MAX_LABEL_BYTES));
        let close = closer(brackets, open, end)?;
        let paren = close.saturating_add(1);
        if bytes.get(paren) != Some(&b'(') {
            return None;
        }
        let parens = self
            .parens
            .get_or_init(|| pairs(bytes, b'(', b')', MAX_TARGET_BYTES));
        let target_end = closer(parens, paren, end)?;
        Some(Link {
            label: (open.saturating_add(1), close),
            target: self.text.get(paren.saturating_add(1)..target_end)?,
            end: target_end.saturating_add(1),
        })
    }

    fn past_code_span(&self, start: usize, end: usize) -> usize {
        let bytes = self.text.as_bytes();
        let run = run_length(bytes, start, end).max(1);
        let from = start.saturating_add(run);
        self.backticks
            .get_or_init(|| backtick_runs(bytes))
            .get(&run)
            .and_then(|starts| starts.get(starts.partition_point(|run_start| *run_start < from)))
            .map(|run_start| run_start.saturating_add(run))
            .filter(|close| *close <= end)
            .unwrap_or(from)
    }

    fn autolink(&self, open: usize, end: usize) -> Option<(usize, &'a str)> {
        let bytes = self.text.as_bytes();
        let rest = bytes.get(open.saturating_add(1)..end)?;
        let scheme = rest
            .iter()
            .take(MAX_SCHEME_BYTES.saturating_add(1))
            .take_while(|byte| is_scheme_byte(**byte))
            .count();
        if !(MIN_SCHEME_BYTES..=MAX_SCHEME_BYTES).contains(&scheme)
            || !rest.first()?.is_ascii_alphabetic()
            || rest.get(scheme) != Some(&b':')
        {
            return None;
        }
        let after_scheme = rest.get(scheme..)?;
        let length = after_scheme.iter().position(stops_autolink)?;
        let close = open
            .saturating_add(1)
            .saturating_add(scheme)
            .saturating_add(length);
        if bytes.get(close) != Some(&b'>') {
            return None;
        }
        let target = self.text.get(open.saturating_add(1)..close)?;
        Some((close.saturating_add(1), target))
    }
}

#[derive(Debug)]
struct Prose<'a> {
    scan: Scan<'a>,
    page: Option<&'a Url>,
    should_keep_images: bool,
}

fn rewrite_prose(text: &str, page: Option<&Url>, should_keep_images: bool) -> String {
    let prose = Prose {
        scan: Scan::new(text),
        page,
        should_keep_images,
    };
    let mut out = String::with_capacity(text.len());
    prose.rewrite(0, text.len(), &mut out);
    out
}

impl Prose<'_> {
    fn rewrite(&self, start: usize, end: usize, out: &mut String) {
        let text = self.scan.text;
        let bytes = text.as_bytes();
        let mut copied = start;
        let mut index = start;
        while index < end {
            index = match bytes.get(index) {
                Some(b'\\') => index.saturating_add(2),
                Some(b'`') => self.scan.past_code_span(index, end),
                Some(b'[') => match self.scan.link(index, end) {
                    Some(link) => {
                        let is_image =
                            index > start && bytes.get(index.saturating_sub(1)) == Some(&b'!');
                        let from = if is_image {
                            index.saturating_sub(1)
                        } else {
                            index
                        };
                        out.push_str(text.get(copied..from).unwrap_or_default());
                        self.write_link(&link, is_image, out);
                        copied = link.end;
                        link.end
                    }
                    None => index.saturating_add(1),
                },
                Some(b'<') => match self.scan.autolink(index, end) {
                    Some((after, target)) => {
                        if matches!(link_target(target, self.page), LinkTarget::Blocked) {
                            out.push_str(text.get(copied..index).unwrap_or_default());
                            copied = after;
                        }
                        after
                    }
                    None => index.saturating_add(1),
                },
                _ => index.saturating_add(1),
            };
        }
        out.push_str(text.get(copied..end).unwrap_or_default());
    }

    fn write_link(&self, link: &Link<'_>, is_image: bool, out: &mut String) {
        if is_image && !self.should_keep_images {
            return;
        }
        let (label_start, label_end) = link.label;
        let (address, title) = split_target(link.target);
        let target = match link_target(address, self.page) {
            LinkTarget::Web(absolute) => format!(
                "{}{title}",
                absolute.replace('(', "%28").replace(')', "%29")
            ),
            LinkTarget::Other => link.target.trim().to_owned(),
            LinkTarget::Blocked => {
                self.rewrite(label_start, label_end, out);
                return;
            }
        };
        let mark = out.len();
        if is_image {
            out.push('!');
        }
        out.push('[');
        let label_at = out.len();
        self.rewrite(label_start, label_end, out);
        let label = out.get(label_at..).unwrap_or_default();
        if !is_image && label.trim().is_empty() {
            out.truncate(mark);
            return;
        }
        out.push_str("](");
        out.push_str(&target);
        out.push(')');
    }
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
    let mark_count = rest.bytes().take_while(|byte| *byte == b'#').count();
    let level = u8::try_from(mark_count)
        .ok()
        .filter(|level| (1..=6).contains(level))?;
    let after = rest.get(mark_count..)?;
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
    Scan::new(body).plain(0, body.len())
}

impl Scan<'_> {
    fn plain(&self, start: usize, end: usize) -> String {
        let body = self.text.get(start..end).unwrap_or_default();
        let anchor = body.ends_with('}').then(|| body.rfind("{#")).flatten();
        let end = anchor.map_or(end, |anchor_offset| start.saturating_add(anchor_offset));
        let bytes = self.text.as_bytes();
        let mut plain = String::with_capacity(end.saturating_sub(start));
        let mut copied = start;
        let mut index = start;
        while index < end {
            if bytes.get(index) == Some(&b'[')
                && let Some(link) = self.link(index, end)
            {
                let from = if index > start && bytes.get(index.saturating_sub(1)) == Some(&b'!') {
                    index.saturating_sub(1)
                } else {
                    index
                };
                plain.push_str(self.text.get(copied..from).unwrap_or_default());
                plain.push_str(&self.plain(link.label.0, link.label.1));
                copied = link.end;
                index = link.end;
            } else {
                index = index.saturating_add(1);
            }
        }
        plain.push_str(self.text.get(copied..end).unwrap_or_default());
        heading_text(&plain)
    }
}

fn heading_text(plain: &str) -> String {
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

    #[test]
    fn a_line_of_open_brackets_comes_back_unchanged() {
        let line = "[".repeat(4_000_000);
        assert_eq!(tidy(&line, None, false), line);
    }

    #[test]
    fn a_line_of_unclosed_link_targets_comes_back_unchanged() {
        let line = "[a](".repeat(1_000_000);
        assert_eq!(tidy(&line, None, false), line);
    }

    #[test]
    fn backtick_runs_of_every_length_still_let_a_later_link_be_rewritten() {
        let runs: Vec<String> = (1..=2_800).map(|length| "`".repeat(length)).collect();
        let code = runs.join(" ");
        let line = format!("{code} [x](/a?utm_source=y)");
        assert_eq!(
            tidy(&line, page().as_ref(), false),
            format!("{code} [x](https://example.com/a)")
        );
    }

    #[test]
    fn code_spans_inside_a_label_end_at_the_label() {
        assert_eq!(
            tidy("[a `b](/x) c` d", page().as_ref(), false),
            "[a `b](https://example.com/x) c` d"
        );
    }

    #[test]
    fn unsafe_autolinks_and_reference_definitions_are_dropped() {
        let markdown = "Run <javascript:alert(1)> now, see <https://example.com/a> or <a@example.com>\n[bad]: javascript:alert(1) \"Title\"\n  [worse]: <JavaScript:alert(2)>\n[good]: https://example.com/g\n[^1]: Note: kept\n`<javascript:x>`";
        assert_eq!(
            tidy(markdown, None, false),
            "Run  now, see <https://example.com/a> or <a@example.com>\n[good]: https://example.com/g\n[^1]: Note: kept\n`<javascript:x>`"
        );
        assert_eq!(
            tidy("[<javascript:x> label](https://example.com/)", None, false),
            "[ label](https://example.com/)"
        );
    }

    #[test]
    fn an_escaped_bracket_in_a_heading_stays_literal() {
        let shape: Vec<String> = outline("## \\[not](a link)\n## [yes](/y) [too](/t)")
            .into_iter()
            .map(|entry| entry.text)
            .collect();
        assert_eq!(shape, ["[not](a link)", "yes too"]);
    }
}
