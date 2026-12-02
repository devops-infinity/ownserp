#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

setup() {
	REPO="$(cd "$BATS_TEST_DIRNAME/../.." && pwd)"
	export HOME="$BATS_TEST_TMPDIR/home"
	mkdir -p "$HOME"
	local variable_name
	while IFS= read -r variable_name; do
		unset "$variable_name"
	done < <(compgen -e | grep '^OWNSERP_' || true)
	FAKE_BIN="$BATS_TEST_TMPDIR/fake"
	MINIMAL_BIN="$BATS_TEST_TMPDIR/minimal"
	mkdir -p "$FAKE_BIN" "$MINIMAL_BIN"
	export CALL_LOG="$BATS_TEST_TMPDIR/calls.log"
}

fake_tool() {
	printf '#!/bin/sh\n%s\n' "$2" >"$FAKE_BIN/$1"
	chmod +x "$FAKE_BIN/$1"
}

minimal_path() {
	local tool
	for tool in cat date dirname; do
		ln -sf "$(command -v "$tool")" "$MINIMAL_BIN/$tool"
	done
}

@test "release help exits zero" {
	run "$REPO/tools/release.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Usage: tools/release.sh"* ]]
}

@test "every script exits 2 with its usage on an unknown option" {
	local script
	for script in release reinstall install-hooks registry-auth npm-auth-setup publish-npm; do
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
	git -C "$HOOK_ROOT" init -q -b main
	git -C "$HOOK_ROOT" add -A
	git -C "$HOOK_ROOT" -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false commit -q -m one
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
	git -C "$HOOK_ROOT" -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false commit -q -am two
	run "$HOOK_ROOT/.githooks/pre-push"
	[ "$status" -eq 0 ]
	[[ "$output" == *"the build cache prune did not finish; the gate still runs"* ]]
	[ "$(<"$HOOK_LOG")" = "verify" ]
}

@test "the git hooks run under the system bash, which may be older than 4.4" {
	[ -x /bin/bash ] || skip "no /bin/bash"
	hook_repository
	run /bin/bash "$HOOK_ROOT/.githooks/pre-push"
	[ "$status" -eq 0 ]
	[ "$(sed -n 2p "$HOOK_LOG")" = "verify" ]
}

publish_repository() {
	local name="${1:-@devops-infinity/ownserp}" repository="${2:-https://github.com/devops-infinity/ownserp}"
	PUBLISH_ROOT="$BATS_TEST_TMPDIR/publishrepo"
	local package_dir="$PUBLISH_ROOT/target/distrib/ownserp-npm-package"
	mkdir -p "$PUBLISH_ROOT/tools" "$package_dir" "$PUBLISH_ROOT/dist"
	cp "$REPO/tools/lib.sh" "$REPO/tools/publish-npm.sh" "$PUBLISH_ROOT/tools/"
	printf '[workspace.package]\nversion = "1.2.3"\nrepository = "%s"\n' "$repository" >"$PUBLISH_ROOT/Cargo.toml"
	printf '{"name": "%s", "version": "1.2.3"}\n' "$name" >"$package_dir/package.json"
	printf '/target\n/dist\n' >"$PUBLISH_ROOT/.gitignore"
	git -C "$PUBLISH_ROOT" init -q -b main
	git -C "$PUBLISH_ROOT" add -A
	git -C "$PUBLISH_ROOT" -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false commit -q -m one
	git -C "$PUBLISH_ROOT" rev-parse HEAD >"$PUBLISH_ROOT/dist/COMMIT"
	fake_tool npm 'echo "npm $*" >>"$CALL_LOG"
[ "$1" != "whoami" ] || [ -z "${FAKE_NPM_NO_AUTH:-}" ] || exit 1'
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

@test "publish-npm dry run adds mcpName from the repository and leaves no temp file" {
	publish_repository
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 0 ]
	local package_dir="$PUBLISH_ROOT/target/distrib/ownserp-npm-package"
	[ "$(jq -r .mcpName "$package_dir/package.json")" = "io.github.devops-infinity/ownserp" ]
	[ -z "$(find "$package_dir" -name 'package.json.*')" ]
	[[ "$(ls -ld "$package_dir/package.json")" == "-rw-r--r--"* ]]
	grep -q '^npm pack --dry-run$' "$CALL_LOG"
	run grep -q '^npm publish' "$CALL_LOG"
	[ "$status" -ne 0 ]
}

@test "publish-npm takes the package and registry names from the workspace repository" {
	publish_repository "@example-org/example" "https://github.com/example-org/example"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/tools/publish-npm.sh" --dry-run
	[ "$status" -eq 0 ]
	[ "$(jq -r .mcpName "$PUBLISH_ROOT/target/distrib/ownserp-npm-package/package.json")" = "io.github.example-org/example" ]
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

@test "the release workflow validates the tag and publishes from a draft" {
	grep -q 'cancel-in-progress: false' "$REPO/.github/workflows/release.yml"
	grep -q 'persist-credentials: false' "$REPO/.github/workflows/release.yml"
	grep -qF "gh release create \"\$TAG\" --draft" "$REPO/.github/workflows/release.yml"
	grep -qF "gh release edit \"\$TAG\" --draft=false" "$REPO/.github/workflows/release.yml"
	grep -qF "[[ \"\$TAG\" =~ ^v[0-9]+\.[0-9]+\.[0-9]+\$ ]]" "$REPO/.github/workflows/release.yml"
	grep -q '::warning::MINISIGN_KEY is not set' "$REPO/.github/workflows/release.yml"
	grep -q '>> "dist/sha256.sum"' "$REPO/.github/workflows/release.yml"
}

@test "the dist config does not promise a homebrew publish job" {
	run grep -q '^publish-jobs' "$REPO/Cargo.toml"
	[ "$status" -ne 0 ]
	run grep -q '^tap =' "$REPO/Cargo.toml"
	[ "$status" -ne 0 ]
}
