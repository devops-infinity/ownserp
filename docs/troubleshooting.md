# Troubleshooting

Every failure carries a stable `ownserp.*` code and a `remedy`, the step that clears it. Read the remedy first. For a setup problem, run `ownserp doctor`.

## The error body

Every surface returns the same fields:

- `code`: the stable code.
- `message`: what went wrong. A file path in it is cut to its last part.
- `remedy`: the next step.
- `isRetryable`: `true` when the same call may work after a wait.
- `mayBeBilled`: `true` when the failed call may still have been billed: `usage` already counts it at its price, and Serper does not say whether it billed it, so a repeat may be paid twice. `false` means that nothing was charged.
- `retryAfterSecs`: the seconds to wait, when the server knows them.
- `upstreamStatus`: the HTTP status Serper answered, when Serper refused the call.
- `budgetCause`: the cap that refused a paid call.
- `pointer`: the refused argument, such as `/num`. Over REST it stands in `errors`, one entry per failing input: `pointer` as `#/num` for a body field, or `parameter` for a query parameter.
- `causes`: up to three underlying errors, for a network failure, a keychain that could not be read, or a file or stream that could not be read or written.

A failed tool call can also carry `nextCalls`: typed calls that may help, such as a free `usage` call.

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
  - Fix: the operator sets the profile key the message names and restarts the server.
- `ownserp.run_once_key_reused`: this `runOnceKey` was first sent with other arguments.
  - REST status: `422`.
  - Fix: send a fresh key for different work, or the original arguments to get the stored answer.
- `ownserp.run_once_in_flight`: the first call with this `runOnceKey` is still running.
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
- `ownserp.caller_refused`: the caller policy in `callers.json` does not let this token call the tool or read `/metrics`, or the call alone reserves more than the caller's `creditsPerDay`.
  - REST status: `403`.
  - Fix: call only the tools that `tools/list` or `GET /v1/tools` shows for this token, or pick a cheaper call. Only the operator can change `callers.json`.
- `ownserp.caller_rate_limited`: the caller used up its `callsPerMinute`, `callsPerDay`, or `creditsPerDay` window in `callers.json`. The day windows count across every process on the ledger.
  - REST status: `429`.
  - Fix: wait `retryAfterSecs`. The operator can raise the limit in `callers.json`, and the server reads a changed file within a second.
- `ownserp.origin_refused`: the request comes from a public web page: its `Origin` header names no local address or local name, or it has no `Origin` header and a `Sec-Fetch-Site` header other than `same-origin` or `none`.
  - REST status: `403`.
  - Fix: call from a page on a local address or name, from a client that is not a browser, or over stdio.
- `ownserp.host_refused`: the `Host` header is missing, repeated, a public name that is not on the allowed list, or, when the operator set a list, any name that is not on it.
  - REST status: `403`.
  - Fix: call the server by a local address or name, or by a host on its list. For another name, the operator adds the host to `OWNSERP_ALLOWED_HOSTS` or the `allowed_hosts` profile key and restarts the server.
- `ownserp.token_store_unreadable`: the token store has not loaded for over 60 seconds, so every store token is refused. Static tokens still work.
  - REST status: `503`, with a `WWW-Authenticate: Bearer` header.
  - Fix: the operator runs `ownserp doctor`, which names the cause. The store must be a regular file owned by the user that runs the server, in a folder only that user can write, and hold valid JSON. One bad entry does not cause this: it is skipped and named. The server reads it again every second, with no restart.

### Spending and limits

- `ownserp.budget_refused`: a paid call would pass a spending cap, so nothing was sent. `budgetCause` names the cap:
  - `ceiling`: the call's reserved price is above `per_call_credit_ceiling`. Lower `num`, split the batch, or pick a cheaper tool.
  - `aboveBudget`: the call alone reserves more than `session_budget_credits`. Pick a cheaper call.
  - `spent`: the ledger chain has used up `session_budget_credits`. The operator raises the profile key and restarts the server, or runs `ownserp audit rotate`, which starts the count again at zero.
  - `heldHere`: calls in flight in this process hold the rest of the budget. Wait `retryAfterSecs`, 5 seconds.
  - `heldElsewhere`: another ownserp process on the same ledger holds the rest. Wait `retryAfterSecs`, 5 seconds. If that process died, its claim is released at the expiry the message names.
  - REST status: `429`.
- `ownserp.rate_limited`: Serper refused the call for its rate limit, or this caller passed `rate_limit_per_minute` on this server.
  - REST status: `429`.
  - Fix: wait `retryAfterSecs` and send the call again. A Serper rate limit waits 60 seconds. The operator can raise `rate_limit_per_minute` in the profile, or set it to `0` to turn the limit off.
- `ownserp.busy`: the server is full. It already runs 128 requests, a connection cap is reached, the caller holds its share of the request slots, the caller already runs 16 MCP tasks or holds the most finished tasks the server keeps for one caller, 128 calls with `runOnceKey` already run, or the run-once store (or the caller's share of it) is full of calls that still run or whose outcome is unknown. Nothing was sent or billed; resend after `retryAfterSecs`, with the same `runOnceKey` when the call had one.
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
- `ownserp.ledger_fault`: the ledger or its reservation file cannot be read or written, so paid calls stop.
  - REST status: `503`.
  - `isRetryable` is true with `retryAfterSecs` of 2 when the fault clears by itself: rows that wait to be written, or a write that failed. A damaged ledger, reservation file, or run-once store does not cause this code: it is moved aside and what can be read is kept. A file that a newer ownserp build wrote is not retryable: run the newest build on every process that uses the ledger folder, and keep the file. When the run-once store cannot be used, `nextCalls` offers the same call without its `runOnceKey`.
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
- `ownserp.config_error`: a setting is invalid or missing, or `serve --http` refuses to start. Any HTTP server needs a usable bearer token on every bind, loopback included. A bad token entry is skipped and named in the message. A profile of version 1 that sets the removed key `require_token` or `trusted_proxies` is refused with this code. When a running server has no usable token left, `/readyz` answers `503` with this code.
  - REST status: `500`.
  - Fix: correct the setting the message names. For a missing token, run `ownserp token create <name>` (with `--token-store <path>` when the store path is set), or connect the client over stdio, which needs no token. For a removed key, delete it from the profile. `ownserp doctor` shows each resolved value and where it came from, and `ownserp doctor --http` lists what would stop `serve --http`.

## Exit codes

- `0`: success. A command whose reader closes the output early also exits `0`, unless the command already failed: then it keeps its own exit code, such as `2` for `ownserp audit remove` without `--yes` or `1` for `ownserp config show` with a problem.
- `1`: a failure not listed below, including `ownserp.busy`, `ownserp.config_error`, `ownserp.host_refused`, `ownserp.internal_error`, `ownserp.keychain_error`, `ownserp.ledger_busy`, `ownserp.ledger_fault`, `ownserp.origin_refused`, `ownserp.shutting_down`, `ownserp.token_store_unreadable`, and `ownserp.unauthorized`.
- `2`: a bad command line, or `ownserp.bad_request`, `ownserp.tool_not_found`, `ownserp.tool_disabled`, `ownserp.caller_refused`, or `ownserp.run_once_key_reused`. A command that needs `--yes`, such as `ownserp token remove` or `ownserp audit remove`, also exits `2` when it only lists what it would remove.
- `3`: `ownserp.auth_missing` or `ownserp.auth_failed`.
- `4`: `ownserp.budget_refused`, `ownserp.credits_exhausted`, `ownserp.rate_limited`, `ownserp.caller_rate_limited`, `ownserp.auth_rate_limited`, `ownserp.update_rate_limited`, `ownserp.run_once_in_flight`, or `ownserp.run_once_unknown`.
- `5`: `ownserp.upstream_failed` or `ownserp.deadline_exceeded`. `ownserp batch` also exits `5` when every one of its queries failed, with the document still on standard output, and `ownserp eval` exits with the code of its first failed call.
- `75`: the HTTP server made no progress for 60 seconds and exited, so its supervisor can restart it.
- `129`, `130`, and `143`: SIGHUP, Ctrl-C, or SIGTERM stopped a tool command, `ownserp eval`, or `ownserp passage-model sync`. `130` is also the exit code of `ownserp.cancelled`.

## A removed variable is ignored

When a removed variable is set, each command prints `warning: ignored removed variables` on standard error with one line per variable, and `ownserp doctor` lists the same warning. The warning names each removed variable and the profile key that replaced it, or says it has no replacement. Move the value to that key in the profile, then unset the variable, because it has no effect.
