#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$REPO/scripts/tasks/lib.sh"
INSTALL_PROGRAM="ownserp"
source "$REPO/scripts/tasks/install-lib.sh"
use_newer_bash "${BASH_SOURCE[0]}" "$@"
require_bash 4.4
shopt -s inherit_errexit

BINARY="${HOME:+$HOME/.local/bin/ownserp}"
CHECK_ONLY=0
FAILED_STEPS=()
CURRENT_STEP=""
STEP_HAS_REASON=0

usage() {
	cat <<'USAGE'
Usage: scripts/setup.sh machine -- [options]

Turn on everything an installed ownserp can use on this machine, and bring it
up to date after a new version. scripts/install.sh runs it after every install. Every step is safe to run again. A step that cannot finish is named,
and the other steps still run.

The steps:
  passage model   download the model that research uses to rank passages,
                  about 132 MB; a file already saved and verified is kept
  shell help      write the shell completions and the manual page
  AI tools        add the ownserp MCP entry to Claude Code, Codex, and
                  Command Code where it is missing; an existing entry stays, and
                  a Claude Code entry whose command is gone fails the step; a
                  Claude Code HTTP entry with no Authorization header gets a
                  warning, because serve --http needs a bearer token

Options:
  --binary <path>   the installed ownserp (default ~/.local/bin/ownserp)
  --check           print the steps and change nothing
  --dry-run         same as --check
  -h, --help        show this help
  -V, --version     show the repository version

HOME must be set. An XDG folder variable or CODEX_HOME counts only when it
holds an absolute path. The Claude Code entry needs jq.

Example:
  scripts/setup.sh machine

Exit codes:
  0    every step finished or was not needed
  1    one or more steps did not finish, each is named; or HOME is unset, or
       there is no installed binary
  2    the command line was wrong
  130  the run was interrupted
  143  the run was stopped by a termination signal
USAGE
}

rerun_command() {
	shell_command "$REPO/scripts/setup.sh" machine -- --binary "$BINARY"
}

on_signal() {
	stop_timed_command
	if [[ -n "$CURRENT_STEP" ]]; then
		warn "interrupted during: $CURRENT_STEP; the machine setup did not finish; run: $(rerun_command)"
	else
		warn "interrupted"
	fi
	exit "$1"
}

trap discard_staged_file EXIT
trap 'on_signal 130' INT
trap 'on_signal 143' TERM

parse_args() {
	while [[ $# -gt 0 ]]; do
		case "$1" in
		--binary)
			[[ $# -ge 2 && -n "$2" ]] || usage_error "--binary needs a path"
			BINARY="$2"
			shift 2
			;;
		--binary=*)
			BINARY="${1#*=}"
			[[ -n "$BINARY" ]] || usage_error "--binary needs a path"
			shift
			;;
		--check | --dry-run)
			CHECK_ONLY=1
			shift
			;;
		-h | --help)
			usage
			exit 0
			;;
		-V | --version)
			printf 'set-up-machine.sh (OwnSERP %s)\n' "$(workspace_version "$REPO")"
			exit 0
			;;
		*)
			usage_error "unknown option: $1"
			;;
		esac
	done
	[[ -n "${HOME:-}" ]] || die "HOME is unset or empty; set it to your home folder, because the shell completions, the manual page, and the AI tool entries live under it"
	BINARY="$(absolute_path "$BINARY" "$PWD")"
}

has_command() {
	command -v "$1" >/dev/null 2>&1
}

step_problem() {
	STEP_HAS_REASON=1
	warn "$@"
}

run_step() {
	local step="$2" status=0
	CURRENT_STEP="$1"
	STEP_HAS_REASON=0
	log_line INFO "setting up: $CURRENT_STEP"
	"$step" || status=$?
	if [[ $status -ne 0 ]]; then
		((STEP_HAS_REASON)) || step_problem "$CURRENT_STEP: the step failed with exit status $status without naming a reason; any message from its commands is above; run this to try again: $(rerun_command)"
		FAILED_STEPS+=("$CURRENT_STEP")
	fi
	CURRENT_STEP=""
}

report_failed_command() {
	local status="$1" seconds="$2"
	shift 2
	if command_timed_out "$status"; then
		step_problem "$CURRENT_STEP: $(shell_command "$@") did not finish within $seconds seconds, so it was stopped; run this to try again: $(rerun_command)"
		return 0
	fi
	step_problem "$CURRENT_STEP: $(shell_command "$@") failed with exit status $status; its message, if it printed one, is above"
}

run_limited() {
	local seconds="$1" status=0
	shift
	with_timeout "$seconds" "$@" || status=$?
	[[ $status -eq 0 ]] || report_failed_command "$status" "$seconds" "$@"
	return "$status"
}

# The command stops by itself when the line stays silent, so a slow download gets all the time it needs.
sync_passage_model() {
	local status=0
	wait_for_timed_command "$BINARY" passage-model sync || status=$?
	[[ $status -eq 0 ]] || step_problem "$CURRENT_STEP: $(shell_command "$BINARY" passage-model sync) failed with exit status $status; its message, if it printed one, is above"
	return "$status"
}

run_help_command() {
	run_limited 60 "$@"
}

write_ownserp_help() {
	write_shell_help "$BINARY"
}

claude_entry_field() {
	local name="$1" line
	while IFS= read -r line; do
		if [[ "$line" =~ ^[[:space:]]*${name}:[[:space:]]+(.*[^[:space:]])[[:space:]]*$ ]]; then
			printf '%s\n' "${BASH_REMATCH[1]}"
			return 0
		fi
	done <<<"$2"
}

require_runnable_claude_entry() {
	local entry_command
	entry_command="$(claude_entry_field Command "$1")"
	[[ "$entry_command" == /* ]] || return 0
	[[ ! -f "$entry_command" || ! -x "$entry_command" ]] || return 0
	step_problem "the Claude Code ownserp entry starts $entry_command, which is not an executable file, so Claude Code cannot start the server; the entry was left as it was; to repoint it, run: claude mcp remove ownserp, then: $(rerun_command)"
	return 1
}

claude_entry_description() {
	with_timeout 60 claude mcp get ownserp </dev/null 2>&1
}

describes_claude_entry() {
	local entry_line=$'(^|\n)[[:space:]]*(Type|Command|URL):[[:space:]]'
	[[ "$1" =~ $entry_line ]]
}

warn_about_a_tokenless_claude_entry() {
	local entry_type url authorization_line=$'(^|\n)[[:space:]]*authorization:'
	entry_type="$(claude_entry_field Type "$1")"
	[[ "${entry_type,,}" == http || "${entry_type,,}" == sse ]] || return 0
	[[ ! "${1,,}" =~ $authorization_line ]] || return 0
	url="$(claude_entry_field URL "$1")"
	warn "the Claude Code ownserp entry reaches ${url:-an HTTP server} with no Authorization header, and serve --http refuses every request without a bearer token; create a token with: ownserp token create <name>, set OWNSERP_BEARER_TOKEN to it where Claude Code starts, then replace the entry: claude mcp remove ownserp, then add the entry that this prints: ownserp mcp-config --client claude-code --url ${url:-<URL>}"
}

keep_claude_entry() {
	require_runnable_claude_entry "$1" || return 1
	warn_about_a_tokenless_claude_entry "$1"
	log_line INFO "kept the existing ownserp entry: Claude Code"
}

add_claude_entry() {
	local status=0 entry answer description
	entry="$(jq -cn --arg binary "$BINARY" '{command: $binary, args: ["serve"]}')" || {
		step_problem "$CURRENT_STEP: jq could not build the Claude Code entry"
		return 1
	}
	answer="$(with_timeout 60 claude mcp add-json --scope user ownserp "$entry" </dev/null 2>&1)" || status=$?
	if [[ $status -eq 0 ]]; then
		log_line INFO "added the ownserp MCP entry to Claude Code"
		return 0
	fi
	if command_timed_out "$status"; then
		report_failed_command "$status" 60 claude mcp add-json --scope user ownserp
		return 1
	fi
	if [[ "${answer,,}" == *ownserp*"already exists"* ]]; then
		description="$(claude_entry_description)" || true
		keep_claude_entry "$description"
		return
	fi
	answer="${answer//$'\n'/ }"
	step_problem "$CURRENT_STEP: claude mcp add-json --scope user ownserp failed with exit status $status: ${answer:-it printed no message}"
	return 1
}

claude_config_entry() {
	local file="${CLAUDE_CONFIG_DIR:-$HOME}/.claude.json"
	[[ -f "$file" ]] || return 0
	jq -r '.mcpServers.ownserp // empty | "Type: \(.type // "stdio")\nCommand: \(.command // "")\nURL: \(.url // "")" + (if (.headers // {} | keys | map(ascii_downcase) | any(. == "authorization")) then "\nAuthorization: set" else "" end)' "$file" 2>/dev/null || true
}

register_with_claude_code() {
	local status=0 description
	if ! has_command jq; then
		has_command claude || [[ -f "${CLAUDE_CONFIG_DIR:-$HOME}/.claude.json" ]] || return 0
		step_problem "$CURRENT_STEP: jq is missing, so the Claude Code entry was not checked; $(install_hint jq), then run: $(rerun_command)"
		return 1
	fi
	description="$(claude_config_entry)"
	if [[ -n "$description" ]]; then
		keep_claude_entry "$description"
		return
	fi
	has_command claude || return 0
	description="$(claude_entry_description)" || status=$?
	if command_timed_out "$status"; then
		report_failed_command "$status" 60 claude mcp get ownserp
		return 1
	fi
	if [[ $status -eq 0 ]] || describes_claude_entry "$description"; then
		keep_claude_entry "$description"
		return
	fi
	add_claude_entry
}

codex_folder() {
	absolute_or_default "${CODEX_HOME:-}" "$HOME/.codex"
}

register_with_codex() {
	has_command codex || [[ -d "$(codex_folder)" ]] || return 0
	run_limited 60 "$BINARY" mcp-config --client codex --write --only-if-missing --command "$BINARY"
}

register_with_command_code() {
	[[ -d "$HOME/.commandcode" ]] || return 0
	run_limited 60 "$BINARY" mcp-config --client command-code --write --only-if-missing --command "$BINARY"
}

register_with_ai_tools() {
	local status=0
	register_with_claude_code || status=1
	register_with_codex || status=1
	register_with_command_code || status=1
	return "$status"
}

report_plan() {
	printf 'binary: %s\n' "$BINARY"
	printf 'step: %s\n' 'passage model' 'shell help' 'AI tools'
}

main() {
	parse_args "$@"
	if [[ $CHECK_ONLY -eq 1 ]]; then
		report_plan
		return 0
	fi
	[[ -x "$BINARY" ]] || die "$BINARY is not an installed ownserp; run scripts/install.sh, or pass --binary"
	run_step "passage model" sync_passage_model
	run_step "shell help" write_ownserp_help
	run_step "AI tools" register_with_ai_tools
	if ((${#FAILED_STEPS[@]})); then
		die "these steps did not finish: $(printf '%s, ' "${FAILED_STEPS[@]}" | sed 's/, $//'); fix what is listed above, then run: $(rerun_command)"
	fi
	log_line SUCCESS "this machine is set up"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
	main "$@"
fi
