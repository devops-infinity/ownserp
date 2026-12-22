#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"
source "$REPO/scripts/tasks/lib.sh"
source "$REPO/scripts/tasks/npm-package.sh"
require_bash 4.4

usage() {
	cat <<'USAGE'
Usage: scripts/publish.sh npm-preview

Run every check that scripts/publish.sh npm makes on the signed archive
dist/ownserp-npm-package.tar.gz, then pack the package and print its file list.
Nothing is published.

  -h, --help  show this
USAGE
}

no_arguments "$@"

trap remove_npm_package EXIT
prepare_npm_package
npm pack "$PACKAGE_DIR" --dry-run --ignore-scripts
