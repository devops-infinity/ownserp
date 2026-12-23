#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

load helpers

setup() {
	common_setup
	unset SDKROOT SOURCE_DATE_EPOCH
	BARE="$BATS_TEST_TMPDIR/bare"
	INSTALLED="$HOME/.local/bin"
}

fake_release_tools() {
	local checksum_tool=shasum
	if command -v sha256sum >/dev/null; then
		checksum_tool=sha256sum
	fi
	link_tools "$BARE" awk basename cat chmod cp cut date dirname env find git grep gzip head install jq ln ls mkdir mktemp mv rm sed "$checksum_tool" sort stat tail tar touch tr uname wc
	export FAKE_BINARY_SRC="$BATS_TEST_TMPDIR/fake-ownserp"
	cat >"$FAKE_BINARY_SRC" <<'BINARY'
#!/bin/sh
echo "ownserp $*" >>"$CALL_LOG"
case "$1" in
--version)
	[ -z "${FAKE_VERSION_FAILS:-}" ] || exit 1
	if [ -f "$PKG_ROOT/dist/COMMIT" ]; then
		echo "ownserp 1.2.3 with dist swapped"
	else
		echo "ownserp 1.2.3 before the dist swap"
	fi
	;;
tools) echo '{"tools":[{"name":"search"}]}' ;;
sbom)
	[ -z "${FAKE_SBOM_FAILS:-}" ] || exit 1
	out=""
	while [ $# -gt 0 ]; do
		[ "$1" = "--output" ] && out="$2"
		shift
	done
	printf '{"bomFormat":"CycloneDX","components":[{"name":"a"}]}\n' >"$out"
	;;
esac
BINARY
	chmod +x "$FAKE_BINARY_SRC"
	fake_tool cargo 'echo "cargo $*" >>"$CALL_LOG"
[ "$1" != "${FAKE_CARGO_FAILS_ON:-none}" ] || exit 1'
	fake_tool rustc 'echo "host: x86_64-unknown-linux-gnu"'
	fake_tool cargo-auditable 'exit 0'
	fake_tool cargo-zigbuild 'exit 0'
	fake_tool zig 'exit 0'
	fake_tool zip 'echo "zip $*" >>"$CALL_LOG"
printf bundle >"$2"'
	fake_tool minisign 'echo "minisign $*" >>"$CALL_LOG"
case "$1" in
-Sm) echo signature >"$2.minisig" ;;
-Vm) [ -z "${FAKE_MINISIGN_VERIFY_FAILS:-}" ] || exit 1 ;;
esac'
	fake_tool dist 'echo "dist $*" >>"$CALL_LOG"
[ "$1" != "plan" ] || {
	printf "{\"ci\":{\"github\":{\"artifacts_matrix\":{\"include\":[{\"targets\":["
	separator=""
	for t in ${FAKE_DIST_TARGETS:-x86_64-unknown-linux-gnu}; do
		printf "%s\"%s\"" "$separator" "$t"
		separator=","
	done
	printf "]}]}}}}\n"
	exit 0
}
case "$*" in
*--artifacts=local*)
	[ -z "${FAKE_DIST_FAILS:-}" ] || exit 1
	for a in "$@"; do
		case "$a" in --target=*) target="${a#--target=}" ;; esac
	done
	work="$(mktemp -d)"
	mkdir -p "$work/ownserp-$target" target/distrib
	cp "$FAKE_BINARY_SRC" "$work/ownserp-$target/ownserp"
	tar -czf "target/distrib/ownserp-$target.tar.gz" -C "$work" "ownserp-$target"
	rm -rf "$work"
	echo "{}"
	;;
*--artifacts=global*)
	mkdir -p target/distrib
	echo "0000  ownserp-installer.sh" >target/distrib/sha256.sum
	echo "formula" >target/distrib/ownserp.rb
	echo "shell installer" >target/distrib/ownserp-installer.sh
	echo "powershell installer" >target/distrib/ownserp-installer.ps1
	echo "npm package" >target/distrib/ownserp-npm-package.tar.gz
	;;
esac'
}

package_repository() {
	PKG_ROOT="$BATS_TEST_TMPDIR/pkgrepo"
	export PKG_ROOT
	mkdir -p "$PKG_ROOT/scripts/tasks" "$PKG_ROOT/mcpb"
	cp "$REPO"/scripts/tasks/{lib,install-lib,release-lib,release-prepare,build-artifacts,test-artifacts,install-archive}.sh "$PKG_ROOT/scripts/tasks/"
	printf '[workspace.package]\nversion = "1.2.3"\nrepository = "https://github.com/example-org/example"\n' >"$PKG_ROOT/Cargo.toml"
	printf '# Changelog\n\n## [Unreleased]\n\n## [1.2.3] - 2026-01-01\n\n- Entry.\n\n[Unreleased]: https://github.com/example-org/example/compare/v1.2.3...HEAD\n' >"$PKG_ROOT/CHANGELOG.md"
	printf '{"version": "1.2.3"}\n' >"$PKG_ROOT/mcpb/manifest.json"
	printf '{"version": "1.2.3", "packages": [{"version": "1.2.3"}]}\n' >"$PKG_ROOT/server.json"
	printf 'LABEL org.opencontainers.image.version="1.2.3"\n' >"$PKG_ROOT/Dockerfile"
	printf -- '- 1.2.x: receives security fixes.\n' >"$PKG_ROOT/SECURITY.md"
	printf '# From 1.2.3 to [Unreleased]\n' >"$PKG_ROOT/UPGRADING.md"
	printf 'pub\n' >"$PKG_ROOT/minisign.pub"
	printf '/target\n/dist\n' >"$PKG_ROOT/.gitignore"
	commit_all "$PKG_ROOT"
	record_strict_pass "$PKG_ROOT"
	fake_release_tools
}

signing_key() {
	mkdir -p "$HOME/.minisign"
	printf 'key\n' >"$HOME/.minisign/minisign.key"
}

release_run() {
	local task="$1"
	shift
	PATH="$FAKE_BIN:$BARE" "$BASH" "$PKG_ROOT/scripts/tasks/$task.sh" "$@"
}

record_strict_pass() {
	local root="$1" age="${2:-0}" mode="${3:-strict}"
	printf '%s %s %s\n' "$(git -C "$root" rev-parse 'HEAD^{tree}')" "$(($(date +%s) - age))" "$mode" >"$root/.git/ownserp-gate-passed"
}

log_position() {
	grep -n -m 1 -- "$1" "$CALL_LOG" | cut -d: -f1
}

@test "sbom_file_name names the SBOM after the release version" {
	run call_library sbom_file_name 2.4.0
	[ "$status" -eq 0 ]
	[ "$output" = "ownserp-2.4.0.cdx.json" ]
}

@test "sbom_file_name keeps a pre-release suffix whole" {
	run call_library sbom_file_name 3.0.0-rc.1
	[ "$status" -eq 0 ]
	[ "$output" = "ownserp-3.0.0-rc.1.cdx.json" ]
}

@test "package builds with the toolchain that rust-toolchain.toml pins" {
	package_repository
	local pinned="$BATS_TEST_TMPDIR/toolchains/9.9.9"
	mkdir -p "$pinned"
	printf '[toolchain]\nchannel = "9.9.9"\n' >"$PKG_ROOT/rust-toolchain.toml"
	commit_all "$PKG_ROOT" pinned
	record_strict_pass "$PKG_ROOT"
	printf '#!/bin/sh\n' >"$pinned/cargo"
	printf '#!/bin/sh\necho "pinned dist $*" >>"$CALL_LOG"\nexec "%s/dist" "$@"\n' "$FAKE_BIN" >"$pinned/dist"
	chmod +x "$pinned/cargo" "$pinned/dist"
	fake_tool rustup 'printf "%s\n" "'"$pinned"'/cargo"'
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	grep -q '^pinned dist build ' "$CALL_LOG"
}

@test "package stops on a missing tool before it builds" {
	local tool
	for tool in dist cargo-auditable cargo-zigbuild zig zip; do
		package_repository
		rm -f "$FAKE_BIN/$tool"
		run release_run build-artifacts
		[ "$status" -eq 1 ]
		[[ "$output" == *"$tool is not installed"* ]]
		[ ! -e "$CALL_LOG" ]
		rm -rf "$PKG_ROOT" "$BARE"
		mkdir -p "$BARE"
	done
}

@test "package builds, writes the SBOM, bundles, signs, and swaps dist in that order" {
	package_repository
	signing_key
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	[ "$(log_position '^dist plan ')" -lt "$(log_position '^dist build .*--artifacts=local')" ]
	[ "$(log_position '^dist build .*--artifacts=local')" -lt "$(log_position '^dist build .*--artifacts=global')" ]
	[ "$(log_position '^dist build .*--artifacts=global')" -lt "$(log_position '^ownserp sbom ')" ]
	[ "$(log_position '^ownserp sbom ')" -lt "$(log_position '^zip ')" ]
	[ "$(log_position '^zip ')" -lt "$(log_position '^minisign -Sm ')" ]
	[ "$(log_position '^minisign -Sm ')" -lt "$(log_position '^minisign -Vm ')" ]
	grep -q 'ownserp-1.2.3.cdx.json$' "$PKG_ROOT/dist/sha256.sum"
	[ "$(tail -n 1 "$PKG_ROOT/dist/sha256.sum")" = "$(<"$PKG_ROOT/dist/ownserp-1.2.3.mcpb.sha256")" ]
	[[ "$(<"$PKG_ROOT/dist/ownserp-1.2.3.mcpb.sha256")" == *"  ownserp-1.2.3.mcpb" ]]
	[ -f "$PKG_ROOT/dist/ownserp-1.2.3.cdx.json" ]
	[ -f "$PKG_ROOT/dist/ownserp-1.2.3.mcpb" ]
	[ -f "$PKG_ROOT/dist/sha256.sum.minisig" ]
	local installer
	for installer in ownserp-installer.ps1 ownserp.rb ownserp-npm-package.tar.gz; do
		grep -qxF "$(call_library sha256_line_of "$PKG_ROOT/dist/$installer")" "$PKG_ROOT/dist/sha256.sum"
	done
	[ "$(grep -c '  ownserp-installer.sh$' "$PKG_ROOT/dist/sha256.sum")" -eq 1 ]
	[ "$(<"$PKG_ROOT/dist/COMMIT")" = "$(git -C "$PKG_ROOT" rev-parse HEAD)" ]
	[ -z "$(find "$PKG_ROOT/target" -maxdepth 1 -name 'dist-build.*' -o -maxdepth 1 -name '*-stage')" ]
}

@test "the build installs nothing, and install-archive installs the host binary from the finished dist" {
	package_repository
	run release_run install-archive
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/sha256.sum; run scripts/rehearse.sh first"* ]]
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	[ ! -e "$INSTALLED" ]
	run release_run install-archive
	[ "$status" -eq 0 ]
	[[ "$output" == *"installed ownserp 1.2.3 with dist swapped to $INSTALLED/ownserp"* ]]
	[ -z "$(find "$INSTALLED" -mindepth 1 -name '.ownserp.new.*')" ]
	[ -x "$INSTALLED/ownserp" ]
}

@test "install-archive installs into the folder --dir names, starting a relative path from the folder it ran in" {
	package_repository
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	mkdir -p "$BATS_TEST_TMPDIR/caller"
	cd "$BATS_TEST_TMPDIR/caller"
	run release_run install-archive --dir chosen-bin
	[ "$status" -eq 0 ]
	[[ "$output" == *"installed ownserp 1.2.3 with dist swapped to $BATS_TEST_TMPDIR/caller/chosen-bin/ownserp"* ]]
	[ -x "$BATS_TEST_TMPDIR/caller/chosen-bin/ownserp" ]
	[ ! -e "$INSTALLED/ownserp" ]
}

@test "install-archive keeps the installed binary and reports no success when the new one cannot run" {
	package_repository
	mkdir -p "$INSTALLED"
	printf 'previous\n' >"$INSTALLED/ownserp"
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	FAKE_VERSION_FAILS=1 run release_run install-archive
	[ "$status" -eq 1 ]
	[[ "$output" == *"the new binary does not run, so $INSTALLED/ownserp was left as it was"* ]]
	[[ "$output" != *"[SUCCESS] installed"* ]]
	[ "$(<"$INSTALLED/ownserp")" = "previous" ]
	[ -z "$(find "$INSTALLED" -name '.ownserp.new.*')" ]
}

@test "package warns that the checksums are unsigned when there is no signing key" {
	package_repository
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	[[ "$output" == *"sha256.sum is unsigned"* ]]
	run grep -q '^minisign ' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "package fails and keeps the old dist when the signature does not verify" {
	package_repository
	signing_key
	mkdir -p "$PKG_ROOT/dist"
	printf 'old\n' >"$PKG_ROOT/dist/marker"
	FAKE_MINISIGN_VERIFY_FAILS=1 run release_run build-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"the signature does not verify against"* ]]
	[ -f "$PKG_ROOT/dist/marker" ]
	[ ! -e "$INSTALLED" ]
}

@test "package keeps the old dist and leaves no temp folder when a target fails to build" {
	package_repository
	mkdir -p "$PKG_ROOT/dist"
	printf 'old\n' >"$PKG_ROOT/dist/marker"
	FAKE_DIST_FAILS=1 run release_run build-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"x86_64-unknown-linux-gnu failed to build"* ]]
	[ -f "$PKG_ROOT/dist/marker" ]
	[ ! -e "$PKG_ROOT/dist/COMMIT" ]
	[ -z "$(find "$PKG_ROOT/target" -maxdepth 1 -name 'dist-build.*')" ]
	[ ! -e "$INSTALLED" ]
}

@test "package fails the run and keeps the old dist when the SBOM step fails" {
	package_repository
	mkdir -p "$PKG_ROOT/dist"
	printf 'old\n' >"$PKG_ROOT/dist/marker"
	FAKE_SBOM_FAILS=1 run release_run build-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"ownserp sbom failed"* ]]
	[ -f "$PKG_ROOT/dist/marker" ]
	[ -z "$(find "$PKG_ROOT/target" -maxdepth 1 -name 'dist-build.*' -o -maxdepth 1 -name '*-stage')" ]
	[ ! -e "$INSTALLED" ]
}

@test "package refuses a partial target set unless OWNSERP_ALLOW_PARTIAL=1" {
	package_repository
	mkdir -p "$PKG_ROOT/dist"
	printf 'old\n' >"$PKG_ROOT/dist/marker"
	FAKE_DIST_TARGETS="x86_64-unknown-linux-gnu aarch64-apple-darwin" run release_run build-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"aarch64-apple-darwin needs macOS or an Apple SDK"* ]]
	[[ "$output" == *"built 1 of 2 targets"* ]]
	[ -f "$PKG_ROOT/dist/marker" ]
	FAKE_DIST_TARGETS="x86_64-unknown-linux-gnu aarch64-apple-darwin" OWNSERP_ALLOW_PARTIAL=1 run release_run build-artifacts
	[ "$status" -eq 0 ]
	[ -f "$PKG_ROOT/dist/COMMIT" ]
	[ ! -e "$PKG_ROOT/dist/marker" ]
}

@test "package refuses a dirty tree and a changelog with no entries, and a dry run runs no tool" {
	package_repository
	printf 'x\n' >"$PKG_ROOT/untracked.txt"
	run release_run build-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"the working tree is not clean"* ]]
	rm "$PKG_ROOT/untracked.txt"
	run release_run build-artifacts --dry-run
	[ "$status" -eq 0 ]
	[[ "$output" == *"dry run: would check the strict gate pass, build every cargo-dist target"* ]]
	[ ! -e "$CALL_LOG" ]
	[ ! -e "$PKG_ROOT/dist" ]
	printf '# Changelog\n\n## [Unreleased]\n\n## [1.2.3] - 2026-01-01\n' >"$PKG_ROOT/CHANGELOG.md"
	commit_all "$PKG_ROOT" two
	run release_run build-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"CHANGELOG.md has no entries under ## [1.2.3]"* ]]
}

@test "prepare stamps every file, keeps them readable, and prints no undo hint" {
	package_repository
	run release_run release-prepare --version 1.3.0 --dry-run
	[ "$status" -eq 0 ]
	[[ "$output" == *"the supported line of SECURITY.md, and every [Unreleased] of UPGRADING.md"* ]]
	run release_run release-prepare --patch
	[ "$status" -eq 0 ]
	[[ "$output" == *"prepared 1.2.4"* ]]
	[[ "$output" != *"prepare stopped"* ]]
	grep -q '^version = "1.2.4"$' "$PKG_ROOT/Cargo.toml"
	[ "$(jq -r .version "$PKG_ROOT/server.json")" = "1.2.4" ]
	[ "$(jq -r '.packages[0].version' "$PKG_ROOT/server.json")" = "1.2.4" ]
	[ "$(jq -r .version "$PKG_ROOT/mcpb/manifest.json")" = "1.2.4" ]
	grep -qF 'org.opencontainers.image.version="1.2.4"' "$PKG_ROOT/Dockerfile"
	grep -qx -- '- 1.2.x: receives security fixes.' "$PKG_ROOT/SECURITY.md"
	grep -qx '# From 1.2.3 to 1.2.4' "$PKG_ROOT/UPGRADING.md"
	[[ "$(ls -ld "$PKG_ROOT/server.json")" == "-rw-r--r--"* ]]
	[[ "$(ls -ld "$PKG_ROOT/mcpb/manifest.json")" == "-rw-r--r--"* ]]
	[[ "$(ls -ld "$PKG_ROOT/CHANGELOG.md")" == "-rw-r--r--"* ]]
	grep -q '^## \[1.2.4\] - ' "$PKG_ROOT/CHANGELOG.md"
	grep -qF '[1.2.4]: https://github.com/example-org/example/compare/v1.2.3...v1.2.4' "$PKG_ROOT/CHANGELOG.md"
	grep -qF '[Unreleased]: https://github.com/example-org/example/compare/v1.2.4...HEAD' "$PKG_ROOT/CHANGELOG.md"
	grep -q '^cargo metadata ' "$CALL_LOG"
}

@test "prepare puts every touched file back when a step fails halfway" {
	package_repository
	FAKE_CARGO_FAILS_ON=metadata run release_run release-prepare --patch
	[ "$status" -ne 0 ]
	[[ "$output" == *"prepare stopped before it finished, so the files it touched were restored"* ]]
	[[ "$output" != *"prepared 1.2.4"* ]]
	[ -z "$(git -C "$PKG_ROOT" status --porcelain)" ]
	grep -qx 'version = "1.2.3"' "$PKG_ROOT/Cargo.toml"
	[ -z "$(find "$PKG_ROOT" -path "$PKG_ROOT/.git" -prune -o \( -name '.stamp.*' -o -name '*.bak' \) -print)" ]
}

@test "prepare restores the files once when a step stops the script with die" {
	package_repository
	printf 'not json\n' >"$PKG_ROOT/server.json"
	commit_all "$PKG_ROOT" broken
	run release_run release-prepare --patch
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not rewrite $PKG_ROOT/server.json"* ]]
	[ "$(grep -c 'prepare stopped before it finished, so the files it touched were restored' <<<"$output")" -eq 1 ]
	[ -z "$(git -C "$PKG_ROOT" status --porcelain)" ]
}

@test "prepare names the files an interrupted run left behind and changes nothing" {
	package_repository
	: >"$PKG_ROOT/.stamp.ABC123"
	: >"$PKG_ROOT/Cargo.toml.bak"
	run release_run release-prepare --patch
	[ "$status" -eq 1 ]
	[[ "$output" == *"an interrupted prepare left .stamp.ABC123 Cargo.toml.bak"* ]]
	[[ "$output" == *"git checkout -- Cargo.toml server.json mcpb/manifest.json Dockerfile SECURITY.md UPGRADING.md CHANGELOG.md"* ]]
	grep -qx 'version = "1.2.3"' "$PKG_ROOT/Cargo.toml"
	rm "$PKG_ROOT/.stamp.ABC123" "$PKG_ROOT/Cargo.toml.bak"
	: >"$PKG_ROOT/.stamp.prepare"
	run release_run release-prepare --patch
	[ "$status" -eq 1 ]
	[[ "$output" == *"an interrupted prepare left .stamp.prepare"* ]]
	grep -qx 'version = "1.2.3"' "$PKG_ROOT/Cargo.toml"
}

@test "release refuses two bump choices, a flag outside its mode, and an unknown flag with the usage code" {
	package_repository
	local arguments
	for arguments in "release-prepare --patch --version 9.9.9" "release-prepare --version 9.9.9 --patch" "release-prepare --patch --minor" "release-prepare --unsigned --patch" "build-artifacts --unsigned" "build-artifacts --dir bin" "install-archive --dir"; do
		# shellcheck disable=SC2086 # each case is split into its flags on purpose
		run --separate-stderr release_run $arguments
		[ "$status" -eq 2 ]
		[[ "$stderr" == *"Usage: scripts/"* ]]
	done
	run --separate-stderr release_run release-prepare --patch --version 9.9.9
	[[ "$stderr" == *"choose one of --patch, --minor, --major, or --version"* ]]
	[ -z "$(git -C "$PKG_ROOT" status --porcelain)" ]
}

@test "package builds nothing without a strict gate pass recorded for this exact tree" {
	package_repository
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	[[ "$output" == *"a strict gate pass is recorded for this exact tree in the last 24 hours"* ]]
	record_strict_pass "$PKG_ROOT" 0 plain
	: >"$CALL_LOG"
	run release_run build-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"no strict gate pass is recorded for this exact tree in the last 24 hours, so nothing was packaged; run: scripts/verify.sh --strict"* ]]
	[ ! -s "$CALL_LOG" ]
}

published_release() {
	git -C "$PKG_ROOT" tag "v1.2.3"
	rm -f "$PKG_ROOT/.git/ownserp-gate-passed"
	fake_tool gh 'echo "gh $*" >>"$CALL_LOG"
case "$2" in
view)
	[ -z "${FAKE_NO_RELEASE:-}" ] || exit 1
	echo false
	;;
download)
	while [ $# -gt 0 ]; do
		[ "$1" != --dir ] || dir="$2"
		shift
	done
	work="$(mktemp -d)"
	mkdir -p "$work/ownserp-x86_64-unknown-linux-gnu" "$work/package"
	cp "$FAKE_BINARY_SRC" "$work/ownserp-x86_64-unknown-linux-gnu/ownserp"
	tar -czf "$dir/ownserp-x86_64-unknown-linux-gnu.tar.gz" -C "$work" ownserp-x86_64-unknown-linux-gnu
	printf "{\"version\":\"1.2.3\"}\n" >"$work/package/package.json"
	tar -czf "$dir/ownserp-npm-package.tar.gz" -C "$work" package
	echo formula >"$dir/ownserp.rb"
	(cd "$dir" && cksum=$(command -v sha256sum || echo "shasum -a 256") && $cksum *.tar.gz ownserp.rb >sha256.sum)
	echo signature >"$dir/sha256.sum.minisig"
	;;
esac'
}

@test "at the tag of a published release the signed files are fetched and nothing is built" {
	package_repository
	published_release
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	[[ "$output" == *"took the signed files of v1.2.3 from GitHub"* ]]
	[ -f "$PKG_ROOT/dist/ownserp-npm-package.tar.gz" ]
	[ ! -e "$PKG_ROOT/dist/COMMIT" ]
	run grep -q '^dist ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	printf 'old\n' >"$PKG_ROOT/dist/marker"
	FAKE_MINISIGN_VERIFY_FAILS=1 run release_run build-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"sha256.sum of v1.2.3 does not verify against minisign.pub, so dist/ was left as it was"* ]]
	[ -f "$PKG_ROOT/dist/marker" ]
	FAKE_NO_RELEASE=1 run release_run build-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"no strict gate pass is recorded"* ]]
}

@test "the artifact test refuses a file that changed, a binary of another version, and an npm package of another version" {
	package_repository
	published_release
	link_tools "$BARE" python3
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	run release_run test-artifacts
	[ "$status" -eq 0 ]
	[[ "$output" == *"3 files match dist/sha256.sum"* ]]
	[[ "$output" == *"lists 1 tools"* ]]
	[[ "$output" == *"the npm package is at 1.2.3"* ]]
	FAKE_VERSION_FAILS=1 run release_run test-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"the binary for x86_64-unknown-linux-gnu does not run"* ]]
	printf 'changed\n' >>"$PKG_ROOT/dist/ownserp.rb"
	run release_run test-artifacts
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/ownserp.rb does not match its line in dist/sha256.sum"* ]]
}

@test "install-archive refuses an install path that is a folder" {
	package_repository
	run release_run build-artifacts
	[ "$status" -eq 0 ]
	mkdir -p "$INSTALLED/ownserp"
	run release_run install-archive
	[ "$status" -eq 1 ]
	[[ "$output" == *"$INSTALLED/ownserp is a folder, so no binary can be installed there; move that folder away, or pass --dir with a folder you own"* ]]
}

@test "prepare dry run changes nothing and refuses a version that is not newer" {
	package_repository
	run release_run release-prepare --patch --dry-run
	[ "$status" -eq 0 ]
	[[ "$output" == *"dry run: would set the version"* ]]
	[ -z "$(git -C "$PKG_ROOT" status --porcelain)" ]
	run release_run release-prepare --version 1.2.3
	[ "$status" -eq 1 ]
	[[ "$output" == *"1.2.3 is not newer than 1.2.3"* ]]
}

changelog_fixture() {
	CHANGES="$BATS_TEST_TMPDIR/changes"
	mkdir -p "$CHANGES"
	printf '[workspace.package]\nversion = "1.0.0"\nrepository = "https://github.com/devops-infinity/ownserp"\n' >"$CHANGES/Cargo.toml"
	cat >"$CHANGES/CHANGELOG.md" <<'MD'
# Changelog

## [Unreleased]

## [1.0.0] - 2026-01-01

- First.

[Unreleased]: https://github.com/devops-infinity/ownserp/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/devops-infinity/ownserp/releases/tag/v1.0.0
MD
}

@test "add_changelog_link moves the Unreleased compare link and adds the new link under it" {
	changelog_fixture
	run call_library add_changelog_link "$CHANGES" 1.1.0 1.0.0
	[ "$status" -eq 0 ]
	run tail -n 3 "$CHANGES/CHANGELOG.md"
	[ "${lines[0]}" = "[Unreleased]: https://github.com/devops-infinity/ownserp/compare/v1.1.0...HEAD" ]
	[ "${lines[1]}" = "[1.1.0]: https://github.com/devops-infinity/ownserp/compare/v1.0.0...v1.1.0" ]
	[ "${lines[2]}" = "[1.0.0]: https://github.com/devops-infinity/ownserp/releases/tag/v1.0.0" ]
}

@test "add_changelog_link builds the link from the repository in Cargo.toml" {
	changelog_fixture
	printf '[workspace.package]\nversion = "1.0.0"\nrepository = "https://github.com/example-org/example"\n' >"$CHANGES/Cargo.toml"
	run call_library add_changelog_link "$CHANGES" 1.1.0 1.0.0
	[ "$status" -eq 0 ]
	grep -qF '[1.1.0]: https://github.com/example-org/example/compare/v1.0.0...v1.1.0' "$CHANGES/CHANGELOG.md"
}

@test "add_changelog_link twice leaves one link and no blank line in the footer" {
	changelog_fixture
	call_library add_changelog_link "$CHANGES" 1.1.0 1.0.0
	call_library add_changelog_link "$CHANGES" 1.1.0 1.0.0
	[ "$(grep -c '^\[1.1.0\]: ' "$CHANGES/CHANGELOG.md")" -eq 1 ]
	[ "$(grep -c '^\[Unreleased\]: ' "$CHANGES/CHANGELOG.md")" -eq 1 ]
	run tail -n 4 "$CHANGES/CHANGELOG.md"
	[[ "$output" != *$'\n\n'* ]]
	[ -z "$(find "$CHANGES" -maxdepth 1 -name '.stamp*')" ]
}

@test "add_changelog_link appends the link when the file has no Unreleased link" {
	changelog_fixture
	grep -v '^\[Unreleased\]: ' "$CHANGES/CHANGELOG.md" >"$BATS_TEST_TMPDIR/without"
	mv "$BATS_TEST_TMPDIR/without" "$CHANGES/CHANGELOG.md"
	run call_library add_changelog_link "$CHANGES" 1.1.0 1.0.0
	[ "$status" -eq 0 ]
	[ "$(tail -n 1 "$CHANGES/CHANGELOG.md")" = "[1.1.0]: https://github.com/devops-infinity/ownserp/compare/v1.0.0...v1.1.0" ]
}

@test "the changelog helpers work from another folder and keep the file readable" {
	changelog_fixture
	cd "$BATS_TEST_TMPDIR"
	run call_library insert_changelog_heading "$CHANGES" 1.1.0 2026-02-02
	[ "$status" -eq 0 ]
	grep -q '^## \[1.1.0\] - 2026-02-02$' "$CHANGES/CHANGELOG.md"
	[[ "$(ls -ld "$CHANGES/CHANGELOG.md")" == "-rw-r--r--"* ]]
	run call_library add_changelog_link "$CHANGES" 1.1.0 1.0.0
	[ "$status" -eq 0 ]
	[[ "$(ls -ld "$CHANGES/CHANGELOG.md")" == "-rw-r--r--"* ]]
}

@test "the repository CHANGELOG footer compares Unreleased from the newest release and has no blank line" {
	local newest footer
	newest="$(grep -m1 '^## \[[0-9]' "$REPO/CHANGELOG.md" | sed -E 's/^## \[([^]]+)\].*/\1/')"
	grep -qF "[Unreleased]: https://github.com/devops-infinity/ownserp/compare/v$newest...HEAD" "$REPO/CHANGELOG.md"
	footer="$(sed -n '/^\[Unreleased\]: /,$p' "$REPO/CHANGELOG.md")"
	[[ "$footer" != *$'\n\n'* ]]
}

tag_fixture() {
	local root="$BATS_TEST_TMPDIR/tagrepo" origin="$BATS_TEST_TMPDIR/origin.git"
	mkdir -p "$root/scripts/tasks" "$root/dist"
	cp "$REPO"/scripts/tasks/{lib,release-lib,release-tag}.sh "$root/scripts/tasks/"
	printf '[workspace.package]\nversion = "1.2.3"\n' >"$root/Cargo.toml"
	printf '# Changelog\n\n## [Unreleased]\n\n## [1.2.3] - 2026-01-01\n\n- Entry.\n' >"$root/CHANGELOG.md"
	printf 'sum\n' >"$root/dist/sha256.sum"
	printf 'bundle\n' >"$root/dist/ownserp-1.2.3.mcpb"
	printf '/dist\n' >"$root/.gitignore"
	command -v ssh-keygen >/dev/null || skip "ssh-keygen is not installed"
	ssh-keygen -q -t ed25519 -N "" -C "" -f "$BATS_TEST_TMPDIR/tag-key"
	printf 't@example.test namespaces="git" %s\n' "$(cut -d' ' -f1,2 "$BATS_TEST_TMPDIR/tag-key.pub")" >"$root/allowed_signers"
	export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.test GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.test
	git init -q --bare "$origin"
	commit_all "$root"
	git -C "$root" config gpg.format ssh
	git -C "$root" config user.signingkey "$BATS_TEST_TMPDIR/tag-key"
	git -C "$root" remote add origin "$origin"
	git -C "$root" push -q origin main
	git -C "$root" rev-parse HEAD >"$root/dist/COMMIT"
	record_strict_pass "$root"
	command -v cargo >/dev/null || skip "cargo is not installed"
	command -v jq >/dev/null || skip "jq is not installed"
	TAG_ROOT="$root"
}

@test "tag accepts a dist packaged from HEAD on main equal to origin/main" {
	tag_fixture
	run "$TAG_ROOT/scripts/tasks/release-tag.sh" --dry-run
	[ "$status" -eq 0 ]
	[[ "$output" == *"dry run: would create v1.2.3 at HEAD"* ]]
}

@test "tag refuses a dist packaged from another commit" {
	tag_fixture
	printf '0000000000000000000000000000000000000000\n' >"$TAG_ROOT/dist/COMMIT"
	run "$TAG_ROOT/scripts/tasks/release-tag.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/ was packaged from 0000000000000000000000000000000000000000"* ]]
}

@test "tag refuses a dist with no COMMIT file" {
	tag_fixture
	rm "$TAG_ROOT/dist/COMMIT"
	run "$TAG_ROOT/scripts/tasks/release-tag.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing"*"dist/COMMIT"* ]]
}

@test "tag refuses a HEAD that is not on main" {
	tag_fixture
	git -C "$TAG_ROOT" checkout -q -b release-branch
	run "$TAG_ROOT/scripts/tasks/release-tag.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"HEAD is on release-branch, not main"* ]]
}

@test "tag refuses a main that differs from origin/main" {
	tag_fixture
	commit_all "$TAG_ROOT" two
	git -C "$TAG_ROOT" rev-parse HEAD >"$TAG_ROOT/dist/COMMIT"
	run "$TAG_ROOT/scripts/tasks/release-tag.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"main is not equal to origin/main"* ]]
}

@test "tag names the push and the delete when the tag already exists" {
	tag_fixture
	git -C "$TAG_ROOT" tag v1.2.3
	run "$TAG_ROOT/scripts/tasks/release-tag.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"tag v1.2.3 already exists at $(git -C "$TAG_ROOT" rev-parse --short=12 HEAD), which is HEAD, and is not on origin; push it with: git push origin v1.2.3"* ]]
	[[ "$output" == *"git tag -d v1.2.3"* ]]
	git -C "$TAG_ROOT" push -q origin v1.2.3
	run "$TAG_ROOT/scripts/tasks/release-tag.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"which is HEAD, and is on origin, so it is released"* ]]
	[[ "$output" != *"git tag -d"* ]]
}

@test "tag refuses a version whose tag is on origin and not in this clone" {
	tag_fixture
	git -C "$TAG_ROOT" tag v1.2.3
	git -C "$TAG_ROOT" push -q origin v1.2.3
	git -C "$TAG_ROOT" tag -d v1.2.3
	record_strict_pass "$TAG_ROOT"
	run "$TAG_ROOT/scripts/tasks/release-tag.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"origin already holds v1.2.3, so that version is released"* ]]
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
}

@test "tag creates a signed tag at the checked commit" {
	tag_fixture
	run "$TAG_ROOT/scripts/tasks/release-tag.sh"
	[ "$status" -eq 0 ]
	[ "$(git -C "$TAG_ROOT" cat-file -t v1.2.3)" = "tag" ]
	[ "$(git -C "$TAG_ROOT" rev-parse 'v1.2.3^{commit}')" = "$(git -C "$TAG_ROOT" rev-parse HEAD)" ]
	[[ "$output" == *"created tag v1.2.3 at $(git -C "$TAG_ROOT" rev-parse --short=12 HEAD) (not pushed)"* ]]
	[[ "$output" == *"git push origin v1.2.3"* ]]
}

@test "tag creates nothing when the recorded pass is missing, plain, old, from the future, or for another tree" {
	tag_fixture
	local wanted="no strict gate pass is recorded for this exact tree in the last 24 hours, so nothing was tagged; run: scripts/verify.sh --strict"
	refuses_to_tag() {
		run "$TAG_ROOT/scripts/tasks/release-tag.sh"
		[ "$status" -eq 1 ]
		[[ "$output" == *"$wanted"* ]]
	}
	rm "$TAG_ROOT/.git/ownserp-gate-passed"
	refuses_to_tag
	record_strict_pass "$TAG_ROOT" 0 plain
	refuses_to_tag
	record_strict_pass "$TAG_ROOT" 90000
	refuses_to_tag
	record_strict_pass "$TAG_ROOT" -100000
	refuses_to_tag
	printf '0000000000000000000000000000000000000000 %s strict\n' "$(date +%s)" >"$TAG_ROOT/.git/ownserp-gate-passed"
	refuses_to_tag
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
}

@test "tag refuses a tree that is not clean" {
	tag_fixture
	printf 'x\n' >"$TAG_ROOT/late-file"
	run "$TAG_ROOT/scripts/tasks/release-tag.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the working tree is not clean"* ]]
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
}

@test "tag refuses to run without a signing key" {
	tag_fixture
	git -C "$TAG_ROOT" config --unset user.signingkey
	run "$TAG_ROOT/scripts/tasks/release-tag.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"no git signing key is configured; set user.signingkey (RELEASING.md, Signing key)"* ]]
	run "$TAG_ROOT/scripts/tasks/release-tag.sh"
	[ "$status" -eq 1 ]
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
}

@test "tag signs with the configured SSH key and refuses a key that allowed_signers does not list" {
	tag_fixture
	ssh-keygen -q -t ed25519 -N '' -C t@example.test -f "$BATS_TEST_TMPDIR/other" >/dev/null
	git -C "$TAG_ROOT" config user.signingkey "$BATS_TEST_TMPDIR/other"
	run "$TAG_ROOT/scripts/tasks/release-tag.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"v1.2.3 is signed by a key that allowed_signers does not list"* ]]
	[[ "$output" == *"git tag -d v1.2.3"* ]]
	git -C "$TAG_ROOT" tag -d v1.2.3 >/dev/null
	git -C "$TAG_ROOT" config user.signingkey "$BATS_TEST_TMPDIR/tag-key"
	run "$TAG_ROOT/scripts/tasks/release-tag.sh"
	[ "$status" -eq 0 ]
	git -C "$TAG_ROOT" cat-file -p v1.2.3 | grep -q 'BEGIN SSH SIGNATURE'
	git -C "$TAG_ROOT" -c gpg.ssh.allowedSignersFile="$TAG_ROOT/allowed_signers" tag -v v1.2.3
}

@test "a stamp that stops halfway leaves no temp file behind" {
	local root="$BATS_TEST_TMPDIR/stamp"
	mkdir -p "$root"
	printf '{"version": "1.0.0"}\n' >"$root/server.json"
	fake_tool mv 'exit 1'
	PATH="$FAKE_BIN:$PATH" run "$BASH" -c 'set -Eeuo pipefail; source "$1/scripts/tasks/lib.sh"; trap remove_temp_files EXIT; set_manifest_version "$2/server.json" 2.0.0' _ "$REPO" "$root"
	[ "$status" -ne 0 ]
	[ -z "$(find "$root" -name '.stamp.*')" ]
	[ "$(<"$root/server.json")" = '{"version": "1.0.0"}' ]
}
