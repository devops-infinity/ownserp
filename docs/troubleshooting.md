# Troubleshooting

Each entry names what you see and the step that clears it. Read the `remedy` in the answer first: every failure carries one.

## The error body

A failed call carries one JSON body on every surface:

- `code`: a stable `ownserp.*` code from the list below.
- `message`: what went wrong. A file path in it is cut to its last part, so a client never sees a full path. Ledger and `args.key` errors name only the file, such as `calls.jsonl`.
- `remedy`: the next step.
- `isRetryable`: `true` when the same call may work after a wait. When it is `false`, change something before you send the call again.
- `retryAfterSecs`: the seconds to wait, when the server knows them.
- `upstreamStatus`: the HTTP status Serper answered, when the failure is a Serper answer, such as `502`.
- `causes`: the chain of underlying errors, for a network failure and for a key the keychain could not give.
- `nextCalls`: typed calls that may help, such as a free `status` or `usage` call, or the same call with a smaller `num`. When the failure was not billed and may pass on a second try, the first entry is the same call with `afterSecs`, the seconds to wait before sending it.

Over MCP the body is the `structuredContent` of a result with `isError: true`. Over REST it is an RFC 9457 `application/problem+json` body: `type` is `tag:DevOps,2026:ownserp:` plus the code without `ownserp.`, `title` is fixed for each code (except `ownserp.bad_request`, which reads `Method not allowed` for a 405, `Not acceptable` for a 406, `Payload too large` for a 413, and `Unsupported media type` for a 415), `status` is the HTTP status, `detail` is the message, and the members above follow. On the command line it is printed on standard error, and the process exits with the code listed under Exit codes.

## Error codes

### `ownserp.bad_request`

An argument is outside its range or its shape, or the tool does not take it. Common causes: an empty `q`, `num` outside 1 to 100, `page` 0, a `gl` that is not two letters, not exactly one of `cid`, `fid`, and `placeId`, `num` on `autocomplete`, a URL that is not `http` or `https` or that carries a user name or password, a `resolve` link that is not a Google `/goto` link, an unknown or snake_case argument name, and Serper answering 400 or 422. Over REST, a body that is not a JSON object, is not valid JSON, or is too large also uses this code, with status 400, 413 for a body over 1 MiB, or 405 for a wrong method. A body sent without `Content-Type: application/json`, or with a `Content-Encoding` other than `identity`, answers 415; send the JSON uncompressed with that content type, or send no body. An `Accept` header that allows neither `application/json`, `text/markdown`, nor `text/plain` answers 406; send `Accept: application/json` or leave the header out. Over REST, an argument the tool refuses in a POST body answers 422 with an `errors` array whose entries hold `detail` and `pointer`, such as `#/num`; a bad query parameter answers 400 with `errors` entries that hold `detail` and `parameter`. A body that does not arrive within 30 seconds answers 408, a body cut off mid-frame answers 400, and a malformed or repeated `Authorization` header answers 400 with `WWW-Authenticate: Bearer error="invalid_request"`; send one complete header. An `MCP-Protocol-Version` the server does not serve answers 400 with `supportedVersions`. A tool command that refuses its command line prints this body as JSON on standard error. Fix the argument the message names. REST status 400 or 422. Not retryable. Exit code 2.

### `ownserp.unauthorized`

The bearer token is missing, wrong, expired, or revoked; the answer is the same for all four. Send an active token that `ownserp token create` printed, or the token part of a static entry, not the `name:` part, as `Authorization: Bearer <token>`. `ownserp token list` shows which store tokens are active. A token revoked or removed while the server runs stops working within about one second. REST status 401, with `WWW-Authenticate: Bearer`, plus `error="invalid_token"` when a token was sent. Not retryable.

### `ownserp.tool_disabled`

The tool exists, but a setting keeps it off, and the message names it. `batch` needs `enable_batch`: set the profile key `enable_batch = true`, which the server and the command line both read, or pass `ownserp serve --enable-batch`. A tool left out of `allowed_tools` needs its name added to the `allowed_tools` profile key or to `serve --allowed-tools`. Restart a running server. REST status 403. Not retryable. Exit code 2.

### `ownserp.caller_refused`

The caller policy in `callers.json` refuses this bearer token, in one of three cases, and the message says which:

- The caller's `tools` list leaves the tool out, and the message names the tools it may call. Call only the tools that `tools/list` or `GET /v1/tools` shows for this token. The operator adds the tool to the caller's `tools` list.
- The call alone reserves more than the caller's `creditsPerDay`, so it can never run. Send a cheaper call, such as `research` with `maxPages: 0` or a lower `num`, or the operator raises `creditsPerDay`.
- The caller has an entry in `callers.json` and asked for `/metrics`, which lists every caller. Read `usage` instead.

The file sits beside the token store, and a running server reads a changed file within about one second. Only HTTP callers meet it. REST status 403. Not retryable. Exit code 2.

### `ownserp.caller_rate_limited`

This bearer token used up a window of the caller policy: `callsPerMinute`, `callsPerDay`, or `creditsPerDay`. The message names the window, and `retryAfterSecs` and `Retry-After` give the seconds until it opens again, which can be most of a day. Wait that long. Each server process counts the windows in memory, so they start again when it restarts. The operator raises the limit for that caller in `callers.json`. Only HTTP callers meet it. REST status 429. Retryable. Exit code 4.

### `ownserp.origin_refused`

The request carried an `Origin` header. The server refuses every request from a browser page. Call it from a client that sends no `Origin`, or connect over stdio. REST status 403. Not retryable.

### `ownserp.host_refused`

The `Host` header is not on the allowed list, or it is missing, malformed, or sent twice. The operator adds the host clients send to `OWNSERP_ALLOWED_HOSTS` or the profile's `allowed_hosts` and restarts the server. See A host is refused, below. REST status 403. Not retryable.

### `ownserp.tool_not_found`

No tool has that name in this configuration, or no REST route matches the path. Call `tools/list` or `GET /v1/tools` and use a name it returns. REST status 404. Not retryable. Exit code 2.

### `ownserp.budget_refused`

The call would pass `per_call_credit_ceiling` or `session_budget_credits`, so nothing was sent. The budget counts every credit in the current ledger chain, across restarts and across every server that shares the ledger, plus the credits other running processes have reserved but not yet recorded. The message names its cause right after `budget refused: `, and the remedy follows it:

- `budget refused: per-call ceiling: <n> credits is above the per-call ceiling of <ceiling>`: the call's reservation is above `per_call_credit_ceiling`. The ceiling is checked against the worst price, so a `scrape` is checked at its 10 credit reservation although it usually costs 2, and the message then adds `the call is checked at its worst price of 10 credits, and it usually costs 2`. Lower `num`, split a batch, or pick a cheaper tool. Only the operator can raise the ceiling and restart.
- `budget refused: ledger chain spent: ...`: the credits recorded in the current chain use up the budget, and waiting does not free them. Tell the operator. The operator raises `session_budget_credits` and restarts, or runs `ownserp audit rotate`, which archives the chain and also starts the count again at 0, so it is meant for when a fresh budget is intended. Abandoned rows count like any other row, and only `ownserp audit rotate` clears them.
- `budget refused: above the whole budget: ...`: the call alone reserves more than `session_budget_credits`, so it can never run under this budget, whatever was spent. Pick a cheaper call, such as `research` with `maxPages: 0` or a lower `num`. Only the operator can raise the budget.
- `budget refused: held by this process: ...`: calls still in flight in this process hold the rest of the budget. Wait `retryAfterSecs` (5) for them to finish, then call again.
- `budget refused: held by other processes: ...`: another ownserp process on the same ledger holds the rest for its calls in flight. Wait the seconds the message names, then call again: the credits come back when those calls end, or when the claim expires if that process died. Only the operator can stop the other process or give each server its own `OWNSERP_LEDGER_DIR`.

After the cause, the message reads `the ledger's budget of <budget> credits would be passed: <n> more on top of <counted> already spent or reserved in this ledger chain (<spent> recorded or expired, <here> held by calls in flight in this process, <elsewhere> held by other processes)`. The first figure counts the recorded credits plus the expired claims of stopped processes. Inside the parentheses, the last cause adds `the soonest of their claims expires in <seconds> seconds unless its process renews it`. A spent chain adds, each only when above 0, `<n> of the recorded credits are abandoned rows from calls that never finished`, `<n> are expired claims of stopped processes, recorded as abandoned rows by the next reservation`, and `<n> are marker rows for calls whose own rows could not be written`. The body carries the cause as `budgetCause` (`ceiling`, `spent`, `aboveBudget`, `heldHere`, or `heldElsewhere`). For the first three it carries `nextCalls` with a free `usage` call and is not retryable. For held credits it is retryable: `retryAfterSecs` is 5 for this process, and the seconds until the soonest claim of another process expires (at most 600) for other processes, and `nextCalls` holds the same call with that wait. REST status 429. Exit code 4.

### `ownserp.rate_limited`

Serper answered 429. The server does not retry it, and Serper sends no retry-after header. The body carries `retryAfterSecs` 60 and the same call in `nextCalls` with `afterSecs` 60, and REST sends `Retry-After: 60`. Wait, then send fewer calls, or check the balance on the Serper dashboard. Recorded at 0 credits. REST status 429. Retryable. Exit code 4.

Over HTTP the same code also means this server's own rate limit refused the request before any tool ran: the caller sent more than `rate_limit_per_minute` requests a minute. The answer carries a `Retry-After` header and `retryAfterSecs` with the whole seconds until one more request is allowed, and `/metrics` counts it as `rateLimited`. Wait that long, or ask the operator to raise the `rate_limit_per_minute` profile key, or set it to 0 to turn the limit off.

### `ownserp.auth_rate_limited`

This client address sent five wrong tokens within 60 seconds and is locked for 30 seconds. `Retry-After` and `retryAfterSecs` both give the seconds left. Send a correct token, which is admitted at once. See Lockout, below. REST status 429. Retryable. Exit code 4.

### `ownserp.update_rate_limited`

`ownserp update` asked GitHub for the latest release, and GitHub declined, usually for a rate limit. Wait a few minutes and run it again. Retryable. Exit code 4.

### `ownserp.busy`

The server is full: too many connections, too many from one address, too many requests in flight, one caller holds its whole share, or the MCP task caps are full. Wait `retryAfterSecs` and retry: 1 second for the connection and request limits, 2 seconds for the running task caps, and the seconds until the caller's soonest kept task expires for the kept task cap. REST status 503 with `Retry-After`. Retryable.

### `ownserp.ledger_busy`

Another ownserp process or call held the ledger lock for the whole wait, so the call was not sent. Several servers and commands may share one ledger, and each holds the lock only while it reads or writes. Wait `retryAfterSecs` (1) and send the same call. If it stays busy, find the holder with `lsof` on the ledger file. REST status 503 with `Retry-After: 1`. Retryable. Exit code 1.

### `ownserp.run_once_in_flight`

The first call with this `runOnceKey` still runs on this server. Wait `retryAfterSecs` (2) and send the same call with the same key: once the first call ends, the repeat returns its stored answer at 0 credits. REST status 409 with `Retry-After: 2`. Retryable. Exit code 4.

### `ownserp.run_once_key_reused`

This `runOnceKey` was first sent with other arguments. Send a new key for new work, or the first arguments to get the stored answer. REST status 409. Not retryable. Exit code 2.

### `ownserp.shutting_down`

`/readyz` answers this while the server drains after a stop signal. Send new requests to another instance. The server stops taking connections a few seconds later. REST status 503.

### `ownserp.auth_missing`

No Serper API key was found. Set `SERPER_API_KEY` in the server's environment, or run `ownserp config set-api-key`, then restart the server. A command reads the key on its next run. When the body carries `causes`, the OS keychain could not be read; see The keychain does not answer, below. REST status 503. Not retryable. Exit code 3.

### `ownserp.ledger_fault`

The call ledger or its reservation file could not be read or written, or it is held by another process past the wait. A file system failure on either file during a call, such as a full disk or a refused permission, uses this code and names the step, such as `input or output failure while writing the reservation file (permission denied)`. A caller cannot fix it: the operator runs `ownserp audit verify`, which names the state of the ledger and of the reservation file, and the next step for each. Common causes are folder permissions, a full disk, a damaged chain, and a damaged reservation file, which `ownserp audit clear-reservations --yes` removes. A reservation file written by a newer ownserp build reads as `newer`: run the newest build on that ledger instead of clearing it. A lock held past the wait reports `ownserp.ledger_busy` instead. Not retryable. REST status 503. Exit code 1. See The ledger is unhealthy, below.

### `ownserp.token_store_unreadable`

`/readyz` answers this while the server refuses every store token, because the token store has not loaded for over 60 seconds. A request with a store-shaped token gets the same code with `Retry-After` meanwhile; retry after that wait, or use a static token. The message, in `readiness.problem` in `/metrics`, is `the token store has not been read for over 60 seconds, so store tokens are refused; static tokens still work`. A client cannot clear it; the operator does:

1. Run `ownserp doctor` on the server host with the server's settings. It names why the store does not load.
2. Check that the store file is owner-only (`chmod 600`) and owned by the user that runs the server, and that its folder is writable only by that user (`chmod 700`).
3. Check that the file holds valid token store JSON. Restore it from a backup, or remove it and create the tokens again.
4. Check that no store token has the name of a static token in `OWNSERP_BEARER_TOKENS` or the bearer token file. Rename the static token, or run `ownserp token remove <name> --yes` and create the store token again under another name.

Each `/readyz` check that finds no other problem checks the store again, at most once a second, so readiness returns within about one second of the fix, with no restart and no other traffic. Static tokens keep working meanwhile. See The token store is refused, below. REST status 503. Retryable. Exit code 1.

### `ownserp.cancelled`

The call was cancelled: the client went away, the server shut down, or you pressed Ctrl-C. A paid call may already have been billed, and it is recorded at its estimate, so check `usage` first. Send it again only when the work is still needed. The body carries `nextCalls` with a free `usage` call. REST status 503. Not retryable. Exit code 130, or 143 or 129 when SIGTERM or SIGHUP stopped a tool command.

### `ownserp.auth_failed`

Serper answered 401 or 403, so it rejected the API key. Check the key at https://serper.dev/api-keys, set a valid one, and restart the server, which reads the key at startup. REST status 502. Not retryable. Exit code 3.

### `ownserp.credits_exhausted`

The Serper account has no credits left. Top it up at https://serper.dev/dashboard, then call again. Recorded at 0 credits. The body carries `nextCalls` with a free `status` call. REST status 502. Not retryable. Exit code 4.

### `ownserp.upstream_failed`

Serper or the network failed: a 5xx answer, another unexpected status, a redirect (which is never followed), a connection that never opened, or a network error after the request left. Call `status`, wait, and try once more. When it repeats, check https://serper.betteruptime.com. A 500, a 503, and a connection that never opened are retryable and recorded at 0 credits. A redirect or a 404 is recorded at 0 credits and is not retryable; its remedy says to run `ownserp update`, because a retry meets the same answer. Any other status, such as a 408, a 502 or 504 from a gateway in front of Serper, or another 4xx or 5xx, and a network error after the request left are not retryable: the call may already have been billed, so it is recorded at its estimate and counts against the budget, and the remedy says to call `usage` before you repeat it. A network failure while calling Serper or reading its answer says the same. The body carries `nextCalls`: a free `usage` call first when the call may already have been billed, then a free `status` call.

A failed `status` call is free and retryable, whatever Serper answered. `ownserp update` uses this code too: a GitHub 5xx answer to its lookup is free and retryable, and any other unusable GitHub answer, such as a 400, 401, 422, or a body that is not JSON, is not retryable and points at https://www.githubstatus.com. A lookup that never reached GitHub is not retryable either; check network reachability. REST status 502. Exit code 5.

### `ownserp.deadline_exceeded`

The call passed its deadline: `request_timeout_secs` times 3 attempts plus 1.25 seconds, or over HTTP 10 seconds past the longest tool deadline. Serper may already have billed it, so do not repeat it unchanged. Call `usage` first, then retry with a narrower request, or raise `request_timeout_secs` and restart. The body carries `nextCalls` with a free `usage` call. REST status 504. Not retryable. Exit code 5.

### `ownserp.config_error`

A setting is wrong, and the message names it and the fix. Common causes: a value that does not parse (a boolean variable takes only `true` or `false`), a value out of bounds, a profile key the profile does not know, a relative `ledger_dir`, a bad token list or token file, a short or easily guessed bearer token, a profile file that the group or other users can write or that another user owns, a removed profile key, an `OWNSERP_*`, `SERPER_API_KEY`, `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `APPDATA`, or `LOCALAPPDATA` value that is not UTF-8, a server that callers beyond this machine reach (a bind beyond loopback or an outside allowed host) with no token or no `session_budget_credits`, `serve --http` with no usable token while `require_token` is on (the default), a token store that is refused or shares a name with a static token, and a bad `args.key`. When several checks fail at startup, the message names each one, separated by semicolons. Run `ownserp doctor`: it shows each resolved value and where it came from. If `args.key.lock` is held by another process, stop that process and start again. If it cannot be opened, remove it while no ownserp process is starting. If it cannot be locked, or `args.key` cannot be put in place, move the ledger with `--ledger-dir`. REST status 500. Not retryable. Exit code 1.

### `ownserp.keychain_error`

The OS keychain refused a read, a write, or a delete. Use `SERPER_API_KEY` instead, or start a session bus with a keyring service. REST status 500. Not retryable. Exit code 1.

### `ownserp.internal_error`

A local fault: a file or stream that could not be read or written, data that ownserp could not encode as JSON, or a result that could not be shaped. JSON encoding and shaping failures are bugs: the call may already have been billed, so check `usage` before you repeat it, and report the tool and the arguments. The remedy depends on the cause. When the listen address could not be opened, another program may hold the port, the address may not belong to this host, or a port below 1024 may need privileges; choose another `--bind`. When the stdio session broke, reconnect the client. When the arguments key `args.key` could not be created or read, check the ledger folder's permissions and free space. When an `audit` command could not read or rename a ledger file, check the same, then run `ownserp audit verify`. A ledger or reservation file failure during a call reports `ownserp.ledger_fault` instead. REST status 500. Not retryable. Exit code 1.

## Exit codes

- 0: success. A closed output pipe, such as `ownserp search q | head -1`, also exits 0.
- 1: a failure with no code of its own.
  - `ownserp.config_error`, `ownserp.keychain_error`, `ownserp.ledger_busy`, `ownserp.ledger_fault`, `ownserp.token_store_unreadable`, `ownserp.internal_error`, and every other code not listed below.
  - `ownserp doctor` found a problem, such as a damaged ledger or a damaged reservation file.
  - `ownserp audit verify` found a ledger that is not usable, or a damaged reservation file.
  - `ownserp audit remove` without `--yes` could not list the files it would delete. The message names the folder.
  - `ownserp audit remove --yes` or `ownserp audit clear-reservations --yes` found the ledger lock held by a running process for the whole wait, and removed nothing.
  - `ownserp eval` ran, and a threshold such as `--min-hit-rate` was not met. When every case failed, it exits with the code of the first case's error instead.
- 2: a usage error.
  - `ownserp.bad_request`, `ownserp.tool_not_found`, `ownserp.tool_disabled`, `ownserp.caller_refused`, and `ownserp.run_once_key_reused`.
  - A flag or a command that does not parse, an unknown `ownserp man` page, a `--args` value that is not one JSON object, a `--args @FILE` that cannot be read or holds more than 1 MiB, and an `ownserp sbom` refusal. A tool command prints its refusal as an `ownserp.bad_request` body on standard error.
  - `ownserp eval` when the golden file cannot be read or holds a bad case, or when its cases plan to spend more than `--max-credits`.
  - `ownserp config set-api-key` when standard input is a terminal, or when the key is empty, longer than 512 characters, holds whitespace, a control character, or a character outside ASCII, or is not UTF-8.
  - `ownserp skill install` when `HOME` (or `USERPROFILE` on Windows) is missing or relative and no `--to` is given, when the target is a symbolic link, is not a regular file, or cannot be read, when it holds other content and `--force` is not given, when `--force` goes with `--to auto`, or when the folder cannot be written, in which case the message names `--to`.
  - `ownserp skill auto-install on` or `off` when no config folder resolves.
  - `ownserp audit remove` or `ownserp audit clear-reservations` without `--yes` when there are files to delete. It lists them first and deletes nothing.
- 3: an authentication problem.
  - `ownserp.auth_missing` and `ownserp.auth_failed`.
  - `ownserp doctor` found no key, or Serper rejected the key.
- 4: a refusal that spends nothing.
  - `ownserp.budget_refused`, `ownserp.credits_exhausted`, `ownserp.rate_limited`, `ownserp.auth_rate_limited`, `ownserp.caller_rate_limited`, `ownserp.update_rate_limited`, and `ownserp.run_once_in_flight`. The rate limits share one code, so a script retries them the same way.
- 5: an upstream failure.
  - `ownserp.upstream_failed` and `ownserp.deadline_exceeded`.
  - `ownserp doctor` got no answer from `api.serper.dev/health`, or an answer with a status that is not a success.
- 130, 143, and 129: a stop signal during a tool command: `130` for Ctrl-C, `143` for SIGTERM, `129` for SIGHUP, each with `ownserp.cancelled`. A second signal gives the call 2 seconds, writes queued rows for up to 2 more, and exits with that signal's code. A call that ends within the first 2 seconds can exit with the first signal's code. When rows stay queued, it prints `ownserp: interrupted before the ledger could be written: rows still queued may be lost, and the credits this process still holds are recorded as an abandoned row once its claim goes unrenewed for 10 minutes`. A tool command that ends normally but cannot write its queued rows prints the same consequence after `ownserp: warning: the ledger could not be written before exit (<reason>):`, also under `--quiet`.

`ownserp serve --http` exits with 75 when its async runtime made no progress for 60 seconds, so a supervisor such as systemd or a container restart policy starts it again. Look for the log line before it, and report the request that was running.

`tools/verify.sh` and `tools/smoke.sh` use their own codes: 0 for a pass, 1 for a failed check, 2 for a bad command line, and 128 plus the signal number when a signal stops them, such as 130 for Ctrl-C.

## Common symptoms

### The server refuses to start

- `require_token is on by default and no usable bearer token is configured; create one with ownserp token create <name>, or set OWNSERP_BEARER_TOKENS, OWNSERP_BEARER_TOKEN_FILE, or serve --bearer-token-file; to serve HTTP without a token on purpose, set require_token = false in the profile; the stdio transport needs no token`: run `ownserp token create <name>` and give the printed token to the client. A store that holds only expired or revoked tokens counts as empty. When the profile sets it, the message starts with `require_token turns require_token on`. With a bearer token file the middle part reads `the bearer token file <path> gave no token; fix the problem reported for it, add a name:token line to it, or create a token with ownserp token create <name>`.
- `bind ... reaches beyond this machine, so the server needs a bearer token; create one with ownserp token create <name>, or set OWNSERP_BEARER_TOKENS, OWNSERP_BEARER_TOKEN_FILE, or serve --bearer-token-file`: create a token, or bind to loopback. `require_token = false` does not lift this one.
- `bind ... reaches beyond this machine, so the server needs a spending cap`: set the `session_budget_credits` profile key to the most credits all callers may spend together. Set the `per_call_credit_ceiling` profile key too, to cap one call. Then run `ownserp doctor --http --bind <your bind>` to confirm. The container image binds `0.0.0.0:8777`, so it needs a profile on its volume that sets `session_budget_credits`, named with `-e OWNSERP_PROFILE=<path>`; `docs/operations.md` shows the commands. A loopback bind such as `127.0.0.1:8777` may run uncapped with a warning when no outside allowed host is set.
- `OWNSERP_ALLOWED_HOSTS names the host <host>, so callers beyond this machine reach the server by that name`: an allowed host that is not `localhost`, an address in `127.0.0.0/8`, or `[::1]` means outside callers use the server. Set a bearer token and `session_budget_credits`, or list only loopback names.
- `... resolved to a non-loopback address`: the bind name resolved to an address beyond this machine. It needs the same bearer token and session budget, or a loopback bind.
- `... resolved to a non-loopback address; create a token with ownserp token create <name>, or set OWNSERP_BEARER_TOKENS, OWNSERP_BEARER_TOKEN_FILE, or serve --bearer-token-file before serving beyond this machine`: the listener landed beyond loopback with no usable token. Create one, or bind to a loopback address.
- `the token name <name> is used both by the token store <path> and by OWNSERP_BEARER_TOKENS or the bearer token file; rename the static token, or run ownserp token remove <name> --yes and create the store token again under another name`: two callers would share one name in the logs and metrics. Rename one of them.
- `bearer token <name> is shorter than 32 characters; generate one with openssl rand -base64 48`: use a longer random value.
- `bearer token <name> has fewer than 10 distinct characters, so it is easy to guess; generate one with openssl rand -base64 48`: a token such as 32 copies of one letter is refused. Replace it with a random value.
- `bearer token <name> repeats one block of <n> characters, so it is easy to guess; generate one with openssl rand -base64 48`: the token is one short block written over and over, such as one 10 character block written four times. Replace it with a random value.
- `bearer token <name> has a run of 8 or more consecutive characters, such as abcdefgh or 87654321, so it is easy to guess; generate one with openssl rand -base64 48`: the token holds 8 or more characters in a row that count up or down by one. Replace it with a random value.
- `<name> holds bytes that are not UTF-8, so ownserp cannot read it; set it again as UTF-8 text or unset it`: an `OWNSERP_*` variable, `SERPER_API_KEY`, `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `APPDATA`, or `LOCALAPPDATA` holds bytes that are not UTF-8. The message names each such variable, never its value. Set it again or unset it. Every command that reads settings refuses this, `ownserp doctor` included.
- `profile <path> is writable by the group or other users, who could change its budget, token rule, and bind; run chmod 644 or chmod 600 on it`: on Linux and macOS, run one of those commands on the profile file.
- `profile <path> is owned by another user, who could change its budget, token rule, and bind; chown it to the user that runs ownserp`: on Linux and macOS the profile must belong to the user that runs ownserp or to root. In the container that user is uid 10001. When the profile is a symbolic link, the file it points at is checked.
- `entry <n> has no name`: write every entry as `name:token`.
- `OWNSERP_ALLOWED_HOSTS holds "<entry>", which is not a host or host:port; write a name such as api.example.com or api.example.com:443, and an IPv6 address in brackets such as [::1], with no scheme, path, or wildcard`: fix the entry. For a profile value the message starts with `allowed_hosts holds`. A bad port and an IPv6 address without brackets are refused too, and stdio `serve` and the tool commands refuse it as well.
- `profile <path> sets <key>, which is removed because the server reads each client address from its own TCP connection; delete the key`: the profile holds a setting that no longer exists. Delete that line.
- An unknown profile key or a newer profile `version`: fix the profile, or upgrade ownserp.
- `allowed_tools names <tool>, which is not a tool; use only these names: ...`: fix the name. For the flag the message starts with `--allowed-tools`. A list with no name is refused too; unset the setting to serve every tool.
- `caller policy <path> is not valid caller policy JSON`, `names the caller <name>, but no bearer token has that name`, `lists <tool>, which is not a tool`, `the tools list of <name> is empty`, `every tool listed for <name> ... is off on this server`, or `<field> of <name> is <n>, outside 1 to <most>`: `serve --http` reads `callers.json` beside the token store at startup and stops on a broken file. Fix the entry the message names, or remove the file. `ownserp doctor --http` shows the same problem.
- `ownserp doctor --http` shows each of these without starting a server.

### A host is refused

The answer is `403` with `ownserp.host_refused`.

- The client sends the name or address it connects to. When that is a hostname, or the bind is `0.0.0.0`, add it with `OWNSERP_ALLOWED_HOSTS=serp.internal.example`, or `allowed_hosts` in the profile, and restart.
- `allowed_hosts` replaces the list built from the bind address. Add `127.0.0.1` too when you call the server locally, such as with `tools/smoke.sh`.
- A bind on `0.0.0.0` or `::` refuses every host until `OWNSERP_ALLOWED_HOSTS` is set. The container needs it.
- An entry with a port matches only that port. Leave the port out to match any port.
- The health routes are never refused for their host.

### The skill copy is not refreshed

- `a symbolic link, which ownserp leaves alone`: ownserp never writes through a link. Remove the link, then run the `ownserp skill install --tool <client>` command that doctor names.
- `cannot be written (...); fix the folder permissions, or run ownserp skill auto-install off`: give the user that runs ownserp write access to the skills folder, or turn the auto install off.
- `the project copy of the ownserp skill at <path>: differs from this build; run ownserp skill install --tool <client> --scope project --force`: serve refreshes only user copies, so run the named command in that project.
- `is a folder, not the switch file; move that folder away` or `is a file where the config folder belongs; move that file away`: move it away first, then run `ownserp skill auto-install on` or `off`.

### The token store is refused

`serve --http` stops at startup, the `token` commands stop, and `ownserp doctor` lists the problem. The message starts with `token store <path>` and names the reason:

- `is a symbolic link; point the setting at the real file`: set `OWNSERP_TOKEN_STORE` or `token_store` to the real file.
- `is not a regular file`: point the setting at a file, not a folder.
- `is readable or writable by the group or other users; run chmod 600 on it`: run that command on the store.
- `is owned by another user; chown it to the user that runs ownserp`: in the container that user is uid 10001.
- `sits in <folder>, which the group or other users can write; run chmod 700 on that folder`: another user could swap the file. Run the command.
- `sits in <folder>, which a user other than the one that runs ownserp or root owns; keep the store in a folder of the user that runs ownserp`: move the store, and set `OWNSERP_TOKEN_STORE`. `ownserp token create` runs this check and the `chmod 700` check above before it writes the first token too.
- `is larger than 1048576 bytes; ownserp token remove <id> --yes reads a store up to 4194304 bytes, so remove the tokens nobody uses`: the server and `token list` refuse the store. Run `ownserp token remove <id-or-name> --yes` for the tokens nobody uses until `ownserp token list` reads the store again. Above 4 MiB, restore the file from a backup instead.
- `would grow to <n> bytes, past the 1048576 bytes a server reads, so nothing was written; remove the tokens nobody uses with ownserp token remove <id> --yes and try again`: a `token create` or `token revoke` stopped before it wrote. Remove unused tokens, then run it again.
- `is not valid token store JSON`, `is version <n>`, `holds the id <id> twice`, `holds the name <name> twice`, or `entry <n> has ...`: the file was edited by hand or damaged. Restore it from a backup, or remove it and create the tokens again.
- `is locked by another ownserp token command; wait for it to finish and run the command again`: another `token` command holds `tokens.json.lock`. Run the command again when it ends.

A running server that finds the store changed and broken keeps its last good copy and logs `the token store could not be reloaded; the last good copy stays in use for up to 60 seconds, then store tokens are refused until the store reads again; this warning repeats at most once a minute`. After 60 seconds it logs `the token store has not read for over 60 seconds; store tokens are refused until it reads again, and static tokens still work`, and every store token gets `401`, so a token revoked in the broken file cannot stay in use. `/metrics` shows `auth.tokenStore.reloadFailing` and `auth.tokenStore.storeTokensRefused`, and `/readyz` answers `503` with `ownserp.token_store_unreadable`, so a supervisor sees it. Fix the file; the next good copy loads within about one second, and the server logs `the token store reads again; store tokens are accepted again`. A server with `require_token` off also requires a token from the first failed read of a store file that exists, and keeps requiring one until it restarts, even after the file is fixed or removed.

`ownserp token create` refuses with exit code 2 when the name is not 1 to 32 characters of `a-z`, `0-9`, `_`, and `-`, when `the token store already holds a token named <name>`, when `the name <name> is already taken by a token in OWNSERP_BEARER_TOKENS or the bearer token file`, when the name has the shape of a token id (8 characters of `0-9` and `a-f`), when `--expires-in-days` is outside 1 to 3650, or when the expiry would fall after `9999-12-31T23:59:59Z`. `create` reads the static names from `--bearer-token-file`, `OWNSERP_BEARER_TOKEN_FILE`, or `OWNSERP_BEARER_TOKENS`; when the server takes its file from `serve --bearer-token-file`, pass the same file to `create`. A malformed `OWNSERP_BEARER_TOKENS` or bearer token file does not stop a `token` command: `create` prints the problem as a warning and checks the name against the static names it could read, and `list`, `revoke`, and `remove` read only the store. When `create` stores a token but cannot print it, such as when the reader closed standard output, it exits 1 and names `ownserp token remove <name> --yes`, because the token cannot be shown again. `ownserp token revoke` and `ownserp token remove` exit 2 with `the token store <path> holds no token with the id or name <id-or-name>; run ownserp token list to see them`. Without a config folder and no `OWNSERP_TOKEN_STORE`, every `token` command stops with `no absolute base directory for the token store; set HOME or XDG_CONFIG_HOME, or set OWNSERP_TOKEN_STORE or --token-store to an absolute path`.

### The token file is refused

The server stops at startup, and the message names the file and the reason:

- `is a symbolic link`: point the setting at the real file.
- `is not a regular file`: point it at a file, not a folder.
- `is readable or writable by the group or other users`: run `chmod 600` on it.
- `is owned by another user`: run `chown` so the user that runs ownserp owns it. In the container that is uid 10001.
- `is larger than 65536 bytes`: keep only the tokens in it.
- `gave no token`: the file holds no entry. Add a `name:token` line; blank lines and `#` lines are skipped. With `require_token = false` on a loopback bind and no store token, an empty file is not refused: the server starts with no token and logs a warning.

When both the file and `OWNSERP_BEARER_TOKENS` are set, the file wins and the variable is ignored. `ownserp config show` adds a note that says so. On Windows the permissions and the owner are not checked.

### Lockout

- Five wrong tokens from one address within 60 seconds lock it for 30 seconds. The address is the TCP peer address of the connection, and no request header changes it. IPv6 addresses in one `/64` count as one.
- The answer is `429` with `ownserp.auth_rate_limited` and the seconds left in `Retry-After`. The body gives the same number as `retryAfterSecs`. While the lock lasts, a correct token is admitted at once; only a wrong or missing token gets the 429. Wrong guesses are counted, logged at most once a minute, and do not extend the lock. A store token is always checked, also from a locked address, and a wrong one never counts toward the lock.
- `/metrics` counts `auth.failures`, `auth.lockouts`, and `auth.lockedRefusals`.

### Readiness answers 503

The body holds only the code. The detail is in the log, at most once a minute, and in `readiness.problem` in `/metrics`.

- `ownserp.shutting_down`: the server is draining after a stop signal. This is expected.
- `ownserp.auth_missing`: the server started with no API key. Set `SERPER_API_KEY` and restart.
- `ownserp.ledger_fault`: the ledger failed its last write. See the next entry.
- `ownserp.token_store_unreadable`: the token store has not loaded for over 60 seconds, so store tokens are refused. Run `ownserp doctor`, and see `ownserp.token_store_unreadable` above.

### The ledger is unhealthy

When a ledger write fails, the call still answers, its row waits in memory, and the ledger counts as unhealthy.

- Readiness answers `503`, and `/metrics` shows `ledger.healthy: false`, `ledger.queued`, and `ledger.queuedOldestSecs`.
- With a budget set, paid calls are refused with `ownserp.ledger_fault` until a write succeeds. Free calls keep working.
- The server retries the waiting rows on its own, from every 500 milliseconds up to every 30 seconds, and each readiness check tries again at most every 2 seconds. Once a write succeeds, the ledger is healthy again with no restart. When the oldest waiting row has waited 60 seconds, the log shows `queued ledger rows have waited too long to be written; the retry goes on`, at most once a minute.
- Fix the cause: free disk space, fix the folder permissions, or move the ledger with `OWNSERP_LEDGER_DIR`. `ownserp doctor` names the path.
- When the message starts with `<n> earlier calls (<credits> credits) could not be recorded` and says the `error:ownserp.rows_lost` row is not written yet, `ledger.lost` is above 0. Until that marker row is written, the ledger reads not ready and paid calls are refused. The retry writes it on its own, with no restart, and paid calls then resume. The marker row carries the lost credits, so a restart counts them too. Fix the cause of the failed write, as above, when the message stays.
- When the message says `calls.reservations.jsonl is damaged (<reason>), so credits reserved by other processes cannot be counted against the session budget`, the file that shares reservations between processes is a link or not a regular file, passes 1 MiB, is not UTF-8, ends with a partial line, holds a line that is not a record (a record from a build that wrote a `pid` field included), or repeats an owner. A link or a folder at `calls.reservations.jsonl.tmp` counts as damage too. A process that opens the ledger over a damaged file reads not ready from the start. Run `ownserp audit clear-reservations --yes`: it deletes the file and its `.tmp` path under the ledger lock, and each running process writes its claim again within 60 seconds. Or stop the ownserp processes on that ledger and delete the file by hand. `ownserp audit verify` and `ownserp doctor` both report a damaged reservation file, with the same next step, and `/metrics` shows it under `ledger.reservations`. `ownserp audit rotate` leaves the file in place, so it does not clear it.
- When `ownserp audit verify` says `damaged_chain`, run `ownserp audit rotate --archive-damaged`. When it says `foreign` for a ledger whose first row was cut short, run the same command. When it says `newer_format`, upgrade ownserp; the file stays in place. When it says `repairable_tail`, do nothing: the next start trims the partial last line, and `ownserp doctor` lists it as a warning, not a problem.

### The ledger holds rows you did not call

Two kinds of row record a fault rather than a call:

- Tool `abandoned`, status `error:ownserp.abandoned`: a process held credits in `calls.reservations.jsonl` and did not renew its claim for 600 seconds, most likely because it was killed during a call, or its claim was dated more than 600 seconds ahead of the clock. The next reservation or ledger write of a running process recorded the claim's credits as this row, once, so the budget still counts them. Until then the expired claim counts against the budget on its own, and the call that records it counts it only once. `ownserp audit rotate` records the expired claims into the chain it archives and keeps the live claims, so the fresh chain starts at 0 plus the live claims. A clock that jumps by 10 minutes can also turn a live claim into such a row; the call's own row then counts too, which overcounts on the safe side. A clock that reads before 1970 records no such row: every claim counts as live until the clock is set. Nothing needs fixing. Abandoned rows count until `ownserp audit rotate` starts the count again, so run it only when a fresh budget is intended.
- Tool `ledger`, status `error:ownserp.rows_lost`, with the credits of the lost rows: one or more rows could not be written, because the queue of 256 waiting rows was full or a row could not be encoded. The retry writes the marker on its own, so the chain shows where rows are missing and still counts their credits. Paid calls resume once it is written; see the entry above.

Neither kind is a call: the `calls` count of `usage` and `/metrics` leaves them out, and their credits still count. A budget refusal for a spent chain, the `usage` summary, `ownserp audit verify`, and `ownserp doctor` name the credits in abandoned rows, such as `<n> abandoned rows hold <credits> credits for calls whose process stopped before they finished`, followed by a note that they count against the session budget until `ownserp audit rotate` starts a fresh chain. `ownserp audit verify` and `ownserp doctor` also report claims that wait to be recorded: `<n> expired claims wait to be recorded as abandoned rows`. `/metrics` shows them as `ledger.reservations.expiredClaims`, and `ownserp audit clear-reservations` counts the live and expired claims with their credits.

### The keychain does not answer

On a host with no keyring service, such as a Linux server without a desktop session, the keychain read fails or does not answer within 5 seconds.

- A read that does not answer within 5 seconds is abandoned. Later reads in the same process fail at once with the same `did not answer within 5 seconds` text, so a stuck keychain costs the wait only once.
- `ownserp doctor` shows `keychain error:` with the cause, and tool calls answer `ownserp.auth_missing` with `causes`.
- Set `SERPER_API_KEY` in the server's environment instead. The keychain is not read when the variable is set.
- `ownserp config set-api-key` reads the key from standard input and refuses a terminal, so pipe it in: `printf '%s\n' "$SERPER_API_KEY" | ownserp config set-api-key`.
- When `SERPER_API_KEY` is set and the keychain also holds a key, the variable wins. `ownserp config show` notes the stored key, and `ownserp config delete-api-key` removes it.

### An old variable is ignored

A variable named `OWNSERP_TRUSTED_PROXIES` or one of `OWNSERP_PACK`, `OWNSERP_USD_PER_1K`, `OWNSERP_CACHE_TTL_SECS`, `OWNSERP_CACHE_MAX_BYTES`, `OWNSERP_PER_CALL_CREDIT_CEILING`, `OWNSERP_SESSION_BUDGET_CREDITS`, `OWNSERP_RATE_LIMIT_PER_MINUTE`, `OWNSERP_ENABLE_BATCH`, `OWNSERP_ALLOWED_TOOLS`, `OWNSERP_DEFAULT_FRESHNESS`, `OWNSERP_AUTO_RESOLVE_LINKS`, `OWNSERP_REQUEST_TIMEOUT_SECS`, and `OWNSERP_REQUIRE_TOKEN` has no effect. `serve`, the tool commands, and `doctor` print one warning line that starts with `ignored removed variables:` and names each one with its replacement, such as `OWNSERP_CACHE_TTL_SECS is now the cache_ttl_secs profile key`. Move a value that has a profile key into the profile file, and unset the variable. A spending cap or `require_token = false` set only through such a variable does not apply until the profile sets it. `UPGRADING.md` lists every removed name with its profile key, and holds the upgrade steps.

### research carries a passages_by_words note

`research` picked passages by word match, and the note message names the reason. Run `ownserp passage-model status` on the server host. When it says `not installed`, `incomplete`, or `damaged`, run `ownserp passage-model sync`; a running server uses the model from its next `research` call. When the model is `installed` and the reason says scoring passed its time budget, ask for fewer pages with `maxPages`, or set `RTEN_NUM_THREADS` to give the model more threads. `docs/operations.md` covers the passage model.

### The MCP client lists no tools or cannot connect

- Over stdio, run `ownserp serve` by hand: a settings error is printed on standard error before the session starts.
- Over HTTP, run `tools/smoke.sh` with the same base URL and token. It names the first probe that fails and prints the server's remedy.
- A browser-based client sends `Origin` and is refused with `ownserp.origin_refused`. Use a client that does not, or stdio.
- `batch` is listed only when `enable_batch` is on. A tool left out of `allowed_tools` is not listed, and over HTTP a token that `callers.json` limits sees only its own tools.
- `-32700 Parse error`: a stdio line was not JSON, or was longer than 16 MiB. The session goes on; fix the client's framing.
- `-32601 Method not found`: the client called a method the server does not serve. `-32602` names a known method whose params have the wrong shape.
- `-32002`: `resources/read` named a URI other than `skill://ownserp/SKILL.md`.

### A REST call answers 406 or 415

- `406` with `ownserp.bad_request`: the `Accept` header allows neither `application/json`, `text/markdown`, nor `text/plain`. Send one of them, or leave the header out to get JSON.
- `415` with `ownserp.bad_request`: the body was sent without `Content-Type: application/json`, such as by `curl -d` with no `-H 'content-type: application/json'`, or with a `Content-Encoding` such as `gzip`. Send the JSON uncompressed with that content type. A call with no arguments may send no body at all.
