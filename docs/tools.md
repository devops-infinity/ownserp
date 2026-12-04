# Tools

OwnSERP has 18 tools. Each one is defined once, in `SPECS` in `crates/ownserp-core/src/tools/specs.rs`, so MCP, REST, OpenAPI, and the command line list the same tools with the same arguments and the same bounds.

## One surface, three ways

### MCP

- `tools/list` returns every enabled tool with its title, description, input schema, output schema, and annotations.
- The description of each tool ends with its price, such as `Costs 1 credit.` or `Free.`.
- The annotations mark every tool `destructiveHint: false` and `openWorldHint: true`. The free tools (`locations`, `resolve`, `status`, and `usage`) are also `readOnlyHint: true` and `idempotentHint: true`. A paid tool is neither, because each call spends credits.
- `tools/call` returns the result as `structuredContent` and a one-line summary as text. A failed call returns `isError: true` with the error body in `structuredContent`.
- A call to a tool that does not exist, or to `batch` while it is off, is refused before it starts. The answer is a JSON-RPC invalid params error whose `data` holds the error body, with `ownserp.tool_not_found` or `ownserp.tool_disabled`.
- An MCP client may show the names with a prefix, such as `mcp__ownserp__search`.

### REST

- `POST /v1/<tool>` runs a tool. The body is one JSON object of arguments, up to 1 MiB. An empty body counts as `{}`.
- `status` and `usage` also answer `GET` and `HEAD`, with no arguments.
- `GET /v1/tools` lists each tool with its `restPath`, `restMethods`, schemas, and annotations.
- `GET /v1/openapi.json` returns an OpenAPI 3.1.1 document built from the enabled tools.
- A success answers `200` with the same object MCP puts in `structuredContent`.
- A failure answers an RFC 9457 `application/problem+json` body. `docs/troubleshooting.md` lists the status of each code.
- A wrong method answers `405` with an `Allow` header. An unknown route, including `/v1` and `/v1/`, answers `404` with `ownserp.tool_not_found`.

### Command line

Every tool is also a command, such as `ownserp search "rust async"`.

- Each argument becomes a flag in kebab case: `placeId` becomes `--place-id`, and `resultText` becomes `--result-text`. The help names each value after its flag, such as `--place-id <PLACE_ID>`. The one exception is the required text or list of a tool, named below, which has no flag.
- A tool argument whose flag would be `--args`, `--profile`, `--ledger-dir`, `--summary`, `--help`, `--version`, `--verbose`, `--quiet`, or `--log-level` stops the CLI from building its command tree, with an error that names the property. Rename the property in the tool's schema.
- A required `q`, `url`, `links`, or `queries` is given as a bare value, such as `ownserp lens https://example.org/a.png`; there is no `--q` or `--url`. `links` and `queries` repeat once per value.
- A boolean flag alone means `true`; `--resolve-links=false` sets `false`.
- `--args '<object>'` passes the whole argument object instead of flags. `--args -` reads it from standard input.
- `--profile` and `--ledger-dir` pick the profile and the ledger, as they do for `serve`.
- The result is printed as JSON on standard output, indented on a terminal. `--summary` prints only the one-line summary.
- A failure prints the error body on standard error and exits with the code `docs/troubleshooting.md` lists.
- Ctrl-C, SIGTERM, or SIGHUP cancels the call: `130` for Ctrl-C, `143` for SIGTERM, `129` for SIGHUP, each with `ownserp.cancelled`. A second signal gives the call 2 seconds, writes queued rows for up to 2 more, and exits with that signal's code. A call that ends within the first 2 seconds can exit with the first signal's code. When rows stay queued, it prints a warning line that says they may be lost and that the credits it still holds become an abandoned row after 10 minutes. Every tool command writes its queued ledger rows and its reservation record before it returns.
- `ownserp <tool> --help` shows every flag, and `ownserp man <tool>` prints its manual page.

## The catalog

The price is in Serper credits for one call. `cost.rs` holds the table.

- `search`: Google web results with the knowledge graph, answer box, people also ask, and related searches.
  - Price: 1 credit.
  - Arguments: `q` (required, 1 to 2048 characters), `gl`, `hl`, `num` (1 to 100, default 10; a count below 10 is raised to 10 because Serper charges the same for any count up to 10), `page` (from 1), `tbs`, `autocorrect`, `resolveLinks`, `location`, `ll`, `fields`, and `resultText`.
  - Batch: yes.
- `images`: image results with size, source, and thumbnail.
  - Price: 1 credit, or 2 when `num` is above 10.
  - Arguments: the same as `search`. `num` is sent only when you set it.
  - Batch: yes.
- `news`: news stories with source and date.
  - Price: 1 credit. Arguments: the same as `search`. Batch: yes.
- `places`: local businesses with address, rating, phone, and website.
  - Price: 1 credit. Arguments: the same as `search`; pass a `location` name from `locations`. Batch: yes.
- `maps`: places near a coordinate.
  - Price: 3 credits. Arguments: the same as `search`; pass `ll` as `@latitude,longitude,zoomz` with zoom 1 to 21, such as `@23.8103,90.4125,14z`. Batch: no.
- `videos`: video results with duration, channel, and date.
  - Price: 1 credit. Arguments: the same as `search`. Batch: yes.
- `shopping`: product listings with price, seller, and delivery text.
  - Price: 2 credits. Arguments: the same as `search`. Batch: yes.
- `scholar`: papers with publication info, year, and citation count.
  - Price: 1 credit. Arguments: the same as `search`. Batch: yes.
- `patents`: patent records with assignee, number, and dates.
  - Price: 1 credit. Arguments: the same as `search`. Batch: yes.
- `autocomplete`: query suggestions for a partial phrase.
  - Price: 1 credit. Arguments: `q`, `gl`, `hl`, `resolveLinks`, `fields`, and `resultText` only; any other argument is refused, `tbs` included, even `all`. Batch: no.
- `reviews`: reviews for one place.
  - Price: 1 credit.
  - Arguments: exactly one of `cid`, `fid`, or `placeId`, plus `gl`, `hl`, `nextPageToken`, `sortBy`, `topicId`, `num` (1 to 100), `fields`, and `resultText`.
  - Batch: no.
- `lens`: reverse image search for a public image.
  - Price: 3 credits. Arguments: `url` (a public `http` or `https` URL), `gl`, `hl`, `fields`, and `resultText`. Batch: no.
- `scrape`: the readable content of one public page as Markdown, and as text when it differs.
  - Price: 2, 6, or 10 credits by page difficulty. The answer reports the actual figure. The budget reserves 10 credits before the call.
  - Arguments: `url`, `includeMarkdown` (default `true`), `includeImages`, `includeLinks`, `includeVideos` (each default `false`), `fields`, and `resultText`.
  - The page text is capped at 200,000 characters. Batch: no.
- `locations`: canonical location names to pass as `location`.
  - Price: free. Arguments: `q` (required) and `limit` (1 to 100). It needs no API key. Batch: no.
- `resolve`: the real destination of `https://www.google.com/goto` links.
  - Price: free. Arguments: `links`, 1 to 100 links. Any link that is not an `https` Google `/goto` link with a query is refused.
  - Each attempt waits at least 90 seconds, because Google can take about 30 seconds right after a search. When links are not ready, the answer carries `retryAfter`; send the same links again after that many seconds.
  - Batch: no.
- `batch`: up to 100 queries to one search family in one call.
  - Price: the single price of each query, so 50 `search` queries cost 50 credits.
  - Arguments: `kind` (`search`, `images`, `news`, `places`, `videos`, `shopping`, `scholar`, or `patents`), `queries` (1 to 100 objects, each with `q`, `gl`, `hl`, `num`, `page`, `tbs`, `autocorrect`, `location`, and `ll`), `fields`, and `resultText`.
  - It is off until `enable_batch` is set. The ceiling and the budget check the total of all queries.
  - When Serper returns fewer entries than the queries sent, each missing query is listed after the returned entries with an `error`, and it may still have been billed.
  - When the answer is too large, every query stays and each keeps the same number of its top results. A query is left out only when one result each still does not fit, and entries with an `error` are kept ahead of answered ones.
- `status`: the health of the Serper API, from `api.serper.dev`.
  - Price: free. Arguments: none.
- `usage`: calls, credits, dollars, tokens served and saved, cache hits, and the budget left, read from the local ledger with no network call.
  - Price: free. Arguments: `live`, which also asks Serper for the account balance.

The common arguments:

- `gl` is a two-letter country code. It is `us` when a call does not set it.
- `hl` is a language code with an optional region, such as `fil` or `pt-br`. It is `en` when a call does not set it.
- Every tool that takes `gl` and `hl` sends US English by default, each query of a `batch` included. Results can still hold text in other languages. When a call names a `location` in another country, Serper takes the country from the location.
- `tbs` is `qdr:h`, `qdr:d`, `qdr:w`, `qdr:m`, `qdr:y`, or `all`.
- `location` is up to 256 characters.
- Every argument name is camelCase. An unknown name, or a snake_case name such as `place_id`, is refused with `ownserp.bad_request`.

## Result shape and `fields`

Every result is a JSON object with:

- `results`: the list of items. `scrape`, `batch`, `status`, and `usage` have none.
- `cost`: `credits` for this call, `usd` when the rate is known, `sessionCredits` and `sessionUsd` for the ledger chain so far, and `cacheHit` and `cachedAgeSecs` on a cache hit. Every result except `usage` carries it.
- `truncated`: `true` when the answer was clipped or long text was shortened. `status` and `usage` have no such field.
- `nextPageToken`: the cursor for the next page, when Serper sends one.

`search` adds `knowledgeGraph`, `answerBox`, `peopleAlsoAsk`, `relatedSearches`, and `searchParameters` when Serper sends them. `scrape` returns `markdown`, `text`, `title`, `credits`, and the lists it was asked for. `images` and `links` are lists of strings. Each `videos` entry is a string or an object, as Serper sends it. `batch` returns `entries`, each with its `query`, `results`, and `error`. `resolve` returns `results` with `link` and `resolved`, plus `retryAfter`. `usage` returns `calls`, `credits`, `usd`, `tokens`, `tokensSaved`, `cacheHits`, `perTool`, `budgetCredits`, `budgetRemaining`, `liveBalance`, `liveBalanceError`, and a `ledger` object with `healthy`, `queued`, `queuedOldestSecs`, `lost`, `lostCredits`, and `creditsStale`. `calls` leaves out the `abandoned` rows and the `rows_lost` marker rows, whose credits still count in `credits`, and `perTool` lists them under the tools `abandoned` and `ledger`. `creditsStale` is `true` when the totals are the last known snapshot or the other processes' claims could not be read.

`fields` sets how much each item carries:

- `minimal` keeps the title, the link, the rank, and the one field that matters most for the kind, such as the price or the date.
- `standard`, the default, adds the snippet capped at 300 characters, the date, and the search sections.
- `full` adds every other field Serper sends: on each item, in the search sections, and at the top level, such as `scrape` page `metadata` and `jsonld`. A `batch` entry is the exception: it holds its results and `searchInformation`, with no search sections. When an answer is too large, unmapped top-level sections are the first to go, before results or page text.

When Google rewrites a query, `searchInformation` says which query the results answer, in `showingResultsFor`. It comes back under `standard` and `full`, and on each `batch` entry.

An image result carries `link`, its source page, under every preset.

For `scrape`, a list the call asks for with `includeImages`, `includeLinks`, or `includeVideos` comes back under every preset. `minimal` drops `text` when the answer has Markdown, and keeps it when there is none.

A search summary line leaves out a page token longer than 512 characters; `nextPageToken` in the data still carries it.

`resultText` sets the text part of an MCP answer: `summary`, the default one line, or `full`, the whole JSON. The data is always in `structuredContent`.

An answer is capped at 256 KiB. A larger one is clipped and carries `truncated: true`. Lower `num`, narrow the query, or use `fields: minimal`.

Every string from Serper is untrusted data. The server strips control and format characters from it before a client sees it. A zero-width joiner or non-joiner stays after a letter of a script that uses it, such as an Indic or Arabic script, and a joiner or emoji style selector stays inside an emoji.

## Time window and link resolving

- `search`, `images`, and `videos` ask Google for the last year when a call sets no `tbs`. The operator changes that window with `default_freshness`. A call sets `tbs` for another window, or `all` for no window.
- When `auto_resolve_links` is on, the default, a search answer that holds `https://www.google.com/goto` links is resolved before it returns, so `link` holds the destination. The resolve step gets the smaller of the resolve timeout (90 seconds, or `request_timeout_secs` when that is larger) and the time left in the call deadline minus a 5 second margin. An answer that still holds a redirect link is not cached, and its summary line says that some links are still Google redirects and names the `resolve` tool. A call sends `resolveLinks: false` to skip the step.
- With the cache on (`cache_ttl_secs` above 0), a repeat of the same search-family call answers from the cache, costs 0 credits, and carries `cacheHit: true`. A call that sets `tbs` skips the cache. `reviews`, `lens`, `scrape`, and `batch` never use it.
- Identical `search`-family, `reviews`, and `lens` calls that run at the same time in one process share one upstream call.

## Budget rules

- Each paid call reserves its worst price before it is sent. `scrape` reserves 10 credits, although it usually costs 2. `batch` reserves the total of its queries.
- `per_call_credit_ceiling` refuses a call whose reservation is above it, with `ownserp.budget_refused`, before anything is sent. A `scrape` is checked at 10 credits, so a ceiling below 10 refuses every `scrape`.
- `session_budget_credits` counts every credit recorded in the current ledger chain: across restarts, and across every server and command that shares the ledger. A call that would pass it is refused with `ownserp.budget_refused`.
- Reservations in flight count across processes. Each process writes the credits it holds to `calls.reservations.jsonl` in the ledger folder, under the ledger lock, and a new reservation counts the chain total plus every claim of the other processes, live or expired. Two servers on one ledger cannot both pass the check. When the claim cannot be written after the credits are held, the reservation fails and gives its credits back.
- A refusal names its cause right after `budget refused: `: `per-call ceiling: `, `ledger chain spent: `, `held by this process: `, or `held by other processes: `. It then gives the credits `already spent or reserved in this ledger chain`, split into credits recorded or expired, credits held by calls in flight in this process, and credits held by other processes. For credits held by other processes it adds the seconds until the soonest of their claims expires, and waiting that long may free them. For a spent chain it names the credits in abandoned rows, in expired claims, and in `rows_lost` marker rows. The remedy says whether the caller can act or only the operator can. `docs/troubleshooting.md` lists each cause.
- A process rewrites its claim when its held credits change, and, while it holds any credits, renews the timestamp every 60 seconds, so a long call stays in the count. A claim not renewed for 600 seconds, or dated that far ahead of the clock, has expired. The next reservation or ledger write of a running process records its credits once as one `abandoned` row with status `error:ownserp.abandoned`, so a killed process cannot lower the count. The call that records it counts those credits once, not twice. Abandoned rows stay in the count until `ownserp audit rotate`.
- `usage` reports `budgetRemaining` after the recorded credits, the credits this process holds, and the live and expired claims of other processes. Its summary line adds the credits left in the budget, the credits other processes hold, the credits in expired claims of stopped processes, and the recorded credits that are abandoned rows, each when there are any. When the other processes' claims could not be read, the line says so, the budget left is this process's count alone, and `ledger.creditsStale` is `true`.
- `ownserp audit rotate` records the expired claims of stopped processes as `abandoned` rows in the chain it archives, then archives it, so the budget starts again at 0. It keeps the live claims in the reservation file, so calls still in flight count against the fresh chain.
- A call that Serper refuses before processing it is recorded at 0 credits: a redirect, a 400, 401, 403, 404, 422, or 429 status, a 500 or 503 status, a refusal for spent credits, or a connection that never opened. Any other status, such as a 408, a 502 or 504 from a gateway in front of Serper, or another 4xx or 5xx, is recorded at the estimate and counts against the budget, because the request may have been processed and billed. A timeout, a cancel, or another network failure is recorded at the estimate too, because Serper may already have billed it. A paid answer that could not be shaped is still recorded at its cost, with the error code as its status, before the error returns.
- With a budget set, a paid call is refused with `ownserp.ledger_fault` while the ledger cannot write, and paid calls resume once a write succeeds. When rows were lost, paid calls stay refused until one `error:ownserp.rows_lost` marker row that carries their credits is written; the retry writes it with no restart, and paid calls then resume.
- A refused call carries `nextCalls`, such as a free `usage` call and the same call with a smaller `num`.

`docs/operations.md` covers the ledger file and its commands.

## Prompts and the skill

The server offers three MCP prompts:

- `find_sources`, with the argument `topic`: search, then read the best result with `scrape`.
- `local_business_lookup`, with the arguments `what` and `where`: look up the location name, then search with `places`.
- `check_budget`, with no argument: report the spend and the budget left with `usage`.

The server also offers one MCP resource: `skill://ownserp/SKILL.md`, the agent skill. The server instructions tell a client to read it before the first call. It lists each tool's price, the budget rules, and the fix for the error codes a model can act on. `ownserp skill show` prints it, and `ownserp skill install` writes it into `~/.claude/skills/ownserp`.
