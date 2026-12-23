#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

load helpers

setup() {
	common_setup
	unset CARGO_TARGET_DIR
	RI_ROOT="$(cd "$BATS_TEST_TMPDIR" && pwd -P)/ri"
	export RI_ROOT
	mkdir -p "$RI_ROOT/scripts/tasks"
	cp "$REPO/scripts/tasks/lib.sh" "$REPO/scripts/tasks/install-lib.sh" "$REPO/scripts/tasks/reinstall.sh" "$REPO/scripts/tasks/clean-build-data.py" "$RI_ROOT/scripts/tasks/"
	printf '#!/bin/sh\necho "verify" >>"$CALL_LOG"\n' >"$RI_ROOT/scripts/tasks/verify.sh"
	chmod +x "$RI_ROOT/scripts/tasks/verify.sh"
	: >"$RI_ROOT/Cargo.toml"
	BUILD="$RI_ROOT/target"
	OLD=202001010000
	fake_cargo
}

fake_cargo() {
	fake_tool cargo 'echo "cargo $*" >>"$CALL_LOG"
target="${CARGO_TARGET_DIR:-$RI_ROOT/target}"
case "$1" in
metadata)
	if [ -n "${FAKE_BUILD_DIRECTORY:-}" ]; then
		printf "{\"target_directory\":\"%s\",\"build_directory\":\"%s\"}\n" "$target" "$FAKE_BUILD_DIRECTORY"
	else
		printf "{\"target_directory\":\"%s\"}\n" "$target"
	fi
	;;
build | auditable)
	[ -z "${FAKE_BUILD_EXIT:-}" ] || exit "$FAKE_BUILD_EXIT"
	profile=debug
	previous=
	for argument in "$@"; do
		[ "$argument" != "--release" ] || profile=release
		[ "$previous" != "--profile" ] || profile="$argument"
		previous="$argument"
	done
	mkdir -p "$target/$profile"
	printf "#!/bin/sh\nsleep \${FAKE_VERSION_SLEEP:-0}\necho ownserp 9.9.9\nexit ${FAKE_BINARY_EXIT:-0}\n" >"$target/$profile/ownserp"
	chmod "${FAKE_BINARY_MODE:-755}" "$target/$profile/ownserp"
	;;
esac'
	fake_tool pgrep 'exit 1'
}

reinstall_run() {
	PATH="$FAKE_BIN:$PATH" "$BASH" "$RI_ROOT/scripts/tasks/reinstall.sh" "$@"
}

age() {
	find "$@" -exec touch -t "$OLD" {} +
}

old_build() {
	mkdir -p "$BUILD/doc" "$BUILD/release"
	printf 'x\n' >"$BUILD/doc/old.html"
	printf 'x\n' >"$BUILD/release/fresh"
	age "$BUILD/doc"
}

@test "reinstall exits 2 on a bad stale-days value, a missing value, and an unknown option" {
	run --separate-stderr reinstall_run --stale-days abc
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"stale days must be a whole number, got: abc"* ]]
	run --separate-stderr reinstall_run --prune-only --stale-days abc
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"stale days must be a whole number, got: abc"* ]]
	run --separate-stderr reinstall_run --stale-days
	[ "$status" -eq 2 ]
	run --separate-stderr reinstall_run --dir
	[ "$status" -eq 2 ]
	run --separate-stderr reinstall_run --nonsense
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"Usage: scripts/install.sh reinstall"* ]]
	[ ! -e "$CALL_LOG" ]
	OWNSERP_STALE_DAYS=abc run reinstall_run --keep-build --dry-run
	[ "$status" -eq 0 ]
}

@test "prune-only drops a folder nothing touched for the stale days and keeps the fresh ones" {
	old_build
	run reinstall_run --prune-only --stale-days 99999
	[ "$status" -eq 0 ]
	[ -e "$BUILD/doc" ]
	run reinstall_run --prune-only
	[ "$status" -eq 0 ]
	[[ "$output" == *"cleaned target/: old builds"* ]]
	[ ! -e "$BUILD/doc" ]
	[ -e "$BUILD/release/fresh" ]
	run grep -q '^cargo build' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "reinstall leaves a target folder it cannot prove is inside the repository alone" {
	mkdir -p "$BATS_TEST_TMPDIR/elsewhere/debug"
	printf 'x\n' >"$BATS_TEST_TMPDIR/elsewhere/debug/file"
	age "$BATS_TEST_TMPDIR/elsewhere/debug"
	CARGO_TARGET_DIR="$BATS_TEST_TMPDIR/elsewhere" run reinstall_run --prune-only
	[ "$status" -eq 0 ]
	[[ "$output" == *"CARGO_TARGET_DIR names another folder, so no build data was cleaned"* ]]
	[ -d "$BATS_TEST_TMPDIR/elsewhere/debug" ]
}

@test "reinstall installs the binary from the target directory cargo reports, not from target/" {
	local custom="$RI_ROOT/custom-target" install="$BATS_TEST_TMPDIR/bin"
	mkdir -p "$custom/debug"
	printf 'x\n' >"$custom/debug/file"
	age "$custom/debug"
	CARGO_TARGET_DIR="$custom" run reinstall_run --skip-gate --dir "$install"
	[ "$status" -eq 0 ]
	[[ "$output" == *"installed ownserp 9.9.9 to $install/ownserp"* ]]
	[ -x "$install/ownserp" ]
	[ -x "$custom/release/ownserp" ]
	[ -e "$custom/debug" ]
	[ ! -e "$RI_ROOT/target" ]
	grep -q '^cargo metadata --no-deps --format-version 1$' "$CALL_LOG"
	grep -q '^cargo build --release --locked --bin ownserp$' "$CALL_LOG"
}

@test "reinstall installs the debug binary from the reported target directory" {
	local custom="$BATS_TEST_TMPDIR/outside-target" install="$BATS_TEST_TMPDIR/bin"
	CARGO_TARGET_DIR="$custom" run reinstall_run --skip-gate --debug --dir "$install"
	[ "$status" -eq 0 ]
	[ -x "$custom/debug/ownserp" ]
	[ -x "$install/ownserp" ]
	[[ "$output" == *"no running server uses an old ownserp"* ]]
}

@test "reinstall takes a relative install directory from the folder it was run in" {
	local caller="$BATS_TEST_TMPDIR/caller"
	mkdir -p "$caller"
	cd "$caller"
	run reinstall_run --skip-gate --keep-build --dir relative-bin
	[ "$status" -eq 0 ]
	[ -x "$caller/relative-bin/ownserp" ]
	[ ! -e "$RI_ROOT/relative-bin" ]
	OWNSERP_INSTALL_DIR=env-bin run reinstall_run --skip-gate --keep-build
	[ "$status" -eq 0 ]
	[ -x "$HOME/.local/bin/ownserp" ]
	[ ! -e "$caller/env-bin" ]
}

@test "reinstall runs the gate unless told to skip it, and builds only after it" {
	run reinstall_run --keep-build --dir "$BATS_TEST_TMPDIR/bin"
	[ "$status" -eq 0 ]
	[ "$(sed -n 2p "$CALL_LOG")" = "verify" ]
	[ "$(sed -n 3p "$CALL_LOG")" = "cargo build --release --locked --bin ownserp" ]
}

@test "reinstall removes its temp file when the copy fails" {
	[ "$(id -u)" -ne 0 ] || skip "root can read any file"
	local install="$BATS_TEST_TMPDIR/bin"
	FAKE_BINARY_MODE=111 run reinstall_run --skip-gate --keep-build --dir "$install"
	[ "$status" -ne 0 ]
	[ ! -e "$install/ownserp" ]
	[ -z "$(find "$install" -name '.ownserp.new.*')" ]
}

@test "reinstall exits 1 and keeps the installed binary when the build fails" {
	local install="$BATS_TEST_TMPDIR/bin"
	mkdir -p "$install"
	printf 'old\n' >"$install/ownserp"
	FAKE_BUILD_EXIT=101 run reinstall_run --skip-gate --keep-build --dir "$install"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the build failed, so $install/ownserp was not replaced"* ]]
	[ "$(<"$install/ownserp")" = "old" ]
}

@test "reinstall removes temp binaries an earlier killed run left and keeps fresh ones" {
	local install="$BATS_TEST_TMPDIR/bin"
	mkdir -p "$install"
	printf 'x\n' >"$install/.ownserp.new.killed"
	printf 'x\n' >"$install/.ownserp.new.running"
	age "$install/.ownserp.new.killed"
	run reinstall_run --skip-gate --keep-build --dir "$install"
	[ "$status" -eq 0 ]
	[ ! -e "$install/.ownserp.new.killed" ]
	[ -e "$install/.ownserp.new.running" ]
}

@test "reinstall reads a stale-days value with a leading zero as a decimal number" {
	local days
	for days in 08 010; do
		old_build
		run reinstall_run --prune-only --stale-days "$days"
		[ "$status" -eq 0 ]
		[ ! -e "$BUILD/doc" ]
	done
}

@test "reinstall keeps the installed binary and reports no success when the new one cannot run" {
	local install="$BATS_TEST_TMPDIR/bin"
	mkdir -p "$install"
	printf 'previous\n' >"$install/ownserp"
	FAKE_BINARY_EXIT=1 run reinstall_run --skip-gate --keep-build --dir "$install"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the new binary does not run, so $install/ownserp was left as it was: ownserp 9.9.9"* ]]
	[[ "$output" != *"[SUCCESS] installed"* ]]
	[ "$(<"$install/ownserp")" = "previous" ]
	[ -z "$(find "$install" -name '.ownserp.new.*')" ]
}

@test "reinstall refuses a build that produced no binary" {
	printf '#!/bin/sh\necho "cargo $*" >>"$CALL_LOG"\ncase "$1" in metadata) printf "{\\"target_directory\\":\\"%%s\\"}\\n" "$RI_ROOT/target" ;; esac\n' >"$FAKE_BIN/cargo"
	run reinstall_run --skip-gate --keep-build --dir "$BATS_TEST_TMPDIR/bin"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the build did not produce $RI_ROOT/target/release/ownserp"* ]]
}

@test "reinstall --dist builds the dist profile with cargo auditable and installs it" {
	local install="$BATS_TEST_TMPDIR/bin"
	fake_tool cargo-auditable 'exit 0'
	run reinstall_run --dist --skip-gate --keep-build --dir "$install"
	[ "$status" -eq 0 ]
	grep -qx 'cargo auditable build --profile dist --locked --bin ownserp' "$CALL_LOG"
	[ -x "$BUILD/dist/ownserp" ]
	[ -x "$install/ownserp" ]
}

@test "reinstall --dist stops before the gate when cargo-auditable is missing, and prune-only does not need it" {
	local bare="$BATS_TEST_TMPDIR/bare"
	link_tools "$bare" awk date dirname find git head jq python3 sed sort stat
	PATH="$FAKE_BIN:$bare" run "$BASH" "$RI_ROOT/scripts/tasks/reinstall.sh" --dist
	[ "$status" -eq 1 ]
	[[ "$output" == *"cargo-auditable is not installed; run: cargo install --locked cargo-auditable"* ]]
	[ ! -e "$CALL_LOG" ]
	PATH="$FAKE_BIN:$bare" run "$BASH" "$RI_ROOT/scripts/tasks/reinstall.sh" --dist --prune-only
	[ "$status" -eq 0 ]
}

@test "reinstall refuses --debug together with --dist" {
	local first second
	for first in --debug --dist; do
		second=--dist
		[ "$first" = --debug ] || second=--debug
		run --separate-stderr reinstall_run "$first" "$second"
		[ "$status" -eq 2 ]
		[[ "$stderr" == *"choose one of --debug or --dist"* ]]
	done
	[ ! -e "$CALL_LOG" ]
}

@test "reinstall builds with the toolchain that rust-toolchain.toml pins" {
	local pinned="$BATS_TEST_TMPDIR/pinned"
	mkdir -p "$pinned"
	printf '[toolchain]\nchannel = "9.9.9"\n' >"$RI_ROOT/rust-toolchain.toml"
	printf '#!/bin/sh\necho "pinned cargo $1" >>"$CALL_LOG"\nexec "%s/cargo" "$@"\n' "$FAKE_BIN" >"$pinned/cargo"
	chmod +x "$pinned/cargo"
	fake_tool rustup 'echo "'"$pinned"'/cargo"'
	run reinstall_run --skip-gate --keep-build --dir "$BATS_TEST_TMPDIR/bin"
	[ "$status" -eq 0 ]
	grep -qx 'pinned cargo build' "$CALL_LOG"
}

@test "reinstall --prune-only needs neither cargo nor jq, and goes on without python3" {
	local bare="$BATS_TEST_TMPDIR/bare"
	old_build
	link_tools "$bare" awk date dirname git python3 sed stat
	rm "$FAKE_BIN/cargo"
	PATH="$FAKE_BIN:$bare" run "$BASH" "$RI_ROOT/scripts/tasks/reinstall.sh" --prune-only
	[ "$status" -eq 0 ]
	[ ! -e "$BUILD/doc" ]
	rm "$bare/python3"
	PATH="$FAKE_BIN:$bare" run "$BASH" "$RI_ROOT/scripts/tasks/reinstall.sh" --prune-only
	[ "$status" -eq 0 ]
	[[ "$output" == *"the build data in $RI_ROOT/target was not cleaned; the run goes on"* ]]
}

@test "reinstall --dry-run says what it would drop and build and changes nothing" {
	local install="$BATS_TEST_TMPDIR/bin"
	old_build
	run reinstall_run --dry-run --dir "$install"
	[ "$status" -eq 0 ]
	[[ "$output" == *"would clean old builds"*"from target/"* ]]
	[[ "$output" == *"dry run: would run scripts/verify.sh -- --build-limit-gb 60"* ]]
	[[ "$output" == *"dry run: would build the release binary and install it into $install/ownserp"* ]]
	[ -e "$BUILD/doc/old.html" ]
	[ ! -e "$install" ]
	run grep -q -E '^(verify|cargo build)' "$CALL_LOG"
	[ "$status" -ne 0 ]
	run reinstall_run --dry-run --full-clean --skip-gate --dir "$install"
	[ "$status" -eq 0 ]
	[[ "$output" == *"would clean all build data"* ]]
	[[ "$output" != *"would run scripts/verify.sh"* ]]
	[ -e "$BUILD/release/fresh" ]
}

@test "reinstall exits 2 on a missing or unreadable build limit" {
	run --separate-stderr reinstall_run --build-limit-gb
	[ "$status" -eq 2 ]
	run --separate-stderr reinstall_run --build-limit-gb lots
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"--build-limit-gb must be a whole number of gigabytes or off (default 60), got: lots"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "reinstall leaves the build data alone with --keep-build, and --full-clean wins over it" {
	old_build
	run reinstall_run --prune-only --keep-build
	[ "$status" -eq 0 ]
	[[ "$output" == *"leaving the build directory alone"* ]]
	[ -e "$BUILD/doc" ]
	run reinstall_run --prune-only --keep-build --full-clean
	[ "$status" -eq 0 ]
	[[ "$output" == *"cleaned target/: all build data"* ]]
	[ -z "$(ls -A "$BUILD")" ]
}

@test "reinstall hands the gate its build limit, and off when the build data is kept" {
	local options wanted
	local -a argv
	printf '#!/bin/sh\necho "verify $*" >>"$CALL_LOG"\n' >"$RI_ROOT/scripts/tasks/verify.sh"
	while IFS='|' read -r options wanted; do
		read -r -a argv <<<"$options"
		rm -f "$CALL_LOG"
		run reinstall_run "${argv[@]}" --dir "$BATS_TEST_TMPDIR/bin"
		[ "$status" -eq 0 ]
		[ "$(grep '^verify ' "$CALL_LOG")" = "verify --build-limit-gb $wanted" ] || {
			echo "[$options] gave the gate: $(grep '^verify ' "$CALL_LOG")"
			return 1
		}
	done <<'CASES'
--stale-days 7|60
--build-limit-gb 50|50
--build-limit-gb off|off
--keep-build|off
--keep-build --build-limit-gb 50|off
--keep-build --full-clean --build-limit-gb 50|50
--full-clean|60
CASES
}

@test "reinstall checks the install folder before the gate and the build" {
	local install="$BATS_TEST_TMPDIR/bin"
	mkdir -p "$install/ownserp"
	run reinstall_run --keep-build --dir "$install"
	[ "$status" -eq 1 ]
	[[ "$output" == *"$install/ownserp is a folder, so no binary can be installed there; move that folder away, or pass --dir with a folder you own"* ]]
	run grep -q -E '^(verify|cargo build)' "$CALL_LOG"
	[ "$status" -ne 0 ]
	[ "$(id -u)" -ne 0 ] || skip "root can write into a read-only folder"
	mkdir -p "$BATS_TEST_TMPDIR/locked"
	chmod 500 "$BATS_TEST_TMPDIR/locked"
	run reinstall_run --keep-build --dir "$BATS_TEST_TMPDIR/locked/bin"
	chmod 755 "$BATS_TEST_TMPDIR/locked"
	[ "$status" -eq 1 ]
	[[ "$output" == *"cannot write to $BATS_TEST_TMPDIR/locked/bin; pass --dir with a folder you own"* ]]
	run grep -q -E '^(verify|cargo build)' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "reinstall refuses CARGO_BUILD_TARGET before it builds" {
	CARGO_BUILD_TARGET=x86_64-unknown-linux-gnu run reinstall_run --skip-gate --keep-build --dir "$BATS_TEST_TMPDIR/bin"
	[ "$status" -eq 1 ]
	[[ "$output" == *"CARGO_BUILD_TARGET is set, so the binary would not land where this script looks; unset it for a native install"* ]]
	run grep -q '^cargo build' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "reinstall stops a new binary that hangs on --version and keeps the old one" {
	local install="$BATS_TEST_TMPDIR/bin"
	mkdir -p "$install"
	printf 'old\n' >"$install/ownserp"
	fake_tool timeout 'exit 124'
	run reinstall_run --skip-gate --keep-build --dir "$install"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the new binary did not answer --version within 30 seconds, so $install/ownserp was left as it was"* ]]
	[ "$(<"$install/ownserp")" = "old" ]
	[ -z "$(find "$install" -name '.ownserp.new.*')" ]
}

@test "reinstall removes the staged binary when a termination signal stops it" {
	local install="$BATS_TEST_TMPDIR/bin" pid waited=0 exit_code=0
	mkdir -p "$install"
	export FAKE_VERSION_SLEEP=3
	(cd "$BATS_TEST_TMPDIR" && exec env PATH="$FAKE_BIN:$PATH" "$BASH" "$RI_ROOT/scripts/tasks/reinstall.sh" --skip-gate --keep-build --dir "$install") >"$BATS_TEST_TMPDIR/signal.log" 2>&1 3>&- &
	pid=$!
	while [ -z "$(find "$install" -name '.ownserp.new.*')" ] && [ "$waited" -lt 100 ]; do
		sleep 0.1
		waited=$((waited + 1))
	done
	[ -n "$(find "$install" -name '.ownserp.new.*')" ]
	kill -TERM "$pid"
	wait "$pid" || exit_code=$?
	[ "$exit_code" -eq 143 ]
	[ -z "$(find "$install" -name '.ownserp.new.*')" ]
	[ ! -e "$install/ownserp" ]
}
