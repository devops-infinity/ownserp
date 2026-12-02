#!/usr/bin/env bats

setup() {
	REPO="$(cd "$BATS_TEST_DIRNAME/../.." && pwd)"
}

call_library() {
	# shellcheck disable=SC2016 # the inner shell expands these, not this one
	"$BASH" -c 'set -Eeuo pipefail; source "$1/tools/lib.sh"; shift; "$@"' _ "$REPO" "$@"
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
	# shellcheck disable=SC2016 # the inner shell expands these, not this one
	run "$BASH" -c 'source "$1/tools/lib.sh"; usage() { echo "the usage text"; }; usage_error "bad flag" 2>&1' _ "$REPO"
	[ "$status" -eq 2 ]
	[[ "$output" == *"bad flag"* ]]
	[[ "$output" == *"the usage text"* ]]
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

@test "check-suppressions passes on this repository" {
	command -v python3 >/dev/null || skip "python3 is not installed"
	run python3 "$REPO/tools/check-suppressions.py"
	[ "$status" -eq 0 ]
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
