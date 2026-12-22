# Contributing to OwnSERP

Fixes, tests, and proposals are welcome. `README.md` describes the product, `ARCHITECTURE.md` maps the code, and `CLAUDE.md` lists the rules a change must keep.

## Report a bug or ask a question

Search the issues at https://github.com/devops-infinity/ownserp/issues for the same problem, then open one. For a bug, give the output of `ownserp --version`, the command or tool you called, what came back, and the smallest case that shows the problem. Add the output of `ownserp doctor` when a setting, the ledger, or the API key is involved. It masks the key. `docs/troubleshooting.md` lists the fix for every error code.

Report a security problem through the private channel in `SECURITY.md`, never in a public issue.

Open an issue before a large change, so the design is agreed first. A change to the tool registry, an error code, the result shape, the profile schema, or the ledger format counts as large. A small fix can go straight to a pull request.

## Set up

Install Rust through rustup from https://rustup.rs, then the toolchain that `rust-toolchain.toml` pins: run `rustup toolchain install` with the `channel` from that file. From your package manager, install bash 4.4 or later, `jq` 1.6 or later, `python3` 3.11 or later, `shellcheck`, `shfmt`, and `gitleaks` 8.19.0 or later. Then install the cargo tools, clone the repository, and turn on the git hooks:

```sh
cargo install --locked cargo-audit cargo-deny cargo-machete
git clone https://github.com/devops-infinity/ownserp.git
cd ownserp
scripts/setup.sh
scripts/doctor.sh
```

`scripts/setup.sh` turns on the hooks, and `scripts/doctor.sh` names every missing tool. The pre-commit hook scans the staged content with Gitleaks. The pre-push hook runs the gate.

Some tools are optional: `cargo-nextest` 0.9.150 or later, `cargo-llvm-cov`, `cargo-semver-checks`, `bats`, `ruff`, and the Rust release named by `rust-version` in `Cargo.toml`. When one is missing, the gate skips its check and lists the skip in a warning. `cargo install --locked` installs each `cargo-*` tool.

## Run the gate

```sh
scripts/verify.sh
```

A change is ready when this passes. It runs the shell checks and the Bats tests, formatting, Clippy at `-D warnings`, the tests under an 80 percent line coverage floor, the MSRV build, a semver check of `ownserp-core`, the doc tests, rustdoc, `cargo audit`, `cargo deny`, `cargo machete`, and two Gitleaks scans. A missing required tool stops it and names the install command for your system. A failing step prints its last 40 lines and keeps the full log in `target/verify-failed.log`.

The gate skips a slow step that passed in the last 24 hours when nothing it reads has changed. `scripts/verify.sh -- --fresh` runs every step again, and `scripts/verify.sh --strict` turns a skipped check into a failure.

To run one test:

```sh
cargo nextest run -p ownserp-core --all-features --locked <test-name>
```

## Write the change

- Put behavior in `crates/ownserp-core` and keep the binary in `crates/ownserp` thin.
- Add a test for every behavior change: one that fails before the change and passes after it.
- Write no `unsafe`, `unwrap`, `expect`, `panic!`, or slice indexing outside tests. The workspace lints in `Cargo.toml` deny them.
- Name tool arguments in camelCase and environment variables `OWNSERP_*`.
- Keep a published `ownserp.*` error code stable.
- Leave version numbers alone. The release script sets them.
- Keep comments rare, one line each. A public item of `ownserp-core` needs a one-line doc comment, because the `missing_docs` lint asks for it.

## Branches and commits

- Name the branch for the work, in lowercase with hyphens, such as `fix-ledger-lock-wait`.
- Write each commit subject in Conventional Commits form: a type, an optional scope, and an imperative subject, such as `fix(ledger): keep the lock across the write`.
- Mark a breaking change with `!` after the type or scope, such as `feat(core)!: read tuning settings from the profile only`.

## Pull requests

- Keep one change in each pull request, with its test and the documentation it needs.
- Link the issue it closes.
- A change that breaks a client, a script, or a stored file adds its steps to `UPGRADING.md` and marks the entry as breaking in `CHANGELOG.md`.
- The maintainer reviews the pull request and merges it once `scripts/verify.sh` passes. The maintainer also cuts every release, following `RELEASING.md`.

## License

Contributions are licensed under MIT OR Apache-2.0, the license of the project, in `LICENSE-MIT` and `LICENSE-APACHE`. Send only code you can license under those terms. Third-party code comes in as a dependency in `Cargo.toml` whose license is on the allow list in `deny.toml`. It is never copied into this repository.
