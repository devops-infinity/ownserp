#!/usr/bin/env bash

CURRENT=""

load_current_version() {
	require_cargo
	require_jq
	CURRENT="$(workspace_version "$REPO")"
	[[ "$CURRENT" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "could not read the workspace version, got: $CURRENT"
}

changelog_has_entries() {
	local version="$1"
	awk -v needle="## [$version]" '
		index($0, needle) == 1 { inside=1; next }
		inside && /^## / { exit }
		inside && /[^[:space:]]/ { found=1; exit }
		END { exit(found ? 0 : 1) }
	' CHANGELOG.md
}

require_strict_gate_pass() {
	gate_pass_recorded "$REPO" strict ||
		die "no strict gate pass is recorded for this exact tree in the last 24 hours, so nothing was $1; run: scripts/verify.sh --strict"
	log_line SUCCESS "a strict gate pass is recorded for this exact tree in the last 24 hours"
}
