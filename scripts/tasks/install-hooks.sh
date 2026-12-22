#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"
source "$REPO/scripts/tasks/lib.sh"
require_bash 4.4

usage() {
	cat <<'USAGE'
Usage: scripts/setup.sh hooks [-- --remove]

Point git at the repository hooks in .githooks.

  --remove   unset core.hooksPath for this repository
  -h, --help show this
USAGE
}

REMOVE=0
while [[ $# -gt 0 ]]; do
	case "$1" in
	--remove)
		REMOVE=1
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

if [[ "$REMOVE" -eq 1 ]]; then
	unset_status=0
	git config --unset core.hooksPath || unset_status=$?
	# git config exits 5 when the key was never set
	((unset_status == 0 || unset_status == 5)) ||
		die "could not unset core.hooksPath (git config exit $unset_status), so the repository hooks may still run"
	log_line SUCCESS "repository hooks removed"
	exit 0
fi

[[ -d "$REPO/.githooks" ]] || die "the .githooks directory is missing"
chmod +x "$REPO"/.githooks/*
git config core.hooksPath .githooks
log_line SUCCESS "repository hooks installed from .githooks"
log_line INFO "pre-commit scans staged content for secrets; pre-push runs scripts/verify.sh"
