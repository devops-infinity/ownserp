#!/usr/bin/env bash
set -Eeuo pipefail

CALLER_DIR="$PWD"
REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"
source "$REPO/scripts/tasks/lib.sh"
INSTALL_PROGRAM="ownserp"
source "$REPO/scripts/tasks/install-lib.sh"
source "$REPO/scripts/tasks/release-lib.sh"
require_bash 4.4
shopt -s inherit_errexit
trap 'stop_timed_command; exit 130' INT
trap 'stop_timed_command; exit 143' TERM

INSTALL_DIR=""
STAGE=""
DIST_DIR="$REPO/dist"

cleanup() {
	discard_staged_binary
	[[ -z "$STAGE" ]] || rm -rf -- "$STAGE"
}
trap cleanup EXIT

usage() {
	cat <<'USAGE'
Usage: scripts/install.sh archive [-- --dir <path>]

Install the host binary from the archive in dist/, which scripts/rehearse.sh
built from HEAD, into ~/.local/bin. The new binary must answer --version before
it replaces the old one. No running server is stopped: the script names each one
that still runs the old program.

  --dir <path>  install into this folder instead; a relative path starts from
                the project folder
  -h, --help    show this

Exit codes:
  0      the step finished
  1      a check failed
  2      the command line was wrong
  130    interrupted
  143    stopped by a termination signal
USAGE
}

while [[ $# -gt 0 ]]; do
	case "$1" in
	--dir)
		[[ $# -ge 2 && -n "$2" ]] || usage_error "--dir needs a path"
		INSTALL_DIR="$2"
		shift 2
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

install_directory() {
	absolute_path "${INSTALL_DIR:-$HOME/.local/bin}" "$CALLER_DIR"
}

install_host_binary() {
	local host="$1" archive install_dir stage
	archive="$DIST_DIR/ownserp-$host.tar.gz"
	install_dir="$(install_directory)"
	require_install_directory "$install_dir"
	if [[ "$host" == *windows* || ! -f "$archive" ]]; then
		die "dist/ holds no archive for $host, so $install_dir/ownserp was not replaced; run scripts/rehearse.sh on this machine first"
	fi
	stage="$REPO/target/install-stage"
	STAGE="$stage"
	rm -rf "$stage"
	mkdir -p "$stage"
	tar -xzf "$archive" -C "$stage"
	install_binary "$stage/ownserp-$host/ownserp" "$install_dir"
	rm -rf "$stage"
	STAGE=""
	warn_unless_first_on_path "$install_dir"
	list_servers_to_reconnect "$install_dir"
}

load_current_version
require_packaged_dist "$CURRENT" "$DIST_DIR"
require_dist_commit_at_head "$DIST_DIR"
install_host_binary "$(host_target)"
