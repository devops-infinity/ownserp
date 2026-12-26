#!/usr/bin/env bats

load helpers

setup() {
	common_setup
	mkdir -p "$BATS_TEST_TMPDIR/tmp" "$BATS_TEST_TMPDIR/bare"
}

gate_repository() {
	local repository="$BATS_TEST_TMPDIR/repo"
	mkdir -p "$repository/scripts/tasks" "$repository/scripts/tests" "$repository/.githooks"
	cp "$REPO"/scripts/*.sh "$repository/scripts/"
	cp "$REPO"/scripts/tasks/*.sh "$REPO/scripts/tasks/gate_cache.py" "$repository/scripts/tasks/"
	cp "$REPO"/.githooks/* "$repository/.githooks/"
	cp "$REPO/scripts/tests/helpers.bash" "$REPO"/scripts/tests/*.bats "$repository/scripts/tests/"
	printf '[workspace.package]\nversion = "1.0.0"\nrust-version = "1.89"\n' >"$repository/Cargo.toml"
	printf 'VERSION=1.0.0\n' >"$repository/README.md"
	git -C "$repository" init -q
	printf '%s\n' "$repository"
}

gate_git_repository() {
	local repository
	repository="$(gate_repository)"
	printf '/target\n' >"$repository/.gitignore"
	commit_all "$repository" first
	printf '%s\n' "$repository"
}

fake_gate_tools() {
	export GATE_LOG="$BATS_TEST_TMPDIR/gate.log"
	fake_tool cargo '[ "$1 $2" != "nextest --version" ] || { echo "cargo-nextest ${FAKE_NEXTEST_VERSION:-0.9.150}"; exit 0; }
[ "$1" != -V ] || { echo "cargo 1.0.0"; exit 0; }
[ "$1 $2" != "llvm-cov --version" ] || { echo "cargo-llvm-cov 0.6.0"; exit 0; }
[ "$1" != metadata ] || { printf "{\"packages\":[{\"name\":\"ownserp\",\"manifest_path\":\"%s/crates/app/Cargo.toml\",\"dependencies\":[{\"path\":\"%s/crates/core\"}]},{\"name\":\"ownserp-core\",\"manifest_path\":\"%s/crates/core/Cargo.toml\",\"dependencies\":[]}]}" "$PWD" "$PWD" "$PWD"; exit 0; }
echo "cargo $*" >>"$GATE_LOG"
[ "$1" != clippy ] || echo "incremental ${CARGO_INCREMENTAL:-unset}" >>"$GATE_LOG"
[ "$1" != llvm-cov ] || echo "build-dir ${CARGO_BUILD_BUILD_DIR:-unset}" >>"$GATE_LOG"
[ "$1" != llvm-cov ] || [ "$2" = clean ] || echo "umask $(umask)" >>"$GATE_LOG"
[ "$1" != doc ] || [ -z "${FAKE_DOC_WRITES:-}" ] || : >written-during-the-gate
[ "$1" != llvm-cov ] || [ "$2" = clean ] || [ -z "${FAKE_COVERAGE_FAILS:-}" ] || { echo "coverage is 79 percent"; exit 1; }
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
version) echo "${FAKE_GITLEAKS_VERSION:-8.24.2}" ;;
*) echo "gitleaks $*" >>"$GATE_LOG" ;;
esac'
	fake_tool bats 'echo "bats $*" >>"$GATE_LOG"'
	fake_tool ruff 'echo "ruff $*" >>"$GATE_LOG"'
	REAL_PYTHON="$(program_path python3)"
	export REAL_PYTHON
	fake_tool rustc 'echo "rustc 1.0.0"'
	fake_tool python3 '[ "$1" != --version ] || { echo "${FAKE_PYTHON_VERSION:-Python 3.12.4}"; exit 0; }
case "$1" in */gate_cache.py) exec "$REAL_PYTHON" "$@" ;; esac
[ -z "${FAKE_SUPPRESSION_WARNING:-}" ] || echo "WARNING: $FAKE_SUPPRESSION_WARNING" >&2'
	fake_tool jq '[ "$1" != --version ] || { echo "${FAKE_JQ_VERSION:-jq-1.7.1}"; exit 0; }
echo "jq $*" >>"$GATE_LOG"'
	local tool
	for tool in cargo-nextest cargo-llvm-cov cargo-semver-checks cargo-audit cargo-deny cargo-machete shellcheck shfmt; do
		fake_tool "$tool" 'echo "'"$tool"' $*" >>"$GATE_LOG"'
	done
	link_tools "$BATS_TEST_TMPDIR/bare" awk basename cat cp date dirname env find git grep head mkdir mktemp mv rm sed tail uname xargs
}

gate() {
	local repository="$1"
	shift
	PATH="$FAKE_BIN:$BATS_TEST_TMPDIR/bare" TMPDIR="$BATS_TEST_TMPDIR/tmp" "$BASH" "$repository/scripts/tasks/verify.sh" "$@"
}

line_of() {
	grep -n -m 1 -- "$1" "$GATE_LOG" | cut -d: -f1
}

@test "verify help exits zero and documents the flags, the log, and the exit codes" {
	run "$REPO/scripts/tasks/verify.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Usage: scripts/verify.sh [--strict]"* ]]
	[[ "$output" == *"target/verify-failed.log"* ]]
	[[ "$output" == *"--fresh"* ]]
	[[ "$output" == *"--build-limit-gb <n|off>"* ]]
	[[ "$output" == *".git/ownserp-gate-passed"* ]]
	[[ "$output" == *".git/gate-cache"* ]]
	[[ "$output" == *"Exit codes:"* ]]
}

@test "verify exits 2 on a missing or unreadable build limit" {
	run "$REPO/scripts/tasks/verify.sh" --build-limit-gb
	[ "$status" -eq 2 ]
	run "$REPO/scripts/tasks/verify.sh" --build-limit-gb lots
	[ "$status" -eq 2 ]
	[[ "$output" == *"--build-limit-gb must be a whole number of gigabytes or off (default 60), got: lots"* ]]
}

@test "verify exits 2 on an unknown option" {
	run "$REPO/scripts/tasks/verify.sh" --nonsense
	[ "$status" -eq 2 ]
	[[ "$output" == *"unknown option: --nonsense"* ]]
	[[ "$output" == *"Usage: scripts/verify.sh"* ]]
}

@test "verify leaves no temp file after help or a bad option" {
	TMPDIR="$BATS_TEST_TMPDIR/tmp" run "$REPO/scripts/tasks/verify.sh" --help
	TMPDIR="$BATS_TEST_TMPDIR/tmp" run "$REPO/scripts/tasks/verify.sh" --nonsense
	[ -z "$(ls -A "$BATS_TEST_TMPDIR/tmp")" ]
}

@test "verify stops on a shell syntax error before it runs anything else" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	printf 'if then\n' >>"$repository/scripts/tasks/smoke.sh"
	run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"syntax error in scripts/tasks/smoke.sh"* ]]
	[[ "$output" != *"[SUCCESS] shellcheck"* ]]
	[ ! -e "$GATE_LOG" ]
	[ -z "$(ls -A "$BATS_TEST_TMPDIR/tmp")" ]
}

@test "verify names the install step of this system for a missing gitleaks, never a cargo install" {
	local repository hint
	repository="$(gate_repository)"
	fake_gate_tools
	rm "$FAKE_BIN/gitleaks"
	run gate "$repository"
	[ "$status" -eq 1 ]
	hint="$(PATH="$FAKE_BIN:$BATS_TEST_TMPDIR/bare" call_library install_hint gitleaks)"
	[ -n "$hint" ]
	[[ "$output" == *"gitleaks is not installed; $hint"* ]]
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
	run grep -q '^cargo clippy ' "$GATE_LOG"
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

@test "only --strict makes the gate strict, and OWNSERP_STRICT_GATE is ignored" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	rm "$FAKE_BIN/ruff"
	run gate "$repository" --strict
	[ "$status" -eq 1 ]
	[[ "$output" == *"ruff was skipped"* ]]
	OWNSERP_STRICT_GATE=1 run gate "$repository"
	[ "$status" -eq 0 ]
}

@test "verify runs ruff check scripts before the cargo steps" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	grep -q '^ruff check scripts$' "$GATE_LOG"
	[ "$(line_of '^ruff check scripts$')" -lt "$(line_of '^cargo clippy ')" ]
}

@test "verify runs both secret scans before the cargo build steps" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	[ "$(line_of '^gitleaks dir ')" -lt "$(line_of '^cargo clippy ')" ]
	[ "$(line_of '^gitleaks git ')" -lt "$(line_of '^cargo clippy ')" ]
}

@test "verify scans with gitleaks dir and git, names each finding with the secret redacted, and refuses an older gitleaks" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^gitleaks dir \. --redact --verbose --exit-code 1 --config \.gitleaks-tree\.toml$' "$GATE_LOG"
	grep -q '^gitleaks git --redact --verbose --exit-code 1 --config .gitleaks.toml$' "$GATE_LOG"
	run grep -q '^gitleaks detect ' "$GATE_LOG"
	[ "$status" -ne 0 ]
	: >"$GATE_LOG"
	FAKE_GITLEAKS_VERSION=8.18.4 run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"gitleaks 8.19.0 or newer is required, found 8.18.4"* ]]
	run grep -q '^gitleaks ' "$GATE_LOG"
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
	FAKE_CARGO_FAILS_ON=clippy run gate "$repository" --fresh
	[ "$status" -eq 1 ]
	[[ "$output" == *"full output: $repository/target/verify-failed.log"* ]]
	grep -q 'the clippy step broke' "$repository/target/verify-failed.log"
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

@test "verify denies clippy warnings and runs the tests once, through nextest under the 80 percent coverage floor" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	grep -q '^cargo clippy .* -- -D warnings$' "$GATE_LOG"
	[ "$(grep '^cargo llvm-cov' "$GATE_LOG" | head -n 1)" = "cargo llvm-cov clean --workspace" ]
	grep -q '^cargo llvm-cov nextest --workspace --all-features --locked --fail-under-lines 80 --summary-only$' "$GATE_LOG"
	[ "$(grep -c '^build-dir .*/target/llvm-cov-build$' "$GATE_LOG")" -eq 2 ]
	run grep -q '^cargo nextest run ' "$GATE_LOG"
	[ "$status" -ne 0 ]
	run grep -q '^cargo test --workspace --all-features --locked --color=never$' "$GATE_LOG"
	[ "$status" -ne 0 ]
	[ "$(grep -c '^cargo check ' "$GATE_LOG")" -eq 1 ]
	grep -q '^toolchain 1.89 cargo check ' "$GATE_LOG"
	[ "$(line_of '^cargo clippy ')" -lt "$(line_of '^cargo llvm-cov nextest ')" ]
}

@test "verify names the coverage floor in the hint when coverage fails" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	FAKE_COVERAGE_FAILS=1 run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"FAILED] tests and coverage"* ]]
	[[ "$output" == *"a test failed or ran too long, or line coverage is below the 80 percent floor"* ]]
	FAKE_CARGO_FAILS_ON=llvm-cov run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"FAILED] coverage cleanup"* ]]
	[[ "$output" == *"old coverage data could not be removed"* ]]
}

@test "verify runs coverage through cargo test without nextest, and the plain test runners without cargo-llvm-cov" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	rm "$FAKE_BIN/cargo-nextest"
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^cargo llvm-cov --workspace --all-features --locked --fail-under-lines 80 --summary-only$' "$GATE_LOG"
	run grep -q '^cargo nextest ' "$GATE_LOG"
	[ "$status" -ne 0 ]
	fake_tool cargo-nextest 'exit 0'
	rm "$FAKE_BIN/cargo-llvm-cov"
	: >"$GATE_LOG"
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^cargo nextest run --workspace --all-features --locked --no-tests=warn --color=never$' "$GATE_LOG"
	run grep -q '^cargo llvm-cov ' "$GATE_LOG"
	[ "$status" -ne 0 ]
	rm "$FAKE_BIN/cargo-nextest"
	: >"$GATE_LOG"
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
	grep -q '^ruff format --check scripts$' "$GATE_LOG"
	[ "$(line_of '^ruff format --check scripts$')" -lt "$(line_of '^cargo clippy ')" ]
	: >"$GATE_LOG"
	rm "$FAKE_BIN/ruff"
	run gate "$repository"
	[ "$status" -eq 0 ]
	run grep -q '^ruff ' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify runs the semver check after the tests and the MSRV build and before the doc tests, and allows a major change while the version is already released" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	[[ "$output" == *"SUCCESS] semver"* ]]
	[[ "$output" == *"ownserp-core 1.0.0 is already released, so the semver check allows a major change until scripts/release.sh prepare sets the next version"* ]]
	grep -q '^cargo semver-checks check-release --package ownserp-core --color never --baseline-version 1.0.0 --release-type major$' "$GATE_LOG"
	[ "$(line_of '^cargo llvm-cov nextest ')" -lt "$(line_of '^toolchain 1.89 cargo check ')" ]
	[ "$(line_of '^toolchain 1.89 cargo check ')" -lt "$(line_of '^cargo semver-checks ')" ]
	[ "$(line_of '^cargo semver-checks ')" -lt "$(line_of '^cargo test .*--doc$')" ]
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
	run grep -q '^cargo test .*--doc$' "$GATE_LOG"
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
	REAL_GIT="$(program_path git)"
	export REAL_GIT
	fake_tool git '[ "$1" = tag ] || exec "$REAL_GIT" "$@"
[ -z "${FAKE_TAG:-}" ] || echo "$FAKE_TAG"'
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

@test "verify refuses a python3, jq, or cargo-nextest older than its floor" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	FAKE_PYTHON_VERSION="Python 3.10.14" run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"python3 3.11 or newer is required, found 3.10.14"* ]]
	FAKE_JQ_VERSION="jq-1.5" run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"jq 1.6 or newer is required, found 1.5"* ]]
	FAKE_NEXTEST_VERSION="0.9.100" run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"cargo-nextest 0.9.150 or newer is required, found 0.9.100"* ]]
	run grep -q '^cargo clippy ' "$GATE_LOG"
	[ "$status" -ne 0 ]
}

@test "verify turns incremental compiling off for the cargo steps" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	CARGO_INCREMENTAL=1 run gate "$repository"
	[ "$status" -eq 0 ]
	grep -qx 'incremental 0' "$GATE_LOG"
}

@test "verify runs the tests under umask 022, so a test file is never writable by the group" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	umask 002
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -qx 'umask 0022' "$GATE_LOG"
}

@test "verify runs each Bats file on its own and checks the Bats files with shfmt" {
	local repository count
	repository="$(gate_repository)"
	fake_gate_tools
	run gate "$repository"
	[ "$status" -eq 0 ]
	count="$(find "$repository/scripts/tests" -name '*.bats' | wc -l)"
	[ "$count" -gt 1 ]
	[ "$(grep -c '^bats scripts/tests/[a-z-]*\.bats$' "$GATE_LOG")" -eq "$count" ]
	grep -q '^shfmt -ln bats -d scripts/tests/.*\.bats$' "$GATE_LOG"
	grep -q '^shfmt -d scripts/doctor\.sh .*scripts/tasks/.*\.sh .*scripts/tests/helpers.bash .githooks/pre-commit .githooks/pre-push$' "$GATE_LOG"
}

@test "verify fails the shell tests when one Bats file fails and shows its output" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	fake_tool bats 'echo "bats $*" >>"$GATE_LOG"
case "$1" in *smoke.bats) echo "not ok 1 the smoke file broke"; exit 1 ;; esac'
	run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"FAILED] shell tests"* ]]
	[[ "$output" == *"not ok 1 the smoke file broke"* ]]
}

@test "verify gives every step an empty stdin and prints how long each step took" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	fake_tool shellcheck 'if read -r line; then echo "stdin $line" >>"$GATE_LOG"; fi'
	run gate "$repository" <<<"leaked"
	[ "$status" -eq 0 ]
	run grep -q '^stdin ' "$GATE_LOG"
	[ "$status" -ne 0 ]
	run gate "$repository" --fresh
	[[ "$output" =~ \[SUCCESS\]\ shellcheck\ \([0-9]+s\) ]]
	[[ "$output" =~ \[SUCCESS\]\ docs\ \([0-9]+s\) ]]
}

@test "verify removes the earlier pass record when a run starts, so a failed run leaves none" {
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	printf '%s %s strict\n' "$(git -C "$repository" rev-parse 'HEAD^{tree}')" "$(date +%s)" >"$repository/.git/ownserp-gate-passed"
	FAKE_CARGO_FAILS_ON=clippy run gate "$repository"
	[ "$status" -eq 1 ]
	[ ! -e "$repository/.git/ownserp-gate-passed" ]
}

@test "verify records a clean pass as plain or strict, and none for uncommitted changes, a change during the gate, or a skip" {
	local repository tree mode
	repository="$(gate_git_repository)"
	fake_gate_tools
	run gate "$repository"
	[ "$status" -eq 0 ]
	read -r tree _ mode <"$repository/.git/ownserp-gate-passed"
	[ "$tree" = "$(git -C "$repository" rev-parse 'HEAD^{tree}')" ]
	[ "$mode" = plain ]
	run gate "$repository" --strict
	[ "$status" -eq 0 ]
	read -r _ _ mode <"$repository/.git/ownserp-gate-passed"
	[ "$mode" = strict ]

	: >"$repository/not-committed"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"the tree has uncommitted changes; commit them, then run the gate again"* ]]
	[ ! -e "$repository/.git/ownserp-gate-passed" ]
	rm "$repository/not-committed"

	FAKE_DOC_WRITES=1 run gate "$repository" --fresh
	[ "$status" -eq 0 ]
	[[ "$output" == *"the tree changed during the gate"* ]]
	[ ! -e "$repository/.git/ownserp-gate-passed" ]
	rm "$repository/written-during-the-gate"

	rm "$FAKE_BIN/ruff"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"no pass is recorded because checks were skipped"* ]]
	[ ! -e "$repository/.git/ownserp-gate-passed" ]
}

@test "verify sweeps staged gate records older than an hour and keeps newer ones" {
	local repository record
	repository="$(gate_git_repository)"
	fake_gate_tools
	record="$repository/.git/ownserp-gate-passed"
	: >"$record.AbCdEf"
	touch -t 202001010000 "$record.AbCdEf"
	: >"$record.ZyXwVu"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[ ! -e "$record.AbCdEf" ]
	[ -e "$record.ZyXwVu" ]
	[ -e "$record" ]
}

@test "verify reports a gate record it cannot write before it says the gate passed" {
	[ "$(id -u)" -ne 0 ] || skip "root can write into a read-only folder"
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	mkdir "$repository/.git/gate-cache"
	chmod 500 "$repository/.git"
	run gate "$repository"
	chmod 755 "$repository/.git"
	[ "$status" -eq 1 ]
	[[ "$output" == *"cannot write the gate pass record $repository/.git/ownserp-gate-passed; give this user write access to its folder"* ]]
	[[ "$output" != *"gate passed"* ]]
}

slow_step_runs() {
	grep -c '^cargo llvm-cov nextest ' "$GATE_LOG"
}

@test "verify does not run a slow step again when nothing it reads has changed" {
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	run gate "$repository"
	[ "$status" -eq 0 ]
	run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"tests and coverage (not run again: nothing it reads changed since it passed)"* ]]
	[[ "$output" == *"shell tests (not run again"* ]]
	[[ "$output" == *"lint (not run again"* ]]
	[[ "$output" == *"msrv (not run again"* ]]
	[[ "$output" == *"doc tests (not run again"* ]]
	[[ "$output" == *"docs (not run again"* ]]
	[[ "$output" == *"SUCCESS] semver ("* ]]
	[ "$(slow_step_runs)" -eq 1 ]
	[ "$(grep -c '^cargo clippy ' "$GATE_LOG")" -eq 1 ]
	[ -e "$repository/.git/ownserp-gate-passed" ]
}

@test "verify keeps a pass through a documentation edit and drops it for a source edit or a doc a test reads" {
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	run gate "$repository"
	mkdir -p "$repository/docs" "$repository/crates/core/src"
	printf 'a guide\n' >"$repository/docs/README.md"
	commit_all "$repository" guide
	run gate "$repository"
	[ "$status" -eq 0 ]
	[ "$(slow_step_runs)" -eq 1 ]
	printf 'fn main() {}\n' >"$repository/crates/core/src/lib.rs"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[ "$(slow_step_runs)" -eq 2 ]
	printf 'a tool\n' >"$repository/docs/tools.md"
	run gate "$repository"
	[ "$(slow_step_runs)" -eq 3 ]
}

@test "verify runs the steps that use a tool again when its version changes" {
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	run gate "$repository"
	[ "$status" -eq 0 ]
	FAKE_NEXTEST_VERSION=0.9.151 run gate "$repository"
	[ "$status" -eq 0 ]
	[ "$(slow_step_runs)" -eq 2 ]
	[[ "$output" == *"shell tests (not run again"* ]]
	FAKE_NEXTEST_VERSION=0.9.151 FAKE_PYTHON_VERSION="Python 3.13.1" run gate "$repository"
	[ "$status" -eq 0 ]
	[ "$(slow_step_runs)" -eq 2 ]
	[[ "$output" == *"SUCCESS] shell tests ("* ]]
	FAKE_NEXTEST_VERSION=0.9.151 FAKE_PYTHON_VERSION="Python 3.13.1" FAKE_GITLEAKS_VERSION=8.25.0 run gate "$repository"
	[ "$status" -eq 0 ]
	[ "$(slow_step_runs)" -eq 2 ]
	[[ "$output" == *"SUCCESS] shell tests ("* ]]
}

@test "the gate cache writes nothing on a dry run and reads a damaged pass record as empty" {
	local repository="$BATS_TEST_TMPDIR/runner"
	mkdir -p "$repository"
	printf 'one\n' >"$repository/input"
	git -C "$repository" init -q
	cd "$repository"
	run python3 -B "$REPO/scripts/tasks/gate_cache.py" --name demo --inputs '^input$' --dry-run -- true
	[ "$status" -eq 0 ]
	[ ! -e "$repository/.git/gate-cache" ]
	run python3 -B "$REPO/scripts/tasks/gate_cache.py" --name demo --inputs '^input$' -- true
	[ "$status" -eq 0 ]
	local damaged
	for damaged in 'not json' '[1]' '{"version":1,"passes":[1]}' '{"version":1,"passes":{"step":1}}'; do
		printf '%s' "$damaged" >"$repository/.git/gate-cache/demo.json"
		run python3 -B "$REPO/scripts/tasks/gate_cache.py" --name demo --inputs '^input$' -- echo ran
		[ "$status" -eq 0 ]
		[[ "$output" == *"0 of 1 passed before"* ]]
		[[ "$output" == *ran* ]]
	done
}

@test "the gate cache runs a step again when a file it reads stops being executable" {
	local repository="$BATS_TEST_TMPDIR/runner"
	mkdir -p "$repository"
	printf '#!/bin/sh\n' >"$repository/input"
	chmod 755 "$repository/input"
	git -C "$repository" init -q
	cd "$repository"
	run python3 -B "$REPO/scripts/tasks/gate_cache.py" --name demo --inputs '^input$' -- true
	[ "$status" -eq 0 ]
	run python3 -B "$REPO/scripts/tasks/gate_cache.py" --name demo --inputs '^input$' --dry-run -- true
	[[ "$output" == *"1 of 1 passed before"* ]]
	chmod 644 "$repository/input"
	run python3 -B "$REPO/scripts/tasks/gate_cache.py" --name demo --inputs '^input$' --dry-run -- true
	[[ "$output" == *"0 of 1 passed before"* ]]
}

@test "verify runs only the Bats file that changed" {
	local repository count
	repository="$(gate_git_repository)"
	fake_gate_tools
	run gate "$repository"
	[ "$status" -eq 0 ]
	count="$(grep -c '^bats scripts/' "$GATE_LOG")"
	printf '\n' >>"$repository/scripts/tests/lib.bats"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[ "$(grep -c '^bats scripts/' "$GATE_LOG")" -eq "$((count + 1))" ]
	[ "$(tail -n +1 "$GATE_LOG" | grep -c '^bats scripts/tests/lib\.bats$')" -eq 2 ]
}

@test "verify runs a Bats file again when it skipped a test" {
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	fake_tool bats 'echo "bats $*" >>"$GATE_LOG"
case "$1" in *lib.bats) echo "ok 1 a test # skip no tool" ;; esac'
	run gate "$repository"
	[ "$status" -eq 0 ]
	run gate "$repository"
	[ "$status" -eq 0 ]
	[ "$(grep -c '^bats scripts/tests/lib\.bats$' "$GATE_LOG")" -eq 2 ]
	[ "$(grep -c '^bats scripts/tests/npm\.bats$' "$GATE_LOG")" -eq 1 ]
}

@test "verify lints only the crate that changed, and both when the crate they share changed" {
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	mkdir -p "$repository/crates/app/src" "$repository/crates/core/src"
	printf 'fn main() {}\n' >"$repository/crates/app/src/main.rs"
	printf 'pub fn one() {}\n' >"$repository/crates/core/src/lib.rs"
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^cargo clippy --workspace ' "$GATE_LOG"
	printf 'fn main() { one() }\n' >"$repository/crates/app/src/main.rs"
	run gate "$repository"
	[ "$status" -eq 0 ]
	grep -q '^cargo clippy -p ownserp --all-targets ' "$GATE_LOG"
	printf 'pub fn two() {}\n' >"$repository/crates/core/src/lib.rs"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[ "$(grep -c '^cargo clippy --workspace ' "$GATE_LOG")" -eq 2 ]
}

@test "verify prints the test count of a run, and prints it again for a pass it reuses" {
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	fake_tool cargo-llvm-cov 'exit 0'
	sed -i.bak 's/^\[ "$1" != llvm-cov \] || echo "build-dir/[ "$1" != llvm-cov ] || printf "\\033[1m     Summary\\033[0m [   1.0s] 12 tests run: 12 passed, 1 skipped\\n"\n&/' "$FAKE_BIN/cargo"
	run gate "$repository"
	[ "$status" -eq 0 ]
	[ "$(grep -c '^     Summary \[   1.0s\] 12 tests run: 12 passed, 1 skipped$' <<<"$output")" -eq 1 ]
	run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"tests and coverage (not run again"* ]]
	[ "$(grep -c '^     Summary \[   1.0s\] 12 tests run: 12 passed, 1 skipped$' <<<"$output")" -eq 1 ]
}

@test "verify takes the strict mode of the dev kit" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	rm "$FAKE_BIN/ruff"
	DEVKIT_STRICT=1 run gate "$repository"
	[ "$status" -eq 1 ]
	[[ "$output" == *"ruff was skipped"* ]]
	DEVKIT_STRICT=0 run gate "$repository"
	[ "$status" -eq 0 ]
}

@test "verify --fresh runs every step again" {
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	run gate "$repository"
	run gate "$repository" --fresh
	[ "$status" -eq 0 ]
	[[ "$output" != *"not run again"* ]]
	[ "$(slow_step_runs)" -eq 2 ]
}

@test "verify repeats only the failed step and the ones after it" {
	local repository
	repository="$(gate_git_repository)"
	fake_gate_tools
	FAKE_CARGO_FAILS_ON=doc run gate "$repository"
	[ "$status" -eq 1 ]
	run gate "$repository"
	[ "$status" -eq 0 ]
	[[ "$output" == *"tests and coverage (not run again"* ]]
	[[ "$output" == *"SUCCESS] docs ("* ]]
	[ "$(slow_step_runs)" -eq 1 ]
}

@test "verify names the step a termination signal stopped, removes its temp folder, and dies by that signal" {
	local repository pid status=0
	repository="$(gate_repository)"
	fake_gate_tools
	export STEP_STARTED="$BATS_TEST_TMPDIR/step-started" STEP_RELEASE="$BATS_TEST_TMPDIR/step-release"
	fake_tool shellcheck "$(held_step)"
	link_tools "$BATS_TEST_TMPDIR/bare" sleep
	PATH="$FAKE_BIN:$BATS_TEST_TMPDIR/bare" TMPDIR="$BATS_TEST_TMPDIR/tmp" "$BASH" "$repository/scripts/tasks/verify.sh" >"$BATS_TEST_TMPDIR/run.log" 2>&1 3>&- &
	pid=$!
	wait_for_file "$STEP_STARTED" || {
		kill "$pid"
		false
	}
	[ -n "$(ls -A "$BATS_TEST_TMPDIR/tmp")" ]
	kill -TERM "$pid"
	: >"$STEP_RELEASE"
	wait "$pid" || status=$?
	[ "$status" -eq 143 ]
	grep -qF "[FAILED] interrupted during: shellcheck" "$BATS_TEST_TMPDIR/run.log"
	[ -z "$(ls -A "$BATS_TEST_TMPDIR/tmp")" ]
}

@test "verify removes the raw coverage files when the tests under coverage fail, and the builds stay" {
	local repository
	repository="$(gate_repository)"
	fake_gate_tools
	cp "$REPO/scripts/tasks/clean-build-data.py" "$repository/scripts/tasks/"
	fake_tool python3 '[ "$1" != --version ] || { echo "Python 3.12.4"; exit 0; }
case "$1" in *clean-build-data.py | */gate_cache.py) exec "$REAL_PYTHON" "$@" ;; esac'
	mkdir -p "$repository/target/llvm-cov-target" "$repository/target/abandoned"
	: >"$repository/target/llvm-cov-target/ownserp-1.profraw"
	touch -t 202001010000 "$repository/target/abandoned"
	FAKE_COVERAGE_FAILS=1 run gate "$repository" --build-limit-gb off
	[ "$status" -eq 1 ]
	[ ! -e "$repository/target/llvm-cov-target/ownserp-1.profraw" ]
	[ -e "$repository/target/abandoned" ]
	run gate "$repository"
	[ "$status" -eq 0 ]
	[ ! -e "$repository/target/abandoned" ]
}
