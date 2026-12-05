#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

load helpers

setup() {
	common_setup
	MINIMAL_BIN="$BATS_TEST_TMPDIR/minimal"
}

minimal_path() {
	link_tools "$MINIMAL_BIN" cat date dirname
}

@test "release help exits zero" {
	run "$REPO/tools/release.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Usage: tools/release.sh"* ]]
}

@test "every script exits 2 with its usage on an unknown option" {
	local script
	for script in release reinstall install-local install-hooks registry-auth npm-auth-setup publish-npm; do
		run --separate-stderr "$REPO/tools/$script.sh" --nonsense
		[ "$status" -eq 2 ]
		[ -z "$output" ]
		[[ "$stderr" == *"unknown option: --nonsense"* ]]
		[[ "$stderr" == *"Usage: tools/$script.sh"* ]]
	done
}

@test "release exits 2 when no mode is chosen" {
	run --separate-stderr "$REPO/tools/release.sh" --dry-run
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"choose --prepare, --package, or --tag"* ]]
	[[ "$stderr" == *"Usage: tools/release.sh"* ]]
}

@test "release prepare needs a bump or a version" {
	run "$REPO/tools/release.sh" --prepare --dry-run
	[ "$status" -ne 0 ]
	[[ "$output" == *"needs --patch"* ]]
}

@test "release package refuses a version flag" {
	run "$REPO/tools/release.sh" --package --version 9.9.9 --dry-run
	[ "$status" -ne 0 ]
	[[ "$output" == *"bump first"* ]]
}

@test "release refuses a second mode flag with the usage code" {
	local first second
	for first in --prepare --package --tag; do
		for second in --prepare --package --tag; do
			run --separate-stderr "$REPO/tools/release.sh" "$first" "$second" --dry-run
			[ "$status" -eq 2 ]
			[[ "$stderr" == *"choose one mode"* ]]
			[[ "$stderr" == *"--tag runs after --package"* ]]
		done
	done
}

@test "reinstall help exits zero" {
	run "$REPO/tools/reinstall.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Build OwnSERP"* ]]
}

@test "install-hooks help exits zero" {
	run "$REPO/tools/install-hooks.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"--remove"* ]]
}

@test "npm auth setup help exits zero" {
	run "$REPO/tools/npm-auth-setup.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Bypass two-factor authentication"* ]]
}

@test "registry auth help exits zero" {
	run "$REPO/tools/registry-auth.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"MCP_GITHUB_TOKEN"* ]]
}

@test "the version stamp reaches the manifest, the requirement, and the readme" {
	local tree
	tree="$BATS_TEST_TMPDIR/tree"
	mkdir -p "$tree"
	mkdir -p "$tree/crates/ownserp"
	printf '[workspace.package]\nversion = "1.2.3"\n' >"$tree/Cargo.toml"
	printf '[dependencies]\nownserp-core = { path = "../ownserp-core", version = "1.2.0" }\n' >"$tree/crates/ownserp/Cargo.toml"
	printf 'VERSION=1.2.3\n' >"$tree/README.md"
	source "$REPO/tools/lib.sh"
	stamp_version "$tree" 1.2.3 1.3.0
	grep -q '^version = "1.3.0"$' "$tree/Cargo.toml"
	grep -qF 'ownserp-core = { path = "../ownserp-core", version = "1.3.0" }' "$tree/crates/ownserp/Cargo.toml"
	grep -qF 'VERSION=1.3.0' "$tree/README.md"
}

@test "the version check refuses a stale requirement or readme" {
	local tree
	tree="$BATS_TEST_TMPDIR/tree"
	mkdir -p "$tree"
	mkdir -p "$tree/crates/ownserp"
	printf '[workspace.package]\nversion = "1.3.0"\n' >"$tree/Cargo.toml"
	printf '[dependencies]\nownserp-core = { path = "../ownserp-core", version = "1.2.0" }\n' >"$tree/crates/ownserp/Cargo.toml"
	printf 'VERSION=1.2.3\n' >"$tree/README.md"
	source "$REPO/tools/lib.sh"
	run verify_version_stamps "$tree" 1.3.0
	[ "$status" -ne 0 ]
	[[ "$output" == *"crates/ownserp/Cargo.toml"* ]]
	[[ "$output" == *"README.md"* ]]
}

@test "the changelog heading keeps unreleased on top and moves the notes under the new version" {
	local tree
	tree="$BATS_TEST_TMPDIR/tree"
	mkdir -p "$tree"
	printf '# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- a fresh fix\n\n## [1.3.1] - 2026-10-25\n\n### Fixed\n\n- an older fix\n' >"$tree/CHANGELOG.md"
	source "$REPO/tools/lib.sh"
	insert_changelog_heading "$tree" 1.3.2 2026-10-26
	run grep -n '^## ' "$tree/CHANGELOG.md"
	[ "$status" -eq 0 ]
	[[ "${lines[0]}" == *"## [Unreleased]"* ]]
	[[ "${lines[1]}" == *"## [1.3.2] - 2026-10-26"* ]]
	[[ "${lines[2]}" == *"## [1.3.1] - 2026-10-25"* ]]
	grep -A5 '^## \[1.3.2\]' "$tree/CHANGELOG.md" | grep -q 'a fresh fix'
}

@test "the shell syntax check fails and names the broken file" {
	local tree
	tree="$BATS_TEST_TMPDIR/tree"
	mkdir -p "$tree"
	printf '#!/usr/bin/env bash\nset -e\n' >"$tree/good.sh"
	printf '#!/usr/bin/env bash\nif then\n' >"$tree/broken.sh"
	source "$REPO/tools/lib.sh"
	run check_shell_syntax "$tree/good.sh"
	[ "$status" -eq 0 ]
	run check_shell_syntax "$tree/good.sh" "$tree/broken.sh"
	[ "$status" -ne 0 ]
	[[ "$output" == *"syntax error in $tree/broken.sh"* ]]
}

@test "the tag step refuses a dist built for another version" {
	local tree
	tree="$BATS_TEST_TMPDIR/tree"
	mkdir -p "$tree"
	: >"$tree/sha256.sum"
	source "$REPO/tools/lib.sh"
	run require_packaged_dist 1.3.2 "$tree"
	[ "$status" -ne 0 ]
	[[ "$output" == *"ownserp-1.3.2.mcpb"* ]]
	touch "$tree/ownserp-1.3.2.mcpb"
	run require_packaged_dist 1.3.2 "$tree"
	[ "$status" -eq 0 ]
}

@test "registry auth passes the MCP token through the environment" {
	local tree
	tree="$BATS_TEST_TMPDIR/tree"
	mkdir -p "$tree"
	cat >"$tree/mcp-publisher" <<'EOF'
#!/usr/bin/env bash
printf '%s' "$MCP_GITHUB_TOKEN" >"$TOKEN_OUT"
printf '%s\n' "$*" >"$TOKEN_OUT.arguments"
EOF
	for tool in gh npm docker; do
		printf '#!/usr/bin/env bash\nexit 1\n' >"$tree/$tool"
	done
	chmod +x "$tree/mcp-publisher" "$tree/gh" "$tree/npm" "$tree/docker"
	export MCP_GITHUB_TOKEN=token-value
	export TOKEN_OUT="$tree/token"
	export PATH="$tree:$PATH"
	run "$REPO/tools/registry-auth.sh"
	[ "$status" -eq 0 ]
	[ "$(cat "$tree/token")" = "token-value" ]
	[ "$(cat "$tree/token.arguments")" = "login github" ]
	[[ "$output" != *"token-value"* ]]
	[[ "$output" == *"store sessions on this machine; clear them with: docker logout ghcr.io and mcp-publisher logout"* ]]
}

@test "install-hooks --remove accepts a key that was never set and fails when git cannot unset it" {
	local tree="$BATS_TEST_TMPDIR/unhook" code
	mkdir -p "$tree/tools"
	cp "$REPO/tools/lib.sh" "$REPO/tools/install-hooks.sh" "$tree/tools/"
	fake_tool git 'exit "$FAKE_GIT_STATUS"'
	for code in 0 5; do
		FAKE_GIT_STATUS="$code" PATH="$FAKE_BIN:$PATH" run "$tree/tools/install-hooks.sh" --remove
		[ "$status" -eq 0 ]
		[[ "$output" == *"repository hooks removed"* ]]
	done
	FAKE_GIT_STATUS=4 PATH="$FAKE_BIN:$PATH" run "$tree/tools/install-hooks.sh" --remove
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not unset core.hooksPath (git config exit 4)"* ]]
	[[ "$output" != *"repository hooks removed"* ]]
}

hook_repository() {
	HOOK_ROOT="$BATS_TEST_TMPDIR/hookrepo"
	export HOOK_LOG="$BATS_TEST_TMPDIR/hooks.log"
	mkdir -p "$HOOK_ROOT/tools" "$HOOK_ROOT/.githooks"
	cp "$REPO/tools/lib.sh" "$HOOK_ROOT/tools/"
	cp "$REPO/.githooks/pre-push" "$HOOK_ROOT/.githooks/"
	printf '#!/bin/sh\necho "verify" >>"$HOOK_LOG"\n' >"$HOOK_ROOT/tools/verify.sh"
	printf '#!/bin/sh\necho "prune $*" >>"$HOOK_LOG"\n' >"$HOOK_ROOT/tools/reinstall.sh"
	chmod +x "$HOOK_ROOT/tools/verify.sh" "$HOOK_ROOT/tools/reinstall.sh" "$HOOK_ROOT/.githooks/pre-push"
	commit_all "$HOOK_ROOT"
}

@test "the pre-push hook prunes the build cache and then runs the gate on a clean tree" {
	hook_repository
	run "$HOOK_ROOT/.githooks/pre-push"
	[ "$status" -eq 0 ]
	[[ "$output" == *"running the gate on HEAD and the working tree before push"* ]]
	[ "$(sed -n 1p "$HOOK_LOG")" = "prune --prune-only" ]
	[ "$(sed -n 2p "$HOOK_LOG")" = "verify" ]
}

@test "the pre-push hook refuses a dirty tree and says it checks HEAD and the working tree" {
	hook_repository
	printf 'x\n' >"$HOOK_ROOT/untracked.txt"
	run "$HOOK_ROOT/.githooks/pre-push"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the working tree is not clean; the gate checks HEAD and the working tree"* ]]
	[ ! -e "$HOOK_LOG" ]
}

@test "the pre-push hook still runs the gate when the build cache prune fails" {
	hook_repository
	printf '#!/bin/sh\nexit 1\n' >"$HOOK_ROOT/tools/reinstall.sh"
	commit_all "$HOOK_ROOT" two
	run "$HOOK_ROOT/.githooks/pre-push"
	[ "$status" -eq 0 ]
	[[ "$output" == *"the build cache prune did not finish; the gate still runs"* ]]
	[ "$(<"$HOOK_LOG")" = "verify" ]
}

@test "the pre-push hook reuses a fresh gate pass for this exact tree and runs neither the prune nor the gate" {
	local tree now mode
	hook_repository
	tree="$(git -C "$HOOK_ROOT" rev-parse 'HEAD^{tree}')"
	now="$(date +%s)"
	for mode in strict plain; do
		printf '%s %s %s\n' "$tree" "$now" "$mode" >"$HOOK_ROOT/.git/ownserp-gate-passed"
		run "$HOOK_ROOT/.githooks/pre-push"
		[ "$status" -eq 0 ]
		[[ "$output" == *"a gate pass is recorded for this exact tree in the last 24 hours; not running the gate again"* ]]
		[ ! -e "$HOOK_LOG" ]
	done
	printf '%s %s strict\n' "$tree" "$((now - 90000))" >"$HOOK_ROOT/.git/ownserp-gate-passed"
	run "$HOOK_ROOT/.githooks/pre-push"
	[ "$status" -eq 0 ]
	[ "$(sed -n 2p "$HOOK_LOG")" = "verify" ]
	rm "$HOOK_LOG"
	printf '0000000000000000000000000000000000000000 %s strict\n' "$now" >"$HOOK_ROOT/.git/ownserp-gate-passed"
	run "$HOOK_ROOT/.githooks/pre-push"
	[ "$(sed -n 2p "$HOOK_LOG")" = "verify" ]
}

@test "the git hooks run under the system bash, which may be older than 4.4" {
	[ -x /bin/bash ] || skip "no /bin/bash"
	hook_repository
	run /bin/bash "$HOOK_ROOT/.githooks/pre-push"
	[ "$status" -eq 0 ]
	[ "$(sed -n 2p "$HOOK_LOG")" = "verify" ]
}

publish_repository() {
	local name="${1:-@devops-infinity/ownserp}" repository="${2:-https://github.com/devops-infinity/ownserp}" stage="$BATS_TEST_TMPDIR/npm-stage"
	PUBLISH_ROOT="$BATS_TEST_TMPDIR/publishrepo"
	mkdir -p "$PUBLISH_ROOT/tools" "$PUBLISH_ROOT/dist" "$stage/package"
	cp "$REPO/tools/lib.sh" "$REPO/tools/publish-npm.sh" "$PUBLISH_ROOT/tools/"
	printf '[workspace.package]\nversion = "1.2.3"\nrepository = "%s"\n' "$repository" >"$PUBLISH_ROOT/Cargo.toml"
	printf 'untrusted comment: minisign public key\nRWQkey\n' >"$PUBLISH_ROOT/minisign.pub"
	printf '{"name": "%s", "version": "1.2.3"}\n' "$name" >"$stage/package/package.json"
	chmod 644 "$stage/package/package.json"
	tar -czf "$PUBLISH_ROOT/dist/ownserp-npm-package.tar.gz" -C "$stage" package
	{
		printf '0000  ownserp-installer.sh\n'
		printf '%s  ownserp-npm-package.tar.gz\n' "$(sha256_hex "$PUBLISH_ROOT/dist/ownserp-npm-package.tar.gz")"
	} >"$PUBLISH_ROOT/dist/sha256.sum"
	printf 'signature\n' >"$PUBLISH_ROOT/dist/sha256.sum.minisig"
	printf '/target\n/dist\n' >"$PUBLISH_ROOT/.gitignore"
	commit_all "$PUBLISH_ROOT"
	git -C "$PUBLISH_ROOT" rev-parse HEAD >"$PUBLISH_ROOT/dist/COMMIT"
	fake_tool minisign 'echo "minisign $*" >>"$CALL_LOG"
[ -z "${FAKE_MINISIGN_VERIFY_FAILS:-}" ] || exit 1'
	fake_tool npm 'echo "npm $*" >>"$CALL_LOG"
[ "$1" != "whoami" ] || [ -z "${FAKE_NPM_NO_AUTH:-}" ] || exit 1
if [ "$1" = pack ] && [ "$3" = --dry-run ]; then
	cp -p "$2/package.json" "${CALL_LOG%/*}/packed-package.json"
	printf "%s\n" "$2" >"${CALL_LOG%/*}/packed-folder"
fi'
}

@test "publish-npm reads its options before it looks for npm" {
	minimal_path
	run env PATH="$MINIMAL_BIN" "$BASH" "$REPO/tools/publish-npm.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"not byte-identical"* ]]
	[[ "$output" == *"Needs Node.js 22 or newer"* ]]
	run env PATH="$MINIMAL_BIN" "$BASH" "$REPO/tools/publish-npm.sh" --nonsense
	[ "$status" -eq 2 ]
	run env PATH="$MINIMAL_BIN" "$BASH" "$REPO/tools/publish-npm.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"npm is not installed; install Node.js 22 or newer"* ]]
}

@test "publish-npm dry run packs the signed archive with mcpName and no scripts, and leaves no temp file" {
	publish_repository
	mkdir -p "$PUBLISH_ROOT/target/distrib/ownserp-npm-package"
	printf '{"name": "@devops-infinity/ownserp", "version": "9.9.9"}\n' >"$PUBLISH_ROOT/target/distrib/ownserp-npm-package/package.json"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 0 ]
	local packed="$BATS_TEST_TMPDIR/packed-package.json"
	[ "$(jq -r .mcpName "$packed")" = "io.github.devops-infinity/ownserp" ]
	[ "$(jq -r .version "$packed")" = "1.2.3" ]
	[[ "$(ls -ld "$packed")" == "-rw-r--r--"* ]]
	[[ "$(<"$BATS_TEST_TMPDIR/packed-folder")" == "$TMPDIR/ownserp-npm-package."* ]]
	[ -z "$(find "$TMPDIR" -mindepth 1)" ]
	grep -q '^minisign -Vm .*/dist/sha256.sum -p .*/minisign.pub$' "$CALL_LOG"
	grep -q '^npm pack .* --dry-run --ignore-scripts$' "$CALL_LOG"
	run grep -q '^npm publish' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "publish-npm refuses an archive missing from dist and names both ways to get it" {
	publish_repository
	rm "$PUBLISH_ROOT/dist/ownserp-npm-package.tar.gz"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing dist/ownserp-npm-package.tar.gz"* ]]
	[[ "$output" == *"gh release download v1.2.3 --pattern ownserp-npm-package.tar.gz --pattern sha256.sum --pattern sha256.sum.minisig --dir dist --clobber"* ]]
	[[ "$output" == *"tools/release.sh --package"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "publish-npm refuses checksums whose signature does not verify" {
	publish_repository
	FAKE_MINISIGN_VERIFY_FAILS=1 PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/sha256.sum does not verify against minisign.pub"* ]]
	run grep -q '^npm ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	rm "$PUBLISH_ROOT/dist/sha256.sum.minisig"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing dist/sha256.sum or dist/sha256.sum.minisig"* ]]
}

@test "publish-npm refuses an archive that does not match the signed checksum list" {
	publish_repository
	printf 'tampered' >>"$PUBLISH_ROOT/dist/ownserp-npm-package.tar.gz"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/ownserp-npm-package.tar.gz does not match its line in the signed dist/sha256.sum"* ]]
	run grep -q '^npm ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	[ -z "$(find "$TMPDIR" -mindepth 1)" ]
	printf '0000  ownserp-installer.sh\n' >"$PUBLISH_ROOT/dist/sha256.sum"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/sha256.sum does not list ownserp-npm-package.tar.gz"* ]]
}

publishing_npm() {
	fake_tool npm 'echo "npm $*" >>"$CALL_LOG"
case "$1" in
pack)
	dest=""
	while [ $# -gt 0 ]; do
		[ "$1" = "--pack-destination" ] && dest="$2"
		shift
	done
	printf tarball >"$dest/devops-infinity-ownserp-1.2.3.tgz"
	printf "[{\"filename\":\"devops-infinity-ownserp-1.2.3.tgz\",\"integrity\":\"sha512-local\"}]\n"
	;;
publish)
	if [ -n "${FAKE_NPM_EOTP:-}" ]; then
		echo "npm error code EOTP"
		exit 1
	fi
	echo "+ @devops-infinity/ownserp@1.2.3"
	;;
view)
	if [ "$3" = dist.integrity ]; then
		printf "%s\n" "${FAKE_NPM_PUBLISHED_INTEGRITY:-}"
		exit 0
	fi
	if [ -n "${FAKE_NPM_VIEW_ERROR:-}" ]; then
		echo "$FAKE_NPM_VIEW_ERROR" >&2
		exit 1
	fi
	[ -n "${FAKE_NPM_UNLISTED:-}" ] || echo 1.2.3
	;;
esac'
	printf tarball >"$BATS_TEST_TMPDIR/expected.tgz"
	EXPECTED_SHA_LINE="$(sha256_hex "$BATS_TEST_TMPDIR/expected.tgz")  devops-infinity-ownserp-1.2.3.tgz"
	PUBLISH_TMP="$BATS_TEST_TMPDIR/tmp"
	mkdir -p "$PUBLISH_TMP"
}

@test "publish-npm publishes the packed tarball and writes its sha256 to dist" {
	publish_repository
	publishing_npm
	local expected="$EXPECTED_SHA_LINE"
	TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh"
	[ "$status" -eq 0 ]
	[ "$(<"$PUBLISH_ROOT/dist/ownserp-npm.sha256")" = "$expected" ]
	[[ "$output" == *"$expected"*"publishing @devops-infinity/ownserp 1.2.3"* ]]
	[ -z "$(find "$PUBLISH_TMP" -mindepth 1)" ]
	grep -q '^npm pack .* --json --ignore-scripts$' "$CALL_LOG"
	grep -q '^npm publish .*/devops-infinity-ownserp-1.2.3.tgz --access public --ignore-scripts$' "$CALL_LOG"
	[ "$(grep -n -m 1 '^npm pack ' "$CALL_LOG" | cut -d: -f1)" -lt "$(grep -n -m 1 '^npm publish ' "$CALL_LOG" | cut -d: -f1)" ]
	[ -z "$(find "$PUBLISH_ROOT/dist" -name '.ownserp-npm.sha256.*')" ]
}

@test "publish-npm prints the hash before it publishes and writes no dist hash when npm asks for a one-time code" {
	publish_repository
	publishing_npm
	FAKE_NPM_EOTP=1 TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"$EXPECTED_SHA_LINE"*"publishing @devops-infinity/ownserp 1.2.3"*"npm asked for a one-time code"* ]]
	[ ! -e "$PUBLISH_ROOT/dist/ownserp-npm.sha256" ]
	[ -z "$(find "$PUBLISH_ROOT/dist" -name '.ownserp-npm.sha256.*')" ]
	[ -z "$(find "$PUBLISH_TMP" -mindepth 1)" ]
	run grep -q '^npm view .* version$' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "publish-npm finishes a rerun when the registry already holds the same tarball and refuses a different one" {
	publish_repository
	publishing_npm
	FAKE_NPM_PUBLISHED_INTEGRITY=sha512-local TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh"
	[ "$status" -eq 0 ]
	[ "$(<"$PUBLISH_ROOT/dist/ownserp-npm.sha256")" = "$EXPECTED_SHA_LINE" ]
	[[ "$output" == *"already published from this tarball"* ]]
	[[ "$output" == *"gh release upload v1.2.3 dist/ownserp-npm.sha256"* ]]
	run grep -q '^npm publish ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	rm "$PUBLISH_ROOT/dist/ownserp-npm.sha256"
	FAKE_NPM_PUBLISHED_INTEGRITY=sha512-other TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"already on the registry from a different tarball"* ]]
	[ ! -e "$PUBLISH_ROOT/dist/ownserp-npm.sha256" ]
}

@test "publish-npm sends npm's own output to stderr and keeps stdout for the hash line" {
	publish_repository
	publishing_npm
	TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run --separate-stderr "$PUBLISH_ROOT/tools/publish-npm.sh"
	[ "$status" -eq 0 ]
	[ "$output" = "$EXPECTED_SHA_LINE" ]
}

@test "publish-npm accepts downloaded release files with no COMMIT when HEAD is the release tag" {
	publish_repository
	rm "$PUBLISH_ROOT/dist/COMMIT"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing dist/COMMIT, and HEAD is not the tag v1.2.3"* ]]
	git -C "$PUBLISH_ROOT" tag v1.2.3
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 0 ]
}

@test "publish-npm keeps the dist hash and the packed tarball when the registry never reports the version" {
	publish_repository
	publishing_npm
	FAKE_NPM_UNLISTED=1 PUBLISH_POLL_ATTEMPTS=3 PUBLISH_POLL_DELAY=0 TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the registry still answers nothing for 1.2.3 after 3 checks, 0 seconds apart"* ]]
	[ "$(<"$PUBLISH_ROOT/dist/ownserp-npm.sha256")" = "$EXPECTED_SHA_LINE" ]
	[ "$(grep -c '^npm view .* version$' "$CALL_LOG")" -eq 3 ]
	local kept
	kept="$(find "$PUBLISH_TMP" -mindepth 1 -maxdepth 1 -type d -name 'ownserp-npm-pack.*')"
	[ -f "$kept/devops-infinity-ownserp-1.2.3.tgz" ]
	[[ "$output" == *"kept the published tarball in $kept"* ]]
	[ -z "$(find "$PUBLISH_TMP" -name 'ownserp-npm-publish.*')" ]
}

@test "publish-npm ends with the last npm view error and no credential from it" {
	publish_repository
	publishing_npm
	FAKE_NPM_VIEW_ERROR="npm error code E401 https://someone:url-pass@registry.example.test _authToken=npm_aaaaaaaaaa Bearer header-value" \
		PUBLISH_POLL_ATTEMPTS=2 PUBLISH_POLL_DELAY=0 TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the last npm view error: npm error code E401 https://[redacted]@registry.example.test _authToken=[redacted] Bearer [redacted]"* ]]
	[[ "$output" != *"url-pass"* ]]
	[[ "$output" != *"npm_aaaaaaaaaa"* ]]
	[[ "$output" != *"header-value"* ]]
	[ -z "$(find "$PUBLISH_TMP" -name 'ownserp-npm-view.*')" ]
}

@test "publish-npm refuses a poll setting that is not a whole number" {
	publish_repository
	PUBLISH_POLL_ATTEMPTS=0 PATH="$FAKE_BIN:$PATH" run --separate-stderr "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"PUBLISH_POLL_ATTEMPTS must be a whole number of 1 or more, got: 0"* ]]
	PUBLISH_POLL_DELAY=soon PATH="$FAKE_BIN:$PATH" run --separate-stderr "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"PUBLISH_POLL_DELAY must be a whole number of seconds, got: soon"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "publish-npm takes the package and registry names from the workspace repository" {
	publish_repository "@example-org/example" "https://github.com/example-org/example"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 0 ]
	[ "$(jq -r .mcpName "$BATS_TEST_TMPDIR/packed-package.json")" = "io.github.example-org/example" ]
}

@test "publish-npm refuses a package whose name does not match the repository" {
	publish_repository "@other-org/other"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"the generated package is @other-org/other"* ]]
}

@test "publish-npm refuses a dist packaged from another commit or with no COMMIT file" {
	publish_repository
	printf '0000000000000000000000000000000000000000\n' >"$PUBLISH_ROOT/dist/COMMIT"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/ was packaged from 0000000000000000000000000000000000000000"* ]]
	rm "$PUBLISH_ROOT/dist/COMMIT"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing"*"dist/COMMIT"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "publish-npm refuses a dirty tree and an unauthenticated npm" {
	publish_repository
	printf 'x\n' >"$PUBLISH_ROOT/untracked.txt"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"the working tree is not clean"* ]]
	rm "$PUBLISH_ROOT/untracked.txt"
	FAKE_NPM_NO_AUTH=1 PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 1 ]
	[[ "$output" == *"npm is not authenticated"* ]]
}

npm_auth_fake() {
	fake_tool npm 'if [ "$1" = "whoami" ]; then
	if grep -qF "_authToken=good-token" "$NPM_CONFIG_USERCONFIG"; then
		echo tester
	else
		echo "401 Unauthorized"
		exit 1
	fi
fi'
}

@test "npm-auth-setup reads its options before it looks for npm" {
	minimal_path
	run env PATH="$MINIMAL_BIN" "$BASH" "$REPO/tools/npm-auth-setup.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Bypass two-factor authentication"* ]]
	run env PATH="$MINIMAL_BIN" "$BASH" "$REPO/tools/npm-auth-setup.sh" --nonsense
	[ "$status" -eq 2 ]
}

@test "npm-auth-setup keeps the other lines, sets owner-only permissions, and never prints the token" {
	npm_auth_fake
	printf 'registry=https://registry.npmjs.org/\n//registry.npmjs.org/:_authToken=old\n' >"$HOME/.npmrc"
	PATH="$FAKE_BIN:$PATH" run bash -c 'printf "good-token\n" | "$1"' _ "$REPO/tools/npm-auth-setup.sh"
	[ "$status" -eq 0 ]
	[[ "$output" == *"npm authenticated as tester"* ]]
	[[ "$output" != *"good-token"* ]]
	grep -qF 'registry=https://registry.npmjs.org/' "$HOME/.npmrc"
	grep -qF '_authToken=good-token' "$HOME/.npmrc"
	[ "$(grep -c '_authToken=' "$HOME/.npmrc")" -eq 1 ]
	[[ "$(ls -ld "$HOME/.npmrc")" == "-rw-------"* ]]
	[ -z "$(find "$HOME" -maxdepth 1 -name '.npmrc.*')" ]
}

@test "npm-auth-setup writes through a symlinked npmrc and keeps the link" {
	npm_auth_fake
	mkdir -p "$BATS_TEST_TMPDIR/dotfiles"
	printf 'registry=https://registry.npmjs.org/\n' >"$BATS_TEST_TMPDIR/dotfiles/npmrc"
	ln -s "$BATS_TEST_TMPDIR/dotfiles/npmrc" "$HOME/.npmrc"
	PATH="$FAKE_BIN:$PATH" run bash -c 'printf "good-token\n" | "$1"' _ "$REPO/tools/npm-auth-setup.sh"
	[ "$status" -eq 0 ]
	[ -L "$HOME/.npmrc" ]
	grep -qF '_authToken=good-token' "$BATS_TEST_TMPDIR/dotfiles/npmrc"
	grep -qF 'registry=https://registry.npmjs.org/' "$BATS_TEST_TMPDIR/dotfiles/npmrc"
	[ -z "$(find "$HOME" "$BATS_TEST_TMPDIR/dotfiles" -maxdepth 1 -name '.npmrc.*')" ]
}

@test "npm-auth-setup leaves the npmrc unchanged and no temp file when npm rejects the token" {
	npm_auth_fake
	printf 'registry=https://registry.npmjs.org/\n' >"$HOME/.npmrc"
	PATH="$FAKE_BIN:$PATH" run bash -c 'printf "bad-token\n" | "$1"' _ "$REPO/tools/npm-auth-setup.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the token was not accepted, so $HOME/.npmrc is unchanged"* ]]
	[[ "$output" != *"bad-token"* ]]
	[ "$(<"$HOME/.npmrc")" = "registry=https://registry.npmjs.org/" ]
	[ -z "$(find "$HOME" -maxdepth 1 -name '.npmrc.*')" ]
}

@test "npm-auth-setup leaves an npmrc it cannot read unchanged" {
	[ "$(id -u)" -ne 0 ] || skip "root can read any file"
	npm_auth_fake
	printf 'registry=https://registry.npmjs.org/\n' >"$HOME/.npmrc"
	chmod 000 "$HOME/.npmrc"
	PATH="$FAKE_BIN:$PATH" run bash -c 'printf "good-token\n" | "$1"' _ "$REPO/tools/npm-auth-setup.sh"
	chmod 600 "$HOME/.npmrc"
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not read "*".npmrc, so it is unchanged"* ]]
	[[ "$output" != *"good-token"* ]]
	[ "$(<"$HOME/.npmrc")" = "registry=https://registry.npmjs.org/" ]
	[ -z "$(find "$HOME" -maxdepth 1 -name '.npmrc.*')" ]
}

WORKFLOW_FILE=".github/workflows/release.yml"

workflow_step_script() {
	awk -v step="- name: $1" '
		index($0, step) == 7 { in_step = 1; next }
		in_step && /^      - name: / { exit }
		in_step && /^        run: [|]$/ { in_run = 1; next }
		in_run && /^          / { print substr($0, 11); next }
		in_run && /^$/ { print ""; next }
		in_run { exit }
	' "$REPO/$WORKFLOW_FILE"
}

workflow_step_line() {
	grep -n -m 1 -F -- "- name: $1" "$REPO/$WORKFLOW_FILE" | cut -d: -f1
}

sha256_hex() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | awk '{print $1}'
	else
		shasum -a 256 "$1" | awk '{print $1}'
	fi
}

@test "the release workflow validates the tag and publishes from a draft" {
	grep -q 'cancel-in-progress: false' "$REPO/$WORKFLOW_FILE"
	grep -q 'persist-credentials: false' "$REPO/$WORKFLOW_FILE"
	grep -qF "gh release create \"\$TAG\" --draft" "$REPO/$WORKFLOW_FILE"
	grep -qF "gh release edit \"\$TAG\" --draft=false" "$REPO/$WORKFLOW_FILE"
	grep -qF "[[ \"\$TAG\" =~ ^v[0-9]+\.[0-9]+\.[0-9]+\$ ]]" "$REPO/$WORKFLOW_FILE"
	grep -q '>> "dist/sha256.sum"' "$REPO/$WORKFLOW_FILE"
	run grep -n -e '--clobber' "$REPO/$WORKFLOW_FILE"
	[ "$status" -eq 1 ]
}

@test "the release workflow pins every action by commit SHA" {
	run awk '/^[[:space:]]*(- )?uses: / && $0 !~ /@[0-9a-f]{40}( |$)/' "$REPO/$WORKFLOW_FILE"
	[ "$status" -eq 0 ]
	[ -z "$output" ]
}

@test "the release workflow signing step fails without MINISIGN_KEY" {
	local script="$BATS_TEST_TMPDIR/sign.sh"
	workflow_step_script "Sign the checksums" >"$script"
	[ -s "$script" ]
	fake_tool sudo 'echo "sudo $*" >>"$CALL_LOG"'
	fake_tool minisign 'echo "minisign $*" >>"$CALL_LOG"'
	MINISIGN_KEY="" PATH="$FAKE_BIN:$PATH" run bash -e "$script"
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::MINISIGN_KEY is not set"* ]]
	[ ! -e "$CALL_LOG" ]
	grep -qF 'minisign -Vm dist/sha256.sum -p minisign.pub' "$script"
	run grep -n '::warning::' "$script"
	[ "$status" -eq 1 ]
}

release_step_run() {
	local work="$BATS_TEST_TMPDIR/work" script="$BATS_TEST_TMPDIR/release-step.sh" tag="${2:-v1.2.3}"
	mkdir -p "$work/dist" "$BATS_TEST_TMPDIR/runner"
	printf 'x\n' >"$work/dist/sha256.sum"
	if [[ -n "${3:-}" ]]; then
		cp "$3" "$work/CHANGELOG.md"
	else
		printf '# Changelog\n\n## [1.2.3] - 2026-01-01\n\n- Entry.\n\n## [1.2.2] - 2025-12-01\n' >"$work/CHANGELOG.md"
	fi
	workflow_step_script "Create or update the release" >"$script"
	fake_tool gh 'echo "gh $*" >>"$CALL_LOG"
if [ "$1 $2" = "release view" ]; then
	[ "$FAKE_GH_RELEASE" != none ] || exit 1
	case "$*" in
	*isDraft*) if [ "$FAKE_GH_RELEASE" = draft ]; then echo true; else echo false; fi ;;
	esac
fi
exit 0'
	FAKE_GH_RELEASE="$1" TAG="$tag" RUNNER_TEMP="$BATS_TEST_TMPDIR/runner" GITHUB_REPOSITORY=example-org/example PATH="$FAKE_BIN:$PATH" \
		run bash -c 'cd "$1" && bash -e "$2"' _ "$work" "$script"
}

@test "the release workflow refuses to upload to a published release" {
	release_step_run published
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::release v1.2.3 is already published"* ]]
	run grep -E '^gh release (upload|create|delete|edit)' "$CALL_LOG"
	[ "$status" -eq 1 ]
}

@test "the release workflow creates the release only from an existing tag" {
	release_step_run none
	[ "$status" -eq 0 ]
	grep -q '^gh release create v1.2.3 --draft .* --verify-tag$' "$CALL_LOG"
}

@test "the release workflow gives GH_TOKEN only to the step that runs gh" {
	[ "$(grep -c 'GH_TOKEN' "$REPO/$WORKFLOW_FILE")" -eq 1 ]
	[ "$(grep -n -m 1 'GH_TOKEN' "$REPO/$WORKFLOW_FILE" | cut -d: -f1)" -gt "$(workflow_step_line "Create or update the release")" ]
	grep -qx '          GH_TOKEN: ${{ github.token }}' "$REPO/$WORKFLOW_FILE"
	run grep -n '^    env:' "$REPO/$WORKFLOW_FILE"
	[ "$status" -eq 1 ]
	local gh_steps
	gh_steps="$(awk '/^      - name: / { step = $0 } /(^|[^-])gh (release|api|auth) / { print step }' "$REPO/$WORKFLOW_FILE" | sort -u)"
	[ "$gh_steps" = "      - name: Create or update the release" ]
}

@test "the release workflow restores no build cache" {
	run grep -nE 'rust-cache|actions/cache|sccache' "$REPO/$WORKFLOW_FILE"
	[ "$status" -eq 1 ]
}

@test "the release job runs in the protected release environment after the tag check and the builds" {
	awk '/^  [a-z-]+:$/ { job = $1 } job == "release:" && /^    environment: release$/ { found = 1 } END { exit !found }' "$REPO/$WORKFLOW_FILE"
	awk '/^  [a-z-]+:$/ { job = $1 } job == "build:" && /^    needs: verify-tag$/ { found = 1 } END { exit !found }' "$REPO/$WORKFLOW_FILE"
	awk '/^  [a-z-]+:$/ { job = $1 } job == "release:" && /^    needs: \[verify-tag, build\]$/ { found = 1 } END { exit !found }' "$REPO/$WORKFLOW_FILE"
	[ "$(grep -c -- '- name: Confirm the checkout is the checked commit' "$REPO/$WORKFLOW_FILE")" -eq 2 ]
	run grep -c 'environment:' "$REPO/$WORKFLOW_FILE"
	[ "$output" = "1" ]
}

tag_check_repository() {
	TAG_WORK="$BATS_TEST_TMPDIR/tag-work"
	mkdir -p "$TAG_WORK"
	printf 'one\n' >"$TAG_WORK/file"
	commit_all "$TAG_WORK"
	git -C "$TAG_WORK" update-ref refs/remotes/origin/main HEAD
}

tag_git() {
	git -C "$TAG_WORK" -c user.name=t -c user.email=t@example.test -c tag.gpgsign=false -c commit.gpgsign=false "$@"
}

tag_check_run() {
	local script="$BATS_TEST_TMPDIR/tag-check.sh"
	workflow_step_script "Check the tag" >"$script"
	[ -s "$script" ]
	GITHUB_OUTPUT="$BATS_TEST_TMPDIR/github-output"
	: >"$GITHUB_OUTPUT"
	TAG="$1" GITHUB_OUTPUT="$GITHUB_OUTPUT" run bash -c 'cd "$1" && bash -e "$2"' _ "$TAG_WORK" "$script"
}

@test "the tag check runs before every build and passes an annotated tag on main" {
	[ "$(grep -n -m 1 '^  verify-tag:$' "$REPO/$WORKFLOW_FILE" | cut -d: -f1)" -lt "$(grep -n -m 1 '^  build:$' "$REPO/$WORKFLOW_FILE" | cut -d: -f1)" ]
	grep -qx '          fetch-depth: 0' "$REPO/$WORKFLOW_FILE"
	tag_check_repository
	tag_git tag -a v1.2.3 -m "OwnSERP 1.2.3"
	tag_check_run v1.2.3
	[ "$status" -eq 0 ]
	[ "$(<"$GITHUB_OUTPUT")" = "commit=$(git -C "$TAG_WORK" rev-parse HEAD)" ]
}

@test "the tag check refuses a lightweight tag" {
	tag_check_repository
	tag_git tag v1.2.3
	tag_check_run v1.2.3
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::tag v1.2.3 is not an annotated tag"* ]]
	[ ! -s "$GITHUB_OUTPUT" ]
}

@test "the tag check refuses a missing tag even when a branch has its name" {
	tag_check_repository
	tag_git branch v1.2.3
	tag_check_run v1.2.3
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::tag v1.2.3 does not exist"* ]]
	tag_check_run main
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::tag main is not vX.Y.Z"* ]]
}

@test "the tag check refuses a tag whose commit is not on main" {
	tag_check_repository
	tag_git checkout -q -b side
	printf 'two\n' >"$TAG_WORK/file"
	tag_git commit -q -am two
	tag_git tag -a v1.2.3 -m "OwnSERP 1.2.3"
	tag_check_run v1.2.3
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::tag v1.2.3 points at $(git -C "$TAG_WORK" rev-parse HEAD), which is not on main"* ]]
	[ ! -s "$GITHUB_OUTPUT" ]
}

@test "the tag check refuses a checkout that is not the tagged commit" {
	tag_check_repository
	tag_git tag -a v1.2.3 -m "OwnSERP 1.2.3"
	printf 'two\n' >"$TAG_WORK/file"
	tag_git commit -q -am two
	git -C "$TAG_WORK" update-ref refs/remotes/origin/main HEAD
	tag_check_run v1.2.3
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::the checkout is not the commit tag v1.2.3 points at"* ]]
}

@test "the build and release jobs refuse a checkout that differs from the checked commit" {
	local script="$BATS_TEST_TMPDIR/confirm.sh" head
	workflow_step_script "Confirm the checkout is the checked commit" >"$script"
	[ -s "$script" ]
	tag_check_repository
	head="$(git -C "$TAG_WORK" rev-parse HEAD)"
	COMMIT="$head" run bash -c 'cd "$1" && bash -e "$2"' _ "$TAG_WORK" "$script"
	[ "$status" -eq 0 ]
	local commit
	for commit in 0000000000000000000000000000000000000000 ""; do
		COMMIT="$commit" run bash -c 'cd "$1" && bash -e "$2"' _ "$TAG_WORK" "$script"
		[ "$status" -eq 1 ]
		[[ "$output" == *"::error::the checkout is not the commit the tag check approved"* ]]
	done
}

@test "the release workflow replaces a leftover draft, then uploads and publishes" {
	release_step_run draft
	[ "$status" -eq 0 ]
	[ "$(grep -n -m 1 '^gh release delete v1.2.3 --yes' "$CALL_LOG" | cut -d: -f1)" -lt "$(grep -n -m 1 '^gh release create v1.2.3 --draft' "$CALL_LOG" | cut -d: -f1)" ]
	[ "$(grep -n -m 1 '^gh release create' "$CALL_LOG" | cut -d: -f1)" -lt "$(grep -n -m 1 '^gh release upload v1.2.3 dist/sha256.sum' "$CALL_LOG" | cut -d: -f1)" ]
	[ "$(grep -n -m 1 '^gh release upload' "$CALL_LOG" | cut -d: -f1)" -lt "$(grep -n -m 1 '^gh release edit v1.2.3 --draft=false' "$CALL_LOG" | cut -d: -f1)" ]
}

@test "the release workflow creates a new draft when no release exists" {
	release_step_run none
	[ "$status" -eq 0 ]
	grep -q '^gh release create v1.2.3 --draft' "$CALL_LOG"
	grep -q '^gh release upload v1.2.3 dist/sha256.sum' "$CALL_LOG"
	grep -q '^gh release edit v1.2.3 --draft=false' "$CALL_LOG"
	run grep -q '^gh release delete' "$CALL_LOG"
	[ "$status" -eq 1 ]
}

notes_changelog() {
	NOTES_CHANGELOG="$BATS_TEST_TMPDIR/CHANGELOG.md"
	cat >"$NOTES_CHANGELOG" <<'CHANGES'
# Changelog

## [Unreleased]

## [1.3.0] - 2026-02-01

### Fixed

- Newest entry.

## [1.2.4] - 2026-01-15

## [1.2.3] - 2026-01-01

- Middle entry.

## [1.1.0] - 2025-11-01

- Oldest first line.
- Oldest last line.

[Unreleased]: https://github.com/example-org/example/compare/v1.3.0...HEAD
[1.3.0]: https://github.com/example-org/example/compare/v1.2.4...v1.3.0
CHANGES
}

@test "the release notes hold the newest section and stop at the next heading" {
	notes_changelog
	release_step_run none v1.3.0 "$NOTES_CHANGELOG"
	[ "$status" -eq 0 ]
	local notes="$BATS_TEST_TMPDIR/runner/notes.md"
	grep -qx '### Fixed' "$notes"
	grep -qx -- '- Newest entry.' "$notes"
	run grep -c -e '## \[' -e 'Middle entry' "$notes"
	[ "$output" = "0" ]
	grep -q "^gh release create v1.3.0 --draft --title OwnSERP 1.3.0 --notes-file $BATS_TEST_TMPDIR/runner/notes.md" "$CALL_LOG"
}

@test "the release notes keep the last line of the oldest section and leave out the link footer" {
	notes_changelog
	release_step_run none v1.1.0 "$NOTES_CHANGELOG"
	[ "$status" -eq 0 ]
	local notes="$BATS_TEST_TMPDIR/runner/notes.md"
	grep -qx -- '- Oldest first line.' "$notes"
	grep -qx -- '- Oldest last line.' "$notes"
	run grep -c -e '^\[' "$notes"
	[ "$output" = "0" ]
}

@test "the release step fails on a missing or empty changelog section and creates no release" {
	notes_changelog
	local version
	for version in 9.9.9 1.2.4; do
		rm -f "$CALL_LOG"
		release_step_run none "v$version" "$NOTES_CHANGELOG"
		[ "$status" -eq 1 ]
		[[ "$output" == *"::error::CHANGELOG.md has no entries under ## [$version]"* ]]
		run grep -q '^gh release' "$CALL_LOG"
		[ "$status" -ne 0 ]
	done
}

@test "the release workflow builds the MCPB bundle from the Linux archive and lists it before signing" {
	[ "$(workflow_step_line "Check and list the SBOM")" -lt "$(workflow_step_line "Build the MCPB bundle")" ]
	[ "$(workflow_step_line "Build the MCPB bundle")" -lt "$(workflow_step_line "Sign the checksums")" ]
	local work="$BATS_TEST_TMPDIR/mcpb-work" script="$BATS_TEST_TMPDIR/mcpb-step.sh" stage="$BATS_TEST_TMPDIR/archive" expected
	workflow_step_script "Build the MCPB bundle" >"$script"
	[ -s "$script" ]
	mkdir -p "$work/dist" "$work/mcpb" "$stage/ownserp-x86_64-unknown-linux-gnu" "$BATS_TEST_TMPDIR/runner"
	printf '{"name": "ownserp"}\n' >"$work/mcpb/manifest.json"
	printf '#!/bin/sh\necho "built binary ran" >>"$CALL_LOG"\n' >"$stage/ownserp-x86_64-unknown-linux-gnu/ownserp"
	chmod 644 "$stage/ownserp-x86_64-unknown-linux-gnu/ownserp"
	tar -czf "$work/dist/ownserp-x86_64-unknown-linux-gnu.tar.gz" -C "$stage" ownserp-x86_64-unknown-linux-gnu
	printf '0000  ownserp-installer.sh\n' >"$work/dist/sha256.sum"
	fake_tool zip 'echo "zip $*" >>"$CALL_LOG"
[ -x server/ownserp ] && echo "staged an executable server/ownserp" >>"$CALL_LOG"
cmp -s manifest.json "$GITHUB_WORKSPACE/mcpb/manifest.json" && echo "staged the manifest" >>"$CALL_LOG"
printf bundle >"$2"'
	if ! command -v sha256sum >/dev/null 2>&1; then
		fake_tool sha256sum 'exec shasum -a 256 "$@"'
	fi
	TAG=v1.2.3 RUNNER_TEMP="$BATS_TEST_TMPDIR/runner" GITHUB_WORKSPACE="$work" PATH="$FAKE_BIN:$PATH" run bash -c 'cd "$1" && bash -e "$2"' _ "$work" "$script"
	[ "$status" -eq 0 ]
	[ -f "$work/dist/ownserp-1.2.3.mcpb" ]
	grep -qx "zip -qXr $work/dist/ownserp-1.2.3.mcpb manifest.json server" "$CALL_LOG"
	grep -qx 'staged an executable server/ownserp' "$CALL_LOG"
	grep -qx 'staged the manifest' "$CALL_LOG"
	run grep -q '^built binary ran$' "$CALL_LOG"
	[ "$status" -eq 1 ]
	expected="$(sha256_hex "$work/dist/ownserp-1.2.3.mcpb")  ownserp-1.2.3.mcpb"
	[ "$(<"$work/dist/ownserp-1.2.3.mcpb.sha256")" = "$expected" ]
	[ "$(tail -n 1 "$work/dist/sha256.sum")" = "$expected" ]
	[ "$(head -n 1 "$work/dist/sha256.sum")" = "0000  ownserp-installer.sh" ]
}

sign_step_run() {
	SIGN_WORK="$BATS_TEST_TMPDIR/sign-work"
	local script="$BATS_TEST_TMPDIR/sign-step.sh"
	mkdir -p "$SIGN_WORK/dist"
	printf '0000  ownserp-installer.sh\n' >"$SIGN_WORK/dist/sha256.sum"
	printf 'untrusted comment: minisign public key\nRWQkey\n' >"$SIGN_WORK/minisign.pub"
	workflow_step_script "Sign the checksums" >"$script"
	fake_tool sudo 'echo "sudo $*" >>"$CALL_LOG"'
	fake_tool minisign 'echo "minisign $*" >>"$CALL_LOG"
case "$1" in
-Sm) echo signature >"$2.minisig" ;;
-Vm) [ -z "${FAKE_MINISIGN_VERIFY_FAILS:-}" ] || exit 1 ;;
esac'
	MINISIGN_KEY="secret-key-value" PATH="$FAKE_BIN:$PATH" run bash -c 'cd "$1" && bash -e "$2"' _ "$SIGN_WORK" "$script"
}

@test "the release workflow signs the checksums, verifies them, and ships the public key" {
	sign_step_run
	[ "$status" -eq 0 ]
	[[ "$output" != *"secret-key-value"* ]]
	[ "$(<"$HOME/.minisign/minisign.key")" = "secret-key-value" ]
	[[ "$(ls -l "$HOME/.minisign/minisign.key")" == "-rw-------"* ]]
	[ -f "$SIGN_WORK/dist/sha256.sum.minisig" ]
	cmp "$SIGN_WORK/minisign.pub" "$SIGN_WORK/dist/minisign.pub"
	[ "$(grep -n -m 1 '^minisign -Sm dist/sha256.sum' "$CALL_LOG" | cut -d: -f1)" -lt "$(grep -n -m 1 '^minisign -Vm dist/sha256.sum -p minisign.pub' "$CALL_LOG" | cut -d: -f1)" ]
}

@test "the release workflow writes the signing key under umask 077, so it is never readable by others" {
	fake_tool chmod 'echo "chmod $*" >>"$CALL_LOG"'
	umask 022
	sign_step_run
	[ "$status" -eq 0 ]
	grep -q '^chmod 600 ' "$CALL_LOG"
	[[ "$(ls -l "$HOME/.minisign/minisign.key")" == "-rw-------"* ]]
	[[ "$(ls -ld "$HOME/.minisign")" == "drwx------"* ]]
}

@test "the release workflow signing step exits 1 and ships no public key when the signature does not verify" {
	FAKE_MINISIGN_VERIFY_FAILS=1 sign_step_run
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::the signature does not verify against minisign.pub"* ]]
	[ ! -e "$SIGN_WORK/dist/minisign.pub" ]
}

release_job() {
	awk '/^  [a-z-]+:$/ { job = $1 } job == "release:"' "$REPO/$WORKFLOW_FILE"
}

@test "the Linux x86_64 build leg writes the SBOM into the folder it uploads" {
	grep -qxF "        if: matrix.target == 'x86_64-unknown-linux-gnu'" "$REPO/$WORKFLOW_FILE"
	[ "$(workflow_step_line "Build the target")" -lt "$(workflow_step_line "Build the SBOM")" ]
	[ "$(workflow_step_line "Build the SBOM")" -lt "$(workflow_step_line "Upload the target artifacts")" ]
	[ "$(workflow_step_line "Upload the target artifacts")" -lt "$(grep -n -m 1 '^  release:$' "$REPO/$WORKFLOW_FILE" | cut -d: -f1)" ]
	local work="$BATS_TEST_TMPDIR/sbom-work" script="$BATS_TEST_TMPDIR/sbom-step.sh" stage="$BATS_TEST_TMPDIR/archive" epoch
	workflow_step_script "Build the SBOM" >"$script"
	[ -s "$script" ]
	mkdir -p "$work/target/distrib" "$stage/ownserp-x86_64-unknown-linux-gnu" "$BATS_TEST_TMPDIR/runner"
	printf '# lock\n' >"$work/Cargo.lock"
	GIT_COMMITTER_DATE="2026-01-02T03:04:05Z" commit_all "$work"
	epoch="$(git -C "$work" log -1 --format=%ct)"
	cat >"$stage/ownserp-x86_64-unknown-linux-gnu/ownserp" <<'BINARY'
#!/bin/sh
echo "ownserp $* epoch=$SOURCE_DATE_EPOCH" >>"$CALL_LOG"
out=""
while [ $# -gt 0 ]; do
	[ "$1" = "--output" ] && out="$2"
	shift
done
printf '{"bomFormat":"CycloneDX","components":[{"name":"a"}]}\n' >"$out"
BINARY
	chmod +x "$stage/ownserp-x86_64-unknown-linux-gnu/ownserp"
	tar -czf "$work/target/distrib/ownserp-x86_64-unknown-linux-gnu.tar.gz" -C "$stage" ownserp-x86_64-unknown-linux-gnu
	TAG=v1.2.3 RUNNER_TEMP="$BATS_TEST_TMPDIR/runner" run bash -c 'cd "$1" && bash -eo pipefail "$2"' _ "$work" "$script"
	[ "$status" -eq 0 ]
	grep -qx "ownserp sbom --lockfile Cargo.lock --output target/distrib/ownserp-1.2.3.cdx.json epoch=$epoch" "$CALL_LOG"
	[ -s "$work/target/distrib/ownserp-1.2.3.cdx.json" ]
}

@test "the installers step copies the downloaded SBOM into dist" {
	local work="$BATS_TEST_TMPDIR/installers-work" script="$BATS_TEST_TMPDIR/installers-step.sh"
	workflow_step_script "Build the installers" >"$script"
	[ -s "$script" ]
	mkdir -p "$work/target/distrib"
	printf 'sbom\n' >"$work/target/distrib/ownserp-1.2.3.cdx.json"
	fake_tool dist 'echo "dist $*" >>"$CALL_LOG"'
	TAG=v1.2.3 PATH="$FAKE_BIN:$PATH" run bash -c 'cd "$1" && bash -e "$2"' _ "$work" "$script"
	[ "$status" -eq 0 ]
	[ "$(<"$work/dist/ownserp-1.2.3.cdx.json")" = "sbom" ]
}

sbom_check_run() {
	SBOM_WORK="$BATS_TEST_TMPDIR/sbom-check-work"
	local script="$BATS_TEST_TMPDIR/sbom-check-step.sh"
	mkdir -p "$SBOM_WORK/dist"
	printf '%s\n' "$1" >"$SBOM_WORK/dist/ownserp-1.2.3.cdx.json"
	printf '0000  ownserp-installer.sh\n' >"$SBOM_WORK/dist/sha256.sum"
	workflow_step_script "Check and list the SBOM" >"$script"
	[ -s "$script" ]
	if ! command -v sha256sum >/dev/null 2>&1; then
		fake_tool sha256sum 'exec shasum -a 256 "$@"'
	fi
	TAG=v1.2.3 PATH="$FAKE_BIN:$PATH" run bash -c 'cd "$1" && bash -e "$2"' _ "$SBOM_WORK" "$script"
}

@test "the release job checks the SBOM and lists it before signing" {
	command -v jq >/dev/null || skip "jq is not installed"
	[ "$(workflow_step_line "Build the installers")" -lt "$(workflow_step_line "Check and list the SBOM")" ]
	[ "$(workflow_step_line "Check and list the SBOM")" -lt "$(workflow_step_line "Sign the checksums")" ]
	[ "$(workflow_step_line "Sign the checksums")" -lt "$(workflow_step_line "Create or update the release")" ]
	sbom_check_run '{"bomFormat":"CycloneDX","components":[{"name":"a"}]}'
	[ "$status" -eq 0 ]
	[ "$(tail -n 1 "$SBOM_WORK/dist/sha256.sum")" = "$(sha256_hex "$SBOM_WORK/dist/ownserp-1.2.3.cdx.json")  ownserp-1.2.3.cdx.json" ]
	[ "$(head -n 1 "$SBOM_WORK/dist/sha256.sum")" = "0000  ownserp-installer.sh" ]
}

@test "the release job refuses an SBOM with no components and lists nothing" {
	command -v jq >/dev/null || skip "jq is not installed"
	sbom_check_run '{"bomFormat":"CycloneDX","components":[]}'
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::dist/ownserp-1.2.3.cdx.json is not a CycloneDX document with components"* ]]
	[ "$(<"$SBOM_WORK/dist/sha256.sum")" = "0000  ownserp-installer.sh" ]
}

@test "the release job runs no built binary" {
	local mentions
	mentions="$(release_job | grep -E '/ownserp"?([[:space:]]|$)')"
	[ "$mentions" = '          install -m 0755 "$TMP/ownserp-x86_64-unknown-linux-gnu/ownserp" "$TMP/server/ownserp"' ]
}

installer_list_run() {
	local script="$BATS_TEST_TMPDIR/installer-list-step.sh"
	workflow_step_script "List the installers in the checksums" >"$script"
	[ -s "$script" ]
	run bash -c 'cd "$1" && bash -e "$2"' _ "$INSTALLER_WORK" "$script"
}

installer_fixture() {
	INSTALLER_WORK="$BATS_TEST_TMPDIR/installer-work"
	INSTALLERS=(ownserp-installer.sh ownserp-installer.ps1 ownserp.rb ownserp-npm-package.tar.gz)
	mkdir -p "$INSTALLER_WORK/tools" "$INSTALLER_WORK/dist"
	cp "$REPO/tools/lib.sh" "$INSTALLER_WORK/tools/"
	local name
	for name in "${INSTALLERS[@]}"; do
		printf '%s\n' "$name" >"$INSTALLER_WORK/dist/$name"
	done
	printf '0000 *ownserp-x86_64-unknown-linux-gnu.tar.gz\n' >"$INSTALLER_WORK/dist/sha256.sum"
}

@test "the release workflow lists every installer in sha256.sum once, before it signs" {
	[ "$(workflow_step_line "Build the installers")" -lt "$(workflow_step_line "List the installers in the checksums")" ]
	[ "$(workflow_step_line "List the installers in the checksums")" -lt "$(workflow_step_line "Sign the checksums")" ]
	installer_fixture
	installer_list_run
	[ "$status" -eq 0 ]
	local name
	for name in "${INSTALLERS[@]}"; do
		grep -qxF "$(sha256_hex "$INSTALLER_WORK/dist/$name")  $name" "$INSTALLER_WORK/dist/sha256.sum"
	done
	[ "$(grep -c . "$INSTALLER_WORK/dist/sha256.sum")" -eq 5 ]
	installer_list_run
	[ "$status" -eq 0 ]
	[ "$(grep -c . "$INSTALLER_WORK/dist/sha256.sum")" -eq 5 ]
}

@test "the installer list adds no second line for an installer dist already lists" {
	installer_fixture
	printf '1111 *ownserp-installer.sh\n2222  ownserp.rb\n' >>"$INSTALLER_WORK/dist/sha256.sum"
	installer_list_run
	[ "$status" -eq 0 ]
	[ "$(grep -c 'ownserp-installer.sh$' "$INSTALLER_WORK/dist/sha256.sum")" -eq 1 ]
	[ "$(grep -c 'ownserp.rb$' "$INSTALLER_WORK/dist/sha256.sum")" -eq 1 ]
	[ "$(grep -c . "$INSTALLER_WORK/dist/sha256.sum")" -eq 5 ]
}

@test "the installer list fails when dist left an installer out" {
	installer_fixture
	rm "$INSTALLER_WORK/dist/ownserp-installer.ps1"
	installer_list_run
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing dist/ownserp-installer.ps1; dist did not produce every installer"* ]]
}

@test "every cargo-dist pin names 0.34.0" {
	[ "$(grep -c 'tool: cargo-dist@' "$REPO/$WORKFLOW_FILE")" -eq 2 ]
	grep -qx 'cargo-dist-version = "0.34.0"' "$REPO/Cargo.toml"
	grep -qF 'cargo install --locked cargo-dist --version 0.34.0' "$REPO/tools/release.sh"
	grep -qF 'cargo install --locked cargo-dist --version 0.34.0' "$REPO/RELEASING.md"
	run bash -c 'grep -ohE "cargo-dist(@| --version |-version = \"| )[0-9]+\.[0-9]+\.[0-9]+" "$@" | grep -oE "[0-9]+\.[0-9]+\.[0-9]+$" | sort -u' _ \
		"$REPO/$WORKFLOW_FILE" "$REPO/Cargo.toml" "$REPO/tools/release.sh" "$REPO/RELEASING.md" "$REPO/README.md"
	[ "$status" -eq 0 ]
	[ "$output" = "0.34.0" ]
}

@test "dist builds every binary with cargo-auditable, locally and in the workflow" {
	awk '/^\[/ { in_dist = ($0 == "[workspace.metadata.dist]") } in_dist' "$REPO/Cargo.toml" | grep -qx 'cargo-auditable = true'
	[ "$(workflow_step_line "Install dist")" -lt "$(workflow_step_line "Install cargo-auditable")" ]
	[ "$(workflow_step_line "Install cargo-auditable")" -lt "$(workflow_step_line "Build the target")" ]
	grep -qE '^          tool: cargo-auditable@[0-9]+\.[0-9]+\.[0-9]+$' "$REPO/$WORKFLOW_FILE"
	grep -qF 'require_tool cargo-auditable' "$REPO/tools/release.sh"
}

@test "the dist config does not promise a homebrew publish job" {
	run grep -q '^publish-jobs' "$REPO/Cargo.toml"
	[ "$status" -ne 0 ]
	run grep -q '^tap =' "$REPO/Cargo.toml"
	[ "$status" -ne 0 ]
}

@test "the release workflow stops a doomed matrix early, bounds its jobs, and drops build artifacts after a week" {
	grep -qx '      fail-fast: true' "$REPO/$WORKFLOW_FILE"
	grep -qx '          retention-days: 7' "$REPO/$WORKFLOW_FILE"
	[ "$(grep -o 'timeout-minutes: [0-9]*' "$REPO/$WORKFLOW_FILE" | awk '{print $2}' | tr '\n' ' ')" = "5 15 10 " ]
}
