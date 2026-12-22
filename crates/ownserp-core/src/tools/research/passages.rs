use crate::passage_model::ModelJudge;
use crate::text;

const STOPWORDS: [&str; 62] = [
    "a", "about", "across", "an", "and", "are", "as", "at", "be", "between", "but", "by", "can",
    "did", "do", "does", "for", "from", "had", "has", "have", "how", "if", "in", "into", "is",
    "it", "its", "me", "my", "of", "on", "or", "our", "over", "should", "so", "than", "that",
    "the", "their", "them", "then", "there", "these", "they", "this", "to", "use", "using", "vs",
    "versus", "was", "we", "were", "what", "when", "where", "which", "who", "why", "with",
];
const MIN_SHARED_START_CHARS: usize = 6;
const MANY_KEYWORDS: usize = 4;
const PASSAGE_CHARS: usize = 400;
const PASSAGES_PER_PAGE: usize = 3;
const MIN_BLOCK_WORDS: usize = 5;
const MIN_LINE_WORDS: usize = 2;
const MIN_SENTENCE_WORDS: usize = 8;
const HEADING_CHARS: usize = 120;
const MAX_CANDIDATES: usize = 400;
const MAX_JUDGED_PASSAGES: usize = 16;
const MIN_MODEL_SCORE: f32 = 6.0;

/// Scores candidate passages against a question; None marks a passage that does not answer it.
pub(crate) trait PassageScorer {
    fn scores(&self, question: &str, passages: &[String]) -> Vec<Option<f64>>;
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct WordOverlap;

impl PassageScorer for WordOverlap {
    fn scores(&self, question: &str, passages: &[String]) -> Vec<Option<f64>> {
        let words = keywords(question);
        let needed = required_hits(words.len()).min(words.len());
        passages
            .iter()
            .map(|passage| {
                let hits = keyword_hits(passage, &words);
                (hits >= needed).then_some(hits as f64)
            })
            .collect()
    }
}

// The model judges only the passages that share words with the question; a failed model falls back to word overlap.
impl PassageScorer for ModelJudge<'_> {
    fn scores(&self, question: &str, passages: &[String]) -> Vec<Option<f64>> {
        let by_words = WordOverlap.scores(question, passages);
        let mut shortlist: Vec<(f64, usize)> = by_words
            .iter()
            .enumerate()
            .filter_map(|(position, score)| score.map(|score| (score, position)))
            .collect();
        shortlist.sort_by(|left, right| right.0.total_cmp(&left.0).then(left.1.cmp(&right.1)));
        shortlist.truncate(MAX_JUDGED_PASSAGES);
        if shortlist.is_empty() {
            return by_words;
        }
        let judged: Vec<String> = shortlist
            .iter()
            .filter_map(|(_, position)| passages.get(*position).cloned())
            .collect();
        let Some(model_scores) = self.judge(question, &judged) else {
            return by_words;
        };
        let mut scores = vec![None; passages.len()];
        for ((_, position), score) in shortlist.into_iter().zip(model_scores) {
            if let Some(slot) = scores.get_mut(position)
                && score >= MIN_MODEL_SCORE
            {
                *slot = Some(f64::from(score));
            }
        }
        if scores.iter().all(Option::is_none) {
            self.count_unanswered();
        }
        scores
    }
}

// The scorer reads each passage with its section heading in front when it is short; the caller gets it without.
pub(crate) fn rank_passages(scorer: &dyn PassageScorer, question: &str, page: &str) -> Vec<String> {
    let (texts, shapes): (Vec<String>, Vec<(usize, bool)>) = split_passages(page)
        .into_iter()
        .map(|passage| (passage.sent, (passage.shown_from, passage.is_sentence)))
        .unzip();
    let scores = scorer.scores(question, &texts);
    let mut scored: Vec<(f64, bool, usize, usize)> = scores
        .into_iter()
        .zip(shapes)
        .enumerate()
        .filter_map(|(position, (score, (shown_from, is_sentence)))| {
            score.map(|score| (score, is_sentence, position, shown_from))
        })
        .collect();
    scored.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then(right.1.cmp(&left.1))
            .then(left.2.cmp(&right.2))
    });
    scored
        .into_iter()
        .take(PASSAGES_PER_PAGE)
        .filter_map(|(_, _, position, shown_from)| {
            texts
                .get(position)
                .and_then(|text| text.get(shown_from..))
                .map(str::to_owned)
        })
        .collect()
}

pub(crate) fn keywords(question: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let lowered = question.to_lowercase();
    for word in words_of(&lowered) {
        if word.chars().count() >= 2
            && !STOPWORDS.contains(&word)
            && !words.iter().any(|seen| seen == word)
        {
            words.push(word.to_owned());
        }
    }
    words
}

pub(crate) fn keyword_hits(text: &str, keywords: &[String]) -> usize {
    let lowered = text.to_lowercase();
    let tokens: Vec<&str> = words_of(&lowered).collect();
    keywords
        .iter()
        .filter(|keyword| tokens.iter().any(|token| token_matches(token, keyword)))
        .count()
}

pub(crate) const fn required_hits(keyword_count: usize) -> usize {
    if keyword_count >= MANY_KEYWORDS { 2 } else { 1 }
}

fn words_of(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
}

fn stem(word: &str) -> &str {
    word.strip_suffix('s')
        .filter(|singular| singular.chars().count() >= 3)
        .unwrap_or(word)
}

fn token_matches(token: &str, keyword: &str) -> bool {
    let (token, keyword) = (stem(token), stem(keyword));
    if token == keyword {
        return true;
    }
    let is_long = |word: &str| word.chars().count() >= MIN_SHARED_START_CHARS;
    is_long(token)
        && is_long(keyword)
        && token
            .chars()
            .zip(keyword.chars())
            .take_while(|(left, right)| left == right)
            .count()
            >= MIN_SHARED_START_CHARS
}

#[derive(Debug)]
struct Passage {
    sent: String,
    shown_from: usize,
    is_sentence: bool,
}

impl Passage {
    fn new(window: String, heading: Option<&str>) -> Self {
        let is_sentence = window.split_whitespace().count() >= MIN_SENTENCE_WORDS;
        match heading.filter(|_| !is_sentence) {
            Some(heading) => {
                let prefix = format!("{heading}: ");
                Self {
                    shown_from: prefix.len(),
                    sent: prefix + &window,
                    is_sentence,
                }
            }
            None => Self {
                sent: window,
                shown_from: 0,
                is_sentence,
            },
        }
    }

    #[cfg(test)]
    fn shown(&self) -> &str {
        self.sent.get(self.shown_from..).unwrap_or_default()
    }
}

fn split_passages(page: &str) -> Vec<Passage> {
    let prose = without_link_targets(page);
    let mut passages = Vec::new();
    for (block, heading) in blocks(&prose) {
        passages.extend(
            sentence_windows(&block)
                .into_iter()
                .map(|window| Passage::new(window, heading.as_deref())),
        );
        if passages.len() >= MAX_CANDIDATES {
            break;
        }
    }
    passages.truncate(MAX_CANDIDATES);
    passages
}

fn blocks(text: &str) -> Vec<(String, Option<String>)> {
    let mut sections = Sections::default();
    for raw in text.lines() {
        sections.take(raw.trim());
    }
    sections.flush();
    sections.found
}

// A list line, or each short line under a heading, is its own candidate; other lines join into a paragraph.
#[derive(Debug, Default)]
struct Sections<'a> {
    found: Vec<(String, Option<String>)>,
    run: Vec<&'a str>,
    heading: Option<String>,
    has_content: bool,
}

impl<'a> Sections<'a> {
    fn take(&mut self, line: &'a str) {
        if line.is_empty() || is_rule(line) {
            self.flush();
            return;
        }
        let is_first = !self.has_content;
        self.has_content = true;
        if let Some(title) = line.strip_prefix('#') {
            self.flush();
            self.set_heading(title.trim_start_matches('#'));
            return;
        }
        if is_first && is_opening_heading(line) {
            self.set_heading(line);
            return;
        }
        match list_item(line) {
            Some(item) => {
                self.flush();
                self.push(&[item], true);
            }
            None => self.run.push(quote_body(line)),
        }
    }

    fn set_heading(&mut self, title: &str) {
        let heading = text::clean(title.trim(), HEADING_CHARS);
        if !heading.is_empty() {
            self.heading = Some(heading);
        }
    }

    fn flush(&mut self) {
        let run = std::mem::take(&mut self.run);
        let is_line_list = self.heading.is_some() && run.iter().all(|line| is_short(line));
        if is_line_list {
            for line in run {
                self.push(&[line], true);
            }
        } else {
            self.push(&run, false);
        }
    }

    fn push(&mut self, lines: &[&str], is_line: bool) {
        let words: Vec<&str> = lines
            .iter()
            .flat_map(|line| line.split_whitespace())
            .filter(|word| !word.contains("://") && word.chars().any(char::is_alphanumeric))
            .collect();
        let needed = if is_line && self.heading.is_some() {
            MIN_LINE_WORDS
        } else {
            MIN_BLOCK_WORDS
        };
        if words.len() >= needed {
            self.found
                .push((text::sanitize(&words.join(" ")), self.heading.clone()));
        }
    }
}

fn is_short(line: &str) -> bool {
    line.split_whitespace().count() < MIN_SENTENCE_WORDS
}

fn is_opening_heading(line: &str) -> bool {
    is_short(line)
        && list_item(line).is_none()
        && !line.starts_with(['|', '<', '!', '`', '>'])
        && !line.ends_with(['.', '!', '?', ':'])
        && line.chars().any(char::is_alphanumeric)
}

fn is_rule(line: &str) -> bool {
    line.chars()
        .all(|character| matches!(character, '|' | '-' | ':' | '=' | '*' | '_' | ' '))
}

fn quote_body(line: &str) -> &str {
    line.trim_start_matches('>').trim_start()
}

fn list_item(line: &str) -> Option<&str> {
    let line = quote_body(line);
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return Some(rest);
        }
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let numbered = line.get(digits..).and_then(|rest| rest.strip_prefix(". "));
    numbered.filter(|_| digits > 0)
}

fn sentence_windows(block: &str) -> Vec<String> {
    let mut windows = Vec::new();
    let mut current = String::new();
    for sentence in sentences(block) {
        let joined = current
            .chars()
            .count()
            .saturating_add(1)
            .saturating_add(sentence.chars().count());
        if !current.is_empty() && joined > PASSAGE_CHARS {
            windows.push(std::mem::take(&mut current));
        }
        if current.is_empty() {
            current = text::cap(sentence, PASSAGE_CHARS).0;
        } else {
            current.push(' ');
            current.push_str(sentence);
        }
    }
    if !current.is_empty() {
        windows.push(current);
    }
    windows
}

fn sentences(block: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut characters = block.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        let ends = matches!(character, '.' | '!' | '?')
            && characters
                .peek()
                .is_some_and(|(_, next)| next.is_whitespace());
        if ends {
            let end = index.saturating_add(character.len_utf8());
            found.extend(block.get(start..end).map(str::trim));
            start = end;
        }
    }
    found.extend(block.get(start..).map(str::trim));
    found.retain(|sentence| !sentence.is_empty());
    found
}

// A link keeps its label and loses its target; an image loses both.
fn without_link_targets(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(joint) = rest.find("](") {
        let before = rest.get(..joint).unwrap_or_default();
        let target = rest.get(joint.saturating_add(2)..).unwrap_or_default();
        let open = before.rfind('[');
        let close = target
            .find(')')
            .filter(|close| !target.get(..*close).unwrap_or_default().contains(' '));
        match (open, close) {
            (Some(open), Some(close)) => {
                let lead = before.get(..open).unwrap_or_default();
                let label = before.get(open.saturating_add(1)..).unwrap_or_default();
                match lead.strip_suffix('!') {
                    Some(lead) => kept.push_str(lead),
                    None => {
                        kept.push_str(lead);
                        kept.push_str(label);
                    }
                }
                rest = target.get(close.saturating_add(1)..).unwrap_or_default();
            }
            _ => {
                kept.push_str(before);
                kept.push_str("](");
                rest = target;
            }
        }
    }
    kept.push_str(rest);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "# Transformer attention\n\n![diagram](https://img.example/a.png)\n\nTransformer attention lets each token weigh every other token when the model builds its [representation](https://example.org/rep).\n\n- Attention heads split the work so each head can follow a different relation.\n\nCookie settings and privacy choices for this site are stored on your device.\n\n| --- | --- |\n";

    #[test]
    fn a_page_splits_into_prose_passages_without_headings_links_or_images() {
        let passages: Vec<String> = split_passages(PAGE)
            .iter()
            .map(|passage| passage.shown().to_owned())
            .collect();
        assert_eq!(passages.len(), 3, "{passages:?}");
        let first = passages.first().expect("first");
        assert!(first.starts_with("Transformer attention lets"), "{first}");
        assert!(first.ends_with("builds its representation."), "{first}");
        assert!(passages.iter().all(|passage| !passage.contains("http")));
        assert!(passages.iter().all(|passage| !passage.contains("diagram")));
        assert!(
            passages
                .get(1)
                .is_some_and(|passage| passage.starts_with("Attention heads")),
            "{passages:?}"
        );
    }

    #[test]
    fn a_long_block_is_cut_into_windows_on_sentence_ends() {
        let sentence = "Each sentence repeats the same words to fill a passage window. ";
        let block = sentence.repeat(20);
        let windows = sentence_windows(text::sanitize(&block).as_str());
        assert!(windows.len() > 1, "{windows:?}");
        for window in &windows {
            assert!(window.chars().count() <= PASSAGE_CHARS, "{window}");
            assert!(window.ends_with('.'), "{window}");
        }
        let one = sentence_windows(&"x".repeat(1_000));
        let longest = one.first().map(|window| window.chars().count());
        assert_eq!(longest, Some(PASSAGE_CHARS));
    }

    const QUESTION: &str = "how do transformer attention heads work";

    #[test]
    fn passages_rank_by_word_overlap_with_the_question() {
        let ranked = rank_passages(&WordOverlap, QUESTION, PAGE);
        assert_eq!(ranked.len(), 2, "{ranked:?}");
        assert!(
            ranked
                .first()
                .is_some_and(|top| top.starts_with("Attention heads")),
            "the passage that names the most question words comes first: {ranked:?}"
        );
        assert!(ranked.iter().all(|passage| !passage.contains("Cookie")));
        let unrelated = rank_passages(&WordOverlap, "volcanic soil chemistry", PAGE);
        assert!(unrelated.is_empty(), "{unrelated:?}");
        assert_eq!(
            rank_passages(&WordOverlap, QUESTION, PAGE),
            ranked,
            "the same page gives the same ranking"
        );
    }

    struct LastFirst;

    impl PassageScorer for LastFirst {
        fn scores(&self, _question: &str, passages: &[String]) -> Vec<Option<f64>> {
            (0..passages.len())
                .map(|index| Some(index as f64))
                .collect()
        }
    }

    #[test]
    fn another_scorer_plugs_into_the_same_ranking() {
        let ranked = rank_passages(&LastFirst, "anything", PAGE);
        assert!(
            ranked
                .first()
                .is_some_and(|top| top.starts_with("Cookie settings")),
            "{ranked:?}"
        );
    }

    fn judge_with<'a>(
        score: impl Fn(&str, &[String]) -> crate::error::Result<Vec<f32>> + 'a,
    ) -> ModelJudge<'a> {
        crate::passage_model::judge_for_test(
            score,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(30),
        )
    }

    #[test]
    fn the_model_judges_only_word_matched_passages_and_keeps_those_above_its_floor() {
        let seen = std::cell::RefCell::new(Vec::new());
        let judge = judge_with(|_: &str, passages: &[String]| {
            seen.borrow_mut().extend(passages.iter().cloned());
            Ok(passages
                .iter()
                .map(|passage| {
                    if passage.starts_with("Transformer") {
                        9.0
                    } else {
                        1.0
                    }
                })
                .collect())
        });
        let ranked = rank_passages(&judge, QUESTION, PAGE);
        assert_eq!(ranked.len(), 1, "{ranked:?}");
        assert!(
            ranked
                .first()
                .is_some_and(|top| top.starts_with("Transformer attention lets")),
            "the model outranks word overlap and drops what it scores below its floor: {ranked:?}"
        );
        assert!(
            seen.borrow()
                .iter()
                .all(|passage| !passage.contains("Cookie")),
            "a passage that shares no question word is never sent to the model: {:?}",
            seen.borrow()
        );
        assert!(crate::passage_model::failure_for_test(judge).is_none());
    }

    #[test]
    fn a_failed_model_falls_back_to_word_overlap_and_keeps_the_reason() {
        let judge = judge_with(|_: &str, _: &[String]| {
            Err(crate::error::Error::Projection(
                "the network failed".to_owned(),
            ))
        });
        assert_eq!(
            rank_passages(&judge, QUESTION, PAGE),
            rank_passages(&WordOverlap, QUESTION, PAGE)
        );
        let reason = crate::passage_model::failure_for_test(judge).expect("a reason");
        assert!(reason.contains("the network failed"), "{reason}");
    }

    #[test]
    fn a_model_that_keeps_no_passage_on_a_page_counts_it_as_unanswered() {
        let judge = judge_with(|_: &str, passages: &[String]| Ok(vec![1.0; passages.len()]));
        assert!(rank_passages(&judge, QUESTION, PAGE).is_empty());
        assert!(rank_passages(&judge, "volcanic soil chemistry", PAGE).is_empty());
        assert_eq!(
            crate::passage_model::unanswered_for_test(&judge),
            1,
            "only a page the model judged counts"
        );
        assert!(crate::passage_model::failure_for_test(judge).is_none());
    }

    const VERSIONS: &str = "Rust Versions\nStable: 1.100.1\nBeta: 1.101.0 (24 December)\nNightly: 1.102.0\nStabilize feature unix_kill_process_group";
    const LATEST: &str = "What is the latest stable Rust release?";

    #[test]
    fn a_short_line_counts_with_its_heading_and_is_shown_without_it() {
        let ranked = rank_passages(&WordOverlap, LATEST, VERSIONS);
        assert_eq!(ranked, ["Stable: 1.100.1"]);
        assert!(rank_passages(&WordOverlap, LATEST, "Stable: 1.100.1\nBeta: 1.101.0").is_empty());
        let sections = "# Releases\n\nSome intro text that explains the release train for readers.\n\n## Rust Versions\n\n- Stable: 1.100.1\n- Beta: 1.101.0";
        let passages = split_passages(sections);
        let sent: Vec<&str> = passages
            .iter()
            .map(|passage| passage.sent.as_str())
            .collect();
        assert_eq!(
            sent,
            [
                "Some intro text that explains the release train for readers.",
                "Rust Versions: Stable: 1.100.1",
                "Rust Versions: Beta: 1.101.0",
            ]
        );
        let shown: Vec<&str> = passages.iter().map(Passage::shown).collect();
        assert_eq!(shown[1], "Stable: 1.100.1");
        assert_eq!(
            rank_passages(&WordOverlap, LATEST, sections),
            ["Stable: 1.100.1"]
        );
    }

    #[test]
    fn a_short_opening_heading_is_not_offered_as_a_passage() {
        let body = "A checkpoint starvation fix needs a gap with no reader holding the log open.";
        let headed = format!("Dealing with checkpoint starvation\n\n{body}");
        let shown: Vec<String> = split_passages(&headed)
            .iter()
            .map(|passage| passage.shown().to_owned())
            .collect();
        assert_eq!(shown, [body]);
    }

    struct Even;

    impl PassageScorer for Even {
        fn scores(&self, _question: &str, passages: &[String]) -> Vec<Option<f64>> {
            vec![Some(1.0); passages.len()]
        }
    }

    #[test]
    fn a_full_sentence_ranks_ahead_of_short_lines_with_the_same_score() {
        let page = "# HTTP methods\n\n- RFC 9110 idempotent methods\n- RFC 8164 idempotent methods\n- RFC 8336 idempotent methods\n\nThe RFC 9110 text states that the idempotent HTTP methods are PUT, DELETE, and every safe method.";
        let even = rank_passages(&Even, "anything", page);
        assert_eq!(even.len(), PASSAGES_PER_PAGE, "{even:?}");
        assert!(even[0].starts_with("The RFC 9110 text states"), "{even:?}");
        let by_words = rank_passages(
            &WordOverlap,
            "Which HTTP methods are idempotent according to RFC 9110?",
            page,
        );
        assert!(
            by_words[0].starts_with("The RFC 9110 text states"),
            "{by_words:?}"
        );
    }

    #[test]
    fn keywords_drop_stopwords_and_repeats_and_match_plurals_and_shared_starts() {
        assert_eq!(
            keywords("What is the cost of the costs of Rust?"),
            ["cost", "costs", "rust"]
        );
        assert_eq!(keyword_hits("Two heads", &["head".to_owned()]), 1);
        let configure = ["configure".to_owned()];
        assert_eq!(keyword_hits("Configuration files", &configure), 1);
        assert_eq!(keyword_hits("cat", &["catalog".to_owned()]), 0);
        assert_eq!(required_hits(3), 1);
        assert_eq!(required_hits(4), 2);
    }
}
