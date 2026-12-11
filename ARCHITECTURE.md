# Architecture

OwnSERP serves the Serper.dev search API as MCP tools, as REST routes, and as commands. Every paid call is checked against a budget and written to a local ledger. This page maps the code, states the boundaries a change must keep, and names the rules that decide where a piece of logic belongs.

`README.md` describes the product for a user. `CLAUDE.md` holds the shortest form of these rules for an AI assistant.

## Crates

The workspace holds two crates.

- `crates/ownserp-core` is the library. It owns the tool registry, argument checks, the Serper client, the cost table, result shaping, the response cache, the research run, the passage model, the ledger, the caller policy, the audit line, the client setup helpers, the search evaluation, and the stdio, HTTP, and REST servers.
- `crates/ownserp` is the binary. It owns the command tree, terminal output, exit codes, and the setup commands: `tools`, `eval`, `doctor`, `config`, `audit`, `token`, `update`, `skill`, `passage-model`, `sbom`, `mcp-config`, `completions`, and `man`.

The boundary is the central rule. Behavior lives in `ownserp-core`. The binary parses arguments, calls the library, and renders the answer. A command that needs behavior the library does not expose adds it to the library first.

## Codemap

### Entry points

- `crates/ownserp/src/main.rs` installs the panic hook, sets up logging, and dispatches the command tree.
- `crates/ownserp/src/cli.rs` defines every built-in command and its flags, and adds one subcommand per tool.
- `crates/ownserp/src/serve.rs` loads the settings and starts `serve_stdio` or `serve_http`.
- `crates/ownserp-core/src/lib.rs` lists the public API of the library. It exports only what the binary and the crate's integration tests use; every other item stays `pub(crate)` or private.

### Tools and the registry

- `tools/specs.rs` holds `SPECS`, the one list of the 19 tools: name, title, description, kind, an optional Serper endpoint, the output schema, and an example argument object that a test checks against the tool's own arguments. A longer timeout, such as the 90 seconds of `resolve`, comes from the endpoint, and `research` gets 4 times the configured timeout. `enabled_specs` drops `batch` unless `enable_batch` is on and every tool `allowed_tools` leaves out, and `free` marks the tools that cost nothing.
- `tools/args.rs` holds one argument struct per tool kind. Each uses camelCase names and refuses unknown fields. Each builds the body Serper receives and checks every bound. The query-shaping arguments compile into operators on `q` here, and `ScrapeArgs::window` turns `maxChars` and `offset` into the page window.
- `tools/mod.rs` builds the MCP `Tool` list from `SPECS`: input schema, output schema, title, and annotations.
- `tools/call/` runs one call: it checks the arguments, reads the cache, reserves the budget, calls Serper, resolves redirect links, shapes the result, adds its notes, and records the ledger row. Each ledger read and write runs on a blocking thread, off the async runtime. `tools/call/research.rs` runs a research plan: each search angle and page read goes through the same search and scrape paths, so each is reserved and recorded on its own, and a budget refusal or a short deadline stops the run with what it gathered.
- `tools/research/` plans and judges a research run: `routing.rs` picks the lead angle from the question words, `sources.rs` merges results by URL and picks the pages to read, at most 2 per host, `passages.rs` splits each read page into passages, keeps those that share words with the question, and ranks up to 16 of them with the passage model, or by the words they share when the model is missing or fails, and `verdict.rs` sets the verdict and the next calls.
- `passage_model/` holds the local passage model, `cross-encoder/ettin-reranker-32m-v1`, run through `rten`. `files.rs` pins each model file by URL, size, and SHA-256, reports its state, and downloads and verifies the files for `passage-model sync`. `mod.rs` loads the verified files once per process on a blocking thread, scores at most 2 calls at a time, and stops on a cancel or after its time budget. `tokens.rs` builds the paired question and passage tokens with `rten-text`, and `head.rs` reads the scoring layers from `safetensors` files and turns the network output into one score per passage. The server never downloads the model.
- `tools/progress.rs` carries a progress sink into a running call, so `batch` reports each finished query.
- `tools/recovery.rs` builds the typed `nextCalls` that a failed call carries, including the same call with `afterSecs` when the failure was not billed.
- `projection/` shapes each Serper answer into the `minimal`, `standard`, or `full` result, caps text, and sanitizes every string.
- `page/` reads a scraped page: `markdown.rs` tidies the Markdown, makes its links absolute without tracking parameters, and builds the outline; `linked_data.rs` flattens and simplifies the JSON-LD and ranks its entities for page facts; `meta.rs` turns the meta tags and that ranking into `metadata` and the title. `research` reads its page dates from the same facts.
- `response.rs` holds the result types, including the `cost` object, the research output, and the `notes` list. `NOTE_CODES` is the registry of note codes.
- `types.rs` holds the shared value types: `PackTier`, `TimeFilter`, `Preset`, `TextMode`, `MapViewport`, and `LocationQuery`.

### Serper client and cost

- `client.rs` is the HTTP client. It connects directly and ignores every proxy setting, attaches `X-API-KEY` only for the three Serper hosts and loopback, retries a failed connection, retries a 5xx answer only on a `GET`, scrubs the key from upstream text, and caps an answer at 4 MiB.
- `cost.rs` maps each endpoint to its host, path, and price, and turns credits into dollars by pack.
- `cache.rs` is the in-memory response cache. Identical calls in flight at the same time share one upstream call. The same type backs the scrape cache, which keeps each page read for 600 seconds so an `offset` read costs nothing.

### Ledger, audit, and the arguments key

- `ledger/` writes `calls.jsonl`: one JSON row per call, chained by SHA-256, under a file lock. It reserves credits against the session budget and shares each process's held credits through `calls.reservations.jsonl` under the same lock (`ledger/reservations.rs`). `BudgetView` is the one count that the reservation check, the `usage` tool, and `/metrics` share, and it names the cause of a refusal. `ledger/inner.rs` queues a row when a write fails, reads the chain again after a failed write, writes an expired claim of another process once as an `abandoned` row and lost rows as one `rows_lost` marker that carries their credits, and heals itself once a write works again. `ledger/chain.rs` reads the chain again from the start when the file was shortened, or rewritten past the part already read, in place, and leaves `abandoned` and marker rows out of the call count. `ledger/maintenance.rs` rotates, recording expired claims into the archived chain, verifies, inspects, and removes ledger files, inspects the reservation file, and clears it under the lock.
- `hash_key.rs` creates and checks `args.key` inside the ledger directory. On Unix it refuses a key that the user running ownserp does not own, read through `rustix`. The ledger stores an HMAC of the arguments under that key, never the arguments.
- `audit.rs` writes the `ownserp::audit` log line for every tool call: surface, caller, tool, outcome, duration, and argument names.
- `trace.rs` parses a W3C `traceparent`, taken from the request `_meta` or else the HTTP header, carries its trace id into the audit line, and builds the child `traceparent` with a new span id that a tool result echoes.
- `caller_policy.rs` reads `callers.json` beside the token store: each bearer token name's allowed tools and its calls per minute, calls per day, and credits per day. It checks every entry against the token names and the tool registry, reloads a changed file at most once a second, and counts the windows in memory per process.
- `token_store/` owns the managed bearer tokens. `mod.rs` makes a token as `ownserp_<id>_<secret>` from `getrandom`, keeps only its SHA-256 hash, and checks a presented token by id and hash in constant time, comparing against a dummy for an unknown id. `file.rs` reads `tokens.json` through the same private-file checks as the bearer token file, refuses a folder others can write, and writes under a lock file through a synced temporary file and a rename. `live.rs` holds the copy the HTTP server uses and reloads it when the file's identity changes, at most once a second, keeping the last good copy when a reload fails.
- `utc.rs` formats and parses the RFC 3339 UTC times the token store and `ownserp sbom` write.

### Serving

- `server/mod.rs` holds `OwnserpHandler`, the MCP handler shared by every transport. At startup it builds the handler on a blocking thread, which opens the ledger, loads the arguments key, and loads the TLS roots, and at shutdown it writes the ledger rows still queued. It builds the server instructions and the server info from `SPECS`, lists tools, prompts, and the skill resource, filters the tool list by the caller policy, completes prompt arguments, gives each call its deadline, forwards progress notifications, echoes the `traceparent`, and runs each call in its own task, so a client that drops the connection cancels the call and its ledger row is still written. An unknown or disabled tool is refused before the call starts, and an unknown method answers `-32601`.
- `server/tasks.rs` runs `batch`, `scrape`, `resolve`, and `research` as MCP tasks for a client that declares the extension: a 1 hour keep time, a 2 second poll interval, caps on running and kept tasks per server and per caller, and tasks visible only to the caller that started them.
- `server/skills.rs` serves the skill through the MCP skills extension and the `skill://ownserp` directory read.
- `server/stdio.rs` serves MCP over standard input and output. It screens each input line first and answers a line that is not JSON, or one over 16 MiB, with `-32700`.
- `server/http/` serves Streamable HTTP: connection limits, the header timer, Host and Origin checks, bearer tokens from the live token store and the static sources, the `require_token` rule, and lockout keyed on the TCP peer address, the in-flight gate, the health routes, `/metrics`, security headers, and graceful shutdown.
- `server/rest.rs` serves `/v1/<tool>`, `/v1/tools`, `/v1/tools/{name}`, `/v1/capabilities`, `/v1/skill`, and `/v1/openapi.json`. It reads `GET` query parameters for `locations` and `resolve`, refuses a body that is not plain JSON with `415`, picks JSON or the text summary from `Accept`, and turns an error into an RFC 9457 problem body through `STATUS_TABLE`, with `Retry-After` on a retryable `429` or `503`.
- `server/openapi.rs` builds the OpenAPI 3.1.1 document from the tools a caller may call, with one example body per tool.
- `prompts.rs` holds the three MCP prompts, `find_sources`, `local_business_lookup`, and `check_budget`, and completes the `family` argument of `find_sources`.
- `skill.rs` embeds `skill/SKILL.md` and serves it as the resource `skill://ownserp/SKILL.md`.

### Configuration and errors

- `config/` resolves every setting from flags, environment variables, the profile file, the OS keychain, and defaults. `KNOBS` in `config/mod.rs` is the list of settings, and `Settings::describe()` reports each value and its source with secrets masked. `config/resolve.rs` reads each setting's environment variable name from its knob, refuses through `config/dirs.rs` an `OWNSERP_*`, `SERPER_API_KEY`, `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `APPDATA`, or `LOCALAPPDATA` value that is not UTF-8, and holds `REMOVED_VARIABLES`, the old variable names that the startup warning names with their new ones, or as removed when they have none. `config/profile.rs` reads the profile, refuses a removed key by name, and, on Unix, refuses one that the group or other users can write or that another user owns. `config/network.rs` reads the host of a bind and decides whether it is loopback, and `Settings::reach_beyond_this_machine` decides when a loopback server still needs a token and a budget. A keychain read runs on its own thread with a 5 second deadline, and a read that misses it is abandoned so later reads fail at once.
- `fs_read.rs` reads a file up to a size cap, for the profile, the bearer token file, the token store, and the reservation file.
- `error.rs` holds the one `Error` type: its `ownserp.*` code, its remedy, whether it is retryable, and its JSON body. `ERROR_CODES` lists every code, and the tests of `STATUS_TABLE` and `exit.rs` check that each one has a REST status and an exit code.
- `update.rs` asks GitHub for the latest release over a direct connection and names the upgrade command for this install.
- `client_setup/` knows the client folders and config files: the skills folder of each client, the skill copy and the build record beside it, the `skill-auto-install` switch file, and the JSON and TOML merges behind `mcp-config --write`.
- `eval.rs` loads a golden file of search cases, plans their credits, runs each case through the handler, and scores hit rate, recall, reciprocal rank, freshness, and latency.

### The binary

- `tool.rs` builds one command per tool from the registry, merges `--args` with the flags, which win, prints the result or the error body, prints a refused command line as a JSON error body, and flushes the ledger before it returns, or for up to 2 seconds after a second stop signal. It also prints `ownserp tools`.
- `eval.rs` runs `ownserp eval` and maps a missed threshold to exit 1.
- `doctor.rs` prints every setting, lists every problem `serve` would raise, checks the ledger, the reservation file, `args.key`, the token store, and the caller policy, shows the skill switch and copies and the passage model state, and probes the Serper API.
- `config.rs` stores, shows, and removes the API key in the OS keychain.
- `audit.rs` runs `audit verify`, `audit rotate`, `audit remove`, and `audit clear-reservations`.
- `token.rs` runs `token create`, `token list`, `token revoke`, and `token remove` against the token store, and prints a new token once.
- `skill.rs` prints the skill, installs it into a client's skills folder, sets the auto install switch, and runs the install that `serve` starts with.
- `passage_model.rs` runs `passage-model sync`, with `--dry-run`, and `passage-model status`, and renders the passage model row of `doctor`.
- `sbom.rs` writes a CycloneDX bill of materials from `Cargo.lock`.
- `mcp_config.rs` prints the client entry for eight MCP clients, or merges it into the config file of four of them.
- `update.rs` prints the answer of the update check.
- `output.rs` prints lines and JSON, and treats a closed pipe as success.
- `exit.rs` maps each error code to an exit code through one table, and its test checks every code in `ERROR_CODES`. A refused setup command, such as `config set-api-key` with a terminal on standard input, exits with the usage code 2.
- `atomic_file.rs` writes a file through a temporary file and a rename.

## Boundaries a change must respect

- A tool is defined once, in `SPECS`. The MCP list, the REST route, the OpenAPI document, and the command are all derived from it. A surface added by hand in a second place is a defect.
- Every failure is the one `Error` type with a stable `ownserp.*` code and a remedy. A client depends on those strings, so a change to one is breaking.
- Result text is untrusted data. It passes the sanitizers in `text.rs` before it reaches a client, and no code path treats it as an instruction.
- The API key comes from `SERPER_API_KEY` or the OS keychain, never from a flag. The client sends it only to `google.serper.dev`, `scrape.serper.dev`, `api.serper.dev`, or loopback.
- A paid call reserves its credits before it is sent and writes its ledger row after. The ledger keeps the HMAC of the arguments, never the arguments.
- A setting has one source of truth in `KNOBS`. A value read anywhere else is a defect.
- No crate in the workspace depends on `libc` directly. Unix calls such as the effective user id and the no-follow open flag go through `rustix`.
- The workspace lints forbid `unsafe`; deny `unreachable_pub`, `unused_must_use`, `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `todo`, `unimplemented`, `dbg_macro`, `print_stdout`, `print_stderr`, `cognitive_complexity`, and `self_named_module_files`; and warn on `missing_debug_implementations` and `missing_docs`. The gate runs Clippy with `-D warnings`, so each warning fails it. Only the binary crate prints.

## Cross-cutting concerns

### Errors

`Error::to_json()` gives the body every surface shares: `code`, `message`, `remedy`, `isRetryable`, `retryAfterSecs` when a wait is known, and `upstreamStatus` for a Serper error status. A failed tool call adds `nextCalls` when a next step is known. MCP returns that body as `structuredContent` with `isError: true`. REST wraps it in an RFC 9457 problem body with the status from `STATUS_TABLE`. The command line prints it on standard error and exits with the code from `exit.rs`. Messages pass a path redactor, so a client sees a file name and not a full path, and ledger and key errors are built with the file name alone.

### Background work

Each piece of work that runs outside a request, with what starts it and what stops it:

- `ownserp-ledger-flush`, a thread, writes queued ledger rows. A pending row starts it, and it ends when the queue is empty or the ledger is dropped. `flush_ledger` waits for it at shutdown.
- `ownserp-ledger-heartbeat`, a thread, renews this process's reservation claim every 60 seconds while it holds credits, and ends when it holds none.
- Detached tool calls run on the handler's `TaskTracker`. A call keeps running after its client leaves only when it carries a `runOnceKey` or runs as an MCP task. At shutdown the server cancels them, waits up to 3 seconds for their ledger rows, and then flushes the ledger.
- MCP tasks live in `server/tasks.rs`. Each is kept at least 1 hour after it ends, and a full store refuses new tasks with `ownserp.busy` and a real wait.
- The progress forwarder of a call ends with the call, and is stopped once the cancel grace period passes.
- The caller policy reload, under `serve --http` with a `callers.json`, checks the file once a second and stops when the server drops the policy.
- The stdio session runs three pumps: the input screener, the output forwarder, and the line writer. They end when the session ends, or after the cancel grace period.
- At start, `serve` removes passage model downloads that an interrupted sync left more than an hour ago, and writes the skill into each client folder unless `ownserp skill auto-install off` is set.

### Configuration

`config/` resolves one value per setting. A flag wins over an environment variable, which wins over the profile, which wins over the default. Only the values the process needs to start, reach Serper, or accept traffic have an environment variable; every other setting comes from its profile key or its flag, and `REMOVED_VARIABLES` in `config/resolve.rs` names each variable that is no longer read so a warning can point at its replacement. `serve`, `config show`, and the tool commands refuse a bad value with `ownserp.config_error`. `doctor` loads the settings in tolerant mode: it lists each problem and shows the default with the source `default, after a problem`.

### Testing

- `tools/verify.sh` is the gate. It runs formatting, Clippy at `-D warnings`, the tests once under an 80 percent line coverage floor, the MSRV build, a `cargo semver-checks` comparison of `ownserp-core` with its last crates.io release, the doc tests, rustdoc at `-D warnings`, the shell checks, the Bats tests, `ruff` and `ruff format` on the Python helpers, `cargo audit`, `cargo deny`, `cargo machete`, and two Gitleaks scans.
- HTTP behavior is tested against `wiremock`. The contract test keeps an `insta` snapshot. `proptest` covers the ledger chain and the text sanitizer.
- `tests/docs_match_code.rs` checks that the settings, error codes, note codes, and tool names in the docs match the code.
- `tests/skill.rs` checks that the skill names every tool and only codes the server returns.

### Releases

A release is a tag on `main`. Pushing a `v*` tag starts `.github/workflows/release.yml`, which checks that the tag is an annotated tag on a commit on `main`, builds every target, and publishes from the `release` environment after a reviewer approves. `RELEASING.md` holds the steps. `UPGRADING.md` holds the steps a breaking change needs.

## Where to read next

- `README.md`: the product, the install channels, and the quick start.
- `docs/configuration.md`: every setting, its default, and its bounds.
- `docs/tools.md`: the tool catalog, the prices, and the result shape.
- `docs/operations.md`: the routes, the limits, the ledger, and deployment.
- `docs/troubleshooting.md`: every error code and the step that clears it.
