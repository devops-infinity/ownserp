use crate::help_text::OUTPUT;
use crate::ui::HelpPage;

pub(crate) const VARIABLES: &[(&str, &str)] = &[
    ("profile", "OWNSERP_PROFILE"),
    ("ledger-dir", "OWNSERP_LEDGER_DIR"),
    ("bind", "OWNSERP_BIND"),
    ("bearer-token-file", "OWNSERP_BEARER_TOKEN_FILE"),
    ("token-store", "OWNSERP_TOKEN_STORE"),
];

pub(crate) const EXIT_STATUS: &[(u8, &str)] = &[
    (0, "success"),
    (
        1,
        "a failure not listed below, such as a bad setting or a ledger fault",
    ),
    (2, "a bad command line, or a removal that still needs --yes"),
    (3, "the API key is missing or was rejected"),
    (
        4,
        "refused by the budget, the credits, a rate limit, or a held run-once key",
    ),
    (5, "Serper did not answer, or the deadline passed"),
    (
        75,
        "the HTTP server made no progress for 60 seconds and stopped",
    ),
    (129, "stopped by SIGHUP"),
    (130, "stopped by Ctrl-C, or the call was cancelled"),
    (143, "stopped by SIGTERM"),
];

const SEARCH: &[&str] = &[
    "search",
    "news",
    "images",
    "videos",
    "shopping",
    "scholar",
    "patents",
    "places",
    "maps",
    "reviews",
    "lens",
    "autocomplete",
    "batch",
];

const fn page(path: &'static str, examples: &'static [&'static str]) -> HelpPage {
    noted(path, examples, "")
}

const fn noted(
    path: &'static str,
    examples: &'static [&'static str],
    note: &'static str,
) -> HelpPage {
    HelpPage {
        path,
        examples,
        groups: &[],
        note,
    }
}

pub(crate) const HELP_PAGES: &[HelpPage] = &[
    HelpPage {
        path: "",
        examples: &[
            "ownserp search \"rust async\"",
            "ownserp research \"what changed in HTTP/3\" --effort quick",
            "ownserp serve",
            "ownserp doctor",
        ],
        groups: &[
            ("Search", SEARCH),
            (
                "Read and research",
                &["scrape", "research", "resolve", "locations"],
            ),
            ("Credits and service", &["usage", "status", "audit"]),
            ("Serve", &["serve", "token", "tools"]),
            (
                "Set up",
                &["doctor", "config", "mcp-config", "skill", "passage-model"],
            ),
            (
                "About this program",
                &["update", "man", "completions", "sbom", "eval"],
            ),
        ],
        note: "Help for one command: ownserp search -h\n\
               Documentation: https://github.com/devops-infinity/ownserp#readme\n\
               Report a bug: https://github.com/devops-infinity/ownserp/issues/new",
    },
    page(
        "serve",
        &[
            "ownserp serve",
            "ownserp serve --http",
            "ownserp serve --http --bind 127.0.0.1:9000 --enable-batch",
            "ownserp serve --allowed-tools search,scrape,usage",
        ],
    ),
    page("tools", &["ownserp tools", "ownserp tools --json"]),
    page(
        "eval",
        &[
            "ownserp eval --file golden.json --max-credits 20",
            "ownserp eval --file golden.json --max-credits 20 --min-hit-rate 0.8",
        ],
    ),
    page(
        "doctor",
        &[
            "ownserp doctor",
            "ownserp doctor --http --bind 0.0.0.0:8777",
            "ownserp doctor --json",
        ],
    ),
    HelpPage {
        path: "config",
        examples: &["ownserp config show", "ownserp config set-api-key"],
        groups: &[
            ("Settings", &["show"]),
            ("API key", &["set-api-key", "delete-api-key"]),
        ],
        note: "Help for one command: ownserp config show -h",
    },
    page(
        "config show",
        &["ownserp config show", "ownserp config show --json"],
    ),
    page("config set-api-key", &["ownserp config set-api-key"]),
    page("config delete-api-key", &["ownserp config delete-api-key"]),
    HelpPage {
        path: "audit",
        examples: &["ownserp audit verify", "ownserp audit rotate --dry-run"],
        groups: &[(
            "Commands",
            &["verify", "rotate", "clear-reservations", "remove"],
        )],
        note: "Help for one command: ownserp audit verify -h",
    },
    page(
        "audit verify",
        &["ownserp audit verify", "ownserp audit verify --json"],
    ),
    page(
        "audit rotate",
        &[
            "ownserp audit rotate --dry-run",
            "ownserp audit rotate",
            "ownserp audit rotate --archive-damaged",
        ],
    ),
    page(
        "audit clear-reservations",
        &[
            "ownserp audit clear-reservations",
            "ownserp audit clear-reservations --yes",
        ],
    ),
    page(
        "audit remove",
        &["ownserp audit remove", "ownserp audit remove --yes"],
    ),
    HelpPage {
        path: "token",
        examples: &["ownserp token create ci", "ownserp token list"],
        groups: &[("Commands", &["create", "list", "revoke", "remove"])],
        note: "Help for one command: ownserp token create -h",
    },
    page(
        "token create",
        &[
            "ownserp token create ci",
            "ownserp token create ci --expires-in-days 90",
        ],
    ),
    page(
        "token list",
        &["ownserp token list", "ownserp token list --json"],
    ),
    page(
        "token revoke",
        &["ownserp token revoke ci", "ownserp token revoke 1a2b3c4d"],
    ),
    page(
        "token remove",
        &["ownserp token remove ci", "ownserp token remove ci --yes"],
    ),
    page("update", &["ownserp update", "ownserp update --json"]),
    noted(
        "completions",
        &[
            "ownserp completions bash > ~/.local/share/bash-completion/completions/ownserp",
            "ownserp completions zsh > ~/.zfunc/_ownserp",
            "ownserp completions fish > ~/.config/fish/completions/ownserp.fish",
            "ownserp completions powershell >> $PROFILE",
            "ownserp completions elvish >> ~/.config/elvish/rc.elv",
        ],
        "zsh reads the folder only when it is on fpath before compinit runs.",
    ),
    page("man", &["ownserp man", "ownserp man audit verify"]),
    HelpPage {
        path: "skill",
        examples: &[
            "ownserp skill install",
            "ownserp skill install --to auto",
            "ownserp skill auto-install off",
        ],
        groups: &[("Commands", &["show", "install", "auto-install"])],
        note: "Help for one command: ownserp skill install -h",
    },
    page("skill show", &["ownserp skill show"]),
    page(
        "skill install",
        &[
            "ownserp skill install",
            "ownserp skill install --to auto --dry-run",
            "ownserp skill install --tool codex --force",
        ],
    ),
    HelpPage {
        path: "skill auto-install",
        examples: &[
            "ownserp skill auto-install status",
            "ownserp skill auto-install off",
        ],
        groups: &[("Commands", &["status", "on", "off"])],
        note: "",
    },
    page("skill auto-install on", &["ownserp skill auto-install on"]),
    page(
        "skill auto-install off",
        &["ownserp skill auto-install off"],
    ),
    page(
        "skill auto-install status",
        &[
            "ownserp skill auto-install status",
            "ownserp skill auto-install status --json",
        ],
    ),
    page(
        "sbom",
        &["ownserp sbom", "ownserp sbom --output ownserp.cdx.json"],
    ),
    page(
        "mcp-config",
        &[
            "ownserp mcp-config --client claude-code",
            "ownserp mcp-config --client codex --write",
            "ownserp mcp-config --client cursor --url https://search.example.com/mcp",
        ],
    ),
    HelpPage {
        path: "passage-model",
        examples: &[
            "ownserp passage-model status",
            "ownserp passage-model sync --dry-run",
        ],
        groups: &[("Commands", &["status", "sync"])],
        note: "Help for one command: ownserp passage-model sync -h",
    },
    page(
        "passage-model status",
        &[
            "ownserp passage-model status",
            "ownserp passage-model status --json",
        ],
    ),
    page(
        "passage-model sync",
        &[
            "ownserp passage-model sync --dry-run",
            "ownserp passage-model sync",
        ],
    ),
    noted(
        "search",
        &[
            "ownserp search \"tokio select\" --sites docs.rs",
            "ownserp search \"interest rates\" --tbs qdr:w --num 20",
        ],
        "REST: POST /v1/search\nMCP tool: search",
    ),
    noted(
        "news",
        &[
            "ownserp news \"interest rates\"",
            "ownserp news \"interest rates\" --tbs qdr:d --sort date",
        ],
        "REST: POST /v1/news\nMCP tool: news",
    ),
    noted(
        "images",
        &[
            "ownserp images \"golden gate bridge\"",
            "ownserp images \"golden gate bridge\" --num 30",
        ],
        "REST: POST /v1/images\nMCP tool: images",
    ),
    noted(
        "videos",
        &[
            "ownserp videos \"rust async tutorial\"",
            "ownserp videos \"rust async tutorial\" --published-after 2026-01-01",
        ],
        "REST: POST /v1/videos\nMCP tool: videos",
    ),
    noted(
        "shopping",
        &[
            "ownserp shopping \"noise cancelling headphones\"",
            "ownserp shopping \"noise cancelling headphones\" --gl gb",
        ],
        "REST: POST /v1/shopping\nMCP tool: shopping",
    ),
    noted(
        "scholar",
        &[
            "ownserp scholar \"transformer attention\"",
            "ownserp scholar \"transformer attention\" --published-after 2020-01-01",
        ],
        "REST: POST /v1/scholar\nMCP tool: scholar",
    ),
    noted(
        "patents",
        &[
            "ownserp patents \"solid state battery\"",
            "ownserp patents \"solid state battery\" --title-terms electrolyte",
        ],
        "REST: POST /v1/patents\nMCP tool: patents",
    ),
    noted(
        "places",
        &[
            "ownserp places \"coffee\" --location \"Dhaka, Bangladesh\"",
            "ownserp places \"bicycle repair\" --gl us",
        ],
        "REST: POST /v1/places\nMCP tool: places",
    ),
    noted(
        "maps",
        &[
            "ownserp maps coffee --ll @40.75,-73.98,14z",
            "ownserp maps pharmacy --ll @40.75,-73.98,16z",
        ],
        "REST: POST /v1/maps\nMCP tool: maps",
    ),
    noted(
        "reviews",
        &[
            "ownserp reviews --place-id ChIJN1t_tDeuEmsRUsoyG83frY4",
            "ownserp reviews --place-id ChIJN1t_tDeuEmsRUsoyG83frY4 --sort-by newest",
        ],
        "REST: POST /v1/reviews\nMCP tool: reviews",
    ),
    noted(
        "lens",
        &[
            "ownserp lens https://example.org/photo.jpg",
            "ownserp lens https://example.org/photo.jpg --gl us",
        ],
        "REST: POST /v1/lens\nMCP tool: lens",
    ),
    noted(
        "autocomplete",
        &[
            "ownserp autocomplete \"how to\"",
            "ownserp autocomplete \"how to\" --gl gb",
        ],
        "REST: POST /v1/autocomplete\nMCP tool: autocomplete",
    ),
    noted(
        "batch",
        &[
            "ownserp batch --kind search \"apple inc\" microsoft",
            "ownserp batch --kind news \"interest rates\" inflation",
        ],
        "It runs only when enable_batch = true stands in the profile.\n\
         REST: POST /v1/batch\n\
         MCP tool: batch",
    ),
    noted(
        "scrape",
        &[
            "ownserp scrape https://example.org/article",
            "ownserp scrape https://example.org/article --max-chars 20000",
        ],
        "REST: POST /v1/scrape\nMCP tool: scrape",
    ),
    noted(
        "research",
        &[
            "ownserp research \"what changed in HTTP/3\" --is-plan-only",
            "ownserp research \"what changed in HTTP/3\" --effort quick",
        ],
        "REST: POST /v1/research\nMCP tool: research",
    ),
    noted(
        "resolve",
        &["ownserp resolve \"https://www.google.com/goto?url=CAESabc\""],
        "REST: GET, POST /v1/resolve\nMCP tool: resolve",
    ),
    noted(
        "locations",
        &[
            "ownserp locations dhaka",
            "ownserp locations york --limit 5",
        ],
        "REST: GET, POST /v1/locations\nMCP tool: locations",
    ),
    noted(
        "usage",
        &["ownserp usage", "ownserp usage --live"],
        "REST: GET, POST /v1/usage\nMCP tool: usage",
    ),
    noted(
        "status",
        &["ownserp status", "ownserp status --json"],
        "REST: GET, POST /v1/status\nMCP tool: status",
    ),
];

const TOOL_LINES: &[(&str, &str)] = &[
    ("search", "Google web results (1 credit)"),
    ("news", "Google news results (1 credit)"),
    (
        "images",
        "Google image results (1 credit, 2 above 10 results)",
    ),
    ("videos", "Google video results (1 credit)"),
    (
        "shopping",
        "Google shopping listings with prices (2 credits)",
    ),
    ("scholar", "Papers from Google Scholar (1 credit)"),
    ("patents", "Patents from Google Patents (1 credit)"),
    ("places", "Businesses in a named area (1 credit)"),
    ("maps", "Places near a point on the map (3 credits)"),
    ("reviews", "Reviews of one place (1 credit)"),
    ("lens", "Pages that show an image (3 credits)"),
    (
        "autocomplete",
        "What Google suggests for a query (1 credit)",
    ),
    ("batch", "Up to 100 queries at once (each at its price)"),
    ("scrape", "The text of one page (2, 6, or 10 credits)"),
    (
        "research",
        "Search, read, and cite in one run (about 14 credits)",
    ),
    ("resolve", "Targets of Google redirect links (free)"),
    ("locations", "Location names for --location (free)"),
    ("usage", "Calls, credits, and the budget left (free)"),
    ("status", "Whether the Serper API is up (free)"),
];

/// What a tool does and what one call costs, on one line.
pub(crate) fn tool_line(name: &str) -> Option<&'static str> {
    TOOL_LINES
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, line)| *line)
}

const PLACE: &str = "Place";
const PLAN: &str = "Research plan";
const QUERY: &str = "Query";
const DATES: &str = "Dates and region";
const RESULTS: &str = "Results";

const HEADINGS: [&str; 7] = ["", PLACE, PLAN, QUERY, DATES, RESULTS, OUTPUT];

#[derive(Debug, Clone, Copy)]
pub(crate) struct ArgumentGuide {
    pub(crate) name: &'static str,
    pub(crate) value_name: &'static str,
    pub(crate) heading: &'static str,
    pub(crate) help: &'static str,
}

impl ArgumentGuide {
    pub(crate) fn rank(&self) -> usize {
        HEADINGS
            .iter()
            .position(|heading| *heading == self.heading)
            .unwrap_or(HEADINGS.len())
    }
}

const fn argument(
    name: &'static str,
    value_name: &'static str,
    heading: &'static str,
    help: &'static str,
) -> ArgumentGuide {
    ArgumentGuide {
        name,
        value_name,
        heading,
        help,
    }
}

const ARGUMENTS: &[ArgumentGuide] = &[
    argument("q", "QUERY", "", "Words to search for"),
    argument("question", "QUESTION", "", "Question to research"),
    argument("url", "URL", "", "Public http or https address"),
    argument("links", "LINK", "", "Google redirect links"),
    argument("queries", "QUERY", "", "Queries to run, 1 to 100"),
    argument("placeId", "ID", PLACE, "Place id from places or maps"),
    argument("cid", "ID", PLACE, "Google cid, in place of a place id"),
    argument("fid", "ID", PLACE, "Google fid, in place of a place id"),
    argument("topicId", "ID", PLACE, "Only the reviews on this topic"),
    argument("effort", "LEVEL", PLAN, "quick, standard, or deep"),
    argument("angles", "FAMILY", PLAN, "Search family to use; repeat it"),
    argument("maxPages", "N", PLAN, "Pages to read, 0 to 10"),
    argument("maxSources", "N", PLAN, "Sources to return, 1 to 30"),
    argument(
        "isPlanOnly",
        "BOOL",
        PLAN,
        "Show the plan and its price, free",
    ),
    argument("kind", "FAMILY", QUERY, "Search family of every query"),
    argument("exactPhrases", "PHRASE", QUERY, "Exact phrase; repeat it"),
    argument("anyWords", "WORD", QUERY, "One of these words; repeat it"),
    argument(
        "excludeWords",
        "WORD",
        QUERY,
        "Word to leave out; repeat it",
    ),
    argument("sites", "HOST", QUERY, "Search only this host; repeat it"),
    argument(
        "excludeSites",
        "HOST",
        QUERY,
        "Host to leave out; repeat it",
    ),
    argument("filetypes", "TYPE", QUERY, "File type, such as pdf"),
    argument("titleTerms", "WORD", QUERY, "Word in the title; repeat it"),
    argument("urlTerms", "WORD", QUERY, "Word in the address; repeat it"),
    argument("autocorrect", "BOOL", QUERY, "=false keeps your spelling"),
    argument("tbs", "WINDOW", DATES, "Time window, such as qdr:w or all"),
    argument("publishedAfter", "DATE", DATES, "Earliest date, YYYY-MM-DD"),
    argument("publishedBefore", "DATE", DATES, "Latest date, YYYY-MM-DD"),
    argument("gl", "COUNTRY", DATES, "Country code, such as us"),
    argument("hl", "LANGUAGE", DATES, "Language code, such as en"),
    argument("location", "NAME", DATES, "Name from ownserp locations"),
    argument("ll", "VIEW", DATES, "Map view, as @lat,lng,zoomz"),
    argument("num", "N", RESULTS, "Results to ask for, 1 to 100"),
    argument("limit", "N", RESULTS, "Names to return, 1 to 100"),
    argument("page", "N", RESULTS, "Result page, from 1"),
    argument("sort", "ORDER", RESULTS, "relevance or date"),
    argument("sortBy", "ORDER", RESULTS, "Order, such as newest"),
    argument("nextPageToken", "TOKEN", RESULTS, "Cursor of the next page"),
    argument("maxChars", "N", RESULTS, "Characters of text, 1 to 200000"),
    argument("offset", "N", RESULTS, "Character to start at"),
    argument(
        "includeMarkdown",
        "BOOL",
        RESULTS,
        "=false returns plain text",
    ),
    argument("includeImages", "BOOL", RESULTS, "Also list the images"),
    argument("includeLinks", "BOOL", RESULTS, "Also list the links"),
    argument("includeVideos", "BOOL", RESULTS, "Also list the videos"),
    argument("live", "BOOL", RESULTS, "Also ask for the balance"),
    argument("fields", "SET", OUTPUT, "minimal, standard, or full"),
    argument("resultText", "MODE", OUTPUT, "summary or full"),
    argument("resolveLinks", "BOOL", OUTPUT, "=false keeps Google links"),
    argument("runOnceKey", "KEY", OUTPUT, "A repeat of this key is free"),
];

/// How the help shows one tool argument.
pub(crate) fn argument_guide(name: &str) -> Option<&'static ArgumentGuide> {
    ARGUMENTS.iter().find(|known| known.name == name)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::cli::command;

    fn words_of(example: &str) -> Vec<String> {
        let mut words = vec![String::new()];
        let mut is_quoted = false;
        for character in example.chars() {
            match character {
                '"' => is_quoted = !is_quoted,
                ' ' if !is_quoted => words.push(String::new()),
                other => words.last_mut().expect("a word").push(other),
            }
        }
        words
    }

    #[test]
    fn every_command_has_examples_and_every_nested_command_stands_in_a_group() {
        fn walk(command: &clap::Command, path: &str) {
            let page = HELP_PAGES
                .iter()
                .find(|page| page.path == path)
                .unwrap_or_else(|| panic!("`{path}` has no help page"));
            assert!(!page.examples.is_empty(), "`{path}` has no example");
            let mut grouped: Vec<&str> = page
                .groups
                .iter()
                .flat_map(|(_, names)| names.iter().copied())
                .collect();
            let mut nested: Vec<&str> = command
                .get_subcommands()
                .map(clap::Command::get_name)
                .collect();
            grouped.sort_unstable();
            nested.sort_unstable();
            assert_eq!(grouped, nested, "the groups of `{path}`");
            for subcommand in command.get_subcommands() {
                let nested = format!("{path} {}", subcommand.get_name());
                walk(subcommand, nested.trim());
            }
        }
        walk(&command(Some(80)).expect("command"), "");
        let paths: BTreeSet<&str> = HELP_PAGES.iter().map(|page| page.path).collect();
        assert_eq!(paths.len(), HELP_PAGES.len(), "a page stands twice");
    }

    #[test]
    fn every_example_line_parses_through_the_command_tree() {
        for page in HELP_PAGES {
            for example in page.examples {
                let line = example.split(" >").next().unwrap_or_default();
                let parsed = command(None)
                    .expect("command")
                    .try_get_matches_from(words_of(line));
                assert!(parsed.is_ok(), "example does not parse: {example}");
            }
        }
    }

    #[test]
    fn every_tool_has_a_line_with_its_price_and_a_note_with_its_route() {
        for spec in ownserp_core::SPECS {
            let line = tool_line(spec.name).unwrap_or_else(|| panic!("{} has no line", spec.name));
            let price = match spec.estimated_credits() {
                Some(0) => "(free)".to_owned(),
                Some(credits) => format!("({credits}"),
                None => "(".to_owned(),
            };
            assert!(line.contains(&price), "{}: {line}", spec.name);
            let page = HELP_PAGES
                .iter()
                .find(|page| page.path == spec.name)
                .expect("a page");
            let route = format!(
                "REST: {} {}\nMCP tool: {}",
                spec.rest_methods().join(", "),
                spec.rest_path(),
                spec.name
            );
            assert!(page.note.ends_with(&route), "{}", page.note);
        }
        assert_eq!(TOOL_LINES.len(), ownserp_core::SPECS.len());
    }

    #[test]
    fn every_tool_argument_has_a_guide_and_no_guide_is_left_over() {
        let mut used = BTreeSet::new();
        for tool in ownserp_core::tool_catalog().expect("catalog") {
            let properties = tool
                .input_schema
                .get("properties")
                .and_then(ownserp_core::serde_json::Value::as_object)
                .cloned()
                .unwrap_or_default();
            for name in properties.keys() {
                let guide = argument_guide(name)
                    .unwrap_or_else(|| panic!("{} has no guide for {name}", tool.name));
                assert!(guide.rank() < HEADINGS.len(), "{name}");
                used.insert(guide.name);
            }
        }
        assert_eq!(used.len(), ARGUMENTS.len());
    }

    #[test]
    fn every_variable_in_the_help_belongs_to_an_option() {
        fn options(command: &clap::Command, found: &mut Vec<String>) {
            found.extend(
                command
                    .get_arguments()
                    .filter_map(|arg| arg.get_long().map(str::to_owned)),
            );
            for subcommand in command.get_subcommands() {
                options(subcommand, found);
            }
        }
        let mut found = Vec::new();
        options(&command(None).expect("command"), &mut found);
        for (long, variable) in VARIABLES {
            assert!(found.iter().any(|name| name == long), "{variable}");
        }
    }

    #[test]
    fn the_exit_codes_match_the_troubleshooting_page() {
        let page = include_str!("../../../docs/troubleshooting.md");
        for (code, _) in EXIT_STATUS {
            assert!(page.contains(&format!("`{code}`")), "{code}");
        }
        for code in [
            crate::exit::FAILURE,
            crate::exit::USAGE,
            crate::exit::AUTH,
            crate::exit::REFUSED,
            crate::exit::UPSTREAM,
            crate::exit::CANCELLED,
        ] {
            assert!(
                EXIT_STATUS.iter().any(|(known, _)| *known == code),
                "{code}"
            );
        }
    }
}
