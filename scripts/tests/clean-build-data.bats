#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

setup() {
	unset DEVKIT_VERB GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR
	export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
	SANDBOX="$BATS_TEST_TMPDIR/project"
	mkdir -p "$SANDBOX/scripts/tasks" "$SANDBOX/target/debug"
	cp "$BATS_TEST_DIRNAME/../tasks/clean-build-data.py" "$SANDBOX/scripts/tasks/"
	printf '[workspace]\n' >"$SANDBOX/Cargo.toml"
	printf '[[package]]\nname = "demo"\nversion = "1.0.0"\n' >"$SANDBOX/Cargo.lock"
	: >"$SANDBOX/target/debug/.cargo-lock"
	RAW="$SANDBOX/target/llvm-cov-target/demo-1.profraw"
	mkdir -p "${RAW%/*}"
	printf 'raw' >"$RAW"
	build_unit 1111111111111111 202001010000
	build_unit 2222222222222222
	OLD_BUILD="$SANDBOX/target/debug/build/demo/1111111111111111"
	NEW_BUILD="$SANDBOX/target/debug/build/demo/2222222222222222"
}

build_unit() {
	local folder="$SANDBOX/target/debug/build/demo/$1"
	mkdir -p "$folder/fingerprint" "$folder/out"
	printf '{"rustc":1,"deps":[]}' >"$folder/fingerprint/lib-demo.json"
	printf '%s' "$1" >"$folder/fingerprint/lib-demo"
	printf 'object' >"$folder/out/libdemo.rlib"
	[[ -z "${2:-}" ]] || touch -t "$2" "$folder"/*/*
}

clean() {
	python3 "$SANDBOX/scripts/tasks/clean-build-data.py" "$@"
}

@test "the cleaning removes old builds and raw coverage files, keeps the newest build, and says so in one line" {
	run --separate-stderr clean --limit-gb 1
	[ "$status" -eq 0 ]
	[ ! -e "$OLD_BUILD" ]
	[ ! -e "$RAW" ]
	[ -e "$NEW_BUILD/out/libdemo.rlib" ]
	[ -z "$output" ]
	[[ "$stderr" == "[SUCCESS] cleaned target/: raw coverage files "*", old builds "*" before, "*" now" ]]
	run --separate-stderr clean --limit-gb 1
	[[ "$stderr" == "[INFO] nothing old to clean; target/ holds "* ]]
}

@test "the cleaning finishes what an interrupted cleaning and an interrupted build left" {
	rm -r "$OLD_BUILD/fingerprint"
	touch "$OLD_BUILD/out/libdemo.rlib"
	run clean
	[ "$status" -eq 0 ]
	[ ! -e "$OLD_BUILD" ]
	[ -e "$NEW_BUILD" ]
}

@test "the cleaning leaves the builds alone while a build of this project holds the lock of cargo" {
	exec 8<>"$SANDBOX/target/debug/.cargo-lock"
	python3 -c 'import fcntl; fcntl.flock(8, fcntl.LOCK_EX)'
	run clean --everything 8>&-
	[ "$status" -eq 0 ]
	[[ "$output" == *"[WARNING] a build of this project is running, so the old builds stay until the next run"* ]]
	[ -e "$OLD_BUILD" ]
	[ -e "$NEW_BUILD" ]
	exec 8>&-
	run clean
	[ ! -e "$OLD_BUILD" ]
}

@test "the cleaning touches no folder outside the repository, not through a link and not through a variable" {
	local outside="$BATS_TEST_TMPDIR/outside"
	mkdir -p "$outside"
	printf 'keep' >"$outside/keep.profraw"
	touch -t 202001010000 "$outside/keep.profraw"
	ln -s "$outside" "$SANDBOX/target/debug/incremental"
	ln -s "$outside" "$SANDBOX/target/tmp"
	run clean --limit-gb 0
	[ "$status" -eq 0 ]
	run clean --everything
	[ "$status" -eq 0 ]
	[ -e "$outside/keep.profraw" ]
	CARGO_TARGET_DIR="$outside" run clean --everything
	[ "$status" -eq 0 ]
	[[ "$output" == *"CARGO_TARGET_DIR names another folder, so no build data was cleaned"* ]]
	[ -e "$outside/keep.profraw" ]
	rm -r "$SANDBOX/target"
	ln -s "$outside" "$SANDBOX/target"
	run clean --everything
	[ "$status" -eq 0 ]
	[[ "$output" == *"target is a link, so it is left alone"* ]]
	[ -e "$outside/keep.profraw" ]
}

@test "a dry run of the cleaning changes nothing" {
	local before
	before="$(find "$SANDBOX" | sort)"
	run --separate-stderr clean --dry-run --limit-gb 0
	[ "$status" -eq 0 ]
	[[ "$stderr" == "[INFO] would clean raw coverage files "*", old builds "* ]]
	[ "$(find "$SANDBOX" | sort)" = "$before" ]
}
