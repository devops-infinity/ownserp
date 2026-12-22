#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

load helpers

setup() {
	common_setup
	MINIMAL_BIN="$BATS_TEST_TMPDIR/minimal"
}

@test "every script that takes no mode shows its help and exits zero" {
	local script
	for script in release-prepare release-tag build-artifacts test-artifacts install-archive npm-preview publish-npm verify smoke; do
		run "$REPO/scripts/tasks/$script.sh" --help
		[ "$status" -eq 0 ]
		[[ "$output" == *"Usage: scripts/"* ]]
	done
}

@test "every script exits 2 with its usage on an unknown option" {
	local script
	for script in release-prepare release-tag build-artifacts test-artifacts install-archive npm-preview publish-npm reinstall install-local install-hooks registry-auth npm-auth-setup; do
		run --separate-stderr "$REPO/scripts/tasks/$script.sh" --nonsense
		[ "$status" -eq 2 ]
		[ -z "$output" ]
		[[ "$stderr" == *"unknown option: --nonsense"* ]]
		[[ "$stderr" == *"Usage: "*"scripts/"* ]]
	done
}

@test "release prepare needs a bump or a version" {
	run "$REPO/scripts/tasks/release-prepare.sh" --dry-run
	[ "$status" -ne 0 ]
	[[ "$output" == *"needs --patch"* ]]
}

@test "the build and the tag refuse a version flag" {
	local script
	for script in build-artifacts release-tag; do
		run "$REPO/scripts/tasks/$script.sh" --version 9.9.9 --dry-run
		[ "$status" -eq 2 ]
	done
}

@test "a step of the dev kit prints its tag first, so the kit sees a warning" {
	DEVKIT_VERB=verify run call_library warn "look here"
	[ "$output" = "[WARNING] look here" ]
	run call_library warn "look here"
	[[ "$output" =~ ^[0-9-]+T[0-9:]+Z\ \[WARNING\]\ look\ here$ ]]
}

@test "reinstall help exits zero" {
	run "$REPO/scripts/tasks/reinstall.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Build OwnSERP"* ]]
}

@test "install-hooks help exits zero" {
	run "$REPO/scripts/tasks/install-hooks.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"--remove"* ]]
}

@test "npm auth setup help exits zero" {
	run "$REPO/scripts/tasks/npm-auth-setup.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Bypass two-factor authentication"* ]]
}

@test "registry auth help exits zero" {
	run "$REPO/scripts/tasks/registry-auth.sh" --help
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
	source "$REPO/scripts/tasks/lib.sh"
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
	source "$REPO/scripts/tasks/lib.sh"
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
	source "$REPO/scripts/tasks/lib.sh"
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
	source "$REPO/scripts/tasks/lib.sh"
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
	source "$REPO/scripts/tasks/lib.sh"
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
	run "$REPO/scripts/tasks/registry-auth.sh"
	[ "$status" -eq 0 ]
	[ "$(cat "$tree/token")" = "token-value" ]
	[ "$(cat "$tree/token.arguments")" = "login github" ]
	[[ "$output" != *"token-value"* ]]
	[[ "$output" == *"store sessions on this machine; clear them with: docker logout ghcr.io and mcp-publisher logout"* ]]
}

@test "install-hooks --remove accepts a key that was never set and fails when git cannot unset it" {
	local tree="$BATS_TEST_TMPDIR/unhook" code
	mkdir -p "$tree/scripts/tasks"
	cp "$REPO/scripts/tasks/lib.sh" "$REPO/scripts/tasks/install-hooks.sh" "$tree/scripts/tasks/"
	fake_tool git 'exit "$FAKE_GIT_STATUS"'
	for code in 0 5; do
		FAKE_GIT_STATUS="$code" PATH="$FAKE_BIN:$PATH" run "$tree/scripts/tasks/install-hooks.sh" --remove
		[ "$status" -eq 0 ]
		[[ "$output" == *"repository hooks removed"* ]]
	done
	FAKE_GIT_STATUS=4 PATH="$FAKE_BIN:$PATH" run "$tree/scripts/tasks/install-hooks.sh" --remove
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not unset core.hooksPath (git config exit 4)"* ]]
	[[ "$output" != *"repository hooks removed"* ]]
}

hook_repository() {
	HOOK_ROOT="$BATS_TEST_TMPDIR/hookrepo"
	export HOOK_LOG="$BATS_TEST_TMPDIR/hooks.log"
	mkdir -p "$HOOK_ROOT/scripts/tasks" "$HOOK_ROOT/.githooks"
	cp "$REPO/scripts/tasks/lib.sh" "$HOOK_ROOT/scripts/tasks/"
	cp "$REPO/.githooks/pre-push" "$HOOK_ROOT/.githooks/"
	printf '#!/bin/sh\necho "verify" >>"$HOOK_LOG"\n' >"$HOOK_ROOT/scripts/verify.sh"
	printf '#!/bin/sh\necho "prune $*" >>"$HOOK_LOG"\n' >"$HOOK_ROOT/scripts/install.sh"
	chmod +x "$HOOK_ROOT/scripts/verify.sh" "$HOOK_ROOT/scripts/install.sh" "$HOOK_ROOT/.githooks/pre-push"
	commit_all "$HOOK_ROOT"
}

@test "the pre-push hook prunes the build cache and then runs the gate on a clean tree" {
	hook_repository
	run "$HOOK_ROOT/.githooks/pre-push"
	[ "$status" -eq 0 ]
	[[ "$output" == *"running the gate on HEAD and the working tree before push"* ]]
	[ "$(sed -n 1p "$HOOK_LOG")" = "prune reinstall -- --prune-only" ]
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
	printf '#!/bin/sh\nexit 1\n' >"$HOOK_ROOT/scripts/install.sh"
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
