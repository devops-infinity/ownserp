#!/usr/bin/env bash

common_setup() {
	REPO="$(cd "$BATS_TEST_DIRNAME/../.." && pwd)"
	umask 022
	export HOME="$BATS_TEST_TMPDIR/home"
	mkdir -p "$HOME"
	local variable_name
	while IFS= read -r variable_name; do
		unset "$variable_name"
	done < <(compgen -e | grep -E '^(OWNSERP|DEVKIT)_' || true)
	unset SERPER_API_KEY GITHUB_TOKEN MCP_GITHUB_TOKEN GH_TOKEN XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME
	unset NO_COLOR CLICOLOR_FORCE COLUMNS
	unset NPM_CONFIG_USERCONFIG GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE CODEX_HOME CLAUDE_CONFIG_DIR
	export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 RUSTUP_AUTO_INSTALL=0
	export TMPDIR="$BATS_TEST_TMPDIR/scratch"
	mkdir -p "$TMPDIR"
	FAKE_BIN="$BATS_TEST_TMPDIR/fake"
	mkdir -p "$FAKE_BIN"
	export CALL_LOG="$BATS_TEST_TMPDIR/calls.log"
}

fake_tool() {
	printf '#!/bin/sh\n%s\n' "$2" >"$FAKE_BIN/$1"
	chmod +x "$FAKE_BIN/$1"
}

call_library() {
	# shellcheck disable=SC2016 # the child bash expands $1, not this shell
	"$BASH" -c 'set -Eeuo pipefail; source "$1/scripts/tasks/lib.sh"; shift; "$@"' _ "$REPO" "$@"
}

call_install_library() {
	# shellcheck disable=SC2016 # the child bash expands $1, not this shell
	"$BASH" -c 'set -Eeuo pipefail; source "$1/scripts/tasks/lib.sh"; INSTALL_PROGRAM=ownserp; source "$1/scripts/tasks/install-lib.sh"; shift; "$@"' _ "$REPO" "$@"
}

# The copy of bash carries the program path of an ownserp server, and runs the file named after its first argument.
start_fake_ownserp() {
	local program="$1" command="$2"
	mkdir -p "${program%/*}"
	cp "$BASH" "$program.copy"
	mv -f "$program.copy" "$program"
	printf 'trap "exit 0" TERM\nwhile :; do sleep 0.1; done\n' >"${program%/*}/$command"
	(cd "${program%/*}" && exec "$program" "$command") >/dev/null 2>&1 3>&- &
	# shellcheck disable=SC2034 # the tests read it
	STARTED_PROCESS_ID=$!
}

# The dev kit puts its publish guard first on PATH, and a link to that guard would find itself forever.
program_path() {
	local candidate
	while IFS= read -r candidate; do
		if [[ "$(readlink -f -- "$candidate")" != */guard ]]; then
			printf '%s\n' "$candidate"
			return 0
		fi
	done < <(type -aP "$1")
	return 1
}

link_tools() {
	local directory="$1" tool program
	shift
	mkdir -p "$directory"
	for tool in "$@"; do
		if ! program="$(program_path "$tool")"; then
			printf 'link_tools: %s is not installed\n' "$tool" >&2
			return 1
		fi
		ln -sf "$program" "$directory/$tool"
	done
}

commit_all() {
	local root="$1" message="${2:-one}"
	[[ -d "$root/.git" ]] || git -C "$root" init -q -b main
	git -C "$root" add -A
	git -C "$root" -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false commit -q --allow-empty -m "$message"
}

held_step() {
	cat <<'STEP'
: >"$STEP_STARTED"
i=0
while [ ! -e "$STEP_RELEASE" ] && [ "$i" -lt 300 ]; do
	sleep 0.1
	i=$((i + 1))
done
STEP
}

wait_for_file() {
	local file="$1" tries=0
	while [[ ! -e "$file" ]]; do
		((tries < 300)) || return 1
		sleep 0.1
		tries=$((tries + 1))
	done
}

sha256_hex() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | awk '{print $1}'
	else
		shasum -a 256 "$1" | awk '{print $1}'
	fi
}
