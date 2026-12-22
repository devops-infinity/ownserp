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
STAGE=""
OUT_DIR=""
OLD_DIR=""
TARGETS=()
BUILT=()
SKIPPED=()
DIST_DIR="$REPO/dist"

cleanup() {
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
Usage: scripts/rehearse.sh

Fill dist/ with the files of the release at HEAD. Nothing is committed, pushed,
published, or installed.

At the tag of a published GitHub release, the signed npm package, checksum list,
Homebrew formula, and host archive of that release are downloaded with gh, and
the signature of the list is checked against minisign.pub.

At every other commit the files are built: require a clean tree and a strict
gate pass recorded for this exact tree in the last 24 hours, build every
cargo-dist target this host supports, write the archives, installers, Homebrew
formula, and npm package into a temp folder, and swap it into dist/ only when
every step worked, with dist/COMMIT naming the commit it was built from, write
the CycloneDX SBOM with the host binary and build the MCPB bundle, list both and
the installers dist leaves out in sha256.sum, and sign sha256.sum with minisign
when the key is present.

Run this on macOS to include the two Darwin targets, and on Windows for the
Windows target; a target that needs another host is skipped. A set that skips a
target is refused unless OWNSERP_ALLOW_PARTIAL=1 is set. The build needs
cargo-dist, cargo-auditable, cargo-zigbuild, zig, zip, jq, and tar; dist builds
every binary with cargo auditable, as the release workflow does.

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

load_current_version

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
			die "built ${#BUILT[@]} of ${#TARGETS[@]} targets; run scripts/rehearse.sh on macOS for the Darwin targets and on Windows for the Windows target, or set OWNSERP_ALLOW_PARTIAL=1 to publish this partial set on purpose"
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

is_published_release() {
	local tag="v$CURRENT"
	[[ "$(git rev-parse -q --verify "refs/tags/$tag^{commit}" || true)" == "$(git rev-parse HEAD)" ]] || return 1
	if ! command -v gh >/dev/null 2>&1; then
		log_line WARNING "HEAD is at $tag and gh is not installed, so the published files of $tag cannot be fetched"
		return 1
	fi
	[[ "$(with_timeout 60 gh release view "$tag" --json isDraft --jq .isDraft 2>/dev/null </dev/null || true)" == false ]]
}

fetch_published_files() {
	local host="$1" tag="v$CURRENT"
	require_tool minisign
	mkdir -p "$REPO/target"
	OUT_DIR="$(mktemp -d "$REPO/target/dist-build.XXXXXX")"
	chmod 755 "$OUT_DIR"
	with_timeout 600 gh release download "$tag" --dir "$OUT_DIR" --pattern ownserp-npm-package.tar.gz --pattern sha256.sum --pattern sha256.sum.minisig --pattern ownserp.rb --pattern "ownserp-$host.tar.gz" </dev/null ||
		die "the files of $tag could not be downloaded; check the network and gh auth status"
	minisign -Vm "$OUT_DIR/sha256.sum" -p "$REPO/minisign.pub" >/dev/null 2>&1 ||
		die "sha256.sum of $tag does not verify against minisign.pub, so dist/ was left as it was"
	swap_dist
	log_line SUCCESS "took the signed files of $tag from GitHub"
}

main() {
	local host
	require_clean_tree
	changelog_has_entries "$CURRENT" || die "CHANGELOG.md has no entries under ## [$CURRENT]; write them before packaging"
	host="$(host_target)"
	if [[ "$DRY_RUN" -eq 1 ]]; then
		log_line INFO "dry run: would check the strict gate pass, build every cargo-dist target this host supports, and write the archives, installers, formula, npm package, and $(sbom_file_name "$CURRENT") under $DIST_DIR"
		return 0
	fi
	if is_published_release; then
		fetch_published_files "$host"
		return 0
	fi
	require_package_tools
	use_pinned_toolchain "$REPO" "builds the release"
	require_strict_gate_pass packaged
	plan_targets
	build_targets "$host"
	write_sbom "$host"
	build_mcpb
	sign_checksums
	git rev-parse HEAD >"$OUT_DIR/COMMIT"
	swap_dist
	if [[ -f "$DIST_DIR/ownserp.rb" ]]; then
		log_line INFO "the Homebrew formula is $DIST_DIR/ownserp.rb"
	fi
	log_line INFO "next: run scripts/release.sh tag, then push the tag; the release workflow publishes"
}

main
