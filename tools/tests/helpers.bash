#!/usr/bin/env bash

common_setup() {
	REPO="$(cd "$BATS_TEST_DIRNAME/../.." && pwd)"
	export HOME="$BATS_TEST_TMPDIR/home"
	mkdir -p "$HOME"
	local variable_name
	while IFS= read -r variable_name; do
		unset "$variable_name"
	done < <(compgen -e | grep '^OWNSERP_' || true)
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
		if command -v "$tool" >/dev/null; then
			ln -sf "$(command -v "$tool")" "$directory/$tool"
		fi
	done
}

commit_all() {
	local root="$1" message="${2:-one}"
	[[ -d "$root/.git" ]] || git -C "$root" init -q -b main
	git -C "$root" add -A
	git -C "$root" -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false commit -q --allow-empty -m "$message"
}
