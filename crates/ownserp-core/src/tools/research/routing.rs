use crate::tools::args::ResearchAngle;

const FILTER_PREFIXES: [&str; 7] = [
    "-",
    "site:",
    "filetype:",
    "inurl:",
    "intitle:",
    "after:",
    "before:",
];

const LOOK_ALIKE_PHRASES: &[&str] = &[
    "toilet paper",
    "paper towel",
    "paper towels",
    "paper size",
    "paper sizes",
    "paper plane",
    "paper planes",
    "paper bag",
    "paper bags",
    "paper money",
    "paper trading",
    "wall paper",
    "white paper",
    "white papers",
    "study abroad",
    "study guide",
    "study tips",
    "study room",
    "journal entry",
    "journal entries",
    "bullet journal",
    "good news",
    "bad news",
    "news feed",
    "latest version",
    "latest versions",
    "latest release",
    "latest stable",
    "patent leather",
    "video game",
    "video games",
    "video card",
    "video cards",
    "video codec",
    "video editor",
    "video editing",
    "video call",
    "video calls",
    "small talk",
    "pep talk",
    "talk therapy",
];

const ROUTES: [(ResearchAngle, &[&str]); 4] = [
    (
        ResearchAngle::Patents,
        &[
            "patent",
            "patents",
            "patented",
            "patenting",
            "prior art",
            "uspto",
            "wipo",
            "espacenet",
        ],
    ),
    (
        ResearchAngle::Scholar,
        &[
            "paper",
            "papers",
            "study",
            "studies",
            "journal",
            "journals",
            "arxiv",
            "preprint",
            "preprints",
            "peer reviewed",
            "literature review",
            "meta analysis",
            "systematic review",
            "thesis",
            "theses",
            "dissertation",
            "citation",
            "citations",
            "scholarly",
            "academic",
        ],
    ),
    (
        ResearchAngle::News,
        &[
            "news",
            "latest",
            "today",
            "yesterday",
            "this week",
            "breaking",
            "headline",
            "headlines",
            "announced",
            "announcement",
            "announcements",
            "announces",
            "just released",
            "recently released",
            "press release",
        ],
    ),
    (
        ResearchAngle::Videos,
        &[
            "tutorial",
            "tutorials",
            "talk",
            "talks",
            "video",
            "videos",
            "walkthrough",
            "screencast",
            "webinar",
            "keynote",
            "lecture",
            "lectures",
            "youtube",
        ],
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Route {
    pub(crate) angle: ResearchAngle,
    pub(crate) signal: Option<&'static str>,
}

impl Route {
    pub(crate) fn reason(&self) -> String {
        match self.signal {
            Some(signal) => format!("the question says \"{signal}\""),
            None => "no question word points to a narrower endpoint".to_owned(),
        }
    }
}

pub(crate) fn route(question: &str) -> Route {
    let words = signal_words(question);
    ROUTES
        .iter()
        .find_map(|(angle, phrases)| {
            first_phrase(&words, phrases).map(|signal| Route {
                angle: *angle,
                signal: Some(signal),
            })
        })
        .unwrap_or(Route {
            angle: ResearchAngle::Search,
            signal: None,
        })
}

fn signal_words(question: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for token in question.split_whitespace() {
        let lowered = token.to_lowercase().replace(['\'', '\u{2019}'], "");
        if FILTER_PREFIXES
            .iter()
            .any(|prefix| lowered.starts_with(prefix))
        {
            continue;
        }
        words.extend(
            lowered
                .split(|character: char| !character.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .map(str::to_owned),
        );
    }
    mask_look_alikes(&mut words);
    words
}

fn mask_look_alikes(words: &mut [String]) {
    for phrase in LOOK_ALIKE_PHRASES {
        let length = phrase.split(' ').count();
        for start in 0..words.len() {
            if let Some(window) = words.get_mut(start..start.saturating_add(length))
                && is_phrase(window, phrase)
            {
                window.iter_mut().for_each(String::clear);
            }
        }
    }
}

fn is_phrase(window: &[String], phrase: &str) -> bool {
    window.iter().map(String::as_str).eq(phrase.split(' '))
}

fn first_phrase(words: &[String], phrases: &[&'static str]) -> Option<&'static str> {
    phrases.iter().copied().find(|phrase| {
        let length = phrase.split(' ').count();
        words
            .windows(length)
            .any(|window| is_phrase(window, phrase))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routed(question: &str) -> ResearchAngle {
        route(question).angle
    }

    #[test]
    fn paper_words_route_to_scholar() {
        for question in [
            "recent papers on transformer attention",
            "peer reviewed studies of sleep and memory",
            "arxiv preprint about diffusion models",
        ] {
            assert_eq!(routed(question), ResearchAngle::Scholar, "{question}");
        }
        assert_eq!(
            route("what does the paper say about scaling").signal,
            Some("paper")
        );
    }

    #[test]
    fn news_words_route_to_news() {
        for question in [
            "latest news about the central bank rate decision",
            "what was announced at the launch event",
            "breaking headlines on the port strike",
        ] {
            assert_eq!(routed(question), ResearchAngle::News, "{question}");
        }
    }

    #[test]
    fn patent_words_route_to_patents() {
        for question in [
            "solid state battery patent filings",
            "prior art for wireless phone charging",
            "who patented the ballpoint pen",
        ] {
            assert_eq!(routed(question), ResearchAngle::Patents, "{question}");
        }
        assert_eq!(
            routed("patent papers on graphene"),
            ResearchAngle::Patents,
            "patents win over papers"
        );
    }

    #[test]
    fn tutorial_and_talk_words_route_to_videos() {
        assert_eq!(routed("rust async tutorial"), ResearchAngle::Videos);
        assert_eq!(
            routed("conference talks on query planning"),
            ResearchAngle::Videos
        );
    }

    #[test]
    fn a_question_without_a_signal_routes_to_search() {
        for question in [
            "how does rust borrow checking work",
            "buy noise cancelling headphones near me",
            "coffee shops with a view of the river",
        ] {
            let chosen = route(question);
            assert_eq!(chosen.angle, ResearchAngle::Search, "{question}");
            assert_eq!(chosen.signal, None, "{question}");
            assert!(chosen.reason().contains("no question word"), "{question}");
        }
    }

    #[test]
    fn look_alike_phrases_and_excluded_words_do_not_route() {
        for question in [
            "best toilet paper brands",
            "latest version of node",
            "white paper on zero trust networks",
            "how to fix a video card driver crash",
            "-paper solid electrolyte",
            "site:news.example.org rate decision",
        ] {
            assert_eq!(routed(question), ResearchAngle::Search, "{question}");
        }
        assert_eq!(
            routed("video game sales news"),
            ResearchAngle::News,
            "a masked phrase leaves the other words in play"
        );
    }

    #[test]
    fn the_reason_names_the_signal_word() {
        let chosen = route("Which journals cover soil science?");
        assert_eq!(chosen.angle, ResearchAngle::Scholar);
        assert_eq!(chosen.reason(), "the question says \"journals\"");
    }
}
