#!/usr/bin/env bats
# shellcheck disable=SC2016 # the single-quoted patterns match literal script text

setup() {
	REPO="$(cd "$BATS_TEST_DIRNAME/../.." && pwd)"
}

call_library() {
	"$BASH" -c 'set -Eeuo pipefail; source "$1/tools/lib.sh"; shift; "$@"' _ "$REPO" "$@"
}

line_of() {
	grep -nF -- "$1" "$REPO/tools/release.sh" | head -n 1 | cut -d: -f1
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

@test "the package step writes the SBOM after the checksums and before signing" {
	local checksums sbom signing
	checksums="$(line_of 'die "missing $DIST_DIR/sha256.sum')"
	sbom="$(line_of 'write_sbom "$host"')"
	signing="$(line_of 'minisign -Sm "$DIST_DIR/sha256.sum"')"
	[ -n "$checksums" ] && [ -n "$sbom" ] && [ -n "$signing" ]
	[ "$checksums" -lt "$sbom" ]
	[ "$sbom" -lt "$signing" ]
}

@test "the SBOM step lists the file in sha256.sum and fails the package on error" {
	grep -qF 'sha256_line_of "$sbom" >>"$DIST_DIR/sha256.sum"' "$REPO/tools/release.sh"
	grep -qF 'die "ownserp sbom failed' "$REPO/tools/release.sh"
	grep -qF -- 'sbom --lockfile "$REPO/Cargo.lock" --output "$sbom"' "$REPO/tools/release.sh"
}

changelog_fixture() {
	mkdir -p "$BATS_TEST_TMPDIR/changes"
	cat >"$BATS_TEST_TMPDIR/changes/CHANGELOG.md" <<'MD'
# Changelog

## [Unreleased]

## [1.0.0] - 2026-01-01

- First.

[Unreleased]: https://github.com/devops-infinity/ownserp/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/devops-infinity/ownserp/releases/tag/v1.0.0
MD
	cd "$BATS_TEST_TMPDIR/changes"
}

@test "add_changelog_link moves the Unreleased compare link and adds the new link under it" {
	changelog_fixture
	run call_library add_changelog_link 1.1.0 1.0.0
	[ "$status" -eq 0 ]
	run tail -n 3 CHANGELOG.md
	[ "${lines[0]}" = "[Unreleased]: https://github.com/devops-infinity/ownserp/compare/v1.1.0...HEAD" ]
	[ "${lines[1]}" = "[1.1.0]: https://github.com/devops-infinity/ownserp/compare/v1.0.0...v1.1.0" ]
	[ "${lines[2]}" = "[1.0.0]: https://github.com/devops-infinity/ownserp/releases/tag/v1.0.0" ]
}

@test "add_changelog_link twice leaves one link and no blank line in the footer" {
	changelog_fixture
	call_library add_changelog_link 1.1.0 1.0.0
	call_library add_changelog_link 1.1.0 1.0.0
	[ "$(grep -c '^\[1.1.0\]: ' CHANGELOG.md)" -eq 1 ]
	[ "$(grep -c '^\[Unreleased\]: ' CHANGELOG.md)" -eq 1 ]
	run tail -n 4 CHANGELOG.md
	[[ "$output" != *$'\n\n'* ]]
	[ -z "$(find . -maxdepth 1 -name '.stamp*')" ]
}

@test "add_changelog_link appends the link when the file has no Unreleased link" {
	changelog_fixture
	grep -v '^\[Unreleased\]: ' CHANGELOG.md >without
	mv without CHANGELOG.md
	run call_library add_changelog_link 1.1.0 1.0.0
	[ "$status" -eq 0 ]
	[ "$(tail -n 1 CHANGELOG.md)" = "[1.1.0]: https://github.com/devops-infinity/ownserp/compare/v1.0.0...v1.1.0" ]
}

@test "the repository CHANGELOG footer compares Unreleased from the newest release and has no blank line" {
	local newest footer
	newest="$(grep -m1 '^## \[[0-9]' "$REPO/CHANGELOG.md" | sed -E 's/^## \[([^]]+)\].*/\1/')"
	grep -qF "[Unreleased]: https://github.com/devops-infinity/ownserp/compare/v$newest...HEAD" "$REPO/CHANGELOG.md"
	footer="$(sed -n '/^\[Unreleased\]: /,$p' "$REPO/CHANGELOG.md")"
	[[ "$footer" != *$'\n\n'* ]]
}

@test "prepare traps ERR to print the undo hint and clears the trap when it succeeds" {
	local trap_line clear_line
	trap_line="$(line_of "trap 'log_line FAILED \"prepare stopped before it finished")"
	clear_line="$(line_of 'trap - ERR')"
	[ -n "$trap_line" ] && [ -n "$clear_line" ]
	[ "$trap_line" -lt "$(line_of 'stamp_version "$REPO" "$CURRENT" "$new"')" ]
	[ "$clear_line" -gt "$trap_line" ]
	grep -qF 'git checkout -- .' "$REPO/tools/release.sh"
}

@test "package builds in a temp folder, writes dist/COMMIT, and swaps into dist only at the end" {
	local build swap commit install
	build="$(line_of 'BUILD_DIR="$(mktemp -d "$REPO/target/dist-build.XXXXXX")"')"
	commit="$(line_of 'git rev-parse HEAD >"$BUILD_DIR/COMMIT"')"
	swap="$(line_of 'mv "$BUILD_DIR" "$DIST_DIR"')"
	install="$(line_of 'mv -f "$installed_binary"')"
	[ -n "$build" ] && [ -n "$commit" ] && [ -n "$swap" ] && [ -n "$install" ]
	[ "$build" -lt "$(line_of 'write_sbom "$host"')" ]
	[ "$install" -lt "$commit" ]
	[ "$commit" -lt "$swap" ]
	run grep -n 'rm -rf -- "\$DIST_DIR"' "$REPO/tools/release.sh"
	[ "$status" -ne 0 ]
	grep -qF 'rm -rf "$BUILD_DIR"' "$REPO/tools/release.sh"
}

@test "the installed binary is staged with mktemp and removed by the cleanup trap" {
	grep -qF 'installed_binary="$(mktemp "$install_dir/.ownserp.new.XXXXXX")"' "$REPO/tools/release.sh"
	grep -qF 'TEMP_FILES+=("$installed_binary")' "$REPO/tools/release.sh"
	run grep -F '.ownserp.new"' "$REPO/tools/release.sh"
	[ "$status" -ne 0 ]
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
	git init -q --bare "$origin"
	git -C "$root" init -q -b main
	git -C "$root" remote add origin "$origin"
	git -C "$root" add -A
	git -C "$root" -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false commit -q -m one
	git -C "$root" push -q origin main
	git -C "$root" rev-parse HEAD >"$root/dist/COMMIT"
	command -v cargo >/dev/null || skip "cargo is not installed"
	command -v jq >/dev/null || skip "jq is not installed"
	TAG_ROOT="$root"
}

@test "tag accepts a dist packaged from HEAD on main equal to origin/main" {
	tag_fixture
	run "$TAG_ROOT/tools/release.sh" --tag --dry-run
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
	git -C "$TAG_ROOT" -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false commit -q --allow-empty -m two
	git -C "$TAG_ROOT" rev-parse HEAD >"$TAG_ROOT/dist/COMMIT"
	run "$TAG_ROOT/tools/release.sh" --tag --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"main is not equal to origin/main"* ]]
}
