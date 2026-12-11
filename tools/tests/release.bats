#!/usr/bin/env bats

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
	mkdir -p "$PKG_ROOT/tools" "$PKG_ROOT/mcpb"
	cp "$REPO/tools/release.sh" "$REPO/tools/lib.sh" "$PKG_ROOT/tools/"
	printf '#!/bin/sh\necho "verify $*" >>"$CALL_LOG"\n' >"$PKG_ROOT/tools/verify.sh"
	chmod +x "$PKG_ROOT/tools/verify.sh"
	printf '[workspace.package]\nversion = "1.2.3"\nrepository = "https://github.com/example-org/example"\n' >"$PKG_ROOT/Cargo.toml"
	printf '# Changelog\n\n## [Unreleased]\n\n## [1.2.3] - 2026-01-01\n\n- Entry.\n\n[Unreleased]: https://github.com/example-org/example/compare/v1.2.3...HEAD\n' >"$PKG_ROOT/CHANGELOG.md"
	printf '{"version": "1.2.3"}\n' >"$PKG_ROOT/mcpb/manifest.json"
	printf '{"version": "1.2.3", "packages": [{"version": "1.2.3"}]}\n' >"$PKG_ROOT/server.json"
	printf 'LABEL org.opencontainers.image.version="1.2.3"\n' >"$PKG_ROOT/Dockerfile"
	printf 'pub\n' >"$PKG_ROOT/minisign.pub"
	printf '/target\n/dist\n' >"$PKG_ROOT/.gitignore"
	commit_all "$PKG_ROOT"
	fake_release_tools
}

signing_key() {
	mkdir -p "$HOME/.minisign"
	printf 'key\n' >"$HOME/.minisign/minisign.key"
}

release_run() {
	PATH="$FAKE_BIN:$BARE" "$BASH" "$PKG_ROOT/tools/release.sh" "$@"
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
	printf '#!/bin/sh\n' >"$pinned/cargo"
	printf '#!/bin/sh\necho "pinned dist $*" >>"$CALL_LOG"\nexec "%s/dist" "$@"\n' "$FAKE_BIN" >"$pinned/dist"
	chmod +x "$pinned/cargo" "$pinned/dist"
	fake_tool rustup 'printf "%s\n" "'"$pinned"'/cargo"'
	run release_run --package
	[ "$status" -eq 0 ]
	grep -q '^pinned dist build ' "$CALL_LOG"
}

@test "package stops on a missing tool before the gate runs" {
	local tool
	for tool in dist cargo-auditable cargo-zigbuild zig zip; do
		package_repository
		rm -f "$FAKE_BIN/$tool"
		run release_run --package
		[ "$status" -eq 1 ]
		[[ "$output" == *"$tool is not installed"* ]]
		[ ! -e "$CALL_LOG" ]
		rm -rf "$PKG_ROOT" "$BARE"
		mkdir -p "$BARE"
	done
}

@test "package runs the strict gate, builds, writes the SBOM, bundles, signs, and swaps dist in that order" {
	package_repository
	signing_key
	run release_run --package
	[ "$status" -eq 0 ]
	grep -qx 'verify --strict' "$CALL_LOG"
	[ "$(log_position '^verify ')" -lt "$(log_position '^dist plan ')" ]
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

@test "package installs the host binary only after the finished build is in dist" {
	package_repository
	run release_run --package
	[ "$status" -eq 0 ]
	[[ "$output" == *"installed ownserp 1.2.3 with dist swapped to $INSTALLED/ownserp"* ]]
	[ -z "$(find "$INSTALLED" -mindepth 1 -name '.ownserp.new.*')" ]
	[ -x "$INSTALLED/ownserp" ]
}

@test "package installs into the folder --dir names, starting a relative path from the folder it ran in" {
	package_repository
	mkdir -p "$BATS_TEST_TMPDIR/caller"
	cd "$BATS_TEST_TMPDIR/caller"
	run release_run --package --dir chosen-bin
	[ "$status" -eq 0 ]
	[[ "$output" == *"installed ownserp 1.2.3 with dist swapped to $BATS_TEST_TMPDIR/caller/chosen-bin/ownserp"* ]]
	[ -x "$BATS_TEST_TMPDIR/caller/chosen-bin/ownserp" ]
	[ ! -e "$INSTALLED/ownserp" ]
}

@test "package keeps the installed binary and reports no success when the new one cannot run" {
	package_repository
	mkdir -p "$INSTALLED"
	printf 'previous\n' >"$INSTALLED/ownserp"
	FAKE_VERSION_FAILS=1 run release_run --package
	[ "$status" -eq 1 ]
	[[ "$output" == *"the new binary does not run, so $INSTALLED/ownserp was left as it was"* ]]
	[[ "$output" != *"[SUCCESS] installed"* ]]
	[ "$(<"$INSTALLED/ownserp")" = "previous" ]
	[ -z "$(find "$INSTALLED" -name '.ownserp.new.*')" ]
}

@test "package warns that the checksums are unsigned when there is no signing key" {
	package_repository
	run release_run --package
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
	FAKE_MINISIGN_VERIFY_FAILS=1 run release_run --package
	[ "$status" -eq 1 ]
	[[ "$output" == *"the signature does not verify against"* ]]
	[ -f "$PKG_ROOT/dist/marker" ]
	[ ! -e "$INSTALLED" ]
}

@test "package keeps the old dist and leaves no temp folder when a target fails to build" {
	package_repository
	mkdir -p "$PKG_ROOT/dist"
	printf 'old\n' >"$PKG_ROOT/dist/marker"
	FAKE_DIST_FAILS=1 run release_run --package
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
	FAKE_SBOM_FAILS=1 run release_run --package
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
	FAKE_DIST_TARGETS="x86_64-unknown-linux-gnu aarch64-apple-darwin" run release_run --package
	[ "$status" -eq 1 ]
	[[ "$output" == *"aarch64-apple-darwin needs macOS or an Apple SDK"* ]]
	[[ "$output" == *"built 1 of 2 targets"* ]]
	[ -f "$PKG_ROOT/dist/marker" ]
	FAKE_DIST_TARGETS="x86_64-unknown-linux-gnu aarch64-apple-darwin" OWNSERP_ALLOW_PARTIAL=1 run release_run --package
	[ "$status" -eq 0 ]
	[ -f "$PKG_ROOT/dist/COMMIT" ]
	[ ! -e "$PKG_ROOT/dist/marker" ]
}

@test "package refuses a dirty tree and a changelog with no entries, and a dry run runs no tool" {
	package_repository
	printf 'x\n' >"$PKG_ROOT/untracked.txt"
	run release_run --package
	[ "$status" -eq 1 ]
	[[ "$output" == *"the working tree is not clean"* ]]
	rm "$PKG_ROOT/untracked.txt"
	run release_run --package --dry-run
	[ "$status" -eq 0 ]
	[[ "$output" == *"dry run: would run tools/verify.sh"* ]]
	[ ! -e "$CALL_LOG" ]
	[ ! -e "$PKG_ROOT/dist" ]
	printf '# Changelog\n\n## [Unreleased]\n\n## [1.2.3] - 2026-01-01\n' >"$PKG_ROOT/CHANGELOG.md"
	commit_all "$PKG_ROOT" two
	run release_run --package
	[ "$status" -eq 1 ]
	[[ "$output" == *"CHANGELOG.md has no entries under ## [1.2.3]"* ]]
}

@test "prepare stamps every file, keeps them readable, and prints no undo hint" {
	package_repository
	run release_run --prepare --patch
	[ "$status" -eq 0 ]
	[[ "$output" == *"prepared 1.2.4"* ]]
	[[ "$output" != *"prepare stopped"* ]]
	grep -q '^version = "1.2.4"$' "$PKG_ROOT/Cargo.toml"
	[ "$(jq -r .version "$PKG_ROOT/server.json")" = "1.2.4" ]
	[ "$(jq -r '.packages[0].version' "$PKG_ROOT/server.json")" = "1.2.4" ]
	[ "$(jq -r .version "$PKG_ROOT/mcpb/manifest.json")" = "1.2.4" ]
	grep -qF 'org.opencontainers.image.version="1.2.4"' "$PKG_ROOT/Dockerfile"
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
	FAKE_CARGO_FAILS_ON=metadata run release_run --prepare --patch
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
	run release_run --prepare --patch
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not rewrite $PKG_ROOT/server.json"* ]]
	[ "$(grep -c 'prepare stopped before it finished, so the files it touched were restored' <<<"$output")" -eq 1 ]
	[ -z "$(git -C "$PKG_ROOT" status --porcelain)" ]
}

@test "prepare names the files an interrupted run left behind and changes nothing" {
	package_repository
	: >"$PKG_ROOT/.stamp.ABC123"
	: >"$PKG_ROOT/Cargo.toml.bak"
	run release_run --prepare --patch
	[ "$status" -eq 1 ]
	[[ "$output" == *"an interrupted --prepare left .stamp.ABC123 Cargo.toml.bak"* ]]
	[[ "$output" == *"git checkout -- Cargo.toml server.json mcpb/manifest.json Dockerfile CHANGELOG.md"* ]]
	grep -qx 'version = "1.2.3"' "$PKG_ROOT/Cargo.toml"
	rm "$PKG_ROOT/.stamp.ABC123" "$PKG_ROOT/Cargo.toml.bak"
	: >"$PKG_ROOT/.stamp.prepare"
	run release_run --prepare --patch
	[ "$status" -eq 1 ]
	[[ "$output" == *"an interrupted --prepare left .stamp.prepare"* ]]
	grep -qx 'version = "1.2.3"' "$PKG_ROOT/Cargo.toml"
}

@test "release refuses two bump choices and --unsigned outside --tag with the usage code" {
	package_repository
	local arguments
	for arguments in "--prepare --patch --version 9.9.9" "--prepare --version 9.9.9 --patch" "--prepare --patch --minor" "--prepare --unsigned --patch" "--package --unsigned" "--tag --dir bin" "--package --dir"; do
		# shellcheck disable=SC2086 # each case is split into its flags on purpose
		run --separate-stderr release_run $arguments
		[ "$status" -eq 2 ]
		[[ "$stderr" == *"Usage: tools/release.sh"* ]]
	done
	run --separate-stderr release_run --prepare --patch --version 9.9.9
	[[ "$stderr" == *"choose one of --patch, --minor, --major, or --version"* ]]
	[ -z "$(git -C "$PKG_ROOT" status --porcelain)" ]
}

@test "package reuses a strict gate pass recorded for this exact tree" {
	package_repository
	printf '%s %s strict\n' "$(git -C "$PKG_ROOT" rev-parse 'HEAD^{tree}')" "$(date +%s)" >"$PKG_ROOT/.git/ownserp-gate-passed"
	run release_run --package
	[ "$status" -eq 0 ]
	[[ "$output" == *"a strict gate pass is recorded for this exact tree in the last 24 hours; not running the gate again"* ]]
	run grep -q '^verify ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	printf '%s %s plain\n' "$(git -C "$PKG_ROOT" rev-parse 'HEAD^{tree}')" "$(date +%s)" >"$PKG_ROOT/.git/ownserp-gate-passed"
	run release_run --package
	[ "$status" -eq 0 ]
	grep -qx 'verify --strict' "$CALL_LOG"
}

@test "package checks the install folder before the gate runs" {
	package_repository
	mkdir -p "$INSTALLED/ownserp"
	run release_run --package
	[ "$status" -eq 1 ]
	[[ "$output" == *"$INSTALLED/ownserp is a folder, so no binary can be installed there; move that folder away, or pass --dir with a folder you own"* ]]
	run grep -q '^verify ' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "prepare dry run changes nothing and refuses a version that is not newer" {
	package_repository
	run release_run --prepare --patch --dry-run
	[ "$status" -eq 0 ]
	[[ "$output" == *"dry run: would set the version"* ]]
	[ -z "$(git -C "$PKG_ROOT" status --porcelain)" ]
	run release_run --prepare --version 1.2.3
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
	mkdir -p "$root/tools" "$root/dist"
	cp "$REPO/tools/release.sh" "$REPO/tools/lib.sh" "$root/tools/"
	printf '[workspace.package]\nversion = "1.2.3"\n' >"$root/Cargo.toml"
	printf '# Changelog\n\n## [Unreleased]\n\n## [1.2.3] - 2026-01-01\n\n- Entry.\n' >"$root/CHANGELOG.md"
	printf 'sum\n' >"$root/dist/sha256.sum"
	printf 'bundle\n' >"$root/dist/ownserp-1.2.3.mcpb"
	printf '/dist\n' >"$root/.gitignore"
	cat >"$root/tools/verify.sh" <<STUB
#!/usr/bin/env bash
cd "\$(dirname "\$0")/.."
echo "verify \$*" >>"$BATS_TEST_TMPDIR/gate-runs"
[ -z "\${STUB_FAILS:-}" ] || exit 1
[ -z "\${STUB_MOVES_HEAD:-}" ] || git -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false commit -q --allow-empty -m moved
[ -z "\${STUB_WRITES:-}" ] || echo late >late-file
[ -n "\${STUB_RECORDS_NOTHING:-}" ] || printf '%s %s strict\n' "\$(git rev-parse 'HEAD^{tree}')" "\$(date +%s)" >"\$(git rev-parse --git-path ownserp-gate-passed)"
STUB
	chmod +x "$root/tools/verify.sh"
	export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.test GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.test
	git init -q --bare "$origin"
	commit_all "$root"
	git -C "$root" remote add origin "$origin"
	git -C "$root" push -q origin main
	git -C "$root" rev-parse HEAD >"$root/dist/COMMIT"
	command -v cargo >/dev/null || skip "cargo is not installed"
	command -v jq >/dev/null || skip "jq is not installed"
	TAG_ROOT="$root"
}

@test "tag accepts a dist packaged from HEAD on main equal to origin/main" {
	tag_fixture
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned --dry-run
	[ "$status" -eq 0 ]
	[[ "$output" == *"dry run: would run the strict gate and create v1.2.3"* ]]
}

@test "tag refuses a dist packaged from another commit" {
	tag_fixture
	printf '0000000000000000000000000000000000000000\n' >"$TAG_ROOT/dist/COMMIT"
	run "$TAG_ROOT/tools/release.sh" --tag --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/ was packaged from 0000000000000000000000000000000000000000"* ]]
}

@test "tag refuses a dist with no COMMIT file" {
	tag_fixture
	rm "$TAG_ROOT/dist/COMMIT"
	run "$TAG_ROOT/tools/release.sh" --tag --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing"*"dist/COMMIT"* ]]
}

@test "tag refuses a HEAD that is not on main" {
	tag_fixture
	git -C "$TAG_ROOT" checkout -q -b release-branch
	run "$TAG_ROOT/tools/release.sh" --tag --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"HEAD is on release-branch, not main"* ]]
}

@test "tag refuses a main that differs from origin/main" {
	tag_fixture
	commit_all "$TAG_ROOT" two
	git -C "$TAG_ROOT" rev-parse HEAD >"$TAG_ROOT/dist/COMMIT"
	run "$TAG_ROOT/tools/release.sh" --tag --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"main is not equal to origin/main"* ]]
}

@test "tag names the push and the delete when the tag already exists" {
	tag_fixture
	git -C "$TAG_ROOT" tag v1.2.3
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"tag v1.2.3 already exists at $(git -C "$TAG_ROOT" rev-parse --short=12 HEAD), which is HEAD, and is not on origin; push it with: git push origin v1.2.3"* ]]
	[[ "$output" == *"git tag -d v1.2.3"* ]]
	git -C "$TAG_ROOT" push -q origin v1.2.3
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"which is HEAD, and is on origin, so it is released"* ]]
	[[ "$output" != *"git tag -d"* ]]
}

record_strict_pass() {
	local root="$1" age="${2:-0}" mode="${3:-strict}"
	printf '%s %s %s\n' "$(git -C "$root" rev-parse 'HEAD^{tree}')" "$(($(date +%s) - age))" "$mode" >"$root/.git/ownserp-gate-passed"
}

@test "tag runs the strict gate once and creates an annotated tag at the checked commit when unsigned is allowed" {
	tag_fixture
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned
	[ "$status" -eq 0 ]
	[ "$(cat "$BATS_TEST_TMPDIR/gate-runs")" = "verify --strict" ]
	[ "$(git -C "$TAG_ROOT" cat-file -t v1.2.3)" = "tag" ]
	[ "$(git -C "$TAG_ROOT" rev-parse 'v1.2.3^{commit}')" = "$(git -C "$TAG_ROOT" rev-parse HEAD)" ]
	[[ "$output" == *"created tag v1.2.3 at $(git -C "$TAG_ROOT" rev-parse --short=12 HEAD) (not pushed)"* ]]
	[[ "$output" == *"git push origin v1.2.3"* ]]
}

@test "tag reuses a strict pass recorded for this exact tree and does not run the gate" {
	tag_fixture
	record_strict_pass "$TAG_ROOT"
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned --dry-run
	[ "$status" -eq 0 ]
	[[ "$output" == *"a strict gate pass is recorded for this tree, so it would be reused"* ]]
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned
	[ "$status" -eq 0 ]
	[[ "$output" == *"not running the gate again"* ]]
	[ ! -e "$BATS_TEST_TMPDIR/gate-runs" ]
	[ "$(git -C "$TAG_ROOT" tag -l)" = "v1.2.3" ]
}

@test "tag runs the gate again when the recorded pass is plain, old, from the future, or for another tree" {
	tag_fixture
	local wanted="dry run: would run the strict gate"
	record_strict_pass "$TAG_ROOT" 0 plain
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned --dry-run
	[[ "$output" == *"$wanted"* ]]
	record_strict_pass "$TAG_ROOT" 90000
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned --dry-run
	[[ "$output" == *"$wanted"* ]]
	record_strict_pass "$TAG_ROOT" -100000
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned --dry-run
	[[ "$output" == *"$wanted"* ]]
	printf '0000000000000000000000000000000000000000 %s strict\n' "$(date +%s)" >"$TAG_ROOT/.git/ownserp-gate-passed"
	run "$TAG_ROOT/tools/release.sh" --tag --unsigned --dry-run
	[[ "$output" == *"$wanted"* ]]
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
}

@test "tag creates nothing when the gate fails, moves HEAD, changes the tree, or records no strict pass" {
	tag_fixture
	STUB_FAILS=1 run "$TAG_ROOT/tools/release.sh" --tag --unsigned
	[ "$status" -eq 1 ]
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
	STUB_RECORDS_NOTHING=1 run "$TAG_ROOT/tools/release.sh" --tag --unsigned
	[ "$status" -eq 1 ]
	[[ "$output" == *"the gate recorded no strict pass for this tree, so nothing was tagged; rerun tools/release.sh --tag"* ]]
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
	STUB_WRITES=1 run "$TAG_ROOT/tools/release.sh" --tag --unsigned
	[ "$status" -eq 1 ]
	[[ "$output" == *"the working tree changed while the gate ran"* ]]
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
	rm "$TAG_ROOT/late-file" "$TAG_ROOT/.git/ownserp-gate-passed"
	STUB_MOVES_HEAD=1 run "$TAG_ROOT/tools/release.sh" --tag --unsigned
	[ "$status" -eq 1 ]
	[[ "$output" == *"HEAD moved while the gate ran, so nothing was tagged"* ]]
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
}

@test "tag refuses to make an unsigned tag unless --unsigned is given" {
	tag_fixture
	run "$TAG_ROOT/tools/release.sh" --tag --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"no git signing key is configured; set user.signingkey (RELEASING.md, Signing key), or pass --unsigned for an annotated tag"* ]]
	run "$TAG_ROOT/tools/release.sh" --tag
	[ "$status" -eq 1 ]
	[ ! -e "$BATS_TEST_TMPDIR/gate-runs" ]
	[ -z "$(git -C "$TAG_ROOT" tag -l)" ]
}

@test "tag signs with the configured SSH key and warns when git cannot verify the signature" {
	command -v ssh-keygen >/dev/null || skip "ssh-keygen is not installed"
	tag_fixture
	ssh-keygen -q -t ed25519 -N '' -C t@example.test -f "$BATS_TEST_TMPDIR/signing" >/dev/null
	git -C "$TAG_ROOT" config gpg.format ssh
	git -C "$TAG_ROOT" config user.signingkey "$BATS_TEST_TMPDIR/signing"
	run "$TAG_ROOT/tools/release.sh" --tag
	[ "$status" -eq 0 ]
	[[ "$output" == *"git could not verify the signature of v1.2.3"* ]]
	[[ "$output" == *"gpg.ssh.allowedSignersFile"* ]]
	git -C "$TAG_ROOT" cat-file -p v1.2.3 | grep -q 'BEGIN SSH SIGNATURE'
	git -C "$TAG_ROOT" tag -d v1.2.3 >/dev/null
	printf 't@example.test %s\n' "$(cut -d' ' -f1,2 "$BATS_TEST_TMPDIR/signing.pub")" >"$BATS_TEST_TMPDIR/allowed_signers"
	git -C "$TAG_ROOT" config gpg.ssh.allowedSignersFile "$BATS_TEST_TMPDIR/allowed_signers"
	run "$TAG_ROOT/tools/release.sh" --tag
	[ "$status" -eq 0 ]
	[[ "$output" != *"could not verify"* ]]
	git -C "$TAG_ROOT" tag -v v1.2.3
}

@test "a stamp that stops halfway leaves no temp file behind" {
	local root="$BATS_TEST_TMPDIR/stamp"
	mkdir -p "$root"
	printf '{"version": "1.0.0"}\n' >"$root/server.json"
	fake_tool mv 'exit 1'
	PATH="$FAKE_BIN:$PATH" run "$BASH" -c 'set -Eeuo pipefail; source "$1/tools/lib.sh"; trap remove_temp_files EXIT; set_manifest_version "$2/server.json" 2.0.0' _ "$REPO" "$root"
	[ "$status" -ne 0 ]
	[ -z "$(find "$root" -name '.stamp.*')" ]
	[ "$(<"$root/server.json")" = '{"version": "1.0.0"}' ]
}
