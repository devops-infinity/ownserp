#!/usr/bin/env bats

load helpers

setup() {
	common_setup
}

workspace_fixture() {
	local directory="$BATS_TEST_TMPDIR/ws"
	mkdir -p "$directory/crates/ownserp" "$directory/mcpb"
	cat >"$directory/Cargo.toml" <<'TOML'
[workspace.package]
version = "1.2.3"
edition = "2024"
rust-version = "1.89"

[workspace.dependencies]
serde = { version = "9.9.9" }

[package]
rust-version = "0.0.1"
TOML
	printf '[dependencies]\nownserp-core = { path = "../ownserp-core", version = "1.2.3" }\n' >"$directory/crates/ownserp/Cargo.toml"
	printf '[[package]]\nname = "ownserp"\nversion = "1.2.3"\n\n[[package]]\nname = "ownserp-core"\nversion = "1.2.3"\n' >"$directory/Cargo.lock"
	printf 'VERSION=1.2.3\n' >"$directory/README.md"
	printf 'LABEL org.opencontainers.image.version="1.2.3"\n' >"$directory/Dockerfile"
	printf -- '- 1.2.x: receives security fixes.\n- 1.1.x and earlier: no fixes.\n' >"$directory/SECURITY.md"
	printf '# From 1.2.3 to [Unreleased]\n\nIn [Unreleased], since 1.2.3.\n' >"$directory/UPGRADING.md"
	printf '{"version": "1.2.3"}\n' >"$directory/server.json"
	printf '{"version": "1.2.3"}\n' >"$directory/mcpb/manifest.json"
	printf '%s\n' "$directory"
}

@test "workspace_rust_version reads the workspace package and ignores another section" {
	local directory
	directory="$(workspace_fixture)"
	run call_library workspace_rust_version "$directory"
	[ "$status" -eq 0 ]
	[ "$output" = "1.89" ]
	run call_library workspace_version "$directory"
	[ "$status" -eq 0 ]
	[ "$output" = "1.2.3" ]
}

@test "workspace_rust_version stops with a message when the field is missing" {
	local directory
	directory="$(workspace_fixture)"
	printf '[workspace.package]\nversion = "1.2.3"\n' >"$directory/Cargo.toml"
	run call_library workspace_rust_version "$directory"
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not read rust-version from [workspace.package]"* ]]
	run call_library workspace_version "$directory"
	[ "$status" -eq 0 ]
}

@test "the workspace rust-version of this repository is a version the gate can use" {
	run call_library workspace_rust_version "$REPO"
	[ "$status" -eq 0 ]
	[[ "$output" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]
}

@test "verify_version_stamps accepts a coherent tree" {
	command -v jq >/dev/null || skip "jq is not installed"
	local directory
	directory="$(workspace_fixture)"
	run call_library verify_version_stamps "$directory" 1.2.3
	[ "$status" -eq 0 ]
}

@test "verify_version_stamps names each file that disagrees" {
	command -v jq >/dev/null || skip "jq is not installed"
	local directory
	directory="$(workspace_fixture)"
	printf '{"version": "1.2.2"}\n' >"$directory/server.json"
	printf '{"version": "1.2.2"}\n' >"$directory/mcpb/manifest.json"
	printf 'LABEL org.opencontainers.image.version="1.2.2"\n' >"$directory/Dockerfile"
	printf '[dependencies]\nownserp-core = { path = "../ownserp-core", version = "1.2.2" }\n' >"$directory/crates/ownserp/Cargo.toml"
	printf 'VERSION=1.2.2\n' >"$directory/README.md"
	printf -- '- 1.1.x: receives security fixes.\n' >"$directory/SECURITY.md"
	printf '[[package]]\nname = "ownserp"\nversion = "1.2.2"\n\n[[package]]\nname = "ownserp-core"\nversion = "1.2.3"\n' >"$directory/Cargo.lock"
	run call_library verify_version_stamps "$directory" 1.2.3
	[ "$status" -eq 1 ]
	[[ "$output" == *"server.json reports 1.2.2"* ]]
	[[ "$output" == *"mcpb/manifest.json reports 1.2.2"* ]]
	[[ "$output" == *"Dockerfile does not label 1.2.3"* ]]
	[[ "$output" == *"crates/ownserp/Cargo.toml does not require ownserp-core 1.2.3"* ]]
	[[ "$output" == *"README.md does not show VERSION=1.2.3"* ]]
	[[ "$output" == *"SECURITY.md does not name 1.2.x as the supported line"* ]]
	[[ "$output" == *"Cargo.lock does not report 1.2.3 for ownserp"* ]]
	[[ "$output" == *"the version stamp did not reach every file for 1.2.3"* ]]
}

@test "verify_version_stamps accepts the stamps of this repository" {
	command -v jq >/dev/null || skip "jq is not installed"
	local version
	version="$(call_library workspace_version "$REPO")"
	run call_library verify_version_stamps "$REPO" "$version"
	[ "$status" -eq 0 ]
}

@test "usage_error prints the message and the usage on stderr and exits 2" {
	# shellcheck disable=SC2016 # the child bash expands $1, not this shell
	run "$BASH" -c 'source "$1/scripts/tasks/lib.sh"; usage() { echo "the usage text"; }; usage_error "bad flag" 2>&1' _ "$REPO"
	[ "$status" -eq 2 ]
	[[ "$output" == *"bad flag"* ]]
	[[ "$output" == *"the usage text"* ]]
}

@test "use_pinned_toolchain refuses a manifest with no channel and ignores a missing one" {
	local root="$BATS_TEST_TMPDIR/pinned"
	mkdir -p "$root"
	run call_library use_pinned_toolchain "$root" builds
	[ "$status" -eq 0 ]
	[ -z "$output" ]
	printf '[toolchain]\nprofile = "minimal"\n' >"$root/rust-toolchain.toml"
	run call_library use_pinned_toolchain "$root" builds
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not read the channel from rust-toolchain.toml"* ]]
}

@test "keep_log copies a log into a folder it creates" {
	printf 'output\n' >"$BATS_TEST_TMPDIR/step.log"
	run call_library keep_log "$BATS_TEST_TMPDIR/step.log" "$BATS_TEST_TMPDIR/new/dir/kept.log"
	[ "$status" -eq 0 ]
	[[ "$output" == *"full output: $BATS_TEST_TMPDIR/new/dir/kept.log"* ]]
	[ "$(cat "$BATS_TEST_TMPDIR/new/dir/kept.log")" = "output" ]
}

suppression_repository() {
	local days="$1" audit_ids="$2" repository_copy="$BATS_TEST_TMPDIR/suppressions/repo" id
	mkdir -p "$repository_copy/scripts/tasks" "$repository_copy/.cargo"
	cp "$REPO/scripts/tasks/check-suppressions.py" "$repository_copy/scripts/tasks/"
	printf '[advisories]\nignore = [{ id = "RUSTSEC-2000-0001", reason = "recheck by %s" }]\n' \
		"$(python3 -c 'import datetime,sys;print(datetime.date.today()+datetime.timedelta(days=int(sys.argv[1])))' "$days")" >"$repository_copy/deny.toml"
	printf '[advisories]\nignore = [\n' >"$repository_copy/.cargo/audit.toml"
	for id in $audit_ids; do
		printf '    "%s",\n' "$id" >>"$repository_copy/.cargo/audit.toml"
	done
	printf ']\n' >>"$repository_copy/.cargo/audit.toml"
	printf '%s\n' "$repository_copy"
}

@test "check-suppressions reads the repository it sits in from any folder and names a missing file" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy="$BATS_TEST_TMPDIR/with space/repo"
	mkdir -p "$repository_copy/scripts/tasks" "$repository_copy/.cargo" "$BATS_TEST_TMPDIR/elsewhere"
	cp "$REPO/scripts/tasks/check-suppressions.py" "$repository_copy/scripts/tasks/"
	cd "$BATS_TEST_TMPDIR/elsewhere"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == "no deny.toml at "*"repo/deny.toml" ]]
	printf '[advisories]\nignore = [{ id = "RUSTSEC-2000-0001", reason = "recheck by 2999-01-01" }]\n' >"$repository_copy/deny.toml"
	printf '[advisories]\nignore = ["RUSTSEC-2000-0001"]\n' >"$repository_copy/.cargo/audit.toml"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 0 ]
}

@test "check-suppressions fails when the audit ignore list differs from deny.toml, or is missing" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy
	repository_copy="$(suppression_repository 100 "RUSTSEC-2000-0001 RUSTSEC-2000-0002")"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == *".cargo/audit.toml ignores differ from deny.toml; only in audit.toml: RUSTSEC-2000-0002"* ]]
	repository_copy="$(suppression_repository 100 "")"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == *"only in deny.toml: RUSTSEC-2000-0001"* ]]
	rm "$repository_copy/.cargo/audit.toml"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == *"only in deny.toml: RUSTSEC-2000-0001"* ]]
}

@test "check-suppressions warns on stderr from 14 days before the recheck date and still passes" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy
	repository_copy="$(suppression_repository 10 RUSTSEC-2000-0001)"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 0 ]
	[[ "$output" == "WARNING: recheck date due within 14 days (soonest in 10): RUSTSEC-2000-0001; recheck each advisory;"* ]]
	[[ "$output" == *"remove it from deny.toml and .cargo/audit.toml"* ]]
	repository_copy="$(suppression_repository 15 RUSTSEC-2000-0001)"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 0 ]
	[ -z "$output" ]
}

@test "check-suppressions fails a past date and names both files to change" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy
	repository_copy="$(suppression_repository -1 RUSTSEC-2000-0001)"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == *"past the recheck date, so the suppression must be decided again: RUSTSEC-2000-0001"* ]]
	[[ "$output" == *"remove it from deny.toml and .cargo/audit.toml"* ]]
}

@test "check-suppressions fails a recheck date that is not a calendar date and names the advisory" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy
	repository_copy="$(suppression_repository 100 RUSTSEC-2000-0001)"
	printf '[advisories]\nignore = [{ id = "RUSTSEC-2000-0001", reason = "recheck by 2026-02-30" }]\n' >"$repository_copy/deny.toml"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 1 ]
	[ "$output" = "RUSTSEC-2000-0001: 2026-02-30 is not a calendar date; write the recheck date as by YYYY-MM-DD in deny.toml" ]
	[[ "$output" != *"Traceback"* ]]
}

@test "check-suppressions fails a suppression whose reason has no recheck date" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy
	repository_copy="$(suppression_repository 100 RUSTSEC-2000-0001)"
	printf '[advisories]\nignore = [{ id = "RUSTSEC-2000-0001", reason = "no date is written here" }]\n' >"$repository_copy/deny.toml"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == *"no recheck date in the reason, so nobody is told when to look again: RUSTSEC-2000-0001"* ]]
	[[ "$output" == *"add 'by YYYY-MM-DD' to the reason of each in deny.toml"* ]]
}

@test "check-suppressions refuses an undated ignore of every form, and accepts a dated crate ignore" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy entry name
	repository_copy="$(suppression_repository 100 RUSTSEC-2000-0001)"
	local dated='{ id = "RUSTSEC-2000-0001", reason = "recheck by 2999-01-01" }'
	for entry in '"RUSTSEC-2000-0002"' '{ id = "RUSTSEC-2000-0002" }' '"serde@1.0.0"' '{ crate = "serde@1.0.0", reason = "yanked" }'; do
		name=RUSTSEC-2000-0002
		[[ "$entry" != *serde* ]] || name=serde@1.0.0
		printf '[advisories]\nignore = [%s, %s]\n' "$dated" "$entry" >"$repository_copy/deny.toml"
		run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
		[ "$status" -eq 1 ]
		[[ "$output" == *"no recheck date in the reason, so nobody is told when to look again: $name;"* ]]
	done
	printf '[advisories]\nignore = [%s, { crate = "serde@1.0.0", reason = "recheck by 2999-01-01" }]\n' "$dated" >"$repository_copy/deny.toml"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 0 ]
	[ -z "$output" ]
}

@test "sha256_line_of fails and prints no checksum line for a file it cannot hash" {
	run call_library sha256_line_of "$BATS_TEST_TMPDIR/absent"
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not hash $BATS_TEST_TMPDIR/absent"* ]]
	[[ "$output" != *"  absent"* ]]
}

@test "require_clean_tree fails when git status fails" {
	fake_tool git 'exit 128'
	PATH="$FAKE_BIN:$PATH" run call_library require_clean_tree
	[ "$status" -eq 1 ]
	[[ "$output" == *"git status failed, so the working tree could not be checked"* ]]
}

@test "check-suppressions accepts the suppressions and audit ignores of this repository on any date" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy="$BATS_TEST_TMPDIR/repository-copy"
	mkdir -p "$repository_copy/scripts/tasks" "$repository_copy/.cargo"
	cp "$REPO/scripts/tasks/check-suppressions.py" "$repository_copy/scripts/tasks/"
	cp "$REPO/.cargo/audit.toml" "$repository_copy/.cargo/"
	sed -E 's/by [0-9]{4}-[0-9]{2}-[0-9]{2}/by 2999-01-01/g' "$REPO/deny.toml" >"$repository_copy/deny.toml"
	run python3 "$repository_copy/scripts/tasks/check-suppressions.py"
	[ "$status" -eq 0 ]
	[ -z "$output" ]
}

@test "stamp_version moves the manifests, the Dockerfile label, and the requirement, and keeps the files readable" {
	command -v jq >/dev/null || skip "jq is not installed"
	local directory
	directory="$(workspace_fixture)"
	printf '{"version": "1.2.3", "packages": [{"version": "1.2.3"}]}\n' >"$directory/server.json"
	run call_library stamp_version "$directory" 1.2.3 1.3.0
	[ "$status" -eq 0 ]
	[ "$(call_library workspace_version "$directory")" = "1.3.0" ]
	[ "$(jq -r .version "$directory/server.json")" = "1.3.0" ]
	[ "$(jq -r '.packages[0].version' "$directory/server.json")" = "1.3.0" ]
	[ "$(jq -r .version "$directory/mcpb/manifest.json")" = "1.3.0" ]
	grep -qF 'org.opencontainers.image.version="1.3.0"' "$directory/Dockerfile"
	grep -qF 'ownserp-core = { path = "../ownserp-core", version = "1.3.0" }' "$directory/crates/ownserp/Cargo.toml"
	grep -qF 'VERSION=1.3.0' "$directory/README.md"
	[ "$(<"$directory/SECURITY.md")" = $'- 1.3.x: receives security fixes.\n- 1.1.x and earlier: no fixes.' ]
	[ "$(<"$directory/UPGRADING.md")" = $'# From 1.2.3 to 1.3.0\n\nIn 1.3.0, since 1.2.3.' ]
	[[ "$(ls -ld "$directory/server.json")" == "-rw-r--r--"* ]]
	[[ "$(ls -ld "$directory/mcpb/manifest.json")" == "-rw-r--r--"* ]]
	[ -z "$(find "$directory" -name '.stamp*' -o -name '*.bak')" ]
}

@test "stamp_version skips the manifests and the Dockerfile a tree does not have" {
	local directory
	directory="$(workspace_fixture)"
	rm "$directory/server.json" "$directory/mcpb/manifest.json" "$directory/Dockerfile"
	run call_library stamp_version "$directory" 1.2.3 1.3.0
	[ "$status" -eq 0 ]
	[ "$(call_library workspace_version "$directory")" = "1.3.0" ]
}

@test "stamp_version stops with a message and leaves no temp file when a manifest is not JSON" {
	command -v jq >/dev/null || skip "jq is not installed"
	local directory
	directory="$(workspace_fixture)"
	printf 'not json\n' >"$directory/server.json"
	run call_library stamp_version "$directory" 1.2.3 1.3.0
	[ "$status" -eq 1 ]
	[[ "$output" == *"could not rewrite $directory/server.json"* ]]
	[ -z "$(find "$directory" -name '.stamp*')" ]
}

dist_repository() {
	local root="$BATS_TEST_TMPDIR/distrepo"
	mkdir -p "$root/dist"
	commit_all "$root"
	printf '%s\n' "$root"
}

@test "require_dist_commit_at_head accepts a dist packaged from HEAD" {
	local root
	root="$(dist_repository)"
	git -C "$root" rev-parse HEAD >"$root/dist/COMMIT"
	cd "$root"
	run call_library require_dist_commit_at_head "$root/dist"
	[ "$status" -eq 0 ]
}

@test "require_dist_commit_at_head names the packaged commit when it is not HEAD, and a missing COMMIT file" {
	local root
	root="$(dist_repository)"
	cd "$root"
	run call_library require_dist_commit_at_head "$root/dist"
	[ "$status" -eq 1 ]
	[[ "$output" == *"missing $root/dist/COMMIT"* ]]
	printf 'abc123\n' >"$root/dist/COMMIT"
	run call_library require_dist_commit_at_head "$root/dist"
	[ "$status" -eq 1 ]
	[[ "$output" == *"dist/ was packaged from abc123, but HEAD is "* ]]
}

hook_gitleaks() {
	local exit_code="$1" help_text="$2"
	mkdir -p "$BATS_TEST_TMPDIR/fake"
	cat >"$BATS_TEST_TMPDIR/fake/gitleaks" <<STUB
#!/bin/sh
if [ "\$1" = "--help" ]; then
	printf '%b' '$help_text'
	exit 0
fi
echo "gitleaks \$*" >>"$BATS_TEST_TMPDIR/gitleaks.log"
echo "gitleaks says: boom" >&2
exit $exit_code
STUB
	chmod +x "$BATS_TEST_TMPDIR/fake/gitleaks"
}

@test "the pre-commit hook scans the staged files with gitleaks git" {
	hook_gitleaks 0 'Available Commands:\n  dir         scan directories\n  git         scan git\n'
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" run "$REPO/.githooks/pre-commit"
	[ "$status" -eq 0 ]
	[[ "$output" == *"staged secret scan clean"* ]]
	grep -q '^gitleaks git --staged --redact ' "$BATS_TEST_TMPDIR/gitleaks.log"
}

@test "the pre-commit hook reports a staged credential when gitleaks finds one" {
	hook_gitleaks 2 'Available Commands:\n  dir         scan directories\n'
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" run "$REPO/.githooks/pre-commit"
	[ "$status" -eq 1 ]
	[[ "$output" == *"a credential pattern is staged"* ]]
	[[ "$output" == *"gitleaks says: boom"* ]]
}

@test "the pre-commit hook prints the real error when gitleaks itself fails" {
	hook_gitleaks 1 'Available Commands:\n  dir         scan directories\n'
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" run "$REPO/.githooks/pre-commit"
	[ "$status" -eq 1 ]
	[[ "$output" != *"a credential pattern is staged"* ]]
	[[ "$output" == *"gitleaks failed with exit code 1"* ]]
	[[ "$output" == *"gitleaks says: boom"* ]]
}

fake_private_key() {
	local line=ownserpFakeTestKeyNotRealOwnserpFakeTestKeyNotReal0123456789abcdef
	printf -- '-----BEGIN %s PRIVATE KEY-----\n%s\n%s\n-----END %s PRIVATE KEY-----\n' RSA "$line" "$line" RSA
}

@test "the pre-commit hook reports a secret staged under dist/" {
	command -v gitleaks >/dev/null || skip "gitleaks is not installed"
	local root="$BATS_TEST_TMPDIR/staged"
	mkdir -p "$root/dist"
	printf 'fixture\n' >"$root/README.md"
	commit_all "$root" first
	fake_private_key >"$root/dist/leak.txt"
	git -C "$root" add dist/leak.txt
	cd "$root"
	run "$REPO/.githooks/pre-commit"
	[ "$status" -eq 1 ]
	[[ "$output" == *"a credential pattern is staged"* ]]
}

@test "only the tree scan config skips dist/ and target/" {
	command -v gitleaks >/dev/null || skip "gitleaks is not installed"
	local root="$BATS_TEST_TMPDIR/tree"
	mkdir -p "$root/dist" "$root/target"
	fake_private_key >"$root/dist/leak.txt"
	fake_private_key >"$root/target/leak.txt"
	cd "$root"
	run gitleaks dir . --redact --exit-code 1 --config "$REPO/.gitleaks-tree.toml"
	[ "$status" -eq 0 ]
	run gitleaks dir . --redact --exit-code 1 --config "$REPO/.gitleaks.toml"
	[ "$status" -eq 1 ]
}

@test "replace_file keeps the mode of the file it replaces and uses 644 for a new file" {
	local directory="$BATS_TEST_TMPDIR/modes"
	mkdir -p "$directory"
	printf 'old\n' >"$directory/private"
	chmod 600 "$directory/private"
	printf 'new\n' >"$directory/private.tmp"
	chmod 640 "$directory/private.tmp"
	run call_library replace_file "$directory/private.tmp" "$directory/private"
	[ "$status" -eq 0 ]
	[ "$(<"$directory/private")" = "new" ]
	[[ "$(ls -ld "$directory/private")" == "-rw-------"* ]]
	printf 'fresh\n' >"$directory/fresh.tmp"
	chmod 600 "$directory/fresh.tmp"
	run call_library replace_file "$directory/fresh.tmp" "$directory/fresh"
	[ "$status" -eq 0 ]
	[[ "$(ls -ld "$directory/fresh")" == "-rw-r--r--"* ]]
}

@test "stamp_version matches the old version literally, so a dot is not a wildcard" {
	local directory
	directory="$(workspace_fixture)"
	printf '\n[dependencies.decoy]\nversion = "1x2y3"\n' >>"$directory/Cargo.toml"
	run call_library stamp_version "$directory" 1.2.3 1.3.0
	[ "$status" -eq 0 ]
	grep -qx 'version = "1.3.0"' "$directory/Cargo.toml"
	grep -qx 'version = "1x2y3"' "$directory/Cargo.toml"
}

@test "build_data_kb counts a build folder inside the target folder once" {
	local target="$BATS_TEST_TMPDIR/repository/target" cache="$BATS_TEST_TMPDIR/cache" target_kb cache_kb
	mkdir -p "$target/build/debug" "$target/debug" "$cache"
	head -c 65536 /dev/zero >"$target/build/debug/unit"
	head -c 65536 /dev/zero >"$target/debug/ownserp"
	head -c 65536 /dev/zero >"$cache/unit"
	target_kb="$(call_library dir_kb "$target")"
	cache_kb="$(call_library dir_kb "$cache")"
	[ "$target_kb" -gt 0 ]
	[ "$cache_kb" -gt 0 ]
	[ "$(call_library build_data_kb "$target/build" "$target")" -eq "$target_kb" ]
	[ "$(call_library build_data_kb "$target" "$target/build")" -eq "$target_kb" ]
	[ "$(call_library build_data_kb "$target" "$target")" -eq "$target_kb" ]
	[ "$(call_library build_data_kb "$cache" "$target")" -eq $((cache_kb + target_kb)) ]
	[ "$(call_library build_data_kb "$BATS_TEST_TMPDIR/missing" "$target")" -eq "$target_kb" ]
	[ "$(call_library dir_kb "$BATS_TEST_TMPDIR/missing")" -eq 0 ]
}

@test "link_tools fails and names a tool that is not installed" {
	run link_tools "$BATS_TEST_TMPDIR/linked" cat no-such-tool-for-ownserp
	[ "$status" -ne 0 ]
	[[ "$output" == *"no-such-tool-for-ownserp is not installed"* ]]
	run link_tools "$BATS_TEST_TMPDIR/linked" cat
	[ "$status" -eq 0 ]
	[ -L "$BATS_TEST_TMPDIR/linked/cat" ]
}

@test "common_setup clears credentials and user folders and gives each test its own TMPDIR" {
	export SERPER_API_KEY=key GITHUB_TOKEN=token MCP_GITHUB_TOKEN=token GH_TOKEN=token OWNSERP_PROFILE=profile
	export XDG_CONFIG_HOME=/config XDG_DATA_HOME=/data XDG_CACHE_HOME=/cache TMPDIR=/shared
	export NPM_CONFIG_USERCONFIG=/npmrc GIT_DIR=/git-dir GIT_WORK_TREE=/work-tree GIT_INDEX_FILE=/index-file
	common_setup
	local name
	for name in SERPER_API_KEY GITHUB_TOKEN MCP_GITHUB_TOKEN GH_TOKEN OWNSERP_PROFILE XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME \
		NPM_CONFIG_USERCONFIG GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE; do
		[ -z "${!name+set}" ]
	done
	[ "$TMPDIR" = "$BATS_TEST_TMPDIR/scratch" ]
	[ -d "$TMPDIR" ]
	[ "$(env | grep -c '^TMPDIR=')" -eq 1 ]
	env | grep -qx "TMPDIR=$BATS_TEST_TMPDIR/scratch"
	env | grep -qx 'GIT_CONFIG_GLOBAL=/dev/null'
	env | grep -qx 'GIT_CONFIG_NOSYSTEM=1'
	env | grep -qx 'RUSTUP_AUTO_INSTALL=0'
}

@test "list_installer_checksums leaves no empty line in the list that dist ends with one" {
	local dir="$BATS_TEST_TMPDIR/sums" name
	mkdir -p "$dir"
	for name in ownserp-installer.sh ownserp-installer.ps1 ownserp.rb ownserp-npm-package.tar.gz; do
		printf '%s\n' "$name" >"$dir/$name"
	done
	printf '0000  *source.tar.gz\n\n' >"$dir/sha256.sum"
	call_library list_installer_checksums "$dir"
	[ "$(grep -c '' "$dir/sha256.sum")" -eq 5 ]
	run grep -n '^[[:space:]]*$' "$dir/sha256.sum"
	[ "$status" -eq 1 ]
	[ ! -e "$dir/sha256.sum.bak" ]
}

@test "shell_command quotes each word so the line runs again as written" {
	run call_library shell_command /opt/my scripts/tasks/set-up-machine.sh --binary "a b"
	[ "$status" -eq 0 ]
	[ "$output" = '/opt/my scripts/tasks/set-up-machine.sh --binary a\ b' ]
}

@test "absolute_path joins a relative path to its base and keeps an absolute one" {
	run call_library absolute_path ./bin /home/me/
	[ "$output" = "/home/me/bin" ]
	run call_library absolute_path /opt/bin/ /home/me
	[ "$output" = "/opt/bin" ]
	run call_library absolute_path / /home/me
	[ "$output" = "/" ]
}

@test "with_timeout passes the exit status through and command_timed_out knows a stopped command" {
	run call_library with_timeout 5 sh -c 'exit 7'
	[ "$status" -eq 7 ]
	run call_library command_timed_out 124
	[ "$status" -eq 0 ]
	run call_library command_timed_out 137
	[ "$status" -eq 0 ]
	run call_library command_timed_out 1
	[ "$status" -eq 1 ]
}

@test "require_tool builds the install hint itself when none is given" {
	run call_library require_tool nosuchtool-for-ownserp
	[ "$status" -eq 1 ]
	[[ "$output" == *"nosuchtool-for-ownserp is not installed; "* ]]
	run call_library require_tool nosuchtool-for-ownserp "do it by hand"
	[ "$status" -eq 1 ]
	[[ "$output" == *"nosuchtool-for-ownserp is not installed; do it by hand"* ]]
}

@test "install_hint sends cargo to rustup, a cargo tool to cargo install, and ruff to both of its installers" {
	[ "$(call_library install_hint cargo)" = "install Rust from https://rustup.rs" ]
	[ "$(call_library install_hint cargo-nextest)" = "run: cargo install --locked cargo-nextest" ]
	[ "$(call_library install_hint ruff Darwin)" = "run: brew install ruff, or: uv tool install ruff" ]
	[ "$(call_library install_hint ruff Linux)" = "run: brew install ruff, or: uv tool install ruff" ]
	[ "$(call_library install_hint gitleaks Linux)" = "install a release from https://github.com/gitleaks/gitleaks/releases" ]
}

@test "install_hint names the package manager of the system and its package name" {
	local bare="$BATS_TEST_TMPDIR/bare"
	link_tools "$bare" uname
	fake_tool apt-get 'exit 0'
	run env PATH="$FAKE_BIN:$bare" "$BASH" -c 'source "$1/scripts/tasks/lib.sh"; install_hint bats Linux; install_hint python3 Linux' _ "$REPO"
	[ "${lines[0]}" = "run: sudo apt install bats" ]
	[ "${lines[1]}" = "run: sudo apt install python3" ]
	rm "$FAKE_BIN/apt-get"
	fake_tool dnf 'exit 0'
	run env PATH="$FAKE_BIN:$bare" "$BASH" -c 'source "$1/scripts/tasks/lib.sh"; install_hint shellcheck Linux' _ "$REPO"
	[ "$output" = "run: sudo dnf install ShellCheck" ]
	rm "$FAKE_BIN/dnf"
	run env PATH="$FAKE_BIN:$bare" "$BASH" -c 'source "$1/scripts/tasks/lib.sh"; install_hint jq Linux' _ "$REPO"
	[ "$output" = "install jq with your package manager or from its website" ]
}

@test "install_hint on a Mac without Homebrew says how to get it" {
	local bare="$BATS_TEST_TMPDIR/bare"
	link_tools "$bare" uname
	run env PATH="$bare" "$BASH" -c 'source "$1/scripts/tasks/lib.sh"; install_hint python3 Darwin' _ "$REPO"
	[ "$output" = "install Homebrew from https://brew.sh, then run: brew install python" ]
	fake_tool brew 'exit 0'
	run env PATH="$FAKE_BIN:$bare" "$BASH" -c 'source "$1/scripts/tasks/lib.sh"; install_hint bats Darwin; install_hint coreutils Darwin' _ "$REPO"
	[ "${lines[0]}" = "run: brew install bats-core" ]
	[ "${lines[1]}" = "run: brew install coreutils" ]
}

@test "require_minimum_version holds each gate tool at its floor and names what it found" {
	run call_library require_minimum_version python3 "Python 3.11.0"
	[ "$status" -eq 0 ]
	run call_library require_minimum_version python3 "Python 3.10.14"
	[ "$status" -eq 1 ]
	[[ "$output" == *"python3 3.11 or newer is required, found 3.10.14"* ]]
	run call_library require_minimum_version jq "jq-1.5"
	[[ "$output" == *"jq 1.6 or newer is required, found 1.5"* ]]
	run call_library require_minimum_version gitleaks "v8.18.4"
	[[ "$output" == *"gitleaks 8.19.0 or newer is required, found 8.18.4"* ]]
	run call_library require_minimum_version cargo-nextest "cargo-nextest 0.9.149 (abc 2026-01-01)"
	[[ "$output" == *"cargo-nextest 0.9.150 or newer is required, found 0.9.149; run: cargo install --locked cargo-nextest"* ]]
	run call_library require_minimum_version gitleaks "no version here"
	[ "$status" -eq 1 ]
	[[ "$output" == *"found no version number"* ]]
	run call_library require_minimum_version shfmt "3.0.0"
	[ "$status" -eq 1 ]
	[[ "$output" == *"no minimum version is set for shfmt"* ]]
}

@test "require_build_limit accepts a whole number or off and exits 2 on anything else" {
	run call_library require_build_limit 0
	[ "$status" -eq 0 ]
	run call_library require_build_limit off
	[ "$status" -eq 0 ]
	run call_library require_build_limit lots
	[ "$status" -eq 2 ]
	[[ "$output" == *"--build-limit-gb must be a whole number of gigabytes or off (default 200), got: lots"* ]]
	run call_library require_build_limit -1
	[ "$status" -eq 2 ]
}

@test "gate_record_verdict records only a clean tree that did not change during the gate" {
	[ "$(call_library gate_record_verdict tree "" tree "")" = "record" ]
	[ "$(call_library gate_record_verdict tree " M file" tree " M file")" = "uncommitted" ]
	[ "$(call_library gate_record_verdict tree "" other "")" = "changed" ]
	[ "$(call_library gate_record_verdict tree "" tree "?? new")" = "changed" ]
	[ "$(call_library gate_record_verdict tree "" "" "")" = "changed" ]
}

@test "gate_pass_recorded accepts a fresh pass of a named mode for HEAD's tree only" {
	local root="$BATS_TEST_TMPDIR/recorded" tree now
	mkdir -p "$root"
	commit_all "$root"
	tree="$(git -C "$root" rev-parse 'HEAD^{tree}')"
	now="$(date +%s)"
	run call_library gate_pass_recorded "$root" strict
	[ "$status" -eq 1 ]
	printf '%s %s strict\n' "$tree" "$now" >"$root/.git/ownserp-gate-passed"
	run call_library gate_pass_recorded "$root" strict
	[ "$status" -eq 0 ]
	printf '%s %s plain\n' "$tree" "$now" >"$root/.git/ownserp-gate-passed"
	run call_library gate_pass_recorded "$root" strict
	[ "$status" -eq 1 ]
	run call_library gate_pass_recorded "$root" strict plain
	[ "$status" -eq 0 ]
	printf '%s %s strict\n' "$tree" "$((now - 90000))" >"$root/.git/ownserp-gate-passed"
	run call_library gate_pass_recorded "$root" strict
	[ "$status" -eq 1 ]
	printf '%s %s strict\n' "$tree" "$((now + 90000))" >"$root/.git/ownserp-gate-passed"
	run call_library gate_pass_recorded "$root" strict
	[ "$status" -eq 1 ]
	printf '0000000000000000000000000000000000000000 %s strict\n' "$now" >"$root/.git/ownserp-gate-passed"
	run call_library gate_pass_recorded "$root" strict
	[ "$status" -eq 1 ]
	run call_library gate_pass_recorded "$BATS_TEST_TMPDIR" strict
	[ "$status" -eq 1 ]
}

@test "step_already_passed accepts only the same key within a day, and record_step_pass writes it" {
	local record="$BATS_TEST_TMPDIR/passes/lint"
	run call_library step_already_passed "$record" key
	[ "$status" -eq 1 ]
	call_library record_step_pass "$record" key
	run call_library step_already_passed "$record" key
	[ "$status" -eq 0 ]
	run call_library step_already_passed "$record" other
	[ "$status" -eq 1 ]
	run call_library step_already_passed "$record" ""
	[ "$status" -eq 1 ]
	printf 'key %s\n' "$(($(date +%s) - 90000))" >"$record"
	run call_library step_already_passed "$record" key
	[ "$status" -eq 1 ]
}

@test "gate_reads_path counts the source and the docs the tests read, and leaves out other documentation" {
	local path
	for path in crates/ownserp-core/src/lib.rs scripts/tasks/verify.sh skills/ownserp/SKILL.md README.md docs/tools.md docs/configuration.md docs/operations.md docs/troubleshooting.md Cargo.toml deny.toml; do
		call_library gate_reads_path "$path"
	done
	for path in CHANGELOG.md docs/README.md RELEASING.md UPGRADING.md; do
		run call_library gate_reads_path "$path"
		[ "$status" -eq 1 ]
	done
}

@test "existing_tag_advice gives every tag state a next step and offers deletion only for a tag not known to be released" {
	local origin_state head want
	for origin_state in same absent different unknown; do
		for head in aaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbb; do
			run call_library existing_tag_advice v1.2.3 aaaaaaaaaaaaaaaa "$head" "$origin_state"
			[ "$status" -eq 0 ]
			[[ "$output" == "tag v1.2.3 already exists at aaaaaaaaaaaa"* ]]
			case "$origin_state:$head" in
			same:aaaa*) want="so it is released" ;;
			same:bbbb*) want="run git pull, or prepare a new version" ;;
			absent:aaaa*) want="push it with: git push origin v1.2.3" ;;
			absent:bbbb*) want="which is not HEAD, and is not on origin" ;;
			different:*) want="git tag -d v1.2.3 && git fetch --tags" ;;
			unknown:*) want="git ls-remote --tags origin v1.2.3" ;;
			esac
			[[ "$output" == *"$want"* ]]
			if [[ "$origin_state" == same ]]; then
				[[ "$output" != *"git tag -d"* ]]
			else
				[[ "$output" == *"git tag -d v1.2.3"* ]]
			fi
		done
	done
}

@test "require_install_directory refuses an unwritable folder and a folder named ownserp, and creates nothing" {
	local base="$BATS_TEST_TMPDIR/install"
	mkdir -p "$base/locked" "$base/taken/ownserp"
	run call_install_library require_install_directory "$base/new/bin"
	[ "$status" -eq 0 ]
	[ ! -e "$base/new" ]
	run call_install_library require_install_directory "$base/taken"
	[ "$status" -eq 1 ]
	[[ "$output" == *"$base/taken/ownserp is a folder, so no binary can be installed there; move that folder away, or pass --dir with a folder you own"* ]]
	if [ "$(id -u)" -ne 0 ]; then
		chmod 500 "$base/locked"
		run call_install_library require_install_directory "$base/locked/bin"
		chmod 755 "$base/locked"
		[ "$status" -eq 1 ]
		[[ "$output" == *"cannot write to $base/locked/bin; pass --dir with a folder you own"* ]]
	fi
	run call_install_library require_install_directory "$base/taken" "make ~/.local/bin a folder you own"
	[[ "$output" == *"or make ~/.local/bin a folder you own"* ]]
}

@test "install_binary stages the binary, checks --version, and replaces the old one" {
	local built="$BATS_TEST_TMPDIR/built/ownserp" install="$BATS_TEST_TMPDIR/bin"
	mkdir -p "${built%/*}" "$install"
	printf '#!/bin/sh\necho ownserp 9.9.9\n' >"$built"
	chmod +x "$built"
	printf 'old\n' >"$install/ownserp"
	run call_install_library install_binary "$built" "$install"
	[ "$status" -eq 0 ]
	[[ "$output" == *"installed ownserp 9.9.9 to $install/ownserp"* ]]
	[ "$("$install/ownserp")" = "ownserp 9.9.9" ]
	[ -z "$(find "$install" -name '.ownserp.new.*')" ]
	run call_install_library install_binary "$BATS_TEST_TMPDIR/missing/ownserp" "$install"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the build did not produce $BATS_TEST_TMPDIR/missing/ownserp"*"CARGO_BUILD_TARGET"* ]]
}

@test "install_binary stops a binary that hangs on --version and keeps the old one" {
	local built="$BATS_TEST_TMPDIR/built/ownserp" install="$BATS_TEST_TMPDIR/bin"
	mkdir -p "${built%/*}" "$install"
	printf '#!/bin/sh\necho ownserp 9.9.9\n' >"$built"
	chmod +x "$built"
	printf 'old\n' >"$install/ownserp"
	export TIMEOUT_LOG="$BATS_TEST_TMPDIR/timeout.log"
	fake_tool timeout 'echo "$*" >>"$TIMEOUT_LOG"; exit 124'
	PATH="$FAKE_BIN:$PATH" run call_install_library install_binary "$built" "$install"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the new binary did not answer --version within 30 seconds, so $install/ownserp was left as it was"* ]]
	grep -q '^--kill-after=10s 30s .*/\.ownserp\.new\.[A-Za-z0-9]* --version$' "$TIMEOUT_LOG"
	[ "$(<"$install/ownserp")" = "old" ]
	[ -z "$(find "$install" -name '.ownserp.new.*')" ]
}

@test "warn_unless_first_on_path warns when the folder is not on PATH or another ownserp comes first" {
	local install="$BATS_TEST_TMPDIR/bin"
	mkdir -p "$install"
	printf '#!/bin/sh\n' >"$install/ownserp"
	chmod +x "$install/ownserp"
	PATH="$install:/usr/bin:/bin" run call_install_library warn_unless_first_on_path "$install"
	[ "$status" -eq 0 ]
	[ -z "$output" ]
	SHELL="" PATH="/usr/bin:/bin" run call_install_library warn_unless_first_on_path "$install"
	[[ "$output" == *"$install is not on PATH; add this line to your shell profile: export PATH=\"$install:\$PATH\""* ]]
	fake_tool ownserp 'exit 0'
	PATH="$FAKE_BIN:$install:/usr/bin:/bin" run call_install_library warn_unless_first_on_path "$install"
	[[ "$output" == *"the shell runs $FAKE_BIN/ownserp, not $install/ownserp"* ]]
}

# A process number this high is never in /proc, so the script asks ps for the program, as it does on macOS.
@test "list_servers_to_reconnect says why a server of 4.0.0 or older needs a reconnect soon" {
	local install="$BATS_TEST_TMPDIR/bin" listing="INSTALLED_VERSION=4.0.0; list_servers_to_reconnect"
	local reason="soon, because ownserp 4.0.0 and older cannot read today's run-once store, so a call with a runOnceKey fails there"
	mkdir -p "$install"
	printf '#!/bin/sh\n' >"$install/ownserp"
	export FAKE_PROGRAM="$install/ownserp" FAKE_ARGUMENTS="serve"
	fake_tool pgrep 'echo 999999999'
	fake_tool launchctl 'exit 1'
	# shellcheck disable=SC2016 # the fake tool body expands in its own shell
	fake_tool ps 'case "$2" in
comm=) echo "$FAKE_PROGRAM" ;;
args=) echo "$FAKE_PROGRAM $FAKE_ARGUMENTS" ;;
etime=) echo "01:00:00" ;;
lstart=) echo "Wed Dec 23 09:05:00 2026" ;;
esac'
	PATH="$FAKE_BIN:$PATH" run call_install_library eval "$listing '$install'"
	[ "$status" -eq 0 ]
	[[ "$output" == *"[WARNING] process 999999999 still serves with the old ownserp 4.0.0 or older, over stdio, since 2026-12-23 09:05; it was not stopped; reconnect this session $reason"* ]]
	[[ "$output" == *"[HINT] each open session loads the new ownserp with /mcp, or by starting a new session"* ]]
	FAKE_ARGUMENTS="serve --http" PATH="$FAKE_BIN:$PATH" run call_install_library eval "$listing '$install'"
	[[ "$output" == *"over HTTP, since 2026-12-23 09:05; it was not stopped; restart it $reason"* ]]
	PATH="$FAKE_BIN:$PATH" run call_install_library eval "INSTALLED_VERSION=5.0.0; list_servers_to_reconnect '$install'"
	[[ "$output" == *"the old ownserp 5.0.0 or older, over stdio"* ]]
	[[ "$output" != *"run-once store"* ]]
	FAKE_PROGRAM="$BATS_TEST_TMPDIR/other/ownserp" PATH="$FAKE_BIN:$PATH" run call_install_library eval "$listing '$install'"
	[[ "$output" == *"no running server uses an old ownserp"* ]]
}

@test "a timed command inside a command substitution is stopped when that subshell is terminated" {
	local work="$BATS_TEST_TMPDIR/timed" waited=0 outer exit_code=0
	mkdir -p "$work"
	fake_tool timeout 'shift 2
exec "$@"'
	# shellcheck disable=SC2016 # the child bash expands these, not this shell
	PATH="$FAKE_BIN:$PATH" "$BASH" -c 'source "$1/scripts/tasks/lib.sh"; set -e; answer="$(printf "%s\n" "$BASHPID" >"$2/subshell.pid"; with_timeout 30 sh -c "echo \$\$ >\"$2/child.pid\"; exec sleep 30")"' _ "$REPO" "$work" 3>&- &
	outer=$!
	while { [ ! -s "$work/child.pid" ] || [ ! -s "$work/subshell.pid" ]; } && [ "$waited" -lt 100 ]; do
		sleep 0.1
		waited=$((waited + 1))
	done
	[ -s "$work/child.pid" ]
	kill -TERM "$(<"$work/subshell.pid")"
	wait "$outer" || exit_code=$?
	[ "$exit_code" -ne 0 ]
	run kill -0 "$(<"$work/child.pid")"
	[ "$status" -ne 0 ]
}
