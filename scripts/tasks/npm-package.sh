#!/usr/bin/env bash

PACKAGE_DIR=""
PACKAGE_NAME=""
PACKAGE_VERSION=""
ARCHIVE_NAME="ownserp-npm-package.tar.gz"

remove_npm_package() {
	remove_temp_files
	if [[ -n "$PACKAGE_DIR" ]]; then
		rm -rf -- "$PACKAGE_DIR"
	fi
}

# Unpacks the signed archive of dist/ into PACKAGE_DIR and adds mcpName, after every check a publish needs.
prepare_npm_package() {
	local archive="$REPO/dist/$ARCHIVE_NAME" checksums="$REPO/dist/sha256.sum"
	local workspace_version repository_url repository_slug tag_commit expected_hash mcp_name staged
	local fetch_hint="run scripts/rehearse.sh first: at the tag of a published release it takes the signed files from GitHub, and at any other commit it builds them"
	require_tool npm "install Node.js 22 or newer"
	require_jq
	require_tool tar "install tar"
	require_tool minisign "run: brew install minisign"
	workspace_version="$(workspace_version "$REPO")"
	repository_url="$(workspace_field repository "$REPO")"
	[[ "$repository_url" == https://github.com/*/* ]] || die "the workspace repository is $repository_url, not a github.com owner/name URL"
	repository_slug="${repository_url#https://github.com/}"

	require_clean_tree
	if [[ -f "$REPO/dist/COMMIT" ]]; then
		require_dist_commit_at_head "$REPO/dist"
	else
		tag_commit="$(git rev-parse -q --verify "refs/tags/v$workspace_version^{commit}" || true)"
		[[ -n "$tag_commit" && "$tag_commit" == "$(git rev-parse HEAD)" ]] ||
			die "missing dist/COMMIT, and HEAD is not the tag v$workspace_version; check out v$workspace_version and $fetch_hint"
	fi
	[[ -f "$archive" ]] || die "missing dist/$ARCHIVE_NAME; $fetch_hint"
	[[ -f "$checksums" && -f "$checksums.minisig" ]] || die "missing dist/sha256.sum or dist/sha256.sum.minisig; $fetch_hint"
	minisign -Vm "$checksums" -p "$REPO/minisign.pub" >/dev/null 2>&1 ||
		die "dist/sha256.sum does not verify against minisign.pub; $fetch_hint"
	expected_hash="$(awk -v name="$ARCHIVE_NAME" '$2 == name || $2 == "*" name { print $1; exit }' "$checksums")"
	[[ -n "$expected_hash" ]] || die "dist/sha256.sum does not list $ARCHIVE_NAME; $fetch_hint"
	[[ "$(sha256_of "$archive")" == "$expected_hash" ]] ||
		die "dist/$ARCHIVE_NAME does not match its line in the signed dist/sha256.sum; $fetch_hint"

	PACKAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ownserp-npm-package.XXXXXX")"
	tar -xzf "$archive" -C "$PACKAGE_DIR" --strip-components=1 || die "could not unpack dist/$ARCHIVE_NAME"
	[[ -f "$PACKAGE_DIR/package.json" ]] || die "dist/$ARCHIVE_NAME holds no package.json under its top folder"
	PACKAGE_NAME="$(jq -r .name "$PACKAGE_DIR/package.json")"
	PACKAGE_VERSION="$(jq -r .version "$PACKAGE_DIR/package.json")"
	[[ "$PACKAGE_NAME" == "@$repository_slug" ]] || die "the generated package is $PACKAGE_NAME; check the dist config"
	[[ "$PACKAGE_VERSION" == "$workspace_version" ]] || die "the generated package is at $PACKAGE_VERSION but the workspace is at $workspace_version; $fetch_hint"
	npm whoami >/dev/null 2>&1 || die "npm is not authenticated; run bash scripts/tasks/npm-auth-setup.sh first"

	mcp_name="io.github.$repository_slug"
	staged="$(mktemp "$PACKAGE_DIR/package.json.XXXXXX")"
	TEMP_FILES+=("$staged")
	jq --arg mcpName "$mcp_name" 'if .mcpName == $mcpName then . else .mcpName = $mcpName end' \
		"$PACKAGE_DIR/package.json" >"$staged"
	replace_file "$staged" "$PACKAGE_DIR/package.json"
	jq -e --arg mcpName "$mcp_name" '.mcpName == $mcpName' "$PACKAGE_DIR/package.json" >/dev/null ||
		die "could not set mcpName in the generated package"
}
