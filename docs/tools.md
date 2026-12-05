# Tools

OwnSERP has 19 tools. Each one is defined once, in `SPECS` in `crates/ownserp-core/src/tools/specs.rs`, so MCP, REST, OpenAPI, and the command line list the same tools with the same arguments and the same bounds.

## One surface, three ways

### MCP

- `tools/list` returns every enabled tool with its title, description, input schema, output schema, and annotations.
- The description of each tool ends with its price, such as `Costs 1 credit.` or `Free.`.
- The annotations mark every tool `destructiveHint: false` and `openWorldHint: true`. The free tools (`locations`, `resolve`, `status`, and `usage`) are also `readOnlyHint: true` and `idempotentHint: true`. A paid tool is neither, because each call spends credits.
- `tools/call` returns the result as `structuredContent` and a one-line summary as text. A failed call returns `isError: true` with the error body in `structuredContent`.
- A call to a tool that does not exist, or to a tool a setting keeps off (`batch` while `enable_batch` is off, or a tool left out of `allowed_tools`), is refused before it starts. The answer is a JSON-RPC invalid params error whose `data` holds the error body, with `ownserp.tool_not_found` or `ownserp.tool_disabled`.
- Over HTTP, a bearer token that `callers.json` limits to some tools sees only those tools in `tools/list`, and a call to another tool answers `isError: true` with `ownserp.caller_refused`. `docs/operations.md` covers the caller policy.
- An MCP client may show the names with a prefix, such as `mcp__ownserp__search`.
- The server instructions are built from `SPECS`: the version, one line per enabled tool with its title and whether it is free or paid, the tools that can run as a task, the cost and untrusted-data rules, the rule to name the URL of each fact, and a pointer to the skill.
- The server info carries a title, a description, a website, and an SVG icon.
- An unknown JSON-RPC method answers `-32601`. A known method with params of the wrong shape answers `-32602`.
- A `traceparent` in the request `_meta`, or else in the HTTP header, comes back in the `_meta` of the tool result, with the same trace id and a new span id.

### Tasks and progress

- A client that declares the MCP tasks extension gets a task back from a call to `batch`, `scrape`, `resolve`, or `research`, instead of the answer. The server instructions name the ones that are enabled.
- Poll `tasks/get` with the `taskId` no faster than `pollIntervalMs`, 2000. `tasks/cancel` asks the task to stop, and a cancelled paid call is recorded at its estimate.
- The server keeps a task for 1 hour after it ends, and forgets every task when it restarts. Only the caller that started a task can read or cancel it; any other id answers an invalid params error.
- A task is kept at least 1 hour after it ends, and longer when its tool's deadline is longer, so a long `research` run ends with its own `ownserp.deadline_exceeded` and never as an expired task.
- At most 64 tasks run at once on one server, and one caller may run 32 of them and keep 512, running or finished. A call over a cap answers `ownserp.busy`, is not sent, and costs nothing. Its `retryAfterSecs` is 2 for a running cap, and the seconds until the caller's soonest kept task expires for the kept cap.
- A caller over its call or credit window in `callers.json` is refused at once, and no task is created.
- A running task shows its progress in its status message, and a cancelled task's status message says the call may already have been billed, so check `usage` before you start it again.
- When the server stops, it cancels the calls still running, waits up to 3 seconds for them to write their ledger rows, and then flushes the ledger.
- A `batch` call that carries a `progressToken` gets one progress notification per finished query, with the count so far and the total, and `research` reports its plan, search, read, and assess steps.

### Prompts, completion, and the skill

- `prompts/list` and `prompts/get` serve the four prompts listed under Prompts and the skill, below.
- `completion/complete` completes the `family` argument of `find_sources` to the search tool names that start with the typed text, and the `effort` argument of `research_question`.
- `resources/list` and `resources/read` serve `skill://ownserp/SKILL.md`. An unknown resource URI answers `-32002`.
- The skills extension serves the same file: `skills/list` and `skills/get` return it with its name, description, and digest, and `resources/directory/read` on `skill://ownserp` lists it.

### Stdio

- Each line on standard input must be one JSON value. A line that is not JSON, or longer than 16 MiB, answers `-32700` with the parse error, and the session goes on. A leading byte order mark is dropped, and a blank line is skipped.

### REST

- `POST /v1/<tool>` runs a tool. The body is one JSON object of arguments, up to 1 MiB, sent with `Content-Type: application/json`. An empty body counts as `{}` and needs no content type.
- A body with another content type, or with none, answers `415`. So does a body with a `Content-Encoding` other than `identity`, and that answer carries `Accept-Encoding: identity`. Both bodies carry `ownserp.bad_request`.
- `status` and `usage` also answer `GET` and `HEAD`, with no arguments.
- `locations` and `resolve` also answer `GET` and `HEAD` with the arguments as query parameters, such as `GET /v1/locations?q=dhaka&limit=3` or `GET /v1/resolve?links=<link>&links=<link>`. A list argument repeats its name, a number must be a whole number, and a boolean must be `true` or `false`. Any other parameter given twice is refused.
- `GET /v1/tools` answers `{"data": [...], "meta": {"count": N}}`, where each entry holds the tool's `name`, `title`, `description`, `restPath`, `restMethods`, schemas, and annotations. `GET /v1/tools/<tool>` returns one entry, or `404` with `ownserp.tool_not_found`.
- `GET /v1/capabilities` returns the `name`, the price of each enabled tool, the limits (`sessionBudgetCredits`, `perCallCreditCeiling`, `rateLimitPerMinute`, and `maxBodyBytes`), the argument bounds, whether a bearer token is required, and every route with its methods.
- `GET /v1/skill` returns the skill as `text/markdown`.
- `GET /v1/openapi.json` returns an OpenAPI 3.1.1 document built from the enabled tools, with one example request body per tool.
- The tool list, one tool entry, the capabilities, and the OpenAPI document show only the tools the caller may call. A tool whose smallest hold passes the caller's `creditsPerDay` is left out too.
- An argument the tool refuses in a POST body answers `422` with an `errors` array of `detail` and `pointer`, such as `#/num`. A bad query parameter answers `400` with `errors` entries of `detail` and `parameter`.
- A success answers `200` with the same object MCP puts in `structuredContent`. The `Accept` header picks the form: `application/json`, the default, or `text/markdown` or `text/plain` for the one-line summary. An `Accept` header that allows none of the three answers `406` with `ownserp.bad_request`. Every tool answer carries `Vary: accept`.
- A failure answers an RFC 9457 `application/problem+json` body, whatever the `Accept` header asks. `docs/troubleshooting.md` lists the status of each code. Every retryable `429` and `503` carries `Retry-After` and `retryAfterSecs`.
- A wrong method answers `405` with an `Allow` header. An unknown route, including `/v1` and `/v1/`, answers `404` with `ownserp.tool_not_found`.

### Command line

Every tool is also a command, such as `ownserp search "rust async"`.

- Each argument becomes a flag in kebab case: `placeId` becomes `--place-id`, and `resultText` becomes `--result-text`. The help names each value after its flag, such as `--place-id <PLACE_ID>`. The one exception is the required text or list of a tool, named below, which has no flag.
- A tool argument whose flag would be `--args`, `--profile`, `--ledger-dir`, `--summary`, `--help`, `--version`, `--verbose`, `--quiet`, or `--log-level` stops the CLI from building its command tree, with an error that names the property. Rename the property in the tool's schema.
- A required `q`, `url`, `links`, `queries`, or `question` is given as a bare value, such as `ownserp lens https://example.org/a.png`; there is no `--q` or `--url`. `links` and `queries` repeat once per value.
- A boolean flag alone means `true`; `--resolve-links=false` sets `false`.
- `--args '<object>'` passes the whole argument object. `--args -` reads it from standard input, and `--args @FILE` reads it from a file, up to 1 MiB each. A flag or a bare value given beside `--args` replaces the same field.
- A command line the tool refuses, such as a bad flag value or a missing required value, prints an error body with `ownserp.bad_request` as JSON on standard error and exits 2.
- `ownserp tools` lists every enabled tool on one line each: its title, REST route, price, and arguments with their flags and value types. `ownserp tools --json` prints `tools`, each with `name`, `title`, `description`, `mcpTool`, `restPath`, `restMethods`, `credits`, `price`, `arguments`, and `inputSchema`.
- `--profile` and `--ledger-dir` pick the profile and the ledger, as they do for `serve`.
- The result is printed as JSON on standard output, indented on a terminal. `--summary` prints only the one-line summary.
- A failure prints the error body on standard error and exits with the code `docs/troubleshooting.md` lists.
- Ctrl-C, SIGTERM, or SIGHUP cancels the call: `130` for Ctrl-C, `143` for SIGTERM, `129` for SIGHUP, each with `ownserp.cancelled`. A second signal gives the call 2 seconds, writes queued rows for up to 2 more, and exits with that signal's code. A call that ends within the first 2 seconds can exit with the first signal's code. When rows stay queued, it prints a warning line that says they may be lost and that the credits it still holds become an abandoned row after 10 minutes. Every tool command writes its queued ledger rows and its reservation record before it returns.
- `ownserp <tool> --help` shows every flag and ends with the REST route and the MCP tool name. `ownserp man <tool>` prints its manual page.

## The catalog

The price is in Serper credits for one call. `cost.rs` holds the table.

- `search`: Google web results with the knowledge graph, answer box, people also ask, and related searches.
  - Price: 1 credit.
  - Arguments: `q` (required, 1 to 2048 characters), `gl`, `hl`, `num` (1 to 100, default 10; a count below 10 is raised to 10 because Serper charges the same for any count up to 10), `page` (from 1), `tbs`, `autocorrect`, `resolveLinks`, `location`, `ll`, the query-shaping arguments below, `fields`, and `resultText`.
  - Batch: yes.
- `images`: image results with size, source, and thumbnail.
  - Price: 1 credit, or 2 when `num` is above 10.
  - Arguments: the same as `search`. `num` is sent only when you set it.
  - Batch: yes.
- `news`: news stories with source and date.
  - Price: 1 credit. Arguments: the same as `search`. Batch: yes.
- `places`: local businesses with address, rating, phone, and website.
  - Price: 1 credit. Arguments: the same as `search` without the query-shaping arguments, which it refuses; pass a `location` name from `locations`. Batch: yes.
- `maps`: places near a coordinate.
  - Price: 3 credits. Arguments: the same as `search` without the query-shaping arguments, which it refuses; pass `ll` as `@latitude,longitude,zoomz` with zoom 1 to 21, such as `@23.8103,90.4125,14z`. Batch: no.
- `videos`: video results with duration, channel, and date.
  - Price: 1 credit. Arguments: the same as `search`. Batch: yes.
- `shopping`: product listings with price, seller, and delivery text.
  - Price: 2 credits. Arguments: the same as `search` without the query-shaping arguments, which it refuses. Batch: yes.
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
  - Arguments: `url`, `includeMarkdown` (default `true`), `includeImages`, `includeLinks`, `includeVideos` (each default `false`), `maxChars` (1 to 200000), `offset` (0 to 4194304), `fields`, and `resultText`.
  - The page text is capped at 200,000 characters, or at `maxChars`. When more text follows, the answer carries `nextOffset` and a `page_text_cut` note; send the same call with `offset` set to it to read on.
  - Each server process keeps every page it read for 600 seconds, up to 32 MiB. A call with `offset` for the same `url` and the same `include*` arguments within that time answers from memory, costs 0 credits, and carries `cacheHit: true`. A tool command is its own process, so a second command reads the page again.
  - The Markdown is tidied before it is cut: a leading front-matter block of meta tags, which Serper adds to some pages, is removed and read into `metadata`, a run of blank lines becomes one, a "Skip to" line and a link with no label go, each link is made absolute against the page `url` and loses tracking parameters such as `utm_source` and `fbclid`, a link to a `javascript:` or `data:` address keeps only its label, and an image goes unless `includeImages` is `true` or `fields` is `full`. Fenced code blocks stay as sent.
  - `images` and `links` hold `http` and `https` addresses only, each once, made absolute and without tracking parameters.
  - When the page text is under 1,000 characters and its JSON-LD holds a `Product`, `ItemList`, or `FAQPage`, that data is added at the end under `## From the page's data`, and the answer carries a `page_data_added` note.
  - Batch: no.
- `locations`: canonical location names to pass as `location`.
  - Price: free. Arguments: `q` (required) and `limit` (1 to 100). It needs no API key. Batch: no.
- `resolve`: the real destination of `https://www.google.com/goto` links.
  - Price: free. Arguments: `links`, 1 to 100 links. Any link that is not an `https` Google `/goto` link with a query is refused.
  - Each attempt waits at least 90 seconds, because Google can take about 30 seconds right after a search. When links are not ready, the answer carries `retryAfter`; send the same links again after that many seconds.
  - Batch: no.
- `research`: one question in a bounded run of searches and page reads, with numbered sources, matching passages, and a verdict.
  - Price: the sum of its sub-calls: 1 credit per search angle and 2, 6, or 10 credits per page read. Each page read reserves 10 credits. A `standard` run usually costs 14 credits and holds up to 62. `isPlanOnly` costs nothing.
  - Arguments: `question` (required, 1 to 2048 characters), `effort` (`quick`, `standard`, the default, or `deep`), `angles` (1 to 4 of `search`, `news`, `scholar`, `patents`, and `videos`), `maxPages` (0 to 10), `maxSources` (1 to 30, default 15), `gl`, `hl`, the query-shaping arguments below, `isPlanOnly`, `fields`, and `resultText`.
  - The effort sets the angles and the page reads: `quick` 1 angle and 3 reads, `standard` 2 and 6, `deep` 3 and 10. `maxPages` replaces the reads, and the reads never pass `maxSources`.
  - Without `angles`, the words of the question pick the lead angle: `patents` for words such as patent or prior art, `scholar` for paper, study, journal, or arxiv, `news` for news, latest, today, or announced, `videos` for tutorial, talk, or video, and `search` otherwise. Look-alike phrases such as white paper, video game, or good news do not count. A `routed` note names the word. The other angles follow in a fixed order.
  - Each angle asks for 20 results. The results are merged by URL, and the best pages are read through `scrape`, at most 2 per host and 40,000 characters each. Each read page keeps up to 3 passages of up to 400 characters. The passages that share words with the question are the candidates, and the local passage model ranks up to 16 of them per page and drops those it judges off topic. Without the model, the passages that share the most words with the question are kept, and the answer carries a `passages_by_words` note. `docs/operations.md` covers the passage model.
  - The run reads at most 2 pages per host, or up to `maxPages` from one host when `sites` is set, and has a deadline by effort: 45 seconds for `quick`, 90 for `standard`, and 150 for `deep`, within the call deadline. It reports its plan, search, read, and assess steps as progress.
  - Every search and page read is reserved, sent, and written to the ledger on its own, as a `search`, `news`, `scholar`, `patents`, `videos`, or `scrape` row. A budget refusal, or too little time left in the call deadline, stops the run with a `research_stopped` note and returns what it gathered. Each failed search or page read that may have been billed adds its estimate to `cost.credits`, the same credits its ledger row counts. When no search answered at all, the call fails with the first error that may have been billed, or else the first error, so a call that spent credits points to `usage` and never offers a free retry.
  - The call deadline is 4 times `request_timeout_secs`.
  - Batch: no.
- `batch`: up to 100 queries to one search family in one call.
  - Price: the single price of each query, so 50 `search` queries cost 50 credits.
  - Arguments: `kind` (`search`, `images`, `news`, `places`, `videos`, `shopping`, `scholar`, or `patents`), `queries` (1 to 100 objects, each with `q`, `gl`, `hl`, `num`, `page`, `tbs`, `autocorrect`, `location`, `ll`, and the query-shaping arguments below), `fields`, and `resultText`.
  - It is off until `enable_batch` is set. The ceiling and the budget check the total of all queries.
  - When Serper returns fewer entries than the queries sent, each missing query is listed after the returned entries with an `error`, and it may still have been billed.
  - When the answer is too large, every query stays and each keeps the same number of its top results. A query is left out only when one result each still does not fit, and entries with an `error` are kept ahead of answered ones.
- `status`: the health of the Serper API, from `api.serper.dev`.
  - Price: free. Arguments: none.
- `usage`: the version, calls, failed calls, credits, dollars, tokens served and saved, cache hits, and the budget left, read from the local ledger with no network call.
  - Price: free. Arguments: `live`, which also asks Serper for the account balance.

The common arguments:

- `gl` is a two-letter country code. It is `us` when a call does not set it.
- `hl` is a language code with an optional region, such as `fil` or `pt-br`. It is `en` when a call does not set it.
- Every tool that takes `gl` and `hl` sends US English by default, each query of a `batch` included. Results can still hold text in other languages. When a call names a `location` in another country, Serper takes the country from the location.
- `tbs` is `qdr:h`, `qdr:d`, `qdr:w`, `qdr:m`, `qdr:y`, or `all`.
- `location` is up to 256 characters.
- Every argument name is camelCase. An unknown name, or a snake_case name such as `place_id`, is refused with `ownserp.bad_request`.
- Each input schema carries examples for `q`, `location`, `ll`, and the dates, and the OpenAPI document carries one example body per tool.

The query-shaping arguments, on `search`, `news`, `images`, `videos`, `scholar`, `patents`, each `batch` query of those kinds, and `research`, add search operators to `q`, so a caller never writes the syntax. `places`, `maps`, and `shopping` do not list them, and they and a `batch` of `places` or `shopping` refuse them with `ownserp.bad_request` before any request is sent. Each list takes up to 32 items of up to 128 characters, and `q` with its operators stays within 2048 characters.

- `exactPhrases`: phrases every result must hold word for word, added as `"phrase"`.
- `anyWords`: words of which each result holds at least one, added as `(first OR second)`.
- `excludeWords`: words no result may hold, added as `-word`.
- `sites`: hosts to search within, such as `example.com`, added as `site:host`; several are joined with `OR`.
- `excludeSites`: hosts to leave out, added as `-site:host`.
- `filetypes`: `pdf`, `doc`, `docx`, `xls`, `xlsx`, `ppt`, `pptx`, `odt`, `ods`, `odp`, `rtf`, `txt`, `csv`, `xml`, `kml`, `kmz`, `ps`, `tex`, or `svg`, added as `filetype:pdf`; several are joined with `OR`.
- `titleTerms` and `urlTerms`: words the page title or URL must hold, added as `intitle:word` and `inurl:word`.
- `publishedAfter` and `publishedBefore`: dates as `YYYY-MM-DD`, added as `after:date` and `before:date`. Either one replaces the server's default time window. `publishedAfter` may not fall after `publishedBefore`. Results whose date falls outside them are dropped after the search, with a `date_filtered` note; undated results stay.
- `sort`: `relevance`, the default, keeps Google's order. `date` puts the newest dated results of the page first and the undated ones last. It takes the search tools that take query operators.

Every paid tool also takes `runOnceKey`: 8 to 128 letters, digits, or `. _ : -`. Over one MCP or REST server, a repeat of the same call with the same key within 24 hours returns the stored answer of the first call at 0 credits, with a `replayed` note, instead of paying again. A repeat while the first call runs answers `ownserp.run_once_in_flight` with `retryAfterSecs`, and the same key with other arguments answers `ownserp.run_once_key_reused`. A keyed call keeps running when the client disconnects, so its answer is stored for the repeat. A failed call frees its key. The server keeps up to 1024 keys and 64 MiB of stored answers, and forgets them when it restarts. A command-line call accepts the key and keeps nothing, because each command is a new process.

A term may not be empty or hold a quote mark or a control character. A host holds only letters, digits, `-`, and `.`.

## Result shape and `fields`

Every result is a JSON object with:

- `results`: the list of items. `scrape`, `batch`, `status`, and `usage` have none.
- `cost`: `credits` for this call, `usd` when the rate is known, `sessionCredits` and `sessionUsd` for the ledger chain so far, and `cacheHit` and `cachedAgeSecs` on a cache hit. Every result except `usage` carries it.
- `truncated`: `true` when the answer was clipped or long text was shortened. `status` and `usage` have no such field.
- `nextPageToken`: the cursor for the next page, when Serper sends one.
- `notes`: a list of `{code, message, nextStep}`, left out when empty. Each note says what happened and the call that follows from it, and the summary line ends with the same text. The codes are listed under Notes, below.

`search` adds `knowledgeGraph`, `answerBox`, `peopleAlsoAsk`, `relatedSearches`, and `searchParameters` when Serper sends them. `scrape` returns `markdown`, `text`, `title`, `credits`, and the lists it was asked for. `title` comes from the `title`, `og:title`, or `twitter:title` meta tag, else the title Serper sends, else the first level-1 heading. `images` and `links` are lists of strings. Under `standard` and `full`, `scrape` also returns:

- `outline`: the Markdown headings outside code blocks, each with `level`, `text`, `offset`, and `charCount`, up to 200. Send `offset` and `maxChars` set to an entry's `offset` and `charCount` to read that section alone. Only a read with no `offset`, or `offset` 0, carries it.
- `metadata`: the page facts from its meta tags (Serper's `metadata` map, then the front-matter block of the Markdown, with a `meta-` prefix dropped) and JSON-LD: `description`, `canonical`, `language`, `published`, `modified`, `authors`, `siteName`, `keywords`, `image`, `type`, and `robots`. Meta tags come first, then the JSON-LD article, then any page entity, then the rest; comments, reviews, people, and organizations are not read for a page fact. A date is given as the page writes it, preferring one that starts with an ISO day. `full` adds `tags`, every meta tag as sent.
- `structuredData`: the page's JSON-LD entities, flattened out of `@graph`, with `@id` references resolved, a person, organization, or brand inside another entity shown as its name, an image as its address, and a breadcrumb item as its name. `@context`, `@id`, `articleBody`, `isPartOf`, `mainEntityOfPage`, `potentialAction`, and `primaryImageOfPage` are left out, HTML is removed from the text, a string stops at 500 characters, a list at 50 items, nesting at 4 levels, and the whole at 32 entities or 64 KiB. Each `videos` entry is a string or an object, as Serper sends it. `batch` returns `entries`, each with its `query`, `results`, and `error`. `resolve` returns `results` with `link` and `resolved`, plus `retryAfter`. `scrape` adds `nextOffset` when more page text follows. `usage` returns `version`, `calls`, `errorCount` (the failed calls in the chain, leaving out `abandoned` and marker rows), `credits`, `usd`, `tokens`, `tokensSaved`, `cacheHits`, `perTool`, `budgetCredits`, `budgetRemaining`, `liveBalance`, `liveBalanceError`, and a `ledger` object with `healthy`, `queued`, `queuedOldestSecs`, `lost`, `lostCredits`, and `creditsStale`. `calls` leaves out the `abandoned` rows and the `rows_lost` marker rows, whose credits still count in `credits`, and `perTool` lists them under the tools `abandoned` and `ledger`. `creditsStale` is `true` when the totals are the last known snapshot or the other processes' claims could not be read.

`research` returns `question`, `isPlanOnly`, `plan`, `sources`, `coverage`, `assessment`, `nextCalls`, `cost`, `truncated`, and `notes`.

- `plan`: `effort`, `angles` (each with its `endpoint` and the `reason` it was picked), `resultsPerAngle`, `maxPages`, `maxSources`, `usualCredits`, and `reservedCredits`. With `isPlanOnly` the answer holds the plan and one next call that runs it.
- `sources`: numbered `S1`, `S2`, and on, each with `id`, `url`, `title`, `endpoint`, `date`, `publishedAt`, `dateSource`, `snippet`, `page` (`read`, `failed`, or `notRead`), `mirrorOf`, `passages`, and, under `fields: full`, `foundBy`, the angles that found it. `publishedAt` is an ISO day taken from the page's `metadata.published`, read from its meta tags or JSON-LD, or else from the search result's date, and `dateSource` says which (`page` or `search`). `mirrorOf` names an earlier source whose read text is the same; a mirror counts toward neither origins nor passages. `minimal` drops `date` and `snippet` and keeps one passage.
- `coverage`: `anglesPlanned`, `anglesAnswered`, `anglesFailed`, `resultsSeen`, `distinctSources`, `keptSources`, `filteredOut`, `hosts`, `independentOrigins` (registrable domains among the kept sources, so `docs.python.org` and `wiki.python.org` count once), `readOrigins` (registrable domains among the read pages, mirrors left out), `datedSources`, `newestDate`, `pagesRead`, `pagesFailed`, and `pagesWithPassages`.
- `assessment`: `verdict` and `reasons`. `empty` means no angle returned a result. `sufficient` means enough independent origins, at least 2 read pages with passages (or every page the run could read, when `maxPages` is below 2), a dated source when a date range was set, no failed angle, and no early stop. Enough origins is 3, or, when `sites` is set, the number of distinct origins among those sites, at most 3. When the run reads pages, read origins count against the smaller of that and `maxPages`; otherwise the origins seen in results count. Anything else is `thin`, and `reasons` names each gap.
- `nextCalls`: up to 3 typed calls, each a tool the caller may call: `usage` after a budget stop, the run at a wider effort, the run without its narrowing arguments, the angles the plan did not use, a lower effort or half the `maxPages` after a deadline stop, a `search` when no angle used it, or a `scrape` of the best unread source. After a budget stop, or when page reads are withheld from the caller, no `scrape` is offered. When `per_call_credit_ceiling` is below a read's 10 credits, the same run with `maxPages: 0` is offered instead.

`fields` sets how much each item carries:

- `minimal` keeps the title, the link, the rank, and the one field that matters most for the kind, such as the price or the date.
- `standard`, the default, adds the snippet capped at 300 characters, the date, and the search sections.
- `full` adds every other field Serper sends: on each item, in the search sections, and at the top level, such as the raw `jsonld` of a `scrape`. A `batch` entry is the exception: it holds its results and `searchInformation`, with no search sections. When an answer is too large, unmapped top-level sections and the `scrape` `outline`, `metadata`, and `structuredData` are the first to go, before results or page text.

When Google rewrites a query, `searchInformation` says which query the results answer, in `showingResultsFor`. It comes back under `standard` and `full`, and on each `batch` entry.

An image result carries `link`, its source page, under every preset.

For `scrape`, a list the call asks for with `includeImages`, `includeLinks`, or `includeVideos` comes back under every preset. `minimal` drops `text` when the answer has Markdown, and keeps it when there is none.

A search summary line leaves out a page token longer than 512 characters; `nextPageToken` in the data still carries it.

`resultText` sets the text part of an MCP answer: `summary`, the default one line, or `full`, the whole JSON. The data is always in `structuredContent`.

An answer is capped at 256 KiB. A larger one is clipped and carries `truncated: true` and an `answer_clipped` note. Lower `num`, narrow the query, or use `fields: minimal`.

## Notes

Every result may carry `notes`. The codes:

- `answer_clipped`: the answer was cut to fit the response size: results, `batch` queries, `research` sources, or page text. The next step names what to ask for less of.
- `fields_shortened`: long text or related lists were shortened under `minimal` or `standard`. Send `fields: full` to see them whole.
- `input_adjusted`: an argument was changed before the call, such as a `num` below 10 raised to 10, on one call or on some `batch` queries.
- `links_unresolved`: some links are still Google redirects. Pass them to `resolve`.
- `next_page`: the page holds at least 80 percent of the results asked for, so more may follow; Google often fills a slot with an answer box. The next step names the `page` to send and its price.
- `page_text_cut`: the `scrape` text stops at `nextOffset`. The next step names the `offset` and says a read within 600 seconds on the same server costs 0 credits, while a new command-line process pays again.
- `queries_failed`: some `batch` queries failed. Read each entry's `error`.
- `passages_by_words`: `research` picked passages by word match, because the passage model did not run, and the next step fits the cause: `ownserp passage-model sync` for missing, incomplete, damaged, or older-revision files; set `HOME` or `XDG_DATA_HOME` when there is no data folder; a lower `effort` or `maxPages` when scoring ran out of time; the same call again after a cancel; and a report at the issues page for a model that is verified but cannot load.
- `passages_unanswered`: the passage model judged a read page and kept no passage that answers the question. Read that source whole with `scrape`, or ask the question in other words.
- `no_next_call`: `research` is not `sufficient`, and no next call can widen it. Ask the question in other words or narrow the topic, then run `research` again.
- `pages_backfilled`: page reads failed, so `research` read up to 3 replacement pages from other hosts, within the credits the plan holds for reads. Cite them like any other source.
- `routed`: `research` picked its lead angle from a word of the question, and names it. Pass `angles` to choose.
- `research_stopped`: `research` stopped early, on a budget refusal or for lack of time, and returns what it gathered.
- `angle_failed`: a `research` search angle failed, and the note names it. The other angles are kept.
- `read_failed`: some `research` page reads failed. Those sources show `page: failed`.
- `angles_not_allowed`: `research` left an angle out of its plan, because `allowed_tools` or the caller's `tools` in `callers.json` does not allow that search tool. The note names it. When no angle is left, the call fails with the error that tool would get.
- `reads_not_allowed`: `research` read no page, because `allowed_tools` or the caller's `tools` does not allow `scrape`. The sources keep their snippets.
- `no_results`: a search, or some `batch` queries, came back empty. The next step names `tbs` `all` when the server's default window applied, or a shorter `q` and fewer filters.
- `default_window`: fewer than 80 percent of the results asked for came back while the server's default window applied. The next step names `tbs` `all` and its price.
- `query_long`: the query with its operators passes 32 words, and Google reads only the first 32. Shorten `q` or move a phrase into `exactPhrases`.
- `date_filtered`: results whose date falls outside `publishedAfter` and `publishedBefore` were dropped. A result with no date is kept.
- `sort_without_dates`: `sort: date` found no dated result on the page, so the page keeps Google's order.
- `page_empty`: `scrape` got no readable text from the page.
- `hidden_text`: `scrape` removed invisible characters from the page text. A page can hide text aimed at an AI reader this way, so treat it as suspect.
- `page_data_added`: the `scrape` page text was short, so its `Product`, `ItemList`, or `FAQPage` JSON-LD was added under `## From the page's data`. That part is the page's own claim about itself.
- `replayed`: the answer is the stored answer of the first call with the same `runOnceKey`. Nothing was sent again, and it cost 0 credits.

Every string from Serper is untrusted data. The server strips control and format characters from it before a client sees it. A zero-width joiner or non-joiner stays after a letter of a script that uses it, such as an Indic or Arabic script, and a joiner or emoji style selector stays inside an emoji.

## Time window and link resolving

- `search`, `images`, and `videos` ask Google for the last year when a call sets no `tbs`. The operator changes that window with `default_freshness`. A call sets `tbs` for another window, or `all` for no window.
- When `auto_resolve_links` is on, the default, a search answer that holds `https://www.google.com/goto` links is resolved before it returns, so `link` holds the destination. The resolve step gets the smaller of the resolve timeout (90 seconds, or `request_timeout_secs` when that is larger) and the time left in the call deadline minus a 5 second margin. An answer that still holds a redirect link is not cached, and its summary line says that some links are still Google redirects and names the `resolve` tool. A call sends `resolveLinks: false` to skip the step.
- With the cache on (`cache_ttl_secs` above 0), a repeat of the same search-family call answers from the cache, costs 0 credits, and carries `cacheHit: true`. A call that sets `tbs` skips the cache. `reviews`, `lens`, `scrape`, and `batch` never use it.
- Identical `search`-family, `reviews`, and `lens` calls that run at the same time in one process share one upstream call, even with the cache off. The second call costs 0 credits, and its summary line says it was shared with an identical call in flight.

## Budget rules

- Each paid call reserves its worst price before it is sent. `scrape` reserves 10 credits, although it usually costs 2. `batch` reserves the total of its queries.
- `per_call_credit_ceiling` refuses a call whose reservation is above it, with `ownserp.budget_refused`, before anything is sent. A `scrape` is checked at 10 credits, so a ceiling below 10 refuses every `scrape`.
- `session_budget_credits` counts every credit recorded in the current ledger chain: across restarts, and across every server and command that shares the ledger. A call that would pass it is refused with `ownserp.budget_refused`.
- Reservations in flight count across processes. Each process writes the credits it holds to `calls.reservations.jsonl` in the ledger folder, under the ledger lock, and a new reservation counts the chain total plus every claim of the other processes, live or expired. Two servers on one ledger cannot both pass the check. When the claim cannot be written after the credits are held, the reservation fails and gives its credits back.
- A refusal names its cause right after `budget refused: `: `per-call ceiling: `, `ledger chain spent: `, `above the whole budget: `, `held by this process: `, or `held by other processes: `, and the error body carries the same cause as `budgetCause`: `ceiling`, `spent`, `aboveBudget`, `heldHere`, or `heldElsewhere`. `heldHere` and `heldElsewhere` are retryable: `retryAfterSecs` is 5 for credits this process holds, and the seconds until the soonest claim of another process expires, at most 600. The other causes are not retryable. It then gives the credits `already spent or reserved in this ledger chain`, split into credits recorded or expired, credits held by calls in flight in this process, and credits held by other processes. For credits held by other processes it adds the seconds until the soonest of their claims expires, and waiting that long may free them. For a spent chain it names the credits in abandoned rows, in expired claims, and in `rows_lost` marker rows. The remedy says whether the caller can act or only the operator can. `docs/troubleshooting.md` lists each cause.
- A process rewrites its claim when its held credits change, and, while it holds any credits, renews the timestamp every 60 seconds, so a long call stays in the count. A claim not renewed for 600 seconds, or dated that far ahead of the clock, has expired. The next reservation or ledger write of a running process records its credits once as one `abandoned` row with status `error:ownserp.abandoned`, so a killed process cannot lower the count. The call that records it counts those credits once, not twice. Abandoned rows stay in the count until `ownserp audit rotate`.
- `usage` reports `budgetRemaining` after the recorded credits, the credits this process holds, and the live and expired claims of other processes. Its summary line adds the credits left in the budget, the credits other processes hold, the credits in expired claims of stopped processes, and the recorded credits that are abandoned rows, each when there are any. When the other processes' claims could not be read, the line says so, the budget left is this process's count alone, and `ledger.creditsStale` is `true`.
- `ownserp audit rotate` records the expired claims of stopped processes as `abandoned` rows in the chain it archives, then archives it, so the budget starts again at 0. It keeps the live claims in the reservation file, so calls still in flight count against the fresh chain.
- `research` reserves each sub-call on its own before it is sent: 1 credit for a search angle and 10 for a page read. `plan.reservedCredits` is the most the run holds. A refused sub-call stops the run and keeps what it gathered, and a refused `research` call offers `nextCalls` with `usage` and the same run with `maxPages: 0`.
- A call that Serper refuses before processing it is recorded at 0 credits: a redirect, a 400, 401, 403, 404, 422, or 429 status, a 500 or 503 status, a refusal for spent credits, or a connection that never opened. Any other status, such as a 408, a 502 or 504 from a gateway in front of Serper, or another 4xx or 5xx, is recorded at the estimate and counts against the budget, because the request may have been processed and billed. A timeout, a cancel, or another network failure is recorded at the estimate too, because Serper may already have billed it. A paid answer that could not be shaped is still recorded at its cost, with the error code as its status, before the error returns.
- With a budget set, a paid call is refused with `ownserp.ledger_fault` while the ledger cannot write, and paid calls resume once a write succeeds. When rows were lost, paid calls stay refused until one `error:ownserp.rows_lost` marker row that carries their credits is written; the retry writes it with no restart, and paid calls then resume.
- A refused call carries `nextCalls`, such as a free `usage` call and the same call with a smaller `num`.
- A failure Serper did not bill that may pass on a second try carries the same call in `nextCalls` with `afterSecs`: the seconds to wait before sending it, the same as the body's `retryAfterSecs` and the REST `Retry-After` header. That covers a `429`, `500`, or `503` from Serper (60 seconds for a rate limit, else 5), a connection that never opened, `ownserp.busy`, `ownserp.ledger_busy`, `ownserp.caller_rate_limited`, `ownserp.run_once_in_flight`, and a budget refusal for held credits. A failure that may have been billed carries a free `usage` call first instead.
- `nextCalls` names only tools the caller may call: a tool the server turned off, or one the caller's `tools` in `callers.json` leaves out, is dropped from the list. A retry of the tool that failed stays.
- A paid tool that `per_call_credit_ceiling` or `session_budget_credits` refuses on every call, such as `scrape` under a ceiling below 10, stays listed, and `ownserp doctor` warns about it.

`docs/operations.md` covers the ledger file and its commands.

## Prompts and the skill

The server offers four MCP prompts. `prompts/list` shows a caller only the prompts whose tools it may call:

- `find_sources`, with the argument `topic` and the optional `family`: search with that tool, `search` by default, then read the best result with `scrape`. `family` takes `search`, `images`, `news`, `places`, `maps`, `videos`, `shopping`, `scholar`, or `patents`, and `completion/complete` completes it.
- `local_business_lookup`, with the arguments `what` and `where`: look up the location name, then search with `places`.
- `research_question`, with the argument `question` and the optional `effort` (`quick`, `standard`, the default, or `deep`): plan the `research` run for free, run it, then answer from its sources. `completion/complete` completes `effort`.
- `check_budget`, with no argument: report the spend and the budget left with `usage`.

The server also offers one MCP resource: `skill://ownserp/SKILL.md`, the agent skill. The server instructions tell a client to read it before the first call. It lists each tool's price, the budget rules, how to read notes, and the fix for the error codes a model can act on. The skills extension and `GET /v1/skill` serve the same file. `ownserp skill show` prints it, and `ownserp skill install` writes it into a client's skills folder, `~/.claude/skills/ownserp` by default. `docs/configuration.md` covers the install and the switch that lets `serve` install it.
