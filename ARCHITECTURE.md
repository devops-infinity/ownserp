# Architecture

OwnSERP serves the Serper.dev search API as MCP tools, as REST routes, and as commands. Every paid call is written to a local ledger, the file that records each call and its credits. This page maps the code and states the rules that decide where a change goes. `README.md` describes the product, and `CLAUDE.md` holds the same rules in short form for an AI assistant.

## Codemap

The workspace has two crates. `crates/ownserp-core` is the library, and all behavior lives there. `crates/ownserp` is the binary: it parses the command line, calls the library, and prints the answer. A command that needs behavior the library lacks adds it to the library first.

The library, under `crates/ownserp-core/src/`:

- `tools/` holds the tool registry in `specs.rs`, one argument struct per tool kind in `args.rs`, the query builder and its checks in `query.rs`, the runner for one call in `call/`, the research planner in `research/`, and the typed `nextCalls` a failed call carries in `recovery.rs`.
- `client.rs` is the Serper HTTP client, `outbound.rs` sends every outgoing request directly or through the machine's proxy, `live_key.rs` reads the API key again from the OS keychain when it is missing or refused, `cost.rs` holds the price of each endpoint, `holds.rs` works out the most a call can cost, and `cache.rs` is the in-memory response cache.
- `projection/` shapes a Serper answer into the `minimal`, `standard`, or `full` result, and `form.rs` in it says when an answer has a form that this version does not know. `page/` reads a scraped page, and `blocked.rs` in it tells a bot check or a login page from a real one. `text.rs` sanitizes every string. `response.rs` holds the result types.
- `passage_model/` runs the local model that ranks passages for `research`. The section "The background download" below says how it gets installed.
- `ledger/` writes the hash-chained `calls.jsonl` and shares the credits of running calls across processes; `heal.rs` in it moves a damaged file aside and carries its credits into a new chain, and `convert.rs` is the only reader of the rows of the first releases. `hash_key.rs` holds the key that turns call arguments into an HMAC.
- `server/` holds the MCP handler every transport shares (`mod.rs`), its instructions and icon (`instructions.rs`), the caller and trace of each call (`identity.rs`), shutdown signals (`signals.rs`), stdio (`stdio.rs`), Streamable HTTP with its auth, limits, waiting line (`request_queue.rs`), health routes, readiness, and `/metrics` (`http/`), the REST routes (`rest.rs`) with their problem bodies (`rest_problem.rs`), content negotiation (`rest_negotiation.rs`), and argument reading (`rest_arguments.rs`), the OpenAPI document (`openapi.rs`), MCP tasks (`tasks.rs`), and run-once keys shared through the ledger folder (`run_once.rs`, with its files in `run_once_files.rs`).
- `token_store/` keeps managed bearer tokens as hashes. `caller_policy.rs` applies the tool list of each caller in `callers.json` and holds its reference numbers, and `numbers.rs` compares every reference number with what the ledger counts and writes the one note. `audit.rs` writes the audit line for each call, and `trace.rs` reads the W3C `traceparent`.
- `config/` resolves every setting from flags, environment variables, the profile file, the OS keychain, and defaults. `upkeep/` in it brings the profile of an earlier release up to date before anything reads it: `table.rs` holds every removed key and every old default, `edit.rs` changes only the lines that the table names, and `mod.rs` replaces the file in one step and remembers which version looked at it.
- `error.rs` holds the one `Error` type, and `redact.rs` cuts paths and URL queries out of the text a client sees.
- `work_states/` keeps the problems of ownserp itself and the paid calls that run now in the `work-states` folder of the ledger folder. `kinds.rs` lists every problem with its level, effect, and remedy, `hearing.rs` decides who still has to hear of one, `paid_call.rs` marks a paid call as running from its first paid request, and `panics.rs` keeps a crash. `tools/call/conditions.rs` feeds the list after each call, and `server/problem_news.rs` puts it into answers, `instructions`, and log messages.
- `server/start_fault.rs` keeps a stdio server open whose settings cannot be used, `server/broken_start.rs` answers in place of one that could not build its parts, `server/delivery.rs` notices a client that left a keyed call, and `server/program_file.rs` notices a newer build.
- `server/live_serving.rs` holds the settings and the tool list that a call uses, and reads the profile and `callers.json` again every second. `static_tokens.rs` reads the bearer token file again.
- `file_safety.rs` creates private folders and opens files without following links, `file_stamp.rs` tells when a watched file changed, and `sync.rs` holds the lock helper that survives a poisoned lock.
- `skill.rs` embeds the agent skill, `prompts.rs` holds the MCP prompts, `client_setup/` writes client config files, `eval.rs` scores search cases, and `update.rs` checks GitHub for a release.

The binary, under `crates/ownserp/src/`:

- `main.rs` is the entry point, and `cli.rs` defines the command tree.
- `tool.rs` builds one command per tool from the registry, and `tool_flags.rs` turns each input schema into its flags.
- `help_text.rs` holds the help lines that several commands share, and `guide.rs` holds the examples, the command groups, the line and price of each tool, and the exit codes that the help and the manual page show.
- `ui/` draws every page: its shapes, its wrapping, the color choice, and the help layout. It knows nothing about OwnSERP. `results.rs` draws the result of each tool with it.
- `serve.rs` starts the stdio or HTTP server.
- `doctor.rs`, `config.rs`, `token.rs`, `audit.rs`, `skill.rs`, `passage_model.rs`, `mcp_config.rs`, `sbom.rs`, `eval.rs`, `update.rs`, and `man.rs` run the other commands.
- `skill_state.rs` reports the skill copies for `doctor`, `mcp_client.rs` holds the client model and builds each client's config entry, and `mcp_write.rs` merges an entry into a client's config file.
- `output.rs` turns errors and warnings into those shapes and holds the helpers that write to stdout and stderr. `hidden_input.rs` reads the API key from a terminal without showing it, and `build_info.rs` holds the version line that `build.rs` stamps.
- `exit.rs` maps each error code to an exit code.

## The path of an HTTP request

`build_app` and `protected_router` in `server/http/mod.rs` wrap the routes in layers. A request passes them in this order, and each one can answer in place of the next:

1. `security_headers` stamps the fixed headers on every answer.
2. `track_route` counts the route and the status for `/metrics`.
3. `assign_request_id` gives the request its `x-request-id`.
4. `problem_fallback` turns a plain error answer into a problem document.
5. The health routes answer here, with no token. Every other route goes on.
6. `reject_origin`, then `require_host`, refuse a public web page and an unknown public host name.
7. `require_bearer` checks the token and names the caller.
8. `gate_requests` takes one of the request slots, or waits for one in `request_queue.rs`, where callers take turns. `/metrics` takes no slot.
9. The body deadline of 30 seconds starts, so a request that waited still gets it whole.
10. `count_mcp_tool_calls` and `require_protocol_version` look at MCP requests only.
11. The route runs: `/metrics`, the REST router under `/v1`, or the MCP service for every other path.

So a request without a valid token never takes a slot, and an answer from any layer carries the request id and the security headers.

## The background download

The first `research` call that reads pages and finds no usable model starts the download and goes on with word match. `start` in `passage_model/install.rs` decides on the way: a failure in the last 10 minutes is told and not repeated, and `download.lock` in the model folder lets one process on the machine download. Only then does a task of its own build the client and read the files. A thread outside the async runtime writes and hashes each file, checks it against its pinned size and SHA-256, and puts it in place with a rename. A download may take any time, and one that stays silent for 60 seconds ends. The outcome stands in `last-failure`, and `download-started` stands from the start of a download to its end, so one that was cut off shows. `doctor`, `passage-model status`, and the work states read both. `ownserp serve` goes on with a cut off download, and replaces the files of an older pinned revision.

A command that ends before its download does starts `ownserp passage-model sync` in a process group of its own, so the model is there for the next one.

## Tests and scripts

Tests live in `crates/ownserp-core/tests/` and `crates/ownserp/tests/`. The local scripts live in `scripts/`: one launcher per verb, their steps in `scripts/devkit.toml`, their code in `scripts/tasks/`, and their Bats tests in `scripts/tests/`.

## The single registries

Each fact lives in one place, and every other surface reads it from there. Paths are under `crates/ownserp-core/src/` unless named in full.

- Tools: `SPECS` in `tools/specs.rs`. The MCP tool list, the REST routes, the OpenAPI document, and the commands all come from it.
- Settings: `KNOBS` in `config/mod.rs`.
- Error codes: the `code` module and `ERROR_CODES` in `error.rs`.
- REST status per error code: `STATUS_TABLE` in `server/rest.rs`.
- Exit code per error code: `crates/ownserp/src/exit.rs`.
- Note codes: `NOTE_CODES` in `response.rs`, with the level of each in `note_level`.
- Problem codes: `problem_kinds!` in `work_states/kinds.rs`, exported as `PROBLEM_CODES`.
- Prices: `cost.rs`.
- Skill text: `crates/ownserp-core/skill/SKILL.md`.

## Boundaries a change must respect

- A tool is defined once, in `SPECS`. A surface added by hand in a second place is a defect.
- Every failure is the one `Error` type, with a stable `ownserp.*` code and a remedy. Clients depend on those strings, so changing one breaks them.
- Text from Serper is untrusted data. It passes the sanitizers in `text.rs` before it reaches a client, and no code path treats it as an instruction.
- The API key comes from `SERPER_API_KEY` or the OS keychain, never from a flag. The client sends it only to `google.serper.dev`, `scrape.serper.dev`, `api.serper.dev`, or loopback.
- A paid call reserves its credits before it is sent and writes its ledger row after. The ledger stores an HMAC of the arguments, never the arguments.
- A setting is read only through `KNOBS`.
- No crate depends on `libc` directly. Unix calls go through `rustix`.
- The workspace lints in `Cargo.toml` forbid `unsafe` and deny `unwrap`, `expect`, `panic!`, slice indexing, and printing. Only the binary prints. Clippy runs with `-D warnings`, so a warning fails the gate.

## Cross-cutting rules

### Errors

`Error::to_json()` builds the one error body: `code`, `message`, `remedy`, `isRetryable`, `retryAfterSecs` when a wait is known, and `upstreamStatus` for a Serper error status. MCP returns it as `structuredContent` with `isError: true`. REST wraps it in an RFC 9457 problem body with the status from `STATUS_TABLE`. The command line prints it on stderr and exits with the code from `exit.rs`. Messages pass a path redactor, so a client sees a file name and not a full path.

### Configuration

A flag beats an environment variable, which beats the profile file, which beats the default. Only the values the process needs to start, reach Serper, or accept traffic have an environment variable. Every other setting comes from its profile key or its flag. `REMOVED_VARIABLES` in `config/resolve.rs` lists the removed variable names, so the startup warning can point at each replacement.

### Outgoing requests

`Outbound::send` in `outbound.rs` is the only way out. It sends a request on a direct connection, and on the machine's proxy only after an error that proves that no connection was made, because a request that reached Serper may be billed. One process-wide mark remembers for 10 minutes that no direct connection could be made.

### Reference numbers

The credit and call numbers of the profile and of `callers.json` refuse nothing. `passed_numbers.rs` in `tools/call/` compares them once a call is answered and adds one `number_passed` note. A new check that refuses a call for such a number does not belong in the code.

### Edited and damaged files

- A file the operator edits is read again when it changes. A broken edit keeps the last good version in force and never opens access. A new such file goes through `live_serving.rs` or `static_tokens.rs`.
- A damaged state file is moved aside under a dated name, and `work_states::note_moved_file` tells it. The token store, `callers.json`, and the profile are never moved, because access depends on them. A file of a newer build is never touched.
- A stored format has one reader. An older one is converted once, under the exclusive lock, when it is opened.
- A failure of work that nobody waits for goes into the work states, and writing one never fails a call.
- An answer that is partial, older than asked, cut, or an estimate says so in a note, and a note that takes something away has a level.

### Background work

Ledger writes and the reservation heartbeat run on their own threads. Each tool call runs in its own task, so a client that drops the connection cancels the call and its ledger row is still written. At shutdown the server waits up to 3 seconds for running calls, then flushes the ledger.

### Testing

`scripts/verify.sh` is the gate, and `CONTRIBUTING.md` lists what it runs. HTTP behavior is tested against `wiremock`. `proptest` feeds random input to the readers of untrusted data in `tests/fuzz_*.rs`. `tests/docs_match_code.rs` checks that the docs name every setting, error code, note code, problem code, and tool. `tests/skill.rs` checks that the skill names every tool, and that each tool, argument, and code it names exists.

### Releases

The maintainer orders every release, and `RELEASING.md` holds the steps. Pushing an annotated `v*` tag on a commit on `main` starts `.github/workflows/release.yml`, which builds every target and publishes the GitHub release with no approval step. `UPGRADING.md` holds the steps a breaking change needs.
