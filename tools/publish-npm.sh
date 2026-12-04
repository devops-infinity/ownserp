#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"
source "$REPO/tools/lib.sh"
require_bash 4.4

usage() {
	cat <<'USAGE'
Usage: tools/publish-npm.sh [--dry-run]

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

Needs Node.js 22 or newer, minisign, and a dist/ that holds the release's
ownserp-npm-package.tar.gz, sha256.sum, and sha256.sum.minisig: either
packaged from the current commit, or downloaded with HEAD at the release tag.

  --dry-run  pack and print the file list, publish nothing
  -h, --help show this

Environment:
  PUBLISH_POLL_ATTEMPTS  how many times to ask the registry for the new
                         version (default 24)
  PUBLISH_POLL_DELAY     seconds between those checks (default 10)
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

POLL_ATTEMPTS="${PUBLISH_POLL_ATTEMPTS:-24}"
POLL_DELAY="${PUBLISH_POLL_DELAY:-10}"
[[ "$POLL_ATTEMPTS" =~ ^[1-9][0-9]*$ ]] || usage_error "PUBLISH_POLL_ATTEMPTS must be a whole number of 1 or more, got: $POLL_ATTEMPTS"
[[ "$POLL_DELAY" =~ ^[0-9]+$ ]] || usage_error "PUBLISH_POLL_DELAY must be a whole number of seconds, got: $POLL_DELAY"

require_tool npm "install Node.js 22 or newer"
require_jq
require_tool tar "install tar"
require_tool minisign "run: brew install minisign"

PACK_DIR=""
PACKAGE_DIR=""
cleanup() {
	remove_temp_files
	if [[ -n "$PACK_DIR" ]]; then
		rm -rf -- "$PACK_DIR"
	fi
	if [[ -n "$PACKAGE_DIR" ]]; then
		rm -rf -- "$PACKAGE_DIR"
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

ARCHIVE_NAME="ownserp-npm-package.tar.gz"
ARCHIVE="$REPO/dist/$ARCHIVE_NAME"
CHECKSUMS="$REPO/dist/sha256.sum"
WORKSPACE_VERSION="$(workspace_version "$REPO")"
REPOSITORY_URL="$(workspace_field repository "$REPO")"
[[ "$REPOSITORY_URL" == https://github.com/*/* ]] || die "the workspace repository is $REPOSITORY_URL, not a github.com owner/name URL"
REPOSITORY_SLUG="${REPOSITORY_URL#https://github.com/}"

require_clean_tree
FETCH_HINT="download the signed release files with: gh release download v$WORKSPACE_VERSION --pattern $ARCHIVE_NAME --pattern sha256.sum --pattern sha256.sum.minisig --dir dist --clobber, or run tools/release.sh --package first"
if [[ -f "$REPO/dist/COMMIT" ]]; then
	require_dist_commit_at_head "$REPO/dist"
else
	TAG_COMMIT="$(git rev-parse -q --verify "refs/tags/v$WORKSPACE_VERSION^{commit}" || true)"
	[[ -n "$TAG_COMMIT" && "$TAG_COMMIT" == "$(git rev-parse HEAD)" ]] ||
		die "missing dist/COMMIT, and HEAD is not the tag v$WORKSPACE_VERSION; check out v$WORKSPACE_VERSION and $FETCH_HINT"
fi
[[ -f "$ARCHIVE" ]] || die "missing dist/$ARCHIVE_NAME; $FETCH_HINT"
[[ -f "$CHECKSUMS" && -f "$CHECKSUMS.minisig" ]] || die "missing dist/sha256.sum or dist/sha256.sum.minisig; $FETCH_HINT"
minisign -Vm "$CHECKSUMS" -p "$REPO/minisign.pub" >/dev/null 2>&1 ||
	die "dist/sha256.sum does not verify against minisign.pub; $FETCH_HINT"
EXPECTED_HASH="$(awk -v name="$ARCHIVE_NAME" '$2 == name || $2 == "*" name { print $1; exit }' "$CHECKSUMS")"
[[ -n "$EXPECTED_HASH" ]] || die "dist/sha256.sum does not list $ARCHIVE_NAME; $FETCH_HINT"
[[ "$(sha256_of "$ARCHIVE")" == "$EXPECTED_HASH" ]] ||
	die "dist/$ARCHIVE_NAME does not match its line in the signed dist/sha256.sum; $FETCH_HINT"

PACKAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ownserp-npm-package.XXXXXX")"
tar -xzf "$ARCHIVE" -C "$PACKAGE_DIR" --strip-components=1 || die "could not unpack dist/$ARCHIVE_NAME"
[[ -f "$PACKAGE_DIR/package.json" ]] || die "dist/$ARCHIVE_NAME holds no package.json under its top folder"
PACKAGE_NAME="$(jq -r .name "$PACKAGE_DIR/package.json")"
PACKAGE_VERSION="$(jq -r .version "$PACKAGE_DIR/package.json")"
[[ "$PACKAGE_NAME" == "@$REPOSITORY_SLUG" ]] || die "the generated package is $PACKAGE_NAME; check the dist config"
[[ "$PACKAGE_VERSION" == "$WORKSPACE_VERSION" ]] || die "the generated package is at $PACKAGE_VERSION but the workspace is at $WORKSPACE_VERSION; $FETCH_HINT"
npm whoami >/dev/null 2>&1 || die "npm is not authenticated; run tools/npm-auth-setup.sh first"

MCP_NAME="io.github.$REPOSITORY_SLUG"
PACKAGE_TMP="$(mktemp "$PACKAGE_DIR/package.json.XXXXXX")"
TEMP_FILES+=("$PACKAGE_TMP")
jq --arg mcpName "$MCP_NAME" 'if .mcpName == $mcpName then . else .mcpName = $mcpName end' \
	"$PACKAGE_DIR/package.json" >"$PACKAGE_TMP"
replace_file "$PACKAGE_TMP" "$PACKAGE_DIR/package.json"
jq -e --arg mcpName "$MCP_NAME" '.mcpName == $mcpName' "$PACKAGE_DIR/package.json" >/dev/null ||
	die "could not set mcpName in the generated package"

if [[ "$DRY_RUN" -eq 1 ]]; then
	npm pack "$PACKAGE_DIR" --dry-run --ignore-scripts
	exit 0
fi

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
		die "$PACKAGE_NAME $PACKAGE_VERSION is already on the registry from a different tarball, and a published version cannot be replaced; prepare the next version with tools/release.sh --prepare"
	replace_file "$CHECKSUM_TMP" "$CHECKSUM_FILE"
	log_line SUCCESS "$PACKAGE_NAME $PACKAGE_VERSION is already published from this tarball; wrote dist/ownserp-npm.sha256"
	log_line INFO "attach it with: gh release upload v$PACKAGE_VERSION dist/ownserp-npm.sha256"
	exit 0
fi

log_line INFO "publishing $PACKAGE_NAME $PACKAGE_VERSION from ${TARBALL##*/}"
if ! npm publish "$TARBALL" --access public --ignore-scripts 2>&1 | tee "$LOG" >&2; then
	if grep -q EOTP "$LOG"; then
		die "npm asked for a one-time code; run tools/npm-auth-setup.sh once with a granular token that bypasses two-factor authentication"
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
	die "npm accepted the publish but the registry still answers ${registry_version:-nothing} for $PACKAGE_VERSION after $POLL_ATTEMPTS checks, $POLL_DELAY seconds apart; dist/ownserp-npm.sha256 holds the tarball hash${view_error:+; the last npm view error: $view_error}"
fi
log_line SUCCESS "published $PACKAGE_NAME $PACKAGE_VERSION"
log_line INFO "attach it with: gh release upload v$PACKAGE_VERSION dist/ownserp-npm.sha256"
