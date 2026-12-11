#!/usr/bin/env bash
set -Eeuo pipefail

CALLER_DIR="$PWD"
REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"
source "$REPO/tools/lib.sh"
require_bash 4.4
shopt -s inherit_errexit
trap 'stop_timed_command; exit 130' INT
trap 'stop_timed_command; exit 143' TERM

MODE=""
VERSION=""
BUMP=""
DRY_RUN=0
UNSIGNED=0
INSTALL_DIR=""
DIST_DIR="$REPO/dist"
STAGE=""
OUT_DIR=""
OLD_DIR=""
TARGETS=()
BUILT=()
SKIPPED=()
PREPARING=0
PREPARE_MARKER="./.stamp.prepare"
PREPARE_FILES=()
for prepare_file in Cargo.toml crates/ownserp/Cargo.toml Cargo.lock README.md server.json mcpb/manifest.json Dockerfile CHANGELOG.md; do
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
	discard_staged_binary
	if [[ $PREPARING -eq 1 ]]; then
		restore_prepared_files
	fi
	if [[ -n "$STAGE" ]]; then
		rm -rf "$STAGE"
	fi
	if [[ -n "$OUT_DIR" ]]; then
		rm -rf "$OUT_DIR"
	fi
	if [[ -n "$OLD_DIR" ]]; then
		if [[ -e "$DIST_DIR" ]]; then
			rm -rf -- "$OLD_DIR"
		else
			mv -- "$OLD_DIR" "$DIST_DIR"
		fi
	fi
	remove_temp_files
}
trap cleanup EXIT

usage() {
	cat <<'USAGE'
Usage: tools/release.sh --prepare (--patch | --minor | --major | --version X.Y.Z) [--dry-run]
       tools/release.sh --package [--dir <path>] [--dry-run]
       tools/release.sh --tag [--unsigned] [--dry-run]

Everything runs on this machine. Nothing is committed, pushed, or published.

  --prepare        set the next version in Cargo.toml, the ownserp-core
                   requirement, Cargo.lock, server.json, mcpb/manifest.json,
                   the Dockerfile label, and the README install snippet, add
                   the CHANGELOG heading and its compare link, and move any
                   notes under [Unreleased] to the new heading. The diff is
                   left in the working tree for review. A failure restores
                   the files it touched, and files an interrupted run left
                   behind stop it.
  --package        require a clean tree, run the strict tools/verify.sh
                   unless a strict pass is recorded for this exact tree in
                   the last 24 hours, build every
                   cargo-dist target this host supports, write the archives,
                   installers, Homebrew formula, and npm package into a temp
                   folder, and swap it into dist/ only when every step worked,
                   with dist/COMMIT naming the commit it was built from,
                   write the CycloneDX SBOM with the host binary and build
                   the MCPB bundle, list both and the installers dist leaves
                   out in sha256.sum, sign sha256.sum
                   with minisign when the key is present, and, after the
                   swap, install the host binary into ~/.local/bin, or
                   into the folder --dir names.
                   Run this on macOS to include the two Darwin targets, and
                   on Windows for the Windows target; a target that needs
                   another host is skipped. A set that skips a target is
                   refused unless OWNSERP_ALLOW_PARTIAL=1 is set.
                   Needs cargo-dist, cargo-auditable, cargo-zigbuild, zig,
                   zip, jq, and tar; dist builds every binary with
                   cargo auditable, as the release workflow does.
  --tag            require a clean tree on main equal to origin/main, a
                   dist/ packaged for the current version at HEAD, no
                   existing tag for it, and a git signing key. Then reuse a
                   strict gate pass recorded for this exact tree in the last
                   24 hours, or run the strict gate once; a gate run that
                   moves HEAD, changes the tree, or records no strict pass
                   tags nothing. Last, create the signed tag vX.Y.Z at the
                   checked commit and verify it with git tag -v. Never
                   pushed. The release workflow is the only publisher.
  --patch          bump the patch number (with --prepare)
  --minor          bump the minor number (with --prepare)
  --major          bump the major number (with --prepare)
  --version X.Y.Z  use this exact version instead of a computed one
  --unsigned       make an annotated tag when no signing key is configured
  --dir <path>     install the host binary into this folder (with --package);
                   a relative path starts from the folder you ran this in
  --dry-run        print every action and change nothing
  -h, --help       show this

Release order on this machine:
  1. tools/release.sh --prepare --patch, then edit CHANGELOG.md
  2. commit the bump on a release branch and merge it into main
  3. tools/release.sh --package on macOS, so the two Darwin targets are built
  4. tools/release.sh --tag, then push the tag; the release workflow checks
     the tag, builds, waits for approval of the release environment, signs,
     and publishes the release

Exit codes:
  0      the step finished
  1      a check failed
  2      the command line was wrong
  130    interrupted
  143    stopped by a termination signal
USAGE
}

set_mode() {
	if [[ -n "$MODE" ]]; then
		usage_error "choose one mode: --prepare, --package, or --tag; --tag runs after --package, so run --package, then --tag"
	fi
	MODE="$1"
}

set_bump() {
	[[ -z "$BUMP" && -z "$VERSION" ]] || usage_error "choose one of --patch, --minor, --major, or --version"
	BUMP="$1"
}

while [[ $# -gt 0 ]]; do
	case "$1" in
	--prepare)
		set_mode prepare
		shift
		;;
	--package)
		set_mode package
		shift
		;;
	--tag)
		set_mode tag
		shift
		;;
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
	--unsigned)
		UNSIGNED=1
		shift
		;;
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

[[ -n "$MODE" ]] || usage_error "choose --prepare, --package, or --tag"
[[ $UNSIGNED -eq 0 || "$MODE" == tag ]] || usage_error "--unsigned applies to --tag only"
[[ -z "$INSTALL_DIR" || "$MODE" == package ]] || usage_error "--dir applies to --package only"
require_cargo
require_jq

CURRENT="$(workspace_version "$REPO")"
[[ "$CURRENT" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "could not read the workspace version, got: $CURRENT"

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

changelog_has_entries() {
	local version="$1"
	awk -v needle="## [$version]" '
		index($0, needle) == 1 { inside=1; next }
		inside && /^## / { exit }
		inside && /[^[:space:]]/ { found=1; exit }
		END { exit(found ? 0 : 1) }
	' CHANGELOG.md
}

require_no_leftovers() {
	local file
	local -a leftovers=()
	for file in ./.stamp.* ./mcpb/.stamp.* ./Cargo.toml.bak ./crates/ownserp/Cargo.toml.bak ./README.md.bak ./Dockerfile.bak; do
		if [[ -e "$file" ]]; then
			leftovers+=("${file#./}")
		fi
	done
	((${#leftovers[@]} == 0)) ||
		die "an interrupted --prepare left ${leftovers[*]}; remove them, check git diff, restore with: git checkout -- ${PREPARE_FILES[*]}, then run --prepare again"
}

claim_prepare_marker() {
	(
		set -o noclobber
		: >"$PREPARE_MARKER"
	) 2>/dev/null ||
		die "${PREPARE_MARKER#./} exists, so another --prepare is running or one was interrupted; wait for it, or check git diff, restore with: git checkout -- ${PREPARE_FILES[*]}, and remove ${PREPARE_MARKER#./}"
}

prepare() {
	local new="$1" date
	require_no_leftovers
	require_clean_tree
	version_gt "$new" "$CURRENT" || die "$new is not newer than $CURRENT"
	date="$(date +%F)"
	log_line INFO "preparing $CURRENT -> $new"
	if [[ "$DRY_RUN" -eq 1 ]]; then
		log_line INFO "dry run: would set the version in Cargo.toml, the ownserp-core requirement, Cargo.lock, server.json, mcpb/manifest.json, the Dockerfile label, and the README install snippet"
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

write_sbom() {
	local host="$1" sbom_stage binary sbom epoch
	sbom_stage="$REPO/target/sbom-stage"
	STAGE="$sbom_stage"
	rm -rf "$sbom_stage"
	mkdir -p "$sbom_stage"
	if [[ -f "$OUT_DIR/ownserp-$host.tar.gz" ]]; then
		tar -xzf "$OUT_DIR/ownserp-$host.tar.gz" -C "$sbom_stage"
	elif [[ -f "$OUT_DIR/ownserp-$host.zip" ]]; then
		require_tool unzip
		unzip -q "$OUT_DIR/ownserp-$host.zip" -d "$sbom_stage"
	else
		die "missing the $host archive in $OUT_DIR; the SBOM step runs the binary built for this host"
	fi
	binary="$(find "$sbom_stage" -type f \( -name ownserp -o -name ownserp.exe \) -print -quit)"
	[[ -n "$binary" ]] || die "the $host archive holds no ownserp binary"
	sbom="$OUT_DIR/$(sbom_file_name "$CURRENT")"
	epoch="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}"
	SOURCE_DATE_EPOCH="$epoch" "$binary" sbom --lockfile "$REPO/Cargo.lock" --output "$sbom" >/dev/null ||
		die "ownserp sbom failed; $sbom was not written"
	jq -e '.bomFormat == "CycloneDX" and (.components | length > 0)' "$sbom" >/dev/null ||
		die "$sbom is not a CycloneDX document with components"
	sha256_line_of "$sbom" >>"$OUT_DIR/sha256.sum"
	rm -rf "$sbom_stage"
	STAGE=""
	log_line SUCCESS "wrote ${sbom##*/}"
}

require_package_tools() {
	require_tool dist "run: cargo install --locked cargo-dist --version 0.34.0"
	require_tool cargo-auditable "run: cargo install --locked cargo-auditable; Cargo.toml sets cargo-auditable = true, so dist builds with cargo auditable"
	require_tool cargo-zigbuild "run: cargo install --locked cargo-zigbuild"
	require_tool zig
	require_tool zip
	require_jq
	require_tool tar
}

plan_targets() {
	local plan
	plan="$(dist plan --tag="v$CURRENT" --output-format=json | jq -r '.ci.github.artifacts_matrix.include[].targets[]' | sort -u)" ||
		die "dist plan failed"
	[[ -n "$plan" ]] || die "dist plan returned no targets"
	mapfile -t TARGETS <<<"$plan"
}

build_targets() {
	local host="$1" target manifests="$REPO/target/dist-manifests"
	rm -rf -- target/distrib target/dist-manifests
	mkdir -p target/distrib target/dist-manifests
	OUT_DIR="$(mktemp -d "$REPO/target/dist-build.XXXXXX")"
	chmod 755 "$OUT_DIR"
	for target in "${TARGETS[@]}"; do
		if [[ "$target" == *-apple-darwin && "$host" != *-apple-darwin && -z "${SDKROOT:-}" ]]; then
			SKIPPED+=("$target")
			log_line WARNING "$target needs macOS or an Apple SDK; build it on the Mac"
			continue
		fi
		if [[ "$target" == *-windows-* && "$host" != *-windows-* ]]; then
			SKIPPED+=("$target")
			log_line WARNING "$target needs a Windows host; build it on Windows"
			continue
		fi
		if dist build --tag="v$CURRENT" --artifacts=local --target="$target" --no-local-paths --output-format=json >"$manifests/$target.json"; then
			cp "$manifests/$target.json" "target/distrib/$target-dist-manifest.json"
			BUILT+=("$target")
			log_line SUCCESS "built $target"
		else
			die "$target failed to build"
		fi
	done
	[[ ${#BUILT[@]} -gt 0 ]] || die "no target built"
	dist build --tag="v$CURRENT" --artifacts=global --no-local-paths
	find target/distrib -maxdepth 1 -type f -exec cp -p {} "$OUT_DIR"/ \;
	list_installer_checksums "$OUT_DIR"
	if ((${#SKIPPED[@]})); then
		log_line WARNING "skipped targets: ${SKIPPED[*]}"
		log_line WARNING "the installers and formula still name every target; build the skipped ones on their own host before publishing"
		if [[ "${OWNSERP_ALLOW_PARTIAL:-0}" != "1" ]]; then
			die "built ${#BUILT[@]} of ${#TARGETS[@]} targets; run --package on macOS for the Darwin targets and on Windows for the Windows target, or set OWNSERP_ALLOW_PARTIAL=1 to publish this partial set on purpose"
		fi
	fi
}

sign_checksums() {
	if command -v minisign >/dev/null 2>&1 && [[ -f "${HOME}/.minisign/minisign.key" ]]; then
		minisign -Sm "$OUT_DIR/sha256.sum" -s "${HOME}/.minisign/minisign.key" >/dev/null
		cp "$REPO/minisign.pub" "$OUT_DIR/minisign.pub"
		minisign -Vm "$OUT_DIR/sha256.sum" -p "$REPO/minisign.pub" >/dev/null 2>&1 ||
			die "the signature does not verify against $REPO/minisign.pub; check that the signing key matches the published key"
		log_line SUCCESS "signed sha256.sum with minisign"
	else
		log_line WARNING "minisign or ~/.minisign/minisign.key is missing; sha256.sum is unsigned"
	fi
}

build_mcpb() {
	local archive stage bundle
	archive="$OUT_DIR/ownserp-x86_64-unknown-linux-gnu.tar.gz"
	[[ -f "$archive" ]] || die "missing $archive; the MCPB bundle needs the Linux x86_64 build"
	stage="$REPO/target/package-stage"
	STAGE="$stage"
	rm -rf "$stage"
	mkdir -p "$stage/unpack" "$stage/bundle/server"
	tar -xzf "$archive" -C "$stage/unpack"
	install -m 0755 "$stage/unpack/ownserp-x86_64-unknown-linux-gnu/ownserp" "$stage/bundle/server/ownserp"
	cp mcpb/manifest.json "$stage/bundle/manifest.json"
	find "$stage/bundle" -exec touch -t 198001010000 {} +
	bundle="$OUT_DIR/ownserp-$CURRENT.mcpb"
	(cd "$stage/bundle" && zip -qXr "$bundle" manifest.json server)
	sha256_line_of "$bundle" >"$bundle.sha256"
	cat "$bundle.sha256" >>"$OUT_DIR/sha256.sum"
	rm -rf "$stage"
	STAGE=""
	log_line SUCCESS "wrote ${bundle##*/}"
}

swap_dist() {
	git rev-parse HEAD >"$OUT_DIR/COMMIT"
	if [[ -e "$DIST_DIR" ]]; then
		OLD_DIR="$OUT_DIR.old"
		mv "$DIST_DIR" "$OLD_DIR"
	fi
	mv "$OUT_DIR" "$DIST_DIR" || die "could not move the finished build into $DIST_DIR"
	OUT_DIR=""
	if [[ -n "$OLD_DIR" ]]; then
		rm -rf -- "$OLD_DIR"
		OLD_DIR=""
	fi
	log_line SUCCESS "swapped the finished build into $DIST_DIR"
}

install_directory() {
	absolute_path "${INSTALL_DIR:-$HOME/.local/bin}" "$CALLER_DIR"
}

install_host_binary() {
	local host="$1" archive install_dir stage
	archive="$DIST_DIR/ownserp-$host.tar.gz"
	if [[ "$host" == *windows* || ! -f "$archive" ]]; then
		log_line WARNING "no host archive for $host; the local binary was not replaced"
		return 0
	fi
	install_dir="$(install_directory)"
	stage="$REPO/target/install-stage"
	STAGE="$stage"
	rm -rf "$stage"
	mkdir -p "$stage"
	tar -xzf "$archive" -C "$stage"
	install_binary "$stage/ownserp-$host/ownserp" "$install_dir"
	rm -rf "$stage"
	STAGE=""
	warn_unless_first_on_path "$install_dir"
}

run_strict_gate() {
	if gate_pass_recorded "$REPO" strict; then
		log_line SUCCESS "a strict gate pass is recorded for this exact tree in the last 24 hours; not running the gate again"
		return 0
	fi
	"$REPO/tools/verify.sh" --strict
}

package() {
	local host
	require_clean_tree
	changelog_has_entries "$CURRENT" || die "CHANGELOG.md has no entries under ## [$CURRENT]; write them before packaging"
	host="$(host_target)"
	if [[ "$DRY_RUN" -eq 1 ]]; then
		log_line INFO "dry run: would run tools/verify.sh, build every cargo-dist target this host supports, and write the archives, installers, formula, npm package, and $(sbom_file_name "$CURRENT") under $DIST_DIR"
		return 0
	fi
	require_package_tools
	require_install_directory "$(install_directory)"
	use_pinned_toolchain "$REPO" "builds the release"
	run_strict_gate
	plan_targets
	build_targets "$host"
	write_sbom "$host"
	build_mcpb
	sign_checksums
	swap_dist
	install_host_binary "$host"
	if [[ -f "$DIST_DIR/ownserp.rb" ]]; then
		log_line INFO "the Homebrew formula is $DIST_DIR/ownserp.rb"
	fi
	log_line INFO "next: run tools/release.sh --tag, then push the tag; the release workflow publishes"
}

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
	elif [[ "$remote_object" == "$(git rev-parse "refs/tags/$tag")" ]]; then
		printf 'same\n'
	else
		printf 'different\n'
	fi
}

require_no_tag() {
	local tag="v$CURRENT" tag_commit head_commit origin_state
	tag_commit="$(git rev-parse -q --verify "refs/tags/$tag^{commit}")" || return 0
	head_commit="$(git rev-parse HEAD)"
	origin_state="$(origin_tag_state "$tag")"
	die "$(existing_tag_advice "$tag" "$tag_commit" "$head_commit" "$origin_state")"
}

require_gate_held() {
	local gated_commit="$1" problem=""
	if [[ "$(git rev-parse HEAD)" != "$gated_commit" ]]; then
		problem="HEAD moved while the gate ran"
	elif [[ -n "$(git status --porcelain)" ]]; then
		problem="the working tree changed while the gate ran"
	elif ! gate_pass_recorded "$REPO" strict; then
		problem="the gate recorded no strict pass for this tree"
	fi
	[[ -z "$problem" ]] || die "$problem, so nothing was tagged; rerun tools/release.sh --tag"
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
	if [[ -z "$signing_key" && $UNSIGNED -eq 0 ]]; then
		die "no git signing key is configured; set user.signingkey (RELEASING.md, Signing key), or pass --unsigned for an annotated tag"
	fi
	if [[ "$DRY_RUN" -eq 1 ]]; then
		if gate_pass_recorded "$REPO" strict; then
			log_line INFO "dry run: a strict gate pass is recorded for this tree, so it would be reused; would create v$CURRENT at HEAD"
		else
			log_line INFO "dry run: would run the strict gate and create v$CURRENT at HEAD"
		fi
		return 0
	fi
	if gate_pass_recorded "$REPO" strict; then
		log_line SUCCESS "a strict gate pass is recorded for this exact tree in the last 24 hours; not running the gate again"
	else
		"$REPO/tools/verify.sh" --strict
		require_gate_held "$head_commit"
	fi
	if [[ -n "$signing_key" ]]; then
		git tag -s "v$CURRENT" -m "OwnSERP $CURRENT" "$head_commit"
		if ! verify_error="$(git tag -v "v$CURRENT" 2>&1 >/dev/null)"; then
			warn "git could not verify the signature of v$CURRENT: $verify_error; for an SSH key set gpg.ssh.allowedSignersFile (RELEASING.md, Signing key), then run: git tag -v v$CURRENT"
		fi
	else
		git tag -a "v$CURRENT" -m "OwnSERP $CURRENT" "$head_commit"
	fi
	log_line SUCCESS "created tag v$CURRENT at ${head_commit:0:12} (not pushed)"
	log_line INFO "push the tag with: git push origin v$CURRENT; .github/workflows/release.yml is the only publisher and builds, signs, and releases from the tag"
}

case "$MODE" in
prepare)
	if [[ -n "$VERSION" ]]; then
		NEXT="$VERSION"
	elif [[ -n "$BUMP" ]]; then
		NEXT="$(bump_version "$CURRENT" "$BUMP")"
	else
		die "--prepare needs --patch, --minor, --major, or --version"
	fi
	[[ "$NEXT" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "version must look like X.Y.Z, got: $NEXT"
	prepare "$NEXT"
	;;
package)
	[[ -z "$VERSION" && -z "$BUMP" ]] || die "--package packs the version already in Cargo.toml; bump first with --prepare"
	package
	;;
tag)
	[[ -z "$VERSION" && -z "$BUMP" ]] || die "--tag uses the version already in Cargo.toml"
	tag_release
	;;
esac
