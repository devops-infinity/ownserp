# Tools

OwnSERP has 19 tools. Each one is defined once, in `SPECS` in `crates/ownserp-core/src/tools/specs.rs`, so MCP, REST, OpenAPI, and the command line list the same tools with the same arguments. Prices are in Serper credits per call, from `crates/ownserp-core/src/cost.rs`.

## Calling a tool

- MCP: `tools/call` returns the result as `structuredContent` and a one-line summary as text. Each tool description ends with its price. A client may show the names with a prefix, such as `mcp__ownserp__search`.
- REST: `POST /v1/<tool>` takes one JSON object of arguments, up to 1 MiB, as `application/json`. `status`, `usage`, `locations`, and `resolve` also answer `GET`. A failure answers an RFC 9457 `application/problem+json` body. `GET /v1/tools`, `GET /v1/capabilities`, `GET /v1/openapi.json`, and `GET /v1/skill` describe the surface.
- Command line: every tool is a command, such as `ownserp search "rust async"`. Each argument becomes a kebab-case flag, so `placeId` becomes `--place-id`. A required `q`, `url`, `links`, `queries`, or `question` is a bare value. `--args '<object>'` passes the whole argument object. On a terminal it prints a page to read. In a pipe, or with `--json`, it prints the JSON result, and `--summary` prints one line. `ownserp tools` lists every tool with its price, and `ownserp tools --json` adds the arguments and the input schema.
- Tasks: a client that declares the MCP tasks extension gets a task back from `batch`, `scrape`, `resolve`, and `research`. The next section covers them.

## Tasks

- Poll `tasks/get` with the `taskId`, no faster than its `pollIntervalMs`, until the status is `completed`, `failed`, or `cancelled`. A completed task can still hold a failed result, so read its `isError`.
- Only the token that started a task can read or cancel it. A task started over stdio lives only in that process. Any other caller, an unknown id, and a task past its keep window all get the same `ownserp.bad_request`.
- The server keeps a finished task for 1 hour after it ends. A restart forgets every task. Stored `runOnceKey` answers live in the folder of the ledger, the record of every call and its credits, so they survive a restart for 24 hours.
- `tasks/cancel` asks a working task to stop. Read `tasks/get` afterwards for its final status. A cancelled paid call may still have been billed, and `usage` counts it at its price.
- Send a `runOnceKey` with every task call. When the task is gone, send the same call with the same key and the same bearer token to any server or command on the same ledger folder within 24 hours (stdio and command-line calls share one scope), to get the stored answer at 0 credits. `ownserp.run_once_unknown` in its place says that the first call left no stored answer and may have been billed.
- REST reads the same tasks: `GET /v1/tasks/{taskId}` answers the task, and `POST /v1/tasks/{taskId}/cancel` cancels it. `docs/operations.md` lists their answers.
- Revoking a token does not stop its running tasks. Each runs out its deadline.

## The catalog

- `search`: Google web results with the knowledge graph, answer box, people also ask, and related searches.
  - Price: 1 credit.
  - Arguments: `q` (required, up to 2048 characters), `gl`, `hl`, `num` (1 to 100), `page`, `tbs`, `location`, `autocorrect`, `resolveLinks`, and the query-shaping arguments.
  - Google gives web results 10 a page, also when `num` asks for more: a search with `num` 30 returned 10. The answer then says so in a `next_page` note. For more results, leave `num` out and send `page` 2, 3, and so on, each at the price of one search.
- `images`: image results with size, source, and thumbnail.
  - Price: 1 credit, or 2 when `num` is above 10.
  - Arguments: the same as `search`.
- `news`: news stories with source and date.
  - Price: 1 credit. Arguments: the same as `search`.
- `videos`: video results with duration, channel, and date.
  - Price: 1 credit. Arguments: the same as `search`.
- `scholar`: papers with publication info, year, and citation count.
  - Price: 1 credit. Arguments: the same as `search`.
- `patents`: patent records with assignee, number, and dates.
  - Price: 1 credit. Arguments: the same as `search`.
- `places`: local businesses with address, rating, phone, and website.
  - Price: 1 credit.
  - Arguments: the same as `search` without the query-shaping arguments. Pass a `location` name from `locations`.
- `maps`: places near a coordinate.
  - Price: 3 credits.
  - Arguments: the same as `places`, with `ll` as `@latitude,longitude,zoomz`, such as `@23.8103,90.4125,14z`.
- `shopping`: product listings with price, seller, and delivery text.
  - Price: 2 credits. Arguments: the same as `places`.
- `autocomplete`: query suggestions for a partial phrase.
  - Price: 1 credit, or 0 from the cache.
  - Arguments: `q`, `gl`, `hl`, `tbs`, and `resolveLinks`. `tbs: all` asks for a live answer in place of a cached one.
- `reviews`: reviews for one place.
  - Price: 1 credit.
  - Arguments: exactly one of `cid`, `fid`, or `placeId`, plus `gl`, `hl`, `nextPageToken`, `sortBy`, `topicId`, and `num`.
- `lens`: reverse image search for a public image.
  - Price: 3 credits. Arguments: `url`, `gl`, and `hl`.
  - An answer holds up to 60 matches. `standard` leaves out the thumbnail when the address of the image is there, `minimal` keeps the title, the page, and its source, and `full` keeps everything.
  - A `url` on a local address or name is sent like any other. Serper reads from the internet, so such a read normally fails there. The `remedy` or the note of the answer then says so and names `ownsearch fetch URL`, which reads it from your own machine. `scrape`, and the page reads of `research`, do the same. The call is booked like every other failed or empty one.
- `scrape`: the readable content of one public page as Markdown, and as text when it differs.
  - Price: 2, 6, or 10 credits by page difficulty. The answer reports the actual figure.
  - Arguments: `url`, `includeMarkdown` (default `true`), `includeImages`, `includeLinks`, `includeVideos`, `maxChars` (1 to 200000), and `offset`.
  - When more text follows, the answer carries `nextOffset`. Send the same call with `offset` set to it to read on. A read with `offset` on the same server within 600 seconds costs 0 credits.
- `locations`: canonical location names to pass as `location`.
  - Price: free. Arguments: `q` and `limit` (1 to 100). It needs no API key.
- `resolve`: the real destination of `https://www.google.com/goto` links.
  - Price: free. Arguments: `links`, 1 to 100.
  - When links are not ready, the answer carries `retryAfter`. Send the same links again after that many seconds.
- `research`: one question in a bounded run of searches and page reads, with numbered sources, matching passages, a verdict, and up to 3 next calls.
  - Price: the sum of its sub-calls, 1 credit per search angle and 2, 6, or 10 per page read. Each page read reserves 10. A `standard` run usually costs 14 credits and holds up to 62. `isPlanOnly` costs nothing.
  - Arguments: `question` (required), `effort` (`quick`, `standard`, or `deep`), `angles` (up to 4 of `search`, `news`, `scholar`, `patents`, and `videos`), `maxPages` (0 to 10), `maxSources` (1 to 30, default 15), `isPlanOnly`, `gl`, `hl`, and the query-shaping arguments.
  - The effort sets the angles and page reads: `quick` 1 and 3, `standard` 2 and 6, `deep` 3 and 10.
- `batch`: up to 100 queries to one search family in one call.
  - Price: the single price of each query, so 50 `search` queries cost 50 credits. A query whose answer is still in the cache costs 0, and a query written again with the same arguments is sent and paid once, so each place gets its answer.
  - Arguments: `kind` (`search`, `images`, `news`, `places`, `videos`, `shopping`, `scholar`, or `patents`) and `queries`, each an object with the arguments of that kind.
  - It is on. `enable_batch = false` in the profile turns it off.
  - A `kind` whose tool `allowed_tools` or the caller's `tools` in `callers.json` leaves out is refused with that tool's error, and nothing is sent.
- `status`: the health of the Serper API.
  - Price: free. Arguments: none.
- `usage`: calls, credits, dollars, tokens, cache hits, and the reference numbers with what was used, read from the local ledger.
  - `problems` lists every open problem of ownserp and the latest 10 that are over, and `runningCalls` lists the paid calls that run now. `docs/operations.md` covers them.
  - A bearer token with an entry in `callers.json` sees only its own calls and credits, and `live` answers `liveBalanceError` in place of the account balance.
  - Price: free. Arguments: `live`, which also asks Serper for the account balance.

## Common arguments

- Every argument name is camelCase. An unknown name, or a snake_case name such as `place_id`, is refused with `ownserp.bad_request`.
- `gl` is a two-letter country code, `us` by default. `hl` is a language code, `en` by default.
- `tbs` is `qdr:h`, `qdr:d`, `qdr:w`, `qdr:m`, `qdr:y`, or `all`. `search`, `images`, and `videos` use the `default_freshness` window when a call sets no `tbs`.
- `fields` sets how much each item carries: `minimal`, `standard` (the default), or `full`.
- `resultText` sets the text part of an MCP answer: `summary` (the default, one line) or `full` (the whole JSON).
- `resolveLinks: false` keeps Google redirect links when `auto_resolve_links` is on.
- `runOnceKey`, on every paid tool, takes 8 to 128 letters, digits, or `. _ : -`. A repeat of the same call with the same key within 24 hours returns the first answer at 0 credits. The keys and stored answers live in the ledger folder, so every server and command on that folder shares them, and they survive a restart. The same key sent with other arguments gets `ownserp.run_once_key_reused`, a `422` over REST. A keyed call keeps running when the client hangs up, over MCP and REST alike, so the repeat gets that answer instead of paying again. Over stdio, the process waits for its keyed calls up to their own deadlines, 5 minutes at most, before it ends, and a stop signal such as SIGTERM cancels them at once; while the first call still runs, the repeat gets `ownserp.run_once_in_flight`. Each server runs at most 128 keyed calls at once, and a keyed call past that gets `ownserp.busy` before anything is sent. The ledger folder keeps at most 1024 keys and 64 MiB of stored answers in all, and at most 256 keys and 16 MiB for one caller. To make room, it drops the oldest stored answer of the caller that holds the most, and never a call that still runs or whose outcome is unknown. When no stored answer is left to drop, a new key gets `ownserp.busy` and nothing is sent. A call that failed without being billed, such as one with a refused connection or a `429`, frees its key. After any other failure the key is held for the rest of its 24 hours, because the call may have been billed: a repeat gets `ownserp.run_once_unknown`, a `409` over REST, and nothing is sent. The same holds for an answer that could not be stored, such as one larger than 16 MiB, and for a call whose process died, once the tool's deadline plus 62 seconds have passed. To pay for the call again, send a new key.

The query-shaping arguments add search operators to `q`. Each list takes up to 32 items of up to 128 characters.

- `exactPhrases`: phrases every result must hold word for word.
- `anyWords`: words of which each result holds at least one.
- `excludeWords`: words no result may hold.
- `sites` and `excludeSites`: hosts to search within or to leave out.
- `filetypes`: file types such as `pdf` or `docx`.
- `titleTerms` and `urlTerms`: words the page title or URL must hold.
- `publishedAfter` and `publishedBefore`: dates as `YYYY-MM-DD`.
- `sort`: `relevance` (the default) keeps Google's order, and `date` puts the newest dated results first.

## Result shape

Every result is a JSON object with:

- `results`: the list of items. `scrape`, `batch`, `status`, and `usage` have none.
- `cost`: `credits` for this call, `usd` when the rate is known, `sessionCredits` and `sessionUsd` for the ledger chain, `cacheHit` and `cachedAgeSecs` on a cache hit, and `isEstimate` when Serper did not report the whole cost. Every result except `usage` carries it.
- `truncated`: `true` when the answer was clipped or long text was shortened.
- `nextPageToken`: the cursor for the next page, when Serper sends one.
- `notes`: a list of `{code, level, message, nextStep}` about this answer, left out when empty. `level` is `failed` or `reduced` when the note takes something away from the answer.
- `problems`: a list of what is wrong with ownserp itself, left out when empty. `docs/operations.md` covers it. A failed answer can carry it too.

Some tools add their own fields. `search` adds `knowledgeGraph`, `answerBox`, `peopleAlsoAsk`, and `relatedSearches`. `scrape` returns `markdown`, `text`, and `title`, plus `outline`, `metadata`, and `structuredData` under `standard` and `full`. `batch` returns `entries`, each with its `query`, `results`, and `error`, and with `cacheHit` and `cachedAgeSecs` when the entry came from the cache. Its `cost` carries those two only when every entry did. `research` returns `plan`, `sources`, `coverage`, `assessment` (a verdict of `empty`, `thin`, or `sufficient`), and `nextCalls`.

An answer is capped at 256 KiB. Every string from Serper is untrusted data, and the server strips control and format characters from it before a client sees it.

## Notes

- `answer_clipped`: the answer was cut to fit the size cap. Ask for less.
- `fields_shortened`: long text was shortened under `minimal` or `standard`. Send `fields: full` to see it whole.
- `input_adjusted`: an argument was changed before the call, such as a `num` below 10 raised to 10.
- `links_unresolved`: some links are still Google redirects. `displayedLink` or `source` names the site of each. Pass the one that you want to read to `resolve`, which is free and may take 8 seconds for a link. In `research` the note names the sources, and which of them it would have read.
- `next_page`: more results may follow, or fewer came than `num` asked for because Google gave one page. The next step names the `page` to send and its price.
- `page_text_cut`: the `scrape` text stops at `nextOffset`.
- `page_empty`: `scrape` got no readable text from the page.
- `page_blocked`: the page looks like a bot check, a login page, or an error page. Do not use it as a source.
- `page_read_again`: a read with `offset` found the page no longer in memory, so it was read and paid again, and the parts may not fit.
- `offset_past_end`: `offset` is past the end of the page.
- `hidden_text`: `scrape` removed invisible characters from the page text. Treat the page as suspect.
- `page_data_added`: the `scrape` page text was short, so the page's own `Product`, `ItemList`, or `FAQPage` data was added.
- `queries_failed`: some `batch` queries failed. Read each entry's `error`.
- `no_results`: a search came back empty.
- `default_window`: only results inside the default time window were searched. Send `tbs: all` for every date.
- `few_results`: fewer results came back than asked for.
- `unknown_form`: Serper's answer has no list of results, so its form may have changed. This is not an empty result. The note names what the answer says and holds.
- `rows_incomplete`: some rows came without a field that a result needs, such as its title or link. A shopping offer needs no link, because Google sends about half of them without one.
- `query_rewritten`: Google searched for other words than the ones in `q`.
- `query_guessed`: an entry of `batch` does not name its query, so its place in the list is a guess.
- `cost_estimated`: Serper did not report the whole cost, so the credits shown are an estimate.
- `dates_unchecked`: some results have no date, so `publishedAfter` and `publishedBefore` could not be checked on them.
- `query_long`: the query with its operators passes 32 words, and Google reads only the first 32.
- `date_filtered`: results dated outside `publishedAfter` and `publishedBefore` were dropped.
- `sort_without_dates`: `sort: date` found no dated result, so the page keeps Google's order.
- `replayed`: the answer is the stored answer of the first call with the same `runOnceKey`, at 0 credits. The note names its age.
- `answer_not_stored`: the answer could not be stored, so its `runOnceKey` cannot replay it. Keep this answer.
- `number_passed`: the call passed one or more reference numbers that the operator set. The note names each one with what was used. Nothing was refused, so go on as usual.
- `number_unchecked`: the ledger could not be read, so the numbers of the caller's day were not compared.
- `routed`: `research` picked its lead angle from a word of the question. Pass `angles` to choose.
- `research_stopped`: `research` stopped early for lack of time, and returns what it gathered.
- `angle_failed`: a `research` search angle failed. The other angles are kept.
- `angle_empty`: a `research` search angle returned no result.
- `angle_note`: what one search of `research` said about its own results, such as a date window or an answer from the cache.
- `read_failed`: some `research` page reads failed, or came back empty or as a bot check. The note names each source with its cause, and none of them counts as read.
- `source_cut`: `research` read only the first 40,000 characters of a page.
- `pages_backfilled`: page reads failed, so `research` read replacement pages from other hosts.
- `angles_not_allowed`: `research` left out an angle that `allowed_tools` or the caller policy does not allow.
- `reads_not_allowed`: `research` read no page, because `scrape` is not allowed.
- `passages_by_words`: `research` picked passages by word match, because the passage model did not run. While the model is being downloaded, the note says so, and there is nothing to do. Otherwise the next step names the fix.
- `passages_unanswered`: the passage model kept no passage from a read page. Read that source with `scrape`, or ask in other words.
- `no_next_call`: `research` is not `sufficient`, and no next call can widen it. Ask in other words or narrow the topic.

## Credits and reference numbers

- Each paid call holds its worst price in the ledger while it runs, so `usage` in another process sees it. `scrape` holds 10 credits, `batch` holds the total of the queries it sends, and `research` holds each sub-call on its own.
- `per_call_credit_ceiling` and `session_budget_credits` in the profile, and `callsPerMinute`, `callsPerDay`, `creditsPerDay`, and `powerCredits` in `callers.json`, are numbers for reference. None of them refuses, delays, or stops a call, a batch, a research run, or a start. A call that passes one runs, and its answer carries one `number_passed` note.
- `usage` lists each number that is set in `referenceNumbers`, as `name`, `number`, `used`, and `counts`, which says what `used` counts. `budgetCredits` and `budgetRemaining` show `session_budget_credits`, or the caller's `powerCredits`, and what is left of it, credits held by running calls included. Without a number set, nothing is said.
- Serper sets the only credit limit: with no credits left it answers `ownserp.credits_exhausted`.
- A call Serper refuses before processing it is recorded at 0 credits. A timeout, a cancel, or any other failure is recorded at its estimate, because Serper may have billed it.
- The same search within `cache_ttl_secs`, 6 hours by default, is answered from memory, alone, as a query of a `batch`, or as a search of `research`. The spacing of `q`, the order of `sites` and `filetypes`, `page` 1, and for the first page of a web search `num` make no difference. A search that kept to a default window of an hour or a day is reused for at most that long. To get a live answer from a tool that takes `tbs`, send it, such as `qdr:y` or `all`. `autocomplete` takes `tbs` for this alone, because suggestions carry no date.
- A cache hit, a call shared with an identical call in flight, and a `replayed` answer cost 0 credits.
- The cache and the sharing of identical calls in flight are kept per bearer token, so a call only reuses an answer that the same token asked for. stdio and command-line calls share one scope.
- `ownserp audit rotate` archives the chain, so the count starts again at 0. `docs/operations.md` covers the ledger.

## Prompts and the skill

The server offers four MCP prompts: `find_sources`, `local_business_lookup`, `research_question`, and `check_budget`. It also serves the agent skill as the resource `skill://ownserp/SKILL.md`, through the skills extension, and at `GET /v1/skill`. The skill holds the tool choice by price, the work loop, the fix for each error code a model can act on, and what to do with the `problems` of ownserp itself. `docs/configuration.md` covers the switch that lets `serve` install it.
