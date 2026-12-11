# Upgrading OwnSERP

This page holds the steps to move to this release from 3.0.0 or older. The section Settings that only the profile sets applies to every upgrade, and the sections after it apply to an upgrade from 2.4.0 or older. Each change that breaks a client, a script, a deployment, or a configuration has a section with what it was, what it is now, and what to change. `CHANGELOG.md` lists every change, including the ones that need no step.

## Before you start

- Install the new binary through the channel you used before. `ownserp update` prints the command for this install.
- Stop every running `ownserp serve` and restart it after the install, because a running process keeps the version it started with.
- Run `ownserp doctor` once with your usual environment. Its warnings section names every variable that 3.0.0 or this release removed and that is still set, and its problems section names anything `serve` would refuse. A variable from before 3.0.0 is not named and has no effect: give it the `OWNSERP_` prefix, or, for a setting listed under Settings that only the profile sets, move its value into the profile.
- Read the sections below for the surfaces you use: MCP clients and their allowlists, HTTP deployments, scripts that read exit codes, containers, and the ledger.

## Settings that only the profile sets

This change is breaking.

Before: 13 settings could come from an `OWNSERP_*` environment variable.

After: the binary no longer reads these variables. Each setting comes from its profile key, or from its flag where one exists:

- `OWNSERP_PACK` is now the `pack` profile key, or `--pack`.
- `OWNSERP_USD_PER_1K` is now the `usd_per_1k` profile key.
- `OWNSERP_CACHE_TTL_SECS` is now the `cache_ttl_secs` profile key, or `--cache-ttl`.
- `OWNSERP_CACHE_MAX_BYTES` is now the `cache_max_bytes` profile key.
- `OWNSERP_PER_CALL_CREDIT_CEILING` is now the `per_call_credit_ceiling` profile key.
- `OWNSERP_SESSION_BUDGET_CREDITS` is now the `session_budget_credits` profile key.
- `OWNSERP_RATE_LIMIT_PER_MINUTE` is now the `rate_limit_per_minute` profile key.
- `OWNSERP_ENABLE_BATCH` is now the `enable_batch` profile key, or `--enable-batch` and `--no-batch`.
- `OWNSERP_ALLOWED_TOOLS` is now the `allowed_tools` profile key, a list of strings, or `--allowed-tools`.
- `OWNSERP_DEFAULT_FRESHNESS` is now the `default_freshness` profile key.
- `OWNSERP_AUTO_RESOLVE_LINKS` is now the `auto_resolve_links` profile key.
- `OWNSERP_REQUEST_TIMEOUT_SECS` is now the `request_timeout_secs` profile key.
- `OWNSERP_REQUIRE_TOKEN` is now the `require_token` profile key.

A process that still sets one of them prints one warning line, such as `ignored removed variables: OWNSERP_CACHE_TTL_SECS is now the cache_ttl_secs profile key`, and the value has no effect. A spending cap set through the environment stops applying, so a reachable HTTP server refuses to start until the profile sets `session_budget_credits`, and a loopback server runs uncapped. A server kept open with `OWNSERP_REQUIRE_TOKEN=false` refuses to start until the profile sets `require_token = false`.

The environment keeps `SERPER_API_KEY`, `OWNSERP_PROFILE`, `OWNSERP_BIND`, `OWNSERP_LEDGER_DIR`, `OWNSERP_TOKEN_STORE`, `OWNSERP_BEARER_TOKENS`, `OWNSERP_BEARER_TOKEN_FILE`, `OWNSERP_ALLOWED_HOSTS`, `OWNSERP_IN_CONTAINER`, and `OWNSERP_LOG_FORMAT`. A setting resolves in this order: the flag, then the environment for those names, then the profile, then the default.

Fix: move each value into the profile file, `profile.toml` in the config folder or the file `OWNSERP_PROFILE` names, and delete the variable from shell profiles, client env blocks, service units, Compose files, and container run commands:

```toml
session_budget_credits = 5000
per_call_credit_ceiling = 100
```

On Linux and macOS the profile must be owned by the user that runs ownserp or by root, and its group and other users must not be able to write it. For the container, write the profile onto the data volume and name it with `OWNSERP_PROFILE`:

```sh
docker run --rm -v ownserp-data:/var/lib/ownserp --entrypoint sh \
  ghcr.io/devops-infinity/ownserp:latest \
  -c 'printf "session_budget_credits = 5000\nper_call_credit_ceiling = 100\n" > /var/lib/ownserp/profile.toml'
```

Then add `-e OWNSERP_PROFILE=/var/lib/ownserp/profile.toml` to the server's `docker run` in place of the old variables. Run `ownserp doctor` and confirm the warnings section names no removed variable and each moved setting shows the `profile` source.

The scripts under `tools/` changed the same way. They no longer read `OWNSERP_INSTALL_DIR`, `OWNSERP_STALE_DAYS`, or `OWNSERP_STRICT_GATE`:

- `OWNSERP_INSTALL_DIR=<path>` is now `--dir <path>` on `tools/install-local.sh`, `tools/reinstall.sh`, and `tools/release.sh --package`.
- `OWNSERP_STALE_DAYS=<n>` is now `--stale-days <n>` on `tools/install-local.sh` and `tools/reinstall.sh`.
- `OWNSERP_STRICT_GATE=1` is now `tools/verify.sh --strict`.

Fix: pass the flag in every script, alias, or note that set one of these variables.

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

## serve installs the skill

Before: the server wrote no file outside its ledger and config folders.

After: `ownserp serve`, over stdio and HTTP, installs or refreshes the skill at startup in the user skills folder of each client whose folder exists under the home folder: `.claude`, `.agents` or `.codex`, and `.commandcode`. It replaces a copy that differs from this build, keeps a copy a newer build wrote, and never stops the server on a failure.

Fix: when you keep your own edited copy of the skill there, run `ownserp skill auto-install off` once before you start the new server. `ownserp skill auto-install status` shows the switch, and `ownserp doctor` shows each copy.

## The Overrides struct of ownserp-core

Only code that depends on the `ownserp-core` crate needs this step.

Before: `Overrides` had no `allowed_tools` field.

After: it has the public field `allowed_tools: Option<Vec<String>>`.

Fix: build `Overrides` with `..Default::default()` or `..Overrides::default()` after the fields you set, or set `allowed_tools: None`.

## Error codes

Before: every error code started with `serper.`, such as `serper.budget_refused`.

After: every code starts with `ownserp.`, such as `ownserp.budget_refused`, and the part after the dot is unchanged. New codes: `ownserp.unauthorized`, `ownserp.auth_rate_limited`, `ownserp.host_refused`, `ownserp.origin_refused`, `ownserp.busy`, `ownserp.shutting_down`, `ownserp.token_store_unreadable`, and `ownserp.update_rate_limited`. A file system failure on the ledger or the reservation file during a call, such as a full disk or a refused permission, now reports `ownserp.ledger_fault` (REST status 503) where it reported `serper.internal_error`, and the message names the step that failed.

Fix: change every script, retry rule, and parser that matches a code. An alert that watched `internal_error` for a full disk under the ledger watches `ownserp.ledger_fault` instead.

This change is breaking too: a `batch` call with no API key now answers `ownserp.auth_missing`, where it answered `ownserp.auth_failed`. A rule that matched `auth_failed` to catch a missing key on `batch` matches `ownserp.auth_missing`.

## Environment variables

Before: an `OWNSERP_*` variable or `SERPER_API_KEY` that holds bytes that are not UTF-8 was read as unset.

After: every command that reads settings, `doctor` and the `audit` commands included, refuses to run with `ownserp.config_error`: `<name> holds bytes that are not UTF-8, so ownserp cannot read it; set it again as UTF-8 text or unset it`. The same holds for the folder variables `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `APPDATA`, and `LOCALAPPDATA`. The message names the variable and never prints its value.

Fix: set the variable again as UTF-8 text or unset it, then run `ownserp doctor` and confirm its problems section is empty.

## Proxies

Before: 2.4.0 sent its calls to Serper and GitHub through the proxy that `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, or the system proxy settings named, except for the hosts in `NO_PROXY`. Builds from this release cycle before this change also read `X-Forwarded-For` from the peers listed in `OWNSERP_TRUSTED_PROXIES` or the `trusted_proxies` profile key.

After: every connection is direct. Outbound calls ignore the proxy variables, their lowercase forms, and the system proxy settings, so a host that reaches the internet only through a proxy can no longer reach Serper. `X-Forwarded-For` is never read, and the client address is always the TCP peer address. `OWNSERP_TRUSTED_PROXIES` is ignored, and `serve`, the tool commands, `config`, `audit`, `token`, and `doctor` print a warning that names it: `OWNSERP_TRUSTED_PROXIES is removed with no replacement`. A profile with a `trusted_proxies` key is refused with `ownserp.config_error`: `profile <path> sets trusted_proxies, which is removed because the server reads each client address from its own TCP connection; delete the key`. The removed-variables warning now starts `ignored removed variables:` instead of `ignored renamed variables:`.

Fix:

- Give the host that runs ownserp a direct route to `google.serper.dev`, `scrape.serper.dev`, and `api.serper.dev`, and to `api.github.com` for `ownserp update`, such as a firewall rule that allows outbound HTTPS to them.
- Unset `OWNSERP_TRUSTED_PROXIES`, and delete the `trusted_proxies` line from the profile.
- Take the proxy out from in front of the server, and let clients connect straight to its `host:port`. Bind it to loopback, or to a private network address that only trusted clients reach, list any hostname clients use in `OWNSERP_ALLOWED_HOSTS`, and point each client at `http://<address>:8777/mcp`. Use the private IP address itself in that URL: `ownserp mcp-config --url` and `tools/smoke.sh` send a token over plain `http://` only to a loopback address or a private IP literal, never to a hostname other than `localhost`. The server speaks plain HTTP, so keep the port off the public internet.
- A monitor that matched `ignored renamed variables:` matches `ignored removed variables:`.
- Run `ownserp doctor --http --bind <your bind>` and confirm that it lists no problem and no removed variable.

## Arguments

Before: some tool arguments were snake_case.

After: every argument is camelCase, and an old name is refused as an unknown field with `ownserp.bad_request`.

- Search tools: `resolve_links` is now `resolveLinks`, and `result_text` is now `resultText`.
- `reviews`: `next_page_token` is now `nextPageToken`, `sort_by` is now `sortBy`, and `topic_id` is now `topicId`. `placeId` keeps its name.
- `scrape`: `include_markdown` is now `includeMarkdown`, `include_images` is now `includeImages`, `include_links` is now `includeLinks`, and `include_videos` is now `includeVideos`.
- `lens` and `batch`: `result_text` is now `resultText`.

Fix: change every stored request body, prompt example, and script that sends an old name.

This change is breaking too: `autocomplete` takes only `q`, `gl`, `hl`, `resolveLinks`, `fields`, and `resultText`. Any other argument is refused with `ownserp.bad_request`, `tbs` included, even `all`. Fix: remove every other argument from stored `autocomplete` calls.

## Country and language

This change is breaking.

Before: a call without `gl` and `hl` sent neither, so Serper and Google picked the country and language.

After: every tool that takes `gl` and `hl`, each `batch` query included, sends `gl=us` and `hl=en` when the call does not set them. Pass `gl` and `hl` on any call that needs another country or language.

## Result counts

This change is breaking.

Before: a result count below 10 was sent to Serper as the call set it.

After: on `search`, `images`, `news`, `videos`, `places`, `maps`, `shopping`, `scholar`, `patents`, and each `batch` query, a `num` below 10 is sent as 10, because Serper charges the same for any count up to 10. `page` then counts in steps of 10. `reviews` is not raised.

Fix: a caller that wants fewer results keeps the first ones from the answer. A caller that paged with a smaller count works out its page numbers in steps of 10.

## Scrape videos

This change is breaking.

Before: `scrape` listed `videos` as strings and dropped any other entry.

After: each entry is a string or an object, and the output schema allows any item.

Fix: a client that assumes strings must check the type.

## Scrape page text and metadata

This change is breaking.

Before: `scrape` passed Serper's Markdown and its `images` and `links` lists through as sent, and `fields: full` added Serper's raw `metadata` map.

After: the Markdown is tidied, with links made absolute and free of tracking parameters, and with images left out unless `includeImages` is `true` or `fields` is `full`. `images` and `links` hold each `http` or `https` address once. `metadata` is the page-facts object under `fields: standard` and `full`, and the raw meta tags sit in `metadata.tags` under `fields: full`.

Fix: a client that read `metadata["og:title"]` or another raw tag reads `metadata.tags["og:title"]` under `fields: full`, or the matching page fact, such as `metadata.description`. A client that needs the images inside the Markdown sends `includeImages: true`. A client that counted characters of the raw Markdown reads `outline` for section offsets.

## Bearer tokens

Before: the bearer tokens variable held bare tokens.

After: every token is a named `name:token` entry, such as `ci:` followed by the output of `openssl rand -base64 48`. The name is 1 to 32 characters of `a-z`, `0-9`, `_`, and `-`, and it labels the caller in the audit log and in `/metrics`. The token is at least 32 printable ASCII characters with at least 10 distinct characters. A bare token, a token shorter than 32 characters, a token with fewer than 10 distinct characters, a token that repeats one block, a token with a run of 8 or more consecutive characters such as `abcdefgh` or `87654321`, a repeated name, or one token under two names is refused at start, and the message names the entry, such as `bearer token <name> has fewer than 10 distinct characters, so it is easy to guess; generate one with openssl rand -base64 48`. The client still sends only the token part, as `Authorization: Bearer <token>`. Tokens can also come from an owner-only file named by `--bearer-token-file` or `OWNSERP_BEARER_TOKEN_FILE`, which replaces the variable.

Fix: prefix each existing token with a name, for example `OWNSERP_BEARER_TOKENS="ci:<old token>"`, and leave the clients as they are when the old token passes every rule. Replace a token that is short, has fewer than 10 distinct characters, repeats one block, or holds such a run with `ci:$(openssl rand -base64 48)`, and give its clients the new token part. Run `ownserp doctor --http --bind <your bind>` to confirm the server would start.

## Spending cap and token for a reachable server

Before: `serve --http` on a bind beyond loopback, such as `0.0.0.0:8777`, started without a spending cap and only logged the warning `spending is not capped`. A loopback bind with a public name in the allowed hosts started without a token and without a cap.

After: `serve --http` refuses to start with `ownserp.config_error` unless it has a bearer token and `session_budget_credits` whenever callers beyond this machine can reach it:

- a bind beyond loopback, where the message reads `bind <address> reaches beyond this machine, so the server needs a spending cap`;
- a loopback bind with an `allowed_hosts` entry that is not `localhost`, an address in `127.0.0.0/8`, or `[::1]`, where it reads `OWNSERP_ALLOWED_HOSTS names the host <host>, so callers beyond this machine reach the server by that name`.

The message names the profile key instead when the profile set it, and it names both limits. The container image binds `0.0.0.0:8777`, so an image started without the `session_budget_credits` profile key exits at once. `per_call_credit_ceiling` stays optional, and `ownserp doctor --http` warns when it is missing on such a server. When several startup checks fail, the error now names every one, separated by semicolons, instead of the first one only. A plain loopback bind still runs uncapped with the warning.

The warning itself changed. It now reads `spending is not capped; set session_budget_credits to cap what all callers spend together, because per_call_credit_ceiling alone caps only one call`, and a `per_call_credit_ceiling` alone no longer silences it.

Fix: set a bearer token, the most credits all callers may spend together, and a per-call ceiling too:

- Profile: `session_budget_credits = 5000` and `per_call_credit_ceiling = 100`.
- Container: write the two keys into a profile on the data volume and pass `-e OWNSERP_PROFILE=/var/lib/ownserp/profile.toml`, as Settings that only the profile sets shows.
- A loopback bind with an outside name in `OWNSERP_ALLOWED_HOSTS`: add the same budget and a bearer token, even when the server ran without them before.
- A monitor or script that matched the old warning text matches the new one.

Then run `ownserp doctor --http --bind <your bind>` and confirm it prints `problems: none`.

## A bearer token is required by default

This change is breaking.

Before: `serve --http` on a plain loopback bind, such as the default `127.0.0.1:8777`, started without a bearer token and logged a warning that anything that could reach the port could spend credits.

After: `require_token` is on by default, so `serve --http` refuses to start on every bind, loopback included, when no token is usable. It counts the active tokens in the new token store and the static tokens in `OWNSERP_BEARER_TOKENS` or the bearer token file. The refusal is `ownserp.config_error` and reads `require_token is on by default and no usable bearer token is configured; create one with ownserp token create <name>, or set OWNSERP_BEARER_TOKENS, OWNSERP_BEARER_TOKEN_FILE, or serve --bearer-token-file; to serve HTTP without a token on purpose, set require_token = false in the profile; the stdio transport needs no token`. A client that sends no token, or an expired or revoked one, gets `401` with `ownserp.unauthorized`. Stdio is unchanged.

Fix: create a token and give it to every HTTP client.

```sh
ownserp token create laptop
```

The command prints the token once; the store keeps only its hash. Set it in the client as `Authorization: Bearer <token>`, or as `OWNSERP_BEARER_TOKEN` for an entry from `ownserp mcp-config --url`. For a container, create it on the data volume first: `docker run --rm -v ownserp-data:/var/lib/ownserp ghcr.io/devops-infinity/ownserp:latest token create docker`. Static tokens in `OWNSERP_BEARER_TOKENS` or a token file keep working.

To keep a loopback server open on purpose, set `require_token = false` in the profile. The server then starts with a warning, and `ownserp doctor` warns too. A bind beyond loopback or an outside allowed host still needs a token.

This change is breaking: such an open server requires a token once a token store file exists but cannot be read, and keeps requiring one until it restarts. Fix: repair or remove the file that `ownserp doctor` names, then restart the server.

## Probes

Before: `/readyz` needed the bearer token whenever one was set, and its 503 body carried the full error.

After: `/readyz` and the new `/startupz` need no token. `/readyz` answers `ready`, or 503 with a minimal problem body that carries only the code: `ownserp.auth_missing`, `ownserp.ledger_fault`, `ownserp.token_store_unreadable`, or `ownserp.shutting_down`. The detail goes to the log and to `/metrics`, which still needs a token. During a shutdown `/readyz` answers 503 for about 3 seconds before the server stops accepting connections.

Fix: drop the Authorization header from readiness probes. A monitor that read the cause from the `/readyz` body reads `readiness.problem` from `/metrics` instead, and a monitor that matches a fixed list of readiness codes adds `ownserp.token_store_unreadable`.

## Lockout

Before: failed authentication was limited to 5 attempts per second.

After: 5 wrong tokens within 60 seconds lock that client address for 30 seconds, answered with `ownserp.auth_rate_limited` and `Retry-After`. IPv6 clients are counted per /64. While the lock lasts, a correct token is admitted at once; only a wrong or missing token gets the 429. Wrong guesses are counted, logged at most once a minute, and do not extend the lock. The client address is always the TCP peer address of the connection.

Fix: let clients connect straight to the server, so each one is counted by its own address; see Proxies. A client that retries on a 429 should honor `Retry-After` rather than retry at once.

This change is breaking too: a lockout answer's `retryAfterSecs` is the real wait, the same number as `Retry-After`, not `1`. Fix: a client that assumed a one second wait reads the value and waits that long.

## HTTP routes and the OpenAPI document

These changes are breaking.

- `/v1/` answers 404 with `ownserp.tool_not_found` and no longer reaches the MCP endpoint. Fix: point an MCP client that used `/v1/` at `/mcp`.
- In `/v1/openapi.json`, `isRetryable` is a required member of a problem body, and the 401, 405, 429, and 503 answers point to new response components. Fix: generate any client from the document again.
- A 405 on `/healthz`, `/startupz`, `/readyz`, or `/metrics` now has a problem body with `ownserp.bad_request`. Fix: a monitor that expected an empty body reads the status code instead.

## Rate limit

Before: an HTTP caller could send requests as fast as the 128 in-flight slots allowed.

After: each caller, named by its bearer token or by its client address when no token is set, may send `rate_limit_per_minute` requests a minute over REST and MCP, 600 by default, with a burst of one tenth of the rate and at least 10. A request over it gets 429 with `ownserp.rate_limited` and a `Retry-After` header. The open probes, `/metrics`, and stdio are not limited. Without tokens, every local client shares the one bucket of the loopback address.

Fix: a client that sends more than 10 requests a second, such as a tight loop over `usage` or `status`, should wait for `Retry-After` on a 429. To let such a client through, raise the `rate_limit_per_minute` profile key, up to 100000, or set it to 0 to turn the limit off, and restart the server.

## Request body size

This change is breaking.

Before: a request body over 1 MiB that carried no `Content-Length` header answered 400.

After: it answers 413, on the MCP endpoint and under `/v1`.

Fix: a client or monitor that treated 400 as the answer to an oversized body treats 413 that way.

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
- `5`: `ownserp.upstream_failed` or `ownserp.deadline_exceeded`. `ownserp doctor` exits 5 when api.serper.dev/health does not answer or answers with a status that is not a success. A GitHub answer that `ownserp update` cannot use, a 400, 401, or 422 included, reports `ownserp.upstream_failed` and exits 5.
- `130`, `143`, or `129`: `ownserp.cancelled`, for Ctrl-C, SIGTERM, or SIGHUP on a tool command.

Fix: a script that treats any non-zero code as one failure keeps working. A script that checks for exactly `1` after `ownserp doctor` checks for `1`, `3`, or `5`. A script that checks for `1` after `config set-api-key` or a dry `audit remove` checks for `2`. A script that retries `ownserp update` on `1` retries on `4` or `5`.

This change is breaking too: a tool command stopped by SIGTERM or SIGHUP now exits with 143 or 129 and an error body, where the signal killed it before. `nohup ownserp <tool>` now cancels the call on SIGHUP. Fix: a supervisor or script that checked for death by signal checks for exit code 143 or 129. A job that must outlive its terminal runs in a session that does not send it SIGHUP.

## The API key

This change is breaking.

Before: a malformed key in the OS keychain, or a key with a non-ASCII character, did not stop settings load.

After: a malformed keychain key fails settings load with `ownserp.config_error`, and a non-ASCII key is refused at load.

Fix: copy the key from https://serper.dev/api-keys again, then store it with `ownserp config set-api-key` or set `SERPER_API_KEY`.

## Status and doctor output

This change is breaking for a script that reads the text.

Before: a failed `status` call and the probe lines of `ownserp doctor` used other wording.

After: a failed `status` call reads `api.serper.dev/health answered <status>` or `api.serper.dev/health did not answer: <reason>`. The probe lines of `ownserp doctor` start with `upstream status:` and `account balance:`, and some name the HTTP status or the reason.

Fix: match the error `code` or the exit code instead of the text, or read `ownserp doctor --json`.

## The arguments key file

Before: the arguments key lived beside the ledger directory, at `~/.local/share/ownserp/args.key` for the default ledger.

After: it lives inside the ledger directory, at `<ledger dir>/args.key`, such as `~/.local/share/ownserp/ledger/args.key`. The old file is not read. The first start writes a new key, so a new key starts a fresh correlation space: argument hashes written from now on do not match the hashes in older rows, and two calls with the same arguments match only within one key. The hash chain does not use the key and stays valid. `ownserp audit remove --yes` now deletes this key with the ledger.

Fix: after the upgrade, delete the old `args.key` beside the ledger directory, for example `rm ~/.local/share/ownserp/args.key`. Keep a copy only if you need to compare argument hashes in older rows.

This change is breaking too: `ownserp audit remove` deletes one more file, `args.key.lock`. Fix: a script that matches the exact list of `would remove` or removed files allows for it.

## The ledger directory

Before: any ledger directory was accepted.

After: a ledger directory that its group or other users can write is refused at start, and the message carries the `chmod go-w` fix. The default directory is made owner-only (0700) on each start.

Fix: run `chmod go-w` on a custom `ledger_dir` or `OWNSERP_LEDGER_DIR`, or move it to a folder only you can write.

## The profile file

Before: any readable profile file was read.

After: on Linux and macOS the profile is refused at start with `ownserp.config_error` when the group or other users can write it, or when its owner is neither the user that runs ownserp nor root. The message names the file and the fix: `is writable by the group or other users, who could change its budget, token rule, and bind; run chmod 644 or chmod 600 on it`, or `is owned by another user, who could change its budget, token rule, and bind; chown it to the user that runs ownserp`. A symbolic link is followed, and the file it points at is checked.

Fix: run `chmod go-w` on the profile, or `chmod 644` or `chmod 600`, and `chown` it to the user that runs ownserp. A profile mounted into the container must belong to uid 10001 or root. Run `ownserp doctor` to confirm.

## Allowed hosts

This change is breaking.

Before: an `allowed_hosts` entry that was not a host or `host:port` did not stop the start.

After: an entry in `OWNSERP_ALLOWED_HOSTS` or the profile that carries a scheme, a path, a wildcard, a user name, or a bad port, or that is an IPv6 address without brackets, stops `serve` (stdio too), `config show`, and the tool commands with `ownserp.config_error`.

Fix: write each entry as a host or `host:port`, such as `api.example.com`, `api.example.com:443`, or `[::1]:8777`, then run `ownserp doctor`.

## The ledger

The ledger format did not change. Older rows keep the old tool names, such as `serper_search`, and the new rows use the new names, such as `search`. The hash chain stays valid across the boundary, `ownserp audit verify` passes, and the session budget keeps counting every credit in the chain.

Optional: run `ownserp audit rotate` before the first start of the new version to archive the old rows and begin a fresh chain with only new tool names. This also starts the session budget again at zero.

## The session budget across processes

Before: each process counted only its own reserved credits, so several processes on one ledger could each pass the budget check at the same moment and spend past `session_budget_credits`.

After: each process writes the credits it holds to `calls.reservations.jsonl` in the ledger folder, under the ledger lock, and a reservation counts the chain total plus every claim of the other processes, live or expired. The budget is stricter: a call that passed before can now be refused with `ownserp.budget_refused` while other processes hold credits.

- The refusal message names its cause right after `budget refused: `: `per-call ceiling: `, `ledger chain spent: `, `held by this process: `, or `held by other processes: `. It then splits the credits `already spent or reserved in this ledger chain` into `<n> recorded or expired`, credits held in this process, and credits held by other processes, and for the last cause it names the seconds until the soonest claim of another process expires. For a spent chain it also names the credits in abandoned rows, expired claims, and marker rows, and its remedy says that only `ownserp audit rotate` clears abandoned rows. The remedy says whether the caller can act or only the operator can. The per-call ceiling is checked against the reservation, so a `scrape` is checked at 10 credits although it usually costs 2.
- A claim not renewed for 600 seconds, or dated that far ahead of the clock, is written into the ledger chain as one row with tool `abandoned` and status `error:ownserp.abandoned` for its credits. The credits of a killed process stay counted until `ownserp audit rotate`; they no longer come back after 10 minutes. `ownserp audit rotate` records the expired claims into the chain it archives and keeps the live claims.
- A row that could not be written leaves one marker row with tool `ledger`, status `error:ownserp.rows_lost`, and the credits of the lost rows. Paid calls are refused and the ledger reads not ready until that marker is written; then they resume with no restart.
- The `calls` count of `usage` and `/metrics` leaves out `abandoned` and marker rows, while `credits` and `perTool` still include them.
- `usage` and the `budgetRemaining` field of `/metrics` subtract the claims of other processes, and `/metrics` adds `ledger.reservations`, `ledger.budgetHeldHere`, and `ledger.budgetHeldElsewhere`.
- A damaged reservation file refuses paid calls with `ownserp.ledger_fault`. `ownserp audit verify` and `ownserp doctor` report it, and `ownserp audit verify` exits 1 for it. The new `ownserp audit clear-reservations --yes` deletes it under the ledger lock. Its `--json` output has one shape with or without `--yes`: `removed`, `wouldRemove`, `note`, and `claims`. `ownserp audit rotate` keeps the live claims in the file, and `ownserp audit remove --yes` deletes it.

Fix: none for a single process. When several servers or commands share one ledger, size `session_budget_credits` for all of them together, or give each its own `OWNSERP_LEDGER_DIR`. Run every process that shares a ledger at this version, because an older process neither writes nor reads the file. A script that lists or backs up the ledger folder sees `calls.reservations.jsonl`, and `calls.reservations.jsonl.tmp` while it is rewritten; neither needs a backup. A script that sums the credits of `calls.jsonl` counts `abandoned` and `ledger` marker rows as spent, and a script that reads the tool of each row expects the tools `abandoned` and `ledger`. A script that counts calls from `usage` gets real calls only; it sums `perTool` to include the bookkeeping rows. A script that parsed the budget refusal for the text at its end reads the cause after `budget refused: ` instead, and reads `recorded or expired` for the first figure in the parentheses. A script that reads `clear-reservations --json` reads `removed` and `wouldRemove` as lists in both runs, and `note` as `null` until files are removed.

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

After: the image keeps the ledger at `/var/lib/ownserp/ledger` and the token store at `/var/lib/ownserp/tokens.json` inside a `/var/lib/ownserp` volume owned by uid 10001, sets `OWNSERP_BIND`, `OWNSERP_TOKEN_STORE`, and `OWNSERP_IN_CONTAINER`, and its health check calls the open `/readyz`.

Fix: mount a named volume, such as `-v ownserp-data:/var/lib/ownserp`, so spend history and the session budget survive a restart. A bind-mounted host folder must be owned by uid 10001 and must not be writable by its group or by other users. Give `OWNSERP_BEARER_TOKENS` the `name:token` form, and set the `session_budget_credits` profile key, because the image binds `0.0.0.0:8777` and refuses to start without it. See Spending cap and token for a reachable server. Instead of `OWNSERP_BEARER_TOKENS`, you can run `token create <name>` in a one-off container that mounts the same volume.

## The MCPB bundle

This change is breaking.

Before: the bundle stored the API key under the `user_config` key `serper_api_key`.

After: the key is `api_key`, so the host does not carry the stored value over.

Fix: after you install the new bundle, enter the API key again.

## The ownserp-core Rust API

This section matters only to code that depends on the `ownserp-core` crate. The command line, the tools, and the ledger do not change with it.

Before: the public enums could be matched without a wildcard arm, several ledger and cache methods returned a `Result`, `Error` converted from `std::io::Error`, `serde_json::Error`, and `url::ParseError`, `Error::ConnectFailed` held a `message: String`, and `Metrics::count_error` and `Metrics::count_tool_call` were public. The crate root also exported the cost table, the response cache, the result types, the `args` module, and other items that only the crate itself calls.

After: the public API is only what the `ownserp` binary and the crate's integration tests use, and every other item is private to the crate. The public enums are `#[non_exhaustive]`, `Ledger::pending` and `Ledger::path` return plain values, `ScrapeContent`, `Metrics::begin_call`, `Metrics::count_error`, and `Metrics::count_tool_call` are no longer public, and the three `From` impls on `Error` are gone. `Error::ConnectFailed` holds `source`, the transport error, and `Error::connect_failed(error)` builds it. `CHANGELOG.md` lists each item, every removed name included.

Fix: add a `_` arm to every `match` on an `ownserp-core` enum, drop the `?` or `.unwrap()` after the three methods, and build an `Error` variant by hand where `?` used to convert one of the three error types. Replace `Error::ConnectFailed { message }` with `Error::connect_failed(source)`, and match it as `Error::ConnectFailed { .. }`. `OwnserpHandler` counts calls and errors itself, so drop direct calls to the two `Metrics` methods. Code that used a removed name calls the `ownserp` command line or the REST API instead, or keeps its own copy of the item.

The probes and the update check changed too, and this is breaking. `SerperClient::health` returns `HealthProbe` and `SerperClient::account_probe` returns `AccountProbe`. `HealthProbe`, `AccountProbe`, and `args_key_refusal` are public. A GitHub answer that `check_for_update` cannot use is returned as `Error::Refused`.

Fix: match the `HealthProbe` and `AccountProbe` variants, with a `_` arm, and read the `code()` of an update error instead of matching an `Error::Upstream` variant.

## Releasing (maintainers)

This section matters only to a maintainer or a fork that cuts releases. Users of the binary need no step.

Before: the release workflow built any pushed `v*` tag, the release token was set for the whole release job, `MINISIGN_KEY` was a repository secret, the build jobs restored a shared dependency cache, `tools/release.sh --package` signed `sha256.sum` before it built the MCPB bundle, and `tools/publish-npm.sh` published the package that cargo-dist left in `target/distrib`.

After:

- A first job, `verify-tag`, fails the run unless the tag matches `vX.Y.Z`, is an annotated tag, and points at a commit on `main`, and the checkout is that commit. The build and release jobs check that their checkout is the same commit, and `gh release create` runs with `--verify-tag`.
- Only the step that runs `gh` gets the token that can write the release. The signing step writes the key file under `umask 077`. The build jobs restore no dependency cache.
- The release job runs in the `release` environment and reads `MINISIGN_KEY` from it, so it waits for a reviewer after the builds.
- `tools/release.sh --package` builds the MCPB bundle, lists it in `sha256.sum`, and then signs the list, as the workflow does.
- `tools/publish-npm.sh` takes the package from the signed `dist/ownserp-npm-package.tar.gz`. It verifies `dist/sha256.sum.minisig` against `minisign.pub`, checks the archive's hash against `dist/sha256.sum`, unpacks it into a fresh temp folder, and packs and publishes with `--ignore-scripts`. It needs `minisign` on the machine.

Fix: create the `release` environment with a required reviewer and the tag rule `v*`, move `MINISIGN_KEY` into it, and delete the repository secret, as `RELEASING.md` describes under GitHub settings the release needs. Install `minisign` (`brew install minisign`). Before `tools/publish-npm.sh`, download `ownserp-npm-package.tar.gz`, `sha256.sum`, and `sha256.sum.minisig` from the release into `dist/` with `gh release download vX.Y.Z --pattern ... --dir dist --clobber`. Create tags only with `tools/release.sh --tag`, which makes an annotated tag.

## Scripts under tools

This section matters only to someone who runs the scripts under `tools/`. Each change here is breaking for a caller that relied on the old pass.

Before: these cases did not stop the script.

After:

- The gate fails on any `deny.toml` ignore that has no `by YYYY-MM-DD` recheck date, a plain string entry included.
- The release workflow and `tools/release.sh --package` fail when `ownserp-installer.sh`, `ownserp-installer.ps1`, `ownserp.rb`, or `ownserp-npm-package.tar.gz` is missing.
- `tools/reinstall.sh` and `tools/release.sh --package` fail when the new binary cannot run `--version`, and leave the installed copy in place.
- A script that requires a clean tree fails when `git status` itself fails.
- `tools/install-hooks.sh --remove` fails when git cannot unset `core.hooksPath`.

Fix: add a recheck date to each ignore's `reason`, which needs the table form of the entry. For the other cases, clear the cause the script names and run it again.

## Research coverage

- The `research` verdict counts independent origins, the registrable domains of the sources, instead of hosts, so `docs.python.org` and `wiki.python.org` count once. Coverage adds `independentOrigins`, `readOrigins`, and `newestDate`; sources add `publishedAt`, `dateSource`, and `mirrorOf`. Fix: a client that checked `coverage.hosts` against 3 reads `assessment.verdict` instead, and cites the first source of a `mirrorOf` pair.

## REST and HTTP answers

Every change here is breaking for a client or a probe that read the old answer.

- `GET /v1/tools` answers `{"data": [...], "meta": {"count": N}}`. Fix: read `data`, not `tools`.
- `GET /v1/capabilities` carries no `version`. Fix: read the version from `GET /v1/openapi.json` (`info.version`) or the MCP `serverInfo`.
- A POST argument error answers 422 with `errors[].pointer`, and a bad query parameter answers 400 with `errors[].parameter`. Fix: treat 422 like 400, and read the field from `errors`.
- `X-Request-Id` is a UUIDv7, and a client id is kept only when it is a UUID. A problem's `instance` is `urn:uuid:<id>`. Fix: send a UUID when you need your own id back, and match `instance` as a URN.
- A malformed or repeated `Authorization` header answers 400, and a 401 for a sent token carries `error="invalid_token"`. Fix: send exactly one `Authorization: Bearer <token>` header.
- While the token store is unreadable, a store token answers 503 `ownserp.token_store_unreadable` with `Retry-After`. Fix: retry after that wait, as for any 503.
- A request with `Sec-Fetch-Site` other than `same-origin` or `none` is refused with 403. Fix: call the server from a program, not from a web page.
- An `MCP-Protocol-Version` the server does not serve answers 400 with `supportedVersions`. Fix: send one of those versions, or let the MCP client library pick it.
- A call whose hold alone passes `creditsPerDay` answers 403 `ownserp.caller_refused`, not retryable, where it answered 429. Fix: stop retrying it; send a cheaper call, or raise `creditsPerDay`.
- A request body that misses its 30 second deadline answers 408. Fix: retry it like a 400 from a slow upload.
- A caller with an entry in `callers.json` gets 403 from `/metrics`. Fix: read `/metrics` with a token that has no entry, such as an operator token.

## Budget refusals and the ledger

- `ownserp.budget_refused` carries `budgetCause`. A refusal for credits held by calls in flight (`heldHere`, `heldElsewhere`) is retryable with `retryAfterSecs` and a REST `Retry-After`. Fix: a client that treated every budget refusal as final retries those two causes after the wait, and stops on `ceiling`, `spent`, and `aboveBudget`.
- A ledger lock held past the wait answers `ownserp.ledger_busy` (REST 503, retryable) instead of `ownserp.ledger_fault`. Fix: retry `ledger_busy` after `retryAfterSecs`, and alert on `ledger_fault` alone.
- The reservation file's claims carry a format version. An older build reads a file a newer build wrote as damaged. Fix: run one ownserp version on a shared ledger, and upgrade every process that shares it together.

## The ownserp-core Rust API in 3.0.0

This section matters only to code that depends on the `ownserp-core` crate.

- `Error::BudgetRefused` is a struct variant `{ cause, message, retry_after_secs }`. Fix: build it with `Error::budget(cause, detail)`, and match it as `Error::BudgetRefused { .. }` or read `budget_cause()`.
- `Error::InvalidField { message, pointer }` and `Error::Busy { message, remedy, retry_after_secs }` are new, and `Error::LedgerBusy` now reports `ownserp.ledger_busy`. Fix: a `match` with a `_` arm needs no change; a check of `code()` for `ownserp.ledger_fault` on a busy lock moves to `ownserp.ledger_busy`.
- `inspect_skill_copy(skill_folder, record_folder, document)` takes the skill folder, the folder that holds the build record or `None`, and the text to compare, and returns the new `SkillCopy::Link` for a `SKILL.md` that is a symbolic link. `read_skill_auto_install` takes `Option<&Path>`. Fix: pass the new arguments, and handle `SkillCopy::Link` or keep a `_` arm.
- `ReservationState::Newer { version, path }` is new. Fix: a `match` with a `_` arm needs no change.
- `Overrides`, `TokenSources`, `SettingRow`, `CaseScore`, `EvalThresholds`, `CallRecord`, `LedgerInspection`, `LedgerCheck`, and `PassageModelFileReport` are `#[non_exhaustive]`, so code outside the crate cannot build them with a struct literal, even with `..Default::default()`. Fix: start from `Default::default()`, or from a value the crate returns such as `Ledger::check`, and set each public field, as in `let mut overrides = Overrides::default(); overrides.profile = Some(path);`. A pattern that names fields needs `..`.
- `Ledger::reserve(credits, budget)` takes `Credits` for both, `Ledger::queued_credits` returns `Credits`, `Ledger::expired_reservation_credits` returns `Option<Credits>`, and `Settings::session_budget_credits` returns `Option<Credits>`. Fix: wrap a count with `Credits::new(n)` or `Credits::from(n)` for a `u32`, and read one with `.get()`.

## Verify the upgrade

1. Run `ownserp --version` and confirm the version you installed.
2. Run `ownserp doctor` and confirm it prints `problems: none` and names no old variable under warnings. The `spending is not capped` warning stays until you set `session_budget_credits`; a `per_call_credit_ceiling` alone does not clear it. For an HTTP server that callers beyond this machine reach, through its bind or a public allowed host, run `ownserp doctor --http --bind <your bind>`: a missing token or `session_budget_credits` shows as a problem there, not a warning.
3. Run `ownserp audit verify` and confirm the chain verifies and no reservation file check failed.
4. Run one call: `ownserp search "rust async" --summary`.
5. For an HTTP deployment, run `tools/smoke.sh <base url>` with `OWNSERP_BEARER_TOKEN` set to a token from `ownserp token create`, or with `OWNSERP_BEARER_TOKENS` or `OWNSERP_BEARER_TOKEN_FILE` set to the same static tokens the server uses.

## Roll back

Stop `ownserp serve`, install the earlier release through the same channel, and start it again. The ledger needs no step: the format did not change, and the earlier release reads rows with either tool name. Before you start it:

- Set the environment variables the earlier release reads, as its own README names them, and write the bearer tokens without their names.
- Remove the `require_token`, `token_store`, and `rate_limit_per_minute` keys from the profile, because the earlier release refuses a key it does not know.
- Put the earlier `args.key` back beside the ledger directory if you kept it. Without it the earlier release writes another new key there.
- Restore the clients' tool names, allowlists, argument names, and error codes.
- Give `/readyz` probes the bearer token again.
- Move each client from its store token to a static `name:token` entry in `OWNSERP_BEARER_TOKENS`, because the earlier release does not read the token store. The store file can stay; the earlier release ignores it.

To roll back to 3.0.0 only, remove the `allowed_tools` key from the profile, because 3.0.0 refuses a key it does not know, and replace `skill install --to` with `--dir` in scripts. `callers.json` and the `skill-auto-install` file can stay; 3.0.0 does not read them, so every bearer token may call every tool again.
