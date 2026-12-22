#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

load helpers

setup() {
	common_setup
	MINIMAL_BIN="$BATS_TEST_TMPDIR/minimal"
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
	command -v ssh-keygen >/dev/null || skip "ssh-keygen is not installed"
	ssh-keygen -q -t ed25519 -N "" -C "" -f "$BATS_TEST_TMPDIR/tag-key"
	printf 't@example.test namespaces="git" %s\n' "$(cut -d' ' -f1,2 "$BATS_TEST_TMPDIR/tag-key.pub")" >"$TAG_WORK/allowed_signers"
	commit_all "$TAG_WORK"
	git -C "$TAG_WORK" update-ref refs/remotes/origin/main HEAD
}

signed_tag() {
	tag_git -c gpg.format=ssh -c user.signingkey="$BATS_TEST_TMPDIR/tag-key" tag -s "$1" -m "OwnSERP ${1#v}"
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

@test "the tag check runs before every build and passes a signed tag on main" {
	[ "$(grep -n -m 1 '^  verify-tag:$' "$REPO/$WORKFLOW_FILE" | cut -d: -f1)" -lt "$(grep -n -m 1 '^  build:$' "$REPO/$WORKFLOW_FILE" | cut -d: -f1)" ]
	grep -qx '          fetch-depth: 0' "$REPO/$WORKFLOW_FILE"
	tag_check_repository
	signed_tag v1.2.3
	tag_check_run v1.2.3
	[ "$status" -eq 0 ]
	[ "$(<"$GITHUB_OUTPUT")" = "commit=$(git -C "$TAG_WORK" rev-parse HEAD)" ]
}

@test "the tag check refuses a tag that no key in allowed_signers signed" {
	tag_check_repository
	tag_git tag -a v1.2.3 -m "OwnSERP 1.2.3"
	tag_check_run v1.2.3
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::tag v1.2.3 is not signed by a key in allowed_signers"* ]]
	[ ! -s "$GITHUB_OUTPUT" ]
	ssh-keygen -q -t ed25519 -N "" -C "" -f "$BATS_TEST_TMPDIR/other-key"
	tag_git tag -d v1.2.3 >/dev/null
	tag_git -c gpg.format=ssh -c user.signingkey="$BATS_TEST_TMPDIR/other-key" tag -s v1.2.3 -m "OwnSERP 1.2.3"
	tag_check_run v1.2.3
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::tag v1.2.3 is not signed by a key in allowed_signers"* ]]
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
	mkdir -p "$INSTALLER_WORK/scripts/tasks" "$INSTALLER_WORK/dist"
	cp "$REPO/scripts/tasks/lib.sh" "$INSTALLER_WORK/scripts/tasks/"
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
	grep -qF 'cargo install --locked cargo-dist --version 0.34.0' "$REPO/scripts/tasks/build-artifacts.sh"
	grep -qF 'cargo install --locked cargo-dist --version 0.34.0' "$REPO/RELEASING.md"
	run bash -c 'grep -ohE "cargo-dist(@| --version |-version = \"| )[0-9]+\.[0-9]+\.[0-9]+" "$@" | grep -oE "[0-9]+\.[0-9]+\.[0-9]+$" | sort -u' _ \
		"$REPO/$WORKFLOW_FILE" "$REPO/Cargo.toml" "$REPO/scripts/tasks/build-artifacts.sh" "$REPO/RELEASING.md" "$REPO/README.md"
	[ "$status" -eq 0 ]
	[ "$output" = "0.34.0" ]
}

@test "dist builds every binary with cargo-auditable, locally and in the workflow" {
	awk '/^\[/ { in_dist = ($0 == "[workspace.metadata.dist]") } in_dist' "$REPO/Cargo.toml" | grep -qx 'cargo-auditable = true'
	[ "$(workflow_step_line "Install dist")" -lt "$(workflow_step_line "Install cargo-auditable")" ]
	[ "$(workflow_step_line "Install cargo-auditable")" -lt "$(workflow_step_line "Build the target")" ]
	grep -qE '^          tool: cargo-auditable@[0-9]+\.[0-9]+\.[0-9]+$' "$REPO/$WORKFLOW_FILE"
	grep -qF 'require_tool cargo-auditable' "$REPO/scripts/tasks/build-artifacts.sh"
}

@test "the container is built like the archives, and the release names its commit and date" {
	local step build_line argument
	step="$(sed -n '/^RUN --mount/,/[^\\]$/p' "$REPO/Dockerfile")"
	[[ "$step" == *"cargo auditable build --profile dist --locked"* ]]
	[ "$(grep -oE 'cargo-auditable --version [0-9.]+' "$REPO/Dockerfile" | awk '{print $3}')" = "$(grep -oE 'cargo-auditable@[0-9.]+' "$REPO/$WORKFLOW_FILE" | cut -d@ -f2)" ]
	build_line="$(grep -n '^RUN --mount' "$REPO/Dockerfile" | cut -d: -f1)"
	for argument in OWNSERP_BUILD_COMMIT SOURCE_DATE_EPOCH; do
		[ "$(grep -n "^ARG $argument\$" "$REPO/Dockerfile" | cut -d: -f1)" -lt "$build_line" ]
		grep 'docker buildx build' "$REPO/RELEASING.md" | grep -qF -- "--build-arg $argument="
	done
	grep -qx -F '*.profraw' "$REPO/.dockerignore"
}

@test "the dist config does not promise a homebrew publish job" {
	run grep -q '^publish-jobs' "$REPO/Cargo.toml"
	[ "$status" -ne 0 ]
	run grep -q '^tap =' "$REPO/Cargo.toml"
	[ "$status" -ne 0 ]
}

@test "both macOS targets build on an Intel machine that installs their target and never runs their binary" {
	local matrix
	matrix="$(awk '/^          - target: / { target = $3 } /^            runner: / { print target, $2 }' "$REPO/$WORKFLOW_FILE")"
	[ "$(grep -c apple-darwin <<<"$matrix")" -eq 2 ]
	[ "$(grep apple-darwin <<<"$matrix" | awk '{print $2}' | sort -u)" = macos-15-intel ]
	grep -qF 'targets: ${{ matrix.target }}' "$REPO/$WORKFLOW_FILE"
	[ "$(grep -cF '/ownserp" sbom' "$REPO/$WORKFLOW_FILE")" -eq 1 ]
	grep -A 1 -F -- '- name: Build the SBOM' "$REPO/$WORKFLOW_FILE" | grep -qF "if: matrix.target == 'x86_64-unknown-linux-gnu'"
}

@test "the build checks the signature of the Apple Silicon binary only, and stops when it is not good" {
	grep -A 1 -F -- '- name: Check the signature of the Apple Silicon binary' "$REPO/$WORKFLOW_FILE" | grep -qxF "        if: matrix.target == 'aarch64-apple-darwin'"
	[ "$(grep -c 'codesign' "$REPO/$WORKFLOW_FILE")" -eq 1 ]
	[ "$(workflow_step_line "Build the target")" -lt "$(workflow_step_line "Check the signature of the Apple Silicon binary")" ]
	[ "$(workflow_step_line "Check the signature of the Apple Silicon binary")" -lt "$(workflow_step_line "Upload the target artifacts")" ]
	local work="$BATS_TEST_TMPDIR/signature-work" script="$BATS_TEST_TMPDIR/signature-step.sh" stage="$BATS_TEST_TMPDIR/archive"
	workflow_step_script "Check the signature of the Apple Silicon binary" >"$script"
	[ -s "$script" ]
	mkdir -p "$work/target/distrib" "$stage/ownserp-aarch64-apple-darwin" "$BATS_TEST_TMPDIR/runner"
	printf 'binary\n' >"$stage/ownserp-aarch64-apple-darwin/ownserp"
	tar -czf "$work/target/distrib/ownserp-aarch64-apple-darwin.tar.gz" -C "$stage" ownserp-aarch64-apple-darwin
	fake_tool codesign 'echo "codesign $*" >>"$CALL_LOG"
[ -f "$4" ] && [ -z "${FAKE_SIGNATURE_IS_BAD:-}" ]'
	RUNNER_TEMP="$BATS_TEST_TMPDIR/runner" PATH="$FAKE_BIN:$PATH" run bash -c 'cd "$1" && bash -eo pipefail "$2"' _ "$work" "$script"
	[ "$status" -eq 0 ]
	grep -q '^codesign --verify --strict ' "$CALL_LOG"
	FAKE_SIGNATURE_IS_BAD=1 RUNNER_TEMP="$BATS_TEST_TMPDIR/runner" PATH="$FAKE_BIN:$PATH" run bash -c 'cd "$1" && bash -eo pipefail "$2"' _ "$work" "$script"
	[ "$status" -eq 1 ]
	[[ "$output" == *"::error::the Apple Silicon binary has no good code signature"* ]]
}

@test "the release workflow stops a doomed matrix early, bounds its jobs, and drops build artifacts after a week" {
	grep -qx '      fail-fast: true' "$REPO/$WORKFLOW_FILE"
	grep -qx '          retention-days: 7' "$REPO/$WORKFLOW_FILE"
	[ "$(grep -o 'timeout-minutes: [0-9]*' "$REPO/$WORKFLOW_FILE" | awk '{print $2}' | tr '\n' ' ')" = "5 60 10 " ]
}
