#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

load helpers

# shellcheck disable=SC2016 # the fake tool bodies expand in their own shell
setup() {
	common_setup
	BINARY="$BATS_TEST_TMPDIR/bin/ownserp"
	mkdir -p "${BINARY%/*}"
	cat >"$BINARY" <<'FAKE'
#!/bin/sh
echo "ownserp $*" >>"$CALL_LOG"
case "$1" in
passage-model) exit "${FAKE_PASSAGE_EXIT:-0}" ;;
completions) echo "completions for $2" ;;
man) echo "manual page" ;;
mcp-config) exit "${FAKE_MCP_CONFIG_EXIT:-0}" ;;
esac
FAKE
	chmod +x "$BINARY"
	SYSTEM_BIN="$BATS_TEST_TMPDIR/system"
	link_tools "$SYSTEM_BIN" awk cat chmod date dirname find jq mkdir mktemp mv ps readlink rm sed stat
	fake_tool timeout 'shift 2
exec "$@"'
	fake_tool pgrep 'exit 1'
	export XDG_DATA_HOME="$HOME/data"
	export XDG_CONFIG_HOME="$HOME/config"
}

setup_run() {
	PATH="$FAKE_BIN:$SYSTEM_BIN" "$BASH" "$REPO/scripts/tasks/set-up-machine.sh" "$@"
}

# shellcheck disable=SC2016 # the fake tool body expands in its own shell
fake_claude() {
	fake_tool claude 'echo "claude $*" >>"$CALL_LOG"
case "$2" in
get)
	if [ -n "${FAKE_CLAUDE_URL:-}" ]; then
		printf "ownserp:\n  Type: http\n  URL: %s\n" "$FAKE_CLAUDE_URL"
		exit 0
	fi
	[ -n "${FAKE_CLAUDE_ENTRY:-}" ] || { echo "No MCP server found with name: ownserp"; exit 1; }
	printf "ownserp:\n  Type: stdio\n  Command: %s\n" "$FAKE_CLAUDE_ENTRY"
	;;
add-json) exit "${FAKE_CLAUDE_ADD_EXIT:-0}" ;;
esac'
}

@test "set-up-machine is executable, as install-local runs it" {
	[ -x "$REPO/scripts/tasks/set-up-machine.sh" ]
}

@test "set-up-machine help lists every step and the exit codes" {
	run setup_run --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Usage: scripts/setup.sh machine"* ]]
	[[ "$output" == *"passage model"* ]]
	[[ "$output" == *"shell help"* ]]
	[[ "$output" == *"AI tools"* ]]
	[[ "$output" == *"Exit codes:"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "set-up-machine -V names the workspace version" {
	run setup_run -V
	[ "$status" -eq 0 ]
	[[ "$output" =~ ^set-up-machine\.sh\ \(OwnSERP\ [0-9]+\.[0-9]+\.[0-9]+\)$ ]]
}

@test "set-up-machine exits 2 on an unknown option and a missing binary path" {
	local arguments
	for arguments in --mystery --binary --binary=; do
		run --separate-stderr setup_run "$arguments"
		[ "$status" -eq 2 ]
		[[ "$stderr" == *"Usage: scripts/setup.sh machine"* ]]
	done
	[ ! -e "$CALL_LOG" ]
}

@test "set-up-machine --check prints the steps and changes nothing" {
	run setup_run --check --binary "$BINARY"
	[ "$status" -eq 0 ]
	[ "${lines[0]}" = "binary: $BINARY" ]
	[ "${lines[1]}" = "step: passage model" ]
	[ "${lines[2]}" = "step: shell help" ]
	[ "${lines[3]}" = "step: AI tools" ]
	run setup_run --dry-run --binary "$BINARY"
	[ "$status" -eq 0 ]
	[ ! -e "$CALL_LOG" ]
	[ ! -e "$XDG_DATA_HOME" ]
}

@test "set-up-machine stops when HOME is unset or the binary is missing" {
	HOME="" run setup_run --binary "$BINARY"
	[ "$status" -eq 1 ]
	[[ "$output" == *"HOME is unset or empty"* ]]
	run setup_run --binary "$BATS_TEST_TMPDIR/none/ownserp"
	[ "$status" -eq 1 ]
	[[ "$output" == *"is not an installed ownserp; run scripts/install.sh, or pass --binary"* ]]
}

@test "set-up-machine downloads the passage model and writes the shell help" {
	run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	grep -qx 'ownserp passage-model sync' "$CALL_LOG"
	[ "$(<"$XDG_DATA_HOME/bash-completion/completions/ownserp")" = "completions for bash" ]
	[ "$(<"$XDG_DATA_HOME/man/man1/ownserp.1")" = "manual page" ]
	[ "$(call_library file_mode "$XDG_DATA_HOME/man/man1/ownserp.1")" = 644 ]
	[[ "$output" == *"this machine is set up"* ]]
	run find "$XDG_DATA_HOME" -name '.*.new.*'
	[ -z "$output" ]
}

@test "set-up-machine adds the Claude Code entry when it is missing and keeps one that exists" {
	fake_claude
	run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	grep -qxF "claude mcp add-json --scope user ownserp {\"command\":\"$BINARY\",\"args\":[\"serve\"]}" "$CALL_LOG"
	: >"$CALL_LOG"
	FAKE_CLAUDE_ENTRY="$BINARY" run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	[[ "$output" == *"kept the existing ownserp entry: Claude Code"* ]]
	run grep -q 'add-json' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "set-up-machine keeps an entry from .claude.json without asking the claude command" {
	fake_claude
	printf '{"mcpServers":{"ownserp":{"command":"ownserp","args":["serve"]}}}\n' >"$HOME/.claude.json"
	run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	[[ "$output" == *"kept the existing ownserp entry: Claude Code"* ]]
	run grep -q '^claude ' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

# shellcheck disable=SC2016 # the entry holds a literal variable reference
@test "set-up-machine warns when a kept Claude Code HTTP entry sends no Authorization header" {
	fake_claude
	printf '{"mcpServers":{"ownserp":{"type":"http","url":"http://127.0.0.1:8777/mcp"}}}\n' >"$HOME/.claude.json"
	run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	[[ "$output" == *"reaches http://127.0.0.1:8777/mcp with no Authorization header"* ]]
	[[ "$output" == *"ownserp mcp-config --client claude-code --url http://127.0.0.1:8777/mcp"* ]]
	[[ "$output" == *"OWNSERP_BEARER_TOKEN"* ]]
	[[ "$output" == *"kept the existing ownserp entry: Claude Code"* ]]
	printf '{"mcpServers":{"ownserp":{"type":"http","url":"http://127.0.0.1:8777/mcp","headers":{"Authorization":"Bearer ${OWNSERP_BEARER_TOKEN}"}}}}\n' >"$HOME/.claude.json"
	run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	[[ "$output" != *"no Authorization header"* ]]
	[[ "$output" != *'${OWNSERP_BEARER_TOKEN}'* ]]
	rm -f "$HOME/.claude.json"
	FAKE_CLAUDE_URL="http://127.0.0.1:9000/mcp" run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	[[ "$output" == *"reaches http://127.0.0.1:9000/mcp with no Authorization header"* ]]
	run grep -q 'add-json' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "set-up-machine fails the AI tools step when the Claude Code entry starts a missing file, and still runs the rest" {
	fake_claude
	FAKE_CLAUDE_ENTRY="/gone/ownserp" run setup_run --binary "$BINARY"
	[ "$status" -eq 1 ]
	[[ "$output" == *"starts /gone/ownserp, which is not an executable file"* ]]
	[[ "$output" == *"these steps did not finish: AI tools"* ]]
	[ -f "$XDG_DATA_HOME/man/man1/ownserp.1" ]
}

@test "set-up-machine writes the Codex and Command Code entries only where those tools live" {
	run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	run grep -q 'mcp-config' "$CALL_LOG"
	[ "$status" -ne 0 ]
	mkdir -p "$HOME/.codex" "$HOME/.commandcode"
	run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	grep -qxF "ownserp mcp-config --client codex --write --only-if-missing --command $BINARY" "$CALL_LOG"
	grep -qxF "ownserp mcp-config --client command-code --write --only-if-missing --command $BINARY" "$CALL_LOG"
}

@test "set-up-machine names each step that failed, runs the others, and repeats its own command" {
	mkdir -p "$HOME/.codex"
	FAKE_PASSAGE_EXIT=5 FAKE_MCP_CONFIG_EXIT=2 run setup_run --binary "$BINARY"
	[ "$status" -eq 1 ]
	[[ "$output" == *"passage model: $BINARY passage-model sync failed with exit status 5"* ]]
	[ -f "$XDG_DATA_HOME/man/man1/ownserp.1" ]
	[[ "${lines[-1]}" == *"these steps did not finish: passage model, AI tools; fix what is listed above, then run: $REPO/scripts/setup.sh machine -- --binary $BINARY"* ]]
}

# A process number this high is never in /proc, so the script asks ps for the program, as it does on macOS.
# shellcheck disable=SC2016 # the fake tool body expands in its own shell
fake_unlisted_process() {
	export FAKE_PROGRAM="$1"
	fake_tool pgrep 'echo 999999999'
	fake_tool ps 'case "$2" in comm=) echo "$FAKE_PROGRAM" ;; etime=) echo "01:00:00" ;; esac'
}

@test "set-up-machine names a running server that still runs the binary it replaced" {
	fake_unlisted_process "$BINARY"
	touch "$BINARY"
	run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	[[ "$output" == *"[WARNING] 1 running ownserp process still runs the build it started with; reconnect or restart it to use this one (process ID 999999999)"* ]]
	[[ "$output" != *"stopped the old ownserp servers"* ]]
}

@test "set-up-machine leaves a running server of another install unnamed" {
	mkdir -p "$BATS_TEST_TMPDIR/other"
	cp "$BINARY" "$BATS_TEST_TMPDIR/other/ownserp"
	touch "$BINARY"
	fake_unlisted_process "$BATS_TEST_TMPDIR/other/ownserp"
	run setup_run --binary "$BINARY"
	[ "$status" -eq 0 ]
	[[ "$output" != *"still runs the build"* ]]
}

# The copy of bash carries the program path of an ownserp server, and runs the file named after its first argument.
start_fake_ownserp() {
	local program="$1" command="$2"
	mkdir -p "${program%/*}"
	cp "$BASH" "$program.copy"
	mv -f "$program.copy" "$program"
	printf 'trap "exit 0" TERM\nwhile :; do sleep 0.1; done\n' >"${program%/*}/$command"
	(cd "${program%/*}" && exec "$program" "$command") >/dev/null 2>&1 3>&- &
	STARTED_PROCESS_ID=$!
}

@test "set-up-machine stops only the ownserp serve processes whose binary this install replaced" {
	local replaced_id other_install_id other_replaced_id other_command_id process_id
	cp "$BINARY" "$BATS_TEST_TMPDIR/new-build"
	start_fake_ownserp "$BINARY" serve
	replaced_id=$STARTED_PROCESS_ID
	start_fake_ownserp "$BINARY" research
	other_command_id=$STARTED_PROCESS_ID
	start_fake_ownserp "$BATS_TEST_TMPDIR/other/ownserp" serve
	other_install_id=$STARTED_PROCESS_ID
	start_fake_ownserp "$BATS_TEST_TMPDIR/third/ownserp" serve
	other_replaced_id=$STARTED_PROCESS_ID
	sleep 0.5
	mv -f "$BATS_TEST_TMPDIR/new-build" "$BINARY"
	cp "$BATS_TEST_TMPDIR/other/ownserp" "$BATS_TEST_TMPDIR/third/ownserp.copy"
	mv -f "$BATS_TEST_TMPDIR/third/ownserp.copy" "$BATS_TEST_TMPDIR/third/ownserp"
	touch -t 209901010000 "$BINARY"
	link_tools "$SYSTEM_BIN" sleep
	fake_tool pgrep "printf '%s\\n' $replaced_id $other_command_id $other_install_id $other_replaced_id"
	run setup_run --binary "$BINARY"
	local alive=""
	for process_id in "$replaced_id" "$other_command_id" "$other_install_id" "$other_replaced_id"; do
		kill -0 "$process_id" 2>/dev/null && alive+="$process_id "
		kill -9 "$process_id" 2>/dev/null || true
	done
	[ "$status" -eq 0 ]
	[[ "$output" == *"(process IDs $replaced_id, $other_command_id)"* ]]
	[[ "$output" == *"stopped the old ownserp servers (process ID $replaced_id)"* ]]
	[ "$alive" = "$other_command_id $other_install_id $other_replaced_id " ]
}

@test "set-up-machine names the step and the rerun command when a termination signal stops it, and removes its staged file" {
	local pid status=0
	export STEP_STARTED="$BATS_TEST_TMPDIR/step-started" STEP_RELEASE="$BATS_TEST_TMPDIR/step-release"
	link_tools "$FAKE_BIN" sleep
	{
		printf '#!/bin/sh\ncase "$1" in\ncompletions)\n'
		held_step
		printf ';;\nesac\n'
	} >"$BINARY"
	PATH="$FAKE_BIN:$SYSTEM_BIN" "$BASH" "$REPO/scripts/tasks/set-up-machine.sh" --binary "$BINARY" >"$BATS_TEST_TMPDIR/run.log" 2>&1 3>&- &
	pid=$!
	wait_for_file "$STEP_STARTED" || {
		kill "$pid"
		false
	}
	[ -n "$(find "$XDG_DATA_HOME" -name '.ownserp.new.*')" ]
	kill -TERM "$pid"
	wait "$pid" || status=$?
	: >"$STEP_RELEASE"
	[ "$status" -eq 143 ]
	grep -qF "interrupted during: shell help; the machine setup did not finish; run: $REPO/scripts/setup.sh machine -- --binary $BINARY" "$BATS_TEST_TMPDIR/run.log"
	[ -z "$(find "$XDG_DATA_HOME" -name '.ownserp.new.*')" ]
	[ ! -e "$XDG_DATA_HOME/bash-completion/completions/ownserp" ]
}
