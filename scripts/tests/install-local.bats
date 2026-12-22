#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

load helpers

# shellcheck disable=SC2016 # the fake tool bodies expand in their own shell
setup() {
	common_setup
	unset CARGO_TARGET_DIR
	IL_ROOT="$(cd "$BATS_TEST_TMPDIR" && pwd -P)/il"
	mkdir -p "$IL_ROOT/scripts/tasks"
	cp "$REPO/scripts/tasks/lib.sh" "$REPO/scripts/tasks/install-local.sh" "$IL_ROOT/scripts/tasks/"
	printf '#!/bin/sh\necho "reinstall $*" >>"$CALL_LOG"\nexit "${FAKE_REINSTALL_EXIT:-0}"\n' >"$IL_ROOT/scripts/tasks/reinstall.sh"
	chmod +x "$IL_ROOT/scripts/tasks/reinstall.sh"
	printf '#!/bin/sh\necho "setup $*" >>"$CALL_LOG"\nexit "${FAKE_SETUP_EXIT:-0}"\n' >"$IL_ROOT/scripts/tasks/set-up-machine.sh"
	chmod +x "$IL_ROOT/scripts/tasks/set-up-machine.sh"
	INSTALL="$BATS_TEST_TMPDIR/bin"
	mkdir -p "$INSTALL"
	cat >"$INSTALL/ownserp" <<'FAKE'
#!/bin/sh
echo "ownserp $*" >>"$CALL_LOG"
case "$1" in
skill) exit "${FAKE_SKILL_EXIT:-0}" ;;
doctor) exit "${FAKE_DOCTOR_EXIT:-0}" ;;
esac
FAKE
	chmod +x "$INSTALL/ownserp"
	fake_tool uname 'case "$1" in
-m) echo "${FAKE_MACHINE:-arm64}" ;;
*) echo "${FAKE_SYSTEM:-Darwin}" ;;
esac'
	fake_tool sysctl 'exit 1'
	fake_tool rustup 'exit 1'
	fake_tool rustc 'echo "host: ${FAKE_HOST:-aarch64-apple-darwin}"'
	fake_tool timeout 'shift 2
exec "$@"'
	fake_tool brew 'case "$1" in
list) exit "${FAKE_BREW_LIST_EXIT:-1}" ;;
uninstall)
	echo "brew $*" >>"$CALL_LOG"
	exit "${FAKE_BREW_UNINSTALL_EXIT:-0}"
	;;
esac
exit 1'
}

install_run() {
	PATH="$FAKE_BIN:$PATH" "$BASH" "$IL_ROOT/scripts/tasks/install-local.sh" "$@"
}

@test "install-local is executable, as the docs run it" {
	[ -x "$REPO/scripts/tasks/install-local.sh" ]
}

@test "install-local help exits zero and documents the platforms, the profile, and the exit codes" {
	run install_run --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Usage: scripts/install.sh [-- options]"* ]]
	[[ "$output" == *"Linux and macOS"* ]]
	[[ "$output" == *"dist profile"* ]]
	[[ "$output" == *"Exit codes:"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "install-local -V names the commit it would build" {
	fake_tool git 'echo v9.9.9-1-gabc1234'
	run install_run -V
	[ "$status" -eq 0 ]
	[ "$output" = "install-local.sh (OwnSERP v9.9.9-1-gabc1234)" ]
}

@test "install-local exits 2 on an unknown option, a missing value, and bad stale days" {
	local arguments
	for arguments in --mystery --dir --stale-days "--stale-days abc" --build-limit-gb "--build-limit-gb lots"; do
		# shellcheck disable=SC2086 # each case is split into its flag and value on purpose
		run --separate-stderr install_run $arguments
		[ "$status" -eq 2 ]
		[ -z "$output" ]
		[[ "$stderr" == *"Usage: scripts/install.sh [-- options]"* ]]
	done
	run --separate-stderr install_run --dir ""
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"--dir needs a path"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "install-local exits 2 when HOME is unset and no directory is given" {
	HOME="" run --separate-stderr install_run --check
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"HOME is unset, so pass --dir"* ]]
}

@test "install-local --check prints the plan and changes nothing, and --dry-run matches it" {
	local checked
	run --separate-stderr install_run --check
	[ "$status" -eq 0 ]
	checked="$output"
	[[ "$output" == *"platform: macos"* ]]
	[[ "$output" == *"architecture: aarch64"* ]]
	[[ "$output" == *"toolchain: aarch64-apple-darwin"* ]]
	[[ "$output" == *"profile: dist"* ]]
	[[ "$output" == *"install_dir: $HOME/.local/bin"* ]]
	[[ "$output" == *"action: build and install"* ]]
	[[ "$output" == *"gate: skipped"* ]]
	[[ "$output" == *"setup: scripts/setup.sh machine"* ]]
	[[ "$output" == *"brew: none"* ]]
	[[ "$output" == *"stale_days: 7"* ]]
	run --separate-stderr install_run --dry-run
	[ "$status" -eq 0 ]
	[ "$output" = "$checked" ]
	[ ! -e "$CALL_LOG" ]
	[ ! -e "$HOME/.local" ]
}

@test "install-local detects Linux on x86_64" {
	FAKE_SYSTEM=Linux FAKE_MACHINE=x86_64 FAKE_HOST=x86_64-unknown-linux-gnu run install_run --check
	[ "$status" -eq 0 ]
	[[ "$output" == *"platform: linux"* ]]
	[[ "$output" == *"architecture: x86_64"* ]]
	[[ "$output" != *"WARNING] the Rust toolchain builds for"* ]]
}

@test "install-local warns when the toolchain builds for another architecture" {
	FAKE_HOST=x86_64-apple-darwin run install_run --check
	[ "$status" -eq 0 ]
	[[ "$output" == *"the Rust toolchain builds for x86_64-apple-darwin, but this machine is macos (aarch64)"* ]]
}

@test "install-local refuses Windows, an unknown system, and an unknown architecture" {
	FAKE_SYSTEM=MINGW64_NT-10.0 run install_run
	[ "$status" -eq 1 ]
	[[ "$output" == *"Windows is not supported"* ]]
	FAKE_SYSTEM=Plan9 run install_run
	[ "$status" -eq 1 ]
	[[ "$output" == *"unknown platform: Plan9"* ]]
	FAKE_MACHINE=sparc run install_run
	[ "$status" -eq 1 ]
	[[ "$output" == *"unknown architecture: sparc"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "install-local builds the dist profile, installs the skill, sets the machine up, then runs doctor" {
	run install_run --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[ "$(sed -n 1p "$CALL_LOG")" = "reinstall --dist --dir $INSTALL --stale-days 7 --build-limit-gb 200 --skip-gate" ]
	[ "$(sed -n 2p "$CALL_LOG")" = "ownserp skill install --to auto --if-enabled" ]
	[ "$(sed -n 3p "$CALL_LOG")" = "setup --binary $INSTALL/ownserp" ]
	[ "$(sed -n 4p "$CALL_LOG")" = "ownserp doctor" ]
	[[ "$output" == *"install-local.sh finished"* ]]
}

@test "install-local --skip-setup leaves the machine setup out and names its command" {
	run install_run --skip-setup --dir "$INSTALL"
	[ "$status" -eq 0 ]
	run grep -q '^setup ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	run install_run --skip-setup --dir "$INSTALL"
	[[ "$output" == *"--skip-setup was given; set the machine up later with: $IL_ROOT/scripts/setup.sh machine -- --binary $INSTALL/ownserp"* ]]
	run install_run --skip-setup --check --dir "$INSTALL"
	[[ "$output" == *"setup: skipped"* ]]
}

@test "install-local warns when the machine setup does not finish, still runs doctor, and repeats the command last" {
	FAKE_SETUP_EXIT=1 run install_run --dir "$INSTALL"
	[ "$status" -eq 0 ]
	grep -qx 'ownserp doctor' "$CALL_LOG"
	[[ "$output" != *"install-local.sh finished"* ]]
	[[ "${lines[-1]}" == *"the machine setup did not finish; run: $IL_ROOT/scripts/setup.sh machine -- --binary $INSTALL/ownserp"* ]]
}

@test "install-local removes a Homebrew formula only after the binary is installed, and --keep-brew keeps it" {
	FAKE_BREW_LIST_EXIT=0 run install_run --check --dir "$INSTALL"
	[[ "$output" == *"brew: remove"* ]]
	FAKE_BREW_LIST_EXIT=0 run install_run --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[ "$(sed -n 1p "$CALL_LOG")" = "reinstall --dist --dir $INSTALL --stale-days 7 --build-limit-gb 200 --skip-gate" ]
	[ "$(sed -n 2p "$CALL_LOG")" = "brew uninstall ownserp" ]
	: >"$CALL_LOG"
	FAKE_BREW_LIST_EXIT=0 run install_run --keep-brew --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"keeping the Homebrew ownserp formula"* ]]
	run grep -q '^brew ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	: >"$CALL_LOG"
	FAKE_BREW_LIST_EXIT=0 FAKE_REINSTALL_EXIT=1 run install_run --dir "$INSTALL"
	[ "$status" -eq 1 ]
	run grep -q '^brew ' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "install-local names every remaining step when Homebrew cannot remove its formula" {
	FAKE_BREW_LIST_EXIT=0 FAKE_BREW_UNINSTALL_EXIT=1 run install_run --dir "$INSTALL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"Homebrew could not remove its ownserp formula; run brew uninstall ownserp, then run: $INSTALL/ownserp skill install --to auto --if-enabled, then $IL_ROOT/scripts/setup.sh machine -- --binary $INSTALL/ownserp, then $INSTALL/ownserp doctor"* ]]
	run grep -q '^ownserp ' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "install-local warns when another ownserp comes first on PATH" {
	fake_tool ownserp 'exit 0'
	run install_run --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"the shell runs $FAKE_BIN/ownserp, not $INSTALL/ownserp"* ]]
}

@test "install-local --gate leaves the gate on for reinstall" {
	run install_run --gate --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[ "$(sed -n 1p "$CALL_LOG")" = "reinstall --dist --dir $INSTALL --stale-days 7 --build-limit-gb 200" ]
}

@test "install-local takes a relative directory from the caller and ignores the removed environment inputs" {
	cd "$BATS_TEST_TMPDIR"
	run install_run --dir bin
	[ "$status" -eq 0 ]
	grep -qxF "reinstall --dist --dir $PWD/bin --stale-days 7 --build-limit-gb 200 --skip-gate" "$CALL_LOG"
	: >"$CALL_LOG"
	run install_run --dir "$INSTALL" --stale-days 3
	[ "$status" -eq 0 ]
	grep -qxF "reinstall --dist --dir $INSTALL --stale-days 3 --build-limit-gb 200 --skip-gate" "$CALL_LOG"
	OWNSERP_INSTALL_DIR="$INSTALL" OWNSERP_STALE_DAYS=3 run --separate-stderr install_run --check
	[ "$status" -eq 0 ]
	[[ "$output" == *"install_dir: $HOME/.local/bin"* ]]
	[[ "$output" == *"stale_days: 7"* ]]
}

@test "install-local --prune-only prunes through reinstall and installs nothing" {
	run install_run --prune-only --gate --stale-days 2 --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"--prune-only builds nothing, so --gate does not run"* ]]
	[ "$(<"$CALL_LOG")" = "reinstall --dist --dir $INSTALL --stale-days 2 --build-limit-gb 200 --prune-only" ]
}

@test "install-local stops before the skill and doctor when the build fails" {
	FAKE_REINSTALL_EXIT=1 run install_run --dir "$INSTALL"
	[ "$status" -eq 1 ]
	run grep -q '^ownserp ' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "install-local warns, names the skill command, and still runs doctor when the skill is refused" {
	FAKE_SKILL_EXIT=2 run install_run --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"the agent skill was not installed for every client (exit 2)"* ]]
	[[ "$output" == *"run: $INSTALL/ownserp skill install --to auto --if-enabled"* ]]
	grep -qx 'ownserp doctor' "$CALL_LOG"
	run grep -q -- '--force' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "install-local says the install succeeded and exits 1 when doctor finds no usable key" {
	FAKE_DOCTOR_EXIT=3 run install_run --dir "$INSTALL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the install succeeded and the binary is at $INSTALL/ownserp"* ]]
	[[ "$output" == *"no usable API key"* ]]
	[[ "$output" == *"config set-api-key"* ]]
	[[ "$output" != *"install-local.sh finished"* ]]
}

@test "install-local names the cause of every other doctor failure" {
	local pair
	for pair in "5:no good answer from api.serper.dev" "124:did not finish within 120 seconds" "1:found problems (doctor exit 1)"; do
		FAKE_DOCTOR_EXIT="${pair%%:*}" run install_run --dir "$INSTALL"
		[ "$status" -eq 1 ]
		[[ "$output" == *"the install succeeded"* ]]
		[[ "$output" == *"${pair#*:}"* ]]
	done
}

@test "install-local takes the build limit as a flag and hands it to reinstall" {
	run install_run --help
	[[ "$output" == *"--build-limit-gb <n|off>"* ]]
	run --separate-stderr install_run --build-limit-gb lots
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"--build-limit-gb must be a whole number of gigabytes or off (default 200), got: lots"* ]]
	run install_run --check --build-limit-gb off
	[ "$status" -eq 0 ]
	run install_run --build-limit-gb off --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[ "$(sed -n 1p "$CALL_LOG")" = "reinstall --dist --dir $INSTALL --stale-days 7 --build-limit-gb off --skip-gate" ]
	: >"$CALL_LOG"
	run install_run --prune-only --build-limit-gb 0 --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[ "$(<"$CALL_LOG")" = "reinstall --dist --dir $INSTALL --stale-days 7 --build-limit-gb 0 --prune-only" ]
}

interrupting_reinstall() {
	cat >"$IL_ROOT/scripts/tasks/reinstall.sh" <<'FAKE'
#!/bin/sh
while [ $# -gt 0 ]; do
	[ "$1" != --dir ] || directory="$2"
	shift
done
if [ -n "${FAKE_SWAPS_BINARY:-}" ]; then
	printf 'new build\n' >"$directory/.ownserp.new"
	mv -f "$directory/.ownserp.new" "$directory/ownserp"
fi
kill -INT "$PPID"
FAKE
	chmod +x "$IL_ROOT/scripts/tasks/reinstall.sh"
}

@test "install-local names the rerun command when the build stage is interrupted before the binary is replaced" {
	interrupting_reinstall
	run install_run --dir "$INSTALL" --skip-setup
	[ "$status" -eq 130 ]
	[[ "$output" == *"interrupted during: build; the install did not finish; run: $IL_ROOT/scripts/install.sh -- --dir $INSTALL --skip-setup"* ]]
	[[ "$output" != *"the binary is installed at"* ]]
	run grep -q '^ownserp ' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "install-local names the remaining steps when the build stage is interrupted after the binary is replaced" {
	interrupting_reinstall
	FAKE_SWAPS_BINARY=1 run install_run --dir "$INSTALL" --skip-setup
	[ "$status" -eq 130 ]
	[ "$(<"$INSTALL/ownserp")" = "new build" ]
	[[ "$output" == *"interrupted during: build; the binary is installed at $INSTALL/ownserp, but the install did not finish; run: $INSTALL/ownserp skill install --to auto --if-enabled, then $INSTALL/ownserp doctor"* ]]
	[[ "$output" != *"run: $IL_ROOT/scripts/install.sh"* ]]
}

@test "install-local names the rerun command when the prune is interrupted" {
	interrupting_reinstall
	run install_run --prune-only --dir "$INSTALL"
	[ "$status" -eq 130 ]
	[[ "$output" == *"interrupted during: prune; the install did not finish; run: $IL_ROOT/scripts/install.sh -- --prune-only --dir $INSTALL"* ]]
}
