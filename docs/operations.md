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
- The credit and call numbers of the profile and of `callers.json` stop neither a start nor a call. `docs/tools.md` covers these reference numbers.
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
- A running server looks at the store and at the token file on every request that sends a token. A new token works at once, and a revoked or removed one stops on its next request.
- A token store or token file that cannot be read keeps its last good version in force, also for a token that the broken file would have removed, so run `ownserp token list` after an edit by hand. A server that starts on a broken store accepts no store token until the file reads again. Neither file is ever moved aside, because every caller would lose its access.
- To rotate a token, create the replacement, move the client to it, then revoke the first one.
- Static tokens come from `OWNSERP_BEARER_TOKENS`, or from a file of `name:token` lines named by `--bearer-token-file` or `OWNSERP_BEARER_TOKEN_FILE`.
- A bad entry in the token store, the token file, or `OWNSERP_BEARER_TOKENS` is skipped and lets nobody in, and the good entries work. The log and `ownserp doctor` name each one by its position or name, never by its token. Of two entries with one name, the first one counts, and a static token wins over a store token. `serve --http` refuses to start only when no usable token is left.
- A token file, token store, or `callers.json` that the group or other users can read or write gets mode 600 when this user owns it, with a warning in the log. The folder of the token store and the ledger folder lose the write permission of others in the same way.
- A change to `OWNSERP_BEARER_TOKENS` needs a restart, as a change to every variable does.

## Routes

The probes need no token:

- `GET /healthz`: answers `200 ok` while the process runs.
- `GET /startupz`: answers the same.
- `GET /readyz`: answers `200` with `ready`, or `503` with the code that blocks readiness. See Probes.

Every other route needs a bearer token and a `Host` header the server accepts. With no `allowed_hosts` list, that is the bind address and every local address and name: loopback, private, link-local, and 100.64.0.0/10 addresses, names without a dot, and names under `.localhost`, `.local`, `.lan`, `.home`, `.home.arpa`, `.internal`, `.corp`, and `.localdomain`. So a client on the same network reaches `http://192.168.1.5:8777/mcp` with nothing to set. A request with an `Origin` header, as a browser sends, passes when that origin is local too, and is refused from any public web page:

- `POST /mcp`: the MCP endpoint. Every path outside the probes, `/metrics`, and `/v1` reaches it too.
- `GET /metrics`: the counters listed under Metrics.
- `GET /v1/tools`: the tools this token may call.
- `GET /v1/tools/<tool>`: one tool, with its arguments and their bounds.
- `/v1/<tool>`: calls a tool. Send `POST` with a JSON body. `status`, `usage`, `locations`, and `resolve` also take `GET`: with their arguments as query parameters, such as `GET /v1/usage?live=true` for the account balance. A `GET` route names each query parameter that it does not read in the header `X-Ownserp-Ignored-Parameters`.
- `GET /v1/openapi.json`: the OpenAPI document.
- `GET /v1/capabilities`: the prices, the reference numbers, the limits, the argument bounds, and the route map.
- `GET /v1/skill`: the agent skill as Markdown.
- `GET /v1/tasks/<taskId>`: an MCP task this token started. See Tasks.
- `POST /v1/tasks/<taskId>/cancel`: cancels that task.

Every answer carries an `X-Request-Id` header, and a problem body names the same id in `instance`.

## Limits

- Requests: ownserp does not limit how many requests a caller sends in a time. A server that the internet can reach needs such a limit in its reverse proxy, such as Caddy.
- Body size: a request body may be at most 1 MiB. A larger body gets `413`.
- Timing: the headers must arrive within 10 seconds and the body within 30 seconds. A late body gets `408`.
- In flight: the server runs 128 requests at once. With a token store or more than one static token, one caller may hold 112 of them. A request over either cap waits for a free slot, and callers take turns, so one caller's crowd holds up nobody else. It waits at most as long as its own call may take, and only then gets `503` with `ownserp.busy`. The 30 seconds for its body start once it has a slot. `/metrics` and the health routes take no slot and never wait.
- Connections: 512 at once, 16 for each client address (an IPv6 client counts as its /64), and 64 for each IPv6 /48. Loopback clients are exempt from both address caps. A connection closes after 10 minutes, or when its client stops reading for 30 seconds.
- Lockout: five failed tokens from one address within 60 seconds lock that address for 30 seconds, with `429` and `ownserp.auth_rate_limited`. A correct token still works during the lock, both one that `ownserp token create` printed and a static one from `OWNSERP_BEARER_TOKENS` or a token file. Every wrong or missing token is refused until the lock ends. Behind a reverse proxy every client has the proxy's address, so a stranger can start this lock for all of them; it then costs a client with a correct token nothing. The remaining risk is that a static token can be guessed at during a lock too, which its 32 characters with at least 10 distinct ones make hopeless.
- Deadline: a request that runs 10 seconds past the longest tool deadline gets `504` with `ownserp.deadline_exceeded`. `request_timeout_secs` sets the time for one request to Serper.

## Caller policy

`callers.json`, in the folder of the token store, gives each bearer token name its own tools and reference numbers:

```json
{"callers": {"ci": {"tools": ["search", "usage"], "callsPerMinute": 60, "callsPerDay": 5000, "creditsPerDay": 2000, "powerCredits": 5000}}}
```

- `tools` lists the only tools the caller sees and calls. The MCP initialize instructions and `prompts/get` follow the same list. Leave it out to allow every enabled tool.
- `callsPerMinute`, `callsPerDay`, and `creditsPerDay` are numbers for reference. A call that passes one runs, and its answer carries one `number_passed` note. Leave one out, and nothing is said about it.
- `powerCredits` is this caller's number for the credits all callers spent in the ledger chain, in place of `session_budget_credits`.
- `usage` shows a caller its own numbers with what was used. `ownserp doctor` shows them for every caller in the file, and `/metrics` in `callerPolicy.referenceNumbers`. The log of the server names each call that passed one.
- An entry whose name no token has changes nothing, and one warning names it. It holds again as soon as a token gets that name.
- A number that is not a whole number of 0 or more is left out, and the log and `ownserp doctor` name it. It stops no start.
- `callsPerDay` and `creditsPerDay` count the caller's ledger rows of the last 24 hours, across every process on the ledger and every restart. A call is one recorded request, so each research angle and page read counts. Each server process counts `callsPerMinute` in memory. A free call (`locations`, `resolve`, `status`), and an answer from the cache or shared with an identical call in flight, also writes a row. `usage` writes no row.
- The file must be owner-only, owned by the user that runs the server, and at most 64 KiB. A running server reads a changed file within a second.
- A broken entry, such as one with an unknown tool or member, stops nothing, and the other callers keep their entries. Its caller gets the tools that the entry surely names and that the last good version of the entry allowed too. When the entry names none for sure, a running server keeps its last good version, and without one the caller gets no tool. The answers to that caller, the log, and `ownserp doctor` say so.
- A file that cannot be read as a whole keeps its last good version in force, and a caller whose token is newer than that version gets no tool. A server that starts on such a file starts, and allows no caller a tool until the file is fixed, which counts within a second.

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

`/readyz` answers `200` with `ready` while the server takes new work. When problems are open, the text goes on with their codes, such as `ready, with open problems: ledger.busy (reduced)`, so a check compares the status or the start of the text. Anybody can read this route, so it names no more than codes.

It answers `503` with one of these codes:

- `ownserp.shutting_down`: the server is draining.
- `ownserp.auth_missing`: no Serper API key is found.
- `ownserp.ledger_fault`: the ledger or its reservation file failed its last read or write.
- `ownserp.token_store_unreadable`: the token store has not been readable since the server started, and no static token is set.

The `503` body names only the code. The detail goes to the log and to `readiness.problem` in `/metrics`. Readiness comes back on its own once the fault clears.

## Metrics

`GET /metrics` returns one JSON object:

- `calls`, `errors`, and `inflight`: tool calls served, failed, and running. `waitingRequests` counts the requests that wait for a slot.
- `byTool`: calls for each tool.
- `tasks`: MCP tasks running and kept.
- `routes`: requests and latency for each route.
- `statusClasses`: answers counted from `1xx` to `5xx`.
- `refusedConnections`: connections refused by each cap or timeout.
- `auth`: failed tokens, lockouts, and the state of the token store.
- `callers`: requests, refusals, and tool calls for each token name.
- `callerPolicy`: the state of `callers.json`, the calls it refused, and each caller's reference numbers with what was used, or `null` without one.
- `readiness`: `ready`, and the full `problem` when not ready.
- `ledger`: its health, rows, credits spent, and the reference numbers of the profile with what was used.
- `openProblems`: the open problems of ownserp itself, each with `code`, `level`, `area`, `count`, `firstAt`, and `lastAt`.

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

When the async runtime of an HTTP server makes no progress for 60 seconds, the process exits with code `75`, so its supervisor restarts it. A stdio server has no supervisor, so it goes on, and after 120 seconds the problem `server.hung` tells it. Both are on record as that problem.

## The ledger

The ledger is `calls.jsonl` in the ledger folder. Each line is one call: the tool, the credits, the duration, the status, and an HMAC of the arguments under the key in `args.key`. Each line holds the SHA-256 hash of the line before it, so an edit or a cut breaks the chain. Credits are counted per chain.

- Several servers and commands may share one ledger. Each holds a file lock only while it reads or writes, and waits up to 5 seconds for it.
- `calls.reservations.jsonl` holds the credits each process has reserved but not yet recorded, so every process sees them. A claim not renewed for 600 seconds, because its process died, keeps counting, and a server that then sees it unrenewed for 120 seconds of its own running time records it once as an `abandoned` row. So a machine that slept, or a clock that jumped, never counts a live call twice. A damaged file is moved aside as `calls-<unix seconds>-reservations-damaged.jsonl` by the next paid call, and every claim that can still be read is kept.
- `run-once.jsonl` holds each `runOnceKey` claim: the caller, the tool, the key, a hash of the arguments, whether it still runs, was answered, or has an unknown outcome, and its times. The `run-once` folder holds one file per stored answer, and `run-once.lock` makes the claims atomic across processes. All of them are owner-only. A damaged store is moved aside as `run-once-<unix seconds>-damaged.jsonl` at the next start or keyed call, and every key that can still be read is kept; a repeat of a lost key pays again. A store written by a newer ownserp build is refused, not damaged: run the newest build on every process on that ledger folder and keep the store.
- A damaged ledger repairs itself: the next start or call moves the file aside as `calls-<unix seconds>-damaged.jsonl` and starts a new chain that carries the credits of every row that can still be read, and each caller's last 24 hours. The log, `ownserp doctor`, `usage`, and `problems` in the next answer say so. A file that a newer ownserp build wrote, a link, and a file that is no ledger stay as they are, and a start on them is refused. When that happens to the ledger of a running server, its paid calls go on, their rows wait in memory, and `/readyz` answers `503`.
- A ledger or run-once store of an earlier release is converted by itself when a server or a command opens it, under the exclusive lock. Every row stays, and the old ledger is kept beside the new one as `calls-<unix seconds>.jsonl`.
- `work-states` holds the list of the section "Problems of ownserp itself", the paid calls that run now, and who heard of what. It is owner-only and never holds arguments, results, or tokens. It drops a problem 7 days after it was over, and an open one that was not seen for 30 days. A damaged file in it is moved aside there.
- A damaged `args.key` is moved aside as `args.key.damaged-<unix seconds>`, and a new one is made. The chain goes on.
- `settles` in a row names the claim that its process had in the reservation file and the credits the row takes out of it. So a process that is killed between the row and the claim never counts a call twice. The hash does not cover it, and older releases read past it.
- A row that fails to write waits in memory, up to 256 rows, and is retried. Readiness stays off until a write succeeds.
- The chain is not keyed, so a local user who can write the folder can rewrite it. Keep the folder owner-only.

The commands:

- `ownserp audit verify` checks the chain and the reservation file, and names the state (`absent`, `healthy`, `repairable_tail`, `damaged_chain`, `newer_format`, `foreign`, `not_regular`, or `busy`) with the next step. It exits `0` when the chain verifies and calls can be recorded, and `1` when not. `--json` prints the result as JSON, and `--ledger-file` checks another file, such as an archive.
- `ownserp audit rotate` verifies the chain and archives it as `calls-<unix seconds>.jsonl`. The fresh chain starts with each caller's ledger rows of the last 24 hours, summed per hour, so `callsPerDay` and `creditsPerDay` keep their count, and the credit count starts again at zero. It deletes nothing. `--archive-damaged` archives a broken chain the same way, with each caller's last 24 hours carried and the credit count at zero. A running server on Linux or macOS picks up the fresh chain on its next write. On Windows, restart it. `--dry-run` shows the rows it would archive and changes nothing, and `--json` prints the result as JSON.
- On Linux and macOS, the ledger rotates by itself when a write leaves it larger than 64 MiB. The archive is named the same way. The fresh chain carries the credits of the old one, so the credit count goes on, plus each caller's last 24 hours and any abandoned credits. `usage` counts calls, tokens, and each caller's own totals again from that point, and lists the carried credits under the `carried` tool.
- `ownserp audit clear-reservations --yes` deletes the reservation file under the ledger lock. Use it when a folder or a link at `calls.reservations.jsonl.tmp` stands in the way of the reservation file. Each running process writes its claim again within 60 seconds.
- `ownserp audit remove --yes` deletes the ledger, its archives, every file that was moved aside, the reservation file, the run-once store, the work states, and `args.key`. It removes nothing while a server uses the ledger or the run-once store. This removes the spend history.

Without `--yes`, `clear-reservations` and `remove` only list what they would delete, and exit `2` when the list is not empty. `--json` prints both lists. Every audit command takes `--profile` and `--ledger-dir`, and needs no API key and no token.

## Problems of ownserp itself

When a part of ownserp fails, works in a lesser way, loses something, or cuts work off, it says so. Nobody has to look for it, and nothing leaves the machine.

- The next answer of any tool carries it in `problems`, also an answer that failed. The text of the answer ends with the same line. Each caller hears of a problem once, and once more when it is over. A new session hears of every open one again.
- The `instructions` of a new MCP session begin with the two worst open problems.
- A stdio client gets a log message (`notifications/message`) at once, and `notifications/tools/list_changed` when an edit changed its tools.
- `usage` lists every open problem and the latest 10 that are over. `ownserp doctor` lists all of them, and `ownserp doctor --json` holds them in `recordedProblems`.
- `/readyz` names the open ones by code and level, and `openProblems` in `/metrics` adds the area, the count, and the times.
- The log of the server names each change.

Each problem holds:

- `code`: the stable code, from the list below.
- `level`: `data_lost` (something that was kept is gone), `damaged` (a file could not be read or was open to others), `failed`, `reduced` (it works in a lesser way), or `recovered` (it works again, or ownserp repaired it).
- `area`, `message`, and `effect`: the part of ownserp, what happened, and what it means for the caller.
- `isOpen`, `firstAt`, `lastAt`, and `count`: whether it still counts, since when, when it was seen last, and how often.
- `whoCanFix`: `agent`, `operator`, `tool_itself`, or `developer`. `remedy` names the step.
- `place` and `version`: the place in the code or the part of the work, and the version that saw it last, for a report.
- `nextCall`: a typed free call that helps, when there is one.

A problem lasts until the same thing works again. One that nothing can solve, such as a lost row, counts as open for a day. The codes:

- Paid calls: `call.cut_off` (its process ended, it was cancelled, or its answer is lost, and it may have been billed) and `call.finished_late` (a call with a `runOnceKey` finished after its client left: the same call with the same key gets the answer for 0 credits).
- Ledger: `ledger.unwritten`, `ledger.busy` (another process holds it), `ledger.unrotated`, `ledger.rows_lost`, `ledger.row_cut` (the last row was half written), `ledger.replaced` (the file was removed, replaced, or cut short while ownserp ran), and `args_key.unusable`. Calls go on in each case.
- Stored answers: `run_once.unwritten` and `run_once.answer_dropped`.
- Serper: `serper.failing`, `serper.no_credits`, `serper.unknown_form` (its answers have a form this version does not know), `api_key.refused`, and `api_key.unusable`.
- Settings and access: `settings.updated` (a new version brought the profile up to date, told once), `settings.unusable`, `setting.without_effect`, `profile.unusable`, `token_store.unreadable`, `token_file.unreadable`, `caller_policy.unreadable`, `caller_policy.entry_unusable` (told to its caller only), and `file.was_shared` (other users could read or write a file until ownserp closed it).
- Files: `file.moved_aside`, `file.converted`, `skill_copy.unwritten`, and `problem_list.unsaved`.
- The rest: `connection.proxy` (no direct connection can be made), `passage_model.download`, `program.replaced` (a newer build is installed, and a reconnect loads it), `server.hung`, and `internal.error` (a bug, with its place in the code and the text of the error, from which quoted values, addresses, and long keys are left out).

`usage` also lists the paid calls that run now in `runningCalls`, each with `what` and `since`.

The list lives in `work-states` in the ledger folder, so a restarted server and every other session know it. A named caller sees the shared problems and its own, never those of another caller. A problem never holds arguments, results, a token, a folder path, or a proxy address.

## Start with a fault

A stdio server that a client started always answers, because a line on standard error reaches no AI.

- Without a usable API key, `usage`, `status`, and `locations` work, and every other call fails with `ownserp.auth_missing` until a key is stored.
- When the list of allowed tools or the ledger folder is not known, because the profile, a flag, or a variable is broken, only `usage` and `status` work. Every other call answers `ownserp.config_error` with the fault and its fix. A corrected profile counts within a second. A corrected flag or variable of the client's entry needs a reconnect.
- Any other setting that cannot be used gets its default, and `setting.without_effect` names it.
- A flag that this version does not know is ignored and named. One that looks like a misspelled `--allowed-tools`, `--no-batch`, `--ledger-dir`, or `--profile` closes the tools as above, because the tools it was meant to close are not certain.
- A ledger that cannot be opened stops no call. The rows wait in memory.

`serve --http` and every other command still refuse such a fault, because a server for other machines must not run on guessed access rules, and a person reads the error of a command.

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
- For credit numbers to look at, put `session_budget_credits` and `per_call_credit_ceiling` in a profile on the data volume and name it with `-e OWNSERP_PROFILE=/var/lib/ownserp/profile.toml`. They refuse nothing.
- A container behind a proxy takes `-e HTTPS_PROXY=<address>`. `docs/configuration.md` says when it is used.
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

Each case is a paid call at the price of its tool. It is written to the ledger like a tool command. The command refuses to start, and spends nothing, when the credits the cases plan pass `--max-credits`. These flags make it exit `1` when the run misses them:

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
