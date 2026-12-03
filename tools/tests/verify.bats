#!/usr/bin/env bats

load helpers

setup() {
	common_setup
	mkdir -p "$BATS_TEST_TMPDIR/tmp" "$BATS_TEST_TMPDIR/bare"
}

gate_repository() {
	local repository="$BATS_TEST_TMPDIR/repo"
	mkdir -p "$repository/tools/tests" "$repository/.githooks"
	cp "$REPO"/tools/*.sh "$repository/tools/"
	cp "$REPO"/.githooks/* "$repository/.githooks/"
	cp "$REPO/tools/tests/helpers.bash" "$repository/tools/tests/"
	printf '[workspace.package]\nversion = "1.0.0"\nrust-version = "1.89"\n' >"$repository/Cargo.toml"
	printf 'VERSION=1.0.0\n' >"$repository/README.md"
	printf '%s\n' "$repository"
}

fake_gate_tools() {
	export GATE_LOG="$BATS_TEST_TMPDIR/gate.log"
	fake_tool cargo 'echo "cargo $*" >>"$GATE_LOG"
[ "$1" != "${FAKE_CARGO_FAILS_ON:-none}" ] || { echo "the $1 step broke"; exit 1; }
[ "$1" != semver-checks ] || [ -z "${FAKE_SEMVER_RESOLVE:-}" ] || { echo "error: failed to update dependencies for crate ownserp-core v1.0.0" >&2; exit 101; }
if [ "$1" = search ]; then
	[ -z "${FAKE_OFFLINE:-}" ] || { echo "error: failed to query the registry" >&2; exit 101; }
	[ -z "${FAKE_PUBLISHED_VERSION-1.0.0}" ] || printf "ownserp-core = \"%s\"    # engine\n" "${FAKE_PUBLISHED_VERSION-1.0.0}"
fi'
	fake_tool rustup 'echo "rustup $*" >>"$GATE_LOG"
[ -z "${FAKE_NO_MSRV:-}" ] || exit 1
printf "%s\n" "'"$BATS_TEST_TMPDIR"'/toolchains/$3/cargo"'
	local toolchain
	for toolchain in 1.89 1.91 9.9.9; do
		mkdir -p "$BATS_TEST_TMPDIR/toolchains/$toolchain"
		printf '#!/bin/sh\necho "toolchain %s cargo $*" >>"$GATE_LOG"\nexec "%s/cargo" "$@"\n' "$toolchain" "$FAKE_BIN" >"$BATS_TEST_TMPDIR/toolchains/$toolchain/cargo"
		chmod +x "$BATS_TEST_TMPDIR/toolchains/$toolchain/cargo"
	done
	fake_tool gitleaks 'case "$1" in
--help) if [ -n "${FAKE_GITLEAKS_OLD:-}" ]; then printf "Available Commands:\n  detect      detect secrets\n"; else printf "Available Commands:\n  detect      detect secrets\n  dir         scan directories\n  git         scan git\n"; fi ;;
*) echo "gitleaks $*" >>"$GATE_LOG" ;;
esac'
	fake_tool bats 'echo "bats $*" >>"$GATE_LOG"'
	fake_tool ruff 'echo "ruff $*" >>"$GATE_LOG"'
	fake_tool python3 '[ -z "${FAKE_SUPPRESSION_WARNING:-}" ] || echo "WARNING: $FAKE_SUPPRESSION_WARNING" >&2'
	local tool
	for tool in cargo-nextest cargo-llvm-cov cargo-semver-checks cargo-audit cargo-deny cargo-machete shellcheck shfmt jq; do
		fake_tool "$tool" 'echo "'"$tool"' $*" >>"$GATE_LOG"'
	done
	link_tools "$BATS_TEST_TMPDIR/bare" awk basename cat cp date dirname env grep head mkdir mktemp rm sed tail uname
}

gate() {
	local repository="$1"
	shift
	PATH="$FAKE_BIN:$BATS_TEST_TMPDIR/bare" TMPDIR="$BATS_TEST_TMPDIR/tmp" "$BASH" "$repository/tools/verify.sh" "$@"
}

line_of() {
	grep -n -m 1 -- "$1" "$GATE_LOG" | cut -d: -f1
}

@test "verify help exits zero and documents the flags, the log, and the exit codes" {
	run "$REPO/tools/verify.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Usage: tools/verify.sh [--strict]"* ]]
	[[ "$output" == *"OWNSERP_STRICT_GATE=1"* ]]
	[[ "$output" == *"target/verify-failed.log"* ]]
	[[ "$output" == *"Exit codes:"* ]]
}

@test "verify exits 2 on an unknown option" {
	run "$REPO/tools/verify.sh" --nonsense
	[ "$status" -eq 2 ]
	[[ "$output" == *"unknown option: --nonsense"* ]]
	[[ "$output" == *"Usage: tools/verify.sh"* ]]
}

@test "verify leaves no temp file after help or a bad option" {
	TMPDIR="$BATS_TEST_TMPDIR/tmp" run "$REPO/tools/verify.sh" --help
	TMPDIR="$BATS_TEST_TMPDIR/tmp" run "$REPO/tools/verify.sh" --nonsense
	[ -z "$(ls -A "$BATS_TEST_TMPDIR/tmp")" ]
}

@test "verify stops on a shell syntax error before it runs anything else" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	printf 'if then\n' >>"$repository/tools/smoke.sh"
	run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"syntax error in tools/smoke.sh"* ]]
	[[ "$output" != *"[SUCCESS] shellcheck"* ]]
	[ ! -e "$GATE_LOG" ]
	[ -z "$(ls -A "$BATS_TEST_TMPDIR/tmp")" ]
}

@test "verify names a brew install for a missing gitleaks, never a cargo install" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	rm "$FAKE_BIN/gitleaks"
	run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"gitleaks is not installed; run: brew install gitleaks"* ]]
	[[ "$output" != *"cargo install --locked gitleaks"* ]]
}

@test "verify passes with every tool present and reads the MSRV from the manifest" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	[[ "$output" == *"gate passed"* ]]
	grep -q '^rustup which --toolchain 1.89 cargo$' "$GATE_LOG"
	grep -q '^toolchain 1.89 cargo check ' "$GATE_LOG"
	run grep -q '+1.89.0' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify follows a changed rust-version in the manifest" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	printf '[workspace.package]\nversion = "1.0.0"\nrust-version = "1.91"\n' >"$repository/Cargo.toml"
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	grep -q '^toolchain 1.91 cargo check ' "$GATE_LOG"
}

@test "verify runs every cargo step with the toolchain that rust-toolchain.toml pins" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	printf '[toolchain]\nchannel = "9.9.9"\n' >"$repository/rust-toolchain.toml"
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	grep -q '^toolchain 9.9.9 cargo fmt ' "$GATE_LOG"
	grep -q '^toolchain 9.9.9 cargo llvm-cov ' "$GATE_LOG"
	grep -q '^toolchain 1.89 cargo check ' "$GATE_LOG"
}

@test "verify warns and uses the cargo on PATH when the pinned toolchain is not installed" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	printf '[toolchain]\nchannel = "9.9.9"\n' >"$repository/rust-toolchain.toml"
	FAKE_NO_MSRV=1 run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"Rust 9.9.9 from rust-toolchain.toml is not installed through rustup"* ]]
	run grep -q '^toolchain ' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify counts a missing MSRV toolchain as a skipped check, and --strict fails with the install step" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	FAKE_NO_MSRV=1 run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"Rust 1.89 is not installed through rustup"* ]]
	[[ "$output" == *"gate passed with skipped checks: msrv"* ]]
	FAKE_NO_MSRV=1 run gate "$repository" --strict
	[ "$status" -eq 1 ]
	[[ "$output" == *"run: rustup toolchain install 1.89"* ]]
}

@test "verify checks the version stamps and names the file that drifted before any cargo build" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	printf 'VERSION=0.9.0\n' >"$repository/README.md"
	run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"README.md does not show VERSION=1.0.0"* ]]
	[[ "$output" == *"the version stamp did not reach every file for 1.0.0"* ]]
	run grep -q '^cargo check ' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify runs plain cargo audit so the ignores come from .cargo/audit.toml" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^cargo audit --deny warnings$' "$GATE_LOG"
	run grep -q -- '--ignore' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify counts a missing ruff as a skipped check, and --strict fails with the install hint" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	rm "$FAKE_BIN/ruff"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"ruff is not installed, so the Python lint was skipped; run: brew install ruff, or: uv tool install ruff"* ]]
	[[ "$output" == *"gate passed with skipped checks: ruff"* ]]
	run gate "$repository" --strict
	[ "$status" -eq 1 ]
	[[ "$output" == *"ruff was skipped"* ]]
	[[ "$output" == *"--strict needs every check to run"* ]]
}

@test "OWNSERP_STRICT_GATE=1 works like --strict" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	rm "$FAKE_BIN/ruff"
	OWNSERP_STRICT_GATE=1 run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"ruff was skipped"* ]]
	OWNSERP_STRICT_GATE=0 run gate "$repository"
	[ "$status" -eq 0 ]
}

@test "verify runs ruff check tools before the cargo steps" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	grep -q '^ruff check tools$' "$GATE_LOG"
	[ "$(line_of '^ruff check tools$')" -lt "$(line_of '^cargo check ')" ]
}

@test "verify runs both secret scans before the cargo build steps" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	[ "$(line_of '^gitleaks dir ')" -lt "$(line_of '^cargo check ')" ]
	[ "$(line_of '^gitleaks git ')" -lt "$(line_of '^cargo check ')" ]
}

@test "verify prefers gitleaks dir and falls back to detect for an older gitleaks" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^gitleaks dir \. --redact --exit-code 1 --config .gitleaks.toml$' "$GATE_LOG"
	run grep -q '^gitleaks detect ' "$GATE_LOG"
	[ "$status" -ne 0 ]
	: >"$GATE_LOG"
	FAKE_GITLEAKS_OLD=1 run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^gitleaks detect --source \. --no-git --redact' "$GATE_LOG"
	grep -q '^gitleaks detect --source \. --redact' "$GATE_LOG"
	run grep -q '^gitleaks dir ' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify keeps the full output of a failing step in target/verify-failed.log and clears a stale one" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	mkdir -p "$repository/target"
	printf 'stale failure\n' >"$repository/target/verify-failed.log"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[ ! -e "$repository/target/verify-failed.log" ]
	FAKE_CARGO_FAILS_ON=check run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"full output: $repository/target/verify-failed.log"* ]]
	grep -q 'the check step broke' "$repository/target/verify-failed.log"
	[ -z "$(ls -A "$BATS_TEST_TMPDIR/tmp")" ]
}

@test "verify shows the early warning of a suppression that comes due and still passes" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	FAKE_SUPPRESSION_WARNING="recheck date due within 14 days (soonest in 3): RUSTSEC-2000-0001; recheck each advisory" run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"[WARNING] recheck date due within 14 days (soonest in 3): RUSTSEC-2000-0001; recheck each advisory"* ]]
}

@test "verify denies clippy warnings and holds coverage at the 80 percent floor" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	grep -q '^cargo clippy .* -- -D warnings$' "$GATE_LOG"
	grep -q '^cargo llvm-cov --workspace --all-features --fail-under-lines 80 --summary-only$' "$GATE_LOG"
}

@test "verify names the coverage floor in the hint when coverage fails" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	FAKE_CARGO_FAILS_ON=llvm-cov run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"line coverage is below the 80 percent floor"* ]]
}

@test "verify runs nextest when it is installed and cargo test when it is not" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^cargo nextest run --workspace --all-features --locked ' "$GATE_LOG"
	run grep -q '^cargo test --workspace --all-features --locked --color=never$' "$GATE_LOG"
	[ "$status" -ne 0 ]
	: >"$GATE_LOG"
	rm "$FAKE_BIN/cargo-nextest"
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^cargo test --workspace --all-features --locked --color=never$' "$GATE_LOG"
	run grep -q '^cargo nextest ' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify counts a missing cargo-llvm-cov as a skipped coverage check, and --strict fails" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	rm "$FAKE_BIN/cargo-llvm-cov"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"cargo-llvm-cov is not installed, so the coverage floor was skipped"* ]]
	[[ "$output" == *"gate passed with skipped checks: coverage"* ]]
	run grep -q '^cargo llvm-cov ' "$GATE_LOG"
	[ "$status" -ne 0 ]
	run gate "$repository" --strict
	[ "$status" -eq 1 ]
	[[ "$output" == *"coverage was skipped"* ]]
}

@test "verify checks the Python format beside the lint, and a missing ruff skips both" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	grep -q '^ruff format --check tools$' "$GATE_LOG"
	[ "$(line_of '^ruff format --check tools$')" -lt "$(line_of '^cargo check ')" ]
	: >"$GATE_LOG"
	rm "$FAKE_BIN/ruff"
	run gate "$repository"
	[ "$status" -eq 0 ]
	run grep -q '^ruff ' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify runs the semver check after the MSRV build and before coverage, and allows a major change while the version is already released" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	[[ "$output" == *"SUCCESS] semver"* ]]
	[[ "$output" == *"ownserp-core 1.0.0 is already released, so the semver check allows a major change until tools/release.sh --prepare sets the next version"* ]]
	grep -q '^cargo semver-checks check-release --package ownserp-core --color never --baseline-version 1.0.0 --release-type major$' "$GATE_LOG"
	[ "$(line_of '^toolchain 1.89 cargo check ')" -lt "$(line_of '^cargo semver-checks ')" ]
	[ "$(line_of '^cargo semver-checks ')" -lt "$(line_of '^cargo llvm-cov ')" ]
}

@test "verify drops the major override once the manifest version moves past the published release" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	FAKE_PUBLISHED_VERSION=0.9.0 run gate "$repository" --strict
	[ "$status" -eq 0 ]
	grep -q '^cargo semver-checks check-release --package ownserp-core --color never --baseline-version 0.9.0$' "$GATE_LOG"
	[[ "$output" != *"already released"* ]]
}

@test "verify fails on a semver break and keeps the full output in target/verify-failed.log" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	FAKE_CARGO_FAILS_ON=semver-checks run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"FAILED] semver"* ]]
	[[ "$output" == *"the public API of ownserp-core breaks semver against 1.0.0"* ]]
	grep -q 'the semver-checks step broke' "$repository/target/verify-failed.log"
	run grep -q '^cargo llvm-cov ' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify reports a semver dependency resolution failure as a skipped check, not as an API break, and --strict fails" {
	fake_gate_tools
	local repository
	repository="$(gate_repository)"
	FAKE_SEMVER_RESOLVE=1 run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"could not resolve dependencies in its scratch project"* ]]
	[[ "$output" == *"gate passed with skipped checks: semver"* ]]
	[[ "$output" != *"breaks semver"* ]]
	grep -q 'failed to update dependencies' "$repository/target/verify-failed.log"
	FAKE_SEMVER_RESOLVE=1 run gate "$repository" --strict
	[ "$status" -eq 1 ]
	[[ "$output" == *"semver was skipped"* ]]
	[[ "$output" != *"breaks semver"* ]]
}

@test "verify counts a missing cargo-semver-checks as a skipped check, and --strict fails" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	rm "$FAKE_BIN/cargo-semver-checks"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"cargo-semver-checks is not installed, so the public API check was skipped; run: cargo install --locked cargo-semver-checks"* ]]
	[[ "$output" == *"gate passed with skipped checks: semver"* ]]
	run grep -q '^cargo semver-checks ' "$GATE_LOG"
	[ "$status" -ne 0 ]
	run gate "$repository" --strict
	[ "$status" -eq 1 ]
	[[ "$output" == *"semver was skipped"* ]]
}

@test "verify skips the semver check when crates.io cannot be reached, and --strict fails" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	FAKE_OFFLINE=1 run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"crates.io could not be reached for the ownserp-core baseline"* ]]
	[[ "$output" == *"gate passed with skipped checks: semver"* ]]
	run grep -q '^cargo semver-checks ' "$GATE_LOG"
	[ "$status" -ne 0 ]
	FAKE_OFFLINE=1 run gate "$repository" --strict
	[ "$status" -eq 1 ]
	[[ "$output" == *"semver was skipped"* ]]
}

@test "verify falls back to the latest v tag when ownserp-core is not on crates.io, and skips without one" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	fake_tool git '[ "$1" = tag ] && [ -n "${FAKE_TAG:-}" ] && echo "$FAKE_TAG"; exit 0'
	FAKE_PUBLISHED_VERSION="" FAKE_TAG=v1.0.0 run gate "$repository" --strict
	[ "$status" -eq 0 ]
	grep -q '^cargo semver-checks check-release --package ownserp-core --color never --baseline-rev v1.0.0 --release-type major$' "$GATE_LOG"
	: >"$GATE_LOG"
	FAKE_PUBLISHED_VERSION="" run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"ownserp-core has no crates.io release and no v* tag to compare against"* ]]
	run grep -q '^cargo semver-checks ' "$GATE_LOG"
	[ "$status" -ne 0 ]
}
