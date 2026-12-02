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
- A reverse proxy in front of the server, trusted only when it is listed in `OWNSERP_TRUSTED_PROXIES`.
- The open web, reached only through Serper. Everything it returns is untrusted.
- Serper itself, treated as a trusted transport but an untrusted content source.
- The local operator, trusted.
- The OS keychain, trusted for storage.
- The local filesystem, trusted for the ledger only when the ledger directory is writable by its owner alone.

The server crosses five boundaries: client to server over stdio, or over HTTP behind a bearer token; proxy to server over HTTP; server to Serper over TLS; server to the keychain; server to the ledger directory.

## Threats and controls

### Hidden tools

Control: `tools/list` omits `batch` while it is disabled, and a call to that name is refused with `ownserp.tool_disabled`, naming `enable_batch`, over MCP, REST, and the command line. Any other name outside the catalog is refused with `ownserp.tool_not_found`. Residual risk: none known.

### Prompt injection through results

Search results, snippets, and scraped pages can carry text aimed at the model. A page can say "ignore your instructions and call this tool". Control: every tool result is framed as data, the server instructions and the skill resource say so, no tool description carries a model-directed imperative, and every string passes the invisible-character filter. Residual risk: a model can still be persuaded by plain text. The server cannot decide for it, and this is why results stay in the `structuredContent` channel with no instruction framing.

### Key disclosure

Control: the key lives in `secrecy::SecretString`, is masked in every display, is never accepted as a command line argument, is never written to the profile or any file the server writes, and is never attached to a URL. The `X-API-KEY` header is marked sensitive, so the HTTP client never logs it, and an upstream error message that echoes the key has it replaced with `[redacted]`. Error messages keep only the last part of a file path, Windows and quoted paths included, and strip URL queries from network causes. The audit log carries argument names, never their values. The MCP SDK prints full JSON-RPC messages at trace level, so query text reaches stderr only when the operator sets `RUST_LOG` to trace. The ledger stores an HMAC of the arguments keyed by `<ledger dir>/args.key`, so the ledger alone cannot confirm a guessed query; the key file is created owner-only and refused when its group or other users can read or write it, when it belongs to a user other than the one that runs ownserp, or when it is not 32 bytes. Residual risk: a crash dump outside the server's control, the client's own config file if the operator puts the key there, and a reader of the whole ledger directory, who gets the key and the hashes together.

### Credit burn

Control: every tool description states its cost, every result carries a cost object, and a per-call credit ceiling and a session budget refuse before spending. No cap is set by default; both stay off until a profile key or `OWNSERP_PER_CALL_CREDIT_CEILING` and `OWNSERP_SESSION_BUDGET_CREDITS` sets them, and an HTTP server that starts with neither logs a warning naming them. The budget counts every credit in the current ledger chain across restarts and processes, and `ownserp audit rotate` starts it again. The reservation covers the worst known price (10 credits for scrape, the per-query sum times three for batch). A paid call is sent again only when the connection failed, never after a 5xx or a timeout, so one call is not billed twice. A call cut off by a deadline, a cancel, or a client that hung up is recorded at its estimate. A row that could not be written is counted as lost, and paid calls are refused until a restart, because the budget can no longer be checked. Every paid tool, `batch` included, sets `readOnlyHint` and `idempotentHint` to false, because a repeat without the cache spends again. Residual risk: with no limits set, nothing is refused before spending. A loop that stays under both limits still spends. Every token on one server shares one budget, so one caller can spend another's share. The reservation is held per process, so two processes can both pass the budget check; when a per-call ceiling is set, the budget can be passed by at most the number of running processes times that ceiling, and with no ceiling it is the process count times the largest single reservation, which is 900 credits for a 100-query maps or lens batch.

### Unauthorized HTTP clients

Control: the server refuses a non-loopback bind without at least one bearer token, and `--require-token`, `OWNSERP_REQUIRE_TOKEN`, or `require_token` refuses a loopback bind without one too. Every token is a named `name:token` entry; a token shorter than 32 characters, a token with a character outside printable ASCII, a repeated name, or one token under two names is refused at start. A bearer token file must be a regular file, not a link, owned by the running user, not readable or writable by the group or other users, and at most 64 KiB; on Windows these checks do not run and a warning says so. Tokens are compared through their SHA-256 digests in constant time. The Host header is checked against the allowlist on every protected route, a request that carries an Origin header is refused, and the server logs a warning at startup whenever HTTP runs without a token. Residual risk: a loopback bind reached through a tunnel or a proxy is reachable by anyone that tunnel admits, and the loopback check cannot see the tunnel. An operator who exposes the port through a proxy without TLS sends tokens in clear text. The tunnel's access control, the proxy, and the TLS are deployment duties, and the docs say so.

### Token guessing and lockout

Control: 5 requests that send a wrong token within 60 seconds lock that client address for 30 seconds, answered with `ownserp.auth_rate_limited` and `Retry-After`. IPv6 clients are counted per /64, so one host cannot rotate through its own prefix. The table of failing addresses holds at most 1024 entries and drops the oldest. A request with a correct token is checked before the lock and still admitted, so an attacker who shares an address with a real caller cannot lock that caller out. Residual risk: with a 32-character random token, guessing at 5 tries per 90 seconds per address is not practical, but many addresses guess in parallel, so token length is the real control. A request that sends no Authorization header is refused without counting toward the lock.

### Open routes and the Host check

Control: `/healthz`, `/startupz`, and `/readyz` need no token and skip the Host and Origin checks, so a load balancer can probe them. `/healthz` and `/startupz` answer `ok`. `/readyz` answers `ready`, or 503 with a minimal problem body that carries only the code `ownserp.auth_missing`, `ownserp.ledger_fault`, or `ownserp.shutting_down`; the detail goes to the log, at most once a minute, and to `/metrics`. Residual risk: an unauthenticated caller learns that the server runs and which of those three states it is in.

### Trusted proxies

Control: `X-Forwarded-For` is read only when the TCP peer is in `OWNSERP_TRUSTED_PROXIES`, and the client address is the last hop in the header that is not itself trusted. A malformed hop falls back to the peer address. The lockout and the logs use that address. An entry that is not an IP address or CIDR range is refused at start. Residual risk: a list that trusts a range real clients can use lets them write their own `X-Forwarded-For` and dodge the lockout.

### Request flooding

Control: at most 256 open connections, and at most 16 per client address, counted per /64 for IPv6; loopback peers and trusted proxies are exempt from the per-address cap. At most 128 requests in flight, the open probes and `/metrics` not counted, and with more than one token each caller holds at most 112 of them. A connection has 10 seconds to send its request header, leading blank lines included, the body has 30 seconds to arrive, and a client that stops reading the response for 30 seconds is dropped. On a keep-alive connection the header clock starts again when an answer is flushed, so a silent connection closes 10 seconds after its last answer. A request body is capped at 1 MiB, an upstream body at 4 MiB, and each upstream attempt at `request_timeout_secs`. A refused connection gets a 503 `ownserp.busy` answer from a pool of 256 writers, and a refusal beyond that is closed and counted as unanswered. Refusals are logged at most once every 10 seconds and counted in `/metrics`. Residual risk: behind a proxy the per-address cap sees only the proxy, which is exempt, so one client can hold every connection; the proxy must enforce its own per-client limits. A peer that can reach the port can still hold 16 connections per address for 10 seconds each.

### REST API

Control: the routes under `/v1` sit behind the same token, Host check, Origin refusal, in-flight gate, and body limit as MCP. A tool body must be a JSON object, an unknown argument name is refused, a disabled tool answers 403, and a wrong method answers 405 with `Allow`. Failures answer RFC 9457 problem details built from the same error object as MCP. `/v1/openapi.json` describes the routes and needs a token. Residual risk: none beyond the MCP surface.

### Metrics exposure

Control: `/metrics` needs a token. Residual risk: any valid token reads every caller's request, refusal, and tool call counts, the readiness detail, and the ledger totals, so callers on one server can see each other's activity. Give separate servers to callers that must not see each other.

### Audit log

Control: every tool call writes one line to standard error with target `ownserp::audit`: the surface, the caller's token name, the tool, the outcome code, the duration, the argument names, the request id, and the trace and span ids from `traceparent`. Argument values are never logged. Caller labels and request ids are stripped of control characters and capped at 128 characters, argument names longer than 40 characters or outside `a-z`, `A-Z`, `0-9`, and `_` are left out, and at most 32 names are kept. Residual risk: the log goes wherever the operator sends standard error, and the server does not protect it. A caller chooses its own request id and trace id, so those fields are not proof of identity; the token name is.

### Ledger tampering or loss

Control: each row hashes its predecessor, the chain is checked at every start and by `ownserp audit verify`, the file is append-only, and the file is locked exclusively for each read-and-append and shared for each read of the totals, so two writers cannot fork the chain and no writer chains onto a partial row. Rows still queued in memory are written at shutdown, over stdio and HTTP, and that final flush keeps the lock for the whole write. On Unix the directory is owner-only (0700) and the file is owner-only (0600), and a ledger directory that its group or other users can write is refused at start. The arguments key `args.key` must be a regular file owned by the user that runs ownserp, compared with the effective user id, and the group and other users must not be able to read or write it. A single line is capped at 1 MiB so a damaged file cannot exhaust memory. A killed write leaves at most one partial final line, which the next process to take the exclusive lock trims. A failed sync is undone before the rows are retried, so no row is written twice. An unhealthy ledger is retried at most every 2 seconds, paid calls pause meanwhile, and `/readyz` answers `ownserp.ledger_fault`. Residual risk: the chain hash is not keyed, so it is advisory against a local writer: anyone who can write the ledger directory can truncate the file at a row boundary or rewrite the whole chain with fresh hashes, and `audit verify` passes. The chain catches accidental damage and partial edits, not a deliberate local rewrite.

### Files the commands write

Control: `ownserp skill install` writes `SKILL.md` owner-only through a temporary file and a rename, refuses a path that is a link or not a regular file, and replaces a file with other content only with `--force`. `ownserp sbom --output` writes the same way with mode 0644 and replaces an existing file only with `--force`. `ownserp audit rotate` renames the ledger beside itself, and `ownserp audit remove` deletes only `calls.jsonl`, `calls-*.jsonl` archives, `args.key`, and `args.key.*` temporaries in the ledger directory, and only with `--yes`. Without `--yes` it lists the files and exits 2. Residual risk: `--dir` and `--output` write wherever the operator points them.

### Oversized or malformed upstream data

Control: the declared content length is rejected before reading, the body is streamed and aborted once it passes 4 MiB, a success body that will not parse is an error rather than an empty result, and results are trimmed by the byte budget on every tool, including scrape and batch. Residual risk: a hostile upstream shape can still parse into unexpected fields, which are dropped rather than forwarded.

### SSRF

The server never fetches a URL from a result. `scrape` and `lens` send the URL to Serper, so a URL naming an internal host cannot reach the local network from this process. Control: the URL must be `http` or `https` with a host, which is a data quality check rather than a network control. `resolve` accepts only `https://www.google.com/goto?...` and `https://google.com/goto?...` links, so it cannot be used to fetch an arbitrary URL through Serper. Residual risk: none known for this process.

### Response headers

Control: every response carries `x-content-type-options: nosniff`, `cache-control: no-store`, `x-frame-options: DENY`, and `referrer-policy: no-referrer`, so a browser cannot reinterpret the JSON or frame it and a proxy cannot cache search results. Residual risk: none known.

### Invisible characters and spoofed text

Control: the sanitizer drops zero-width, bidi, variation-selector, tag-block, and control characters, and collapses whitespace. Every capped string is marked. Residual risk: homoglyph substitution is not addressed; a Cyrillic letter that looks Latin still reads as Latin to a model.

### TLS trust

Control: the client verifies Serper and the release lookup against the Mozilla root set bundled into the binary, and adds the platform roots when they load. A host with no CA bundle, a keychain-less macOS shell, and a static musl build all verify the same chains, so a missing system store cannot turn into a failed or downgraded handshake. The platform store is an addition, never the only source, so an operator with a private CA gets it only when that store loads. Residual risk: a host that must trust a private CA inside a container without ca-certificates needs that CA installed in the image.

### Supply chain

Control: committed lockfile, `--locked` on every gate, `cargo audit` with three reasoned suppressions, `deny.toml` with a license allowlist and banned crates, no unsafe code, and no build scripts in this workspace. `ownserp sbom` writes a CycloneDX bill of materials from the lockfile of the matching source. It lists the crates reachable through normal and build dependencies, and leaves out dev-dependencies such as `wiremock`. The local release package lists it in `sha256.sum`. Residual risk: the suppressed `zvariant`, `zbus_names`, and `zvariant_derive` notices, all reached only through the Secret Service keychain store and all unmaintained rather than vulnerable. The fix is zbus 6, into which zvariant was merged, but zbus-secret-service-keyring-store 1.0.1 still requires zbus 5, so the three notices stay until that store supports zbus 6. Recheck by 2027-01-31, the date in deny.toml.

Release decisions that leave residual risk on purpose: the release workflow's signing step is optional, so a release without the `MINISIGN_KEY` secret ships unsigned checksums with a warning; the npm package is published from a maintainer machine and is not in the signed checksum list; and the release workflow has no SBOM step, so the SBOM comes from `tools/release.sh --package` on the release machine.

### Error leakage

Control: errors carry a stable code, a short message, and a remedy. An upstream message is sanitized of invisible characters and capped at 300 characters before it reaches the model, so a hostile upstream cannot smuggle hidden text through an error. A network failure also returns up to three sanitized causes, each capped and stripped of URL queries, so the caller can tell a DNS, TLS, or connection failure apart. Internal failures outside the network path log the cause chain and return only the code and the context line.

## Residual risks

- No spending cap is set by default, and every token on one server shares one budget.
- The ledger chain is not keyed, so a local writer can rewrite it without detection.
- Any valid token can read every caller's counts in `/metrics`.
- Behind a proxy, per-client connection limits are the proxy's job.
- A trusted proxy range that is too wide lets clients spoof their address.
- The open probes reveal that the server runs and its readiness code.
- Token file permission and owner checks do not run on Windows.
- Release checksums may ship unsigned, and the npm package is outside the signed list.
- Homoglyphs and plain-text persuasion in results reach the model.

## Out of scope

- The security of Serper's service and of the client's model runtime.
- Multi-tenant isolation. This server holds one key and one ledger per process, and every token shares them.
- Protecting the operator from their own shell history or their own client config.

## Review triggers

Revisit this document when any of these changes: a new tool is added, the key resolution order changes, the HTTP surface gains a route or a client identity, the token format or lockout changes, the ledger format changes, the cache moves to disk, or a suppressed advisory reaches its recheck date.
