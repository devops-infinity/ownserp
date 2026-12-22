# Operations

How to run the server, what each HTTP route does, the limits it holds, the commands for the ledger (the record of every call and its credits), and how to run it in a container. `docs/configuration.md` lists every setting named here, and `docs/troubleshooting.md` lists every error code.

## Run the server

### Over stdio

```sh
ownserp serve
```

An MCP client starts this command and talks over standard input and output. `ownserp mcp-config --client <client>` prints the entry for the client's config file, and `--url <URL>` prints the entry for a running HTTP server: plain `http://` works with every local address and local name, and a public host needs `https://`. Stdio needs no token and has no rate limit.

Before it serves, over stdio or HTTP, `ownserp serve` writes the built-in agent skill into the skills folder of each client it finds under the home folder. A copy that differs is replaced, also one that you edited, and the old text is not kept. A symbolic link stays, and the skill lands in the file or folder it points to. An older build never replaces the copy of a newer one at startup, while `ownserp skill install` always writes the copy of the build that runs it. `ownserp skill auto-install off` turns the install off.

When the client closes the input, calls without a `runOnceKey` are cancelled, and the process waits for calls with one up to their own deadlines, 5 minutes at most, so their answers are stored. A stop signal ends that wait and cancels them.

### Over HTTP

```sh
ownserp token create laptop
ownserp serve --http
```

- The server listens on `127.0.0.1:8777`. `--bind` picks another address.
- It serves MCP over Streamable HTTP on `/mcp`, and the REST routes under `/v1`. It speaks MCP protocol versions `2026-07-28` and `2025-11-25`.
- It requires a bearer token on every bind and refuses to start without one; a client on this machine that should need no token uses stdio.
- `session_budget_credits` caps what all callers spend together, and `per_call_credit_ceiling` caps one call. Without a budget the server starts on every bind and warns that spending is not capped.
- The server speaks plain HTTP, so tokens and results cross the network in clear text. Bind it to loopback, or to a private address that only trusted clients reach, and keep the port closed to the public internet.
- `ownserp doctor --http` checks the settings as `serve --http` would, without starting a server.

## Tokens

```sh
ownserp token create ci --expires-in-days 90
ownserp token list
ownserp token revoke ci
ownserp token remove ci --yes
```

- `token create <name>` prints the token once and stores only its SHA-256 hash. `--expires-in-days` takes 1 to 3650. Without it, the token never expires.
- `token list` shows each token's id, name, status (`active`, `expired`, or `revoked`), creation time, and expiry. It never shows the token.
- `token revoke` marks the token revoked and keeps the entry. `token remove --yes` deletes the entry. When no active store token or static token keeps that name, both also delete the name's stored `runOnceKey` answers, so a new token given the same name cannot replay them.
- A running server reads the store again within about one second, so a change needs no restart.
- To rotate a token, create the replacement, move the client to it, then revoke the first one.
- Static tokens come from `OWNSERP_BEARER_TOKENS`, or from a file of `name:token` lines named by `--bearer-token-file` or `OWNSERP_BEARER_TOKEN_FILE`.
- A bad entry in the token store, the token file, or `OWNSERP_BEARER_TOKENS` is skipped and lets nobody in, and the good entries work. The log and `ownserp doctor` name each one by its position or name, never by its token. Of two entries with one name, the first one counts, and a static token wins over a store token. `serve --http` refuses to start only when no usable token is left.
- A token file, token store, or `callers.json` that the group or other users can read or write gets mode 600 when this user owns it, with a warning in the log. The folder of the token store and the ledger folder lose the write permission of others in the same way.
- A change to the token file or to `OWNSERP_BEARER_TOKENS` needs a restart, while the token store is read again within a second.

## Routes

The probes need no token:

- `GET /healthz`: answers `200 ok` while the process runs.
- `GET /startupz`: answers the same.
- `GET /readyz`: answers `200 ready`, or `503` with the code that blocks readiness. See Probes.

Every other route needs a bearer token and a `Host` header the server accepts. With no `allowed_hosts` list, that is the bind address and every local address and name: loopback, private, link-local, and 100.64.0.0/10 addresses, names without a dot, and names under `.localhost`, `.local`, `.lan`, `.home`, `.home.arpa`, `.internal`, `.corp`, and `.localdomain`. So a client on the same network reaches `http://192.168.1.5:8777/mcp` with nothing to set. A request with an `Origin` header, as a browser sends, passes when that origin is local too, and is refused from any public web page:

- `POST /mcp`: the MCP endpoint. Every path outside the probes, `/metrics`, and `/v1` reaches it too.
- `GET /metrics`: the counters listed under Metrics.
- `GET /v1/tools`: the tools this token may call.
- `GET /v1/tools/<tool>`: one tool, with its arguments and their bounds.
- `/v1/<tool>`: calls a tool. Send `POST` with a JSON body. `status`, `usage`, `locations`, and `resolve` also take `GET` with query parameters.
- `GET /v1/openapi.json`: the OpenAPI document.
- `GET /v1/capabilities`: the prices, the limits, the argument bounds, and the route map.
- `GET /v1/skill`: the agent skill as Markdown.
- `GET /v1/tasks/<taskId>`: an MCP task this token started. See Tasks.
- `POST /v1/tasks/<taskId>/cancel`: cancels that task.

Every answer carries an `X-Request-Id` header, and a problem body names the same id in `instance`.

## Limits

- Rate limit: each caller gets `rate_limit_per_minute` requests a minute, 600 by default, with a burst of one tenth of that, at least 10. The caller is the bearer token name. A caller over the limit gets `429` with `ownserp.rate_limited` and `Retry-After`. Answers carry `RateLimit-Limit` and `RateLimit-Remaining`. The probes do not count. `/metrics` counts, but it skips the cap on calls in flight. `0` turns the limit off.
- Body size: a request body may be at most 1 MiB. A larger body gets `413`.
- Timing: the headers must arrive within 10 seconds and the body within 30 seconds. A late body gets `408`.
- In flight: the server runs 128 requests at once. With a token store or more than one static token, one caller may hold 112 of them. A request over either cap gets `503` with `ownserp.busy`.
- Connections: 256 at once, 16 for each client address (an IPv6 client counts as its /64), and 64 for each IPv6 /48. Loopback clients are exempt from both address caps. A connection closes after 10 minutes, or when its client stops reading for 30 seconds.
- Lockout: five failed tokens from one address within 60 seconds lock that address for 30 seconds, with `429` and `ownserp.auth_rate_limited`. A correct token still works during the lock, both one that `ownserp token create` printed and a static one from `OWNSERP_BEARER_TOKENS` or a token file. Every wrong or missing token is refused until the lock ends. Behind a reverse proxy every client has the proxy's address, so a stranger can start this lock for all of them; it then costs a client with a correct token nothing. The remaining risk is that a static token can be guessed at during a lock too, which its 32 characters with at least 10 distinct ones make hopeless.
- Deadline: a request that runs 10 seconds past the longest tool deadline gets `504` with `ownserp.deadline_exceeded`. `request_timeout_secs` sets the time for one request to Serper.

## Caller policy

`callers.json`, in the folder of the token store, gives each bearer token name its own tools and limits:

```json
{"callers": {"ci": {"tools": ["search", "usage"], "callsPerMinute": 60, "callsPerDay": 5000, "creditsPerDay": 2000, "powerCredits": 5000}}}
```

- `tools` lists the only tools the caller sees and calls. The MCP initialize instructions and `prompts/get` follow the same list. Leave it out to allow every enabled tool.
- `callsPerMinute`, `callsPerDay`, and `creditsPerDay` cap the caller's calls and the credits they spend. Leave one out for no limit.
- `powerCredits` lets this caller's paid calls run up to that many credits of the shared ledger spend, in place of the lowest session budget. Values are 1 to 1000000000.
- A caller with no entry, and stdio, have no caller limits. The session budget still caps what all callers spend together.
- An entry whose name no token has changes nothing, and one warning names it. It holds again as soon as a token gets that name.
- A free call still works when `creditsPerDay` is used up, and `usage` works when `callsPerDay` is used up too.
- `callsPerDay` and `creditsPerDay` count the caller's ledger rows of the last 24 hours plus its calls in flight in every process on the ledger, so they hold across processes and restarts. A call is one recorded request, so each research angle and page read counts. Each server process counts `callsPerMinute` in memory. A free call (`locations`, `resolve`, `status`), and a search or scrape answered from the cache or shared with an identical call in flight, also writes a row. For a caller with `callsPerDay` or `creditsPerDay`, it holds one call with no credits under the ledger lock until its row is written. `usage` writes no row and holds nothing.
- The file must be owner-only, owned by the user that runs the server, and at most 64 KiB. A broken file stops `serve --http` at startup. A running server reads a changed file within a second and keeps the last good copy when the change does not load.

## Tasks

A client that declares the MCP tasks extension gets a task back from `batch`, `scrape`, `resolve`, and `research`, instead of the answer.

- Only the token that started a task can read or cancel it. A task started over stdio lives only in that process.
- One caller runs at most 16 tasks at once, a quarter of the 64 the server runs, so a few tokens cannot take every task slot.
- Any other token, an unknown id, and a task past its keep window all get the same answer: `ownserp.bad_request`, as a `404` over REST.
- The server keeps a finished task for 1 hour after it ends. A restart forgets every task. Stored `runOnceKey` answers live in the ledger folder, so they survive a restart for 24 hours.
- `tasks/cancel`, or the REST cancel route, asks a working task to stop. Read the task again for its final status. A cancelled paid call may still have been billed.
- Send a `runOnceKey` with every call that may become a task. Within 24 hours, on any server or command that shares the ledger folder, the same caller (the same bearer token, or stdio and command-line calls, which share one scope) sending the same call with the same key returns the stored answer at 0 credits.
- `GET /v1/tasks/<taskId>` (and `HEAD`) answers `200` with `taskId`, `status`, `createdAt`, `lastUpdatedAt`, and, once the task ended, `result` (the JSON `POST /v1/<tool>` answers) or `error` (the problem document). A working task adds `Retry-After: 2`.
- `POST /v1/tasks/<taskId>/cancel` takes no body or `{}`, and any other body gets `422`. It answers `202` with `Location` and `Retry-After: 2` when the task was working, and `200` with the task unchanged when it had already ended.
- Revoking a token does not stop its running tasks. Each runs out its deadline, and the revoked token can no longer read it.

## Probes

`/readyz` answers `503` with one of these codes:

- `ownserp.shutting_down`: the server is draining.
- `ownserp.auth_missing`: no Serper API key was found at startup.
- `ownserp.ledger_fault`: the ledger or its reservation file failed its last read or write.
- `ownserp.token_store_unreadable`: the token store has not loaded for over 60 seconds.

The `503` body names only the code. The detail goes to the log and to `readiness.problem` in `/metrics`. Readiness comes back on its own once the fault clears.

## Metrics

`GET /metrics` returns one JSON object:

- `calls`, `errors`, and `inflight`: tool calls served, failed, and running.
- `byTool`: calls for each tool.
- `tasks`: MCP tasks running and kept.
- `routes`: requests and latency for each route.
- `statusClasses`: answers counted from `1xx` to `5xx`.
- `refusedConnections`: connections refused by each cap or timeout.
- `auth`: failed tokens, lockouts, and the state of the token store.
- `rateLimited`: requests refused by the rate limit.
- `callers`: requests, refusals, and tool calls for each token name.
- `callerPolicy`: the state of `callers.json`, or `null` without one.
- `readiness`: `ready`, and the full `problem` when not ready.
- `ledger`: its health, rows, credits spent, and the budget left when a budget is set.

`/metrics` lists every caller, so a token whose caller has an entry in `callers.json` gets `403` with `ownserp.caller_refused`.

All logs go to standard error. Every tool call writes one audit line under the target `ownserp::audit` with the surface, the caller, the tool, the outcome, the duration, the argument names (never their values), the request id, and the trace id.

## Shutdown

On Ctrl-C, SIGTERM, or SIGHUP, the server stops in steps:

1. `/readyz` answers `503`, and connections are still accepted for 3 seconds, so a load balancer can move away. A server on a loopback address with nothing in flight skips these 3 seconds.
2. The listener stops. Running calls get up to 10 seconds to finish.
3. Calls still running are cancelled. A cancelled paid call is recorded at its estimate.
4. Connections still open after 3 more seconds are closed.
5. Calls that were cancelled get up to 3 seconds to record their row, and ledger rows still queued in memory are written.

Together that is up to 19 seconds. A second signal cancels the running calls at once and goes straight to step 5. `docker stop` kills a container after 10 seconds, so give it more: `docker run --stop-timeout 30`, or `stop_grace_period: 30s` in a Compose file.

When the server's async runtime makes no progress for 60 seconds, the process exits with code `75`, so its supervisor restarts it.

## The ledger

The ledger is `calls.jsonl` in the ledger folder. Each line is one call: the tool, the credits, the duration, the status, and an HMAC of the arguments under the key in `args.key`. Each line holds the SHA-256 hash of the line before it, so an edit or a cut breaks the chain. The session budget counts the credits in one chain.

- Several servers and commands may share one ledger. Each holds a file lock only while it reads or writes, and waits up to 5 seconds for it.
- `calls.reservations.jsonl` holds the credits each process has reserved but not yet recorded, so the budget holds across processes. A claim not renewed for 600 seconds, because its process died, keeps counting, and a server that then sees it unrenewed for 120 seconds of its own running time records it once as an `abandoned` row. So a machine that slept, or a clock that jumped, never counts a live call twice. A damaged file is moved aside as `calls-<unix seconds>-reservations-damaged.jsonl` by the next paid call, and every claim that can still be read is kept.
- `run-once.jsonl` holds each `runOnceKey` claim: the caller, the tool, the key, a hash of the arguments, whether it still runs, was answered, or has an unknown outcome, and its times. The `run-once` folder holds one file per stored answer, and `run-once.lock` makes the claims atomic across processes. All of them are owner-only. A damaged store is moved aside as `run-once-<unix seconds>-damaged.jsonl` by the next keyed call, and every key that can still be read is kept; a repeat of a lost key pays again. A store written by a newer ownserp build is refused, not damaged: run the newest build on every process on that ledger folder and keep the store.
- A damaged ledger repairs itself: the next start or call moves the file aside as `calls-<unix seconds>-damaged.jsonl` and starts a new chain that carries the credits of every row that can still be read, and each caller's last 24 hours. The log, `ownserp doctor`, and for 24 hours a note in `usage` say so. A file that a newer ownserp build wrote, a link, and a file that is no ledger stay as they are, and paid calls stop.
- A damaged `args.key` is moved aside as `args.key.damaged-<unix seconds>`, and a new one is made. The chain goes on.
- A row that fails to write waits in memory, up to 256 rows, and is retried. Readiness stays off until a write succeeds.
- The chain is not keyed, so a local user who can write the folder can rewrite it. Keep the folder owner-only.

The commands:

- `ownserp audit verify` checks the chain and the reservation file, and names the state (`absent`, `healthy`, `repairable_tail`, `damaged_chain`, `newer_format`, `foreign`, `not_regular`, or `busy`) with the next step. It exits `0` when the chain verifies and calls can be recorded, and `1` when not. `--json` prints the result as JSON, and `--ledger-file` checks another file, such as an archive.
- `ownserp audit rotate` verifies the chain and archives it as `calls-<unix seconds>.jsonl`. The fresh chain starts with each caller's ledger rows of the last 24 hours, summed per hour, so `callsPerDay` and `creditsPerDay` keep holding, and the session budget starts again at zero. It deletes nothing. `--archive-damaged` archives a broken chain the same way, with each caller's last 24 hours carried and the session budget at zero. A running server on Linux or macOS picks up the fresh chain on its next write. On Windows, restart it. `--dry-run` shows the rows it would archive and changes nothing, and `--json` prints the result as JSON.
- On Linux and macOS, the ledger rotates by itself when a write leaves it larger than 64 MiB. The archive is named the same way. The fresh chain carries the credits of the old one, so the session budget keeps counting, plus each caller's last 24 hours and any abandoned credits. `usage` counts calls, tokens, and each caller's own totals again from that point, and lists the carried credits under the `carried` tool.
- `ownserp audit clear-reservations --yes` deletes the reservation file under the ledger lock. Use it when a folder or a link at `calls.reservations.jsonl.tmp` stands in the way of paid calls. Each running process writes its claim again within 60 seconds.
- `ownserp audit remove --yes` deletes the ledger, its archives, every file that was moved aside, the reservation file, the run-once store, and `args.key`. It removes nothing while a server uses the ledger or the run-once store. This removes the spend history.

Without `--yes`, `clear-reservations` and `remove` only list what they would delete, and exit `2` when the list is not empty. `--json` prints both lists. Every audit command takes `--profile` and `--ledger-dir`, and needs no API key and no token.

## Run in a container

The image is `ghcr.io/devops-infinity/ownserp`. It runs `ownserp serve --http` as uid 10001 and sets:

- `OWNSERP_BIND=0.0.0.0:8777`
- `OWNSERP_LEDGER_DIR=/var/lib/ownserp/ledger`
- `OWNSERP_TOKEN_STORE=/var/lib/ownserp/tokens.json`
- `OWNSERP_IN_CONTAINER=1`

`/var/lib/ownserp` is a volume that holds the ledger, its key, and the token store. Mount a named volume there, or they are lost with the container. A health check reads `/readyz` every 30 seconds.

Every HTTP server needs a bearer token:

```sh
docker volume create ownserp-data
docker run --rm -v ownserp-data:/var/lib/ownserp \
  ghcr.io/devops-infinity/ownserp:latest token create docker
docker run -d --name ownserp --stop-timeout 30 \
  -p 127.0.0.1:8777:8777 \
  -v ownserp-data:/var/lib/ownserp \
  -e SERPER_API_KEY \
  ghcr.io/devops-infinity/ownserp:latest
```

- The first `docker run` prints the token once. Copy it into the client.
- Set `SERPER_API_KEY` in your shell first, so the key stays out of your shell history.
- Manage tokens while the server runs with `docker exec ownserp ownserp token list`, and the same for `create`, `revoke`, and `remove`.
- To cap spending, put `session_budget_credits` and `per_call_credit_ceiling` in a profile on the data volume and name it with `-e OWNSERP_PROFILE=/var/lib/ownserp/profile.toml`.
- The profile must belong to uid 10001 or root. One of uid 10001 that others can write gets mode 600, and one of root that others can write stops the start.
- Publish the port on loopback, as above, or on a private address, such as `-p 10.0.0.5:8777:8777`. Clients that call it by a public host name need that name in `OWNSERP_ALLOWED_HOSTS`.

## Check a deployment

```sh
OWNSERP_BEARER_TOKEN="$(ownserp token create smoke --expires-in-days 1)" scripts/smoke.sh -- http://127.0.0.1:8777
ownserp token remove smoke --yes
```

`scripts/smoke.sh` probes a running server and starts none. It checks the probes, `/metrics`, the MCP handshake and `tools/list`, `/v1/tools`, `/v1/usage`, `/v1/openapi.json`, `/v1/capabilities`, `/v1/skill`, a call to `/v1/status`, and that `/v1/tasks/<random id>` answers `404` with `ownserp.bad_request`. It sends a token over plain HTTP to every local address and local name, as listed above for `Host`, and to a public host only over `https://`. It exits `0` when every check passes and `1` when one fails, when the base URL is not valid, or when no token is set.

## Score search quality

`ownserp eval` sends a set of queries and scores the results against what each query should return:

```sh
ownserp eval --file docs/example-golden.json --max-credits 10
```

The file is a golden file: a JSON array of cases. `docs/example-golden.json` holds an example. Each case takes these fields, and any other field is refused:

- `query`: the text to search for. It is required and may not be blank.
- `tool`: the search tool to call, one of `search`, `images`, `news`, `places`, `maps`, `videos`, `shopping`, `scholar`, and `patents`. The default is `search`.
- `gl` and `hl`: the country and language codes sent with the query. Both are optional.
- `expectUrls`: the result URLs the query should return.
- `expectHosts`: the hosts the results should come from.
- `maxAgeDays`: how old a dated result may be, in days, and still count as fresh, from 1 to 36500. A case without it does not measure freshness.

Each case needs at least one entry in `expectUrls` or `expectHosts`, and no entry may be blank. The URL of a result is its `link`, or its `website` when it has no link, as places and maps results do.

An expected URL matches a result only when the two are equal after both are normalized: surrounding spaces and trailing slashes are dropped, and letters are lowercased. `https://c.example/page` matches `https://C.example/page/` and does not match `https://c.example/page2`. An expected host matches the same host and each of its subdomains, so `b.example` matches `docs.b.example` and does not match `notb.example`. Letter case and a leading or trailing dot do not matter for hosts.

Each case reports a hit when any expectation is met, its recall (the share of expectations met), its reciprocal rank (one over the rank of the first result that met one), and its freshness (the share of dated results within `maxAgeDays`). The summary averages them over the cases and adds the 50th and 95th percentile latency and the credits spent.

Each case is a paid call at the price of its tool. It is reserved against the budget and written to the ledger like a tool command. The command refuses to start, and spends nothing, when the credits the cases plan pass `--max-credits`. These flags make it exit `1` when the run misses them:

- `--min-hit-rate`, `--min-recall`, `--min-reciprocal-rank`, and `--min-freshness`, each from 0 to 1. `--min-freshness` also fails when no case measured freshness.
- `--max-p95-ms`, the highest 95th percentile latency in milliseconds.

When the call of any case fails, the command exits with the code of the first one, such as `5` for `ownserp.upstream_failed`. A case that ran and missed its expectations changes the exit code only through a threshold. A malformed golden file, or a plan over `--max-credits`, exits `2`. `--json` prints the report as JSON.

## The passage model

`research` ranks the passages of each page it reads with a local model that runs on the CPU. The first `research` call that reads pages downloads it in the background, about 132 MB from huggingface.co, and answers by word match until the model is there. A failed download fails no call, and a later `research` tries again after 10 minutes. One download serves every ownserp process on the machine, and a process that ends early hands it to one of its own that goes on. To download it ahead of time, or to see what happened:

```sh
ownserp passage-model sync
ownserp passage-model status
```

`status` and `ownserp doctor` name a download that runs now and the last one that failed. `sync` downloads the model files and checks each one against its pinned size and SHA-256 before it saves it. It names each file on standard error before it downloads it. `--dry-run` lists the files and downloads nothing, and `--json` prints the list as JSON. Without the model, `research` picks passages by word match and adds a `passages_by_words` note.
