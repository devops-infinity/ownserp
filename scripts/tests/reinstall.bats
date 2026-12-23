#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

load helpers

setup() {
	common_setup
	unset CARGO_TARGET_DIR
	RI_ROOT="$(cd "$BATS_TEST_TMPDIR" && pwd -P)/ri"
	export RI_ROOT
	mkdir -p "$RI_ROOT/scripts/tasks"
	cp "$REPO/scripts/tasks/lib.sh" "$REPO/scripts/tasks/install-lib.sh" "$REPO/scripts/tasks/reinstall.sh" "$RI_ROOT/scripts/tasks/"
	printf '#!/bin/sh\necho "verify" >>"$CALL_LOG"\n' >"$RI_ROOT/scripts/tasks/verify.sh"
	chmod +x "$RI_ROOT/scripts/tasks/verify.sh"
	printf '[[package]]\nname = "serde"\nversion = "1.0.0"\n' >"$RI_ROOT/Cargo.lock"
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

in_build() {
	local target="$1"
	shift
	"$BASH" -c 'set -Eeuo pipefail; source "$1/scripts/tasks/reinstall.sh"; TARGET_DIR="$2"; resolve_build_dir || exit 3; shift 2; "$@"' _ "$RI_ROOT" "$target" "$@"
}

age() {
	find "$@" -exec touch -t "$OLD" {} +
}

fake_tree() {
	local fingerprints="$BUILD/release/.fingerprint"
	mkdir -p "$fingerprints/new-1111111111111111" "$fingerprints/old-2222222222222222" "$fingerprints/live-aaaaaaaaaaaaaaaa"
	printf '{"rustc":222,"deps":[]}\n' >"$fingerprints/new-1111111111111111/lib-new.json"
	printf '{"rustc":111,"deps":[]}\n' >"$fingerprints/old-2222222222222222/lib-old.json"
	printf '{"rustc":222,"deps":[]}\n' >"$fingerprints/live-aaaaaaaaaaaaaaaa/lib-live.json"
	touch -t "$OLD" "$fingerprints/old-2222222222222222/lib-old.json"
	mkdir -p "$BUILD/release/deps" "$BUILD/release/build/live-aaaaaaaaaaaaaaaa" "$BUILD/release/build/orphan-7777777777777777"
	printf 'x\n' >"$BUILD/release/deps/libgood-aaaaaaaaaaaaaaaa.rlib"
	printf 'x\n' >"$BUILD/release/deps/libgone-6666666666666666.rlib"
	printf 'x\n' >"$BUILD/release/deps/gone-6666666666666666.d"
	printf 'x: /h/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/gone-9.9.9/src/lib.rs\n' >"$BUILD/release/deps/stale-4444444444444444.d"
	printf 'x: /h/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/serde-1.0.0/src/lib.rs\n' >"$BUILD/release/deps/kept-5555555555555555.d"
	mkdir -p "$RI_ROOT/outside"
	printf 'keep\n' >"$RI_ROOT/outside/victim"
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

@test "inside_build_dir accepts a real folder in the build directory and refuses everything else" {
	fake_tree
	ln -s "$RI_ROOT/outside" "$BUILD/link"
	run in_build "$BUILD" inside_build_dir "$BUILD/release"
	[ "$status" -eq 0 ]
	run in_build "$BUILD" inside_build_dir "$BUILD"
	[ "$status" -eq 0 ]
	run in_build "$BUILD" inside_build_dir "$BUILD/link"
	[ "$status" -ne 0 ]
	run in_build "$BUILD" inside_build_dir "$RI_ROOT/outside"
	[ "$status" -ne 0 ]
	run in_build "$BUILD" inside_build_dir "$BUILD/release/../../outside"
	[ "$status" -ne 0 ]
	run in_build "$BUILD" inside_build_dir release
	[ "$status" -ne 0 ]
	run in_build "$BUILD" inside_build_dir "$BUILD/missing"
	[ "$status" -ne 0 ]
	run in_build "$BUILD" inside_build_dir "$BUILD/release/deps/libgood-aaaaaaaaaaaaaaaa.rlib"
	[ "$status" -ne 0 ]
}

@test "remove_path removes an entry inside the build directory and a link without following it" {
	fake_tree
	ln -s "$RI_ROOT/outside" "$BUILD/leaflink"
	run in_build "$BUILD" remove_path "$BUILD/release/deps/libgone-6666666666666666.rlib"
	[ "$status" -eq 0 ]
	[ ! -e "$BUILD/release/deps/libgone-6666666666666666.rlib" ]
	run in_build "$BUILD" remove_path "$BUILD/leaflink"
	[ "$status" -eq 0 ]
	[ ! -L "$BUILD/leaflink" ]
	[ -f "$RI_ROOT/outside/victim" ]
}

@test "remove_path refuses a relative path, a path with .., and a path outside the build directory" {
	fake_tree
	printf 'keep\n' >"$BUILD/release/victim"
	run in_build "$BUILD" remove_path "target/release/victim"
	[ "$status" -eq 0 ]
	[[ "$output" == *"refused to remove target/release/victim"* ]]
	[ -f "$BUILD/release/victim" ]
	run in_build "$BUILD" remove_path "$BUILD/release/../../outside/victim"
	[[ "$output" == *"refused to remove"* ]]
	[ -f "$RI_ROOT/outside/victim" ]
	run in_build "$BUILD" remove_path "$RI_ROOT/outside/victim"
	[[ "$output" == *"refused to remove $RI_ROOT/outside/victim"* ]]
	[ -f "$RI_ROOT/outside/victim" ]
}

@test "remove_path refuses a path through a link, the build directory itself, and the filesystem root" {
	fake_tree
	ln -s "$RI_ROOT/outside" "$BUILD/link"
	run in_build "$BUILD" remove_path "$BUILD/link/victim"
	[[ "$output" == *"refused to remove $BUILD/link/victim"* ]]
	[ -f "$RI_ROOT/outside/victim" ]
	run in_build "$BUILD" remove_path "$BUILD"
	[[ "$output" == *"refused to remove $BUILD"* ]]
	[ -d "$BUILD/release" ]
	run in_build "$BUILD" remove_path "/"
	[[ "$output" == *"refused to remove /"* ]]
	[ -d "$BUILD/release" ]
}

@test "stale_hashes_by_toolchain names the units an older compiler left" {
	fake_tree
	run --separate-stderr in_build "$BUILD" stale_hashes_by_toolchain "$BUILD/release/.fingerprint"
	[ "$status" -eq 0 ]
	[ "$output" = "2222222222222222" ]
	[[ "$stderr" == *"dropping build data from toolchains not used for 7 days"* ]]
}

@test "stale_hashes_by_toolchain names nothing when every unit comes from the newest compiler" {
	fake_tree
	rm -rf "$BUILD/release/.fingerprint/old-2222222222222222"
	run --separate-stderr in_build "$BUILD" stale_hashes_by_toolchain "$BUILD/release/.fingerprint"
	[ "$status" -eq 0 ]
	[ -z "$output" ]
	[ -z "$stderr" ]
}

@test "stale_hashes_by_lockfile names the units built from a crate version the lockfile dropped" {
	fake_tree
	run in_build "$BUILD" stale_hashes_by_lockfile "$BUILD/release"
	[ "$status" -eq 0 ]
	[ "$output" = "4444444444444444" ]
	rm "$RI_ROOT/Cargo.lock"
	run in_build "$BUILD" stale_hashes_by_lockfile "$BUILD/release"
	[ "$status" -eq 0 ]
	[ -z "$output" ]
}

@test "stale_hashes_orphaned names the files and build folders no fingerprint owns" {
	fake_tree
	run in_build "$BUILD" stale_hashes_orphaned "$BUILD/release" "$(printf '%s\n' aaaaaaaaaaaaaaaa 1111111111111111 2222222222222222)"
	[ "$status" -eq 0 ]
	[ "$(printf '%s\n' "$output" | sort -u | tr '\n' ' ')" = "4444444444444444 5555555555555555 6666666666666666 7777777777777777 " ]
}

@test "prune_units drops the stale, unlocked, and orphaned units and keeps the live ones" {
	fake_tree
	run in_build "$BUILD" prune_units "$BUILD/release"
	[ "$status" -eq 0 ]
	[ ! -e "$BUILD/release/.fingerprint/old-2222222222222222" ]
	[ ! -e "$BUILD/release/deps/stale-4444444444444444.d" ]
	[ ! -e "$BUILD/release/deps/libgone-6666666666666666.rlib" ]
	[ ! -e "$BUILD/release/deps/gone-6666666666666666.d" ]
	[ ! -e "$BUILD/release/build/orphan-7777777777777777" ]
	[ -d "$BUILD/release/.fingerprint/new-1111111111111111" ]
	[ -d "$BUILD/release/.fingerprint/live-aaaaaaaaaaaaaaaa" ]
	[ -f "$BUILD/release/deps/libgood-aaaaaaaaaaaaaaaa.rlib" ]
	[ -d "$BUILD/release/build/live-aaaaaaaaaaaaaaaa" ]
}

@test "prune-only drops a stale profile folder and the tmp folder and keeps the active and the fresh ones" {
	fake_tree
	mkdir -p "$BUILD/debug/deps" "$BUILD/doc" "$BUILD/tmp"
	printf 'x\n' >"$BUILD/debug/deps/old.rlib"
	printf 'x\n' >"$BUILD/doc/index.html"
	age "$BUILD/debug"
	touch -t "$OLD" "$BUILD/release"
	run reinstall_run --prune-only
	[ "$status" -eq 0 ]
	[ ! -e "$BUILD/debug" ]
	[ ! -e "$BUILD/tmp" ]
	[ -d "$BUILD/release" ]
	[ -d "$BUILD/doc" ]
	[[ "$output" == *"dropping debug; nothing has touched it for 7 days"* ]]
	run grep -q '^cargo build' "$CALL_LOG"
	[ "$status" -ne 0 ]
	[ ! -e "$BUILD/release/.fingerprint/old-2222222222222222" ]
	[ -d "$BUILD/release/.fingerprint/live-aaaaaaaaaaaaaaaa" ]
}

@test "prune-only keeps a profile folder younger than the stale-days value" {
	fake_tree
	mkdir -p "$BUILD/debug"
	printf 'x\n' >"$BUILD/debug/fresh.rlib"
	run reinstall_run --prune-only --stale-days 30
	[ "$status" -eq 0 ]
	[ -d "$BUILD/debug" ]
}

@test "reinstall leaves a target folder it cannot prove is inside the repository alone" {
	mkdir -p "$BATS_TEST_TMPDIR/elsewhere/debug"
	printf 'x\n' >"$BATS_TEST_TMPDIR/elsewhere/debug/file"
	age "$BATS_TEST_TMPDIR/elsewhere/debug"
	CARGO_TARGET_DIR="$BATS_TEST_TMPDIR/elsewhere" run reinstall_run --prune-only
	[ "$status" -eq 0 ]
	[[ "$output" == *"the build directory sits outside $RI_ROOT, so it is left alone"* ]]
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
	[ ! -e "$custom/debug" ]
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
	local days shown
	for days in 08 010; do
		shown="${days#0}"
		mkdir -p "$BUILD/debug"
		printf 'x\n' >"$BUILD/debug/old.rlib"
		age "$BUILD/debug"
		run reinstall_run --prune-only --stale-days "$days"
		[ "$status" -eq 0 ]
		[[ "$output" == *"dropping debug; nothing has touched it for $shown days"* ]]
		[ ! -e "$BUILD/debug" ]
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
	link_tools "$bare" awk date dirname du find head jq sed sort stat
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

@test "stale_hashes_by_toolchain keeps every toolchain used within the stale days, such as the MSRV build" {
	fake_tree
	touch "$BUILD/release/.fingerprint/old-2222222222222222/lib-old.json"
	run --separate-stderr in_build "$BUILD" stale_hashes_by_toolchain "$BUILD/release/.fingerprint"
	[ "$status" -eq 0 ]
	[ -z "$output" ]
	run reinstall_run --prune-only
	[ "$status" -eq 0 ]
	[ -d "$BUILD/release/.fingerprint/old-2222222222222222" ]
	[ -d "$BUILD/release/.fingerprint/new-1111111111111111" ]
}

@test "reinstall skips the prune while a cargo process runs" {
	fake_tree
	mkdir -p "$BUILD/debug"
	printf 'x\n' >"$BUILD/debug/old.rlib"
	age "$BUILD/debug"
	fake_tool pgrep 'exit 0'
	run reinstall_run --prune-only
	[ "$status" -eq 0 ]
	[[ "$output" == *"a cargo process is running, so the prune is skipped this time"* ]]
	[ -d "$BUILD/debug" ]
	[ -d "$BUILD/release/.fingerprint/old-2222222222222222" ]
}

@test "reinstall --prune-only needs neither cargo nor jq" {
	local bare="$BATS_TEST_TMPDIR/bare"
	fake_tree
	mkdir -p "$BUILD/debug"
	printf 'x\n' >"$BUILD/debug/old.rlib"
	age "$BUILD/debug"
	link_tools "$bare" awk comm date dirname du find grep head paste rm sed sort stat tail
	rm "$FAKE_BIN/cargo"
	PATH="$FAKE_BIN:$bare" run "$BASH" "$RI_ROOT/scripts/tasks/reinstall.sh" --prune-only
	[ "$status" -eq 0 ]
	[ ! -e "$BUILD/debug" ]
	[ ! -e "$BUILD/release/.fingerprint/old-2222222222222222" ]
	[ -d "$BUILD/release/.fingerprint/live-aaaaaaaaaaaaaaaa" ]
}

@test "reinstall --dry-run says what it would drop and build and changes nothing" {
	local install="$BATS_TEST_TMPDIR/bin"
	fake_tree
	mkdir -p "$BUILD/debug"
	printf 'x\n' >"$BUILD/debug/old.rlib"
	age "$BUILD/debug"
	run reinstall_run --dry-run --dir "$install"
	[ "$status" -eq 0 ]
	[[ "$output" == *"would remove debug"* ]]
	[[ "$output" == *"entries would be dropped from the build directory"* ]]
	[[ "$output" == *"dry run: would run scripts/verify.sh -- --build-limit-gb 200"* ]]
	[[ "$output" == *"dry run: would build the release binary and install it into $install/ownserp"* ]]
	[ -d "$BUILD/debug" ]
	[ -d "$BUILD/release/.fingerprint/old-2222222222222222" ]
	[ -f "$BUILD/release/deps/libgone-6666666666666666.rlib" ]
	[ ! -e "$install" ]
	run grep -q -E '^(verify|cargo build)' "$CALL_LOG"
	[ "$status" -ne 0 ]
	run reinstall_run --dry-run --full-clean --skip-gate --dir "$install"
	[ "$status" -eq 0 ]
	[[ "$output" == *"dry run: would empty"*"with cargo clean"* ]]
	[[ "$output" != *"would run scripts/verify.sh"* ]]
	[ -d "$BUILD/release" ]
	run grep -q '^cargo clean' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "reinstall exits 2 on a missing or unreadable build limit" {
	run --separate-stderr reinstall_run --build-limit-gb
	[ "$status" -eq 2 ]
	run --separate-stderr reinstall_run --build-limit-gb lots
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"--build-limit-gb must be a whole number of gigabytes or off (default 200), got: lots"* ]]
	[ ! -e "$CALL_LOG" ]
}

external_build_data() {
	export FAKE_BUILD_DIRECTORY="$BATS_TEST_TMPDIR/cache/ab12"
	mkdir -p "$FAKE_BUILD_DIRECTORY/debug"
	head -c 8192 /dev/zero >"$FAKE_BUILD_DIRECTORY/debug/unit"
}

@test "reinstall empties build data over the limit with cargo clean when the build folder belongs to this repository" {
	external_build_data
	export CARGO_BUILD_BUILD_DIR="$BATS_TEST_TMPDIR/cache/{workspace-path-hash}"
	run reinstall_run --prune-only --build-limit-gb 1
	[ "$status" -eq 0 ]
	run grep -q '^cargo clean' "$CALL_LOG"
	[ "$status" -ne 0 ]
	run reinstall_run --prune-only --build-limit-gb 0 --dry-run
	[ "$status" -eq 0 ]
	[[ "$output" == *"would run cargo clean"* ]]
	run grep -q '^cargo clean' "$CALL_LOG"
	[ "$status" -ne 0 ]
	run reinstall_run --prune-only --build-limit-gb 0
	[ "$status" -eq 0 ]
	[[ "$output" == *"over the 0 GB limit"* ]]
	grep -qx 'cargo clean --color=never' "$CALL_LOG"
}

@test "reinstall leaves build data alone for a shared folder, a running cargo, a set target folder, or the off switch" {
	external_build_data
	CARGO_BUILD_BUILD_DIR="$BATS_TEST_TMPDIR/cache/ab12" run reinstall_run --prune-only --build-limit-gb 0
	[ "$status" -eq 0 ]
	[[ "$output" == *"may be shared with other projects"* ]]
	export CARGO_BUILD_BUILD_DIR="$BATS_TEST_TMPDIR/cache/{workspace-path-hash}"
	CARGO_TARGET_DIR="$BATS_TEST_TMPDIR/elsewhere" run reinstall_run --prune-only --build-limit-gb 0
	[ "$status" -eq 0 ]
	run reinstall_run --prune-only --build-limit-gb off
	[ "$status" -eq 0 ]
	fake_tool pgrep 'exit 0'
	run reinstall_run --prune-only --build-limit-gb 0
	[ "$status" -eq 0 ]
	[[ "$output" == *"a cargo process is running, so the build data is left alone this time"* ]]
	run grep -q '^cargo clean' "$CALL_LOG"
	[ "$status" -ne 0 ]
	[ -e "$FAKE_BUILD_DIRECTORY/debug/unit" ]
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
--stale-days 7|200
--build-limit-gb 50|50
--build-limit-gb off|off
--keep-build|off
--keep-build --build-limit-gb 50|off
--keep-build --full-clean --build-limit-gb 50|50
--full-clean|200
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
