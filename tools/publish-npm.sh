#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"
source "$REPO/tools/lib.sh"
require_bash 4.4

usage() {
	cat <<'USAGE'
Usage: tools/publish-npm.sh [--dry-run]

Publish the npm package that cargo-dist generated in target/distrib.

The script adds the mcpName field to the generated package.json before
publishing, so the published package is not byte-identical to the
ownserp-npm-package.tar.gz listed in the signed sha256.sum. The version and
the files are the same.

It packs the package with npm pack, publishes that exact tarball, and writes
its SHA-256 line to dist/ownserp-npm.sha256 and to stdout. Attach that file to
the GitHub release after the publish.

Needs Node.js 22 or newer, and a dist/ packaged from the current commit.

  --dry-run  pack and print the file list, publish nothing
  -h, --help show this
USAGE
}

DRY_RUN=0
while [[ $# -gt 0 ]]; do
	case "$1" in
	--dry-run)
		DRY_RUN=1
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		usage_error "unknown option: $1"
		;;
	esac
done

require_tool npm "install Node.js 22 or newer"
require_tool jq "run: brew install jq"

TEMP_FILES=()
PACK_DIR=""
cleanup() {
	if ((${#TEMP_FILES[@]})); then
		rm -f -- "${TEMP_FILES[@]}"
	fi
	if [[ -n "$PACK_DIR" ]]; then
		rm -rf -- "$PACK_DIR"
	fi
}
trap cleanup EXIT

PACKAGE_DIR="$REPO/target/distrib/ownserp-npm-package"
WORKSPACE_VERSION="$(workspace_version "$REPO")"
REPOSITORY_URL="$(workspace_field repository "$REPO")"
[[ "$REPOSITORY_URL" == https://github.com/*/* ]] || die "the workspace repository is $REPOSITORY_URL, not a github.com owner/name URL"
REPOSITORY_SLUG="${REPOSITORY_URL#https://github.com/}"

[[ -f "$PACKAGE_DIR/package.json" ]] || die "missing $PACKAGE_DIR; run tools/release.sh --package first"
PACKAGE_NAME="$(jq -r .name "$PACKAGE_DIR/package.json")"
PACKAGE_VERSION="$(jq -r .version "$PACKAGE_DIR/package.json")"
[[ "$PACKAGE_NAME" == "@$REPOSITORY_SLUG" ]] || die "the generated package is $PACKAGE_NAME; check the dist config"
[[ "$PACKAGE_VERSION" == "$WORKSPACE_VERSION" ]] || die "the generated package is at $PACKAGE_VERSION but the workspace is at $WORKSPACE_VERSION; rebuild with --package"
if [[ -n "$(git status --porcelain)" ]]; then
	die "the working tree is not clean; commit first"
fi
require_dist_commit_at_head "$REPO/dist"
npm whoami >/dev/null 2>&1 || die "npm is not authenticated; run tools/npm-auth-setup.sh first"

MCP_NAME="io.github.$REPOSITORY_SLUG"
PACKAGE_TMP="$(mktemp "$PACKAGE_DIR/package.json.XXXXXX")"
TEMP_FILES+=("$PACKAGE_TMP")
jq --arg mcpName "$MCP_NAME" 'if .mcpName == $mcpName then . else .mcpName = $mcpName end' \
	"$PACKAGE_DIR/package.json" >"$PACKAGE_TMP"
chmod 644 "$PACKAGE_TMP"
mv "$PACKAGE_TMP" "$PACKAGE_DIR/package.json"
jq -e --arg mcpName "$MCP_NAME" '.mcpName == $mcpName' "$PACKAGE_DIR/package.json" >/dev/null ||
	die "could not set mcpName in the generated package"

if [[ "$DRY_RUN" -eq 1 ]]; then
	(cd "$PACKAGE_DIR" && npm pack --dry-run)
	exit 0
fi

LOG="$(mktemp "${TMPDIR:-/tmp}/ownserp-npm-publish.XXXXXX")"
TEMP_FILES+=("$LOG")

PACK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ownserp-npm-pack.XXXXXX")"
TARBALL_NAME="$(npm pack "$PACKAGE_DIR" --pack-destination "$PACK_DIR" --json | jq -r '.[0].filename // empty')" ||
	die "npm pack failed; read the output above"
TARBALL="$PACK_DIR/${TARBALL_NAME##*/}"
[[ -n "$TARBALL_NAME" && -f "$TARBALL" ]] || die "npm pack did not write a tarball to $PACK_DIR"

log_line INFO "publishing $PACKAGE_NAME $PACKAGE_VERSION from ${TARBALL##*/}"
if ! npm publish "$TARBALL" --access public 2>&1 | tee "$LOG"; then
	if grep -q EOTP "$LOG"; then
		die "npm asked for a one-time code; run tools/npm-auth-setup.sh once with a granular token that bypasses two-factor authentication"
	fi
	die "npm publish failed; read the output above"
fi
registry_version=""
for _ in $(seq 1 24); do
	registry_version="$(npm view "$PACKAGE_NAME@$PACKAGE_VERSION" version 2>/dev/null || true)"
	[[ "$registry_version" == "$PACKAGE_VERSION" ]] && break
	sleep 10
done
[[ "$registry_version" == "$PACKAGE_VERSION" ]] || die "npm accepted the publish but the registry still answers ${registry_version:-nothing} for $PACKAGE_VERSION after 240 seconds"
log_line SUCCESS "published $PACKAGE_NAME $PACKAGE_VERSION"

CHECKSUM_FILE="$REPO/dist/ownserp-npm.sha256"
CHECKSUM_TMP="$(mktemp "$REPO/dist/.ownserp-npm.sha256.XXXXXX")"
TEMP_FILES+=("$CHECKSUM_TMP")
sha256_line_of "$TARBALL" >"$CHECKSUM_TMP"
chmod 644 "$CHECKSUM_TMP"
mv "$CHECKSUM_TMP" "$CHECKSUM_FILE"
cat "$CHECKSUM_FILE"
log_line INFO "attach it with: gh release upload v$PACKAGE_VERSION dist/ownserp-npm.sha256"
