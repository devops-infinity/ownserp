# Operations

How to run OwnSERP, what each HTTP route does, the limits the server holds, the ledger commands, and how to check a deployment. `docs/configuration.md` lists every setting named here.

## Running

### stdio

```sh
ownserp serve
```

An MCP client starts this command and talks over standard input and output. `ownserp mcp-config --client <client>` prints the entry for Claude Code, Claude Desktop, Codex, Cursor, VS Code, Windsurf, Zed, or Command Code.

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

The bind reaches beyond the container, so the server needs a bearer token, an allowed host list, and a session budget. The server speaks plain HTTP, so publish the port on loopback, as below, or on a private interface address that only trusted clients reach, such as `-p 10.0.0.5:8777:8777` with `OWNSERP_ALLOWED_HOSTS=10.0.0.5:8777`. Never publish it on a public interface. Without `OWNSERP_SESSION_BUDGET_CREDITS` the container refuses to start. Add `OWNSERP_PER_CALL_CREDIT_CEILING` to cap one call too:

```sh
docker volume create ownserp-data
docker run --rm -v ownserp-data:/var/lib/ownserp \
  ghcr.io/devops-infinity/ownserp:latest token create docker
docker run -d --name ownserp \
  -p 127.0.0.1:8777:8777 \
  -v ownserp-data:/var/lib/ownserp \
  -e SERPER_API_KEY \
  -e OWNSERP_ALLOWED_HOSTS=localhost,127.0.0.1 \
  -e OWNSERP_SESSION_BUDGET_CREDITS=5000 \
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

1. A request that carries an `Origin` header is refused with `403` and `ownserp.origin_refused`. Browsers send `Origin`, so the server never answers a web page.
2. A `Host` header that is not on the allowed list is refused with `403` and `ownserp.host_refused`. So is a missing, malformed, or repeated `Host`.
3. Unless `require_token` is off with no token configured, a missing, wrong, expired, or revoked token is refused with `401` and `ownserp.unauthorized`, plus `WWW-Authenticate: Bearer`. The four cases get the same answer. A locked address that sends no correct token gets `429` with `ownserp.auth_rate_limited`, except that a wrong store-shaped token still gets `401`. See Lockout below.
4. A caller past its rate limit is refused with `429` and `ownserp.rate_limited`, plus a `Retry-After` header. See Rate limit below. `/metrics` is not rate limited.
5. When the server is full, the request is refused with `503` and `ownserp.busy`, plus `Retry-After: 1`.

The protected routes:

- `GET /metrics` returns the counters described below.
- `/v1/<tool>`, `GET /v1/tools`, and `GET /v1/openapi.json` are the REST surface. `docs/tools.md` describes them.
- Every other path is the MCP endpoint.

Every answer carries `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`, `X-Frame-Options: DENY`, and `Referrer-Policy: no-referrer`. Every request gets an `X-Request-Id` answer header. A client may send its own `X-Request-Id` of 1 to 128 letters, digits, `-`, `_`, or `.`, and the server keeps it. A `traceparent` header is read, and its trace id goes into the audit line.

A wrong method on `/healthz`, `/startupz`, `/readyz`, or `/metrics` answers `405` with `Allow: GET, HEAD` and a problem body with `ownserp.bad_request`.

## Request limits

- 256 connections at once. A client address may hold 16 of them. IPv6 addresses in one `/64` count as one address. The client address is the TCP peer address of the connection. Loopback peers are exempt from the per-address cap. Behind NAT, every client that leaves through one gateway shares one address, and with Docker's default bridge every outside client can arrive from the bridge gateway, so all of them share these 16 connections; publish the port with host networking, or give each heavy client its own address, when that is too few.
- A connection over a cap is answered `503` with `ownserp.busy` and closed.
- The request headers must arrive within 10 seconds, and the body within 30 seconds.
- On a keep-alive connection the 10 second header timer starts again when an answer is flushed. A connection that then sends nothing is closed 10 seconds later.
- A connection older than 10 minutes is closed after its next answer, which carries `Connection: close`.
- A body may be at most 1 MiB. A larger body answers `413`, over REST and MCP, with or without a `Content-Length` header.
- 128 requests may run at once. With a token store or more than one static token, one caller may hold at most 112 of them, so one caller cannot take every slot.
- A connection whose client stops reading for 30 seconds is closed.
- One tool call may take `request_timeout_secs` times 3 attempts, plus 1.25 seconds of backoff: 91.25 seconds with the default. `resolve` waits at least 90 seconds per attempt.
- Over HTTP, a request that runs 10 seconds past the longest tool deadline is answered `504` with `ownserp.deadline_exceeded`.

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
- A caller over its rate gets `429` with `ownserp.rate_limited`, `isRetryable: true`, and a `Retry-After` header with the whole seconds until one token refills. The body repeats it as `retryAfterSecs`.
- The free tools `status`, `locations`, and `resolve` write a ledger row each, so this limit is what keeps one caller from filling the disk with them. `usage` writes no row.
- The server tracks at most 4,096 buckets. A full bucket is dropped first, because a new one starts full.

## Logs and the audit line

All logs go to standard error. `docs/configuration.md` covers the level and the format.

Each HTTP request runs in a span with `request_id`, `method`, `path`, `client`, and `caller`. Every tool call, on every surface, writes one line under the target `ownserp::audit` at `info`:

```text
INFO ownserp::audit: tool call surface="http" caller="ci" tool="search" outcome="ok" duration_ms=412 arguments=num,q request_id="18c2f0a1-3" trace_id="" span_id=""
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
- `routes`: per route, `requests`, `latencyMsSum`, and `latencyMsMax`.
- `statusClasses`: answers counted by `1xx` to `5xx`.
- `refusedConnections`: `overCap`, `perIpCap`, `headerTimeout`, `unanswered`, and `writeTimeout`.
- `auth`: `failures`, `lockouts`, `lockedRefusals`, `expiredTokens`, `revokedTokens`, and `tokenStore`. `expiredTokens` and `revokedTokens` count requests that sent an expired or revoked store token; the log names the token id of each, never the token. `tokenStore` is `null` without a token store; otherwise it holds `tokens` (the entries in the copy in use), `reloadFailing` (the last check could not load the store), `storeTokensRefused` (loads have failed for over 60 seconds, so every store token is refused), and `lastGoodAgeSecs` (seconds since the copy in use was last confirmed, or `null` before the first good load). While `storeTokensRefused` is `true`, `/readyz` answers `503` with `ownserp.token_store_unreadable`, though static tokens still work.
- `rateLimited`: requests refused by the rate limit.
- `callers`: per token name, `requests`, `refused`, and `toolCalls`. `refused` counts every `429` and `503` the caller got, the rate limit included.
- `readiness`: `ready`, and `problem` with the full error body when not ready.
- `ledger`: `healthy`, `stale` (`true` when the totals are the last known snapshot or the budget could not be read with the other processes' claims; the second case is logged at most once a minute), `calls` (ledger rows, leaving out `abandoned` and `rows_lost` marker rows), `creditsSpent`, `tokensServed`, `tokensSaved`, `cacheHits`, `queued`, `queuedOldestSecs`, `lost`, `lostCredits`, and `reservations`. With a budget set it adds `budgetCredits`, `budgetRemaining`, `budgetHeldHere` (credits held by calls in flight in this process), and `budgetHeldElsewhere` (credits held by live claims of other processes on the same ledger). `budgetRemaining` subtracts the recorded credits, both held amounts, and the expired claims of other processes. Ledger file figures are reused for one second; a failed read is not reused.
- `ledger.reservations`: the reservation file's `state`, `absent`, `healthy`, or `damaged`. A healthy file adds `liveClaims`, `liveCredits`, `expiredClaims`, and `soonestExpirySecs`. A damaged one adds `reason` and `nextStep`.

Any valid token can read `/metrics`, so every caller sees the counts of every other caller.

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

```sh
OWNSERP_SESSION_BUDGET_CREDITS=5000 \
OWNSERP_PER_CALL_CREDIT_CEILING=100 \
ownserp serve --http --bind 10.0.0.5:8777
```

- The allowed host list built from that bind accepts `10.0.0.5` and `10.0.0.5:8777`. When clients use a hostname, list it and the address in `OWNSERP_ALLOWED_HOSTS`, such as `serp.internal.example,10.0.0.5`.
- A bind beyond loopback brings callers from beyond this machine, so the server needs a bearer token and `OWNSERP_SESSION_BUDGET_CREDITS`. `OWNSERP_PER_CALL_CREDIT_CEILING` caps one call.
- The server takes its tokens from the store that `ownserp token create` fills; `--bearer-token-file` adds static tokens from a file.
- A client connects to `http://10.0.0.5:8777/mcp` with `Authorization: Bearer <token>`.

## Checking a deployment

```sh
OWNSERP_BEARER_TOKEN="$(ownserp token create smoke --expires-in-days 1)" tools/smoke.sh
ownserp token remove smoke --yes
OWNSERP_BEARER_TOKEN_FILE=/etc/ownserp/tokens tools/smoke.sh http://127.0.0.1:8777
```

`tools/smoke.sh` calls a running server. It starts none. Remove the `smoke` token after the check, because `token create` refuses a name the store already holds, so the next check could not create it again.

- It checks `/healthz`, `/startupz`, `/readyz`, `/metrics`, the MCP `initialize` and `tools/list` calls, `/v1/tools`, `/v1/usage`, and `/v1/openapi.json`.
- The default base URL is `http://127.0.0.1:8777`. With a token set, plain `http` is allowed only for a loopback host or a private IP literal, such as `http://10.0.0.5:8777` or `http://[fd00::1]:8777`, by the same rule as `mcp-config --url`. It follows no redirect.
- It sends the bare token in `OWNSERP_BEARER_TOKEN` when it is set, or else the token of the first entry in `OWNSERP_BEARER_TOKEN_FILE`, or in `OWNSERP_BEARER_TOKENS` when no file is set. It passes the token to curl through a file descriptor, never on the command line.
- `OWNSERP_PROTOCOL_VERSION` sets the MCP version it announces, `2025-11-25` by default.
- When a probe fails, it prints the first 400 bytes of the answer, where the server puts its remedy. The failure line adds the first line curl printed on standard error, when there is one, such as a refused connection. It exits 0 when every check passes, 1 when one fails, and 2 on a bad command line.

`ownserp doctor --http` checks the settings as `serve --http` would, without starting a server.
