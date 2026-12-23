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

DRY_RUN=0
DIST_DIR="$REPO/dist"

usage() {
	cat <<'USAGE'
Usage: scripts/release.sh tag [-- --dry-run]

Require a clean tree on main equal to origin/main, a dist/ packaged for the
current version at HEAD, no existing tag for it, a git signing key, and a strict
gate pass recorded for this exact tree in the last 24 hours. Then create the
signed tag vX.Y.Z at HEAD and verify it against allowed_signers, as the release
workflow does. Never pushed. The release workflow is the only publisher.

  --dry-run   print every action and change nothing
  -h, --help  show this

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

require_dist_matches_head() {
	local branch head remote
	branch="$(git symbolic-ref --short -q HEAD || true)"
	[[ "$branch" == "main" ]] || die "HEAD is on ${branch:-a detached commit}, not main; tag the merged release commit on main"
	with_timeout 60 env GIT_TERMINAL_PROMPT=0 git fetch --quiet origin main </dev/null || die "could not fetch origin/main within 60 seconds to compare it with HEAD; check the network and the origin remote"
	head="$(git rev-parse HEAD)"
	remote="$(git rev-parse refs/remotes/origin/main)"
	[[ "$head" == "$remote" ]] || die "main is not equal to origin/main; pull or push main first"
	require_dist_commit_at_head "$DIST_DIR"
}

origin_tag_state() {
	local tag="$1" listing remote_object
	listing="$(with_timeout 30 env GIT_TERMINAL_PROMPT=0 git ls-remote origin "refs/tags/$tag" 2>/dev/null </dev/null)" || {
		printf 'unknown\n'
		return 0
	}
	remote_object="${listing%%[[:space:]]*}"
	if [[ -z "$remote_object" ]]; then
		printf 'absent\n'
	elif [[ "$remote_object" == "$(git rev-parse -q --verify "refs/tags/$tag" || true)" ]]; then
		printf 'same\n'
	else
		printf 'different\n'
	fi
}

require_no_tag() {
	local tag="v$CURRENT" tag_commit head_commit origin_state
	origin_state="$(origin_tag_state "$tag")"
	if ! tag_commit="$(git rev-parse -q --verify "refs/tags/$tag^{commit}")"; then
		case "$origin_state" in
		absent) return 0 ;;
		unknown) die "origin could not be asked whether $tag exists; check the network and the origin remote, then rerun scripts/release.sh tag" ;;
		*) die "origin already holds $tag, so that version is released; run git fetch --tags, then prepare a new version with scripts/release.sh prepare" ;;
		esac
	fi
	head_commit="$(git rev-parse HEAD)"
	die "$(existing_tag_advice "$tag" "$tag_commit" "$head_commit" "$origin_state")"
}

tag_release() {
	local signing_key head_commit verify_error
	require_clean_tree
	changelog_has_entries "$CURRENT" || die "CHANGELOG.md has no entries under ## [$CURRENT]; write them before tagging"
	require_packaged_dist "$CURRENT" "$DIST_DIR"
	find_timeout_runner
	require_dist_matches_head
	require_no_tag
	head_commit="$(git rev-parse HEAD)"
	signing_key="$(git config user.signingkey || true)"
	if [[ -z "$signing_key" ]]; then
		die "no git signing key is configured; set user.signingkey (RELEASING.md, Signing key)"
	fi
	require_strict_gate_pass tagged
	if [[ "$DRY_RUN" -eq 1 ]]; then
		log_line INFO "dry run: would create v$CURRENT at HEAD"
		return 0
	fi
	git tag -s "v$CURRENT" -m "OwnSERP $CURRENT" "$head_commit"
	if ! verify_error="$(git -c gpg.ssh.allowedSignersFile="$REPO/allowed_signers" tag -v "v$CURRENT" 2>&1 >/dev/null)"; then
		die "v$CURRENT is signed by a key that allowed_signers does not list, so the release workflow would refuse it: $verify_error; delete it with git tag -d v$CURRENT, then add the key to allowed_signers (RELEASING.md, Signing key)"
	fi
	log_line SUCCESS "created tag v$CURRENT at ${head_commit:0:12} (not pushed)"
	log_line INFO "push the tag with: git push origin v$CURRENT; .github/workflows/release.yml is the only publisher and builds, signs, and releases from the tag"
}

load_current_version
tag_release
[[ $DRY_RUN -eq 1 ]] || clean_build_data "$REPO" --limit-gb "$DEFAULT_BUILD_LIMIT_GB"
