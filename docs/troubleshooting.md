# Troubleshooting

Every failure carries a stable `ownserp.*` code and a `remedy`, the step that clears it. Read the remedy first. For a setup problem, run `ownserp doctor`.

## The error body

Every surface returns the same fields:

- `code`: the stable code.
- `message`: what went wrong. A file path in it is cut to its last part.
- `remedy`: the next step.
- `isRetryable`: `true` when the same call may work after a wait.
- `mayBeBilled`: `true` when the failed call may still have been billed: `usage` already counts it at its price, and Serper does not say whether it billed it, so a repeat may be paid twice. `false` means that nothing was charged.
- `creditsAtRisk`: the most credits the failed call can have cost, also when only an earlier part of a `research` run was billed. Left out when that is 0.
- `retryAfterSecs`: the seconds to wait, when the server knows them.
- `upstreamStatus`: the HTTP status Serper answered, when Serper refused the call.
- `pointer`: the refused argument, such as `/num`. Over REST it stands in `errors`, one entry per failing input: `pointer` as `#/num` for a body field, or `parameter` for a query parameter.
- `causes`: up to three underlying errors, for a network failure, a keychain that could not be read, or a file or stream that could not be read or written.

A failed tool call can also carry `nextCalls`, typed calls that may help, such as a free `usage` call, and `problems`, what is wrong with ownserp itself. `docs/operations.md` lists the codes of the problems.

Over MCP, the body is the `structuredContent` of a result with `isError: true`. Over REST, it is an RFC 9457 `application/problem+json` body with the status listed below, and every retryable `429` or `503` carries a `Retry-After` header. On the command line, it goes to standard error, as JSON in a pipe or with `--json` and as a short text with the cause, the fix, and the code on a terminal, and the process exits with a code from the exit code list.

## Error codes

### Arguments and routes

- `ownserp.bad_request`: an argument is out of range, has the wrong shape, or is not one the tool takes, or the HTTP request is malformed. Serper answering `400` or `422` lands here too.
  - REST status: `400`. Also `405` for a wrong method, `406` for an `Accept` header that allows neither JSON nor text, `408` for a body that took over 30 seconds, `413` for a body over 1 MiB, `415` for a body that is not uncompressed `application/json`, and `422` for an argument the tool refuses.
  - Fix: correct the argument or header the message names. Argument names are camelCase, such as `placeId`.
- `ownserp.tool_not_found`: no enabled tool or REST route has that name.
  - REST status: `404`.
  - Fix: use a name that `tools/list` over MCP or `GET /v1/tools` over REST returns.
- `ownserp.tool_disabled`: the tool exists, but the `allowed_tools` profile key leaves it out, or it is `batch` and the `enable_batch` profile key turns it off.
  - REST status: `403`.
  - Fix: the operator sets the profile key the message names, and a running server reads it within a second. A flag of the server wins over the profile and needs a restart.
- `ownserp.run_once_key_reused`: this `runOnceKey` was first sent with other arguments.
  - REST status: `422`.
  - Fix: send a fresh key for different work, or the original arguments to get the stored answer.
- `ownserp.run_once_in_flight`: the first call with this `runOnceKey` has not answered yet, because it still runs or because its process ended.
  - REST status: `409`.
  - Fix: wait `retryAfterSecs`, then send the same call with the same key. It returns the first call's answer without paying again.
- `ownserp.run_once_unknown`: the first call with this `runOnceKey` ended with no stored answer, and it may have been billed: the connection was lost, the deadline passed, the call was cancelled, Serper answered `502` or `504`, the answer could not be stored or its file is lost, or the process died. Nothing was sent for this repeat.
  - REST status: `409`.
  - Fix: send a new key only when the answer is worth paying for twice. `usage` already counts the first call at its price, and Serper does not say whether it billed it. The key is held for 24 hours after its first call.

### Access

- `ownserp.unauthorized`: the bearer token is missing, wrong, expired, or revoked.
  - REST status: `401`, with a `WWW-Authenticate: Bearer` header, or `Bearer error="invalid_token"` when a token was sent and is wrong, expired, or revoked.
  - Fix: send `Authorization: Bearer <token>` with an active token. The operator runs `ownserp token list` to see which store tokens are active, and `ownserp token create <name>` to make one. Every HTTP request to `/mcp`, `/v1`, and `/metrics` needs a token on every bind, loopback included; a client that cannot send one connects over stdio instead.
- `ownserp.auth_rate_limited`: five failed tokens from one client address within 60 seconds lock that address for 30 seconds.
  - REST status: `429`, with a `WWW-Authenticate: Bearer` header.
  - Fix: wait the seconds in `Retry-After`. A correct token still works during the lock, also a static one, so this answer means that the token itself is wrong or missing.
- `ownserp.caller_refused`: the caller policy in `callers.json` does not let this token call the tool or read `/metrics`.
  - REST status: `403`.
  - Fix: call only the tools that `tools/list` or `GET /v1/tools` shows for this token. Only the operator can change `callers.json`. When the message says that the entry cannot be read as written, the operator runs `ownserp doctor`, which names what is wrong with it.
- `ownserp.origin_refused`: the request comes from a public web page: its `Origin` header names no local address or local name, or it has no `Origin` header and a `Sec-Fetch-Site` header other than `same-origin` or `none`.
  - REST status: `403`.
  - Fix: call from a page on a local address or name, from a client that is not a browser, or over stdio.
- `ownserp.host_refused`: the `Host` header is missing, repeated, a public name that is not on the allowed list, or, when the operator set a list, any name that is not on it.
  - REST status: `403`.
  - Fix: call the server by a local address or name, or by a host on its list. For another name, the operator adds the host to the `allowed_hosts` profile key, which a running server reads within a second, or to `OWNSERP_ALLOWED_HOSTS`, which needs a restart.
- `ownserp.token_store_unreadable`: the token store has not been readable since the server started, so no store token is known. Static tokens still work. A store that breaks while the server runs does not cause this: its last good version stays in force.
  - REST status: `503`, with a `WWW-Authenticate: Bearer` header.
  - Fix: the operator runs `ownserp doctor`, which names the cause. The store must be a regular file owned by the user that runs the server, in a folder only that user can write, and hold valid JSON. One bad entry does not cause this: it is skipped and named. The server reads it again on the next request, with no restart.

### Rate and load

- `ownserp.rate_limited`: Serper refused the call for its own rate limit.
  - REST status: `429`.
  - Fix: wait `retryAfterSecs` and send the call again. The wait is 60 seconds.
- `ownserp.busy`: the server is full. All 128 request slots, or the caller's share of them, stayed taken for as long as the call may take, a connection cap is reached, the caller already runs 16 MCP tasks or holds the most finished tasks the server keeps for one caller, 128 calls with `runOnceKey` already run, or the run-once store (or the caller's share of it) is full of calls that still run or whose outcome is unknown. Nothing was sent or billed; resend after `retryAfterSecs`, with the same `runOnceKey` when the call had one.
  - REST status: `503`.
  - Fix: wait `retryAfterSecs`, then send the request again.
- `ownserp.update_rate_limited`: GitHub declined the release lookup of `ownserp update`, usually for its rate limit.
  - REST status: `429`.
  - Fix: wait a few minutes and run the command again.

### Server state

- `ownserp.shutting_down`: the server is draining after a stop signal. `/readyz` answers with this code.
  - REST status: `503`.
  - Fix: send requests to another instance. This one stops accepting connections within seconds.
- `ownserp.ledger_busy`: another ownserp process held the ledger lock for the whole 5 second wait.
  - REST status: `503`.
  - Fix: wait and retry. If it stays busy, find the holder with `lsof` on the ledger file.
- `ownserp.ledger_fault`: the ledger, its reservation file, or the run-once store cannot be read or written. A running server answers paid calls without it, and `/readyz` answers with this code.
  - REST status: `503`.
  - A damaged ledger, reservation file, or run-once store does not cause this code: it is moved aside and what can be read is kept. A file that a newer ownserp build wrote stays: run the newest build on every process that uses the ledger folder, and keep the file. When the run-once store cannot be used, `nextCalls` offers the same call without its `runOnceKey`.
  - Fix: the operator runs `ownserp audit verify`, which names the ledger's state and the next step. When a folder or a link stands in the way of the reservation file, the step is `ownserp audit clear-reservations --yes`. Common causes are folder permissions, a full disk, and a file that a newer build wrote.
- `ownserp.cancelled`: the client cancelled the call, or a stop signal ended it.
  - REST status: `503`.
  - Fix: call again only if the work is still needed. With `mayBeBilled` true, `usage` already counts the call at its price, and Serper does not say whether it billed it. A call that was cancelled while it waited for an identical one was not sent, and `mayBeBilled` is false.
- `ownserp.internal_error`: ownserp failed while it handled the call. A file or stream could not be read or written, the listen address could not be opened, or a result could not be encoded or shaped.
  - REST status: `500`.
  - Fix: follow the remedy in the body. When the listen address is taken, pick another `--bind` or stop the program on that port. For an HTTP request, quote the id in `instance` when you report it.

### Serper

- `ownserp.auth_failed`: Serper refused the API key with `401` or `403`.
  - REST status: `502`.
  - Fix: check the key at https://serper.dev/api-keys and store a valid one with `ownserp config set-api-key`. A running server reads it on the next call. A key in `SERPER_API_KEY` wins, and changing it needs a restart.
- `ownserp.credits_exhausted`: the Serper account has no credits left.
  - REST status: `502`.
  - Fix: top up the account at https://serper.dev/dashboard.
- `ownserp.upstream_failed`: Serper failed or could not be reached. The release lookup of `ownserp update` uses this code for a GitHub failure too.
  - REST status: `502`.
  - When neither a direct connection nor the proxy of this machine works, the call ends with this code too. `docs/configuration.md` says when a proxy is used.
  - Fix: when the remedy says Serper refused the request before processing it, nothing was billed, so retry later. Otherwise the call may have been billed: `usage` already counts it at its price, so repeat it only when the answer is worth paying for twice. `mayBeBilled` tells the two apart. The rule rests on one sentence of the FAQ on https://serper.dev/, read on December 22, 2026: "Every time you receive successful responses to queries, we will deduct credits from your account balance." A `500` or `503` that arrived is not a successful response, so it counts as not billed and may be retried. An answer that never arrived, after a lost connection, a timeout, a `502`, or a `504`, stays uncertain and counts at its estimate. A successful answer with no results counts as billed. When it keeps failing, check https://serper.betteruptime.com.
- `ownserp.deadline_exceeded`: the call ran past its deadline.
  - REST status: `504`.
  - Fix: send a narrower request. `usage` already counts the stopped call at its price, and Serper does not say whether it billed it. When every call is too slow, raise the `request_timeout_secs` profile key.

### Setup

- `ownserp.auth_missing`: no Serper API key was found. `/readyz` answers with this code too.
  - REST status: `503`.
  - Fix: run `ownserp config set-api-key`, and a running server reads the key on the next call. Or set `SERPER_API_KEY` in the server's environment and restart it.
- `ownserp.keychain_error`: the OS keychain failed.
  - REST status: `500`.
  - Fix: set `SERPER_API_KEY` instead, or start a session bus with a keyring service.
- `ownserp.config_error`: a setting is invalid or missing, or `serve --http` refuses to start. A stdio server that a client started goes on, and answers every tool but `usage` and `status` with this code while its list of allowed tools or its ledger folder is not known. Any HTTP server needs a usable bearer token on every bind, loopback included. A bad token entry is skipped and named in the message. A profile of version 1 that sets the removed key `require_token` or `trusted_proxies` is refused with this code. When a running server has no usable token left, `/readyz` answers `503` with this code.
  - REST status: `500`.
  - Fix: correct the setting the message names. For a missing token, run `ownserp token create <name>` (with `--token-store <path>` when the store path is set), or connect the client over stdio, which needs no token. For a removed key, delete it from the profile. `ownserp doctor` shows each resolved value and where it came from, and `ownserp doctor --http` lists what would stop `serve --http`.

## Exit codes

- `0`: success. A command whose reader closes the output early also exits `0`, unless the command already failed: then it keeps its own exit code, such as `2` for `ownserp audit remove` without `--yes` or `1` for `ownserp config show` with a problem.
- `1`: a failure not listed below, including `ownserp.busy`, `ownserp.config_error`, `ownserp.host_refused`, `ownserp.internal_error`, `ownserp.keychain_error`, `ownserp.ledger_busy`, `ownserp.ledger_fault`, `ownserp.origin_refused`, `ownserp.shutting_down`, `ownserp.token_store_unreadable`, and `ownserp.unauthorized`.
- `2`: a bad command line, or `ownserp.bad_request`, `ownserp.tool_not_found`, `ownserp.tool_disabled`, `ownserp.caller_refused`, or `ownserp.run_once_key_reused`. A command that needs `--yes`, such as `ownserp token remove` or `ownserp audit remove`, also exits `2` when it only lists what it would remove.
- `3`: `ownserp.auth_missing` or `ownserp.auth_failed`.
- `4`: `ownserp.credits_exhausted`, `ownserp.rate_limited`, `ownserp.auth_rate_limited`, `ownserp.update_rate_limited`, `ownserp.run_once_in_flight`, or `ownserp.run_once_unknown`.
- `5`: `ownserp.upstream_failed` or `ownserp.deadline_exceeded`. `ownserp batch` also exits `5` when every one of its queries failed, with the document still on standard output, and `ownserp eval` exits with the code of its first failed call.
- `75`: the HTTP server made no progress for 60 seconds and exited, so its supervisor can restart it.
- `129`, `130`, and `143`: SIGHUP, Ctrl-C, or SIGTERM stopped a tool command, `ownserp eval`, or `ownserp passage-model sync`. `130` is also the exit code of `ownserp.cancelled`.

## A removed variable is ignored

When a removed variable is set, each command prints `warning: ignored removed variables` on standard error with one line per variable, and `ownserp doctor` lists the same warning. The warning names each removed variable and the profile key that replaced it, or says it has no replacement. Move the value to that key in the profile, then unset the variable, because it has no effect.
