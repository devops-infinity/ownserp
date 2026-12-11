# Contributing to OwnSERP

A fix or a proposal is welcome. `README.md` describes the product, `ARCHITECTURE.md` maps the code, and `CLAUDE.md` holds the rules a change must keep.

Keep the discussion about the code, and keep it civil.

## Before you start

- Search the open issues at https://github.com/devops-infinity/ownserp/issues for the same problem.
- Open an issue before a large change, so the design is agreed before the work starts. A change to the tool registry, an error code, the result shape, the profile schema, or the ledger format is always large.
- A small fix needs no issue first. Open the pull request.

## Reporting a bug

- Give the version from `ownserp --version`, the command or tool you called, the answer you got, and the smallest case that shows the problem.
- Run `ownserp doctor` and include its output when the problem involves a setting, the ledger, or the API key. It masks the key.
- Report a security problem through the private channel in `SECURITY.md`, never in a public issue.

## Setup

```sh
git clone https://github.com/devops-infinity/ownserp.git
cd ownserp
tools/install-hooks.sh
tools/reinstall.sh
```

The build needs Rust 1.94 or later. `rust-toolchain.toml` pins the toolchain the gate uses. `tools/install-hooks.sh` turns on two hooks: a Gitleaks scan of the staged content before each commit, and the full gate before each push. `tools/reinstall.sh` runs the gate, builds the release profile, and installs the binary into `~/.local/bin`.

## Tests and lint

```sh
tools/verify.sh
```

That script is the gate. It runs the shell checks, the Bats tests, formatting, Clippy at `-D warnings`, the tests once under an 80 percent line coverage floor, the MSRV build, a semver check of `ownserp-core` against its last crates.io release, the doc tests, rustdoc, `cargo audit`, `cargo deny`, `cargo machete`, and two Gitleaks scans. A slow step that passed in the last 24 hours with nothing it reads changed is skipped, and `tools/verify.sh --fresh` runs every step again. It needs bash 4.4 or later, `cargo`, `jq` 1.6 or later, `python3` 3.11 or later, `shellcheck`, `shfmt`, `cargo-audit`, `cargo-deny`, `cargo-machete`, and `gitleaks` 8.19.0 or later; a missing one stops it and names the install command for this system. `bats`, `ruff`, `cargo-llvm-cov`, `cargo-semver-checks`, and the MSRV toolchain are optional; a missing one is reported as skipped, and `--strict` turns a skip into a failure. `cargo-nextest` is optional too, at 0.9.150 or later: without it the tests run with `cargo test`, and nothing is reported as skipped.

The gate puts the toolchain pinned in `rust-toolchain.toml`, as installed through rustup, first on `PATH`. It runs the MSRV build with that version's own toolchain folder first on `PATH`. When the pinned toolchain is not installed through rustup, it warns and uses the `cargo` on `PATH`.

One test:

```sh
cargo nextest run -p ownserp-core --all-features --locked <test-name>
```

A behavior change needs a test that fails before the change and passes after it.

Before you send a change, rehearse the installed binary as a user would, outside the repository: `tools/reinstall.sh --debug`, then `tools/smoke.sh http://127.0.0.1:8777` against `ownserp serve --http`. Use a fake `SERPER_API_KEY` and a profile that sets `per_call_credit_ceiling = 0`, passed with `--profile`, so no paid call goes out.

Property tests feed random input to the readers of untrusted data. They live in `crates/ownserp-core/tests/fuzz_*.rs` and cover ledger files, bearer token lists, `traceparent` values, and error redaction. The `traceparent` tests also check fixed tables built on the W3C examples, so the parser is not judged only against a copy of itself. They run with the normal suite, and one file runs alone with `cargo nextest run -p ownserp-core --test fuzz_ledger`. The project does not use cargo-fuzz, because it needs a nightly toolchain.

## Upkeep

- Dependencies: once a month, and at once when an advisory names one, run `cargo update`, move each direct dependency in `Cargo.toml` to its newest release, never to an older one, and run the gate. A major release follows its own upgrade guide, and the old form is removed in the same change.
- Toolchain: when a new stable Rust ships, move `rust-toolchain.toml` to it and run the gate. Raise `rust-version` in `Cargo.toml` and `clippy.toml` together, only when a dependency or a language feature needs it, and say so in the changelog.
- Edition: when a new Rust edition ships, run `cargo fix --edition` on a branch, set `edition` in `Cargo.toml` and `rustfmt.toml`, run `cargo fmt`, and review the diff by hand before the gate, because the edition can change what a pattern or a temporary means.
- Suppressions: each ignore in `deny.toml` and `.cargo/audit.toml` carries a `by YYYY-MM-DD` recheck date, and the gate fails once it passes. Recheck the advisory, then drop the ignore or move the date.

## Code style

- Run `cargo fmt --all` before you commit. `rustfmt.toml` sets edition 2024 and a 100 column width.
- Put behavior in `crates/ownserp-core` and keep the binary thin.
- Write no `unsafe`. The workspace lints forbid it and deny `unwrap`, `expect`, `panic!`, slice indexing, `todo!`, `unimplemented!`, `dbg!`, and printing in the library. They also warn on `missing_docs`, and the gate turns that warning into a failure.
- Keep comments rare: one line, and only when the code cannot show the reason. The exception is a public item of `ownserp-core`, where the `missing_docs` lint requires a one-line doc comment.
- Name tool arguments in camelCase and environment variables `OWNSERP_*`.
- Keep a published `ownserp.*` error code stable.
- Leave version numbers alone. The release script stamps them.

## Branches and commits

- Name the branch for the work, in lowercase with hyphens, such as `fix-ledger-lock-wait`.
- Follow Conventional Commits: a type, an optional scope, and a subject in the imperative, such as `fix(ledger): keep the lock across the write`. A breaking change carries `!` after the type or scope, such as `feat(server)!: require a bearer token on every bind`.
- Keep one change per commit.

## Pull requests

- One change each, with its test and the documentation it needs.
- Link the issue it closes.
- A change that breaks a client, a script, or a stored file adds its steps to `UPGRADING.md` and says so in `CHANGELOG.md`.
- A change lands when `tools/verify.sh` passes.

## Releases

The maintainer cuts every release through `RELEASING.md`.

## Licensing

Contributions are licensed under MIT OR Apache-2.0, the license of the project. Send only code you can license under those terms. Third-party code arrives as a dependency in `Cargo.toml` whose license is on the allow list in `deny.toml`, never copied into this repository.

## Where to get help

`SUPPORT.md` lists where to ask and what to include. `docs/troubleshooting.md` holds the fix for every error code.
