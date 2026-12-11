# Operations

How to run OwnSERP, what each HTTP route does, the limits the server holds, the ledger commands, and how to check a deployment. `docs/configuration.md` lists every setting named here.

## Running

### stdio

```sh
ownserp serve
```

An MCP client starts this command and talks over standard input and output. `ownserp mcp-config --client <client>` prints the entry for Claude Code, Claude Desktop, Codex, Cursor, VS Code, Windsurf, Zed, or Command Code. `--write` merges it into the client's config file instead, for Codex, Command Code, Claude Desktop, and Cursor, `--only-if-missing` keeps an entry of that name that is already there, and `--scope user` or `--scope project` picks the user's file or the current folder's.

### The agent skill at startup

Before it serves, over stdio or HTTP, `ownserp serve` writes the built-in skill into the user skills folder of each client it finds under the home folder: `~/.claude/skills/ownserp` when `~/.claude` exists, `~/.agents/skills/ownserp` when `~/.agents` or `~/.codex` exists, and `~/.commandcode/skills/ownserp` when `~/.commandcode` exists. It installs a missing copy, replaces a copy that differs from this build, keeps a copy that a newer ownserp build wrote, with a warning, and leaves a copy that is a symbolic link alone, with an info line. An install or a replacement is logged, and a failure is a warning that does not stop the server. A folder it cannot write is a warning that names the fix: fix the folder permissions, or run `ownserp skill auto-install off`. A project copy in the folder serve starts in that differs from this build is a warning that names `ownserp skill install --tool <client> --scope project --force`. `ownserp skill auto-install off` turns this off; `docs/configuration.md` covers the switch.

### Streamable HTTP

```sh
ownserp token create laptop
ownserp serve --http
ownserp serve --http --bind 127.0.0.1:9000 --bearer-token-file /etc/ownserp/tokens
```

- The default bind is `127.0.0.1:8777`.
- The server requires a bearer token by default on every bind. With no active store token and no static token it refuses to start, and the message names `ownserp token create <name>`. See Managing tokens below.
- The MCP endpoint answers on `/` and on every other path that is not a health route, `/metrics`, or `/v1`. `/mcp` works.
- The server keeps no MCP session and answers each request with one JSON body. It speaks the MCP protocol versions `2026-07-28` and `2025-11-25`.
- A bind beyond loopback needs a bearer token and `session_budget_credits`, or the server refuses to start with `ownserp.config_error`. So does a loopback bind with an `allowed_hosts` entry that is not a loopback name, because callers beyond this machine reach it by that name; the message then names the setting that brought them, such as `OWNSERP_ALLOWED_HOSTS names the host serp.internal.example`. The message names every missing setting at once. `per_call_credit_ceiling` stays optional, and `ownserp doctor --http` warns when it is missing on such a server.
- At startup the server logs a warning when `require_token` is off and no token is configured, so it runs open, when `session_budget_credits` is not set, and when the bind is `0.0.0.0` or `::` with no allowed hosts. The first two can only happen on a loopback bind with no outside allowed host, because every other server refuses to start without a token and a budget. A `per_call_credit_ceiling` alone does not count as a cap. `ownserp doctor` lists the same spending warning: `spending is not capped; set session_budget_credits to cap what all callers spend together, because per_call_credit_ceiling alone caps only one call`.
- The startup work that touches files or the OS runs on a blocking thread, outside the async runtime: opening the ledger, loading the arguments key, and loading the TLS roots. This holds for stdio too.
- `ownserp mcp-config --client <client> --url <URL>` prints a client entry for a running server. The token never appears in it: the entry refers to `OWNSERP_BEARER_TOKEN` in the client's environment, or holds a placeholder where the client cannot read a variable. A plain `http://` URL is accepted only for a loopback address (`127.0.0.1`, `localhost`, or `[::1]`) or a private IP literal in `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`, `fc00::/7`, or `fe80::/10`. Any other hostname over `http://` is refused, `.local` and internal DNS names included, because a name can resolve anywhere; use `https://` or the address itself.

### Container

The image is `ghcr.io/devops-infinity/ownserp`. It runs `ownserp serve --http` as the user `ownserp` (uid 10001, gid 10001) and sets:

- `OWNSERP_BIND=0.0.0.0:8777`
- `OWNSERP_LEDGER_DIR=/var/lib/ownserp/ledger`
- `OWNSERP_TOKEN_STORE=/var/lib/ownserp/tokens.json`
- `OWNSERP_IN_CONTAINER=1`

`/var/lib/ownserp` is a volume, so the ledger, its key, and the token store survive a new container. Mount a volume there; without one the token store is lost with the container. A health check reads `/readyz` every 30 seconds; it needs no token.

The bind reaches beyond the container, so the server needs a bearer token, an allowed host list, and a session budget. The server speaks plain HTTP, so publish the port on loopback, as below, or on a private interface address that only trusted clients reach, such as `-p 10.0.0.5:8777:8777` with `OWNSERP_ALLOWED_HOSTS=10.0.0.5:8777`. Never publish it on a public interface. Without the `session_budget_credits` profile key the container refuses to start, and `per_call_credit_ceiling` caps one call too. The second `docker run` below writes a profile with both onto the volume, owned by uid 10001, and the server reads it through `OWNSERP_PROFILE`:

```sh
docker volume create ownserp-data
docker run --rm -v ownserp-data:/var/lib/ownserp \
  ghcr.io/devops-infinity/ownserp:latest token create docker
docker run --rm -v ownserp-data:/var/lib/ownserp --entrypoint sh \
  ghcr.io/devops-infinity/ownserp:latest \
  -c 'printf "session_budget_credits = 5000\nper_call_credit_ceiling = 100\n" > /var/lib/ownserp/profile.toml'
docker run -d --name ownserp \
  -p 127.0.0.1:8777:8777 \
  -v ownserp-data:/var/lib/ownserp \
  -e SERPER_API_KEY \
  -e OWNSERP_ALLOWED_HOSTS=localhost,127.0.0.1 \
  -e OWNSERP_PROFILE=/var/lib/ownserp/profile.toml \
  ghcr.io/devops-infinity/ownserp:latest
```

The first `docker run` prints the token once; copy it into the client. Run `token list`, `token revoke <id-or-name>`, and `token create <name>` the same way while the server container runs, or with `docker exec ownserp ownserp token list`; the server reads the store again within about one second. Set `SERPER_API_KEY` in your shell first, so it does not land in your shell history. An orchestrator that injects secrets can set `OWNSERP_BEARER_TOKENS` instead of using the store. To use a token file, mount it read-only and set `OWNSERP_BEARER_TOKEN_FILE` to its path inside the container. The file must belong to uid 10001 and have mode `600`. A mounted profile file, named by `OWNSERP_PROFILE`, must belong to uid 10001 or root and must not be writable by its group or by other users, or the server refuses to start.

### MCPB bundle

The bundle starts `ownserp serve` over stdio. The host asks for the Serper API key, keeps it in the OS keychain, and passes it as `SERPER_API_KEY`.

## Managing tokens

```sh
ownserp token create ci --expires-in-days 90
ownserp token list
ownserp token revoke ci
ownserp token remove ci --yes
```

- `token create <name>` prints the token, `ownserp_<id>_<secret>`, once on standard output and keeps only its SHA-256 hash. A line on standard error names the id and the expiry and says the token cannot be shown again. `--expires-in-days` takes 1 to 3650; without it the token never expires. `--json` adds the token to the JSON entry.
- `token list` shows the id, name, status, creation time, and expiry of every token, never the token or its hash. The status is `active`, `expired`, or `revoked`.
- `token revoke <id-or-name>` marks the token revoked and keeps the entry, so `token list` still shows it. `token remove <id-or-name> --yes` deletes the entry; without `--yes` it shows the entry and exits 2.
- Every `token` command takes `--profile` and `--token-store`. They write only the store and need no API key and no running server. `token create` also reads the static token names, from `--bearer-token-file`, `OWNSERP_BEARER_TOKEN_FILE`, or `OWNSERP_BEARER_TOKENS`, so a new name cannot repeat one. Give it the same file as the server's `serve --bearer-token-file`. An unknown id or name, a taken or malformed name, and a bad expiry exit 2.
- A running server checks the store file at most once a second and loads it again when it changed. A new token works, and a revoked, removed, or expired one stops working, within about one second, with no restart. A store that fails to load keeps the last good copy in use for up to 60 seconds and logs a warning at most once a minute; after that, every store token is refused until the store loads again, so a revocation cannot be lost to a broken file, and static tokens keep working. `/metrics` shows the state under `auth.tokenStore`, and `/readyz` answers `503` with `ownserp.token_store_unreadable` while store tokens are refused. A server that has seen a token keeps requiring one after the store empties.
- To rotate a token, create the new one, move the client to it, then revoke the old one. `ownserp doctor` warns about each store token that expires within 7 days.

## Routes and authentication

The open routes take no token and skip the `Host` and `Origin` checks:

- `GET /healthz` answers `200 ok` while the process runs.
- `GET /startupz` answers the same.
- `GET /readyz` answers `200 ready`, or `503` with a problem body that holds only the `code`. See Readiness below.

Every other route passes these checks, in this order:

1. A request that carries an `Origin` header, or a `Sec-Fetch-Site` header other than `same-origin` or `none`, is refused with `403` and `ownserp.origin_refused`. Browsers send both, so the server never answers a web page.
2. A `Host` header that is not on the allowed list is refused with `403` and `ownserp.host_refused`. So is a missing, malformed, or repeated `Host`.
3. Unless `require_token` is off with no token configured, a missing, wrong, expired, or revoked token is refused with `401` and `ownserp.unauthorized`, plus `WWW-Authenticate: Bearer`, with `error="invalid_token"` when a token was sent. The four cases get the same answer. A malformed or repeated `Authorization` header is refused with `400`, `ownserp.bad_request`, and `WWW-Authenticate: Bearer error="invalid_request"`, and never counts toward the lockout. While the token store is unreadable, a store-shaped token gets `503` with `ownserp.token_store_unreadable` and `Retry-After`. A locked address that sends no correct token gets `429` with `ownserp.auth_rate_limited`, except that a wrong store-shaped token still gets `401`. See Lockout below.
4. A caller past its rate limit is refused with `429` and `ownserp.rate_limited`, plus a `Retry-After` header. See Rate limit below. `/metrics` is not rate limited.
5. When the server is full, the request is refused with `503` and `ownserp.busy`, plus `Retry-After: 1`.

The protected routes:

- `GET /metrics` returns the counters described below.
- `/v1/<tool>`, `GET /v1/tools`, `GET /v1/tools/<tool>`, `GET /v1/capabilities`, `GET /v1/skill`, and `GET /v1/openapi.json` are the REST surface. `docs/tools.md` describes them.
- Every other path is the MCP endpoint.

Every answer carries `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`, `X-Frame-Options: DENY`, and `Referrer-Policy: no-referrer`. Every request gets an `X-Request-Id` answer header that holds a UUIDv7. A client may send its own `X-Request-Id`, and the server keeps it, in lowercase, only when it is a UUID; any other value is replaced, and the log keeps it as `client_request_id`. Every problem body names the same id in `instance` as `urn:uuid:<id>`. A `traceparent` header is read, and its trace id goes into the audit line; an MCP tool result echoes it in `_meta` with a new span id.

Other answer headers:

- `RateLimit-Limit` and `RateLimit-Remaining` on every answer from a route the rate limit covers, while the limit is on: the bucket size and the requests left in it. A refusal carries `RateLimit-Remaining: 0`.
- `Retry-After` on every retryable `429` or `503` under `/v1`, with the same seconds as `retryAfterSecs`. A Serper rate limit waits 60 seconds, the same as the `afterSecs` of its retry in `nextCalls`. When the server knows no wait, it is 1.
- `Vary: accept` on every REST tool answer, because the `Accept` header picks JSON or the text summary.
- `415` for a REST body that is not `application/json` or that carries a `Content-Encoding`, the latter with `Accept-Encoding: identity`, and `406` for an `Accept` header that allows neither JSON nor text. Both carry `ownserp.bad_request`.

A wrong method on `/healthz`, `/startupz`, `/readyz`, or `/metrics` answers `405` with `Allow: GET, HEAD` and a problem body with `ownserp.bad_request`.

On the MCP endpoint, an `MCP-Protocol-Version` header the server does not serve answers `400` with a `supportedVersions` list. A plain-text refusal from the MCP transport, such as a wrong method or a missing session, arrives as `application/problem+json` with its `Allow`, `Retry-After`, or `WWW-Authenticate` header kept; a JSON-RPC error stays JSON-RPC.

Every early refusal (`400`, `405`, `406`, `408`, `413`, and `415`) writes an audit line, as a dispatched call does, with outcome `ownserp.bad_request`.

## Request limits

- 256 connections at once. A client address may hold 16 of them. IPv6 addresses in one `/64` count as one address. The client address is the TCP peer address of the connection. Loopback peers are exempt from the per-address cap. Behind NAT, every client that leaves through one gateway shares one address, and with Docker's default bridge every outside client can arrive from the bridge gateway, so all of them share these 16 connections; publish the port with host networking, or give each heavy client its own address, when that is too few.
- A connection over a cap is answered `503` with `ownserp.busy` and closed.
- The request headers must arrive within 10 seconds, and the body within 30 seconds. A body that misses its deadline answers `408`, and a body cut off mid-frame answers `400` asking for a complete JSON body.
- On a keep-alive connection the 10 second header timer starts again when an answer is flushed. A connection that then sends nothing is closed 10 seconds later.
- A connection older than 10 minutes is closed after its next answer, which carries `Connection: close`.
- A body may be at most 1 MiB. A larger body answers `413`, over REST and MCP, with or without a `Content-Length` header.
- 128 requests may run at once. With a token store or more than one static token, one caller may hold at most 112 of them, so one caller cannot take every slot.
- A connection whose client stops reading for 30 seconds is closed.
- One tool call may take `request_timeout_secs` times 3 attempts, plus 1.25 seconds of backoff: 91.25 seconds with the default. `resolve` waits at least 90 seconds per attempt.
- Over HTTP, a request that runs 10 seconds past the longest tool deadline is answered `504` with `ownserp.deadline_exceeded`.
- When the async runtime makes no progress for 60 seconds, the process logs an error and exits with code 75, so its supervisor restarts it.

## Lockout

- Five failed tokens from one client address within 60 seconds lock that address for 30 seconds. The client address is the TCP peer address of the connection, and no request header changes it. IPv6 addresses in one `/64` count as one.
- Only a request that sends an `Authorization` header counts as a failure.
- A token with the store shape, `ownserp_`, 8 lowercase hex characters, `_`, and 43 base64url characters, is always checked against the store, also from a locked address, and a wrong one never counts toward the lock, because its 256-bit secret cannot be guessed. So callers behind one NAT gateway or Docker's bridge gateway that use store tokens are never locked out by a neighbor or an attacker on that address.
- A locked address that sends no correct token gets `429` with `ownserp.auth_rate_limited` and a `Retry-After` header with the seconds left, except that a wrong store-shaped token still gets `401`. The body gives the same number as `retryAfterSecs`.
- While the lock lasts, a correct token is admitted at once; only a wrong or missing token gets the 429. Wrong guesses are counted, logged at most once a minute, and do not extend the lock.
- The server tracks at most 1,024 addresses and drops the oldest first.

## Rate limit

- Every request to a protected route except `/metrics`, REST and MCP alike, takes one token from its caller's bucket. The open probes take none. Stdio has no rate limit.
- The caller is the bearer token name. Without tokens it is the client address, the TCP peer address of the connection, with IPv6 addresses in one `/64` counted as one.
- `rate_limit_per_minute` sets the refill rate, 600 by default. A bucket holds one tenth of the rate, at least 10, so a caller may send that many requests at once before the rate applies. `0` turns the limit off.
- Each answer under the limit carries `RateLimit-Limit`, the bucket size, and `RateLimit-Remaining`, the requests left in it.
- A caller over its rate gets `429` with `ownserp.rate_limited`, `isRetryable: true`, and a `Retry-After` header with the whole seconds until one token refills. The body repeats it as `retryAfterSecs`.
- The free tools `status`, `locations`, and `resolve` write a ledger row each, so this limit is what keeps one caller from filling the disk with them. `usage` writes no row.
- The server tracks at most 4,096 buckets. A full bucket is dropped first, because a new one starts full.

## Caller policy

An HTTP server can give each bearer token its own tools and limits through `callers.json`, in the folder of the token store (`tokens.json` in the config folder by default, or the folder of `OWNSERP_TOKEN_STORE`):

```json
{"callers": {"ci": {"tools": ["search", "usage"], "callsPerMinute": 60, "callsPerDay": 5000, "creditsPerDay": 2000}}}
```

- Each key under `callers` is a bearer token name: a store token from `ownserp token list`, or a static token name from `OWNSERP_BEARER_TOKENS` or the bearer token file. A name no token has is refused.
- `tools` lists the only tools the caller may see and call. Leave it out to allow every enabled tool. An empty list or an unknown tool name is refused, and so is a list whose every tool this server keeps off through `allowed_tools` or `enable_batch`. `research` checks the same list, and `allowed_tools`, for each search and page read it makes: it leaves out an angle the caller may not call with an `angles_not_allowed` note, reads no page with a `reads_not_allowed` note when `scrape` is not allowed, and fails with the refusal that search tool would get when no angle is left.
- `callsPerMinute` (1 to 100000), `callsPerDay` (1 to 10000000), and `creditsPerDay` (1 to 1000000000) cap the caller's tool calls and the credits its calls spend. Leave one out for no limit. A minute or a day window starts with the caller's first call and starts again once it has passed. Before a call runs, `creditsPerDay` holds the most that call can spend against the caller's day: its price, 10 credits for `scrape`, the sum of its queries for `batch`, and for `research` its searches plus 10 credits per page read, the plan's `reservedCredits`. A call whose hold, added to the credits spent and the holds of the caller's calls still running, would pass the cap is refused, so the day's total never passes `creditsPerDay`. When the call ends, its hold is replaced by what it spent: the `cost.credits` of its answer, or, for a failure that may have been billed, its hold. For a single call that hold is the estimate its ledger row counts; a failed `research` run counts its whole hold. A refusal caused only by calls still running gives a wait of 5 seconds; otherwise the wait runs to the end of the window, and the message says the window opens again in that many seconds. A call whose hold alone passes `creditsPerDay` can never run, so it answers `ownserp.caller_refused` (REST `403`, not retryable), names a cheaper call such as `research` with `maxPages: 0`, and is hidden from the caller's tool list. `research` holds no page reads for a caller whose `tools` leaves out `scrape`.
- A caller with no entry, and stdio, have no caller limits.
- `tools/list`, `GET /v1/tools`, `GET /v1/tools/<tool>`, `GET /v1/capabilities`, and `GET /v1/openapi.json` show only the caller's tools. A call to another tool answers `ownserp.caller_refused` (REST `403`). A call past a window answers `ownserp.caller_rate_limited` (REST `429`) with `retryAfterSecs` and `Retry-After` set to the seconds until the window opens.
- Each server process counts the windows in memory. They start again when it restarts, and two servers on one ledger count apart. The session budget stays the cap on what all callers spend together.
- The file must be owner-only (`chmod 600`), owned by the user that runs the server, not a link, and at most 64 KiB, as the bearer token file is. A missing file means no policy.
- `serve --http` refuses to start with `ownserp.config_error` when the file does not parse or breaks a rule above. A running server checks the file once a second in the background, off the request path, and loads it again when it changed or when the token store changed, so a removed token that the file names fails the reload. A changed file that fails to load keeps the last good copy in use and logs a warning at most once a minute. `ownserp token remove` warns when `callers.json` names the token, and gives the exact edit.
- `ownserp doctor` notes where the file is and which callers it names, and lists a broken file as a problem with `--http` and as a warning without it.

## Logs and the audit line

All logs go to standard error. `docs/configuration.md` covers the level and the format.

Each HTTP request runs in a span with `request_id`, `method`, `path`, `client`, and `caller`. Every tool call, on every surface, writes one line under the target `ownserp::audit` at `info`:

```text
INFO ownserp::audit: tool call surface="http" caller="ci" tool="search" outcome="ok" duration_ms=412 arguments=num,q request_id="019aea3c-7d1e-7c2a-9b44-3f0e5d2a1c88" trace_id="" span_id=""
```

- `surface` is `stdio`, `http`, `rest`, or `cli`.
- `caller` is the token name, or `none`.
- `outcome` is `ok` or the error code.
- `arguments` lists the argument names, never their values.

A refused connection is logged at most once every 10 seconds, and a `503` from `/readyz` at most once a minute. The warning for a missing or wrong bearer token is logged at most once a minute for the whole server, and the warning for an expired or revoked store token at most once a minute for each token. Each of those two lines carries `suppressed`, the number of lines held back since the last one. `/metrics` counts every one.

## Metrics

`GET /metrics` returns one JSON object:

- `calls`, `errors`, and `inflight`: tool calls served, failed, and running.
- `byTool`: calls per tool.
- `tasks`: MCP tasks `running` and `kept` (running or finished, not yet expired), and `progressDropped`, the progress notifications dropped because a slow client fell behind.
- `routes`: per route, `requests`, `latencyMsSum`, and `latencyMsMax`. `/v1/capabilities`, `/v1/skill`, and `/v1/tools/{name}` each have their own row.
- `statusClasses`: answers counted by `1xx` to `5xx`.
- `refusedConnections`: `overCap`, `perIpCap`, `headerTimeout`, `unanswered`, and `writeTimeout`.
- `auth`: `failures`, `lockouts`, `lockedRefusals`, `expiredTokens`, `revokedTokens`, and `tokenStore`. `expiredTokens` and `revokedTokens` count requests that sent an expired or revoked store token; the log names the token id of each, never the token. `tokenStore` is `null` without a token store; otherwise it holds `tokens` (the entries in the copy in use), `reloadFailing` (the last check could not load the store), `storeTokensRefused` (loads have failed for over 60 seconds, so every store token is refused), and `lastGoodAgeSecs` (seconds since the copy in use was last confirmed, or `null` before the first good load). While `storeTokensRefused` is `true`, `/readyz` answers `503` with `ownserp.token_store_unreadable`, though static tokens still work.
- `rateLimited`: requests refused by the rate limit.
- `callers`: per token name, `requests`, `refused`, and `toolCalls`. `refused` counts every `429` and `503` the caller got, the rate limit included.
- `readiness`: `ready`, and `problem` with the full error body when not ready.
- `ledger`: `healthy`, `stale` (`true` when the totals are the last known snapshot or the budget could not be read with the other processes' claims; the second case is logged at most once a minute), `calls` (ledger rows, leaving out `abandoned` and `rows_lost` marker rows), `creditsSpent`, `tokensServed`, `tokensSaved`, `cacheHits`, `queued`, `queuedOldestSecs`, `lost`, `lostCredits`, and `reservations`. With a budget set it adds `budgetCredits`, `budgetRemaining`, `budgetHeldHere` (credits held by calls in flight in this process), and `budgetHeldElsewhere` (credits held by live claims of other processes on the same ledger). `budgetRemaining` subtracts the recorded credits, both held amounts, and the expired claims of other processes. Ledger file figures are reused for one second; a failed read is not reused.
- `ledger.reservations`: the reservation file's `state`, `absent`, `healthy`, `damaged`, or `newer` (written by a newer ownserp build). A healthy file adds `liveClaims`, `liveCredits`, `expiredClaims`, and `soonestExpirySecs`. A damaged or newer one adds `reason` and `nextStep`.
- `callerPolicy`: `null` without a `callers.json`; otherwise `reloadFailing`, `lastGoodAgeSecs`, `refusedCalls`, and `rateLimitedCalls`.

A token whose caller has an entry in `callers.json` gets `403` with `ownserp.caller_refused` from `/metrics`. Any other valid token can read it, and so sees the counts of every other caller.

## Readiness and shutdown

`/readyz` answers `503` in four cases:

- `ownserp.shutting_down`: the server is draining.
- `ownserp.auth_missing`: no API key was found at startup.
- `ownserp.ledger_fault`: the ledger failed its last write, or the reservation file could not be read or written. A readiness check on an unhealthy ledger tries to recover, at most once every 2 seconds, and readiness returns once a write succeeds. A check on a healthy ledger skips that step.
- `ownserp.token_store_unreadable`: the token store has not loaded for over 60 seconds, so every store token is refused. A deployment with no token store never answers it. Every readiness check that finds none of the other three cases checks the store again, at most once a second: it loads the file when it changed or when the last load failed. Probes alone therefore notice a broken store, and readiness returns once it loads, with no restart.

The `503` body holds only the code. The detail goes to the log and to `readiness.problem` in `/metrics`. Its remedy follows the fault: for the reservation file it names `ownserp audit clear-reservations --yes`, for the ledger file it names `ownserp audit verify`, and for the token store it names `ownserp doctor`.

On Ctrl-C, SIGTERM, or SIGHUP the server shuts down in steps:

1. `/readyz` turns `503`, and new connections are still accepted for 3 seconds so a load balancer can move away.
2. The listener stops. Running calls get up to 10 seconds to finish.
3. Calls still running are cancelled. A cancelled paid call is recorded at its estimate.
4. Connections still open after 3 more seconds are closed.
5. Ledger rows still queued in memory are written. A stdio session does the same when it ends, and so does a tool command before it returns. Ctrl-C, SIGTERM, or SIGHUP cancels a tool command's call: `130` for Ctrl-C, `143` for SIGTERM, `129` for SIGHUP, each with `ownserp.cancelled`. A second signal gives the call 2 seconds, writes queued rows for up to 2 more, and exits with that signal's code, with a warning line when rows stay queued. A call that ends within the first 2 seconds can exit with the first signal's code.

## The ledger

The ledger is `calls.jsonl` in the ledger folder. Each line is one call: the tool, the endpoint, an HMAC of the arguments under `args.key`, the estimated and actual credits, the duration, the status, the bytes and tokens served, and whether the cache answered. Each line holds the SHA-256 hash of the line before it, so an edit or a cut breaks the chain.

- Several servers and commands may share one ledger. Each holds a file lock only while it reads or writes, and waits up to 5 seconds for it.
- `calls.reservations.jsonl` beside the ledger holds one claim per process that has credits reserved, or rows queued, but not yet recorded: its owner id, the credits, and the time in Unix milliseconds (`owner`, `credits`, and `ts_unix_ms`). It is rewritten under the same lock through `calls.reservations.jsonl.tmp`, so the session budget holds across every process that shares the folder. A process renews its claim every 60 seconds while it holds credits.
- A claim not renewed for 600 seconds, or dated more than 600 seconds ahead of the clock, has expired: its process most likely died. The next reservation or ledger write of a running process writes it into the chain once, as one row with tool `abandoned` and status `error:ownserp.abandoned` for the claim's credits, so a killed process cannot lower the budget count. The row's `args_hash` holds a hash of the claim, so while the reservation file cannot be rewritten, another process or a restart that still finds the claim there does not record it again in the same chain. Until then the expired claim counts against the budget, and the call that records it counts it once. Its credits stay spent until `ownserp audit rotate`. A clock that reads before 1970 records no such row and counts every claim as live.
- A damaged reservation file refuses paid calls with `ownserp.ledger_fault` until you run `ownserp audit clear-reservations --yes`, or stop the processes on the ledger and delete the file by hand. A link or a folder at `calls.reservations.jsonl.tmp` counts as damage too. A process that opens the ledger over a damaged reservation file reads not ready from the start.
- When a write fails, the row waits in memory, up to 256 rows, and is retried from 500 milliseconds up to every 30 seconds. The ledger counts as unhealthy until a write succeeds. When the oldest queued row has waited 60 seconds, the retry logs a warning, at most once a minute, and keeps trying. After a failed write the process reads the chain again before it updates the reservation file or records an expired claim, so it never works from an old view of the chain.
- A row that cannot wait, because the queue is full or the row cannot be encoded, is counted as lost. The retry then writes one marker row with tool `ledger`, status `error:ownserp.rows_lost`, and the credits of the lost rows, so the chain shows that rows are missing and still counts their credits. Until that marker is written, the ledger reads not ready and paid calls are refused; once it is written, paid calls resume with no restart.
- A ledger file shortened in place, such as by a restore from a backup, or rewritten in place past the point this process had read, is read again from the start on the next read, with a warning in the log. When the shorter file is a healthy chain, the process goes on with it and its totals; when its chain is broken, the call is refused with `ownserp.ledger_fault` and the message names the file.
- The chain is not keyed. A local user who can write the folder can rewrite the whole chain, so keep the folder owner-only.
- `ownserp doctor` warns when `calls.jsonl` passes 64 MiB.

The commands:

- `ownserp audit verify` reads the chain and names its state: `absent`, `healthy`, `repairable_tail`, `damaged_chain`, `newer_format`, `foreign`, `not_regular`, or `busy`, each with the next step. It also reads the reservation file: a healthy one adds a line such as `reservation file: 1 live claims hold 10 credits; the soonest expires in 540 seconds unless its process renews it`, and a damaged one adds `reservation file check failed:` with the reason and the next step. When the chain holds `abandoned` rows, it adds a line such as `1 abandoned rows hold 6 credits for calls whose process stopped before they finished`, followed by a note that they count until `ownserp audit rotate` starts a fresh chain. When the checked ledger is not the default one, each `ownserp audit` command in a next step carries `--ledger-file <path>`. It exits 0 when the chain is `healthy` or `repairable_tail`, or `absent` for the default ledger, and the reservation file is absent or healthy. It exits 1 otherwise, including when `--ledger-file` names a file that does not exist. `--json` prints `verified`, `state`, `path`, `exists`, `rows`, `reservations` (`state`, `detail`, and `nextStep`), and `error`. `--ledger-file` checks another file, such as an archive.
- A `repairable_tail` needs nothing by hand. The next `serve`, recorded call, or `audit rotate` trims the partial last line and keeps every complete row.
- `ownserp audit rotate` trims a partial last line first, verifies the chain, records the expired claims in `calls.reservations.jsonl` as `abandoned` rows at the end of that chain, and renames the file to `calls-<unix seconds>.jsonl`. It deletes nothing, and it keeps the live claims in `calls.reservations.jsonl`, so the credits of calls still in flight keep counting against the fresh chain. When the reservation file cannot be read, it leaves the file as it was, and its expired claims are recorded in the fresh chain later. The next write starts a fresh chain, and the session budget starts again at 0. A running server on Linux or macOS picks up the fresh chain on its next write. On Windows, restart it.
- `ownserp audit rotate --archive-damaged` archives a `damaged_chain` or `foreign` ledger, such as one whose first row was cut short, and counts the good rows before the break. The archive keeps every row for review. It refuses a `newer_format` ledger and leaves the file in place. It also leaves the reservation file in place.
- `ownserp audit remove` lists the files it would delete, one `would remove` line each, and exits 2 without deleting anything. With nothing to delete it says so and exits 0. When it cannot list the folder, it exits 1 and the message names the folder.
- `ownserp audit remove --yes` takes the ledger lock, waiting up to 1 second, then deletes `calls.jsonl`, every `calls-*.jsonl` archive, `calls.reservations.jsonl` and `calls.reservations.jsonl.tmp`, `args.key`, `args.key.lock`, and any temporary key file named `args.key.<pid>-<16 hex digits>`. Another file that only starts with `args.key.`, such as `args.key.old`, is kept. It names each file it removed. It runs without the lock only when `calls.jsonl` does not exist; when the ledger path exists but cannot be locked, such as a folder in its place, it removes nothing. A new key is made on the next call. When a running process holds the lock for the whole wait, it removes nothing and fails with `ownserp.ledger_fault` and exit code 1: `calls.jsonl is in use by a running ownserp process, so nothing was removed; stop the servers and commands that use this ledger, then run this again`.
- `ownserp audit clear-reservations` lists `calls.reservations.jsonl` and its `.tmp` path, one `would remove` line each, then a line with the claims the file holds, such as `the reservation file holds 1 live claims (4 credits) and 1 expired claims (6 credits)`, or a line that says it is damaged. It exits 2 without deleting anything; with nothing to delete it says so and exits 0. The `.tmp` path is listed when a file, a link, or a folder sits there. With `--yes` it takes the ledger lock, deletes both, names each file it removed, and says how many claims the file held. Each running process that holds credits writes its claim again at its next heartbeat, within 60 seconds. When a running process holds the lock for the whole 1 second wait, it leaves the file and fails with `ownserp.ledger_fault` and exit code 1. It runs without the lock only when `calls.jsonl` does not exist. `--ledger-file` names another ledger; when it is not the default one, the next step it prints carries `--ledger-file <path>`. `--json` prints one shape for both runs: `removed`, `wouldRemove`, `note` (`null` until files are removed), and `claims`, which holds `state` with `liveClaims`, `liveCredits`, `expiredClaims`, and `expiredCredits`, or `reason` for a damaged file. Use it when a damaged reservation file refuses paid calls.

Every audit command takes `--profile` and `--ledger-dir`, and reads only the ledger folder, so it works without an API key or a token.

## The passage model

`research` ranks the passages of each page it reads with a local passage model: `cross-encoder/ettin-reranker-32m-v1`, under the Apache-2.0 license, at a pinned revision. The model runs on this machine's CPU and sends no text anywhere. The server never downloads it. You install it once:

```sh
ownserp passage-model sync --dry-run
ownserp passage-model sync
ownserp passage-model status
```

- `ownserp passage-model sync` downloads five files, about 132 MB in all, from huggingface.co at the pinned revision: `model.onnx`, `tokenizer.json`, `dense.safetensors`, `norm.safetensors`, and `output.safetensors`. It prints one line per file, `downloaded and verified` or `already saved and verified`, with its size in bytes, then the folder.
- Each file is written to a temporary file and checked against its pinned size and SHA-256 before it is renamed into place. A file that does not match, or that grows past its pinned size, is refused with `ownserp.upstream_failed`, and nothing is saved for it. A file already saved and verified is kept, so a sync that stopped partway goes on from there. A temporary file left over an hour by a killed sync is removed on the next run.
- The download connects directly, ignores every proxy setting, follows at most 5 redirects, and gives each file 900 seconds.
- `--dry-run` lists each file with `would be downloaded and verified` or `already saved and verified` and downloads nothing.
- `ownserp passage-model status` prints the model name, its state, and its folder. The state is `installed`, `not installed`, `incomplete`, or `damaged`, the last with the file that failed and why.
- The files live in the `passage-model` folder inside the data folder: `$XDG_DATA_HOME/ownserp/passage-model`, or `~/.local/share/ownserp/passage-model`. On Windows with no `HOME`, it is `%LOCALAPPDATA%\ownserp\passage-model`. `--ledger-dir` and `OWNSERP_LEDGER_DIR` do not move it. On Linux and macOS the folder is created at mode `0700` and each file at mode `0600`.
- `ownserp doctor` shows a `passage model` row with the state and the folder, and `doctor --json` carries `passageModel` with `state` (`installed`, `notInstalled`, `incomplete`, `damaged`, or `notChecked` when no data folder can be found), `detail`, and `folder`. The row never changes the exit code.

A running server loads the model on its first `research` call that reads a page, checks every file against its SHA-256 first, and keeps it in memory. A server that found no model loads it on its next `research` call after a sync, with no restart. Each process scores passages for at most 2 research calls at a time, and a call stops scoring after 30 seconds, or sooner when the call deadline is closer.

Without the model, or when it cannot be loaded, scoring fails, or the 30 seconds run out, `research` picks passages by word match and adds a `passages_by_words` note that names the reason. A model that cannot be loaded is also logged as a warning. To repair an incomplete or damaged model, run `ownserp passage-model sync` again.

`RTEN_NUM_THREADS` sets how many threads the model uses, from 1 to the number of logical cores. Without it, the model uses one thread per physical core. The `rten` library reads it once per process.

## Bill of materials

```sh
ownserp sbom --output ownserp.cdx.json
```

`ownserp sbom` writes a CycloneDX 1.6 JSON bill of materials from `Cargo.lock`, on standard output or to `--output`. It finds the first `Cargo.lock` in the current folder or a folder above it, or reads `--lockfile`. Each refusal exits 2, such as a missing lock file, a workspace with no `ownserp` package, a lock file whose `ownserp` version differs from the binary, an unsupported workspace member pattern, a bad `SOURCE_DATE_EPOCH`, or an `--output` file that exists without `--force`.

The bill follows the CISA 2026 minimum elements as far as the lock file and manifests allow. It states the `pre-build` context and a `serialNumber` derived from its content. Producer and license come from the workspace manifests. A value the inputs do not give, including the SBOM author and the producer and license of third-party crates, is a property named `ownserp:sbom:author`, `ownserp:sbom:producer`, `ownserp:sbom:license`, or `ownserp:sbom:hash` with the value `unknown`. Hashes are the `.crate` archive checksums from `Cargo.lock`. The file carries no signature of its own.

The bill lists only what ships: the crates reachable from the workspace members through their normal and build dependencies. Dev-dependencies, such as `wiremock`, and the crates only they pull in are left out.

Every GitHub release attaches the bill for its version as `ownserp-X.Y.Z.cdx.json`. Its checksum is in `sha256.sum`, which the release signs with minisign as `sha256.sum.minisig`, so `minisign -Vm sha256.sum -P RWSPyQWAsXwP5vjgAFI/PAAtbFAd5tA4BlhyFrT+MCPNmE2J+jgT26kC` and `grep "ownserp-X.Y.Z.cdx.json" sha256.sum | sha256sum --check` prove the file. The key is the one in `minisign.pub`, which `README.md` shows too.

## Direct access

Clients reach the server directly at `host:port`, with no other server in between. Outbound, the server also connects straight to Serper, and `ownserp update` straight to GitHub; `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`, and the system proxy settings are ignored.

The server speaks plain HTTP and has no TLS. Bearer tokens, queries, and results cross the network in clear text, so place it where only trusted clients can reach the port:

- Bind it to loopback, the default, when every client runs on the same machine.
- Bind it to a private network address, such as a LAN or VPN interface, when clients run on other machines. Keep the port closed to the public internet with the host firewall.

The profile holds the spending caps:

```toml
session_budget_credits = 5000
per_call_credit_ceiling = 100
```

```sh
ownserp serve --http --bind 10.0.0.5:8777
```

- The allowed host list built from that bind accepts `10.0.0.5` and `10.0.0.5:8777`. When clients use a hostname, list it and the address in `OWNSERP_ALLOWED_HOSTS`, such as `serp.internal.example,10.0.0.5`.
- A bind beyond loopback brings callers from beyond this machine, so the server needs a bearer token and the `session_budget_credits` profile key. `per_call_credit_ceiling` caps one call.
- The server takes its tokens from the store that `ownserp token create` fills; `--bearer-token-file` adds static tokens from a file.
- A client connects to `http://10.0.0.5:8777/mcp` with `Authorization: Bearer <token>`.

## Checking a deployment

```sh
OWNSERP_BEARER_TOKEN="$(ownserp token create smoke --expires-in-days 1)" tools/smoke.sh
ownserp token remove smoke --yes
OWNSERP_BEARER_TOKEN_FILE=/etc/ownserp/tokens tools/smoke.sh http://127.0.0.1:8777
```

`tools/smoke.sh` calls a running server. It starts none. Remove the `smoke` token after the check, because `token create` refuses a name the store already holds, so the next check could not create it again.

- It checks `/healthz`, `/startupz`, `/readyz`, `/metrics`, the MCP `initialize` and `tools/list` calls, `/v1/tools`, `/v1/usage`, `/v1/openapi.json`, `/v1/capabilities`, and `/v1/skill`.
- The default base URL is `http://127.0.0.1:8777`. With a token set, plain `http` is allowed only for a loopback host or a private IP literal, such as `http://10.0.0.5:8777` or `http://[fd00::1]:8777`, by the same rule as `mcp-config --url`. It follows no redirect.
- It sends the bare token in `OWNSERP_BEARER_TOKEN` when it is set, or else the token of the first entry in `OWNSERP_BEARER_TOKEN_FILE`, or in `OWNSERP_BEARER_TOKENS` when no file is set. It passes the token to curl through a file descriptor, never on the command line.
- `OWNSERP_PROTOCOL_VERSION` sets the MCP version it announces, `2025-11-25` by default.
- When a probe fails, it prints the first 400 bytes of the answer, where the server puts its remedy. The failure line adds the first line curl printed on standard error, when there is one, such as a refused connection. It exits 0 when every check passes, 1 when one fails, and 2 on a bad command line.

`ownserp doctor --http` checks the settings as `serve --http` would, without starting a server.

## Removing ownserp from a machine

1. Run `ownserp skill auto-install off`, so a client that starts `ownserp serve` again during the removal writes no new skill copy. Run `ownserp config delete-api-key` too, while the binary is still installed.
2. Remove the `ownserp` entry from each AI tool: run `claude mcp remove ownserp --scope user` for Claude Code, and delete the `ownserp` entry from `~/.codex/config.toml` for Codex and from `~/.commandcode/mcp.json` for Command Code.
3. Delete the skill copies: `~/.claude/skills/ownserp`, `~/.agents/skills/ownserp`, and `~/.commandcode/skills/ownserp`, and the build record `.ownserp-skill-build` in each of those skills folders. Do the same for any project where you ran `ownserp skill install --scope project`.
4. Delete the switch file `skill-auto-install` in the config folder (`$XDG_CONFIG_HOME/ownserp`, or `~/.config/ownserp`).
5. Delete the passage model folder `passage-model` in the data folder (`$XDG_DATA_HOME/ownserp`, or `~/.local/share/ownserp`).
6. Delete the ledger folder, the folder that `ownserp config show` names as `ledger_dir`. This removes the spend history.
7. Delete the token store `tokens.json` and `tokens.json.lock` in the config folder, or the file that `token_store` names, with `callers.json` and `profile.toml` beside it.
8. Delete the binary: `~/.local/bin/ownserp` for a checkout install, or the copy `command -v ownserp` names.
