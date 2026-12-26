#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"
source "$REPO/scripts/tasks/lib.sh"
require_bash 4.4
shopt -s inherit_errexit

STEP="startup"
STRICT="${DEVKIT_STRICT:-0}"
FRESH=0
BUILD_LIMIT_GB="$DEFAULT_BUILD_LIMIT_GB"
COVERAGE_FLOOR=80
SHELL_TEST_JOBS=4
CHECK_OUTPUT=""
FAILED_LOG="$REPO/target/verify-failed.log"

usage() {
	cat <<'USAGE'
Usage: scripts/verify.sh [--strict] [-- --fresh --build-limit-gb <n|off>]

Run the local quality gate. The cheap checks run first so a mistake fails in
seconds: shell syntax, ShellCheck, shell tests, shfmt over the scripts and the
Bats files, ruff and its format check, cargo fmt, version stamps, suppression
dates, unused dependencies, secret scans, advisories and policy. Then come
clippy, the tests with the coverage floor in one run, the MSRV build, the
semver check of ownserp-core against its last crates.io release, doc tests,
and docs. Without cargo-llvm-cov the tests run alone through cargo-nextest or
cargo test. While the manifest version still equals the crates.io release, the
semver check runs with --release-type major; once scripts/release.sh prepare
sets the next version, an unplanned break fails.

The gate needs python3 3.11 or newer, jq 1.6 or newer, gitleaks 8.19.0 or
newer, and, when it is installed, cargo-nextest 0.9.150 or newer.

A slow step goes through scripts/tasks/gate_cache.py, which runs only what has
not passed on the same inputs in the last 24 hours. Shell tests are kept per
Bats file; clippy, the MSRV build, and the docs per crate; the tests and the doc
tests as one step each. The passes are kept in .git/gate-cache. The cheap
checks, the secret scans, the advisories, and the semver check run every time.

  --strict                fail on a skipped check
  --fresh                 run every step, also one that passed before;
                          GATE_FRESH=1 does the same
  --build-limit-gb <n|off>
                          drop the oldest builds until target/ is this many GB
                          (default 60), or off to leave the build data alone
  -h, --help              show this

A failing step prints its last 40 lines and keeps the full output in
target/verify-failed.log. Every run removes the earlier pass record and the
earlier failure log when it starts. A pass with no skipped check, a clean
tree, and no change during the run is recorded as "<tree> <epoch> strict|plain"
in .git/ownserp-gate-passed. scripts/rehearse.sh and scripts/release.sh tag need
a strict pass for the same tree, and the pre-push hook reuses a strict or plain
one.

Before the cargo steps and after a pass, target/ is cleaned of builds that newer
ones replaced, files of earlier versions, and the oldest builds over the limit.
The raw coverage files go at the end of every run, also a failed or stopped one.
Incremental compiling is off, so it does not pile up.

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
	--fresh)
		FRESH=1
		shift
		;;
	--build-limit-gb)
		[[ $# -ge 2 ]] || usage_error "--build-limit-gb needs a whole number of gigabytes or off"
		BUILD_LIMIT_GB="$2"
		require_build_limit "$BUILD_LIMIT_GB"
		shift 2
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

GATE_TEMP_DIRECTORY="$(mktemp -d)"
LOG="$GATE_TEMP_DIRECTORY/step.log"
STAGED_RECORD=""

cleanup() {
	[[ -z "$STAGED_RECORD" ]] || rm -f -- "$STAGED_RECORD"
	rm -rf -- "$GATE_TEMP_DIRECTORY"
	clean_build_data "$REPO" --coverage-only
}

clean_old_builds() {
	[[ "$BUILD_LIMIT_GB" == off ]] || clean_build_data "$REPO" --limit-gb "$BUILD_LIMIT_GB"
}

on_signal() {
	log_line FAILED "interrupted during: $STEP"
	cleanup
	trap - INT TERM EXIT
	kill -s "$1" "$$"
}
trap 'on_signal INT' INT
trap 'on_signal TERM' TERM
trap cleanup EXIT

run_check() {
	STEP="$1"
	local hint="$2" started="$SECONDS"
	shift 2
	if ! "$@" >"$LOG" 2>&1 </dev/null; then
		log_line FAILED "$STEP"
		tail -n 40 "$LOG" >&2
		keep_log "$LOG" "$FAILED_LOG"
		die "$hint"
	fi
	CHECK_OUTPUT="$(<"$LOG")"
	log_line SUCCESS "$STEP ($((SECONDS - started))s)"
}

GATE_RUNNER=(python3 "$REPO/scripts/tasks/gate_cache.py" --max-age-days 1)
[[ $FRESH -eq 0 ]] || GATE_RUNNER+=(--fresh)
STEP_RAN=0
SUMMARY_DIRECTORY=""

step_is_pending() {
	local report
	report="$("${GATE_RUNNER[@]}" --dry-run "$@" 2>&1 </dev/null)" || die "the gate cache could not tell what has to run: $report"
	[[ "$report" != *"so 0 run now"* ]]
}

run_cached_check() {
	local name="$1" hint="$2"
	shift 2
	STEP_RAN=0
	if ! step_is_pending --name "$name" "$@"; then
		log_line SUCCESS "$name (not run again: nothing it reads changed since it passed)"
		return 0
	fi
	STEP_RAN=1
	run_check "$name" "$hint" "${GATE_RUNNER[@]}" --name "$name" "$@"
}

show_test_summary() {
	local saved="$SUMMARY_DIRECTORY/${1// /-}.summary" summary="$GATE_TEMP_DIRECTORY/summary"
	if [[ $STEP_RAN -eq 0 ]]; then
		cat -- "$saved" 2>/dev/null || true
		return 0
	fi
	sed $'s/\x1b\\[[0-9;]*[A-Za-z]//g' -- "$LOG" | grep -E '^[[:space:]]*Summary \[|^test result: ok\.' >"$summary" || true
	cat -- "$summary"
	[[ -n "$SUMMARY_DIRECTORY" ]] || return 0
	mkdir -p -- "$SUMMARY_DIRECTORY" 2>/dev/null && cp -- "$summary" "$saved" 2>/dev/null || true
}

run_cached_tests() {
	run_cached_check "$@"
	show_test_summary "$1"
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
	local baseline tag started
	local -a semver=(cargo semver-checks check-release --package ownserp-core --color never)
	if ! command -v cargo-semver-checks >/dev/null 2>&1; then
		skip_check "semver" "cargo-semver-checks is not installed, so the public API check was skipped; $(install_hint cargo-semver-checks)"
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
		log_line INFO "ownserp-core $VERSION is already released, so the semver check allows a major change until scripts/release.sh prepare sets the next version"
		semver+=(--release-type major)
	fi
	STEP="semver"
	started="$SECONDS"
	if "${semver[@]}" >"$LOG" 2>&1 </dev/null; then
		log_line SUCCESS "$STEP ($((SECONDS - started))s)"
		return
	fi
	keep_log "$LOG" "$FAILED_LOG"
	if grep -q 'failed to update dependencies' "$LOG"; then
		skip_check "semver" "cargo-semver-checks could not resolve dependencies in its scratch project; the public API check did not run; see $FAILED_LOG"
		return
	fi
	log_line FAILED "$STEP"
	tail -n 40 "$LOG" >&2
	die "the public API of ownserp-core breaks semver against $baseline; restore the item, or ship the change in a major release"
}

START_TREE="$(git rev-parse 'HEAD^{tree}' 2>/dev/null || true)"
START_STATUS="$(git status --porcelain 2>/dev/null || true)"
GATE_RECORD="$(gate_record_path "$REPO" || true)"
rm -f -- "$FAILED_LOG" || die "cannot remove the old failure log $FAILED_LOG; remove it by hand, or give this user write access to target/"
if [[ -n "$GATE_RECORD" ]]; then
	rm -f -- "$GATE_RECORD" || die "cannot remove the earlier gate pass record $GATE_RECORD; remove it by hand"
	find "$(dirname -- "$GATE_RECORD")" -maxdepth 1 -type f -name "$(basename -- "$GATE_RECORD").??????" -mmin +60 -exec rm -f -- {} + 2>/dev/null || true
fi

SHELL_FILES=(scripts/*.sh scripts/tasks/*.sh scripts/tests/helpers.bash .githooks/pre-commit .githooks/pre-push)
BATS_FILES=(scripts/tests/*.bats)
check_shell_syntax "${SHELL_FILES[@]}"
log_line SUCCESS "shell syntax"

use_pinned_toolchain "$REPO" "runs the gate"

for tool in cargo jq python3 shellcheck shfmt cargo-audit cargo-deny cargo-machete gitleaks; do
	require_tool "$tool"
done
require_minimum_version gitleaks "$(gitleaks version 2>&1 </dev/null || true)"
PYTHON_REPORT="$(python3 --version 2>&1 </dev/null || true)"
require_minimum_version python3 "$PYTHON_REPORT"
JQ_REPORT="$(jq --version 2>&1 </dev/null || true)"
require_minimum_version jq "$JQ_REPORT"

export CARGO_INCREMENTAL=0
umask 022
clean_old_builds
VERSION="$(workspace_version "$REPO")"
MSRV="$(workspace_rust_version "$REPO")"
[[ "$MSRV" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] || die "could not read rust-version from Cargo.toml, got: $MSRV"

HAVE_NEXTEST=0
HAVE_COVERAGE=0
HAVE_BATS=0
HAVE_RUFF=0
HAVE_MSRV=0
MSRV_BIN=""
NEXTEST_REPORT=""
if command -v cargo-nextest >/dev/null 2>&1; then
	NEXTEST_REPORT="$(cargo nextest --version 2>&1 </dev/null || true)"
	require_minimum_version cargo-nextest "$NEXTEST_REPORT"
	HAVE_NEXTEST=1
fi
if command -v cargo-llvm-cov >/dev/null 2>&1; then
	HAVE_COVERAGE=1
else
	skip_check "coverage" "cargo-llvm-cov is not installed, so the coverage floor was skipped; $(install_hint cargo-llvm-cov)"
fi
if command -v bats >/dev/null 2>&1; then
	HAVE_BATS=1
else
	skip_check "shell tests" "bats is not installed, so the shell tests were skipped; $(install_hint bats)"
fi
if command -v ruff >/dev/null 2>&1; then
	HAVE_RUFF=1
else
	skip_check "ruff" "ruff is not installed, so the Python lint was skipped; $(install_hint ruff)"
fi
if MSRV_BIN="$(toolchain_bin "$MSRV")"; then
	HAVE_MSRV=1
else
	skip_check "msrv" "Rust $MSRV is not installed through rustup, so the MSRV check was skipped; run: rustup toolchain install $MSRV"
fi

SUMMARY_DIRECTORY="$(git rev-parse --git-path ownserp-test-summaries 2>/dev/null || true)"
[[ -z "$SUMMARY_DIRECTORY" ]] || SUMMARY_DIRECTORY="$(absolute_path "$SUMMARY_DIRECTORY" "$REPO")"

SHELL_TEST_OPTIONS=(
	--units files
	--shared '^(?!crates/|docs/|scripts/tests/[^/]*\.bats$)'
	--key-command "$(printf '%q' "$BASH") --version"
	--key-command 'bats --version'
	--key-command 'git --version'
	--key-command 'gitleaks version'
	--key-command 'jq --version'
	--key-command 'python3 --version'
)
SHELL_TEST_COMMAND=("$BASH" scripts/tasks/run-shell-tests.sh "$SHELL_TEST_JOBS" '{units}')
CARGO_OPTIONS=(--units cargo --env RUSTFLAGS)
TEST_OPTIONS=(--inputs '^(crates|skills)/|^docs/(configuration|operations|tools|troubleshooting)\.md$|^README\.md$' --env RUSTFLAGS --key-command 'rustc -vV')
DOC_TEST_OPTIONS=("${TEST_OPTIONS[@]}" --env RUSTDOCFLAGS)
if [[ $HAVE_NEXTEST -eq 1 ]]; then
	TEST_OPTIONS+=(--key-command 'cargo nextest --version')
fi
if [[ $HAVE_COVERAGE -eq 1 ]]; then
	TEST_OPTIONS+=(--key-command 'cargo llvm-cov --version')
fi

run_check "shellcheck" "fix the reported shell problem" shellcheck -x "${SHELL_FILES[@]}"
if [[ $HAVE_BATS -eq 1 ]]; then
	run_cached_check "shell tests" "fix the failing shell test" "${SHELL_TEST_OPTIONS[@]}" --match '^scripts/tests/.*\.bats$' --exclude '^scripts/tests/smoke\.bats$' -- "${SHELL_TEST_COMMAND[@]}"
	run_cached_check "shell tests (smoke)" "fix the failing shell test" "${SHELL_TEST_OPTIONS[@]}" --match '^scripts/tests/smoke\.bats$' --shared '^crates/ownserp-core/src/' -- "${SHELL_TEST_COMMAND[@]}"
fi
run_check "shfmt" "run: shfmt -w scripts .githooks" shfmt -d "${SHELL_FILES[@]}"
run_check "shfmt (bats)" "run: shfmt -ln bats -w scripts/tests" shfmt -ln bats -d "${BATS_FILES[@]}"
if [[ $HAVE_RUFF -eq 1 ]]; then
	run_check "ruff" "fix what ruff reported in the Python scripts under scripts" ruff check scripts
	run_check "ruff format" "run: ruff format scripts" ruff format --check scripts
fi
run_check "formatting" "run: cargo fmt --all" cargo fmt --all -- --check
STEP="version stamps"
verify_version_stamps "$REPO" "$VERSION"
log_line SUCCESS "version stamps"
run_check "suppression dates" "a deny.toml suppression is past its recheck date, or .cargo/audit.toml differs from it; see the message above" python3 scripts/tasks/check-suppressions.py
while IFS= read -r suppression_line; do
	if [[ "$suppression_line" == "WARNING: "* ]]; then
		warn "${suppression_line#WARNING: }"
	fi
done <<<"$CHECK_OUTPUT"
run_check "unused dependencies" "remove the dependency machete reports" cargo machete
run_check "secret scan" "gitleaks found a credential pattern in the tree, or could not scan" gitleaks dir . --redact --verbose --exit-code 1 --config .gitleaks-tree.toml
run_check "secret scan (history)" "gitleaks found a credential pattern in the commit history, or could not scan" gitleaks git --redact --verbose --exit-code 1 --config .gitleaks.toml
run_check "advisories" "a dependency advisory is open; see deny.toml" cargo audit --deny warnings
run_check "policy" "cargo deny failed" cargo deny check

run_cached_check "lint" "clippy found problems" "${CARGO_OPTIONS[@]}" -- cargo clippy '{packages}' --all-targets --all-features --locked --color=never -- -D warnings
if [[ $HAVE_COVERAGE -eq 1 ]]; then
	COVERAGE_RUNNER=()
	if [[ $HAVE_NEXTEST -eq 1 ]]; then
		COVERAGE_RUNNER=(nextest)
	fi
	COVERAGE_ENV=(env "CARGO_BUILD_BUILD_DIR=$REPO/target/llvm-cov-build")
	COVERAGE_TESTS=("${TEST_OPTIONS[@]}" -- "${COVERAGE_ENV[@]}" cargo llvm-cov "${COVERAGE_RUNNER[@]}" --workspace --all-features --locked --fail-under-lines "$COVERAGE_FLOOR" --summary-only)
	if step_is_pending --name "tests and coverage" "${COVERAGE_TESTS[@]}"; then
		run_check "coverage cleanup" "old coverage data could not be removed, so the coverage figure would be wrong" "${COVERAGE_ENV[@]}" cargo llvm-cov clean --workspace
	fi
	run_cached_tests "tests and coverage" "a test failed or ran too long, or line coverage is below the $COVERAGE_FLOOR percent floor; read the log, and add a test for the changed code only when the floor is the cause" "${COVERAGE_TESTS[@]}"
elif [[ $HAVE_NEXTEST -eq 1 ]]; then
	run_cached_tests "tests" "tests failed" "${CARGO_OPTIONS[@]}" --shared '^skills/' -- cargo nextest run '{packages}' --all-features --locked --no-tests=warn --color=never
else
	run_cached_tests "tests" "tests failed" "${CARGO_OPTIONS[@]}" --shared '^skills/' -- cargo test '{packages}' --all-features --locked --color=never
fi
if [[ $HAVE_MSRV -eq 1 ]]; then
	run_cached_check "msrv" "the declared minimum Rust version does not build; fix the code or raise rust-version" "${CARGO_OPTIONS[@]}" --ignore-argument '^PATH=' --key-command "$(printf '%q' "$MSRV_BIN/cargo") -V" -- env PATH="$MSRV_BIN:$PATH" cargo check '{packages}' --all-targets --all-features --locked --color=never
fi
check_semver
run_cached_check "doc tests" "doc tests failed" "${DOC_TEST_OPTIONS[@]}" -- cargo test --workspace --all-features --locked --doc
run_cached_check "docs" "the docs do not build" "${CARGO_OPTIONS[@]}" --env RUSTDOCFLAGS -- env RUSTDOCFLAGS="-D warnings" cargo doc '{packages}' --all-features --no-deps --locked

stage_gate_record() {
	local end_tree end_status verdict mode=plain
	if ((${#SKIPPED[@]})); then
		log_line INFO "no pass is recorded because checks were skipped"
		return 0
	fi
	end_tree="$(git rev-parse 'HEAD^{tree}' 2>/dev/null || true)"
	end_status="$(git status --porcelain 2>/dev/null || true)"
	verdict="$(gate_record_verdict "$START_TREE" "$START_STATUS" "$end_tree" "$end_status")"
	case "$verdict" in
	changed)
		log_line INFO "no pass is recorded because the tree changed during the gate"
		return 0
		;;
	uncommitted)
		log_line INFO "no pass is recorded because the tree has uncommitted changes; commit them, then run the gate again"
		return 0
		;;
	esac
	[[ $STRICT -eq 0 ]] || mode=strict
	STAGED_RECORD="$(mktemp "$GATE_RECORD.XXXXXX")" || die "cannot write the gate pass record $GATE_RECORD; give this user write access to its folder"
	printf '%s %s %s\n' "$end_tree" "$(date +%s)" "$mode" >"$STAGED_RECORD"
}

if [[ -n "$GATE_RECORD" ]]; then
	stage_gate_record
fi
if ((${#SKIPPED[@]})); then
	log_line WARNING "gate passed with skipped checks: ${SKIPPED[*]}"
else
	log_line SUCCESS "gate passed: $REPO"
fi
clean_old_builds
if [[ -n "$STAGED_RECORD" ]]; then
	mv -f -- "$STAGED_RECORD" "$GATE_RECORD" || die "cannot place the gate pass record at $GATE_RECORD; give this user write access to its folder"
	STAGED_RECORD=""
fi
