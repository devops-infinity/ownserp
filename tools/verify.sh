#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"
source "$REPO/tools/lib.sh"
require_bash 4.4
shopt -s inherit_errexit

STEP="startup"
STRICT=0
COVERAGE_FLOOR=80
CHECK_OUTPUT=""
FAILED_LOG="$REPO/target/verify-failed.log"
if [[ "${OWNSERP_STRICT_GATE:-0}" == "1" ]]; then
	STRICT=1
fi

usage() {
	cat <<'USAGE'
Usage: tools/verify.sh [--strict]

Run the local quality gate. The cheap checks run first so a mistake fails in
seconds: shell syntax, ShellCheck, shell tests, shfmt, ruff and its format
check, cargo fmt, version stamps, suppression dates, unused dependencies,
secret scans, advisories and policy. Then come check, clippy, tests, the MSRV
build, the semver check of ownserp-core against its last crates.io release,
coverage, doc tests, and docs. While the manifest version still equals that
release, the semver check runs with --release-type major; once
tools/release.sh --prepare sets the next version, an unplanned break fails.

  --strict    fail on a skipped check
  -h, --help  show this

Environment:
  OWNSERP_STRICT_GATE=1  the same as --strict; tools/release.sh sets it

A failing step prints its last 40 lines and keeps the full output in
target/verify-failed.log. Every run removes the earlier failure log when it
starts.

Exit codes:
  0      every check passed (skipped checks are listed in a warning)
  1      a check failed, or --strict found a skipped check
  2      the command line was wrong
  128+N  interrupted by signal N
USAGE
}

while [[ $# -gt 0 ]]; do
	case "$1" in
	--strict)
		STRICT=1
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		usage_error "unknown option: $1"
		;;
	esac
done

LOG="$(mktemp)"

on_signal() {
	log_line FAILED "interrupted during: $STEP"
	rm -f "$LOG"
	trap - INT TERM
	kill -s "$1" "$$"
}
trap 'on_signal INT' INT
trap 'on_signal TERM' TERM
trap 'rm -f "$LOG"' EXIT

run_check() {
	STEP="$1"
	local hint="$2"
	shift 2
	if ! "$@" >"$LOG" 2>&1; then
		log_line FAILED "$STEP"
		tail -n 40 "$LOG" >&2
		keep_log "$LOG" "$FAILED_LOG"
		die "$hint"
	fi
	CHECK_OUTPUT="$(<"$LOG")"
	log_line SUCCESS "$STEP"
}

SKIPPED=()
skip_check() {
	local name="$1" reason="$2"
	if [[ $STRICT -eq 1 ]]; then
		die "$name was skipped ($reason) and --strict needs every check to run"
	fi
	SKIPPED+=("$name")
	warn "$reason"
}

published_core_version() {
	local listing
	listing="$(cargo search ownserp-core --limit 1 --color=never 2>/dev/null)" || return 1
	awk -F'"' '$1 == "ownserp-core = " { print $2; exit }' <<<"$listing"
}

latest_release_tag() {
	command -v git >/dev/null 2>&1 || return 0
	git tag -l 'v[0-9]*' --sort=-v:refname 2>/dev/null | head -n 1
}

check_semver() {
	local baseline tag
	local -a semver=(cargo semver-checks check-release --package ownserp-core --color never)
	if ! command -v cargo-semver-checks >/dev/null 2>&1; then
		skip_check "semver" "cargo-semver-checks is not installed, so the public API check was skipped; run: cargo install --locked cargo-semver-checks"
		return 0
	fi
	if ! baseline="$(published_core_version)"; then
		skip_check "semver" "crates.io could not be reached for the ownserp-core baseline, so the public API check was skipped"
		return 0
	fi
	if [[ -n "$baseline" ]]; then
		semver+=(--baseline-version "$baseline")
	else
		tag="$(latest_release_tag)"
		if [[ -z "$tag" ]]; then
			skip_check "semver" "ownserp-core has no crates.io release and no v* tag to compare against, so the public API check was skipped"
			return 0
		fi
		semver+=(--baseline-rev "$tag")
		baseline="${tag#v}"
	fi
	if [[ "$baseline" == "$VERSION" ]]; then
		log_line INFO "ownserp-core $VERSION is already released, so the semver check allows a major change until tools/release.sh --prepare sets the next version"
		semver+=(--release-type major)
	fi
	STEP="semver"
	if "${semver[@]}" >"$LOG" 2>&1; then
		log_line SUCCESS "$STEP"
		return
	fi
	keep_log "$LOG" "$FAILED_LOG"
	if grep -q 'failed to update dependencies' "$LOG"; then
		skip_check "semver" "cargo-semver-checks could not resolve dependencies in its scratch project, usually because a release is newer than the min-publish-age rule; the public API check did not run and the age rule stays on; see $FAILED_LOG"
		return
	fi
	log_line FAILED "$STEP"
	tail -n 40 "$LOG" >&2
	die "the public API of ownserp-core breaks semver against $baseline; restore the item, or ship the change in a major release"
}

rm -f -- "$FAILED_LOG" || die "cannot remove the old failure log $FAILED_LOG; remove it by hand, or give this user write access to target/"

SHELL_FILES=(tools/*.sh tools/tests/helpers.bash .githooks/pre-commit .githooks/pre-push)
BATS_FILES=(tools/tests/*.bats)
check_shell_syntax "${SHELL_FILES[@]}"
log_line SUCCESS "shell syntax"

use_pinned_toolchain "$REPO" "runs the gate"

require_cargo
require_jq
require_tool python3 "run: brew install python"
require_tool shellcheck "run: brew install shellcheck"
require_tool shfmt "run: brew install shfmt"
for tool in cargo-audit cargo-deny cargo-machete; do
	require_tool "$tool" "run: cargo install --locked $tool, or brew install $tool"
done
require_tool gitleaks "run: brew install gitleaks"

VERSION="$(workspace_version "$REPO")"
MSRV="$(workspace_rust_version "$REPO")"
[[ "$MSRV" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] || die "could not read rust-version from Cargo.toml, got: $MSRV"

run_check "shellcheck" "fix the reported shell problem" shellcheck -x "${SHELL_FILES[@]}"
if command -v bats >/dev/null 2>&1; then
	run_check "shell tests" "fix the failing shell test" bats "${BATS_FILES[@]}"
else
	skip_check "shell tests" "bats is not installed, so the shell tests were skipped"
fi
run_check "shfmt" "run: shfmt -w tools" shfmt -d "${SHELL_FILES[@]}"
if command -v ruff >/dev/null 2>&1; then
	run_check "ruff" "fix what ruff reported in the Python scripts under tools" ruff check tools
	run_check "ruff format" "run: ruff format tools" ruff format --check tools
else
	skip_check "ruff" "ruff is not installed, so the Python lint was skipped; run: brew install ruff, or: uv tool install ruff"
fi
run_check "formatting" "run: cargo fmt --all" cargo fmt --all -- --check
STEP="version stamps"
verify_version_stamps "$REPO" "$VERSION"
log_line SUCCESS "version stamps"
run_check "suppression dates" "a deny.toml suppression is past its recheck date, or .cargo/audit.toml differs from it; see the message above" python3 tools/check-suppressions.py
while IFS= read -r suppression_line; do
	if [[ "$suppression_line" == "WARNING: "* ]]; then
		warn "${suppression_line#WARNING: }"
	fi
done <<<"$CHECK_OUTPUT"
run_check "unused dependencies" "remove the dependency machete reports" cargo machete
if gitleaks_has_dir_command; then
	TREE_SCAN=(gitleaks dir . --redact --exit-code 1 --config .gitleaks.toml)
	HISTORY_SCAN=(gitleaks git --redact --exit-code 1 --config .gitleaks.toml)
else
	TREE_SCAN=(gitleaks detect --source . --no-git --redact --exit-code 1 --config .gitleaks.toml)
	HISTORY_SCAN=(gitleaks detect --source . --redact --exit-code 1 --config .gitleaks.toml)
fi
run_check "secret scan" "a credential pattern is in the tree" "${TREE_SCAN[@]}"
run_check "secret scan (history)" "a credential pattern is in the commit history" "${HISTORY_SCAN[@]}"
run_check "advisories" "a dependency advisory is open; see deny.toml" cargo audit --deny warnings
run_check "policy" "cargo deny failed" cargo deny check

run_check "check" "cargo check failed" cargo check --workspace --all-targets --all-features --locked --color=never
run_check "lint" "clippy found problems" cargo clippy --workspace --all-targets --all-features --locked --color=never -- -D warnings
if command -v cargo-nextest >/dev/null 2>&1; then
	run_check "tests" "tests failed" cargo nextest run --workspace --all-features --locked --no-tests=warn --color=never
else
	run_check "tests" "tests failed" cargo test --workspace --all-features --locked --color=never
fi
if MSRV_BIN="$(toolchain_bin "$MSRV")"; then
	run_check "msrv" "the declared minimum Rust version does not build; fix the code or raise rust-version" env PATH="$MSRV_BIN:$PATH" cargo check --workspace --all-targets --all-features --locked --color=never
else
	skip_check "msrv" "Rust $MSRV is not installed through rustup, so the MSRV check was skipped; run: rustup toolchain install $MSRV"
fi
check_semver
if command -v cargo-llvm-cov >/dev/null 2>&1; then
	run_check "coverage" "line coverage is below the $COVERAGE_FLOOR percent floor, or the coverage run itself failed; read the log, and add a test for the changed code only when the floor is the cause" cargo llvm-cov --workspace --all-features --fail-under-lines "$COVERAGE_FLOOR" --summary-only
else
	skip_check "coverage" "cargo-llvm-cov is not installed, so the coverage floor was skipped"
fi
run_check "doc tests" "doc tests failed" cargo test --workspace --all-features --locked --doc
run_check "docs" "the docs do not build" env RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked

if ((${#SKIPPED[@]})); then
	log_line WARNING "gate passed with skipped checks: ${SKIPPED[*]}"
else
	log_line SUCCESS "gate passed: $REPO"
fi
