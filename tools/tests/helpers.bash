#!/usr/bin/env bash

common_setup() {
	REPO="$(cd "$BATS_TEST_DIRNAME/../.." && pwd)"
	umask 022
	export HOME="$BATS_TEST_TMPDIR/home"
	mkdir -p "$HOME"
	local variable_name
	while IFS= read -r variable_name; do
		unset "$variable_name"
	done < <(compgen -e | grep '^OWNSERP_' || true)
	unset SERPER_API_KEY GITHUB_TOKEN MCP_GITHUB_TOKEN GH_TOKEN XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME
	unset NPM_CONFIG_USERCONFIG GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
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
	# shellcheck disable=SC2016
	"$BASH" -c 'set -Eeuo pipefail; source "$1/tools/lib.sh"; shift; "$@"' _ "$REPO" "$@"
}

link_tools() {
	local directory="$1" tool
	shift
	mkdir -p "$directory"
	for tool in "$@"; do
		if ! command -v "$tool" >/dev/null; then
			printf 'link_tools: %s is not installed\n' "$tool" >&2
			return 1
		fi
		ln -sf "$(command -v "$tool")" "$directory/$tool"
	done
}

commit_all() {
	local root="$1" message="${2:-one}"
	[[ -d "$root/.git" ]] || git -C "$root" init -q -b main
	git -C "$root" add -A
	git -C "$root" -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false commit -q --allow-empty -m "$message"
}
