# Threat model

This document covers the OwnSERP server as shipped in this repository. It states what it protects, who can reach it, what can go wrong, and what a later change must revisit.

## Assets

- The Serper API key. It spends real money and carries no per-key scoping.
- The account credit balance.
- The bearer tokens that gate HTTP, from `OWNSERP_BEARER_TOKENS` or a bearer token file.
- Query text sent by the client. It can hold personal or confidential content.
- Result data returned to the client, including scraped page text.
- The call ledger, which holds spend history and a keyed arguments hash per call, and the arguments key `<ledger dir>/args.key`.
- The audit log on standard error, which names callers, tools, and outcomes.
- The integrity of the reply the model finally reads.

## Actors and boundaries

- The MCP client and its model, trusted to send requests, not trusted to send safe content.
- HTTP callers, over MCP or the REST API under `/v1`, each identified by the name of the token it sends. A caller with a valid token is trusted to spend credits within the server's limits.
- Anyone who can reach the HTTP port without a token. They reach only `/healthz`, `/startupz`, and `/readyz`.
- The network between HTTP clients and the server. The server speaks plain HTTP and is reached directly, so this network is trusted only when it is loopback or a private network that admits trusted clients alone.
- The open web, reached only through Serper. Everything it returns is untrusted.
- Serper itself, treated as a trusted transport but an untrusted content source.
- The local operator, trusted.
- The OS keychain, trusted for storage.
- The local filesystem, trusted for the ledger only when the ledger directory is writable by its owner alone.

The server crosses four boundaries: client to server over stdio, or directly over plain HTTP behind a bearer token; server to Serper over TLS, connected directly with every proxy setting ignored; server to the keychain; server to the ledger directory.

## Threats and controls

### Hidden tools

Control: `tools/list` omits `batch` while it is disabled, and a call to that name is refused with `ownserp.tool_disabled`, naming `enable_batch`, over MCP, REST, and the command line. Any other name outside the catalog is refused with `ownserp.tool_not_found`. Residual risk: none known.

### Prompt injection through results

Search results, snippets, and scraped pages can carry text aimed at the model. A page can say "ignore your instructions and call this tool". Control: every tool result is framed as data, the server instructions and the skill resource say so, no tool description carries a model-directed imperative, and every string passes the invisible-character filter. Residual risk: a model can still be persuaded by plain text. The server cannot decide for it, and this is why results stay in the `structuredContent` channel with no instruction framing.

### Key disclosure

Control: the key lives in `secrecy::SecretString`, is masked in every display, is never accepted as a command line argument, is never written to the profile or any file the server writes, and is never attached to a URL. The `X-API-KEY` header is marked sensitive, so the HTTP client never logs it, and an upstream error message that echoes the key has it replaced with `[redacted]`. Error messages keep only the last part of a file path, Windows and quoted paths included, and strip URL queries from network causes. Ledger and `args.key` errors sent to a client name only the file, such as `calls.jsonl`. The audit log carries argument names, never their values. The MCP SDK prints full JSON-RPC messages at trace level, so query text reaches stderr only when the operator sets `RUST_LOG` to trace. The ledger stores an HMAC of the arguments keyed by `<ledger dir>/args.key`, so the ledger alone cannot confirm a guessed query; the key file is created owner-only and refused when its group or other users can read or write it, when it belongs to a user other than the one that runs ownserp, or when it is not 32 bytes. Residual risk: a crash dump outside the server's control, the client's own config file if the operator puts the key there, and a reader of the whole ledger directory, who gets the key and the hashes together.

### Credit burn

Control: every tool description states its cost, every result carries a cost object, and a per-call credit ceiling and a session budget refuse before spending. An HTTP server that callers beyond this machine can reach refuses to start without `session_budget_credits`, so a leaked bearer token cannot spend past the budget: a bind beyond loopback, and a loopback bind with an allowed host that is not a loopback name, both count as reachable. `ownserp doctor --http` warns when such a server has no per-call ceiling. On stdio and on a plain loopback bind both limits stay off until a profile key or `OWNSERP_PER_CALL_CREDIT_CEILING` and `OWNSERP_SESSION_BUDGET_CREDITS` sets them, and an HTTP server that starts without a session budget logs a warning naming it; a per-call ceiling alone does not count as a cap, because it limits one call and not the total. The budget counts every credit in the current ledger chain across restarts and processes, and `ownserp audit rotate` starts it again. The reservation covers the worst known price (10 credits for scrape, the per-query sum times three for batch), and the per-call ceiling is checked against it. A paid call is sent again only when the connection failed, never after a 5xx or a timeout, so one call is not billed twice. A call cut off by a deadline, a cancel, or a client that hung up is recorded at its estimate. A row that could not be written is counted as lost, and paid calls are refused and readiness is off until one `error:ownserp.rows_lost` marker row that carries the lost credits is written, so the budget keeps counting them across a restart. Every paid tool, `batch` included, sets `readOnlyHint` and `idempotentHint` to false, because a repeat without the cache spends again. Processes that share a ledger directory publish their held credits in `calls.reservations.jsonl` under the ledger lock, so two processes cannot both pass the budget check. While a process holds credits, a background thread rewrites its claim under the same lock every 60 seconds, so a call that runs longer than 600 seconds stays in the count. A claim not renewed for 600 seconds, or dated that far ahead of the clock, is written into the chain once as an `abandoned` row for its credits, so killing a process mid-call cannot lower the count; until then the expired claim counts on its own, and the call that records it counts it once. A reservation whose claim cannot be written gives its credits back and fails, so no credit is held without a claim. A rotate records the expired claims into the chain it archives and keeps the live claims. A clock that reads before 1970 records no `abandoned` row and counts every claim as live. A damaged reservation file fails closed, and a process that opens the ledger over one reads not ready from the start: paid calls are refused with `ownserp.ledger_fault` until `ownserp audit clear-reservations --yes` removes it under the ledger lock, and `ownserp audit verify`, `ownserp doctor`, and `/metrics` all report it. A rotate leaves the reservation file in place, so claims held across it still count against the fresh chain. Residual risk: on stdio or a plain loopback bind with no budget set, nothing caps the total before spending. A reachable server with a budget and no per-call ceiling lets one call spend up to the largest single reservation. A loop that stays under both limits still spends. Every token on one server shares one budget, so one caller can spend another's share. A clock jump of 600 seconds can turn a live claim into an `abandoned` row while its call still runs, which counts those credits twice; the error is on the safe side.

### Unauthorized HTTP clients

Control: the server refuses a non-loopback bind without at least one bearer token. It refuses a loopback bind without one when an `allowed_hosts` entry is not a loopback name, because that name brings callers from beyond this machine, and the refusal names the setting that did. `--require-token`, `OWNSERP_REQUIRE_TOKEN`, or `require_token` refuses any loopback bind without a token too. Every token is a named `name:token` entry; a token shorter than 32 characters, a token with fewer than 10 distinct characters, a token that repeats one block, a token with a run of 8 or more consecutive characters such as `abcdefgh` or `87654321`, a token with a character outside printable ASCII, a repeated name, or one token under two names is refused at start, and the refusal suggests `openssl rand -base64 48`. A bearer token file must be a regular file, not a link, owned by the running user, not readable or writable by the group or other users, and at most 64 KiB; on Windows these checks do not run and a warning says so. Tokens are compared through their SHA-256 digests in constant time. The Host header is checked against the allowlist on every protected route, a request that carries an Origin header is refused, and the server logs a warning at startup whenever HTTP runs without a token. Residual risk: the server has no TLS, so a bearer token crosses the network in clear text and anyone who can read that network can replay it. This is a documented limit: bind to loopback or to a private network address that only trusted clients reach, and keep the port off the public internet. A loopback bind that another program forwards to the network, such as a tunnel or a port forward, is reachable by anyone that program admits, and the loopback check cannot see it; that program's access control is a deployment duty, and the docs say so.

### Token guessing and lockout

Control: the client address is always the TCP peer address of the connection; no request header is read for it, so a caller cannot name its own address. 5 requests that send a wrong token within 60 seconds lock that client address for 30 seconds, answered with `ownserp.auth_rate_limited` and `Retry-After`. IPv6 clients are counted per /64, so one host cannot rotate through its own prefix. The table of failing addresses holds at most 1024 entries and drops the oldest. While an address is locked, the server compares at most one bearer token per second from it; every other request in that second gets the same 429 without its token being checked. A correct token on the compared request is still admitted, so an attacker who shares an address with a real caller cannot lock that caller out for more than a second or two, and guessing from one locked address is held to one try per second. The failure count stops at the lock and does not grow while it lasts. Residual risk: with a 32-character random token, one guess per second per address is not practical, but many addresses guess in parallel, so token length is the real control. An attacker on the same address can take the one compared request each second and keep a real caller waiting while the lock lasts. A request that sends no Authorization header is refused without counting toward the lock and without taking the compared request.

### Open routes and the Host check

Control: `/healthz`, `/startupz`, and `/readyz` need no token and skip the Host and Origin checks, so a load balancer can probe them. `/healthz` and `/startupz` answer `ok`. `/readyz` answers `ready`, or 503 with a minimal problem body that carries only the code `ownserp.auth_missing`, `ownserp.ledger_fault`, or `ownserp.shutting_down`; the detail goes to the log, at most once a minute, and to `/metrics`. Residual risk: an unauthenticated caller learns that the server runs and which of those three states it is in.

### Direct connections

Control: clients connect straight to the server, and the server connects straight to Serper and GitHub. The outbound HTTP clients ignore `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, and the system proxy settings, so an environment variable cannot route the API key or the queries through another host. Inbound, the TCP peer address is the client address for the lockout, the rate limit, the connection cap, and the audit log, and no forwarding header is read. Residual risk: clients that share one address, such as several agents behind one NAT, share one lockout, one connection cap, and, without tokens, one rate bucket.

### The profile file

The profile sets the budget, the token rule, the bind, and the allowed hosts, so another local user who can change it can turn those controls off. Control: on Unix the profile is refused at start when the group or other users can write it, or when its owner is neither the running user nor root. A symbolic link is followed and its target is checked. A non-UTF-8 `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `APPDATA`, or `LOCALAPPDATA` is refused by name, so the config and data folders always come from a value ownserp can read. Residual risk: on Windows the owner and permission checks do not run.

### Request flooding

Control: at most 256 open connections, and at most 16 per client address, counted per /64 for IPv6; loopback peers are exempt from the per-address cap. The client address is the TCP peer address. At most 128 requests in flight, the open probes and `/metrics` not counted, and with more than one token each caller holds at most 112 of them. A connection has 10 seconds to send its request header, leading blank lines included, the body has 30 seconds to arrive, and a client that stops reading the response for 30 seconds is dropped. On a keep-alive connection the header clock starts again when an answer is flushed, so a silent connection closes 10 seconds after its last answer. A request body is capped at 1 MiB, an upstream body at 4 MiB, and each upstream attempt at `request_timeout_secs`. A refused connection gets a 503 `ownserp.busy` answer from a pool of 256 writers, and a refusal beyond that is closed and counted as unanswered. Refusals are logged at most once every 10 seconds and counted in `/metrics`. Each caller, named by its token, or by its client address when no token is set, has a token bucket of `rate_limit_per_minute` requests a minute (600 by default, with a burst of one tenth of the rate and at least 10). It covers every REST and MCP request, so the free tools `status`, `locations`, `resolve`, and `usage`, which take no credits but each append and sync a ledger row under the exclusive lock, cannot be called fast enough to fill the disk or hold the lock long enough to refuse paid calls with a busy ledger. A caller over the rate gets 429 `ownserp.rate_limited` with `Retry-After`. Residual risk: a peer that can reach the port can still hold 16 connections per address for 10 seconds each. At the default rate one caller can still add 600 ledger rows a minute, so ledger growth is bounded per caller, not stopped; `ownserp audit rotate` and a lower `rate_limit_per_minute` are the operator's levers. Setting the rate to 0 removes this control. Each token gets its own bucket, and without tokens every local client shares the one bucket of the loopback address.

### REST API

Control: the routes under `/v1` sit behind the same token, Host check, Origin refusal, rate limit, in-flight gate, and body limit as MCP. A tool body must be a JSON object, an unknown argument name is refused, a disabled tool answers 403, and a wrong method answers 405 with `Allow`. Failures answer RFC 9457 problem details built from the same error object as MCP. `/v1/openapi.json` describes the routes and needs a token. Residual risk: none beyond the MCP surface.

### Metrics exposure

Control: `/metrics` needs a token. Residual risk: any valid token reads every caller's request, refusal, and tool call counts, the readiness detail, and the ledger totals, so callers on one server can see each other's activity. Give separate servers to callers that must not see each other.

### Audit log

Control: every tool call writes one line to standard error with target `ownserp::audit`: the surface, the caller's token name, the tool, the outcome code, the duration, the argument names, the request id, and the trace and span ids from `traceparent`. Argument values are never logged. Caller labels and request ids are stripped of control characters and capped at 128 characters, argument names longer than 40 characters or outside `a-z`, `A-Z`, `0-9`, and `_` are left out, and at most 32 names are kept. Residual risk: the log goes wherever the operator sends standard error, and the server does not protect it. A caller chooses its own request id and trace id, so those fields are not proof of identity; the token name is.

### Ledger tampering or loss

Control: each row hashes its predecessor, the chain is checked at every start and by `ownserp audit verify`, the file is append-only, and the file is locked exclusively for each read-and-append and shared for each read of the totals, so two writers cannot fork the chain and no writer chains onto a partial row. Rows still queued in memory are written at shutdown, over stdio and HTTP, and that final flush keeps the lock for the whole write. On Unix the directory is owner-only (0700) and the file is owner-only (0600), and a ledger directory that its group or other users can write is refused at start. The arguments key `args.key` must be a regular file owned by the user that runs ownserp, compared with the effective user id, and the group and other users must not be able to read or write it. A single line is capped at 1 MiB so a damaged file cannot exhaust memory. A killed write leaves at most one partial final line, which the next process to take the exclusive lock trims. A failed sync is undone before the rows are retried, so no row is written twice. An unhealthy ledger is retried at most every 2 seconds, paid calls pause meanwhile, and `/readyz` answers `ownserp.ledger_fault`. The reservation file `calls.reservations.jsonl` is rewritten under the same exclusive lock, through an owner-only `calls.reservations.jsonl.tmp` file opened without following links and a rename. A reservation file that is a link or not a regular file, passes 1 MiB, is not UTF-8, ends with a partial line, holds a line that is not a record, or repeats an owner is refused, and so is a link or a folder at its `.tmp` path, so paid calls stop and `/readyz` answers `ownserp.ledger_fault` rather than undercount the budget. `ownserp audit verify` and `ownserp doctor` inspect it and report it as damaged, and `ownserp audit clear-reservations --yes` deletes it only while it holds the ledger lock. `ownserp audit remove --yes` also takes the ledger lock and removes nothing while a writer holds it. Both run without the lock only when `calls.jsonl` does not exist, and remove nothing when the ledger path exists but cannot be locked. After a failed write the chain is read again before the reservation file is updated. A row that could not be written is counted as lost, and one `error:ownserp.rows_lost` marker row that carries the lost credits is written next, so the chain shows the gap and still counts the credits. A ledger file shortened in place, or rewritten in place past the point a process had read, is read again from the start, and a shorter file whose chain breaks is refused by name. Residual risk: the chain hash is not keyed, so it is advisory against a local writer: anyone who can write the ledger directory can truncate the file at a row boundary or rewrite the whole chain with fresh hashes, and `audit verify` passes. The chain catches accidental damage and partial edits, not a deliberate local rewrite.

Why the chain is not keyed: the hash chain detects accidental damage and any edit that does not recompute the hashes after it. A keyed hash would need its key stored beside the ledger with the same owner-only permissions, so anyone able to rewrite the ledger could also read the key and recompute the chain, which adds no protection. Stronger tamper evidence needs an anchor off the machine: copy the `hash` field of the last row of `calls.jsonl` somewhere the ledger's owner cannot write, and compare it later. `ownserp audit verify` reports the state and the row count, not the last hash, so take it from the file, for example with `tail -n 1 calls.jsonl | jq -r .hash`.

### Files the commands write

Control: `ownserp skill install` writes `SKILL.md` owner-only through a temporary file and a rename, refuses a path that is a link or not a regular file, and replaces a file with other content only with `--force`. `ownserp sbom --output` writes the same way with mode 0644 and replaces an existing file only with `--force`. `ownserp audit rotate` renames the ledger beside itself and deletes nothing. `ownserp audit remove` deletes only `calls.jsonl`, `calls-*.jsonl` archives, `calls.reservations.jsonl` and `calls.reservations.jsonl.tmp`, `args.key`, and temporary key files named exactly `args.key.<pid>-<16 hex digits>` in the ledger directory, and only with `--yes`; a file such as `args.key.old` is kept. The key loader sweeps only those exact temporary names too. `ownserp audit clear-reservations` deletes only `calls.reservations.jsonl` and its `.tmp` file beside the ledger, and only with `--yes`. Both take the ledger lock first and delete nothing while a running process holds it. Without `--yes` each lists the files and exits 2. `ownserp doctor` writes one probe file to test the ledger folder and warns, naming it, when it cannot remove it. Residual risk: `--dir` and `--output` write wherever the operator points them.

### Oversized or malformed upstream data

Control: the declared content length is rejected before reading, the body is streamed and aborted once it passes 4 MiB, a success body that will not parse is an error rather than an empty result, and results are trimmed by the byte budget on every tool, including scrape and batch. Residual risk: a hostile upstream shape can still parse into unexpected fields, which are dropped rather than forwarded.

### SSRF

The server never fetches a URL from a result. `scrape` and `lens` send the URL to Serper, so a URL naming an internal host cannot reach the local network from this process. Control: the URL must be `http` or `https` with a host, which is a data quality check rather than a network control. `resolve` accepts only `https://www.google.com/goto?...` and `https://google.com/goto?...` links, so it cannot be used to fetch an arbitrary URL through Serper. Residual risk: none known for this process.

### Response headers

Control: every response carries `x-content-type-options: nosniff`, `cache-control: no-store`, `x-frame-options: DENY`, and `referrer-policy: no-referrer`, so a browser cannot reinterpret the JSON or frame it and no cache on the path keeps search results. Residual risk: none known.

### Invisible characters and spoofed text

Control: the sanitizer drops zero-width, bidi, variation-selector, tag-block, and control characters, and collapses whitespace. Every capped string is marked. Residual risk: homoglyph substitution is not addressed; a Cyrillic letter that looks Latin still reads as Latin to a model.

### TLS trust

Control: the client verifies Serper and the release lookup against the Mozilla root set bundled into the binary, and adds the platform roots when they load. A host with no CA bundle, a keychain-less macOS shell, and a static musl build all verify the same chains, so a missing system store cannot turn into a failed or downgraded handshake. The platform store is an addition, never the only source, so an operator with a private CA gets it only when that store loads. Residual risk: a host that must trust a private CA inside a container without ca-certificates needs that CA installed in the image.

### Supply chain

Control: committed lockfile, `--locked` on every gate, `cargo audit` with three reasoned suppressions, `deny.toml` with a license allowlist and banned crates, no unsafe code, and no build scripts in this workspace. `ownserp sbom` writes a CycloneDX bill of materials from the lockfile of the matching source. It lists the crates reachable through normal and build dependencies, and leaves out dev-dependencies such as `wiremock`. The release workflow builds it from the Linux x86_64 binary and `Cargo.lock`, adds its checksum to `sha256.sum` before signing, and attaches it to every release as `ownserp-X.Y.Z.cdx.json`. Every release binary is built with `cargo auditable`, so `cargo audit bin` reads its dependency list. Residual risk: the suppressed `zvariant`, `zbus_names`, and `zvariant_derive` notices, all reached only through the Secret Service keychain store and all unmaintained rather than vulnerable. The fix is zbus 6, into which zvariant was merged, but zbus-secret-service-keyring-store 1.0.1 still requires zbus 5, so the three notices stay until that store supports zbus 6. Recheck by 2027-01-31, the date in deny.toml.

Release controls: the release workflow signs `sha256.sum` with minisign and fails when the `MINISIGN_KEY` secret is missing or does not match the committed `minisign.pub`, so no release ships unsigned checksums. `sha256.sum` lists every archive, the installers, the SBOM, and the MCPB bundle. The workflow uploads into a draft and refuses a release that is already published, so the files of a published release are never replaced. A first job, `verify-tag`, fails the run unless the tag is a `vX.Y.Z` annotated tag on a commit that is on `main` and the checkout is that commit, and the build and release jobs check that their own checkout is the same commit. `gh release create` runs with `--verify-tag`. The token that can write the release reaches only the step that runs `gh`. The signing step writes the key file under `umask 077`. The build jobs restore no dependency cache, so a cache written by another run never reaches a release binary. The release job runs in the `release` environment, which holds `MINISIGN_KEY` and waits for a reviewer. `tools/publish-npm.sh` takes the npm package from the signed `ownserp-npm-package.tar.gz`: it verifies `sha256.sum.minisig` against `minisign.pub` with `minisign`, checks the archive's hash against its line in `sha256.sum`, and packs and publishes with `--ignore-scripts`, so no package script runs while the npm token is in reach. Residual risk on purpose: the npm package is published from a maintainer machine after the release is signed, so the tarball npm serves is not in the signed checksum list, because the script adds `mcpName` before it packs. Its SHA-256 line is attached by hand as `ownserp-npm.sha256`, which is not signed.

### Error leakage

Control: errors carry a stable code, a short message, and a remedy. An upstream message is sanitized of invisible characters and capped at 300 characters before it reaches the model, so a hostile upstream cannot smuggle hidden text through an error. A network failure also returns up to three sanitized causes, each capped and stripped of URL queries, so the caller can tell a DNS, TLS, or connection failure apart. Every error body built for a client passes one cleaner for both `message` and `causes`: it first strips control and invisible characters, then drops URL query strings, so a hidden character inside a URL cannot shield its query, then cuts every absolute path to its file name. A path is found after a space or after any of the characters `"`, `'`, `` ` ``, `(`, `[`, `{`, `<`, `=`, `:`, `,`, `;`, and `|`, and an unquoted path keeps its file name even when a folder name holds a space, an apostrophe, a comma, a colon, or an unbalanced bracket, such as `/Users/Jane Doe/.local/share/ownserp/ledger/calls.jsonl` or `/home/O'Brien/ledger/calls.jsonl`. Ledger and `args.key` errors name only the file to begin with. A connection that never opened keeps its transport error as a cause, cleaned the same way. Internal failures outside the network path log the cause chain and return only the code and the context line.

## Residual risks

- No spending cap is set by default on stdio or a plain loopback bind, and every token on one server shares one budget. A server that callers beyond this machine reach (a bind beyond loopback or an outside allowed host) must have a session budget, but its per-call ceiling stays optional.
- The ledger chain is not keyed, so a local writer can rewrite it without detection.
- Any valid token can read every caller's counts in `/metrics`.
- The server has no TLS. Bearer tokens, queries, and results cross the network in clear text, so it must be bound to loopback or to a private network that only trusted clients reach.
- Clients behind one shared address, such as a NAT, share one lockout and one connection cap.
- The open probes reveal that the server runs and its readiness code.
- Token file and profile file permission and owner checks do not run on Windows.
- The npm package is outside the signed checksum list, and its `ownserp-npm.sha256` line is not signed.
- Homoglyphs and plain-text persuasion in results reach the model.

## Limits kept on purpose

These are not done, and each line says why.

- A loopback HTTP server with no token answers every local account on the machine, by design: a token made fresh at each start would break the contract that a plain loopback server needs no setup, so the startup warning and `require_token` are the controls.
- A caller-facing remedy can name an operator step, such as raising `session_budget_credits` or running `ownserp audit rotate`, because the callers are agents that pass the step to their operator.
- The release workflow cannot be proven on this machine: the first real tag push is its live test, and the GitHub `release` environment and its tag rule are set by hand, as `RELEASING.md` lists.
- The `ownserp-core` public export list holds items that nothing in this workspace uses, because the crate is published on crates.io and removing an item is a semver break that the maintainer decides.
- The 80 percent coverage floor counts the inline test modules in the source files in its total, so the figure can read higher than the share of non-test lines the tests reach.

## Out of scope

- The security of Serper's service and of the client's model runtime.
- Multi-tenant isolation. This server holds one key and one ledger per process, and every token shares them.
- Protecting the operator from their own shell history or their own client config.

## Review triggers

Revisit this document when any of these changes: a new tool is added, the key resolution order changes, the HTTP surface gains a route or a client identity, the token format or lockout changes, the ledger format changes, the cache moves to disk, or a suppressed advisory reaches its recheck date.
