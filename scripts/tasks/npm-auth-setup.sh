#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$REPO/scripts/tasks/lib.sh"
require_bash 4.4

usage() {
	cat <<'USAGE'
Usage: bash scripts/tasks/npm-auth-setup.sh

Store a granular npm access token for publishing, so npm publish never asks
for a one-time code.

Create the token once at https://www.npmjs.com/settings/<your-user>/tokens:
choose Granular Access Token, allow read and write for the
@devops-infinity/ownserp package only, set the shortest expiry that covers the
release, and tick "Bypass two-factor authentication".

Run it by hand in a terminal: the dev kit closes standard input, so no script
of scripts/ starts it. The token is read from this terminal with echo off. It is written only to
your user npmrc, with owner-only permissions, and never printed.
USAGE
}

no_arguments "$@"

require_tool npm "install Node.js 22 or newer"

NPMRC="${NPM_CONFIG_USERCONFIG:-$HOME/.npmrc}"
NPMRC_TARGET="$(readlink -f -- "$NPMRC" 2>/dev/null || true)"
NPMRC_TARGET="${NPMRC_TARGET:-$NPMRC}"
NPMRC_DIRECTORY="$(dirname -- "$NPMRC_TARGET")"
KEY="//registry.npmjs.org/:_authToken="

[[ -d "$NPMRC_DIRECTORY" && -w "$NPMRC_DIRECTORY" ]] ||
	die "cannot write $NPMRC_TARGET, because $NPMRC_DIRECTORY is missing or not writable; create $NPMRC_DIRECTORY, or point NPM_CONFIG_USERCONFIG at a file in an existing folder"

log_line INFO "paste the granular token, then press Enter (input is hidden)"
IFS= read -rs TOKEN
printf '\n' >&2
[[ -n "${TOKEN//[[:space:]]/}" ]] || die "no token entered"

umask 077
SCRATCH="$(mktemp "$NPMRC_DIRECTORY/.npmrc.XXXXXX")"
trap 'rm -f "$SCRATCH"' EXIT
if [[ -f "$NPMRC_TARGET" ]]; then
	grep_status=0
	grep -vF "$KEY" "$NPMRC_TARGET" >"$SCRATCH" || grep_status=$?
	((grep_status <= 1)) || die "could not read $NPMRC_TARGET, so it is unchanged"
fi
printf '%s%s\n' "$KEY" "$TOKEN" >>"$SCRATCH"
chmod 600 "$SCRATCH"
set +e
WHO="$(NPM_CONFIG_USERCONFIG="$SCRATCH" npm whoami 2>&1)"
STATUS=$?
set -e
unset TOKEN
if [[ "$STATUS" -ne 0 ]]; then
	die "the token was not accepted, so $NPMRC is unchanged: $WHO"
fi
mv "$SCRATCH" "$NPMRC_TARGET"
chmod 600 "$NPMRC_TARGET"
log_line SUCCESS "npm authenticated as $WHO; publishing no longer needs a one-time code"
