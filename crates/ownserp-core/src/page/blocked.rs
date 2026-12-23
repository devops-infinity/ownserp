// A real article can speak about these things, so only a short page is judged by its words.
const LONGEST_JUDGED_CHARS: usize = 1_500;

const SIGNS: [(&str, &[&str]); 3] = [
    (
        "a bot check",
        &[
            "just a moment...",
            "checking your browser",
            "checking if the site connection is secure",
            "verify you are human",
            "verify that you are human",
            "verifying you are human",
            "confirm you are not a robot",
            "are you a robot",
            "i'm not a robot",
            "complete the captcha",
            "solve the captcha",
            "unusual traffic from your computer network",
            "enable javascript and cookies to continue",
            "attention required! | cloudflare",
            "pardon our interruption",
            "press & hold to confirm",
        ],
    ),
    (
        "a login page",
        &[
            "sign in to continue",
            "log in to continue",
            "please log in to",
            "please sign in to",
            "you must be logged in",
            "you need to log in",
        ],
    ),
    (
        "an error page",
        &[
            "access denied",
            "403 forbidden",
            "404 not found",
            "error 404",
            "page not found",
            "this page isn't available",
            "this page could not be found",
            "500 internal server error",
            "502 bad gateway",
            "503 service unavailable",
            "service temporarily unavailable",
            "504 gateway time-out",
            "has been blocked",
        ],
    ),
];

/// What a page shows in place of its content, such as a bot check, or None when it looks like a real page.
pub(crate) fn shown_instead(title: Option<&str>, text: &str) -> Option<&'static str> {
    if text.chars().count() > LONGEST_JUDGED_CHARS {
        return None;
    }
    let seen = format!("{}\n{text}", title.unwrap_or_default())
        .to_lowercase()
        .replace('\u{2019}', "'")
        .replace('\u{2026}', "...");
    SIGNS
        .iter()
        .find(|(_, signs)| signs.iter().any(|sign| seen.contains(sign)))
        .map(|(what, _)| *what)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_page_that_refuses_the_reader_is_named_and_an_article_about_it_is_not() {
        for (title, text, expected) in [
            (Some("Just a moment\u{2026}"), "", Some("a bot check")),
            (
                None,
                "Please verify you are human to go on.",
                Some("a bot check"),
            ),
            (
                Some("Site"),
                "Log in to continue reading",
                Some("a login page"),
            ),
            (Some("404 Not Found"), "nginx", Some("an error page")),
            (Some("Tides"), "The moon pulls the sea.", None),
        ] {
            assert_eq!(shown_instead(title, text), expected, "{title:?} {text}");
        }
        let article = format!("How a captcha works. {}", "are you a robot ".repeat(200));
        assert_eq!(shown_instead(Some("Captchas"), &article), None);
    }
}
