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

publish_repository() {
	local name="${1:-@devops-infinity/ownserp}" repository="${2:-https://github.com/devops-infinity/ownserp}" stage="$BATS_TEST_TMPDIR/npm-stage"
	PUBLISH_ROOT="$BATS_TEST_TMPDIR/publishrepo"
	mkdir -p "$PUBLISH_ROOT/scripts/tasks" "$PUBLISH_ROOT/dist" "$stage/package"
	cp "$REPO"/scripts/tasks/{lib,npm-package,npm-preview,publish-npm}.sh "$PUBLISH_ROOT/scripts/tasks/"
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
	run env PATH="$MINIMAL_BIN" "$BASH" "$REPO/scripts/tasks/publish-npm.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"not byte-identical"* ]]
	[[ "$output" == *"Needs Node.js 22 or newer"* ]]
	run env PATH="$MINIMAL_BIN" "$BASH" "$REPO/scripts/tasks/publish-npm.sh" --nonsense
	[ "$status" -eq 2 ]
	run env PATH="$MINIMAL_BIN" DEVKIT_APPROVED=1 "$BASH" "$REPO/scripts/tasks/publish-npm.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"npm is not installed; install Node.js 22 or newer"* ]]
}

@test "publish-npm publishes nothing outside an approved plan, and --yes is not one" {
	publish_repository
	publishing_npm
	unset DEVKIT_APPROVED
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"it runs only from an approved plan: scripts/publish.sh npm --dry-run prints the plan"* ]]
	DEVKIT_YES=1 PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
	[ "$status" -eq 1 ]
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh" --yes
	[ "$status" -eq 2 ]
	[ ! -e "$CALL_LOG" ]
}

@test "publish-npm dry run packs the signed archive with mcpName and no scripts, and leaves no temp file" {
	publish_repository
	mkdir -p "$PUBLISH_ROOT/target/distrib/ownserp-npm-package"
	printf '{"name": "@devops-infinity/ownserp", "version": "9.9.9"}\n' >"$PUBLISH_ROOT/target/distrib/ownserp-npm-package/package.json"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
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

@test "publish-npm refuses an archive missing from dist and names the way to get it" {
	publish_repository
	rm "$PUBLISH_ROOT/dist/ownserp-npm-package.tar.gz"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing dist/ownserp-npm-package.tar.gz"* ]]
	[[ "$output" == *"at the tag of a published release it takes the signed files from GitHub"* ]]
	[[ "$output" == *"run scripts/rehearse.sh first"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "publish-npm refuses checksums whose signature does not verify" {
	publish_repository
	FAKE_MINISIGN_VERIFY_FAILS=1 PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/sha256.sum does not verify against minisign.pub"* ]]
	run grep -q '^npm ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	rm "$PUBLISH_ROOT/dist/sha256.sum.minisig"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing dist/sha256.sum or dist/sha256.sum.minisig"* ]]
}

@test "publish-npm refuses an archive that does not match the signed checksum list" {
	publish_repository
	printf 'tampered' >>"$PUBLISH_ROOT/dist/ownserp-npm-package.tar.gz"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/ownserp-npm-package.tar.gz does not match its line in the signed dist/sha256.sum"* ]]
	run grep -q '^npm ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	[ -z "$(find "$TMPDIR" -mindepth 1)" ]
	printf '0000  ownserp-installer.sh\n' >"$PUBLISH_ROOT/dist/sha256.sum"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/sha256.sum does not list ownserp-npm-package.tar.gz"* ]]
}

publishing_npm() {
	export DEVKIT_APPROVED=1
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
	TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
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
	FAKE_NPM_EOTP=1 TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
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
	FAKE_NPM_PUBLISHED_INTEGRITY=sha512-local TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
	[ "$status" -eq 0 ]
	[ "$(<"$PUBLISH_ROOT/dist/ownserp-npm.sha256")" = "$EXPECTED_SHA_LINE" ]
	[[ "$output" == *"already published from this tarball"* ]]
	[[ "$output" == *"gh release upload v1.2.3 dist/ownserp-npm.sha256"* ]]
	run grep -q '^npm publish ' "$CALL_LOG"
	[ "$status" -ne 0 ]
	rm "$PUBLISH_ROOT/dist/ownserp-npm.sha256"
	FAKE_NPM_PUBLISHED_INTEGRITY=sha512-other TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"already on the registry from a different tarball"* ]]
	[ ! -e "$PUBLISH_ROOT/dist/ownserp-npm.sha256" ]
}

@test "publish-npm sends npm's own output to stderr and keeps stdout for the hash line" {
	publish_repository
	publishing_npm
	TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run --separate-stderr "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
	[ "$status" -eq 0 ]
	[ "$output" = "$EXPECTED_SHA_LINE" ]
}

@test "publish-npm accepts downloaded release files with no COMMIT when HEAD is the release tag" {
	publish_repository
	rm "$PUBLISH_ROOT/dist/COMMIT"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing dist/COMMIT, and HEAD is not the tag v1.2.3"* ]]
	git -C "$PUBLISH_ROOT" tag v1.2.3
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 0 ]
}

@test "publish-npm keeps the dist hash and the packed tarball when the registry never reports the version" {
	publish_repository
	publishing_npm
	FAKE_NPM_UNLISTED=1 PUBLISH_POLL_ATTEMPTS=3 PUBLISH_POLL_DELAY=0 TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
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
		PUBLISH_POLL_ATTEMPTS=2 PUBLISH_POLL_DELAY=0 TMPDIR="$PUBLISH_TMP" PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the last npm view error: npm error code E401 https://[redacted]@registry.example.test _authToken=[redacted] Bearer [redacted]"* ]]
	[[ "$output" != *"url-pass"* ]]
	[[ "$output" != *"npm_aaaaaaaaaa"* ]]
	[[ "$output" != *"header-value"* ]]
	[ -z "$(find "$PUBLISH_TMP" -name 'ownserp-npm-view.*')" ]
}

@test "publish-npm refuses a poll setting that is not a whole number" {
	publish_repository
	PUBLISH_POLL_ATTEMPTS=0 PATH="$FAKE_BIN:$PATH" run --separate-stderr "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"PUBLISH_POLL_ATTEMPTS must be a whole number of 1 or more, got: 0"* ]]
	PUBLISH_POLL_DELAY=soon PATH="$FAKE_BIN:$PATH" run --separate-stderr "$PUBLISH_ROOT/scripts/tasks/publish-npm.sh"
	[ "$status" -eq 2 ]
	[[ "$stderr" == *"PUBLISH_POLL_DELAY must be a whole number of seconds, got: soon"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "publish-npm takes the package and registry names from the workspace repository" {
	publish_repository "@example-org/example" "https://github.com/example-org/example"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 0 ]
	[ "$(jq -r .mcpName "$BATS_TEST_TMPDIR/packed-package.json")" = "io.github.example-org/example" ]
}

@test "publish-npm refuses a package whose name does not match the repository" {
	publish_repository "@other-org/other"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the generated package is @other-org/other"* ]]
}

@test "publish-npm refuses a dist packaged from another commit or with no COMMIT file" {
	publish_repository
	printf '0000000000000000000000000000000000000000\n' >"$PUBLISH_ROOT/dist/COMMIT"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/ was packaged from 0000000000000000000000000000000000000000"* ]]
	rm "$PUBLISH_ROOT/dist/COMMIT"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing"*"dist/COMMIT"* ]]
	[ ! -e "$CALL_LOG" ]
}

@test "publish-npm refuses a dirty tree and an unauthenticated npm" {
	publish_repository
	printf 'x\n' >"$PUBLISH_ROOT/untracked.txt"
	PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the working tree is not clean"* ]]
	rm "$PUBLISH_ROOT/untracked.txt"
	FAKE_NPM_NO_AUTH=1 PATH="$FAKE_BIN:$PATH" run "$PUBLISH_ROOT/scripts/tasks/npm-preview.sh"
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
	run env PATH="$MINIMAL_BIN" "$BASH" "$REPO/scripts/tasks/npm-auth-setup.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Bypass two-factor authentication"* ]]
	run env PATH="$MINIMAL_BIN" "$BASH" "$REPO/scripts/tasks/npm-auth-setup.sh" --nonsense
	[ "$status" -eq 2 ]
}

@test "npm-auth-setup keeps the other lines, sets owner-only permissions, and never prints the token" {
	npm_auth_fake
	printf 'registry=https://registry.npmjs.org/\n//registry.npmjs.org/:_authToken=old\n' >"$HOME/.npmrc"
	PATH="$FAKE_BIN:$PATH" run bash -c 'printf "good-token\n" | "$1"' _ "$REPO/scripts/tasks/npm-auth-setup.sh"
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
	PATH="$FAKE_BIN:$PATH" run bash -c 'printf "good-token\n" | "$1"' _ "$REPO/scripts/tasks/npm-auth-setup.sh"
	[ "$status" -eq 0 ]
	[ -L "$HOME/.npmrc" ]
	grep -qF '_authToken=good-token' "$BATS_TEST_TMPDIR/dotfiles/npmrc"
	grep -qF 'registry=https://registry.npmjs.org/' "$BATS_TEST_TMPDIR/dotfiles/npmrc"
	[ -z "$(find "$HOME" "$BATS_TEST_TMPDIR/dotfiles" -maxdepth 1 -name '.npmrc.*')" ]
}

@test "npm-auth-setup leaves the npmrc unchanged and no temp file when npm rejects the token" {
	npm_auth_fake
	printf 'registry=https://registry.npmjs.org/\n' >"$HOME/.npmrc"
	PATH="$FAKE_BIN:$PATH" run bash -c 'printf "bad-token\n" | "$1"' _ "$REPO/scripts/tasks/npm-auth-setup.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the token was not accepted, so $HOME/.npmrc is unchanged"* ]]
	[[ "$output" != *"bad-token"* ]]
	[ "$(<"$HOME/.npmrc")" = "registry=https://registry.npmjs.org/" ]
	[ -z "$(find "$HOME" -maxdepth 1 -name '.npmrc.*')" ]
}

@test "npm-auth-setup stops before asking for the token when the npmrc folder is missing" {
	npm_auth_fake
	local folder="$BATS_TEST_TMPDIR/missing"
	NPM_CONFIG_USERCONFIG="$folder/npmrc" PATH="$FAKE_BIN:$PATH" run bash -c 'printf "good-token\n" | "$1"' _ "$REPO/scripts/tasks/npm-auth-setup.sh"
	[ "$status" -eq 1 ]
	[[ "$output" == *"create $folder, or point NPM_CONFIG_USERCONFIG at a file in an existing folder"* ]]
	[[ "$output" != *"paste the granular token"* ]]
	[[ "$output" != *"mktemp"* ]]
	[ ! -e "$folder" ]
}

@test "npm-auth-setup leaves an npmrc it cannot read unchanged" {
	[ "$(id -u)" -ne 0 ] || skip "root can read any file"
	npm_auth_fake
	printf 'registry=https://registry.npmjs.org/\n' >"$HOME/.npmrc"
	chmod 000 "$HOME/.npmrc"
	PATH="$FAKE_BIN:$PATH" run bash -c 'printf "good-token\n" | "$1"' _ "$REPO/scripts/tasks/npm-auth-setup.sh"
	chmod 600 "$HOME/.npmrc"
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not read "*".npmrc, so it is unchanged"* ]]
	[[ "$output" != *"good-token"* ]]
	[ "$(<"$HOME/.npmrc")" = "registry=https://registry.npmjs.org/" ]
	[ -z "$(find "$HOME" -maxdepth 1 -name '.npmrc.*')" ]
}
