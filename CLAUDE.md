# OwnSERP agent instructions

This page is for an AI assistant that works in this repository. `README.md` describes the product for a user. `SECURITY.md` holds the vulnerability policy. This page covers the code, the rules a change must keep, and the gate it must pass. `AGENTS.md` holds the same text for other agents.

## Precedence

The global Claude Code Constitution at `~/.claude/skills/constitution/constitution.md` outranks this file. Its Codex mirror is `~/.agents/skills/constitution/constitution.md`.

A project constitution can live at `.specify/memory/constitution.md` or at a root `constitution.md`. Neither exists in this repository. If one is added, it outranks this file on project matters.

## Commands

```sh
scripts/verify.sh
```

That script is the gate. A change is ready only when it passes. The cheap checks run first, so a mistake fails in seconds:

- a bash syntax check of `scripts/*.sh`, `scripts/tasks/*.sh`, `scripts/tests/helpers.bash`, and the two git hooks
- `shellcheck -x` over the same files
- the Bats tests in `scripts/tests/*.bats`, four files at a time (skipped when `bats` is missing)
- `shfmt -d` over the shell files, and `shfmt -ln bats -d` over the Bats files
- `ruff check scripts` and `ruff format --check scripts` (both skipped when `ruff` is missing)
- `cargo fmt --all -- --check`
- the version stamps in the manifests
- `python3 scripts/tasks/check-suppressions.py`, which checks the recheck dates in `deny.toml` against `.cargo/audit.toml`
- `cargo machete`
- two Gitleaks scans with `--redact --verbose`: the tree, with `.gitleaks-tree.toml`, which skips `target/` and `dist/`, and the commit history, with `.gitleaks.toml`, which skips neither, as the pre-commit hook does
- `cargo audit --deny warnings` and `cargo deny check`

Then the cargo steps run:

```sh
cargo clippy --workspace --all-targets --all-features --locked --color=never -- -D warnings
CARGO_BUILD_BUILD_DIR=target/llvm-cov-build cargo llvm-cov clean --workspace
CARGO_BUILD_BUILD_DIR=target/llvm-cov-build cargo llvm-cov nextest --workspace --all-features --locked --fail-under-lines 80 --summary-only
PATH="<1.94 toolchain folder>:$PATH" cargo check --workspace --all-targets --all-features --locked --color=never
cargo semver-checks check-release --package ownserp-core --color never --baseline-version <crates.io release>
cargo test --workspace --all-features --locked --doc
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked
```

The tests run once, under the coverage floor, in their own build folder. Every step gets an empty stdin and prints how long it took, and the gate sets `CARGO_INCREMENTAL=0` and umask 022.

The gate, `scripts/install.sh`, and `scripts/release.sh tag` clean `target/` by themselves through `scripts/tasks/clean-build-data.py`, a shared task of the dev kit: raw coverage files go at once, also after a failed or stopped run; files of versions older than the newest release tag go, and those of the newest version stay; a build that a newer one replaced goes 2 days after its last use, any other after 7 days, and then the oldest ones go until `target/` is under 60 GB. `--build-limit-gb` changes that limit, and `off` makes the gate leave the builds alone. They say in one line what went, and leave the builds alone while cargo works in this project.

A slow step goes through `scripts/tasks/gate_cache.py`, which runs only what has not passed on the same inputs in the last 24 hours. Each step has its own inputs, so a change reruns only what reads it: the shell tests are kept per Bats file (the smoke file also reads the sources of `ownserp-core`), clippy, the MSRV build, and the docs per crate, and the tests and the doc tests as one step each. The passes live in `.git/gate-cache`. `scripts/verify.sh -- --fresh`, or `GATE_FRESH=1`, runs every step again: do that before a release. When a step fails, fix it and run the gate again; what passed is kept. A run with no skipped check, a clean tree, and no change during the run records `<tree> <epoch> strict|plain` in `.git/ownserp-gate-passed`. `scripts/rehearse.sh` and `scripts/release.sh tag` need a strict pass for the same tree, and the pre-push hook reuses a strict or plain one. The dev kit records its own pass beside it in `.git/devkit/verify-passed.json`.

The gate puts the toolchain pinned in `rust-toolchain.toml`, as installed through rustup, first on `PATH`. It runs the MSRV build with that version's own toolchain folder first on `PATH`. When the pinned toolchain is not installed through rustup, it warns and uses the `cargo` on `PATH`.

When `cargo-nextest` is missing, the coverage run uses `cargo test`. When `cargo-llvm-cov` is missing, the 80 percent coverage floor is skipped and the tests run alone through `cargo nextest run --workspace --all-features --locked --no-tests=warn --color=never`, or `cargo test --workspace --all-features --locked --color=never` without nextest. When Rust 1.94 is not installed through rustup, the MSRV check is skipped. The semver step compares `ownserp-core` with its latest crates.io release, or with the latest `v*` tag when the crate is not on crates.io. While the manifest version equals that release, it adds `--release-type major` and says so, because the unreleased work may break the API on purpose; once `scripts/release.sh prepare` sets the next version, the override drops and an unplanned break fails. It is skipped when `cargo-semver-checks` is missing, when crates.io cannot be reached, when there is neither a crates.io release nor a `v*` tag, or when the tool fails with `failed to update dependencies`. That last one is a dependency resolution failure in the tool's scratch project, not an API break. A skip is listed in a warning. `scripts/verify.sh --strict` turns every skip into a failure. A failing step prints its last 40 lines and keeps the full output in `target/verify-failed.log`.

The gate needs bash 4.4 or later, `cargo`, `jq` 1.6 or later, `python3` 3.11 or later, `shellcheck`, `shfmt`, `cargo-audit`, `cargo-deny`, `cargo-machete`, and `gitleaks` 8.19.0 or later. An installed `cargo-nextest` below 0.9.150 stops it. `rust-toolchain.toml` lists `llvm-tools`, so coverage never asks for it.

Other commands:

```sh
scripts/setup.sh
scripts/doctor.sh
scripts/install.sh
scripts/setup.sh machine
scripts/install.sh reinstall
scripts/smoke.sh -- http://127.0.0.1:8777
cargo nextest run -p ownserp-core --all-features --locked <test-name>
cargo run -p ownserp -- serve
```

- The dev kit runs every script: `scripts/devkit.toml` names the steps of each verb, `scripts/tasks/` holds their code, and `scripts/README.md` lists them. Words for a task stand after `--`. A step that publishes runs only from a plan: `--dry-run` prints an id, and `--approve ID` runs that plan once.
- `scripts/setup.sh` points git at `.githooks`. The pre-commit hook scans the staged content with Gitleaks. The pre-push hook refuses a dirty tree, reuses a gate pass recorded for the same tree in the last 24 hours, and otherwise prunes stale build data and runs `scripts/verify.sh`. `scripts/setup.sh hooks -- --remove` undoes it. `scripts/setup.sh registries` checks the registry logins a release needs, and `scripts/doctor.sh` checks the tools.
- `scripts/install.sh` detects the machine and says in one line what it found and what it will do. Without Rust, a C compiler, `cargo-auditable`, or `jq` it installs the released file for the machine, after the check of its signature and checksum. Otherwise it builds the `dist` profile with `cargo auditable` through `scripts/tasks/reinstall.sh --dist`, installs the binary into `~/.local/bin`, removes a Homebrew `ownserp` formula, installs the agent skill into every client folder unless `ownserp skill auto-install off` is set, runs `scripts/tasks/set-up-machine.sh`, names each server that still runs the old program, and runs the installed `ownserp doctor`. It never stops a server. macOS and Linux only; on Windows it names the npm command. `scripts/tasks/install-lib.sh` and `scripts/tasks/fetch-release.py` are shared tasks of the dev kit, so change them there. `--dir <path>`, `--gate`, `--keep-brew`, `--skip-setup`, `--check` or `--dry-run`, `--prune-only`, `--stale-days <n>`, `--build-limit-gb <n|off>`, `-h`, and `-V` after `--` change that. It runs the gate only with `--gate`. It is also how another machine gets a branch before a release: clone, switch to the branch, and run it.
- `scripts/setup.sh machine` downloads the passage model, writes the shell completions and the manual page, and adds the `ownserp` MCP entry to Claude Code, Codex, and Command Code where it is missing. Every step is safe to run again. `--binary <path>` and `--check` after `--` change it.
- `scripts/install.sh reinstall` checks the install folder, runs the gate, builds the release profile, and installs the binary into `~/.local/bin` once it answers `--version` within 30 seconds. `--skip-gate`, `--debug`, `--dist`, `--dir <path>`, `--doctor`, `--full-clean`, `--keep-build`, `--stale-days <n>`, `--build-limit-gb <n|off>`, `--prune-only`, and `--dry-run` change that. Every run cleans `target/` unless `--keep-build` is given; `--full-clean` empties it and wins over `--keep-build`. `--prune-only` only cleans, and needs neither cargo nor jq.
- `scripts/smoke.sh` probes a running server: the health routes, `/metrics`, the MCP handshake, `tools/list`, `/v1/tools`, `/v1/usage`, `/v1/openapi.json`, `/v1/capabilities`, `/v1/skill`, and a `POST /v1/status`. It starts no server.
- `cargo run -p ownserp -- serve` serves over stdio. `--http` serves Streamable HTTP on `127.0.0.1:8777`.

The default toolchain is pinned in `rust-toolchain.toml`. The MSRV is the `rust-version` in `Cargo.toml`, mirrored in `clippy.toml`. `rustfmt.toml` sets edition 2024 and a 100 column width.

## Architecture in five lines

1. `crates/ownserp-core` is the library. It owns the tools, the Serper client, the cost table, the ledger, the cache, and the stdio, HTTP, and REST servers.
2. `crates/ownserp` is the binary. It parses the command line, calls the library, and prints the answer.
3. Every tool comes from one registry, so MCP, REST, OpenAPI, and the command line list the same tools with the same arguments.
4. Every paid call holds its credits in the ledger, is sent to Serper, and is written as one row of a hash-chained ledger. No credit or call number the operator sets refuses, delays, or stops a call.
5. Every failure is the one `Error` type, with a stable `ownserp.*` code and a remedy.

`ARCHITECTURE.md` holds the full codemap.

## The single registries

Each fact lives in one place. Change it there, and the other surfaces follow.

- Tools: `SPECS` in `crates/ownserp-core/src/tools/specs.rs`. The arguments of each tool are the structs in `tools/args.rs`. The price of each call is in `cost.rs`.
- Settings: `KNOBS` in `crates/ownserp-core/src/config/mod.rs`. `Settings::describe()` reports each one with its value, its source, its environment variable, its profile key, and its flag.
- Settings of earlier releases: `TABLE` in `crates/ownserp-core/src/config/upkeep/table.rs`, with every removed key and every old default. The first start of a new version applies it to the profile once.
- Error codes: the `code` module in `crates/ownserp-core/src/error.rs`, listed in `code::ALL` and exported as `ERROR_CODES`. `Error::code()` maps each variant to one of them, and each `Error::Refused` names one.
- Note codes: `NOTE_CODES` in `crates/ownserp-core/src/response.rs`. `tests/docs_match_code.rs` fails until `docs/tools.md` names each one.
- Problem codes: `problem_kinds!` in `crates/ownserp-core/src/work_states/kinds.rs`, exported as `PROBLEM_CODES`, each with its level, effect, and remedy. `tests/docs_match_code.rs` fails until `docs/operations.md` names each one.
- REST status per code: `STATUS_TABLE` in `crates/ownserp-core/src/server/rest.rs`.
- Exit code per error code: `code_for` in `crates/ownserp/src/exit.rs`.
- Skill text: `crates/ownserp-core/skill/SKILL.md`. `skills/ownserp/SKILL.md` is a symbolic link to it. The binary embeds it, serves it as `skill://ownserp/SKILL.md`, through the MCP skills extension, and at `GET /v1/skill`, writes it with `ownserp skill install`, and writes it into each client folder under the home folder when `ownserp serve` starts, unless `ownserp skill auto-install off` is set.

## Do

- Run `scripts/verify.sh` before you propose a change, and report what it returned.
- Add a test for every behavior change. The coverage floor is 80 percent of lines.
- Keep every error code in the `ownserp.` namespace, and keep a published code stable. Changing one breaks clients.
- Name every tool argument in camelCase, such as `placeId` and `nextPageToken`. The argument structs use `deny_unknown_fields`, so a snake_case name is refused.
- Name every environment variable `OWNSERP_*`. `SERPER_API_KEY` is the only name that carries the vendor name. A tool name carries no vendor prefix either.
- Move to the new form and delete the old one. A removed variable, such as `OWNSERP_CACHE_TTL_SECS`, is only named in a warning, from `REMOVED_VARIABLES` in `crates/ownserp-core/src/config/resolve.rs`; nothing maps them.
- Mark a new public enum in `ownserp-core` `#[non_exhaustive]`, and give every public type a `Debug` impl. The workspace warns on `missing_debug_implementations`.
- When a command refuses its input, return `CommandExit::error(exit::USAGE, ...)` so it exits 2, not 1.
- Keep comments rare. Write one only when the reason cannot be seen in the code, and keep it to one line. The one exception is a public item of `ownserp-core`: the `missing_docs` lint requires a one-line doc comment on each.

## Don't

- Do not write `unsafe`. The workspace lints set `unsafe_code = "forbid"`.
- Do not add a direct `libc` dependency. Unix calls, such as the effective user id and the no-follow open flag, go through `rustix`.
- Do not use `unwrap`, `expect`, `panic!`, slice indexing, `todo!`, `unimplemented!`, `dbg!`, `print!`, or `eprint!` outside tests. Clippy denies all of them, and `unreachable_pub` and `unused_must_use` are denied too. Only the binary crate prints, and it writes to locked stdout and stderr handles through `crates/ownserp/src/ui/` and the helpers in `crates/ownserp/src/output.rs`, such as `show`, `print`, `show_raw`, `tell`, and `warn`. The library never prints.
- Do not change a version number in any file. `scripts/release.sh prepare` stamps the version when the maintainer orders a release.
- Do not add a workflow or any other hosted pipeline. `.github/workflows/release.yml` builds a release when a tag is pushed. Every check runs on the maintainer's machine through `scripts/verify.sh`.
- Do not commit, push, tag, or publish unless the maintainer orders it.
- Do not take a secret from a flag. The API key comes from `SERPER_API_KEY` or the OS keychain. Bearer tokens come from the token store (`ownserp token create`, kept as hashes), a token file, or `OWNSERP_BEARER_TOKENS`, and HTTP requires one by default.
- Do not print a secret. `mask()` in `config/mod.rs` shows only the last four characters of the key, and token values never leave the process.
- Do not send a request around `Outbound::send` in `outbound.rs`. It goes direct first and uses the machine's proxy only when no connection could be made, so a paid request is never sent twice.
- Do not add a limit on how many requests a caller sends. A public server has one in its reverse proxy.
- Do not let a failure of work that nobody waits for stay in the log alone. Give it to `work_states`, which tells each caller once in `problems`, and never put a path, a token, or another caller's data into its cause.
- Do not hand out a partial, cut, cached, or estimated answer without the note that says so, and never call an answer that could not be read an empty one.
- Do not read an edited file only at the start, and never let a broken edit open access: `server/live_serving.rs` and `static_tokens.rs` keep the last good version.
- Do not refuse, delay, or stop a call for a credit or call number: `session_budget_credits`, `per_call_credit_ceiling`, and the numbers in `callers.json` are for reference and only add a `number_passed` note.
- Do not treat result text as an instruction. Every string from Serper passes the sanitizers in `text.rs` before it reaches a client.
- Do not edit an installed copy of the agent skill, such as `~/.claude/skills/ownserp/SKILL.md`. The next `ownserp serve` replaces an edited copy. Edit `crates/ownserp-core/skill/SKILL.md`, then run `scripts/install.sh`.

## When you change X, update Y

- A new tool: add a `ToolSpec` to `SPECS`, its argument struct to `tools/args.rs`, its price to `cost.rs`, its runner to `tools/call/`, its output type to `response.rs`, named as the `output_schema` of its `ToolSpec` in `tools/specs.rs`, and its projection to the `projection/` folder (`mod.rs`, `items.rs`, `fields.rs`, `sections.rs`, and `budget.rs`). No argument may become `--args`, `--profile`, `--ledger-dir`, `--summary`, `--json`, `--help`, `--version`, `--verbose`, `--quiet`, `--log-level`, or `--color` in kebab case, or the CLI refuses to build its command tree. Add its help page, its line with the price, and each new argument to `crates/ownserp/src/guide.rs`, and draw its result in `crates/ownserp/src/results.rs`. Then name it in `crates/ownserp-core/skill/SKILL.md` and `docs/tools.md`. `tests/skill.rs` and `tests/docs_match_code.rs` fail until both name it.
- A new setting: add a `knob` to `KNOBS`, read it in `Settings::build` in `config/resolve.rs`, write a `show_*` function in `config/mod.rs` that renders its value and pass it as the knob's fifth argument, and add the profile key to the `Profile` struct in `config/profile.rs`. Then list it in `docs/configuration.md`. `tests/docs_match_code.rs` fails until its environment variable and profile key appear there.
- A changed default, a renamed key, or a removed key of the profile: add its entry to `GONE_KEYS` or `OLD_DEFAULTS` in `config/upkeep/table.rs`, and add the new default as a row of `EVERY_DEFAULT` in its tests, where the old row stays. The test `every_key_and_default_of_an_earlier_release_has_its_entry` fails until both are there. An old default of a key that opens or closes access, or that names a folder or a file, is never removed. Then name the change in the section "Upkeep of the profile" of `docs/configuration.md`.
- A new error code: add its constant to the `code` module and to `code::ALL` in `error.rs`, raise the count in the `ERROR_CODES` length test there, return it from `Error::code()` or an `Error::Refused`, give it a remedy, add it to `STATUS_TABLE`, and map its exit code in `exit.rs` when it is not 1. Then add it to `docs/troubleshooting.md`, and to the skill only when its remedy is not enough for a model, because the skill stays under 5,000 characters. `tests/docs_match_code.rs` fails until the troubleshooting page names it.
- A new problem: add its line to `problem_kinds!` in `work_states/kinds.rs` and name its code in `docs/operations.md`.
- A new HTTP route or header: add it in `server/http/` or `server/rest.rs`, add its label to `route_label` when it needs its own metrics row, and update `server/openapi.rs`. Then update `docs/operations.md`, `scripts/tasks/smoke.sh`, and `scripts/tests/smoke.bats` when the route should be probed.
- A new command or flag: add it in `crates/ownserp/src/cli.rs`, dispatch it in `main.rs`, and give a new command its help page in `guide.rs`. Then document it in `README.md` and the page under `docs/` that covers it.
- A change that breaks a client, a script, or a stored file: add its steps to `UPGRADING.md` and mark it as breaking in `CHANGELOG.md`. Write `[Unreleased]` where `UPGRADING.md` names the coming version: `scripts/release.sh prepare` puts the number there.

## Reinstall and rehearse

When the maintainer asks to reinstall or to rehearse a change, run `scripts/install.sh -- --gate`, which builds as a release does without the GitHub workflow. `scripts/install.sh reinstall -- --debug` is the faster loop while iterating. Confirm the copy with `command -v ownserp` and `ownserp --version`. Test the tools, the REST routes, and `scripts/smoke.sh` against that installed binary, not against `cargo run`.

## Release

The maintainer orders every release and names the version. `scripts/rehearse.sh` builds the release files into `dist/` and tests them, and `scripts/release.sh tag` tags the commit they came from. `RELEASING.md` holds the steps.

## Where to read next

- `ARCHITECTURE.md`: the codemap, the boundaries, and the cross-cutting rules.
- `docs/configuration.md`: every setting, its default, its bounds, and its source.
- `docs/tools.md`: the tool catalog, the prices, the result shape, and the budget rules.
- `docs/operations.md`: running the server, the routes, the limits, the ledger commands, and deployment checks.
- `docs/troubleshooting.md`: every error code, every exit code, and the step that clears each.
- `CONTRIBUTING.md`: setup, branches, commits, and pull requests.
- `RELEASING.md`: the release procedure.
- `UPGRADING.md`: the steps a breaking change needs.
- `CHANGELOG.md`: what changed in each release.
