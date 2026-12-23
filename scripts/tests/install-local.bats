#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

load helpers

# shellcheck disable=SC2016 # the fake tool bodies expand in their own shell
setup() {
	common_setup
	unset CARGO_TARGET_DIR
	IL_ROOT="$(cd "$BATS_TEST_TMPDIR" && pwd -P)/il"
	mkdir -p "$IL_ROOT/scripts/tasks"
	cp "$REPO/scripts/tasks/lib.sh" "$REPO/scripts/tasks/install-lib.sh" "$REPO/scripts/tasks/install-local.sh" "$IL_ROOT/scripts/tasks/"
	cp "$REPO/Cargo.toml" "$REPO/rust-toolchain.toml" "$IL_ROOT/"
	printf '#!/bin/sh\necho "reinstall $*" >>"$CALL_LOG"\nexit "${FAKE_REINSTALL_EXIT:-0}"\n' >"$IL_ROOT/scripts/tasks/reinstall.sh"
	chmod +x "$IL_ROOT/scripts/tasks/reinstall.sh"
	printf '#!/bin/sh\necho "setup $*" >>"$CALL_LOG"\nexit "${FAKE_SETUP_EXIT:-0}"\n' >"$IL_ROOT/scripts/tasks/set-up-machine.sh"
	chmod +x "$IL_ROOT/scripts/tasks/set-up-machine.sh"
	INSTALL="$BATS_TEST_TMPDIR/bin"
	mkdir -p "$INSTALL"
	cat >"$INSTALL/ownserp" <<'FAKE'
#!/bin/sh
[ "$1" != --version ] || { echo "OwnSERP ${FAKE_INSTALLED:-1.0.0} (commit abc)"; exit 0; }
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
	fake_tool sysctl 'echo "${FAKE_TRANSLATED:-0}"'
	fake_tool ldd 'echo "${FAKE_LDD:-ldd (Ubuntu GLIBC 2.43-2ubuntu2.8) 2.43}"'
	fake_tool xcode-select 'exit 0'
	fake_tool cargo 'exit 0'
	fake_tool cargo-auditable 'exit 0'
	fake_tool cc 'exit 0'
	fake_tool rustup 'exit 1'
	fake_tool rustc 'echo "host: ${FAKE_HOST:-aarch64-apple-darwin}"'
	fake_tool timeout 'shift 2
exec "$@"'
	fake_tool pgrep 'exit 1'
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

@test "install-local says in one line what it found and what it will do" {
	run --separate-stderr install_run --check --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[[ "$stderr" == *"[PLAN] this machine is macOS on arm64, with Rust; building ownserp "*" from this checkout and installing it in $INSTALL, in place of 1.0.0" ]]
	[[ "$output" == *"installed: 1.0.0"* ]]
	FAKE_INSTALLED=99.0.0 FAKE_SYSTEM=Linux FAKE_MACHINE=aarch64 FAKE_HOST=aarch64-unknown-linux-gnu FAKE_LDD="ldd (GNU libc) 2.36" run --separate-stderr install_run --check --dir "$INSTALL"
	[[ "$stderr" == *"[PLAN] this machine is Linux on arm64 with glibc 2.36, with Rust; building"*", in place of 99.0.0, which is newer, so this is a step back"*"[WARNING] ownserp 99.0.0 is installed, and the older "*" takes its place" ]]
	[[ "$output" == *"libc: glibc 2.36"* ]]
}

fake_release() {
	cat >"$IL_ROOT/scripts/tasks/fetch-release.py" <<'FETCH'
import os, sys
words = sys.argv[1:]
value = lambda name: words[words.index(name) + 1]
print("fetch " + " ".join(words), file=open(os.environ["CALL_LOG"], "a"))
if words[0] == "find":
    print("7.0.1", value("--target"))
else:
    target = os.path.join(value("--folder"), "ownserp")
    with open(target, "w") as file:
        file.write("#!/bin/sh\n[ \"$1\" = --version ] || echo \"new $*\" >>\"$CALL_LOG\"\necho OwnSERP %s\n" % os.environ.get("FAKE_RELEASED", "7.0.1"))
    os.chmod(target, 0o755)
    print(target)
FETCH
}

@test "install-local takes the released file when a shell under Rosetta has only an x86_64 toolchain" {
	fake_release
	FAKE_MACHINE=x86_64 FAKE_TRANSLATED=1 FAKE_HOST=x86_64-apple-darwin run install_run --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"this machine is macOS on arm64 (this shell runs under Rosetta), and its Rust toolchain builds for x86_64-apple-darwin; installing the released ownserp 7.0.1 for aarch64-apple-darwin in $INSTALL, in place of 1.0.0"* ]]
	grep -q '^fetch find --releases https://github.com/devops-infinity/ownserp/releases --program ownserp .* --target aarch64-apple-darwin$' "$CALL_LOG"
	grep -q "^fetch get .* --version 7.0.1 --target aarch64-apple-darwin --public-key $IL_ROOT/minisign.pub " "$CALL_LOG"
	grep -qx 'new skill install --to auto --if-enabled' "$CALL_LOG"
	grep -qx "setup --binary $INSTALL/ownserp" "$CALL_LOG"
	[[ "$output" == *"no running server uses an old ownserp"* ]]
	run ! grep -q '^reinstall' "$CALL_LOG"
}

@test "install-local leaves a running server alone and names it with the way to load the new program" {
	local is_alive=0
	fake_release
	start_fake_ownserp "$INSTALL/ownserp" serve
	sleep 0.5
	fake_tool pgrep "echo $STARTED_PROCESS_ID"
	FAKE_MACHINE=x86_64 FAKE_TRANSLATED=1 FAKE_HOST=x86_64-apple-darwin run install_run --dir "$INSTALL"
	kill -0 "$STARTED_PROCESS_ID" && is_alive=1
	kill -9 "$STARTED_PROCESS_ID"
	[ "$status" -eq 0 ]
	[ "$is_alive" -eq 1 ]
	[ "$("$INSTALL/ownserp" --version)" = "OwnSERP 7.0.1" ]
	[[ "$output" == *"process $STARTED_PROCESS_ID still serves with the old ownserp "*", over stdio, since 20"*"; it was not stopped"* ]]
	[[ "$output" == *"each open session loads the new ownserp with /mcp, or by starting a new session"* ]]
	[[ "$output" != *"cannot read today's run-once store"* ]]
}

@test "install-local keeps the old program when the released file is not the version it names" {
	fake_release
	mv "$FAKE_BIN/cargo-auditable" "$FAKE_BIN/cargo-auditable.gone"
	link_tools "$BATS_TEST_TMPDIR/bare" awk bash cat chmod cmp cp date dirname find git grep ln ls mkdir mktemp mv python3 rm sed
	FAKE_RELEASED=6.0.0 PATH="$FAKE_BIN:$BATS_TEST_TMPDIR/bare" run "$BASH" "$IL_ROOT/scripts/tasks/install-local.sh" --dir "$INSTALL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"it lacks what the build needs: cargo-auditable, jq; installing the released"* ]]
	[[ "$output" == *"the new binary says it is OwnSERP 6.0.0 and not 7.0.1, so $INSTALL/ownserp was left as it was"* ]]
	[ "$("$INSTALL/ownserp" --version)" = "OwnSERP 1.0.0 (commit abc)" ]
}

@test "install-local refuses Windows, an unknown system, and an unknown architecture" {
	FAKE_SYSTEM=MINGW64_NT-10.0 run install_run
	[ "$status" -eq 1 ]
	[[ "$output" == *"Windows is not supported by this script; install the released OwnSERP with: npm install -g @devops-infinity/ownserp"* ]]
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
	[[ "$output" == *"the install finished"* ]]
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
	[[ "$output" != *"the install finished"* ]]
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

@test "install-local asks Homebrew without a usage report, which would outlive a short check" {
	fake_tool brew 'echo "report off: ${HOMEBREW_NO_ANALYTICS:-no}" >>"$CALL_LOG"
exit 1'
	run install_run --check --dir "$INSTALL"
	[ "$status" -eq 0 ]
	grep -qx 'report off: 1' "$CALL_LOG"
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
}

@test "install-local finishes with a warning when doctor finds no usable key, as on a first install" {
	FAKE_DOCTOR_EXIT=3 run install_run --dir "$INSTALL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"the install succeeded and the binary is at $INSTALL/ownserp"* ]]
	[[ "$output" == *"no usable API key"* ]]
	[[ "$output" == *"config set-api-key"* ]]
	[[ "$output" == *"the install finished"* ]]
}

@test "install-local names the cause of every other doctor failure" {
	local pair
	for pair in "5:no good answer from api.serper.dev" "124:did not finish within 120 seconds" "1:found problems (doctor exit 1)"; do
		FAKE_DOCTOR_EXIT="${pair%%:*}" run install_run --dir "$INSTALL"
		[ "$status" -eq 1 ]
		[[ "$output" == *"the install succeeded"* ]]
		[[ "$output" == *"${pair#*:}"* ]]
		[[ "$output" == *"no running server uses an old ownserp"* ]]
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
