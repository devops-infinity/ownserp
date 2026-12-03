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
	printf '[[package]]\nname = "ownserp"\nversion = "1.2.2"\n\n[[package]]\nname = "ownserp-core"\nversion = "1.2.3"\n' >"$directory/Cargo.lock"
	run call_library verify_version_stamps "$directory" 1.2.3
	[ "$status" -eq 1 ]
	[[ "$output" == *"server.json reports 1.2.2"* ]]
	[[ "$output" == *"mcpb/manifest.json reports 1.2.2"* ]]
	[[ "$output" == *"Dockerfile does not label 1.2.3"* ]]
	[[ "$output" == *"crates/ownserp/Cargo.toml does not require ownserp-core 1.2.3"* ]]
	[[ "$output" == *"README.md does not show VERSION=1.2.3"* ]]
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
	run "$BASH" -c 'source "$1/tools/lib.sh"; usage() { echo "the usage text"; }; usage_error "bad flag" 2>&1' _ "$REPO"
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

@test "gitleaks_has_dir_command tells a gitleaks with the dir command from an older one" {
	mkdir -p "$BATS_TEST_TMPDIR/fake"
	printf '#!/bin/sh\nprintf "Available Commands:\\n  detect      detect secrets\\n  dir         scan directories\\n  git         scan git\\n"\n' >"$BATS_TEST_TMPDIR/fake/gitleaks"
	chmod +x "$BATS_TEST_TMPDIR/fake/gitleaks"
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" run call_library gitleaks_has_dir_command
	[ "$status" -eq 0 ]
	printf '#!/bin/sh\nprintf "Available Commands:\\n  detect      detect secrets\\n  protect     protect\\n"\n' >"$BATS_TEST_TMPDIR/fake/gitleaks"
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" run call_library gitleaks_has_dir_command
	[ "$status" -ne 0 ]
}

suppression_repository() {
	local days="$1" audit_ids="$2" repository_copy="$BATS_TEST_TMPDIR/suppressions/repo" id
	mkdir -p "$repository_copy/tools" "$repository_copy/.cargo"
	cp "$REPO/tools/check-suppressions.py" "$repository_copy/tools/"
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
	mkdir -p "$repository_copy/tools" "$repository_copy/.cargo" "$BATS_TEST_TMPDIR/elsewhere"
	cp "$REPO/tools/check-suppressions.py" "$repository_copy/tools/"
	cd "$BATS_TEST_TMPDIR/elsewhere"
	run python3 "$repository_copy/tools/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == "no deny.toml at "*"repo/deny.toml" ]]
	printf '[advisories]\nignore = [{ id = "RUSTSEC-2000-0001", reason = "recheck by 2999-01-01" }]\n' >"$repository_copy/deny.toml"
	printf '[advisories]\nignore = ["RUSTSEC-2000-0001"]\n' >"$repository_copy/.cargo/audit.toml"
	run python3 "$repository_copy/tools/check-suppressions.py"
	[ "$status" -eq 0 ]
}

@test "check-suppressions fails when the audit ignore list differs from deny.toml, or is missing" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy
	repository_copy="$(suppression_repository 100 "RUSTSEC-2000-0001 RUSTSEC-2000-0002")"
	run python3 "$repository_copy/tools/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == *".cargo/audit.toml ignores differ from deny.toml; only in audit.toml: RUSTSEC-2000-0002"* ]]
	repository_copy="$(suppression_repository 100 "")"
	run python3 "$repository_copy/tools/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == *"only in deny.toml: RUSTSEC-2000-0001"* ]]
	rm "$repository_copy/.cargo/audit.toml"
	run python3 "$repository_copy/tools/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == *"only in deny.toml: RUSTSEC-2000-0001"* ]]
}

@test "check-suppressions warns on stderr from 14 days before the recheck date and still passes" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy
	repository_copy="$(suppression_repository 10 RUSTSEC-2000-0001)"
	run python3 "$repository_copy/tools/check-suppressions.py"
	[ "$status" -eq 0 ]
	[[ "$output" == "WARNING: recheck date due within 14 days (soonest in 10): RUSTSEC-2000-0001; recheck each advisory;"* ]]
	[[ "$output" == *"remove it from deny.toml and .cargo/audit.toml"* ]]
	repository_copy="$(suppression_repository 15 RUSTSEC-2000-0001)"
	run python3 "$repository_copy/tools/check-suppressions.py"
	[ "$status" -eq 0 ]
	[ -z "$output" ]
}

@test "check-suppressions fails a past date and names both files to change" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy
	repository_copy="$(suppression_repository -1 RUSTSEC-2000-0001)"
	run python3 "$repository_copy/tools/check-suppressions.py"
	[ "$status" -eq 1 ]
	[[ "$output" == *"past the recheck date, so the suppression must be decided again: RUSTSEC-2000-0001"* ]]
	[[ "$output" == *"remove it from deny.toml and .cargo/audit.toml"* ]]
}

@test "check-suppressions fails a suppression whose reason has no recheck date" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy
	repository_copy="$(suppression_repository 100 RUSTSEC-2000-0001)"
	printf '[advisories]\nignore = [{ id = "RUSTSEC-2000-0001", reason = "no date is written here" }]\n' >"$repository_copy/deny.toml"
	run python3 "$repository_copy/tools/check-suppressions.py"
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
		run python3 "$repository_copy/tools/check-suppressions.py"
		[ "$status" -eq 1 ]
		[[ "$output" == *"no recheck date in the reason, so nobody is told when to look again: $name;"* ]]
	done
	printf '[advisories]\nignore = [%s, { crate = "serde@1.0.0", reason = "recheck by 2999-01-01" }]\n' "$dated" >"$repository_copy/deny.toml"
	run python3 "$repository_copy/tools/check-suppressions.py"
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

@test "check-suppressions accepts the suppressions and audit ignores of this repository whatever today is" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	local repository_copy="$BATS_TEST_TMPDIR/repository-copy"
	mkdir -p "$repository_copy/tools" "$repository_copy/.cargo"
	cp "$REPO/tools/check-suppressions.py" "$repository_copy/tools/"
	cp "$REPO/.cargo/audit.toml" "$repository_copy/.cargo/"
	sed -E 's/by [0-9]{4}-[0-9]{2}-[0-9]{2}/by 2999-01-01/g' "$REPO/deny.toml" >"$repository_copy/deny.toml"
	run python3 "$repository_copy/tools/check-suppressions.py"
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

@test "the pre-commit hook scans staged files with gitleaks git when the dir command exists" {
	hook_gitleaks 0 'Available Commands:\n  dir         scan directories\n  git         scan git\n'
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" run "$REPO/.githooks/pre-commit"
	[ "$status" -eq 0 ]
	[[ "$output" == *"staged secret scan clean"* ]]
	grep -q '^gitleaks git --staged --redact ' "$BATS_TEST_TMPDIR/gitleaks.log"
}

@test "the pre-commit hook falls back to gitleaks protect for an older gitleaks" {
	hook_gitleaks 0 'Available Commands:\n  detect      detect\n  protect     protect\n'
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" run "$REPO/.githooks/pre-commit"
	[ "$status" -eq 0 ]
	grep -q '^gitleaks protect --staged --redact ' "$BATS_TEST_TMPDIR/gitleaks.log"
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
