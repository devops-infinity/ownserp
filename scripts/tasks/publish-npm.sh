#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"
source "$REPO/scripts/tasks/lib.sh"
source "$REPO/scripts/tasks/npm-package.sh"
require_bash 4.4

usage() {
	cat <<'USAGE'
Usage: scripts/publish.sh npm --dry-run, then the command it gives with --approve

Publish the npm package from the signed archive
dist/ownserp-npm-package.tar.gz.

The script verifies the minisign signature of dist/sha256.sum against
minisign.pub, checks the archive's SHA-256 against that list, and unpacks it
into a fresh temp folder. It then adds the mcpName field to package.json, so
the published package is not byte-identical to the archive in the signed list.
The version and the files are the same. npm runs no package script: pack and
publish both use --ignore-scripts.

It packs the package with npm pack and prints the tarball's SHA-256 line to
stdout before it publishes that exact tarball. When npm publish succeeds, the
line goes to dist/ownserp-npm.sha256 before the registry check starts. Attach
that file to the GitHub release after the publish. When the registry never
reports the new version, the packed tarball is kept and its folder is named.
A rerun after the registry took the version writes the hash file and exits 0
when the published tarball is the one it packed, and refuses otherwise. npm's
own output goes to stderr.

Needs Node.js 22 or newer, minisign, and a dist/ that scripts/rehearse.sh
filled: built from the current commit, or, with HEAD at the release tag, taken
from the published GitHub release.

A published version can never be replaced, so the script runs only as a step of
an approved plan. scripts/publish.sh npm-preview packs and prints the file list
and publishes nothing.

  -h, --help show this

Environment:
  PUBLISH_POLL_ATTEMPTS  how many times to ask the registry for the new
                         version (default 24)
  PUBLISH_POLL_DELAY     seconds between those checks (default 10)
USAGE
}

no_arguments "$@"

POLL_ATTEMPTS="${PUBLISH_POLL_ATTEMPTS:-24}"
POLL_DELAY="${PUBLISH_POLL_DELAY:-10}"
[[ "$POLL_ATTEMPTS" =~ ^[1-9][0-9]*$ ]] || usage_error "PUBLISH_POLL_ATTEMPTS must be a whole number of 1 or more, got: $POLL_ATTEMPTS"
[[ "$POLL_DELAY" =~ ^[0-9]+$ ]] || usage_error "PUBLISH_POLL_DELAY must be a whole number of seconds, got: $POLL_DELAY"

[[ "${DEVKIT_APPROVED:-0}" == 1 ]] ||
	die "this step publishes to npm, so it runs only from an approved plan: scripts/publish.sh npm --dry-run prints the plan, and the command it gives runs it once"

PACK_DIR=""
cleanup() {
	remove_npm_package
	if [[ -n "$PACK_DIR" ]]; then
		rm -rf -- "$PACK_DIR"
	fi
}
trap cleanup EXIT

npm_error_summary() {
	head -n 3 "$1" |
		sed -E \
			-e 's/npm_[A-Za-z0-9]+/[redacted]/g' \
			-e 's/(_authToken|_auth|_password)=[^[:space:]]*/\1=[redacted]/g' \
			-e 's#://[^/@[:space:]]+@#://[redacted]@#g' \
			-e 's/(Bearer|Basic) +[^[:space:]]+/\1 [redacted]/g' |
		tr '\n' ' ' | tr -c '[:print:]' '?'
}

prepare_npm_package

LOG="$(mktemp "${TMPDIR:-/tmp}/ownserp-npm-publish.XXXXXX")"
TEMP_FILES+=("$LOG")

PACK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ownserp-npm-pack.XXXXXX")"
PACK_JSON="$(npm pack "$PACKAGE_DIR" --pack-destination "$PACK_DIR" --json --ignore-scripts)" ||
	die "npm pack failed; read the output above"
TARBALL_NAME="$(jq -r '.[0].filename // empty' <<<"$PACK_JSON")"
LOCAL_INTEGRITY="$(jq -r '.[0].integrity // empty' <<<"$PACK_JSON")"
TARBALL="$PACK_DIR/${TARBALL_NAME##*/}"
[[ -n "$TARBALL_NAME" && -f "$TARBALL" ]] || die "npm pack did not write a tarball to $PACK_DIR"

CHECKSUM_FILE="$REPO/dist/ownserp-npm.sha256"
CHECKSUM_TMP="$(mktemp "$REPO/dist/.ownserp-npm.sha256.XXXXXX")"
TEMP_FILES+=("$CHECKSUM_TMP")
sha256_line_of "$TARBALL" >"$CHECKSUM_TMP"
cat "$CHECKSUM_TMP"

PUBLISHED_INTEGRITY="$(npm view "$PACKAGE_NAME@$PACKAGE_VERSION" dist.integrity 2>/dev/null || true)"
if [[ -n "$PUBLISHED_INTEGRITY" ]]; then
	[[ -n "$LOCAL_INTEGRITY" && "$PUBLISHED_INTEGRITY" == "$LOCAL_INTEGRITY" ]] ||
		die "$PACKAGE_NAME $PACKAGE_VERSION is already on the registry from a different tarball, and a published version cannot be replaced; prepare the next version with scripts/release.sh prepare"
	replace_file "$CHECKSUM_TMP" "$CHECKSUM_FILE"
	log_line SUCCESS "$PACKAGE_NAME $PACKAGE_VERSION is already published from this tarball; wrote dist/ownserp-npm.sha256"
	log_line INFO "attach it with: gh release upload v$PACKAGE_VERSION dist/ownserp-npm.sha256"
	exit 0
fi

log_line INFO "publishing $PACKAGE_NAME $PACKAGE_VERSION from ${TARBALL##*/}"
if ! npm publish "$TARBALL" --access public --ignore-scripts 2>&1 | tee "$LOG" >&2; then
	if grep -q EOTP "$LOG"; then
		die "npm asked for a one-time code; run bash scripts/tasks/npm-auth-setup.sh once with a granular token that bypasses two-factor authentication"
	fi
	die "npm publish failed; read the output above"
fi
replace_file "$CHECKSUM_TMP" "$CHECKSUM_FILE"
log_line INFO "wrote dist/ownserp-npm.sha256"

registry_version=""
view_error=""
VIEW_ERRORS="$(mktemp "${TMPDIR:-/tmp}/ownserp-npm-view.XXXXXX")"
TEMP_FILES+=("$VIEW_ERRORS")
for ((attempt = 1; attempt <= POLL_ATTEMPTS; attempt++)); do
	if ! registry_version="$(npm view "$PACKAGE_NAME@$PACKAGE_VERSION" version 2>"$VIEW_ERRORS")"; then
		registry_version=""
		view_error="$(npm_error_summary "$VIEW_ERRORS")"
	fi
	[[ "$registry_version" == "$PACKAGE_VERSION" ]] && break
	((attempt == POLL_ATTEMPTS)) || sleep "$POLL_DELAY"
done
if [[ "$registry_version" != "$PACKAGE_VERSION" ]]; then
	log_line INFO "kept the published tarball in $PACK_DIR"
	PACK_DIR=""
	printf '[RESUME] scripts/publish.sh npm --dry-run\n'
	die "npm accepted the publish but the registry still answers ${registry_version:-nothing} for $PACKAGE_VERSION after $POLL_ATTEMPTS checks, $POLL_DELAY seconds apart; dist/ownserp-npm.sha256 holds the tarball hash${view_error:+; the last npm view error: $view_error}"
fi
log_line SUCCESS "published $PACKAGE_NAME $PACKAGE_VERSION"
log_line INFO "attach it with: gh release upload v$PACKAGE_VERSION dist/ownserp-npm.sha256"
