#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"
source "$REPO/scripts/tasks/lib.sh"
source "$REPO/scripts/tasks/release-lib.sh"
require_bash 4.4
shopt -s inherit_errexit
trap 'stop_timed_command; exit 130' INT
trap 'stop_timed_command; exit 143' TERM

VERSION=""
BUMP=""
DRY_RUN=0
PREPARING=0
PREPARE_MARKER="./.stamp.prepare"
PREPARE_FILES=()
for prepare_file in "${VERSION_STAMPED_FILES[@]}" CHANGELOG.md; do
	[[ ! -f "$prepare_file" ]] || PREPARE_FILES+=("$prepare_file")
done

restore_prepared_files() {
	local staged_file
	remove_temp_files
	for staged_file in ./.stamp.* ./mcpb/.stamp.*; do
		[[ "$staged_file" == "$PREPARE_MARKER" || ! -e "$staged_file" ]] || rm -f -- "$staged_file"
	done
	if git checkout -- "${PREPARE_FILES[@]}" 2>/dev/null; then
		rm -f -- "$PREPARE_MARKER"
		log_line INFO "prepare stopped before it finished, so the files it touched were restored"
	else
		log_line FAILED "prepare stopped before it finished and could not restore the files it touched; restore them with: git checkout -- ${PREPARE_FILES[*]}, then remove ${PREPARE_MARKER#./}"
	fi
}

cleanup() {
	if [[ $PREPARING -eq 1 ]]; then
		restore_prepared_files
	fi
	remove_temp_files
}
trap cleanup EXIT

usage() {
	cat <<'USAGE'
Usage: scripts/release.sh prepare -- (--patch | --minor | --major | --version X.Y.Z) [--dry-run]

Set the next version in Cargo.toml, the ownserp-core requirement, Cargo.lock,
server.json, mcpb/manifest.json, the Dockerfile label, the README install
snippet, the supported line of SECURITY.md, and every [Unreleased] of
UPGRADING.md, add the CHANGELOG heading and its compare link, and move any notes
under [Unreleased] to the new heading. The diff is left in the working tree for
review. A failure restores the files it touched, and files an interrupted run
left behind stop it. Nothing is committed, pushed, or published.

  --patch          bump the patch number
  --minor          bump the minor number
  --major          bump the major number
  --version X.Y.Z  use this exact version instead of a computed one
  --dry-run        print every action and change nothing
  -h, --help       show this

Release order on this machine:
  1. scripts/release.sh prepare -- --patch, then edit CHANGELOG.md
  2. commit the bump on a release branch and merge it into main
  3. scripts/verify.sh --strict, then scripts/rehearse.sh on macOS, so the two
     Darwin targets are built and tested
  4. scripts/release.sh tag, then push the tag; the release workflow checks the
     tag, builds, waits for approval of the release environment, signs, and
     publishes the release

Exit codes:
  0      the step finished
  1      a check failed
  2      the command line was wrong
  130    interrupted
  143    stopped by a termination signal
USAGE
}

set_bump() {
	[[ -z "$BUMP" && -z "$VERSION" ]] || usage_error "choose one of --patch, --minor, --major, or --version"
	BUMP="$1"
}

while [[ $# -gt 0 ]]; do
	case "$1" in
	--patch | --minor | --major)
		set_bump "${1#--}"
		shift
		;;
	--version)
		[[ $# -ge 2 ]] || usage_error "--version needs X.Y.Z"
		[[ -z "$BUMP" && -z "$VERSION" ]] || usage_error "choose one of --patch, --minor, --major, or --version"
		VERSION="$2"
		shift 2
		;;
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

load_current_version

bump_version() {
	local current="$1" kind="$2" major minor patch
	IFS=. read -r major minor patch <<<"$current"
	case "$kind" in
	patch) patch=$((10#$patch + 1)) ;;
	minor) minor=$((10#$minor + 1)) && patch=0 ;;
	major) major=$((10#$major + 1)) && minor=0 && patch=0 ;;
	*) die "unknown bump: $kind" ;;
	esac
	printf '%s.%s.%s\n' "$major" "$minor" "$patch"
}

version_gt() {
	local left="$1" right="$2"
	[[ "$(printf '%s\n%s\n' "$left" "$right" | sort -V | tail -n 1)" == "$left" && "$left" != "$right" ]]
}

require_no_leftovers() {
	local file
	local -a candidates=(./.stamp.* ./mcpb/.stamp.*) leftovers=()
	while IFS= read -r file; do
		candidates+=("./$file.bak")
	done < <(version_stamped_files text)
	for file in "${candidates[@]}"; do
		if [[ -e "$file" ]]; then
			leftovers+=("${file#./}")
		fi
	done
	((${#leftovers[@]} == 0)) ||
		die "an interrupted prepare left ${leftovers[*]}; remove them, check git diff, restore with: git checkout -- ${PREPARE_FILES[*]}, then run scripts/release.sh prepare again"
}

claim_prepare_marker() {
	(
		set -o noclobber
		: >"$PREPARE_MARKER"
	) 2>/dev/null ||
		die "${PREPARE_MARKER#./} exists, so another prepare is running or one was interrupted; wait for it, or check git diff, restore with: git checkout -- ${PREPARE_FILES[*]}, and remove ${PREPARE_MARKER#./}"
}

prepare() {
	local new="$1" date
	require_no_leftovers
	require_clean_tree
	version_gt "$new" "$CURRENT" || die "$new is not newer than $CURRENT"
	date="$(date +%F)"
	log_line INFO "preparing $CURRENT -> $new"
	if [[ "$DRY_RUN" -eq 1 ]]; then
		log_line INFO "dry run: would set the version in Cargo.toml, the ownserp-core requirement, Cargo.lock, server.json, mcpb/manifest.json, the Dockerfile label, the README install snippet, the supported line of SECURITY.md, and every [Unreleased] of UPGRADING.md"
		log_line INFO "dry run: would add the CHANGELOG heading ## [$new] - $date, move the [Unreleased] notes under it, and add its compare link"
		return 0
	fi
	claim_prepare_marker
	PREPARING=1
	stamp_version "$REPO" "$CURRENT" "$new"
	cargo metadata --format-version 1 >/dev/null
	insert_changelog_heading "$REPO" "$new" "$date"
	add_changelog_link "$REPO" "$new" "$CURRENT"
	verify_version_stamps "$REPO" "$new"
	rm -f -- "$PREPARE_MARKER"
	PREPARING=0
	log_line SUCCESS "prepared $new"
	log_line INFO "next: write the CHANGELOG entries, commit on a release branch, and merge into main"
}

if [[ -n "$VERSION" ]]; then
	NEXT="$VERSION"
elif [[ -n "$BUMP" ]]; then
	NEXT="$(bump_version "$CURRENT" "$BUMP")"
else
	die "prepare needs --patch, --minor, --major, or --version"
fi
[[ "$NEXT" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "version must look like X.Y.Z, got: $NEXT"
prepare "$NEXT"
