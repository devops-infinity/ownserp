#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"
source "$REPO/scripts/tasks/lib.sh"
source "$REPO/scripts/tasks/release-lib.sh"
require_bash 4.4
shopt -s inherit_errexit

DIST_DIR="$REPO/dist"

usage() {
	cat <<'USAGE'
Usage: scripts/rehearse.sh

Test the files that the first step put into dist/: every file that sha256.sum
lists and dist/ holds matches its line, the binary of the host archive runs in an
empty home folder, names the version, and lists its tools, and the npm package
and the MCPB bundle carry the version. Nothing is installed or sent.

  -h, --help  show this
USAGE
}

no_arguments "$@"

TEST_DIR=""
trap '[[ -z "$TEST_DIR" ]] || rm -rf -- "$TEST_DIR"' EXIT

check_checksums() {
	local hash name checked=0
	while read -r hash name; do
		name="${name#\*}"
		[[ -n "$name" && -f "$DIST_DIR/$name" ]] || continue
		[[ "$(sha256_of "$DIST_DIR/$name")" == "$hash" ]] || die "dist/$name does not match its line in dist/sha256.sum"
		checked=$((checked + 1))
	done <"$DIST_DIR/sha256.sum"
	((checked > 0)) || die "dist/sha256.sum lists no file that dist/ holds"
	log_line SUCCESS "$checked files match dist/sha256.sum"
}

run_host_binary() {
	with_timeout 60 env -u SERPER_API_KEY HOME="$TEST_DIR/home" XDG_CONFIG_HOME="$TEST_DIR/home/config" XDG_DATA_HOME="$TEST_DIR/home/data" "$@"
}

check_host_binary() {
	local host archive binary version tool_count
	host="$(host_target)"
	archive="$DIST_DIR/ownserp-$host.tar.gz"
	[[ -f "$archive" ]] || die "dist/ holds no archive for $host, so its binary was not tested"
	mkdir -p "$TEST_DIR/host" "$TEST_DIR/home"
	tar -xzf "$archive" -C "$TEST_DIR/host"
	binary="$TEST_DIR/host/ownserp-$host/ownserp"
	[[ -x "$binary" ]] || die "$archive holds no ownserp binary"
	version="$(run_host_binary "$binary" --version)" || die "the binary for $host does not run"
	[[ " $version " == *" $CURRENT "* ]] || die "the binary for $host names $version, not $CURRENT"
	tool_count="$(run_host_binary "$binary" tools --json | jq -r 'if type == "array" then length else (.tools | length) end')" ||
		die "the binary for $host cannot list its tools"
	((tool_count > 0)) || die "the binary for $host lists no tool"
	log_line SUCCESS "the binary for $host answers $version and lists $tool_count tools"
}

check_npm_package() {
	local found
	mkdir -p "$TEST_DIR/npm"
	tar -xzf "$DIST_DIR/ownserp-npm-package.tar.gz" -C "$TEST_DIR/npm" --strip-components=1 || die "could not unpack dist/ownserp-npm-package.tar.gz"
	found="$(jq -r .version "$TEST_DIR/npm/package.json")"
	[[ "$found" == "$CURRENT" ]] || die "the npm package is at $found, not $CURRENT"
	log_line SUCCESS "the npm package is at $CURRENT"
}

check_mcpb_bundle() {
	local bundle="$DIST_DIR/ownserp-$CURRENT.mcpb" found
	[[ -f "$bundle" ]] || return 0
	found="$(python3 -I -c 'import json, sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as bundle:
    bundle.getinfo("server/ownserp")
    print(json.loads(bundle.read("manifest.json"))["version"])' "$bundle")" || die "${bundle##*/} is not a bundle with a manifest and a server"
	[[ "$found" == "$CURRENT" ]] || die "${bundle##*/} is at $found, not $CURRENT"
	log_line SUCCESS "the MCPB bundle is at $CURRENT"
}

load_current_version
require_tool python3
[[ -f "$DIST_DIR/sha256.sum" ]] || die "missing dist/sha256.sum; run scripts/rehearse.sh"
TEST_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ownserp-artifacts.XXXXXX")"
check_checksums
check_host_binary
check_npm_package
check_mcpb_bundle
