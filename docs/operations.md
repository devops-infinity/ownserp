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
ownserp serve --http
ownserp serve --http --bind 127.0.0.1:9000 --bearer-token-file /etc/ownserp/tokens
```

- The default bind is `127.0.0.1:8777`.
- The MCP endpoint answers on `/` and on every other path that is not a health route, `/metrics`, or `/v1`. `/mcp` works.
- The server keeps no MCP session and answers each request with one JSON body. It speaks the MCP protocol versions `2026-07-28` and `2025-11-25`.
- A bind beyond loopback needs a bearer token and `session_budget_credits`, or the server refuses to start with `ownserp.config_error`. The message names every missing setting at once. `per_call_credit_ceiling` stays optional, and `ownserp doctor --http` warns when it is missing on such a bind.
- At startup the server logs a warning when it has no bearer token, when neither `session_budget_credits` nor `per_call_credit_ceiling` is set, and when the bind is `0.0.0.0` or `::` with no allowed hosts. The first two can only happen on a loopback bind, because a bind beyond loopback refuses to start without a token and a budget. It logs the trusted proxies when there are any. `ownserp doctor` lists the same spending warning: `spending is not capped; set session_budget_credits and per_call_credit_ceiling`.
- The startup work that touches files or the OS runs on a blocking thread, outside the async runtime: opening the ledger, loading the arguments key, and loading the TLS roots. This holds for stdio too.
- `ownserp mcp-config --client <client> --url <URL>` prints a client entry for a running server. The token never appears in it: the entry refers to `OWNSERP_BEARER_TOKEN` in the client's environment, or holds a placeholder where the client cannot read a variable. A plain `http://` URL is accepted only for `127.0.0.1`, `localhost`, or `[::1]`.

### Container

The image is `ghcr.io/devops-infinity/ownserp`. It runs `ownserp serve --http` as the user `ownserp` (uid 10001) and sets:

- `OWNSERP_BIND=0.0.0.0:8777`
- `OWNSERP_LEDGER_DIR=/var/lib/ownserp/ledger`
- `OWNSERP_IN_CONTAINER=1`

`/var/lib/ownserp` is a volume, so the ledger and its key survive a new container. A health check reads `/readyz` every 30 seconds.

The bind reaches beyond the container, so the server needs a bearer token, an allowed host list, and a session budget. Without `OWNSERP_SESSION_BUDGET_CREDITS` the container refuses to start. Add `OWNSERP_PER_CALL_CREDIT_CEILING` to cap one call too:

```sh
docker volume create ownserp-data
docker run -d --name ownserp \
  -p 127.0.0.1:8777:8777 \
  -v ownserp-data:/var/lib/ownserp \
  -e SERPER_API_KEY \
  -e OWNSERP_BEARER_TOKENS \
  -e OWNSERP_ALLOWED_HOSTS=localhost,127.0.0.1 \
  -e OWNSERP_SESSION_BUDGET_CREDITS=5000 \
  ghcr.io/devops-infinity/ownserp:latest
```

Set `SERPER_API_KEY` and `OWNSERP_BEARER_TOKENS` in your shell first, so neither lands in your shell history. To use a token file, mount it read-only and set `OWNSERP_BEARER_TOKEN_FILE` to its path inside the container. The file must belong to uid 10001 and have mode `600`.

### MCPB bundle

The bundle starts `ownserp serve` over stdio. The host asks for the Serper API key, keeps it in the OS keychain, and passes it as `SERPER_API_KEY`.

## Routes and authentication

The open routes take no token and skip the `Host` and `Origin` checks:

- `GET /healthz` answers `200 ok` while the process runs.
- `GET /startupz` answers the same.
- `GET /readyz` answers `200 ready`, or `503` with a problem body that holds only the `code`. See Readiness below.

Every other route passes these checks, in this order:

1. A request that carries an `Origin` header is refused with `403` and `ownserp.origin_refused`. Browsers send `Origin`, so the server never answers a web page.
2. A `Host` header that is not on the allowed list is refused with `403` and `ownserp.host_refused`. So is a missing, malformed, or repeated `Host`.
3. With bearer tokens set, a missing or wrong token is refused with `401` and `ownserp.unauthorized`, plus `WWW-Authenticate: Bearer`. A locked address is refused with `429` and `ownserp.auth_rate_limited`. See Lockout below.
4. When the server is full, the request is refused with `503` and `ownserp.busy`, plus `Retry-After: 1`.

The protected routes:

- `GET /metrics` returns the counters described below.
- `/v1/<tool>`, `GET /v1/tools`, and `GET /v1/openapi.json` are the REST surface. `docs/tools.md` describes them.
- Every other path is the MCP endpoint.

Every answer carries `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`, `X-Frame-Options: DENY`, and `Referrer-Policy: no-referrer`. Every request gets an `X-Request-Id` answer header. A client may send its own `X-Request-Id` of 1 to 128 letters, digits, `-`, `_`, or `.`, and the server keeps it. A `traceparent` header is read, and its trace id goes into the audit line.

## Request limits

- 256 connections at once. A client address may hold 16 of them. IPv6 addresses in one `/64` count as one address. Loopback and the trusted proxies are exempt from the per-address cap.
- A connection over a cap is answered `503` with `ownserp.busy` and closed.
- The request headers must arrive within 10 seconds, and the body within 30 seconds.
- On a keep-alive connection the 10 second header timer starts again when an answer is flushed. A connection that then sends nothing is closed 10 seconds later.
- A body may be at most 1 MiB. A larger REST body answers `413`.
- 128 requests may run at once. With more than one bearer token, one caller may hold at most 112 of them, so one caller cannot take every slot.
- A connection whose client stops reading for 30 seconds is closed.
- One tool call may take `request_timeout_secs` times 3 attempts, plus 1.25 seconds of backoff: 91.25 seconds with the default. `resolve` waits at least 90 seconds per attempt.
- Over HTTP, a request that runs 10 seconds past the longest tool deadline is answered `504` with `ownserp.deadline_exceeded`.

## Lockout

- Five failed tokens from one client address within 60 seconds lock that address for 30 seconds. IPv6 addresses in one `/64` count as one.
- Only a request that sends an `Authorization` header counts as a failure.
- A locked address gets `429` with `ownserp.auth_rate_limited` and a `Retry-After` header with the seconds left. A correct token still passes.
- The server tracks at most 1,024 addresses and drops the oldest first.
- Behind a reverse proxy, set `trusted_proxies`, or every client shares the proxy's address and one bad client locks out the rest.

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

A refused connection is logged at most once every 10 seconds, and a `503` from `/readyz` at most once a minute. `/metrics` counts every one.

## Metrics

`GET /metrics` returns one JSON object:

- `calls`, `errors`, and `inflight`: tool calls served, failed, and running.
- `byTool`: calls per tool.
- `routes`: per route, `requests`, `latencyMsSum`, and `latencyMsMax`.
- `statusClasses`: answers counted by `1xx` to `5xx`.
- `refusedConnections`: `overCap`, `perIpCap`, `headerTimeout`, `unanswered`, and `writeTimeout`.
- `auth`: `failures`, `lockouts`, and `lockedRefusals`.
- `callers`: per token name, `requests`, `refused`, and `toolCalls`.
- `readiness`: `ready`, and `problem` with the full error body when not ready.
- `ledger`: `healthy`, `stale`, `calls`, `creditsSpent`, `tokensServed`, `tokensSaved`, `cacheHits`, `queued`, `queuedOldestSecs`, `lost`, `lostCredits`, and, with a budget set, `budgetCredits` and `budgetRemaining`.

Any valid token can read `/metrics`, so every caller sees the counts of every other caller.

## Readiness and shutdown

`/readyz` answers `503` in three cases:

- `ownserp.shutting_down`: the server is draining.
- `ownserp.auth_missing`: no API key was found at startup.
- `ownserp.ledger_fault`: the ledger failed its last write. A readiness check on an unhealthy ledger tries to recover, at most once every 2 seconds, and readiness returns once a write succeeds. A check on a healthy ledger skips that step.

The `503` body holds only the code. The detail goes to the log and to `readiness.problem` in `/metrics`.

On `SIGTERM`, `SIGHUP`, or Ctrl-C the server shuts down in steps:

1. `/readyz` turns `503`, and new connections are still accepted for 3 seconds so a load balancer can move away.
2. The listener stops. Running calls get up to 10 seconds to finish.
3. Calls still running are cancelled. A cancelled paid call is recorded at its estimate.
4. Connections still open after 3 more seconds are closed.
5. Ledger rows still queued in memory are written. A stdio session does the same when it ends.

## The ledger

The ledger is `calls.jsonl` in the ledger folder. Each line is one call: the tool, the endpoint, an HMAC of the arguments under `args.key`, the estimated and actual credits, the duration, the status, the bytes and tokens served, and whether the cache answered. Each line holds the SHA-256 hash of the line before it, so an edit or a cut breaks the chain.

- Several servers and commands may share one ledger. Each holds a file lock only while it reads or writes, and waits up to 5 seconds for it.
- `calls.reservations.jsonl` beside the ledger holds one record per process that has credits reserved but not yet recorded: its owner id, its process id, the credits, and the time in Unix milliseconds. It is rewritten under the same lock through `calls.reservations.jsonl.tmp`, so the session budget holds across every process that shares the folder. A record older than 600 seconds, or dated that far in the future, is ignored and dropped on the next write. A damaged file refuses paid calls with `ownserp.ledger_fault` until you remove it or run `ownserp audit rotate`. `ownserp audit verify` does not read it.
- When a write fails, the row waits in memory, up to 256 rows, and is retried from 500 milliseconds up to every 30 seconds. The ledger counts as unhealthy until a write succeeds. A row that cannot wait is counted as lost.
- The chain is not keyed. A local user who can write the folder can rewrite the whole chain, so keep the folder owner-only.
- `ownserp doctor` warns when `calls.jsonl` passes 64 MiB.

The commands:

- `ownserp audit verify` reads the chain and names its state: `absent`, `healthy`, `repairable_tail`, `damaged_chain`, `newer_format`, `foreign`, `not_regular`, or `busy`, each with the next step. It exits 0 for `absent`, `healthy`, and `repairable_tail`, and 1 otherwise. `--json` prints `verified`, `state`, `path`, `exists`, `rows`, and `error`. `--ledger-file` checks another file, such as an archive.
- A `repairable_tail` needs nothing by hand. The next `serve` or recorded call trims the partial last line and keeps every complete row.
- `ownserp audit rotate` verifies the chain, renames the file to `calls-<unix seconds>.jsonl`, and deletes `calls.reservations.jsonl` and its `.tmp` file. The next write starts a fresh chain, and the session budget starts again at 0. A running server on Linux or macOS picks up the fresh chain on its next write. On Windows, restart it.
- `ownserp audit rotate --archive-damaged` archives a `damaged_chain` ledger and counts the good rows before the break. The archive keeps every row for review. It refuses a `newer_format` ledger and leaves the file in place.
- `ownserp audit remove` lists the files it would delete, one `would remove` line each, and exits 2 without deleting anything. With nothing to delete it says so and exits 0. When it cannot list the folder, it exits 1 and the message names the folder.
- `ownserp audit remove --yes` deletes `calls.jsonl`, every `calls-*.jsonl` archive, `calls.reservations.jsonl` and `calls.reservations.jsonl.tmp`, `args.key`, and any `args.key.*` temporary file. It names each file it removed. A new key is made on the next call.

Every audit command takes `--profile` and `--ledger-dir`, and reads only the ledger folder, so it works without an API key or a token.

## Bill of materials

```sh
ownserp sbom --output ownserp.cdx.json
```

`ownserp sbom` writes a CycloneDX 1.6 JSON bill of materials from `Cargo.lock`, on standard output or to `--output`. It finds the first `Cargo.lock` in the current folder or a folder above it, or reads `--lockfile`. It refuses, with exit code 2, a lock file whose `ownserp` version differs from the binary, and an `--output` file that exists unless `--force` is given.

The bill lists only what ships: the crates reachable from the workspace members through their normal and build dependencies. Dev-dependencies, such as `wiremock`, and the crates only they pull in are left out.

Every GitHub release attaches the bill for its version as `ownserp-X.Y.Z.cdx.json`. Its checksum is in `sha256.sum`, which the release signs with minisign as `sha256.sum.minisig`, so `minisign -Vm sha256.sum` and `grep "ownserp-X.Y.Z.cdx.json" sha256.sum | sha256sum --check` prove the file. `README.md` holds the public key.

## Caddy in front

Caddy terminates TLS and keeps the original `Host` header. Run the server on loopback and point Caddy at it:

```text
serp.example.com {
	reverse_proxy 127.0.0.1:8777
}
```

Start the server with the public host allowed and Caddy trusted:

```sh
OWNSERP_ALLOWED_HOSTS=serp.example.com,127.0.0.1 \
OWNSERP_TRUSTED_PROXIES=127.0.0.1/32 \
ownserp serve --http --require-token --bearer-token-file /etc/ownserp/tokens
```

- `OWNSERP_ALLOWED_HOSTS` must name the host clients send. `127.0.0.1` keeps local checks such as `tools/smoke.sh` working.
- `OWNSERP_TRUSTED_PROXIES` lets the server read the client address from the `X-Forwarded-For` header Caddy adds, so the lockout and the logs see the real client.
- `--require-token` keeps the server from starting without a token, even on loopback.
- A client connects to `https://serp.example.com/mcp` with `Authorization: Bearer <token>`.

## Checking a deployment

```sh
tools/smoke.sh
OWNSERP_BEARER_TOKEN_FILE=/etc/ownserp/tokens tools/smoke.sh http://127.0.0.1:8777
```

`tools/smoke.sh` calls a running server. It starts none.

- It checks `/healthz`, `/startupz`, `/readyz`, `/metrics`, the MCP `initialize` and `tools/list` calls, `/v1/tools`, `/v1/usage`, and `/v1/openapi.json`.
- The default base URL is `http://127.0.0.1:8777`. Plain `http` is allowed only for a loopback host.
- It sends the token of the first entry in `OWNSERP_BEARER_TOKEN_FILE`, or in `OWNSERP_BEARER_TOKENS` when no file is set. It passes the token to curl through a file descriptor, never on the command line.
- `OWNSERP_PROTOCOL_VERSION` sets the MCP version it announces, `2025-11-25` by default.
- When a probe fails, it prints the first 400 bytes of the answer, where the server puts its remedy. It exits 0 when every check passes, 1 when one fails, and 2 on a bad command line.

`ownserp doctor --http` checks the settings as `serve --http` would, without starting a server.
