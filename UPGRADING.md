# Upgrading OwnSERP

This page holds the steps to move to this release from 2.4.0 or older. Each change that breaks a client, a script, a deployment, or a configuration has a section with what it was, what it is now, and what to change. `CHANGELOG.md` lists every change, including the ones that need no step.

## Before you start

- Install the new binary through the channel you used before. `ownserp update` prints the command for this install.
- Stop every running `ownserp serve` and restart it after the install, because a running process keeps the version it started with.
- Run `ownserp doctor` once with your usual environment. Its warnings section names every old `OWN_SERPER_*` variable and `SERPER_USD_PER_1K` that is still set, and its problems section names anything `serve` would refuse.
- Read the sections below for the surfaces you use: MCP clients and their allowlists, HTTP deployments, scripts that read exit codes, containers, and the ledger.

## Tool names

Before: every tool name started with `serper_`.

After: the tools have plain names, and a call to an old name is refused with `ownserp.tool_not_found`.

- Search tools:
  - `serper_search` is now `search`.
  - `serper_images` is now `images`.
  - `serper_news` is now `news`.
  - `serper_places` is now `places`.
  - `serper_maps` is now `maps`.
  - `serper_videos` is now `videos`.
  - `serper_shopping` is now `shopping`.
  - `serper_scholar` is now `scholar`.
  - `serper_patents` is now `patents`.
  - `serper_autocomplete` is now `autocomplete`.
  - `serper_reviews` is now `reviews`.
  - `serper_lens` is now `lens`.
  - `serper_search_batch` is now `batch`.
- Page and link tools:
  - `serper_scrape` is now `scrape`.
  - `serper_resolve` is now `resolve`.
  - `serper_locations` is now `locations`.
- Free status tools:
  - `serper_health` is now `status`.
  - `serper_session` is now `usage`.

Fix: change every prompt, script, and agent instruction that names a tool. A model that reads `tools/list` picks up the new names by itself.

## Client allowlists

Before: a client that allows tools by name listed entries such as `mcp__ownserp__serper_search`.

After: the entry follows the new tool name, such as `mcp__ownserp__search`, `mcp__ownserp__scrape`, and `mcp__ownserp__usage`.

Fix: rewrite every allow or deny entry in the client's settings, for example in Claude Code's `permissions.allow`, with the names from the list above. An entry with an old name matches nothing, so the client asks for approval again or blocks the call.

## Error codes

Before: every error code started with `serper.`, such as `serper.budget_refused`.

After: every code starts with `ownserp.`, such as `ownserp.budget_refused`, and the part after the dot is unchanged. New codes: `ownserp.unauthorized`, `ownserp.auth_rate_limited`, `ownserp.host_refused`, `ownserp.origin_refused`, `ownserp.busy`, `ownserp.shutting_down`, and `ownserp.update_rate_limited`. A file system failure on the ledger or the reservation file during a call, such as a full disk or a refused permission, now reports `ownserp.ledger_fault` (REST status 503) where it reported `serper.internal_error`, and the message names the step that failed.

Fix: change every script, retry rule, and parser that matches a code. An alert that watched `internal_error` for a full disk under the ledger watches `ownserp.ledger_fault` instead.

## Environment variables

Before: the server read `OWN_SERPER_*` variables and `SERPER_USD_PER_1K`.

After: the old names are ignored. A spending cap set through `OWN_SERPER_PER_CALL_CREDIT_CEILING` or `OWN_SERPER_SESSION_BUDGET_CREDITS` stops applying until it is renamed, so the server spends with no cap. `serve`, the tool commands, and `doctor` print one warning line that names each old variable still set, `SERPER_USD_PER_1K` included, and its new name.

- Server settings:
  - `OWN_SERPER_PROFILE` is now `OWNSERP_PROFILE`.
  - `OWN_SERPER_BIND` is now `OWNSERP_BIND`.
  - `OWN_SERPER_BEARER_TOKENS` is now `OWNSERP_BEARER_TOKENS`, in the new `name:token` form.
  - `OWN_SERPER_ALLOWED_HOSTS` is now `OWNSERP_ALLOWED_HOSTS`.
  - `OWN_SERPER_CACHE_TTL_SECS` is now `OWNSERP_CACHE_TTL_SECS`.
  - `OWN_SERPER_LEDGER_DIR` is now `OWNSERP_LEDGER_DIR`.
  - `OWN_SERPER_PER_CALL_CREDIT_CEILING` is now `OWNSERP_PER_CALL_CREDIT_CEILING`.
  - `OWN_SERPER_SESSION_BUDGET_CREDITS` is now `OWNSERP_SESSION_BUDGET_CREDITS`.
  - `OWN_SERPER_DEFAULT_FRESHNESS` is now `OWNSERP_DEFAULT_FRESHNESS`.
  - `OWN_SERPER_AUTO_RESOLVE_LINKS` is now `OWNSERP_AUTO_RESOLVE_LINKS`.
  - `OWN_SERPER_LOG_FORMAT` is now `OWNSERP_LOG_FORMAT`.
  - `OWN_SERPER_IN_CONTAINER` is now `OWNSERP_IN_CONTAINER`.
  - `SERPER_USD_PER_1K` is now `OWNSERP_USD_PER_1K`.
- Script settings:
  - `OWN_SERPER_STRICT_GATE` is now `OWNSERP_STRICT_GATE`.
  - `OWN_SERPER_INSTALL_DIR` is now `OWNSERP_INSTALL_DIR`.
  - `OWN_SERPER_ALLOW_PARTIAL` is now `OWNSERP_ALLOW_PARTIAL`.
  - `OWN_SERPER_STALE_DAYS` is now `OWNSERP_STALE_DAYS`.
  - `OWN_SERPER_PROTOCOL_VERSION` is now `OWNSERP_PROTOCOL_VERSION`.

`SERPER_API_KEY` keeps its name.

An `OWNSERP_*` variable or `SERPER_API_KEY` that holds bytes that are not UTF-8 was read as unset before. Now every command that reads settings, `doctor` and the `audit` commands included, refuses to run with `ownserp.config_error`: `<name> holds bytes that are not UTF-8, so ownserp cannot read it; set it again as UTF-8 text or unset it`. The message names the variable and never prints its value.

Fix: rename every variable in shell profiles, client env blocks, service units, Compose files, and CI settings, then run `ownserp doctor` and confirm the warnings section names no old variable and the spending caps show the `environment` source.

## Arguments

Before: some tool arguments were snake_case.

After: every argument is camelCase, and an old name is refused as an unknown field with `ownserp.bad_request`.

- Search tools: `resolve_links` is now `resolveLinks`, and `result_text` is now `resultText`.
- `reviews`: `next_page_token` is now `nextPageToken`, `sort_by` is now `sortBy`, and `topic_id` is now `topicId`. `placeId` keeps its name.
- `scrape`: `include_markdown` is now `includeMarkdown`, `include_images` is now `includeImages`, `include_links` is now `includeLinks`, and `include_videos` is now `includeVideos`.
- `lens` and `batch`: `result_text` is now `resultText`.

Fix: change every stored request body, prompt example, and script that sends an old name.

## Bearer tokens

Before: `OWN_SERPER_BEARER_TOKENS` held bare tokens.

After: every token is a named `name:token` entry, such as `ci:` followed by the output of `openssl rand -base64 48`. The name is 1 to 32 characters of `a-z`, `0-9`, `_`, and `-`, and it labels the caller in the audit log and in `/metrics`. The token is at least 32 printable ASCII characters with at least 10 distinct characters. A bare token, a token shorter than 32 characters, a token with fewer than 10 distinct characters, a repeated name, or one token under two names is refused at start, and the message names the entry: `bearer token <name> has fewer than 10 distinct characters, so it is easy to guess; generate one with openssl rand -base64 48`. The client still sends only the token part, as `Authorization: Bearer <token>`. Tokens can also come from an owner-only file named by `--bearer-token-file` or `OWNSERP_BEARER_TOKEN_FILE`, which replaces the variable.

Fix: prefix each existing token with a name, for example `OWNSERP_BEARER_TOKENS="ci:<old token>"`, and leave the clients as they are when the old token passes both rules. Replace a token that is shorter than 32 characters or has fewer than 10 distinct characters with `ci:$(openssl rand -base64 48)`, and give its clients the new token part. Run `ownserp doctor --http --bind <your bind>` to confirm the server would start.

## Spending cap and token for a reachable server

Before: `serve --http` on a bind beyond loopback, such as `0.0.0.0:8777`, started without a spending cap and only logged the warning `spending is not capped`. A loopback bind behind a reverse proxy, with a public name in the allowed hosts, started without a token and without a cap.

After: `serve --http` refuses to start with `ownserp.config_error` unless it has a bearer token and `session_budget_credits` whenever callers beyond this machine can reach it:

- a bind beyond loopback, where the message reads `bind <address> reaches beyond this machine, so the server needs a spending cap`;
- a loopback bind with `trusted_proxies` set, where it reads `OWNSERP_TRUSTED_PROXIES names the trusted proxy <range>, so callers beyond this machine reach the server through it`;
- a loopback bind with an `allowed_hosts` entry that is not `localhost`, an address in `127.0.0.0/8`, or `[::1]`, where it reads `OWNSERP_ALLOWED_HOSTS names the host <host>, so callers beyond this machine reach the server by that name`.

The message names the profile key instead when the profile set it, and it names both limits. The container image binds `0.0.0.0:8777`, so an image started without `OWNSERP_SESSION_BUDGET_CREDITS` exits at once. `per_call_credit_ceiling` stays optional, and `ownserp doctor --http` warns when it is missing on such a server. When several startup checks fail, the error now names every one, separated by semicolons, instead of the first one only. A plain loopback bind still runs uncapped with the warning.

The warning itself changed. It now reads `spending is not capped; set session_budget_credits to cap what all callers spend together, because per_call_credit_ceiling alone caps only one call`, and a `per_call_credit_ceiling` alone no longer silences it.

Fix: set a bearer token, the most credits all callers may spend together, and a per-call ceiling too:

- Environment: `OWNSERP_SESSION_BUDGET_CREDITS=5000` and `OWNSERP_PER_CALL_CREDIT_CEILING=100`.
- Profile: `session_budget_credits = 5000` and `per_call_credit_ceiling = 100`.
- Container: add `-e OWNSERP_SESSION_BUDGET_CREDITS=5000` to `docker run`, or the same variable to the Compose `environment` block.
- Behind a reverse proxy on loopback: add the same budget and a bearer token, even when the server ran without them before.
- A monitor or script that matched the old warning text matches the new one.

Then run `ownserp doctor --http --bind <your bind>` and confirm it prints `problems: none`.

## Probes

Before: `/readyz` needed the bearer token whenever one was set, and its 503 body carried the full error.

After: `/readyz` and the new `/startupz` need no token. `/readyz` answers `ready`, or 503 with a minimal problem body that carries only the code: `ownserp.auth_missing`, `ownserp.ledger_fault`, or `ownserp.shutting_down`. The detail goes to the log and to `/metrics`, which still needs a token. During a shutdown `/readyz` answers 503 for about 3 seconds before the server stops accepting connections.

Fix: drop the Authorization header from readiness probes. A monitor that read the cause from the `/readyz` body reads `readiness.problem` from `/metrics` instead.

## Lockout

Before: failed authentication was limited to 5 attempts per second.

After: 5 wrong tokens within 60 seconds lock that client address for 30 seconds, answered with `ownserp.auth_rate_limited` and `Retry-After`. IPv6 clients are counted per /64. While the lock lasts, the server compares at most one bearer token per second from that address. A correct token on that request is still admitted, and every other request in that second gets the same 429 without its token being checked, so a real caller that shares a locked address may wait a second or two. Behind a proxy every client shares the proxy's address unless the proxy is listed in `OWNSERP_TRUSTED_PROXIES`.

Fix: list your reverse proxy in `OWNSERP_TRUSTED_PROXIES`, so one client's mistakes do not lock every client. List the proxy's own address or a narrow range: an IPv4 range wider than `/8` or an IPv6 range wider than `/16`, such as `0.0.0.0/0` or `fd00::/8`, is refused at start. A trusted proxy also makes the server need a bearer token and a session budget; see Spending cap and token for a reachable server. A client that retries on a 429 should honor `Retry-After` rather than retry at once.

## Rate limit

Before: an HTTP caller could send requests as fast as the 128 in-flight slots allowed.

After: each caller, named by its bearer token or by its client address when no token is set, may send `rate_limit_per_minute` requests a minute over REST and MCP, 600 by default, with a burst of one tenth of the rate and at least 10. A request over it gets 429 with `ownserp.rate_limited` and a `Retry-After` header. The open probes, `/metrics`, and stdio are not limited. Without tokens, every local client shares the one bucket of the loopback address.

Fix: a client that sends more than 10 requests a second, such as a tight loop over `usage` or `status`, should wait for `Retry-After` on a 429. To let such a client through, raise `OWNSERP_RATE_LIMIT_PER_MINUTE` or the `rate_limit_per_minute` profile key, up to 100000, or set it to 0 to turn the limit off, and restart the server.

## Exit codes

Before: every command exited 0 on success, 1 on any failure, and 2 on a usage error.

After: the code follows the error class.

- `0`: success.
- `1`: other failures, such as `ownserp.config_error` or `ownserp.ledger_fault`.
- `2`: a usage error, `ownserp.bad_request`, `ownserp.tool_not_found`, or `ownserp.tool_disabled`. These refusals also exit 2, where they exited 1 before:
  - `ownserp config set-api-key` when standard input is a terminal, or when the key is empty, longer than 512 characters, holds whitespace or a control character, or is not UTF-8.
  - `ownserp audit remove` without `--yes` when there are files to delete. It lists them first and deletes nothing.
- `3`: `ownserp.auth_missing` or `ownserp.auth_failed`. `ownserp doctor` exits 3 with no key or a rejected key.
- `4`: `ownserp.budget_refused`, `ownserp.credits_exhausted`, `ownserp.rate_limited`, `ownserp.auth_rate_limited`, or `ownserp.update_rate_limited`. The three rate limits share this code, so `ownserp update` exits 4 when GitHub declines the lookup.
- `5`: `ownserp.upstream_failed` or `ownserp.deadline_exceeded`. `ownserp doctor` exits 5 when api.serper.dev/health does not answer.
- `130`: `ownserp.cancelled`.

Fix: a script that treats any non-zero code as one failure keeps working. A script that checks for exactly `1` after `ownserp doctor` checks for `1`, `3`, or `5`. A script that checks for `1` after `config set-api-key` or a dry `audit remove` checks for `2`. A script that retries `ownserp update` on `1` retries on `4`.

## The arguments key file

Before: the arguments key lived beside the ledger directory, at `~/.local/share/ownserp/args.key` for the default ledger.

After: it lives inside the ledger directory, at `<ledger dir>/args.key`, such as `~/.local/share/ownserp/ledger/args.key`. The old file is not read. The first start writes a new key, so a new key starts a fresh correlation space: argument hashes written from now on do not match the hashes in older rows, and two calls with the same arguments match only within one key. The hash chain does not use the key and stays valid. `ownserp audit remove --yes` now deletes this key with the ledger.

Fix: after the upgrade, delete the old `args.key` beside the ledger directory, for example `rm ~/.local/share/ownserp/args.key`. Keep a copy only if you need to compare argument hashes in older rows.

## The ledger directory

Before: any ledger directory was accepted.

After: a ledger directory that its group or other users can write is refused at start, and the message carries the `chmod go-w` fix. The default directory is made owner-only (0700) on each start.

Fix: run `chmod go-w` on a custom `ledger_dir` or `OWNSERP_LEDGER_DIR`, or move it to a folder only you can write.

## The ledger

The ledger format did not change. Older rows keep the old tool names, such as `serper_search`, and the new rows use the new names, such as `search`. The hash chain stays valid across the boundary, `ownserp audit verify` passes, and the session budget keeps counting every credit in the chain.

Optional: run `ownserp audit rotate` before the first start of the new version to archive the old rows and begin a fresh chain with only new tool names. This also starts the session budget again at zero.

## The session budget across processes

Before: each process counted only its own reserved credits, so several processes on one ledger could each pass the budget check at the same moment and spend past `session_budget_credits`.

After: each process writes the credits it holds to `calls.reservations.jsonl` in the ledger folder, under the ledger lock, and a reservation counts the chain total plus every live claim of the other processes. The budget is stricter: a call that passed before can now be refused with `ownserp.budget_refused` while other processes hold credits.

- The refusal message names its cause right after `budget refused: `: `per-call ceiling: `, `ledger chain spent: `, `held by this process: `, or `held by other processes: `. It then splits the credits `already spent or reserved in this ledger chain` into recorded credits, credits held in this process, and credits held by other processes, and for the last cause it names the seconds until the soonest claim of another process expires. The remedy says whether the caller can act or only the operator can. The per-call ceiling is checked against the reservation, so a `scrape` is checked at 10 credits although it usually costs 2.
- A claim not renewed for 600 seconds, or dated that far ahead of the clock, is written into the ledger chain as one row with tool `abandoned` and status `error:ownserp.abandoned` for its credits. The credits of a killed process stay counted until `ownserp audit rotate`; they no longer come back after 10 minutes.
- A row that could not be written leaves one marker row with tool `ledger`, 0 credits, and status `error:ownserp.rows_lost`.
- `usage` and the `budgetRemaining` field of `/metrics` subtract the claims of other processes, and `/metrics` adds `ledger.reservations`, `ledger.budgetHeldHere`, and `ledger.budgetHeldElsewhere`.
- A damaged reservation file refuses paid calls with `ownserp.ledger_fault`. `ownserp audit verify` and `ownserp doctor` report it, and `ownserp audit verify` exits 1 for it. The new `ownserp audit clear-reservations --yes` deletes it under the ledger lock. `ownserp audit rotate` leaves the file in place, and `ownserp audit remove --yes` deletes it.

Fix: none for a single process. When several servers or commands share one ledger, size `session_budget_credits` for all of them together, or give each its own `OWNSERP_LEDGER_DIR`. Run every process that shares a ledger at this version, because an older process neither writes nor reads the file. A script that lists or backs up the ledger folder sees `calls.reservations.jsonl`, and `calls.reservations.jsonl.tmp` while it is rewritten; neither needs a backup. A script that sums the credits of `calls.jsonl` counts `abandoned` rows as spent, and a script that reads the tool of each row expects the tools `abandoned` and `ledger`. A script that parsed the budget refusal for the text at its end reads the cause after `budget refused: ` instead.

## Upstream failures that may have been billed

Before: every upstream status from 300 up was recorded at 0 credits, and a 502, a 504, and every other 5xx but 501 answered `isRetryable: true`.

After: only a redirect and a 400, 401, 403, 404, 422, 429, 500, or 503 status are recorded at 0 credits. Any other status, such as a 408 or a 502 or 504 from a gateway in front of Serper, is recorded at the estimate, counts against `session_budget_credits`, and answers `isRetryable: false` with a remedy that says the call may already have been billed.

Fix: a client or script that retried a 502 or 504 because `isRetryable` was `true` calls `usage` first and decides whether to pay for a second attempt. Size `session_budget_credits` with room for failed calls that count as spent, and expect `calls.jsonl` rows with status `error:ownserp.upstream_failed` and `credits_actual` of `null` for those statuses.

## The resolve tool

Before: `serper_resolve` sent any `http` or `https` link to Serper.

After: `resolve` accepts only `https://www.google.com/goto?...` and `https://google.com/goto?...` links and refuses any other with `ownserp.bad_request`.

Fix: send only the redirect links a search returned.

## Containers

Before: the image kept the ledger in the container's home folder, so it was lost with the container.

After: the image keeps the ledger at `/var/lib/ownserp/ledger` inside a `/var/lib/ownserp` volume owned by uid 10001, sets `OWNSERP_BIND` and `OWNSERP_IN_CONTAINER`, and its health check calls the open `/readyz`.

Fix: mount a named volume, such as `-v ownserp-data:/var/lib/ownserp`, so spend history and the session budget survive a restart. A bind-mounted host folder must be owned by uid 10001 and must not be writable by its group or by other users. Rename the `OWN_SERPER_*` variables in the run command, give `OWNSERP_BEARER_TOKENS` the `name:token` form, and set `OWNSERP_SESSION_BUDGET_CREDITS`, because the image binds `0.0.0.0:8777` and refuses to start without it. See Spending cap beyond loopback.

## The ownserp-core Rust API

This section matters only to code that depends on the `ownserp-core` crate. The command line, the tools, and the ledger do not change with it.

Before: the public enums could be matched without a wildcard arm, several ledger and cache methods returned a `Result`, `Error` converted from `std::io::Error`, `serde_json::Error`, and `url::ParseError`, `Error::ConnectFailed` held a `message: String`, and `Metrics::count_error` and `Metrics::count_tool_call` were public.

After: the public enums are `#[non_exhaustive]`, `args::BatchKind` included, `Ledger::pending`, `Ledger::path`, and `ResponseCache::get` return plain values, `ScrapeContent`, `Metrics::begin_call`, `Metrics::count_error`, and `Metrics::count_tool_call` are no longer public, and the three `From` impls on `Error` are gone. `Error::ConnectFailed` holds `source`, the transport error, and `Error::connect_failed(error)` builds it. `CHANGELOG.md` lists each item.

Fix: add a `_` arm to every `match` on an `ownserp-core` enum, drop the `?` or `.unwrap()` after the three methods, and build an `Error` variant by hand where `?` used to convert one of the three error types. Replace `Error::ConnectFailed { message }` with `Error::connect_failed(source)`, and match it as `Error::ConnectFailed { .. }`. `OwnserpHandler` counts calls and errors itself, so drop direct calls to the two `Metrics` methods.

## Verify the upgrade

1. Run `ownserp --version` and confirm the version you installed.
2. Run `ownserp doctor` and confirm it prints `problems: none` and names no old variable under warnings. The `spending is not capped` warning stays until you set `session_budget_credits`; a `per_call_credit_ceiling` alone does not clear it. For an HTTP server that callers beyond this machine reach, through its bind, a trusted proxy, or a public allowed host, run `ownserp doctor --http --bind <your bind>`: a missing token or `session_budget_credits` shows as a problem there, not a warning.
3. Run `ownserp audit verify` and confirm the chain verifies and no reservation file check failed.
4. Run one call: `ownserp search "rust async" --summary`.
5. For an HTTP deployment, run `tools/smoke.sh <base url>` with `OWNSERP_BEARER_TOKENS` or `OWNSERP_BEARER_TOKEN_FILE` set to the same tokens the server uses.

## Roll back

Stop `ownserp serve`, install the earlier release through the same channel, and start it again. The ledger needs no step: the format did not change, and the earlier release reads rows with either tool name. Before you start it:

- Rename the environment variables back to `OWN_SERPER_*` and `SERPER_USD_PER_1K`, and write the bearer tokens without their names.
- Put the earlier `args.key` back beside the ledger directory if you kept it. Without it the earlier release writes another new key there.
- Restore the clients' tool names, allowlists, argument names, and error codes.
- Give `/readyz` probes the bearer token again.
