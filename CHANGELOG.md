# Changelog

All notable changes to this project are recorded here. The format follows [Keep a Changelog 2.0.0](https://keepachangelog.com/en/2.0.0/), and the project uses [semantic versioning](https://semver.org/).

The minimum supported Rust version is 1.94. Raising it is recorded in this file and ships in a minor release.

## [Unreleased]

## [10.0.1] - 2026-12-27

Nothing has to be done to upgrade. A keychain that cannot be reached now says why, and every dependency with a newer release is updated.

### Changed

- A pushed release tag publishes the GitHub release by itself once every build passed. The `release` environment has no required reviewer any more.
- Dependencies: `thiserror` 2.0.24, `psl` 2.1.284, `keyring-core` 1.1.1, and every other crate in `Cargo.lock` that had a newer release.

### Fixed

- When the OS keychain cannot be reached, the message names the reason, such as a missing session bus. It said only "No default store has been set". Each reason is told once.

## [10.0.0] - 2026-12-25

A client that closed the error output of `ownserp serve` set off thousands of crashes a second; that is fixed. Only a Rust program that uses `ownserp-core` has a step to upgrade, and `UPGRADING.md` gives it.

### Changed

- The gate, the installer, and the tag step clean old build data out of `target/` in each run.
- **Breaking for a program that uses `ownserp-core`:** `note_panic` takes the message of the panic as its third argument.
- The gate of the repository keeps passes per Bats file and per crate, so a change reruns only the steps that read it.
- An `internal.error` says what failed, not only where. Quoted values, addresses, long keys, and folder paths are left out. One place is written at most once a second, with the count of what happened in between.

### Fixed

- A client that closed the error output of a stdio server, by leaving or by closing the pipe, set off an endless chain of crashes: thousands of `internal.error` records in a few seconds, and exit code 101 or 1. A log line that cannot be written is now dropped, and a crash while a crash is recorded is not recorded.
- A failure to read stdin is logged before the input is treated as ended.
- The log line for work that was cut off is written after the problem list is unlocked, so a client that does not read stderr holds up no other process.

## [9.0.1] - 2026-12-24

Nothing has to be done to upgrade. A search that is written in another way is no longer paid twice, the date filters work with `fields: minimal`, and an answer with Google redirect links comes back sooner.

### Changed

- An answer waits at most 10 seconds for its Google redirect links, and only 3 seconds once Serper says that its quota for them is used up. It used to wait up to 20 seconds for them all. Serper gives a few addresses at once and then about one in 8 seconds, so a longer wait brought back one or two more links. Each link has a request of its own, so one that is held back keeps no other waiting, and the first results come first.
- `research` waits up to 20 seconds for the addresses of the pages that it is about to read, where it used to wait 10, and leaves at least half of its time for the pages.
- The note `links_unresolved` counts the links in the answer that are still redirects, and says to pass the one you want to read to `resolve`.
- `fields: minimal` keeps the `date` of a web result, the `publicationDate` of a patent, the `source` of a news story, and the words of a review. A paid `reviews` call used to come back with stars and dates alone.
- The npm token of a release comes from `NPM_TOKEN` in the shell. `scripts/setup.sh registries` and the publish steps say whether the variable is missing or npm refused it.

### Removed

- `scripts/tasks/npm-auth-setup.sh`, which wrote an npm token into npm's user settings.

### Fixed

- A search is no longer paid again because it was written in another way: with other spacing, with `sites` or `filetypes` in another order, with `page` 1, or with another `num` for the first page of a web search, which Google answers with the same 10 results. So a web search and a `research` run on the same words share one paid answer.
- `publishedAfter`, `publishedBefore`, and `sort: date` work with `fields: minimal`, and for papers and patents. They used to say that no result has a date and to filter nothing, because `minimal` had left the dates out, and because a paper has only a year and a patent a `publicationDate`.
- A call whose client leaves before the request is sent to Serper counts 0 credits and opens no `call.cut_off` problem. A crowd of clients that left a busy server at once used to count as if each call was billed.
- A shopping offer without a link no longer counts as an incomplete row. Google sends about half of the offers without one, and the note `rows_incomplete` told the reader to skip them, although the title, the price, and the seller are right.
- An older ownserp leaves the memory of the profile upkeep alone when a newer release wrote it in another shape. It used to take that file for a damaged one and to start it again.
- The fix that `file.was_shared` names no longer says that a profile holds tokens or keys.

## [9.0.0] - 2026-12-23

`UPGRADING.md` holds the step for the one breaking change, which is about `lens`. Nothing has to be done for the profile or a stored file.

The main changes: a search that is sent again is no longer paid again when some of its Google links were not resolved in time. A new version removes from the profile the keys that no longer exist and two old values of `cache_ttl_secs`, keeps every other line as you wrote it, and says what it removed. A full HTTP server lets a call wait for its turn.

### Changed

- **Breaking:** `lens` leaves out `thumbnailUrl` under `standard` when the match has its `imageUrl`, because it is a small copy of the same image. An answer of 60 matches is a quarter shorter. `fields: full` keeps it.
- Redirect links are resolved in up to 5 small requests side by side, and one that fails is told by the note `links_unresolved` and no longer as the problem `serper.failing`. In a trial with 15 links, one request took 15 to 23 seconds and brought back 4 to 10 of them, and one request for each link brought back all 15 within 5 seconds.
- When Google gives one page of about 10 results although `num` asked for more, the answer says "asked for 30, got 10" and names `page` 2 with its price. It used to advise a wider query. The description of `num` says that web results come 10 a page.
- A request that finds every slot of `serve --http` taken waits for its turn, as long as its call may take, in place of an answer `503` at once. Callers take turns. `/metrics` counts the waiting ones in `waitingRequests`. The server takes 512 connections at once in place of 256, so a probe still finds one.

### Added

- The profile keeps itself up to date. The first start of a new version, by a server or a command, removes the keys that no longer exist (`qps`, `http_qps`, `trusted_proxies`, `require_token`, and `rate_limit_per_minute`) and the values that only wrote down how a release before 6.0.0 worked (`cache_ttl_secs` with `0` or `900`, in a file older than that release). Every other line stays byte for byte, and no setting that opens or closes access is removed because it equals an old default. A line that is written again stays. The old file is kept beside the new one for 30 days, and one line says what was changed and why, as the problem `settings.updated`. `docs/configuration.md` holds the rules.
- `GET /v1/usage` takes `live`, as the tool does. Every `GET` route names the query parameters that it does not read in the header `X-Ownserp-Ignored-Parameters`. It used to ignore them in silence.
- `batch` resolves the Google redirect links of its answers, also of cached ones, for up to 20 seconds, and names the free `resolve` for what is left. It used to hand all of them out as they came.
- `research` asks the free resolver once more, for at most 10 seconds, for the links that it is about to read. A note names the sources that stay a redirect link and the ones among them that it would have read. The best source could go unread before.

### Fixed

- A repeat of a search costs 0 credits also when some of its Google redirect links were not resolved in time. It used to be paid again. The repeat sends only the open links to the free resolver again, so later repeats hold more real links. The answer of a `batch` serves a later single search in the same way.
- `research` offers `resolve` for the best source it did not read when that source is still a Google redirect link. It used to offer `scrape`, which Serper refuses for Google addresses.
- A `402` answer of Serper is `ownserp.credits_exhausted`, not billed, and opens the problem `serper.no_credits`. It used to be a failure that may have been billed.
- Settings that cannot be used are told as `settings.unusable` alone. The second problem, `ledger.unwritten`, said that calls go on, which is not so while the paid tools are closed.
- `ownserp.run_once_in_flight` no longer says that the first call still runs, because its process may have ended. It names the code that follows then.
- An answer that is not JSON is told without the doubled "upstream returned".
- `scripts/install.sh -- --check` no longer warns about a leftover process, which was a Homebrew usage report that ended by itself.
- A process that is killed between writing a call's row and updating its claim no longer counts that call twice. The row names the claim that it takes its credits from. The ledger keeps its format, and older releases read it as before.
- The agent skill says what `minimal` leaves out, that a shell call never uses the cache, and what to do with Google redirect links. The `sortBy` argument of `reviews` names `lowestRating`, which finds complaints.

## [8.0.0] - 2026-12-23

`UPGRADING.md` holds the steps for each breaking change. Nothing has to be done for a stored file.

The main change: ownserp says by itself when something fails, is lost, or is missing from an answer. No credit, call, or request number refuses a call any more, so a valid token can use all credits of the Serper account. An MCP client gets a running stdio server also when a setting is wrong, and an install no longer ends open sessions.

### Changed

- **Breaking:** the credit and call numbers refuse nothing any more. `session_budget_credits` and `per_call_credit_ceiling` in the profile, and `callsPerMinute`, `callsPerDay`, `creditsPerDay`, and `powerCredits` in `callers.json`, are optional numbers for reference. A call, a batch, a research run, or a start that passes one goes on, and the answer carries one `number_passed` note. A valid token can use all credits of the account: only the credits on the Serper account cap the spend. To keep a caller from the paid tools, leave them out of its `tools` in `callers.json`, and to stop a caller, revoke its token. `usage`, `ownserp doctor`, and `/metrics` show each number with what was used, in `referenceNumbers`. A number that cannot be used, such as a text, is left out and named. A caller's tool list, the tokens, and the lock after wrong tokens work as before.
- **Breaking:** `serve --http` limits no requests any more. `rate_limit_per_minute`, its default of 600 requests a minute for each caller, the `429` for a caller over it, and the `RateLimit-Limit` and `RateLimit-Remaining` headers are gone. A profile that still sets the key loads with one warning. A public server puts such a limit in its reverse proxy.
- **Breaking:** `/readyz` answers `ready, with open problems: ` and their codes in place of `ready` while a problem is open. The status stays `200`.
- **Breaking:** `GET /v1/capabilities` names `sessionBudgetCredits` and `perCallCreditCeiling` under `referenceNumbers` in place of `limits`. `callerPolicy` in `/metrics` holds `referenceNumbers` in place of `rateLimitedCalls`. `budgetCredits` in `usage` is this process's own number, no longer the lowest one of all processes on the ledger.
- **Breaking:** a token store that breaks while the server runs keeps its last good version in force, in place of refusing its tokens after 60 seconds. `ownserp.token_store_unreadable` means that the store could not be read since the start, and `/readyz` stays `200` while a static token works.
- **Breaking:** a broken `callers.json` no longer stops `serve --http`, and one broken entry no longer keeps the whole file out. The caller of a broken entry gets only the tools that the entry surely names and that its last good version allowed. A file that cannot be read at a start gives no caller a tool until it is fixed.
- **Breaking:** `ownserp serve` over stdio starts with a fault in its settings, its key, its ledger, or its command line, when an MCP client started it. It used to end with a line that no AI ever saw. `instructions` and every answer name the fault and the fix. While the list of allowed tools or the ledger folder is not known, also after a misspelled `--allowed-tools`, only `usage` and `status` work. A corrected profile counts within a second.
- **Breaking:** in `ownserp-core`, `serve_stdio` takes an optional `StartFault`, `Ledger::reserve` takes only the credits to hold, `OwnserpHandler::tools` returns an `Arc<Vec<Tool>>`, and `PassageModelDownload` has the state `Interrupted`.
- `scripts/install.sh` and `scripts/setup.sh machine` stop no running server, so an open session keeps its tools. The install names each server that still runs the old program and says how it loads the new one, and the server itself tells its client with the problem `program.replaced`.
- `scripts/install.sh` installs the released file for the machine, after a check of its signature and checksum, when Rust, a C compiler, `cargo-auditable`, or `jq` is missing. One line says what it found and what it will do. The old program comes back when the new one does not start. A first install without an API key ends with a warning and exit code 0, where it used to exit 1.
- Outgoing requests use the proxy of the machine when no direct connection can be made. Every request goes out directly first. When no connection was made, it is sent once through the proxy that `HTTPS_PROXY`, `HTTP_PROXY`, or `ALL_PROXY` names, SOCKS included, unless `NO_PROXY` covers the host. A request that may have reached Serper is never sent again. With a proxy set, the direct try ends after 3 seconds, and the process keeps to the proxy for 10 minutes before it tries a direct connection again.
- `batch` answers a query from the cache at 0 credits when a single search would, and keeps its fresh answers for later searches and batches. Such an entry carries `cacheHit` and `cachedAgeSecs`. A query that is written more than once with the same arguments is sent and paid once, and each place gets its answer.
- A running server reads its edited files again. The profile counts within a second for `allowed_tools`, `enable_batch`, the two credit numbers, `allowed_hosts`, `pack`, `usd_per_1k`, `default_freshness`, and `auto_resolve_links`; its other keys need a restart. `callers.json` counts within a second too. A token that was revoked or removed from the store or the token file stops on its next request. A broken file keeps its last good version in force.
- A ledger that cannot be read or written never stops a paid call of a running server. Its row waits in memory, and `/readyz` answers `503`.
- A page that shows a bot check, a login page, or nothing no longer counts as a read source of `research`.
- A ledger with rows of the first releases (2.0.0 and earlier) and a run-once store of 4.0.0 are converted when they are opened. Every row stays, and the old ledger is kept beside the new one.
- `ownserp serve` goes on with a passage model download that was cut off, and replaces the files of an older pinned revision.
- The agent skill teaches an agent to run ownserp by itself: what to decide alone, when to ask, how to read `problems`, and what to hand to a developer.
- Dependencies: `thiserror` 2.0.23, `psl` 2.1.283, and `uuid` 1.30.0.

### Removed

- **Breaking:** the error codes `ownserp.budget_refused` and `ownserp.caller_rate_limited`, the `budgetCause` field of an error, and `afterSecs` in the `nextCalls` of a `research` answer.
- **Breaking:** `notes` of `usage`, with its only note `ledger_moved_aside`. The problem `file.moved_aside` names a damaged file.
- **Breaking:** `limits.rateLimitPerMinute` in `/v1/capabilities` and `rateLimited` in `/metrics`.
- **Breaking:** from `ownserp-core`: `BudgetCause`, `Error::BudgetRefused`, `Error::CallerRateLimited`, `Error::budget`, `Error::budget_cause`, `tools_closed_by_limits`, and from `Settings` `rate_limit_per_minute`, `UNCAPPED_SPEND_WARNING`, `spending_is_capped`, and `per_call_ceiling_warning`.
- The warning of `serve --http` and `ownserp doctor` that spending is not capped.

### Added

- Problems of ownserp itself are told. The next answer of any tool carries them in `problems`, also an answer that failed, and its text ends with the same lines. Each has a stable `code`, a `level` (`data_lost`, `damaged`, `failed`, `reduced`, or `recovered`), what happened, what it means, who can fix it, and how, and some carry a typed `nextCall`. Each caller hears of a problem once and of its end once, and a new session hears of every open one in the MCP `instructions`. A stdio client also gets a `notifications/message` at once. They cover the ledger, the stored answers of a `runOnceKey`, paid calls that were cut off or finished after their client left, Serper and the API key, the settings and the access files, the connection, the passage model, a replaced program, a server that hangs, and bugs with their place in the code. `docs/operations.md` lists every code. They live in `work-states` in the ledger folder and survive a restart.
- `usage` lists every open problem and the latest 10 that are over in `problems`, and the paid calls that run now in `runningCalls`. `ownserp doctor` lists all problems, with `--json` in `recordedProblems`, and `/metrics` counts the open ones in `openProblems`.
- Answers say what is missing from them. A note that takes something away has a `level`, `failed` or `reduced`, and the text of a result says where the results are. New notes: `unknown_form` (Serper's answer cannot be read, which is not an empty result), `rows_incomplete`, `few_results`, `query_rewritten`, `query_guessed`, `dates_unchecked`, `page_blocked` (a bot check, a login page, or an error page), `page_read_again`, `offset_past_end`, `cost_estimated`, `answer_not_stored`, `number_unchecked`, and for `research` `angle_empty`, `angle_note`, and `source_cut`. `read_failed` names each source with its cause.
- `cost.isEstimate` marks credits that Serper did not report, and the text then says "estimated cost". A failed answer names in `creditsAtRisk` the most credits it can have cost.
- `autocomplete` takes `tbs`, as the other cached tools do: `all`, or a time window, asks for a live answer in place of a cached one.
- A stdio client gets `notifications/tools/list_changed` when an edit of the profile changed its tools, and a request that cannot be parsed is answered under its own id.
- `ownserp-core` exports `Problem`, `ProblemLevel`, `WhoCanFix`, `PROBLEM_CODES`, `recorded_problems`, `note_panic`, `note_skill_copy`, `StartFault`, `Settings::load_for_stdio`, `Settings::with_ignored_words`, `watch_program_file`, `program_file`, `reference_numbers_text`, `caller_policy_problems`, and `resume_passage_model_download`.

## [7.0.1] - 2026-12-23

### Changed

- `ownserp sbom` and the SBOM of each release are written in CycloneDX 1.7, in place of 1.6. The members are the same.
- The MCPB bundle declares manifest version 0.4, in place of 0.3. Its other members are the same.
- TLS 1.3 connections to Serper, GitHub, and Hugging Face send key shares for X25519MLKEM768 and P-384, in place of X25519MLKEM768 and X25519, which is the new default of `rustls` 0.23.49.
- `ownserp-core` names the `aws-lc-rs` provider in its own TLS configuration and no longer installs it as the default of the whole process, because `rustls` 0.23.49 deprecates that way.
- Dependencies: `rmcp` 3.17.0, `tokio` 1.55.0, `rustls` 0.23.49, `aws-lc-rs` 1.20.0, `tracing` 0.1.45, `tracing-subscriber` 0.3.24, `rustix` 1.1.7, `psl` 2.1.282, and every other crate in `Cargo.lock` that had a newer release.
- The container image is built on the current Debian trixie-slim and Rust 1.100.1 images, with the Debian fixes since October.

## [7.0.0] - 2026-12-22

`UPGRADING.md` holds the steps for each breaking change. These notes cover everything since 5.0.0, the last published release.

### Added

- A note `ledger_moved_aside` in `usage`, for 24 hours after a damaged ledger was moved aside.
- `afterSecs` on a next call of `research`, when a caller limit or a busy ledger stopped the run.
- The error body carries `causes` for a file, stream, or keychain failure too, with every path cut to its last part.
- The OpenAPI document names every status a route can answer, `202` and `405` to `415` on `/mcp` included, and describes `budgetCause` and `causes`.
- `ownserp skill install --json` carries `realFile`, and each skill copy in `ownserp doctor --json` carries `realFile`.
- The container image carries the dependency list that `cargo audit bin` reads, and its `ownserp --version` names the commit and the build date.
- `ownserp-core` exports `damaged_ledgers`, `args_key_damage`, `ReservationState::Repairable`, `Settings::skipped_entries`, `TokenStore::skipped`, `is_local_host`, `linked_skill_file`, `skill_record_folders`, `Settings::profile_warning`, `PassageModelDownload`, `passage_model_download`, `passage_model_download_is_unfinished`, and `ShutdownSignals`.

### Changed

- **Breaking:** a bad bearer token entry, `allowed_hosts` entry, or `allowed_tools` name no longer stops a command. It is skipped, lets nobody in, and is named in the log and in `ownserp doctor`, and the good entries work. The first of two equal entries counts, and a static token wins over a store token of the same name. `serve --http` still refuses to start without one usable token, and a list with no good host or tool left is still an error.
- **Breaking:** `serve --http` starts on every bind without `session_budget_credits`. The warning that spending is not capped stays.
- **Breaking:** an entry in `callers.json` whose name no token has stops no start. It changes nothing until a token gets that name, and one warning names it.
- **Breaking:** `ownserp skill install` always writes, and its `--force` flag is gone. A copy that you edited is replaced too, and its text is not kept. `--to auto` writes the same way for every client it finds. The `--json` outcomes `keptEdited` and `left` and the copy state `link` are gone.
- **Breaking:** the skill install at the start of `ownserp serve` replaces a copy that was changed by hand too, and its text is not kept. An older build still leaves the copy of a newer build alone at startup, also when that copy was edited.
- **Breaking:** the skill install follows a symbolic link at the file, the skill folder, the skills folder, or the client folder. The link stays, the write goes to the place it points to, and the output names the real path. With `--scope project`, a `SKILL.md` or a build record that is a link to a file outside the project becomes a regular file, and the file outside stays as it is.
- **Breaking:** `scrape` and `lens` take a URL on a local address or name in place of refusing it, and the page reads of `research` try one. Serper reads from the internet, so when the read fails, or comes back empty, the answer says so and names `ownsearch fetch URL` as the next call. A failed call is booked like any other: at 0 credits when Serper refused it, and at its estimate when Serper may have billed it.
- **Breaking:** in `ownserp-core`, `SkillCopy::Link` and `stop_signal` are gone, `ShutdownSignals` takes the place of the latter, `inspect_skill_copy` follows links, and `is_edited` is true for every text that no build record vouches for.
- A token file, token store, `callers.json`, or `args.key` that other users can read or write, and a profile that they can write, gets mode 600 when this user owns it, in place of a refusal. The ledger folder and the folder of the token store lose the write permission of others. A machine with umask 002, as Ubuntu sets it, needs no `chmod`.
- A running server reads the API key again from the OS keychain when it has none or Serper answers `401` or `403`, and sends the call once more. `ownserp config set-api-key` needs no restart. `SERPER_API_KEY` still wins.
- An error that may have been billed says that the call is already counted at its price and that Serper does not say whether it billed it, in place of naming `usage` as the way to find out. After a deadline, the next calls offer a smaller request.
- Error remedies lead with a step the caller can take, then name the operator's step.
- `ownserp audit verify` exits `0` with a warning for a damaged reservation file, because the next paid call repairs it. It still exits `1` for a chain that does not verify.
- A `replayed` note names the age of the stored answer.
- An expired claim is recorded as an abandoned row only after a server has seen it unrenewed for 120 seconds of its own running time, and the row carries the time of the claim.
- The HTTP server accepts every local address and local name as `Host` on `/mcp`, `/v1`, and `/metrics` with nothing to set, on every bind. A public host name still needs `OWNSERP_ALLOWED_HOSTS` or `allowed_hosts`, and a list that is set stays exact.
- The HTTP server accepts an `Origin` header that names a local address or a local name. Any other origin is refused as before.
- `ownserp mcp-config --url` and `scripts/smoke.sh` take plain `http://` for every local address and local name, such as `http://nas.lan:8777` or `http://nas:8777`, by the same rule as `Host`. A public host still needs `https://`.
- A profile with a `version` other than 1 loads. Its known keys are used, and the unknown ones are named in one warning.
- `batch` is on by default. `enable_batch = false` or `--no-batch` turns it off. Its description names the price of a run.
- The memory cache is on by default and keeps an answer for 6 hours (`cache_ttl_secs = 21600`). A repeated search within that time costs 0 credits, and its `cost` says so. A call with `tbs` is always live, and `cache_ttl_secs = 0` turns the cache off.
- The first `research` call that reads pages downloads the passage model in the background, and picks passages by word match until it is there. A failed download fails no call. `ownserp passage-model status` and `ownserp doctor` name a running and a failed download, and their JSON carries `download`.
- No outgoing request names ownserp or its version. The user agent is `Mozilla/5.0`.
- The download of the passage model may take any time and ends after 60 seconds of silence. Before, it ended after 15 minutes for one file, so a slow line never finished it.
- `scripts/setup.sh machine` gives that download no time limit of its own.

### Fixed

- One damaged line in `calls.jsonl`, or a first row that was cut short, stopped every start and every tool command. The file is now moved aside, and a new chain carries the credits of every row that can still be read, on a running server too.
- `ownserp audit rotate --archive-damaged` forgot each caller's last 24 hours, and a plain rotate forgot the credits of a call whose process was killed.
- A process that was killed during a call locked a caller with `callsPerDay` or `creditsPerDay` out without end.
- A damaged `args.key` stopped every start, and a damaged line in the reservation file refused paid calls. Both files are moved aside, and every good claim is kept.
- A sleep or a clock jump counted the credits of a live call twice.
- A damaged run-once store refused every keyed call. It is moved aside, every key that can be read is kept, a lost answer file gives `ownserp.run_once_unknown`, and a store that cannot be used offers the same call without its key.
- A caller with spent day credits could not call a free tool or read `usage`.
- `research` reported a used-up day limit or a busy ledger as failed pages and tried other pages. It stops, names the wait, and keeps what it has.
- `research` left the credits of an answer that could not be shaped out of its cost, and `ownserp eval` counted 0 credits for a failed call that the ledger counted.
- With the memory cache on, a search over the last hour could be answered from an older cached answer, and an empty answer was kept.
- Two `scrape` calls with `offset` could both pay for one page.
- A call that was cancelled while it waited for an identical one was marked as maybe billed and held its `runOnceKey`.
- A rotation at the wrong moment was reported as a damaged ledger, and a rotation failed on a file system without hard links.
- `ownserp audit remove` left `calls.carry.tmp` behind and deleted a `run-once.lock` that a server held.
- `usage` called a caller's figures that could not be read a snapshot.
- The text for a locked address said that a correct static token is refused. It is accepted.
- A second Ctrl-C, SIGTERM, or SIGHUP did nothing on a stdio server and during `ownserp eval`. It ends the wait and writes the ledger.
- `scripts/smoke.sh` asked for a route that no server has, so it failed against every one.
- `scripts/setup.sh machine` stopped `ownserp serve` processes of other installs. It stops only those that run the binary it replaced.
- A panic wrote plain text between the lines of `OWNSERP_LOG_FORMAT=json`. It is one JSON line now.
- The passage model was written and hashed on the threads that serve requests.

## [6.0.0] - 2026-12-22

6.0.0 was tagged and never published, and the release after it carries its changes.

## [5.0.0] - 2026-12-22

`UPGRADING.md` holds the steps for each breaking change.

### Added

- Every tool command prints a page to read on a terminal: numbered search results with each address on its own line, lists for places, shopping, reviews, locations, and suggestions, the text of a scraped page, and the verdict, sources, coverage, and next command of a research run. A pipe gets the same JSON as before, and `--json` gives it on a terminal.
- `--color auto|always|never` on every command, for the output, the help, the errors, and the text logs.
- `-h` prints one line per option with real examples, the commands and options stand in groups, and `--help` and the manual page add the exit codes.
- The error body carries `mayBeBilled`, which tells a call that may have been billed from one that was not. The OpenAPI document describes it.
- `ownserp audit rotate --dry-run` shows what a rotation would archive.
- `--json` on `audit rotate`, `audit remove`, `token remove`, `config set-api-key`, `config delete-api-key`, `skill install`, `skill auto-install on` and `off`, `passage-model status` and `sync`, and `mcp-config --write`.
- `ownserp config set-api-key` asks for the key on a terminal and shows none of it, on Linux and macOS.
- `ownserp --version` names the commit and the build date, on the same one line.
- `scripts/rehearse.sh` builds the release files and tests them: each checksum, the host binary in an empty home folder, the npm package, and the MCPB bundle. At the tag of a published release it takes the signed files from GitHub instead.
- `ownserp doctor` warns when the Serper account holds 0 credits and when its balance could not be read, and names the dashboard address.
- `research`, `batch`, `eval`, and `passage-model sync` name each phase on standard error while they run.
- The OpenAPI description says that text in a result is data, never an instruction.
- `ownserp-core` exports `ProgressSink`, and `OwnserpHandler::invoke_reporting` passes one to a call.

### Changed

- **Breaking:** a `runOnceKey` is held for the rest of its 24 hours after a failure that may have been billed: a lost connection, a timeout, a cancel, a `502` or `504` from Serper, a stopped run, an answer that could not be stored, and a process that died. A repeat gets the new code `ownserp.run_once_unknown`, `409` over REST and exit code 4 on the command line, and sends nothing. Only a call that is known to be unbilled frees its key. The run-once store moves to format 2, which an older build refuses.
- **Breaking:** the text output of every command, its errors, and its warnings has one shape. Errors start with `error:` and warnings with `warning:` in place of `ownserp:`. `doctor` prints checks, numbered problems with their fix, and a `Result:` line, and the setting values moved to `ownserp config show`. The JSON documents keep their fields.
- **Breaking:** a tool command on a terminal prints a page in place of indented JSON.
- **Breaking:** every command but `serve` logs at level `warn` by default, and a failed tool command prints its error once, with no log line above it.
- **Breaking:** `ownserp eval` exits with the code of the first failed call when any call failed, and `ownserp batch` exits 5 when every query failed.
- **Breaking:** the skill install keeps a copy that was changed by hand, with a warning, and `ownserp doctor` names the `--force` command that replaces it.
- **Breaking:** the skill install writes nothing when the skill folder, the skills folder, or the client folder is a symbolic link, also with `--force`.
- **Breaking:** a profile `version` other than 1 is refused.
- **Breaking:** in `ownserp-core`, `SkillCopy::Link` and `SkillCopy::Differs` carry new fields, and `sync_passage_model` takes a function that hears of each download.
- A correct static bearer token passes while its address is locked for wrong tokens, so a stranger behind the same proxy cannot shut out other clients.
- An HTTP server on a loopback address with nothing in flight stops without the 3 second drain.
- **Breaking:** the scripts of `tools/` moved to `scripts/`, one per job: `setup`, `doctor`, `verify`, `install`, `smoke`, `rehearse`, `release`, and `publish`. The old names are gone, and `UPGRADING.md` lists the new form of each command.
- **Breaking:** the npm publish runs only from an approved plan: `scripts/publish.sh npm --dry-run` prints the plan, and `--approve ID` runs it once. It sends only the archive that `scripts/rehearse.sh` recorded.
- **Breaking:** the release build no longer runs the gate or installs the host binary. It needs a strict pass from `scripts/verify.sh --strict`, and `scripts/install.sh archive` installs the binary. `scripts/release.sh tag` needs that pass too.
- The agent skill is under 5,000 characters. It holds the tool choice by price, the call shapes for MCP, REST, and the shell, the work loop, and the recovery steps, and it leaves the rest to the schemas, notes, and remedies the server returns.

### Fixed

- A keyed call over stdio runs to its own deadline after the client closes the input, and its answer is stored. Before, it was cancelled after it had been sent.
- The retry that `nextCalls` suggests keeps its `runOnceKey`.
- A second Ctrl-C or SIGTERM cancels the running calls and ends the HTTP server at once. Before, it did nothing.
- Two equal `scrape` calls at the same time send and pay for one read.
- A tool command reports a bad setting as the same JSON error as every other failure.
- A panic prints one error that names where to report it.
- The warning about older ownserp processes names `scripts/install.sh` only for an install that came from it, and cleans the process arguments it prints.
- `scrape` and `lens` refuse 100.64.0.0/10, all of 0.0.0.0/8, host names without a dot, and names under `.lan`, `.corp`, `.home`, and `.localdomain` before any credit is spent.
- A keyed call no longer holds up the other calls of a stdio server while it waits for the run-once lock.
- `SECURITY.md` names 5.0.x as the supported release line.
- `scripts/release.sh tag` refuses a version whose tag is on origin and missing from the local clone, and stops when origin cannot be asked.

## [4.0.0] - 2026-12-12

### Added

- On Linux and macOS, the ledger rotates by itself once a write leaves it larger than 64 MiB. The fresh chain carries the spent credits, abandoned credits, and each caller's last 24 hours, so budgets and caller limits keep counting.
- `GET /v1/tasks/{taskId}` reads a task and `POST /v1/tasks/{taskId}/cancel` cancels it, for the same bearer token that started it over MCP.
- `powerCredits` in `callers.json` lets a named token's paid calls run up to that many credits of the shared ledger spend.
- `/metrics` reports `auth.usableTokens`.
- `ownserp audit remove` also deletes the run-once store.
- `ownserp doctor` warns about each ownserp process that still runs a binary this install replaced, with its process ID and command, because an older process cannot read the ledger rows this build writes.
- `tools/install-local.sh`, through `tools/set-up-machine.sh`, stops each `ownserp serve` process of this user that still runs the replaced binary, and names every one it stopped or could not stop.

### Changed

- `ownserp audit rotate` carries each caller's last 24 hours into the fresh chain, so `callsPerDay` and `creditsPerDay` keep holding. The session budget still starts again at zero.
- **Breaking:** the binary no longer reads `OWNSERP_PACK`, `OWNSERP_USD_PER_1K`, `OWNSERP_CACHE_TTL_SECS`, `OWNSERP_CACHE_MAX_BYTES`, `OWNSERP_PER_CALL_CREDIT_CEILING`, `OWNSERP_SESSION_BUDGET_CREDITS`, `OWNSERP_RATE_LIMIT_PER_MINUTE`, `OWNSERP_ENABLE_BATCH`, `OWNSERP_ALLOWED_TOOLS`, `OWNSERP_DEFAULT_FRESHNESS`, `OWNSERP_AUTO_RESOLVE_LINKS`, `OWNSERP_REQUEST_TIMEOUT_SECS`, or `OWNSERP_REQUIRE_TOKEN`. Each setting comes only from its profile key, such as `cache_ttl_secs`, or from its flag. A variable still set prints one warning and has no effect, so a spending cap set through the environment stops applying. See `UPGRADING.md`.
- **Breaking:** the scripts under `tools/` no longer read `OWNSERP_INSTALL_DIR`, `OWNSERP_STALE_DAYS`, or `OWNSERP_STRICT_GATE`. Pass `--dir <path>`, `--stale-days <n>`, or `tools/verify.sh --strict` instead.
- **Breaking:** the removed-variables warning and `ownserp doctor` no longer name a variable from before 3.0.0. Such a variable still has no effect.
- **Breaking:** `serve --http` requires a bearer token on every bind, loopback included. The `require_token` profile key and `OWNSERP_REQUIRE_TOKEN` are removed with no replacement, and a profile that sets `require_token` is refused. The public `Settings::require_token` and `Settings::runs_open` are removed.
- **Breaking:** ledger rows and reservation claims carry the caller name, and claims carry the process session budget. An older build reads the new rows as a broken chain, so stop every older process on a shared ledger first.
- **Breaking:** `callsPerDay` and `creditsPerDay` count the caller's ledger rows of the last 24 hours plus its calls in flight in every process on the ledger, so they hold across processes and restarts. `callsPerDay` counts each recorded request, so a research angle or page read counts once.
- **Breaking:** processes that share a ledger are held to the lowest live `session_budget_credits`, and the refusal names both values.
- **Breaking:** over REST, a `runOnceKey` sent again with other arguments answers `422`, and describing a tool the caller policy refuses answers `403`.
- Stored `runOnceKey` answers live in the ledger folder, so every process on it, the command line included, replays them for 24 hours across restarts.
- A keyed task call whose key is still running or already answered answers at once and starts no task, a stored answer replays even when the caller's window is full, and a task call runs synchronously when the caller already keeps the most finished tasks.
- A `heldElsewhere` budget refusal answers `retryAfterSecs` of 5, like `heldHere`. An `ownserp.ledger_fault` that clears by itself is retryable with `retryAfterSecs` of 2.
- `/readyz` answers `503` with `ownserp.config_error` while no bearer token is usable, and the server warns once a minute that names `ownserp token create`. Every auth refusal, the `429` lockout and the `503` store answer included, carries `WWW-Authenticate`.
- The startup refusal for a missing token names the token store it read and adds `--token-store <path>` when that path is not the default.
- `ownserp eval` counts an expected URL as a hit only when it equals the result URL after normalizing, so a longer URL that contains it no longer counts.
- The run-once store keeps at most 1024 keys and 64 MiB, and 256 keys and 16 MiB per caller. It evicts only stored answers, never a call still running, and answers `ownserp.busy` when it cannot make room. At most 128 calls with `runOnceKey` run at once.
- The OpenAPI document describes the `/readyz` 503 body with its own `MinimalProblem` schema and lists both `WWW-Authenticate` values a 401 carries.

### Fixed

- `ownserp update` reads the latest release answer up to 1 MiB, because the real answer is about 120 KB and the old 64 KiB cap made every check fail.
- A paid search whose answer cannot be measured after it arrives still writes its ledger row.
- A process with no session budget refuses a paid call during a ledger fault when another process on the same ledger has a budget, instead of running it without a claim.
- A keyed call that panics no longer leaves its `runOnceKey` stuck as in flight.
- A replayed `runOnceKey` answer reports 0 credits and $0 in `cost` with the current session total, and its text carries the `replayed` note.
- A run-once store written by a newer build asks the operator to upgrade instead of deleting the store.
- Reordered keys inside nested arguments, such as the objects in `batch` queries, no longer trip `ownserp.run_once_key_reused`.
- `callsPerDay` holds when a capped caller sends free or cache-served calls at once, because each takes a one-call hold under the ledger lock.
- `places` and `maps` keep each place's `cid`, `placeId`, and `fid` under `fields` `minimal`, so a `reviews` call can follow a minimal search.
- A `scrape`, `resolve`, `research`, or `batch` call with bad arguments from a client that runs tasks answers `ownserp.bad_request` at once and starts no task, and `resolve` refuses a link that is not a Google redirect before it checks for the API key.
- A task stopped by a server shutdown ends `cancelled`, like a task the caller cancelled, and a task whose work failed inside the task runner reads as an `ownserp.*` error with a remedy.
- A REST call with `runOnceKey` keeps running when the client hangs up, so a retry with the same key replays the stored answer instead of paying again.
- A page with deeply referenced linked data, long runs of unclosed tags or entities, or very many links no longer ties up a server worker during `scrape` or `research`.
- A command that already failed keeps its own exit code when the reader of its output closes early.
- `ownserp token remove` warns when `callers.json` cannot be parsed, instead of treating the file as absent.
- `serve` reads the installed agent skill copies with a size cap, and the passage model's revision record is replaced atomically.
- A tool call with bad arguments and no API key answers `ownserp.bad_request` instead of `ownserp.auth_missing`, including a malformed URL, region, or page window on `scrape` and `lens`. A valid call with no key still answers `ownserp.auth_missing`.
- `tools/verify.sh` passes on a machine whose umask lets the group write new files.

### Security

- RUSTSEC-2026-0649, RUSTSEC-2026-0650, and RUSTSEC-2026-0659: fixed by moving to `serde` 1.0.230 and `serde_json` 1.0.157, which also leaves the yanked `serde` 1.0.229.
- `ownserp mcp-config --write --scope project` refuses a config path that passes through a symbolic link, so a link committed to a cloned repository cannot send the write to a file outside the project. Every `--write` refuses a config file that is not a regular file or is larger than 4 MiB.
- A free tool called with `runOnceKey` no longer takes one of the 128 keyed call slots, so one caller cannot fill them with free calls and turn away the keyed paid calls of other callers.
- A link on a scraped page whose target names a scheme but does not parse, such as `javascript://[`, is dropped instead of kept as written.
- **Breaking:** while an address is locked after failed tokens, a static bearer token from that address is refused without being checked until the lock ends, so the lock stops guessing. A store token that `ownserp token create` printed still passes during the lock.
- The search and scrape caches, and the sharing of identical calls in flight, are kept per bearer token, so one caller cannot tell from a cache hit, its age, or its 0-credit cost that another caller sent the same query.
- **Breaking:** `usage` called with a bearer token that has an entry in `callers.json` reports only that caller's calls, credits, tokens, and cache hits, and `live` answers `liveBalanceError` in place of the operator's account balance.
- **Breaking:** the release workflow refuses a tag that no key in the new `allowed_signers` file signed, and `tools/release.sh --tag` drops `--unsigned` and checks its signature against that file.
- `scrape` and `lens` refuse a `url` on a loopback, private, link-local, or unique-local IP address, or on `localhost`, `*.localhost`, `*.local`, `*.internal`, or `*.home.arpa`, with `ownserp.bad_request`, so no credits are spent on a page Serper cannot reach and no internal host name leaves the machine.
- IPv6 clients are also capped at 64 connections per /48, so one wide address range cannot hold all 256 connections; `/metrics` reports these refusals as `refusedConnections.perPrefixCap`.
- `/metrics` counts against the caller's rate limit.
- The pre-commit and history Gitleaks scans no longer skip `dist/` and `target/`; only the working-tree scan does, through `.gitleaks-tree.toml`. `.gitignore` covers `.cargo/credentials` and `.cargo/credentials.toml`.
- **Breaking:** `mcp-config --write --scope project` keeps only the `OWNSERP_*` and `SERPER_API_KEY` variables of an existing entry, and drops its other `env` values, an `envFile`, and a Codex `[mcp_servers.<name>.env]` table, so a cloned repository cannot slip `LD_PRELOAD` or similar into the entry. User scope keeps every variable.
- `skill install --scope project` refuses a skills path that passes through a symbolic link, so the skill file stays inside the project.
- The passage model files, their revision record, and the skill auto-install switch file are read without following a symbolic link.
- A TOML parse error in a client config file hides long words the way profile errors do, so a pasted secret is not printed.
- On macOS, `ownserp doctor` runs `/bin/ps` by its full path.
- **Breaking:** one caller runs at most 16 MCP tasks at once, down from 32, so a few tokens cannot take all 64 task slots.
- The MCP initialize instructions and `prompts/get` follow the caller's `tools` rule and `allowed_tools`, as `tools/list` and `prompts/list` do.
- `token revoke` and `token remove` delete the name's stored `runOnceKey` answers when no other active or static token keeps the name, so a new token given that name cannot replay them.
- A `research` call reserves no page reads against `creditsPerDay` when `allowed_tools` turns `scrape` off.
- `scrape` and `research` tidy a page in time that grows with its length, so a hostile page full of `[` or backtick runs no longer ties up a server worker.
- A scraped autolink, reference definition, `structuredData` link, or video link with a `javascript:` or other unsafe scheme is dropped. In the page outline, an escaped `\[` in a heading stays literal text.
- **Breaking:** `batch` refuses a `kind` whose tool `allowed_tools` or the caller's `tools` in `callers.json` leaves out, as `research` does for its angles, so a turned-off search family cannot run through `batch`. A server that allows `batch` and not `search` now refuses `batch` with `kind` `search`.
- A `batch` or `research` call with `runOnceKey` reserves its full worst price against the caller's `creditsPerDay`, so a call that can never fit gets the `ownserp.caller_refused` refusal instead of a retryable limit.

## [3.0.0] - 2026-12-05

### Added

- `research` replaces failed page reads with up to 3 pages from other hosts within the credits it holds for reads, has a deadline by effort (45, 90, and 150 seconds), reports its plan, search, read, and assess steps as progress, and scores a short list line with its section heading. New notes: `passages_unanswered`, `no_next_call`, and `pages_backfilled`.
- `ownserp_core::Credits`, a count of Serper credits.
- `scrape` returns `outline` (each heading with the `offset` and `charCount` that read its section alone), `metadata` (description, canonical, language, published and modified dates, authors, site name, keywords, image, type, and robots, from the meta tags and the ranked JSON-LD), and `structuredData` (the JSON-LD entities, flattened and with references resolved), under `fields: standard` and `full`. A short page whose JSON-LD holds a `Product`, `ItemList`, or `FAQPage` gains that data under `## From the page's data`, with the new `page_data_added` note.

- A hang watchdog: when the HTTP server's async runtime makes no progress for 60 seconds, the process exits with code 75 so its supervisor restarts it.
- `/metrics` gains `tasks` (`running`, `kept`, `progressDropped`) and `callerPolicy` (`reloadFailing`, `lastGoodAgeSecs`, `refusedCalls`, `rateLimitedCalls`).
- Every early HTTP refusal (400, 405, 406, 408, 413, 415) writes an audit line like a dispatched call.
- `ownserp token remove` warns when `callers.json` names the token, with the exact edit.

- Run-once keys: every paid tool takes `runOnceKey`. Over one MCP or REST server, a repeat of the same call with the same key within 24 hours returns the stored answer at 0 credits with a `replayed` note, a repeat while the first call runs answers `ownserp.run_once_in_flight`, and the same key with other arguments answers `ownserp.run_once_key_reused`. A keyed call keeps running when the client disconnects.
- `sort` on the search tools that take query operators: `relevance` keeps Google's order, and `date` puts the newest dated results of the page first.
- Notes for thin and odd answers: `no_results`, `default_window`, `query_long`, `date_filtered`, `sort_without_dates`, `page_empty`, and `hidden_text`. A search summary line now ends with the answer box text when Google gave one.
- The `research_question` MCP prompt, with `effort` completion.
- `ownserp mcp-config --write --dry-run` shows the change and writes nothing, `--only-if-missing` keeps an entry the user already has, and `--client claude-code --scope project --write` writes the project `.mcp.json`; the user scope names the `claude mcp add-json --scope user` command to run.
- `ownserp skill install --if-enabled` writes nothing while `ownserp skill auto-install off` is set, and `ownserp skill auto-install status --json` prints the switch as JSON.
- `ownserp doctor` warns when another `ownserp` comes first on `PATH`, when the passage model is incomplete or damaged, and when `per_call_credit_ceiling` or `session_budget_credits` refuses a tool on every call. A broken skill switch or an unreadable skill copy is a problem.
- `tools/set-up-machine.sh` and the `tools/install-local.sh` flags `--keep-brew` and `--skip-setup`, so another machine can install a branch from a checkout with no release.
- The gate skips a slow step when nothing it reads changed in the last 24 hours, and `--fresh` runs every step. It records a clean pass in `.git/ownserp-gate-passed`, which `tools/release.sh --package` and `--tag` and the pre-push hook reuse for the same tree.
- `--build-limit-gb <n|off>` on `tools/verify.sh`, `tools/reinstall.sh`, and `tools/install-local.sh`, and `tools/reinstall.sh --dry-run`.
- `tools/smoke.sh` probes `POST /v1/status`, and `tools/eval/example-golden.json` holds example eval cases.
- The MCP answer echoes `tracestate` with `traceparent`.

- When Google rewrites a query, the answer and each `batch` entry carry `searchInformation.showingResultsFor`, under `fields: standard` and `full`.
- `tools/install-local.sh` builds the `dist` profile from the checkout with `cargo auditable` and installs it into `~/.local/bin` or `--dir`, on macOS and Linux, with no release, registry, or hosted pipeline, so a test machine can run a branch before it ships. After the binary is in place it removes a Homebrew `ownserp` formula unless `--keep-brew` is given, warns when another `ownserp` comes first on `PATH`, installs the agent skill into every client folder unless `ownserp skill auto-install off` is set, runs `tools/set-up-machine.sh` unless `--skip-setup` is given, and runs the installed `ownserp doctor`. It also takes `--gate`, `--check` or `--dry-run`, `--prune-only`, `--stale-days <n>`, and `-V`. An interrupted or unfinished install names the commands that finish it. `tools/reinstall.sh` gains `--dist`, and now builds with the toolchain `rust-toolchain.toml` pins, as the gate does.
- `tools/set-up-machine.sh` turns on what an installed `ownserp` can use: it downloads the passage model, writes the bash, zsh, and fish completions and the manual page, and adds the `ownserp` MCP entry to Claude Code, Codex, and Command Code where it is missing. An existing entry stays. Every step is safe to run again, a failed step is named while the others still run, and it names running `ownserp` processes that still run an older build. `--binary`, `--check` or `--dry-run`, and `-V` change it.
- A REST API on the HTTP port, behind the same token, Host check, and limits: `GET /v1/tools`, `GET /v1/openapi.json`, and `POST /v1/<tool>` with a JSON object of arguments; `status` and `usage` also answer `GET`. A failure answers `application/problem+json` with a status that follows the code, from 400 for `ownserp.bad_request` to 504 for `ownserp.deadline_exceeded`.
- Every MCP tool runs as a command, such as `ownserp search "rust async"`, with kebab-case flags, `--args` for the whole argument object or `-` for stdin, `--summary` for the one-line text, and `--profile` and `--ledger-dir`. A failed call exits with the code of its error class.
- `ownserp skill show` prints the built-in agent skill, and `ownserp skill install` writes it to `~/.claude/skills/ownserp/SKILL.md` or under `--to`, replacing a different file only with `--force`. It exits 2 when `HOME` (or `USERPROFILE` on Windows) is missing or relative and no `--to` is given, when the target is a symbolic link or not a regular file, and when it holds other content and `--force` is not given. The server serves the same file as the MCP resource `skill://ownserp/SKILL.md`, and its instructions point the client at it.
- Three MCP prompts: `find_sources`, `local_business_lookup`, and `check_budget`.
- `ownserp sbom` writes a CycloneDX 1.6 bill of materials from the `Cargo.lock` of the matching ownserp source. It lists the crates reachable through normal and build dependencies only, so dev-dependencies such as `wiremock` are absent. It refuses a lockfile from another project or version, and it replaces an existing `--output` file only with `--force`. Its refusals, an unsupported workspace member pattern and a bad `SOURCE_DATE_EPOCH` included, exit 2. `tools/release.sh --package` writes `ownserp-X.Y.Z.cdx.json` and lists it in `sha256.sum`, and the release workflow builds the same file and attaches it to every GitHub release.
- `ownserp sbom` carries a content-derived `serialNumber`, the `pre-build` lifecycle, workspace authors, and explicit `unknown` properties.
- `ownserp mcp-config --client <client>` prints the server entry for Claude Code, Claude Desktop, Codex, Cursor, VS Code, Windsurf, Zed, or Command Code, and `--url <url>` prints a Streamable HTTP entry. A plain `http://` URL is accepted only for a loopback host or a private IP literal (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`, `fc00::/7`, `fe80::/10`); `tools/smoke.sh` applies the same rule before it sends a token. Any other hostname over `http://` is refused.
- `--json` on `ownserp doctor`, `ownserp config show`, `ownserp audit verify`, and `ownserp audit clear-reservations`.
- `ownserp doctor --http`, `--bind`, `--bearer-token-file`, and `--token-store` preview every refusal `serve --http` would raise. Doctor also checks the bind address, that the ledger directory can be written, the ledger file's state, the reservation file, and the arguments key. A damaged ledger or reservation file is a problem. A new warnings section names removed variables when still set, a ledger file above 64 MiB, a ledger with a partial last line that the next write trims, `spending is not capped; set session_budget_credits to cap what all callers spend together, because per_call_credit_ceiling alone caps only one call` when no session budget is set, and a missing `per_call_credit_ceiling` when an HTTP server that callers beyond this machine reach has a session budget but no ceiling. The warnings also name a write probe in the ledger directory that could not be removed. A new notes section lists the live claims in the reservation file and the credits held in `abandoned` rows. The warnings and notes also appear in `--json`, and none of them changes the exit code.
- `ownserp audit clear-reservations [--ledger-file <path>] [--json] [--yes]` deletes `calls.reservations.jsonl` and its `.tmp` path, a link or a folder there included, under the ledger lock, so paid calls that a damaged reservation file refuses can run again. Without `--yes` it lists the files and the live and expired claims with their credits, and exits 2. The dry run and the real run print one JSON shape: `removed`, `wouldRemove`, `note`, and `claims`. While a running process holds the lock for the whole 1 second wait, it removes nothing and exits 1 with `ownserp.ledger_fault`. It runs without the lock only when `calls.jsonl` does not exist. Each running process writes its claim again at its next heartbeat, within 60 seconds.
- `ownserp audit verify` also inspects the reservation file. It prints a `reservation file:` line with the live claims, their credits, and the seconds until the soonest expires, or a `reservation file check failed:` line with the next step, and it exits 1 when the file is damaged. It names the credits held in `abandoned` rows. `--json` gains `reservations` with `state`, `detail`, and `nextStep`.
- When `audit verify` or `audit clear-reservations` checks a ledger that is not the default one, each `ownserp audit` command in its next step carries `--ledger-file <path>`.
- Bearer token files: `--bearer-token-file` and `OWNSERP_BEARER_TOKEN_FILE` read `name:token` entries from an owner-only file, which replaces `OWNSERP_BEARER_TOKENS`.
- Managed bearer tokens: `ownserp token create <name> [--expires-in-days <DAYS>] [--json]` makes a token of the form `ownserp_<id>_<secret>` from the OS random source and prints it once; `ownserp token list` shows each token's id, name, status (`active`, `expired`, or `revoked`), creation time, and expiry, never the token or its hash; `ownserp token revoke <id-or-name>` revokes one; and `ownserp token remove <id-or-name> --yes` deletes it. Each takes `--profile` and `--token-store`.
- `ownserp token create --bearer-token-file <PATH>` checks the new name against the static token names in that file. Give it the same file as the server's `serve --bearer-token-file`.
- A token store, `tokens.json` in the config folder, set by `OWNSERP_TOKEN_STORE`, the `token_store` profile key, or `--token-store`. It keeps only the SHA-256 hash of each token, at mode 0600 in a 0700 folder, and refuses a link, a shared file, or a folder others can write. Writes go through a lock file, a synced temporary file, and a rename.
- Store tokens can expire. A running server checks the store at most once a second and reloads it when it changed, so a new token works and a revoked one stops working within about one second, with no restart. An expired or revoked token gets the same 401 as a wrong one; `/metrics` counts them as `auth.expiredTokens` and `auth.revokedTokens`, and the log names the token id.
- `OWNSERP_REQUIRE_TOKEN` and the `require_token` profile key; see Changed for the default.
- `ownserp doctor` counts the active, expired, and revoked store tokens, warns about a store token that expires within 7 days, and warns when `require_token` is off and no token is configured.
- `tools/smoke.sh` sends the bare token in `OWNSERP_BEARER_TOKEN`, such as one from `ownserp token create`, before the static sources.
- The container image sets `OWNSERP_TOKEN_STORE=/var/lib/ownserp/tokens.json`, so the token store lives on the data volume.
- `ownserp-core` uses `getrandom` for the token secret and id; the crate was already a direct dependency, so no new crate enters the build.
- One audit line per tool call on standard error, with target `ownserp::audit`: the surface, the caller's token name, the tool, the outcome code, the duration, the argument names without their values, the request id, and the trace and span ids from a W3C `traceparent`.
- `/startupz`, which answers `ok` like `/healthz`.
- The error code `ownserp.token_store_unreadable` (REST status 503, retryable, exit code 1). `/readyz` answers it while store tokens are refused because the token store has not loaded for over 60 seconds, and answers `ready` again within about one second of the fix, so a supervisor sees the outage. `ownserp doctor` names this consequence when it cannot read the store. A deployment with no token store is unaffected.
- `CLICOLOR_FORCE` turns log color on when standard error is not a terminal, unless it is empty or `0`.
- Clearer `--help`: a tool flag names its value after itself, such as `--place-id <PLACE_ID>`; `--cache-ttl` shows `<SECONDS>`; `--pack` lists `starter`, `standard`, `scale`, `ultimate`, and `custom` as its possible values; and the root help names the REST API.
- HTTP limits: at most 16 connections per client address, counted per /64 for IPv6, with loopback peers exempt; with a token store or more than one static token, each caller holds at most 112 of the 128 in-flight requests; and a client that stops reading a response for 30 seconds is dropped.
- A connection older than 10 minutes is closed after its next answer, which carries `Connection: close`.
- `x-frame-options: DENY` and `referrer-policy: no-referrer` on every HTTP response.
- Error bodies carry `isRetryable`, `retryAfterSecs` when a wait helps, and `nextCalls`, up to three typed calls that may work instead, such as a free `usage` or `status` check or the same search with a smaller `num`.
- `/metrics` reports per-caller requests, refusals, and tool calls, refused connections by reason, authentication failures and lockouts, readiness with its detail, and a ledger block with `queued`, `queuedOldestSecs`, `lost`, `lostCredits`, `reservations` (the reservation file's state, live and expired claims, and the seconds until the soonest expires, or the reason it is damaged), and, with a budget set, `budgetRemaining`, `budgetHeldHere`, and `budgetHeldElsewhere`. `usage` reports `queuedOldestSecs` and `lostCredits` too. In both, the budget left subtracts the credits that other processes on the same ledger hold, live or expired, and the `usage` summary line names the credits left, the credits other processes hold, the credits in expired claims, and the recorded credits that are `abandoned` rows. When the other processes' claims cannot be read, the `usage` line says so and `creditsStale` is `true`, and `/metrics` sets `ledger.stale` and logs it at most once a minute. `calls` in `usage` and `ledger.calls` in `/metrics` leave out `abandoned` and `rows_lost` marker rows.
- `/metrics` reuses ledger file figures for one second.
- `OWNSERP_PACK`, `OWNSERP_CACHE_MAX_BYTES`, `OWNSERP_ENABLE_BATCH`, and `OWNSERP_REQUEST_TIMEOUT_SECS` set those settings from the environment.
- A per-caller HTTP rate limit: `rate_limit_per_minute`, set by `OWNSERP_RATE_LIMIT_PER_MINUTE` or the `rate_limit_per_minute` profile key, from 0 to 100000, default 600, where 0 turns it off. Each caller, named by its bearer token or by its client address when no token is set, gets a bucket that holds one tenth of the rate, at least 10, for every REST and MCP request; the open probes, `/metrics`, and stdio are not limited. A request over the rate gets 429 with `ownserp.rate_limited`, `isRetryable: true`, `retryAfterSecs`, and a `Retry-After` header with the seconds until one token refills, and `/metrics` counts it as `rateLimited` and in the caller's `refused`. The free tools `status`, `locations`, and `resolve` each write a ledger row, so the limit stops one caller from filling the disk or keeping the ledger lock busy with them. The 600 a minute default can refuse a client that sends more than 10 requests a second, such as a tight polling loop; raise `rate_limit_per_minute` for it, or set 0 to turn the limit off.
- The container image keeps the ledger at `/var/lib/ownserp/ledger` in a `/var/lib/ownserp` volume owned by uid 10001, and its health check calls `/readyz`.
- `ownserp config show` notes when `SERPER_API_KEY` shadows a key stored in the keychain, and `ownserp config delete-api-key` says when no key was stored.
- The paid tool `research` answers one question in a bounded run. It picks 1 to 3 search angles from the question words and `effort` (`quick`, `standard`, or `deep`), or up to 4 named in `angles`, merges the results by URL, reads the best pages through `scrape` at most 2 per host, and returns numbered sources `S1`, `S2`, and on with the passages that match the question, a `coverage` count, an `assessment` with a verdict of `empty`, `thin`, or `sufficient` and its reasons, and up to 3 `nextCalls`. Every search and page read is reserved, sent, and written to the ledger on its own, and a budget refusal or a short deadline stops the run with what it gathered. Its `cost.credits` also counts each failed sub-call that may have been billed, as its ledger row does, and a run where no search answered fails with an error that may have been billed ahead of one that was not. An angle or a page read that `allowed_tools` or the caller's `tools` does not allow is skipped with an `angles_not_allowed` or `reads_not_allowed` note. `isPlanOnly` returns the plan with `usualCredits` and `reservedCredits` for free. `maxPages`, `maxSources`, `gl`, `hl`, and the query-shaping arguments narrow it.
- Every result can carry `notes`, a list of `{code, message, nextStep}`, and the summary line ends with the same text. The codes are `answer_clipped`, `fields_shortened`, `input_adjusted`, `links_unresolved`, `next_page`, `page_text_cut`, `passages_by_words`, `queries_failed`, `routed`, `research_stopped`, `angle_failed`, `read_failed`, `angles_not_allowed`, and `reads_not_allowed`.
- Query-shaping arguments on `search`, `news`, `images`, `videos`, `scholar`, `patents`, each `batch` query, and `research`: `exactPhrases`, `anyWords`, `excludeWords`, `sites`, `excludeSites`, `filetypes`, `titleTerms`, `urlTerms`, `publishedAfter`, and `publishedBefore`. They add search operators to `q`, and either date replaces the default time window. `places`, `maps`, and `shopping` refuse them with `ownserp.bad_request`.
- `research` ranks the passages of each read page with a local passage model, `cross-encoder/ettin-reranker-32m-v1` (Apache-2.0) at a pinned revision. `ownserp passage-model sync` downloads it, about 132 MB, into `passage-model` in the data folder, and saves each file only after its pinned size and SHA-256 match; `--dry-run` lists the files and downloads nothing. `ownserp passage-model status` shows its state and folder, and `ownserp doctor` shows the same as a row and as `passageModel` in `--json`. The server never downloads the model. Without it, `research` picks passages by word match and adds a `passages_by_words` note. `RTEN_NUM_THREADS` sets the threads the model uses.
- `scrape` takes `maxChars` and `offset` and answers `nextOffset` when more text follows. Each server process keeps a page read for 600 seconds, so an `offset` read of the same page in that time costs 0 credits.
- An error body carries `upstreamStatus` when Serper answered with an error status. A failure Serper did not bill that may pass on a second try carries the same call in `nextCalls` with `afterSecs`, the seconds to wait. For a Serper rate limit it is 60, the same as `retryAfterSecs` and the REST `Retry-After` header.
- `usage` reports `version` and `errorCount`, the failed calls in the ledger chain.
- MCP tasks: a client that declares the tasks extension gets a task back from `batch`, `scrape`, `resolve`, and `research`, kept for 1 hour, polled every 2 seconds, visible only to the caller that started it, and capped at 64 running per server and 32 running and 512 kept per caller.
- A `batch` call with a `progressToken` gets one progress notification per finished query.
- The MCP skills extension serves the skill through `skills/list`, `skills/get`, and a directory read of `skill://ownserp`.
- `completion/complete` completes the new `family` argument of the `find_sources` prompt, which picks the search tool.
- A `traceparent` in the request `_meta` or header comes back in the `_meta` of the tool result with a new span id. The server info carries a title, a description, a website, and an icon.
- REST: `GET /v1/capabilities` returns the version, the price of each tool, the limits, the argument bounds, and the routes; `GET /v1/tools/<tool>` returns one tool; and `GET /v1/skill` returns the skill as Markdown. `locations` and `resolve` answer `GET` with query parameters. `Accept: text/markdown` or `text/plain` returns the summary line, and an `Accept` header that allows none of the forms answers 406. Every tool answer carries `Vary: accept`.
- An answer under the HTTP rate limit carries `RateLimit-Limit` and `RateLimit-Remaining`, and every retryable 429 or 503 under `/v1` carries `Retry-After`.
- The OpenAPI document carries one example request body per tool, and each input schema carries examples.
- A caller policy: `callers.json`, beside the token store, gives each bearer token name its own `tools`, `callsPerMinute`, `callsPerDay`, and `creditsPerDay`. A caller sees and calls only its tools. The new code `ownserp.caller_refused` (REST 403, exit 2) refuses another tool, and `ownserp.caller_rate_limited` (REST 429, retryable, exit 4) refuses a call past a window, with `retryAfterSecs`. `creditsPerDay` holds each call's worst price while it runs and refuses a call that would pass the day's cap, and a failed call that may have been billed counts its estimate. Each server process counts the windows in memory. A broken file stops `serve --http`, a running server reloads a changed file within a second, and `ownserp doctor` reports the file.
- The setting `allowed_tools`, from `OWNSERP_ALLOWED_TOOLS`, the `allowed_tools` profile key, or `serve --allowed-tools`, serves only the named tools. A tool left out is not listed and is refused with `ownserp.tool_disabled`.
- `ownserp tools` lists every enabled tool with its flags, value types, price, and REST route, and `--json` adds each input schema.
- `--args @FILE` reads the argument object from a file, up to 1 MiB.
- Each tool command's `--help` ends with its REST route and MCP tool name.
- `ownserp eval --file <golden.json> --max-credits <CREDITS>` scores search quality against a golden file of cases and reports the hit rate, recall, reciprocal rank, freshness, and latency. It refuses to start when the cases plan to spend more than `--max-credits`, and `--min-hit-rate`, `--min-recall`, `--min-reciprocal-rank`, `--min-freshness`, and `--max-p95-ms` make it exit 1 when missed.
- `ownserp skill install` takes `--tool claude-code`, `codex`, or `command-code`, `--scope user` or `project`, `--to <PATH>` or `--to auto` for every client folder under the home folder, `--dry-run`, and `--if-enabled`, which writes nothing while `ownserp skill auto-install off` is set. An install into a client folder records the build that wrote it, and an older build never replaces a newer build's copy.
- `ownserp skill auto-install on`, `off`, and `status` set and show the switch file `skill-auto-install` in the config folder.
- `ownserp mcp-config --write` merges the entry into the config file of Codex, Command Code, Claude Desktop, or Cursor, and `--scope user` or `project` picks the file. `--only-if-missing` leaves an existing entry of that name as it is and writes only a missing one.
- `ownserp doctor` shows the skill switch and the state of each client's skill copy, and notes the caller policy file.
- Over stdio, a line that is not JSON, or one longer than 16 MiB, answers `-32700` with the parse error, and the session goes on.
- `tools/smoke.sh` probes `/v1/capabilities` and `/v1/skill`.

### Changed

- **Breaking:** the `research` verdict counts independent origins (registrable domains) instead of hosts, and coverage adds `independentOrigins`, `readOrigins`, and `newestDate`. Sources add `publishedAt`, `dateSource`, and `mirrorOf`, and a page whose read text repeats an earlier one counts once.
- **Breaking:** in `ownserp-core`, `Overrides`, `TokenSources`, `SettingRow`, `CaseScore`, `EvalThresholds`, `CallRecord`, `LedgerInspection`, `LedgerCheck`, and `PassageModelFileReport` are `#[non_exhaustive]`, so a new field is not a breaking change. `CaseScore` and `PassageModelFileReport` gain `Default`.
- **Breaking:** in `ownserp-core`, `Ledger::reserve` takes `Credits` for the call and the budget, `Ledger::queued_credits` returns `Credits`, `Ledger::expired_reservation_credits` returns `Option<Credits>`, and `Settings::session_budget_credits` returns `Option<Credits>`.
- **Breaking:** `scrape` tidies its Markdown: a leading front-matter block of meta tags is removed and read into `metadata`, blank runs collapse, "Skip to" lines and empty links go, links become absolute without tracking parameters, a `javascript:` or `data:` link keeps only its label, and images go unless `includeImages` is `true` or `fields` is `full`. `images` and `links` hold each `http` or `https` address once. Under `fields: full`, `metadata` is the page-facts object, with every meta tag under `metadata.tags`, instead of Serper's raw map. `research` reads `publishedAt` from the same page facts, so a page's meta tags now come before its JSON-LD.
- `passages_by_words` names a next step that fits its cause, and `nextCalls` of `research` name only tools the caller may call.
- `ownserp passage-model status` and `doctor` report a model that is verified but cannot load, and one from an older pinned revision. `passage-model sync` records the pinned revision, removes its partial download when interrupted, and exits with the signal's code on Ctrl-C.

- **Breaking:** `GET /v1/tools` answers `{"data": [...], "meta": {"count": N}}` instead of `{"tools": [...]}`.
- **Breaking:** `GET /v1/capabilities` no longer carries `version`; read it from `/v1/openapi.json` `info.version` or the MCP `serverInfo`.
- **Breaking:** a REST argument error in a POST body answers 422 with an `errors` array of `detail` and `pointer`; a bad query parameter answers 400 with `errors` entries of `detail` and `parameter`.
- **Breaking:** `X-Request-Id` is a UUIDv7. A client id is kept only when it is a UUID, and a problem's `instance` is `urn:uuid:<id>`.
- **Breaking:** a malformed or repeated `Authorization` header answers 400 with `error="invalid_request"`, and a 401 for a sent token carries `error="invalid_token"`.
- **Breaking:** while the token store is unreadable, a store-shaped token answers 503 `ownserp.token_store_unreadable` with `Retry-After` instead of 401.
- **Breaking:** a request with a `Sec-Fetch-Site` header other than `same-origin` or `none` is refused with 403 `ownserp.origin_refused`.
- **Breaking:** an `MCP-Protocol-Version` the server does not serve answers 400 with `supportedVersions`, and a plain-text MCP transport refusal arrives as a problem body.
- **Breaking:** a call whose hold alone passes the caller's `creditsPerDay` answers 403 `ownserp.caller_refused`, not retryable, instead of 429, and the tool is hidden from that caller's tool list.
- **Breaking:** a request body that misses its 30 second deadline answers 408 instead of 400.
- **Breaking:** a caller with an entry in `callers.json` gets 403 `ownserp.caller_refused` from `/metrics`.
- The server rereads `callers.json` and the token store once a second in the background, off the request path, and a changed token store reloads the policy too.
- `ownserp skill install --if-enabled` prints one line per target while the switch is off, and a named install of a copy that cannot be read exits 2.

- **Breaking:** in `ownserp-core`, `inspect_skill_copy(skill_folder, record_folder, document)` takes the skill folder, the folder that holds the build record (or `None`), and the text to compare, and reads a `SKILL.md` that is a symbolic link as the new `SkillCopy::Link` without following it. `read_skill_auto_install` takes `Option<&Path>`, and `None` reads as on. `SkillAutoInstallReading` gains `file`, `describe()`, `unavailable()`, and `switch_step()`, and `SkillCopy` gains `as_str()` and `describe()`.
- `ownserp doctor`, `ownserp skill install`, and `serve` agree on a `SKILL.md` that is a symbolic link: doctor reports it as a link that ownserp leaves alone, with the step to replace it, a named install refuses it with exit 2, and `--to auto` and `serve` leave it alone.
- `ownserp doctor` lists the project copies of the skill in the current folder, as `projectCopies` in `--json`, and `serve` warns about a project copy that differs from its build, naming `ownserp skill install --tool <client> --scope project --force`.

- **Breaking:** `ownserp.budget_refused` carries `budgetCause` (`ceiling`, `spent`, `aboveBudget`, `heldHere`, or `heldElsewhere`). A refusal for credits held by calls in flight is retryable with `retryAfterSecs`, and a call that alone reserves more than the whole budget names `above the whole budget`. In `ownserp-core`, `Error::BudgetRefused` is a struct variant with `cause`, `message`, and `retry_after_secs`, built with `Error::budget`.
- **Breaking:** a ledger lock held past the wait answers the new `ownserp.ledger_busy` (REST 503, retryable) instead of `ownserp.ledger_fault`.
- **Breaking:** an argument error whose field is known carries `pointer`, a JSON Pointer to the field, and `ownserp-core` gains `Error::InvalidField`.
- `nextCalls` names only tools the caller may call, and a refusal by the server, the caller policy, or the task caps carries `nextCalls` too. Every retryable wait that was not billed gets the same call with `afterSecs`.
- MCP tasks: a task is kept at least as long as its tool's deadline, a caller over its window is refused before a task is created, the busy refusals give the real wait, a task shows its progress in its status message, and a cancelled task's status says to check `usage`. The server cancels calls still running at shutdown and waits up to 3 seconds for their ledger rows before the final flush.
- Every paid call publishes a reservation claim, also with no `session_budget_credits`, so a call cut off by a crash is recorded as an abandoned row.
- `prompts/list` shows a caller only the prompts whose tools it may call. `usage` is marked as a closed-world tool, and the tool output schemas drop their descriptions and implied keywords, which shortens `tools/list`.
- The `next_page` note counts a page that holds 80 percent of the results asked for, and an answer shared with an identical call in flight says so instead of `served from cache`.
- `ownserp config show` prints every setting and lists the problems after them, exiting 1, instead of printing nothing when one value is bad.
- A reservation claim carries a format version, so a file written by a newer build reads as `newer` with the step to run that build.
- `RUST_LOG` keeps `rmcp` at `info` unless it names `rmcp` itself, so a debug log does not record whole requests and results.
- The gate runs the tests once, under the 80 percent coverage floor, and no longer runs a separate `cargo check`. It requires python3 3.11, jq 1.6, gitleaks 8.19.0, and cargo-nextest 0.9.150 when that is installed, gives each step an empty stdin, prints step durations, runs the Bats files four at a time, checks them with shfmt, and runs gitleaks with `--verbose`. Every missing-tool error names this system's package manager.
- The build-data prune keeps every toolchain used within `--stale-days`, so the MSRV build is no longer deleted on each push, waits while cargo runs, and needs neither cargo nor jq.
- Installs check the target folder before the gate, and the new binary must answer `--version` within 30 seconds before it replaces the old one.
- **Breaking:** `tools/release.sh --tag` needs a signing key or `--unsigned`, verifies the signature, and tags the commit it checked. Two bump choices exit 2, and a failed `--prepare` puts back the files it touched.
- `rust-toolchain.toml` installs `llvm-tools`, so coverage never prompts for it, and `deny.toml` allow-lists the crates that run build scripts and denies executables inside crates.

- The release workflow cancels the other builds when one fails, limits build jobs to 15 minutes and the release job to 10, and keeps build artifacts for 7 days.
- **Breaking:** every search asks for US English, `gl=us` and `hl=en`, unless the call sets them. Before, neither was sent, so Serper and Google picked.
- `batch` reserves and estimates the single price of each query, not three times it, because Serper charges the single price: two `search` queries cost 2 credits. The tool description, the skill, and the documents say so.
- **Breaking:** `serve --http` requires a bearer token by default on every bind, loopback included, because `require_token` now defaults to `true`. With no active store token and no static token it refuses to start and names `ownserp token create <name>`. Set `OWNSERP_REQUIRE_TOKEN=false` or `require_token = false` to run a loopback server open on purpose, with a warning. See UPGRADING.md.
- **Breaking:** the tools have plain names: `serper_search` is now `search`, `serper_images` is `images`, `serper_news` is `news`, `serper_places` is `places`, `serper_maps` is `maps`, `serper_videos` is `videos`, `serper_shopping` is `shopping`, `serper_scholar` is `scholar`, `serper_patents` is `patents`, `serper_autocomplete` is `autocomplete`, `serper_reviews` is `reviews`, `serper_lens` is `lens`, `serper_scrape` is `scrape`, `serper_locations` is `locations`, `serper_resolve` is `resolve`, `serper_search_batch` is `batch`, `serper_health` is `status`, and `serper_session` is `usage`. A call to an old name is refused with `ownserp.tool_not_found`.
- **Breaking:** every error code moved from `serper.*` to `ownserp.*`, such as `serper.budget_refused` to `ownserp.budget_refused`.
- **Breaking:** every environment variable now uses the `OWNSERP_` prefix, and the dollar rate variable is now `OWNSERP_USD_PER_1K`. The old names are ignored, spending caps set through them included. `serve`, the tool commands, and `doctor` print one warning line that names each old variable still set and its new name. The script variables moved the same way: `OWNSERP_STRICT_GATE`, `OWNSERP_INSTALL_DIR`, `OWNSERP_ALLOW_PARTIAL`, `OWNSERP_STALE_DAYS`, and `OWNSERP_PROTOCOL_VERSION`.
- **Breaking:** tool arguments are camelCase: `resolve_links` is now `resolveLinks`, `result_text` is `resultText`, `next_page_token` is `nextPageToken`, `sort_by` is `sortBy`, `topic_id` is `topicId`, `include_markdown` is `includeMarkdown`, `include_images` is `includeImages`, `include_links` is `includeLinks`, and `include_videos` is `includeVideos`. `placeId` keeps its name. An old name is refused as an unknown field.
- **Breaking:** every bearer token is a named `name:token` entry. The name is 1 to 32 characters of `a-z`, `0-9`, `_`, and `-`. The token is at least 32 printable ASCII characters with at least 10 distinct characters, does not repeat one block, and holds no run of 8 or more consecutive characters such as `abcdefgh` or `87654321`, and the refusal of a short or easily guessed token suggests `openssl rand -base64 48`. A bare token, a repeated name, or two names with one token is refused. The client still sends only the token part.
- **Breaking:** exit codes follow the error class: 2 for a usage error, a bad argument, or an unknown or disabled tool; 3 for a missing or rejected key; 4 for a budget, credit, or rate refusal, `ownserp.auth_rate_limited` and `ownserp.update_rate_limited` included; 5 for an upstream failure or a deadline; 130 for a cancel, or 143 or 129 when SIGTERM or SIGHUP stopped a tool command; 1 for other failures. `ownserp doctor` exits 3 with no key or a rejected key and 5 when api.serper.dev/health does not answer or answers with a status that is not a success, where it exited 1 before. A refused `ownserp config set-api-key` (standard input is a terminal, or the key is empty, longer than 512 characters, holds whitespace or a control character, or is not UTF-8) exits 2, where it exited 1 before.
- **Breaking:** `/readyz` needs no token and answers a minimal body: `ready`, or 503 with only the code `ownserp.auth_missing`, `ownserp.ledger_fault`, `ownserp.token_store_unreadable`, or `ownserp.shutting_down`. The detail goes to the log and to `/metrics`, which still needs a token.
- **Breaking:** the bearer lockout counts per client address instead of per second: 5 wrong tokens within 60 seconds lock the address for 30 seconds with `ownserp.auth_rate_limited` and `Retry-After`. IPv6 clients are counted per /64. While the lock lasts, a correct token is admitted at once; only a wrong or missing token gets the 429. Wrong guesses are counted, logged at most once a minute, and do not extend the lock.
- **Breaking:** the arguments key moved from beside the ledger directory to `<ledger dir>/args.key`. The old file is not read, so the first start writes a new key and new argument hashes no longer match older rows. `ownserp audit remove` deletes the new key with the ledger.
- **Breaking:** a ledger directory that its group or other users can write is refused at start, with the `chmod go-w` fix in the message.
- **Breaking:** a lockout answer's `retryAfterSecs` is the real wait, the same number as `Retry-After`, not `1`.
- **Breaking:** `/v1/` answers 404 with `ownserp.tool_not_found` and no longer reaches the MCP endpoint.
- **Breaking:** in `/v1/openapi.json`, `isRetryable` is a required member of a problem body, and the 401, 405, 429, and 503 answers point to new response components.
- **Breaking:** a 405 on `/healthz`, `/startupz`, `/readyz`, or `/metrics` now has a problem body with `ownserp.bad_request`.
- **Breaking:** a tool command stopped by SIGTERM or SIGHUP now exits with 143 or 129 and an `ownserp.cancelled` error body, where the signal killed it before.
- **Breaking:** `nohup ownserp <tool>` now cancels the call on SIGHUP.
- **Breaking:** a malformed API key in the OS keychain fails settings load with `ownserp.config_error`.
- **Breaking:** an API key with a non-ASCII character is refused when settings load.
- **Breaking:** `ownserp audit remove` also deletes `args.key.lock`.
- **Breaking:** `resolve` accepts only `https://www.google.com/goto?...` links and refuses any other URL with `ownserp.bad_request`.
- **Breaking:** `autocomplete` takes only `q`, `gl`, `hl`, `resolveLinks`, `fields`, and `resultText`. Any other argument is refused with `ownserp.bad_request`, `tbs` included, even `all`.
- **Breaking:** on `search`, `images`, `news`, `videos`, `places`, `maps`, `shopping`, `scholar`, `patents`, and `batch`, a result count below 10 is sent as 10, because the price is the same. `page` then counts in steps of 10, and a caller that wants fewer results slices the answer. `reviews` is not raised.
- **Breaking:** a `batch` call with no API key answers `ownserp.auth_missing`, where it answered `ownserp.auth_failed`.
- **Breaking:** a request body over 1 MiB that carries no `Content-Length` answers 413 on the MCP endpoint and the REST API, where it answered 400.
- **Breaking:** the MCPB bundle's `user_config` key `serper_api_key` is now `api_key`, so a bundle user enters the API key again.
- **Breaking:** an `allowed_hosts` entry that carries a scheme, a path, a wildcard, a user name, or a bad port, or that is an IPv6 address without brackets, stops startup with `ownserp.config_error`.
- **Breaking:** a loopback server with `require_token = false` requires a token once a token store file exists but cannot be read, until it restarts.
- **Breaking:** `scrape` `videos` entries are strings or objects; objects were dropped before.
- A profile parse error gives the line, the column, and the parser's message, with long words hidden and no source text, so a pasted key is not echoed.
- **Breaking:** a failed `ownserp update` lookup that GitHub answered is returned as `Error::Refused`. A GitHub 400, 401, or 422 reports `ownserp.upstream_failed` and exits 5, and a 5xx is retryable.
- **Breaking:** the failure messages of `status` and some text lines of `ownserp doctor` changed. The `--json` keys of `doctor` did not.
- **Breaking:** the gate fails on any `deny.toml` ignore with no `by YYYY-MM-DD` recheck date, a plain string entry included.
- **Breaking:** the release workflow and `tools/release.sh --package` fail when an installer file, `ownserp.rb`, or the npm package archive is missing.
- **Breaking:** `tools/reinstall.sh` and `tools/release.sh --package` fail when the new binary cannot run, and leave the installed copy in place.
- **Breaking:** a script that requires a clean tree fails when `git status` fails, and `tools/install-hooks.sh --remove` fails when git cannot unset the hooks path. Both passed silently before.
- A paid call is sent again only when the connection could not be made, never after a 5xx, so one call cannot be billed twice. The free `GET` lookups still retry a 5xx.
- **Breaking:** only an upstream status that shows Serper refused the request before processing it is recorded at 0 credits: a redirect, 400, 401, 403, 404, 422, 429, 500, or 503. Any other status, such as a 408, a 502 or 504 from a gateway in front of Serper, or another 4xx or 5xx, is recorded at the estimate and counts against `session_budget_credits`, because the request may have been processed and billed. Those errors answer `isRetryable: false`, where a 502, a 504, and every other 5xx but 501 answered `true` before, and their remedy says the call may already have been billed and to call `usage` before repeating it.
- **Breaking:** `ownserp audit remove` without `--yes` lists each path it would delete, then exits 2 with nothing removed, where it exited 1 before. When it cannot list the folder, it exits 1 with a message that names the folder.
- `ownserp audit verify`, `rotate`, and `remove` resolve only the ledger directory, so a bad token file or an unreadable keychain no longer stops them. `audit verify` names the ledger's state and the next step for that state.
- A keychain that does not answer within 5 seconds is reported as unreadable instead of hanging the command. The stuck read is abandoned, and later reads in the same process fail at once with the same timeout text.
- A server that starts HTTP on a plain loopback bind with no session budget logs the warning `spending is not capped; set session_budget_credits to cap what all callers spend together, because per_call_credit_ceiling alone caps only one call`, and `ownserp doctor` lists the same warning. A `per_call_credit_ceiling` alone does not count as a cap. A server that callers beyond this machine reach refuses to start without a session budget instead.
- **Breaking:** `serve --http` refuses to start with `ownserp.config_error` unless it has a bearer token and `session_budget_credits` whenever callers beyond this machine can reach it: on a bind beyond loopback, and on a loopback bind with an `allowed_hosts` entry that is not `localhost`, an address in `127.0.0.0/8`, or `[::1]`. A leaked bearer token cannot drain the account. The message names the setting that brought outside callers, both limits, their environment variables and profile keys, and `ownserp doctor --http --bind <address>`. The container image binds `0.0.0.0:8777`, so it needs `OWNSERP_SESSION_BUDGET_CREDITS`. `per_call_credit_ceiling` stays optional. A plain loopback bind still runs uncapped with the warning.
- **Breaking:** OwnSERP never uses a proxy, in either direction. Outbound connections to Serper and to GitHub for `ownserp update` are always direct and ignore `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, their lowercase forms, and the system proxy settings, where 2.4.0 sent them through the proxy those settings named. Inbound, `X-Forwarded-For` is never read: the client address for the lockout, the rate limit, the connection cap, and the audit log is always the TCP peer address. `OWNSERP_TRUSTED_PROXIES` and the `trusted_proxies` profile key, added earlier in this release cycle, are removed. A set `OWNSERP_TRUSTED_PROXIES` draws the removed-variables warning, which now starts `ignored removed variables:` and names it as `OWNSERP_TRUSTED_PROXIES is removed with no replacement`; a profile that sets `trusted_proxies` is refused with `ownserp.config_error`. Clients reach the server directly, so bind it to loopback or to a private network address that only trusted clients reach, because it speaks plain HTTP.
- **Breaking:** an `OWNSERP_*` variable, `SERPER_API_KEY`, `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `APPDATA`, or `LOCALAPPDATA` that holds bytes that are not UTF-8 is refused with `ownserp.config_error` by every command that reads settings, where an `OWNSERP_*` variable or `SERPER_API_KEY` was read as unset before. The message names each such variable and never its value.
- **Breaking:** on Linux and macOS the profile file is refused with `ownserp.config_error` when the group or other users can write it, or when its owner is neither the user that runs ownserp nor root. A symbolic link is judged by the file it points at. The message names the `chmod` or `chown` fix.
- **Breaking:** a file system failure on the ledger or the reservation file during a call reports `ownserp.ledger_fault` (REST status 503) instead of `ownserp.internal_error`, and the message names the step that failed and the error kind.
- A budget refusal names its cause right after `budget refused: `: `per-call ceiling: `, `ledger chain spent: `, `held by this process: `, or `held by other processes: `. It splits the credits already spent or reserved into credits `recorded or expired`, credits held by calls in flight in this process, and credits held by other processes, and for the last cause it adds the seconds until the soonest claim of another process expires. For a spent chain it names the credits in `abandoned` rows, in expired claims, and in `rows_lost` marker rows. The remedy follows the cause and says whether the caller can act or only the operator can, and for a spent chain it says that abandoned rows count like any other row and that only `ownserp audit rotate` clears them, because it starts the whole count again at zero. A per-call ceiling refusal of a call checked above its usual price, such as a `scrape` at its 10 credit reservation that usually costs 2, says so.
- `ownserp audit remove --yes` takes the ledger lock first and removes nothing while a running process holds it for the whole 1 second wait, with `ownserp.ledger_fault` and exit code 1.
- The release workflow takes the release notes from the version's `## [X.Y.Z]` section of `CHANGELOG.md` and fails when that section is missing or empty.
- The release job runs in the `release` environment and reads `MINISIGN_KEY` from it, so it waits for a reviewer after the builds. The environment and its secret are set by hand in the GitHub settings, as `RELEASING.md` lists.
- `tools/release.sh --package` builds the MCPB bundle before it signs `sha256.sum`, as the workflow does, so the local signed list covers the bundle.
- `tools/publish-npm.sh` needs `minisign` and publishes from the signed `dist/ownserp-npm-package.tar.gz` instead of `target/distrib`.
- When several startup checks of `serve --http` fail, the error names every one, separated by semicolons, instead of the first one only.
- The session budget holds across processes that share one ledger directory. Each process writes the credits it has reserved but not yet recorded to `calls.reservations.jsonl`, under the ledger lock, and a reservation counts the chain total plus every record of the other processes, live or expired, so two processes can no longer both pass the check. The budget is stricter: a call that passed before can be refused with `ownserp.budget_refused` while other processes hold credits. A claim holds `owner`, `credits`, and `ts_unix_ms`, and a process renews it every 60 seconds while it holds credits or queued rows. A claim not renewed for 600 seconds, or dated that far ahead, is written into the chain once, as one row with tool `abandoned` and status `error:ownserp.abandoned` for its credits, so a killed process cannot lower the count, and the call that records it counts it once. A damaged reservation file refuses paid calls with `ownserp.ledger_fault` until `ownserp audit clear-reservations --yes` removes it, and the refusal, the `/readyz` remedy, `audit verify`, and `doctor` name that command. `ownserp audit rotate` records the expired claims as `abandoned` rows in the chain it archives and keeps the live claims in the file, so calls still in flight count against the fresh chain, and `ownserp audit remove --yes` deletes it and its `.tmp` sibling. A link or a folder at the `.tmp` path counts as a damaged reservation file.
- A ledger row that could not be written leaves one marker row with tool `ledger`, status `error:ownserp.rows_lost`, and the credits of the lost rows, so the chain shows that rows are missing and keeps counting their credits after a restart. Until the marker is written, the ledger reads not ready and paid calls are refused; the retry writes it, and paid calls then resume with no restart.
- The ledger retry logs a warning when a queued row has waited 60 seconds, at most once a minute, and keeps trying.
- An empty `NO_COLOR` counts as unset and no longer turns log color off. A non-empty `NO_COLOR` still turns color off and wins over `CLICOLOR_FORCE`.
- A second Ctrl-C during a tool command cancels the call, gives it 2 seconds to finish, then writes the queued ledger rows for up to 2 more seconds and exits 130. When rows stay queued, it prints a warning line that names the rows that may be lost and the abandoned row the held credits become. The first one still cancels the call. A tool command writes its queued rows and its reservation record before it returns.
- A refused connection is logged at most once every 10 seconds; the rest are counted in `/metrics`.
- Dependencies: `governor` is gone, the tokio `fs` feature and the reqwest `json` feature are off, and `rustix` (features `fs` and `process`, Unix only) supplies the user id check and the no-follow open flag. No direct `libc` dependency is added.
- **Breaking (library users only):** the `ownserp-core` Rust API changed. The command line, the tools, and the ledger are not affected.
  - These public enums are `#[non_exhaustive]`, so a `match` on one needs a `_` arm: `PackTier`, `LedgerState`, `SettingSource`, `KeychainLookup`, `KeychainDeletion`, `ApiKeySource`, and `TimeFilter`.
  - `LedgerState::ALL` is a slice.
  - `Ledger::pending` and `Ledger::path` return plain values instead of a `Result`.
  - `ScrapeContent`, `Metrics::begin_call`, `Metrics::count_error`, and `Metrics::count_tool_call` are no longer public.
  - `Error` no longer converts from `std::io::Error`, `serde_json::Error`, or `url::ParseError` through `From`.
  - `Error::ConnectFailed` holds `source`, the boxed transport error, instead of `message: String`, and keeps it as a cause in the error body. Build it with `Error::connect_failed(error)`.
  - New public items: `ERROR_CODES`, the list of every `ownserp.*` code; `Error::connect_failed`; `Settings::UNCAPPED_SPEND_WARNING`, `Settings::spending_is_capped` (true only when `session_budget_credits` is set), `Settings::per_call_ceiling_warning`, `Settings::removed_variables` (each old variable with its replacement, or `None` when it has none), `Settings::rate_limit_per_minute`; `Ledger::inspect`, `Ledger::inspect_reservations`, `Ledger::check`, `Ledger::recover_if_unhealthy`, `Ledger::pending_row`, `Ledger::flush`; `args_key_path`, `ledger_file_path`, `removable_files`, `reservation_files`, `clear_reservations`; and the types `LedgerState`, `LedgerInspection`, `LedgerCheck`, `ReservationState`, and `PendingRow`. `SerperClient`, `ToolContext`, and `OwnserpHandler` implement `Debug`.
- **Breaking (library users only):** `SerperClient::health` returns `HealthProbe` and `SerperClient::account_probe` returns `AccountProbe`. `HealthProbe`, `AccountProbe`, and `args_key_refusal` are public.
- **Breaking (library users only):** the `ownserp-core` public API is now only what the `ownserp` binary and the crate's own integration tests use. Every other item is private to the crate, and no re-export of a removed name is kept. These names are gone from the crate root:
  - `audit`: `Surface`.
  - `cache`: `CachedBody` and `ResponseCache`.
  - `config`: `KEYRING_SERVICE`, `KEYRING_USER`, `bind_is_loopback`, `default_config_dir`, `default_data_dir`, `keychain_get`, and `mask`.
  - `cost`: `BATCH_MULTIPLIER`, `Endpoint`, `Host`, `usd_for_call`, and `usd_for_credits`.
  - `ledger`: `BudgetView` and `CallStatus`.
  - `projection`: `SearchSections`, `fit_to_budget`, `search_sections`, and `summary_text`.
  - `response`: `BatchEntry`, `BatchOutput`, `CostInfo`, `Envelope`, `ImageItem`, `LedgerHealth`, `LensItem`, `ListOutput`, `LocationItem`, `NewsItem`, `PatentItem`, `PlaceItem`, `ResolveOutput`, `ResolvedLink`, `ReviewItem`, `ScholarItem`, `ScrapeOutput`, `ShoppingItem`, `StatusOutput`, `Suggestion`, `ToolUsage`, `UsageOutput`, and `VideoItem`.
  - `token_store`: `TOKEN_PREFIX` and `TOKEN_STORE_FILE`.
  - `tools`: the `args` module with every argument struct, and `ToolKind`.
  - `types`: `CreditCost`, `LocationQuery`, `MapViewport`, `Preset`, and `TextMode`.
  - `utc`: `parse_rfc3339`.
  - The crate root: `APP_NAME`.
  - Methods and fields of the kept types that neither the binary nor the tests use are private too, such as `CallIdentity::new`, `Ledger::budget_view`, `Ledger::committed_credits`, `Ledger::fault_remedy`, `Settings::allowed_hosts`, `Settings::masked_key`, the fields of `ToolSpec` other than `name` and `title`, and the fields of `LedgerRow` other than `seq`. `default_config_dir`, `CallIdentity::stdio`, `Settings::in_container`, `Settings::profile_path`, `LedgerCheck::next_steps`, `Reservation::credits`, and `ApiKeySource::label` had no caller and are deleted.
- `tools/verify.sh` runs `cargo semver-checks` on `ownserp-core` against its last crates.io release. When that tool fails with `failed to update dependencies`, the gate reports a skipped check, not an API break. The `missing_docs` lint warns, so the gate fails on a public item with no doc comment. `ruff format --check` runs on the Python helpers.
- a tool command that refuses its command line, such as a bad flag value or a missing query, prints an `ownserp.bad_request` error body as JSON on standard error, where it printed clap's text. The exit code stays 2.
- a REST tool call whose body is not empty answers 415 unless it carries `Content-Type: application/json`, and a body with a `Content-Encoding` other than `identity` answers 415 too. An empty body still needs no content type.
- **Breaking:** `ownserp serve` installs or refreshes the agent skill in each client folder under the home folder at startup, over stdio and HTTP, while the auto install switch is on, which it is by default. `ownserp skill auto-install off` stops it.
- reading an unknown MCP resource answers `-32002`.
- **Breaking:** `ownserp_core::Overrides` has the public field `allowed_tools`, so a struct literal of it without `..Default::default()` no longer compiles.
- `--args` combines with the other flags of a tool command. A flag or a bare value given beside it replaces the same field, where the command line was refused before.
- The server instructions are built from the tool registry: the version, one line per enabled tool with its title and price class, the tools that can run as a task, and the rules for cost, untrusted data, and citing URLs.
- An unknown MCP method answers `-32601 Method not found`, and a known method with params of the wrong shape answers `-32602`.
- The summary line ends with the message and next step of the call's notes.
- The skill is rewritten around the work loop, the note codes, the query-shaping arguments, `research`, and every error code a model can act on.
- An `abandoned` ledger row stores a hash of its claim in `args_hash`, so every process reads from the chain which expired claims are already recorded.
- A failure that may already be billed suggests a free `usage` call before `status` in `nextCalls`, and `ownserp.cancelled` and `ownserp.deadline_exceeded` now suggest `usage`.
- `config show`, `audit`, and `token` now warn about removed variables, as `serve`, the tool commands, and `doctor` already did.
- The container image creates group 10001 for the `ownserp` user and runs as `USER 10001:10001`.
- The minimum supported Rust version is now 1.94, needed by the `rten` crates of the passage model.
- Dependencies: `rten`, `rten-tensor`, `rten-text`, and `safetensors` are new, for the passage model.
- TLS uses the `aws-lc-rs` crypto provider of `rustls`, with post-quantum key exchange, in place of the `ring` provider that `rustls` 0.23.48 deprecates. `aws-lc-rs` and `aws-lc-sys` are new.
- Every dependency is on its newest release, and the repository no longer holds a new release back for three days before it can be locked.

### Fixed

- When `serve` cannot write a skills folder, its warning says to fix the folder permissions or to run `ownserp skill auto-install off`, instead of naming `--to`, which `serve` does not take.

- A stdio client that closes its input before `initialize` ends the session cleanly instead of with an error.
- A tool call that panics still writes its audit line, and a progress forwarder that outlives its grace period is stopped.
- `ownserp mcp-config --write --only-if-missing` refuses to keep an entry whose absolute command is no longer an executable file, and names the command that repoints it.
- A switch file that is a folder, or a config folder that is a file, is named with the step to move it away, also before `ownserp skill auto-install on|off` runs.
- `serve` removes passage model downloads that an interrupted sync left more than an hour ago.
- Review page tokens up to 4096 characters are accepted, so a long `nextPageToken` from Google can fetch the next page.
- Space characters such as a no-break space are read as plain spaces in result text.

- `sha256.sum` no longer holds an empty line, and the Homebrew formula names a homepage.
- `scrape` returns the page `title`, which Serper sends under `metadata`.
- Result text in any script keeps the zero-width joiners that script needs, and joined or styled emoji stay whole. Other invisible characters are still removed.
- `fields: full` also returns top-level sections it dropped, such as `scrape` `metadata` and `jsonld`.
- A coordinate or other decimal number keeps every digit Serper sends.
- A batch query given as a broken JSON object or as an array is refused. It was sent, and billed, as the search words.
- When Serper answers no entry for a query in the middle of a `batch`, each other query is billed at its own figure.
- A large `batch` keeps more than 20 results per query when they fit, and unmapped sections are dropped before results or page text.
- A summary says the answer was clipped only when it passed the size limit, and `news` and other tools are no longer marked for search sections they never show.
- `ownserp update` names the installer for a copy the shell or PowerShell installer put there, not `cargo install`.
- `lens` and patent answers keep their second list under `fields: full`.
- A `batch` answer too large for the response keeps every query with its top results. Whole queries, each already billed, were left out from the end.
- `fields: full` returns every field Serper sends for an item and for the knowledge graph, answer box, and related questions. Fields such as review likes and replies, shopping `originalPrice` and `discount`, `videoUrl`, and a patent `pdfUrl` were dropped.
- `scholar` returns `versions`, a count, under `fields: full`. It was read as a list and never arrived.
- A tool command stopped by SIGTERM or SIGHUP keeps its ledger row.
- `/readyz` stays unready while reservations cannot be written.
- A stop during a connect retry is not billed.
- The shutdown flush waits for ledger rows that are being written.
- An HTTP or REST client that hangs up mid-call no longer loses a paid call's ledger row: the call is cancelled and recorded at its estimate.
- A call that passes the server's deadline reports `ownserp.deadline_exceeded`, answered with 504 over REST, instead of `ownserp.cancelled`.
- Shutdown drains: `/readyz` answers `ownserp.shutting_down`, new connections are accepted for 3 seconds, and running calls get up to 10 seconds to finish before they are cancelled.
- A ledger write whose sync failed no longer leaves duplicate rows on the next retry.
- A ledger row that could not be written is counted as lost, and paid calls are refused until its `rows_lost` marker row carries the lost credits into the chain, because the budget cannot be checked before that.
- A reservation whose claim cannot be written to the reservation file gives its held credits back and fails, instead of holding them with no claim.
- After a failed ledger write, the chain is read again before the reservation file is updated or an expired claim is recorded.
- An expired claim is recorded once while the reservation file cannot be rewritten, and the call that records it counts it once, not twice.
- `ownserp audit rotate` records the expired claims of stopped processes into the chain it archives, so the fresh chain does not record them again.
- A ledger opened over a damaged reservation file reads not ready from the start.
- Only temporary key files named exactly `args.key.<pid>-<16 hex digits>` are swept or removed, so a file such as `args.key.old` is kept.
- `ownserp audit remove --yes` and `ownserp audit clear-reservations --yes` run without the ledger lock only when `calls.jsonl` does not exist, and remove nothing when the ledger path exists but cannot be locked.
- A system clock that reads before 1970 records no `abandoned` row and counts every claim as live.
- An unhealthy ledger heals itself: the write is retried at most every 2 seconds, and paid calls and `/readyz` recover once it succeeds.
- A server that stops no longer forks the ledger chain: the final flush keeps the file lock for the whole write.
- `ownserp audit rotate --archive-damaged` refuses a ledger written by a newer ownserp and leaves it in place.
- `batch` no longer carries the read-only and repeat-safe tool hints, because every query spends credits.
- `127.0.0.2` and the rest of `127.0.0.0/8`, `::1`, and IPv4-mapped loopback addresses count as loopback binds.
- Blank lines sent before a request line no longer stop the 10 second header timer.
- On a keep-alive connection the header timer starts again when an answer is flushed, so a connection that then sends nothing closes after the 10 second header window instead of staying open.
- Startup work that touches files or the OS (opening the ledger, loading the arguments key, and loading the TLS roots) runs on a blocking thread instead of the async runtime, and ledger rows still queued at shutdown are written before the process exits, over stdio and HTTP.
- `/readyz` skips the ledger recovery step when the ledger is healthy.
- A reader that closes the output early no longer turns a failed `doctor` or `audit verify` into exit 0.
- Opening a ledger whose first line is blank no longer truncates the line after it. Such a file is refused and left untouched.
- A ledger file shortened in place is read again from the start, where the running process latched a fault that never cleared. A file rewritten in place past the part a process had read is read again from the start too. A shorter file whose chain breaks is refused by name.
- `ownserp audit rotate` trims a partial last line before it verifies and counts the rows, as the next write would.
- `ownserp doctor` lists a ledger with a repairable partial last line as a warning, not a problem, as `audit verify` does.
- For a ledger whose first row was cut short (state `foreign`), `ownserp audit verify` and `ownserp doctor` name `ownserp audit rotate --archive-damaged` as the next step, and that command archives it.
- A paid call whose answer cannot be shaped is recorded at its cost before the error returns, and a ledger write task that is dropped before it runs leaves its row in the queue instead of losing it.
- The heartbeat keeps a process's reservation claim fresh while its queued rows wait to be written, and a flush also removes the claims of calls that have settled.
- The `/readyz` remedy in `/metrics` follows the fault: it names `ownserp audit clear-reservations --yes` for the reservation file and `ownserp audit verify` for the ledger file.
- A refused `args.key` no longer says that removing it starts a new ledger chain: the chain goes on, and only the argument hashes of older rows stop matching new calls.
- A connection to Serper that never opened keeps its transport error, so the error body's `causes` names the DNS, TLS, or connection problem.
- The header timer no longer applies while a request is in flight, so a slow pipelined request is not cut off.
- On Windows the ledger opens for write and seeks to the end before each append, so a partial final line can be trimmed. Not verified on Windows.
- The server now starts when the ledger folder's file system has no hard links.
- Image results carry the source page `link` under every `fields` preset.
- A `batch` query that Serper returns no entry for is listed with an error.
- Tool names in logs and errors drop invisible, bidirectional, and line separator characters.
- The gate now builds the minimum Rust version with that toolchain, where a cargo installed outside rustup was used before.
- An expired claim was recorded again by each process, or after each restart, while the reservation file could not be rewritten, so its credits counted more than once. `ownserp audit rotate` no longer records a claim the chain already holds.
- Replacing or removing the reservation file now syncs its folder, so a crash cannot bring back a settled claim.
- `doctor` labeled a setting `default, after a problem` when a bad variable was ignored and the profile or flag value was used. It now names the source in use, and a value that does not parse names the accepted form, such as `true or false`.
- The message for a missing default ledger folder named `XDG_CONFIG_HOME`, which plays no part there. It now names `XDG_DATA_HOME`, `LOCALAPPDATA`, `--ledger-dir`, and `OWNSERP_LEDGER_DIR`.
- A token store too large to edit told you to run `ownserp token remove`, the command that had just failed. It now names a restore from backup or a fresh store.
- The warning for an emptied token store said a static token still works when none was set.
- `ownserp update` now finds the Homebrew channel through a linked binary and the cargo and npm channels on Windows paths, and reads the Windows installer receipt from `LOCALAPPDATA`. When the latest release cannot be read, it names the releases page.
- The `ownserp.internal_error` remedy for a JSON encoding failure blamed Serper. A redirect or 404 from Serper no longer says to retry, and an unknown tool names `GET /v1/tools` for REST callers.
- A `batch` summary now counts the entries that failed, and a search summary says when links are still Google redirects and names `resolve`.
- A tool command whose final ledger write fails now prints a warning, also under `--quiet`.
- `ownserp skill install` into a folder that cannot be written exits 2 and names `--to`, and `ownserp mcp-config` names `--command` when it cannot read its own path.
- `tools/publish-npm.sh` finishes a rerun when the registry already holds the same tarball and refuses a different one, sends npm's output to stderr, and accepts downloaded release files when HEAD is the release tag.
- `tools/reinstall.sh` exits 1 instead of cargo's 101 when the build fails, and removes temporary binaries a killed run left in the install folder for over an hour. `tools/release.sh` cleans up its temporary files when a version stamp stops halfway, and names the push and delete commands when the tag already exists.

### Security

- The `X-API-KEY` header is marked sensitive, and an upstream error message that echoes the key has it replaced with `[redacted]`.
- A bearer token file must be a regular file, not a link, owned by the running user, owner-only, and at most 64 KiB.
- The arguments key file `args.key` must be owned by the user that runs ownserp. Both owner checks read the effective user id through `rustix`, so on Unix the check always runs.
- Error messages keep only the last part of a file path, Windows and quoted paths included.
- An error body sent to a client cleans `message` and `causes` the same way: control and invisible characters are stripped, URL query strings are dropped, and every absolute path is cut to its file name. A message no longer keeps a query string, a cause no longer keeps a path, and a path after a newline or an invisible character no longer escapes the cut. An unquoted path that holds spaces, such as `/Users/Jane Doe/.local/share/ownserp/ledger/calls.jsonl` or `C:\Program Files (x86)\ownserp\calls.jsonl`, is cut to its file name too. A path is found after any separator character, such as `:`, `,`, `;`, `{`, or a backtick, and a folder name with an apostrophe, a comma, a colon, or an unbalanced bracket no longer keeps part of the path. The cleaner strips hidden characters before it drops URL queries, so a hidden character inside a URL cannot shield its query.
- Ledger and `args.key` errors sent to a client name only the file, such as `calls.jsonl`, not its full path.
- A loopback server that allows a Host that is not a loopback name needs a bearer token and a session budget, because callers beyond this machine reach it.
- `ownserp token create` wipes the random secret bytes, their encoded text, and the printed token text from memory once the token is written to standard output.
- A bearer token with fewer than 10 distinct characters, one that repeats one block, or one with a run of 8 or more consecutive characters is refused as easy to guess.
- The profile file is refused on Unix when the group or other users can write it or another user owns it, because it sets the budget, the token rule, and the bind.
- Every release signs `sha256.sum` with minisign as `sha256.sum.minisig`. The release workflow fails when the `MINISIGN_KEY` secret is missing or does not match `minisign.pub`, so no release ships unsigned checksums.
- The release workflow builds the CycloneDX SBOM before it signs, so `sha256.sum` covers the SBOM and the MCPB bundle. It also lists the shell and PowerShell installers, `ownserp.rb`, and `ownserp-npm-package.tar.gz`, which cargo-dist leaves out.
- The SBOM is built in the x86_64 Linux build leg. The release job, which holds the signing key, runs no built binary: it checks the SBOM's shape and hashes it.
- The release workflow uploads into a draft and refuses a release that is already published, so the files of a published release are never replaced.
- A new `verify-tag` job fails the release unless the tag is an annotated `vX.Y.Z` tag on a commit that is on `main` and the checkout is that commit. The build and release jobs check that their checkout is the same commit, and `gh release create` runs with `--verify-tag`.
- The token that can write the release reaches only the step that runs `gh`, the signing key file is written under `umask 077`, and the release builds restore no shared dependency cache.
- Release binaries are built with `cargo auditable`, so `cargo audit bin` reads the dependency list inside each one. The release build uses cargo-dist 0.34.0.
- The npm tarball is published after the release is signed, so it is not in `sha256.sum`. Its SHA-256 line is attached to the release as `ownserp-npm.sha256`. `tools/publish-npm.sh` prints the line before it publishes and writes it to `dist/ownserp-npm.sha256` before it polls the registry, and it keeps the packed tarball when the registry never shows the new version, so a failed poll cannot lose the only hash.
- `tools/publish-npm.sh` takes the package from the signed `ownserp-npm-package.tar.gz`: it verifies `sha256.sum.minisig` against `minisign.pub`, checks the archive's hash against its line in `sha256.sum`, unpacks it into a fresh temp folder, and packs and publishes with `--ignore-scripts`, so no package script runs while the npm token is in reach.

## [2.4.0] - 2026-10-30

### Added

- `auto_resolve_links` in the profile and its environment variable control whether a search resolves its Google redirect links before answering. It is on by default and free, and a call passes `resolve_links: false` to leave the links as Google sent them.

### Changed

- A search sends its response to `/resolve` before answering, so `link` holds the real destination instead of a `google.com/goto` redirect. The call costs nothing, and the cache holds the resolved links.
- `serper_images` and `serper_videos` take the default freshness window as well. Only `serper_search` did before.

## [2.3.0] - 2026-10-30

### Added

- `default_freshness` in the profile and its environment variable set the window a web search asks for, and `tbs: all` searches every year.

### Changed

- A web search asks Google for the last year by default. Before this, no window was sent, so results came from every year.

## [2.2.0] - 2026-10-30

### Added

- `serper_resolve` turns the `google.com/goto` links a search returns into the real destination URLs at no cost, through Serper's `/resolve` endpoint. When Google has not released a link yet, the response carries `retryAfter` and the same links are sent again after that many seconds.
- Web and image results report `displayedLink` beside each `link`, the readable form Google shows for a `google.com/goto` redirect.

### Changed

- A web search that leaves `num` out asks for 10 results, the size of one Google page, so the count no longer depends on Serper's own default.
- Search tools take `resolve_links`, which sends `resolveLinks` to Serper and skips the top-three link resolution a search now does before answering.
- The catalog budget in the registry test rises from 40 KB to 48 KB, because the tool list gained `serper_resolve`.

## [2.1.0] - 2026-10-30

### Added

- `ownserp update` reports the latest release and the upgrade command for this install channel, and `--json` gives the same answer for scripts.
- `ownserp audit remove --yes` deletes the live ledger, its archives, and the arguments key, and prints each path it removed.
- `ownserp audit rotate --archive-damaged` archives a ledger whose chain is broken, up to the last row that verified, so a fresh chain can start.
- `ownserp audit verify` and `ownserp audit rotate` accept `--profile` and `--ledger-dir`, and every audit message prints the resolved path.
- `serper_session` reports a `ledger` block with `healthy`, `queued`, `lost`, and `creditsStale`, and `liveBalanceError` when the balance probe fails.
- `tools/smoke.sh` probes a deployed server, and the gate now checks suppression recheck dates and the manifest versions.

### Changed

- A paid tool call with no API key is refused before any network call with `serper.auth_missing`, and the cause names an unreadable keychain when that is the reason.
- An exhausted Serper balance reports `serper.credits_exhausted` and names the top-up step, instead of reporting a rate limit.
- The server's own deadline reports `serper.deadline_exceeded` instead of telling the client it cancelled.
- Every HTTP refusal carries the `code`, `message`, and `remedy` object instead of a bare sentence.
- A disabled batch tool reports `serper.tool_disabled` and names `enable_batch`.
- Ledger faults report `serper.ledger_fault`, and the remedy names the repair command.
- Paid tools no longer advertise the read-only hint, and only free tools set `idempotentHint`.
- `ownserp doctor` prints the cause and the fix when a setting cannot be resolved, and reports the credit ceilings, session budget, request timeout, bearer count, and bind.
- The CLI prints an error's remedy after its cause chain.
- `ownserp config set-api-key` says when `SERPER_API_KEY` will take precedence over the key it just stored.
- `ownserp config show` help points at `ownserp doctor` for the full settings report.
- `rmcp` is updated to 3.8.0.

### Fixed

- TLS verification no longer depends on the host trust store. The client trusts the Mozilla root set bundled into the binary and adds the platform roots when they load, so a container without `ca-certificates`, a keychain-less macOS shell, and a static build all verify Serper and the release lookup. Before this, a macOS shell whose keychain chain could not be built failed every handshake with `UnknownIssuer`, and a host with no readable CA bundle failed at client build with `No CA certificates were loaded from the system`.
- A missing or unreadable keychain no longer looks the same to the caller as a key that was never set.
- A truncated search result reports the delivered count and names the next step, and a trimmed batch says how many queries were left out.
- A paid response that fails shaping is cached before shaping, so a retry does not pay Serper again.
- The ledger's shutdown flush takes the file lock and notices a replaced file.
- A failed ledger append keeps its rows for a retry and clears the unhealthy flag on the next successful write.
- A final ledger row that only lost its newline is kept and terminated instead of dropped.
- A ledger row now carries the format version, and a file written by a newer binary is refused by name.
- The budget left in `serper_session` counts queued credits, so it matches what the guard will allow.
- A connection that stays silent for ten seconds is dropped, so an idle socket cannot hold a slot forever.
- The stdio transport cancels an in-flight call on a signal and has a call deadline.
- A Host that carries a trailing dot is refused by one rule instead of two different messages.
- An arguments key that another user can read is refused at startup.

## [2.0.0] - 2026-10-25

### Added

- Two environment variables set the two spending limits, so a container can carry them without a profile.
- `ownserp config show` accepts `--profile` and `--ledger-dir`.
- A knowledge graph, answer box, or people-also-ask object carries a `truncated` marker when one of its text fields was cut.

### Changed

- A call that Serper answers with a 5xx status or a redirect is now recorded at zero credits, because only successful calls are billed. A timeout or a cancel keeps the estimate.
- A lock wait that runs out of time no longer marks the ledger broken for the rest of the process. The call fails with a busy error and the next one tries again.
- An upstream 400 or 422 now reports `serper.bad_request`, and a JSON parse or shaping failure carries its own remedy instead of advice to check disk space.
- `LedgerRow`, `Reservation`, and `ToolTotals` are re-exported from `ownserp-core`.
- The HTTP request deadline follows `request_timeout_secs` and cancels the call so its row is written, and shutdown cancels in-flight work and waits briefly for the ledger.
- A failed connect is recorded at zero credits.
- A scrape keeps its line breaks, headings, lists, and code blocks.
- The result budget shrinks secondary sections before it drops paid results, keeps the largest prefix that fits, and keeps the paging token.
- `hl` accepts regional codes such as `zh-cn` and `pt-br`.
- A connection that sends no header within ten seconds is dropped, so idle sockets cannot hold every connection slot.
- A batch entry that carries an upstream message or status code now reports it instead of showing an empty success.
- Client-facing ledger errors name the file without its full path, and `ownserp doctor` reports a rejected key and exits 1.

### Fixed

- A scholar result's year is now read when Serper sends it as a number, and a review's author is read from `user.name`, which is where the live API puts it. Both fields used to come back empty.
- A cache entry larger than the byte cap no longer empties the cache, and a poisoned cache lock is recovered instead of failing every later call.
- The response cache eviction queue no longer grows without bound when entries are replaced or expire.
- A scrape whose response carries no credit figure is now booked with no actual credits and the 10-credit estimate, instead of recording 2 as if it were the real price.
- A 400 answer that says the balance is empty now reports `serper.rate_limited`, so an agent stops retrying against an exhausted account.
- The API key is trimmed when it is read, so a CRLF from a `.env` file no longer makes every request fail.
- `ownserp audit rotate` re-checks the ledger file after taking its lock, so a rotate that lost the race cannot archive the wrong file, and the rename is made durable.
- A paid call whose row cannot be written waits in a bounded queue and is written on the next append, instead of being lost.
- Dropping a reservation no longer waits on the ledger lock, and a call that is already in the chain no longer holds its share of the budget twice.
- `ownserp audit verify` reports a missing ledger, a damaged tail, and a gap in the sequence instead of passing them.
- The ledger open refuses a symlinked file, and a file that holds something other than a ledger is refused instead of cut to zero bytes.
- Ledger reads and budget reservations no longer run on the async thread.
- The profile version is checked before its keys, an unresolvable default directory is an error, and the keychain error names its cause.
- The bearer scheme is case-insensitive, Host entries compare ports and case, an Origin on a protected route is refused, and a token that can never be sent is refused at startup.
- The release tooling writes the new changelog heading in the right place, runs the strict gate before a tag, fills a draft release before publishing it, syntax-checks every shell file, and passes the tag through the environment.

### Removed

- The repository no longer ships a project `.mcp.json`, so Claude Code does not pick up a server configuration from a checkout of this repository.
- **Breaking:** removed the client-side QPS limit and the HTTP inbound rate limit, so requests to Serper are no longer throttled locally.
- **Breaking:** removed the `--qps` flag and the `qps` and `http_qps` profile keys and environment variables. A profile that still carries either key now fails to load.
- Removed the `QpsLimit`, `PackTier::qps()`, and `CancelledBeforeSend` public items from `ownserp-core`.

## [1.3.1] - 2026-10-25

### Fixed

- A call that was paid for and written to the ledger no longer comes back as an error. The cost object reads the totals this process already holds, so a busy ledger can no longer fail a result whose row was written.
- Ledger reads and budget reservations no longer run on the async thread, so a held ledger lock cannot stall the server's other requests while it waits.
- A call that Serper rejects with a 4xx status, or answers with a rate limit, is now recorded at zero credits instead of the estimate, because nothing was billed.

## [1.3.0] - 2026-10-25

### Changed

- Any number of `ownserp serve` processes on one machine now share one ledger, one hash chain, and one running total. A process holds the file lock only while it reads the rows written since its last call and appends its own row, instead of holding it for as long as it runs.
- `serper_session` reports the credits written by every process, and `session_budget_credits` counts all of them. A credit that another process has reserved but not yet written is invisible to that check, so the budget can be passed by at most the running process count times the per-call credit ceiling.
- `ownserp audit rotate` no longer refuses while a server runs. A running server notices the new file and starts a fresh chain on its next write.
- `args.key` is created by linking a temporary file into place, so several processes starting at once read one key instead of the last one to rename its own.
- **Breaking:** five public items in `ownserp-core` changed name: `usd_for` is now `usd_for_call`, `PackTier::usd_per_thousand` is now `usd_per_1k`, `MapViewport::as_query` is now `as_str`, `NAME` is now `APP_NAME`, and `SerperClient::has_key` is now `has_api_key`. Code that calls those items needs the new names. The ledger file format and the chain hash did not change, so an existing `calls.jsonl` still verifies and keeps growing.

## [1.2.1] - 2026-10-25

### Changed

- The MCPB bundle pins entry timestamps and drops extra zip attributes, so the same inputs produce the same file hash on every build.
- `server.json` lists the npm package, and `tools/publish-npm.sh` sets `mcpName` before packing, so the MCP Registry can check ownership of the published package.
- `RELEASING.md` gives the publish step for every channel: npm, crates.io, the MCP Registry, Homebrew, and the container, with the order each one needs.

### Fixed

- The MCP Registry entry stopped matching its bundle after a release rerun, because the rebuilt zip carried new timestamps and the recorded hash went stale.

## [1.2.0] - 2026-10-24

### Changed

- Release packaging moved to cargo-dist: prebuilt archives for macOS, Linux, and Windows, shell and PowerShell installers, a Homebrew formula that installs the binary, and an npm package that selects the platform archive.
- Releases are built by `.github/workflows/release.yml` on a macOS runner when a `v*` tag is pushed; the workflow attaches every archive, the installers, the formula, the npm package, and the MCPB bundle to the release.
- The Docker example sets the allowed hosts variable, because the image binds `0.0.0.0` and the derived allowlist matches no client Host.

### Fixed

- The tag publish hint no longer references a removed archive variable, so `--tag` exits cleanly after creating the tag.

## [1.1.0] - 2026-10-24

### Changed

- Release tooling: the npm loader stamp comes from the `x86_64-unknown-linux-gnu` archive, the line is verified after writing, and `--tag` refuses unless the pinned digest is committed.
- `tools/verify.sh` names every skipped check, and a strict switch turns a skip into a failure; the release runs that way.
- `cache_max_bytes` is capped at 1 GiB, `request_timeout_secs` must be 1 to 600, and `ledger_dir` must be an absolute path; each is refused at load with a message that names the field.
- The container copies only `.cargo/config.toml`, ignores `.cargo` registry credentials, and reads the healthcheck port from the bind variable.
- The Codex setup example uses `env_vars`, so the API key never enters a command line.

### Fixed

- `serper_reviews` and `serper_lens` reserved the call price twice, so a one-credit call could not fit a one-credit session budget. Each call reserves once now.
- A failed or cancelled call was booked at zero credits even when the request may have reached Serper. It now charges the estimate, so a timeout cannot spend outside the session budget.
- A profile that fails a stat fell back to defaults that carry no spend cap. It is now an error, the file must be regular, and the read is capped at 64 KiB.
- The ledger checks the file type before reading, compares the opened descriptor with the path, and sets permissions through the descriptor, so a symlink or directory swap is refused.
- The ledger lock error names the ledger directory variable as the way to run a second client.
- The HTTP rate limiter runs before the bearer gate, connections are capped at 256, the Host check accepts the HTTP/2 authority, and shutdown joins the server task after the grace period.
- `SerperClient::with_base_url` requires https outside loopback and sends the API key only to a Serper host or a loopback test server.

## [1.0.0] - 2026-10-24

### Added

- `ownserp completions <shell>` prints completions for bash, zsh, fish, elvish, and PowerShell, and `ownserp man` prints the manual page.
- Release archives carry `ownserp.bash`, `_ownserp`, `ownserp.fish`, and `ownserp.1`.
- A network failure carries up to three sanitized causes in the tool error, so a DNS, TLS, or connection failure is visible to the caller.
- The profile carries a `version` key; a newer schema version is refused by name.

### Changed

- `ownserp doctor` exits 1 when no key is configured or when the Serper health probe fails.
- The HTTP transport gives a request body 30 seconds to arrive, so a stalled upload cannot hold a concurrency slot for the full request deadline.
- The ledger releases its lock before fsync, so a slow disk no longer blocks the totals and budget readers.
- `tools/release.sh` splits package and tag: packaging stamps the archive digest into the npm loader, builds every target, and tagging refuses unless that stamp is committed.
- The container image carries a health check against `/healthz`.

## [0.1.5] - 2026-10-24

### Fixed

- On Windows, the profile and ledger use `%APPDATA%\ownserp` and `%LOCALAPPDATA%\ownserp` when `HOME` is unset, instead of the working directory.

## [0.1.4] - 2026-10-24

### Added

- `tools/registry-auth.sh`, which refreshes the GitHub, npm, crates.io, MCP Registry, and ghcr sessions from the environment variables in the shell.
- `serve --no-http` and `serve --no-batch`, so a profile setting can be turned off from the command line.

### Changed

- The container image is public, so an anonymous pull works.
- The MCP Registry entry for 0.1.3 lists the npm package, and the README carries the `mcp-name` marker so a later crate release can list the cargo package too.
- The HTTP request deadline is 120 seconds, down from 300.
- The HTTP transport rejects any request that carries an `Origin` header and answers a missing or bad bearer token with `WWW-Authenticate: Bearer`.
- A loopback bind accepts `localhost`, `127.0.0.1`, and `::1` as the Host, and the allowed hosts variable is resolved with the rest of the settings instead of read at serve time.
- The archive and the container image are built with the `dist` profile.
- `tools/release.sh --prepare` stamps the `ownserp-core` requirement, the README install version, the npm package and loader, and the Dockerfile label, and it verifies `Cargo.lock` and every other stamp before it reports success.
- A 5xx response is still retried within the attempt cap, on the rule that a failed call is not billed; the 0.1.3 note that described connect-only retries is superseded.
- The container image installs the CA bundle, so outbound TLS uses the system trust store.
- A retry backoff ends as soon as the client cancels.
- The USD rate must be finite and non-negative.
- `--version` answers under every subcommand.

### Fixed

- A ledger whose last line is valid JSON but has no newline no longer breaks the hash chain on the next start.
- A failed ledger append stops further paid calls until the ledger is repaired.
- A failed upstream call records zero credits instead of its estimate.
- A batch response that is not an array is an error instead of an empty success.
- `serper_locations` applies the result budget.
- The cache charges per-entry overhead against its byte cap and stores the response without copying it.
- An oversized `queries` array is refused before it is parsed.
- A missing explicit `--profile` is an error instead of silently dropping the budget.
- `config set-api-key` caps its stdin read and refuses a terminal, so a typed key is never echoed.
- `audit verify --file` reports a missing ledger instead of verifying zero rows.
- A URL is normalized before it is sent upstream.
- Logs on a pipe or in a file carry no ANSI escapes.
- The `.sha256` file names its archive, so `sha256sum -c` verifies it.
- The npm package ships both license texts.

### Security

- `args.key` must be a regular file, and it is written through a temporary file before it is renamed into place.
- The HTTP transport enforces Origin validation and serves legacy protocol clients statelessly instead of failing the handshake.

## [0.1.3] - 2026-10-24

### Added

- `serper_health`, a free tool that reports the status of the Serper API.

### Changed

- The npm loader pins the archive SHA-256 inside the published package, accepts redirects only to GitHub release hosts, downloads with a deadline, and extracts into a temporary directory before moving the binary into place.
- The batch tool takes one rate-limit permit per query, and a query whose response cannot be read now carries an error marker instead of an empty result.
- A retry covers a failed connect only. A timeout can follow a request the upstream already billed, so it is reported instead of repeated.
- The upstream client refuses a redirect, so the API key cannot follow one to another host.

### Fixed

- A cache hit no longer adds the reported credits to the session totals.
- An upstream body is cached only after it projects cleanly, so a malformed body is not replayed for the life of the entry.
- The cache subtracts the bytes of a replaced entry, so its byte cap stays accurate.
- Health and balance bodies read through the 4 MiB cap.
- The result budget shrinks nested strings and arrays and keeps the essential fields when a result still passes the cap.
- Patents results read the `organic` array that Serper returns.
- Actual credits from every response are recorded in the cost object and the ledger.
- Places and maps return `fid` and `placeId`, so a review lookup can follow a result, and maps reads `phoneNumber`.
- Shopping returns rating and product id, scholar returns the pdf link and cluster id, patents returns inventor, language, publication date, and figures, lens returns the image, and images and videos return the missing media fields.
- The public documentation carries no personal branch prefix or npm username.
- The ledger reads a line with a byte cap, refuses to write an oversized row, syncs each row to disk, sets owner-only permissions when the directory and file are created, and logs an append failure instead of failing a call that already spent credits.
- An unreadable or wrong-length `args.key` stops the server with a message instead of being replaced silently.
- The HTTP server holds at most 128 requests at once, gives each one a 300 second deadline, rate-limits before the bearer check, and compares tokens by digest.
- The commit hook fails when the secret scanner is missing, and both gates use the same `.gitleaks.toml`.
- A URL query in an error message is redacted before it reaches a log or a tool error.
- The sanitizer also strips line and paragraph separators, the variation selector supplement, and the Unicode fillers, and a cleaned key collision keeps the first value.
- The one-line text summary caps its title and page token, so it cannot pass the result budget.
- The release script verifies that every version stamp landed and cleans its temporary files.
- The npm token setup checks the new token before replacing the working one.
- `.dockerignore` excludes environment and key files.
- The reinstall script swaps the binary by rename, so an interrupted install leaves the previous copy in place.

## [0.1.2] - 2026-10-24

### Fixed

- The `ownserp` crate description starts with OwnSERP, so crates.io shows the product name.
- The secret scan reads source files only and skips build output, so the gate cannot fail on a generated file.

### Added

- An npm loader, `@devops-infinity/ownserp`, that downloads the pinned Linux x86_64 binary, checks it against the published SHA-256, and runs it.
- A project `.mcp.json` that starts the server with the key from the client environment.
- A Linux MCPB bundle on the release page.

### Changed

- `server.json` lists the cargo and npm packages, so the MCP Registry publishes both.

## [0.1.1] - 2026-10-24

### Changed

- The annotated release tag and the release command hint carry the OwnSERP label.

## [0.1.0] - 2026-10-24

### Added

- MCP server over stdio and Streamable HTTP, speaking 2026-07-28 and 2025-11-25.
- Fifteen default tools covering search, images, news, places, maps, videos, shopping, scholar, patents, autocomplete, reviews, lens, scrape, locations, and session statistics.
- `serper_search_batch`, behind the `enable_batch` setting, with up to 100 queries per call at three times the single price.
- Field presets `minimal`, `standard`, and `full`, with compact serialization and a 256 KiB result budget.
- A per-call cost object, a hash-chained ledger, and `ownserp audit verify`.
- A per-call credit ceiling, a session budget, a client-side QPS limit, and retry with backoff for transient failures.
- A response cache with a TTL and a byte cap, off by default.
- Structured errors with stable `serper.*` codes and a remedy line.
- A binary CLI with `serve`, `doctor`, `config`, and `audit` commands.
- An exclusive ledger lock, owner-only ledger permissions, a per-line size cap, and a keyed arguments hash.
- Refusal of an unknown or disabled tool call, and reservation of the worst known credit cost before a call.
- Retries that pass through the local rate limiter, and upstream error text that is sanitized and capped.
- Security headers on every response, host validation on every protected route, and a 32-character minimum bearer token.
- The OwnSERP label in the CLI name and version line, the MCP server identity, the README, the release title, the bundle display name, the image labels, and both crate descriptions.
- The `search-api` keyword, which replaces `model-context-protocol` because crates.io rejects a keyword above 20 characters.
- The workspace README in both packages, so crates.io renders it.
- A registry manifest, a bundle manifest, and a Dockerfile.

[Unreleased]: https://github.com/devops-infinity/ownserp/compare/v10.0.1...HEAD
[10.0.1]: https://github.com/devops-infinity/ownserp/compare/v10.0.0...v10.0.1
[10.0.0]: https://github.com/devops-infinity/ownserp/compare/v9.0.1...v10.0.0
[9.0.1]: https://github.com/devops-infinity/ownserp/compare/v9.0.0...v9.0.1
[9.0.0]: https://github.com/devops-infinity/ownserp/compare/v8.0.0...v9.0.0
[8.0.0]: https://github.com/devops-infinity/ownserp/compare/v7.0.1...v8.0.0
[7.0.1]: https://github.com/devops-infinity/ownserp/compare/v7.0.0...v7.0.1
[7.0.0]: https://github.com/devops-infinity/ownserp/compare/v6.0.0...v7.0.0
[6.0.0]: https://github.com/devops-infinity/ownserp/compare/v5.0.0...v6.0.0
[5.0.0]: https://github.com/devops-infinity/ownserp/compare/v4.0.0...v5.0.0
[4.0.0]: https://github.com/devops-infinity/ownserp/compare/v3.0.0...v4.0.0
[3.0.0]: https://github.com/devops-infinity/ownserp/compare/v2.4.0...v3.0.0
[2.4.0]: https://github.com/devops-infinity/ownserp/compare/v2.3.0...v2.4.0
[2.3.0]: https://github.com/devops-infinity/ownserp/compare/v2.2.0...v2.3.0
[2.2.0]: https://github.com/devops-infinity/ownserp/compare/v2.1.0...v2.2.0
[2.1.0]: https://github.com/devops-infinity/ownserp/compare/v2.0.0...v2.1.0
[2.0.0]: https://github.com/devops-infinity/ownserp/compare/v1.3.1...v2.0.0
[1.3.1]: https://github.com/devops-infinity/ownserp/compare/v1.3.0...v1.3.1
[1.3.0]: https://github.com/devops-infinity/ownserp/compare/v1.2.1...v1.3.0
[1.2.1]: https://github.com/devops-infinity/ownserp/compare/v1.2.0...v1.2.1
[1.2.0]: https://github.com/devops-infinity/ownserp/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/devops-infinity/ownserp/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/devops-infinity/ownserp/compare/v0.1.5...v1.0.0
[0.1.5]: https://github.com/devops-infinity/ownserp/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/devops-infinity/ownserp/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/devops-infinity/ownserp/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/devops-infinity/ownserp/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/devops-infinity/ownserp/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/devops-infinity/ownserp/releases/tag/v0.1.0
