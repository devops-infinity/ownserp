#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$REPO/scripts/tasks/lib.sh"
require_bash 4.4
shopt -s inherit_errexit

BINARY="${HOME:+$HOME/.local/bin/ownserp}"
CHECK_ONLY=0
FAILED_STEPS=()
OLD_PROCESSES=()
readonly SERVER_STOP_TRIES=50
CURRENT_STEP=""
STEP_HAS_REASON=0
STAGED_FILE=""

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
holds an absolute path. jq is needed.

Example:
  scripts/setup.sh machine

Exit codes:
  0    every step finished or was not needed
  1    one or more steps did not finish, each is named; or HOME is unset, jq is
       missing, or there is no installed binary
  2    the command line was wrong
  130  the run was interrupted
  143  the run was stopped by a termination signal
USAGE
}

discard_staged_file() {
	[[ -z "$STAGED_FILE" ]] || rm -f -- "$STAGED_FILE"
	STAGED_FILE=""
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

absolute_or_default() {
	local value="$1" fallback="$2"
	[[ "$value" == /* ]] || value="$fallback"
	printf '%s\n' "$value"
}

data_home() {
	absolute_or_default "${XDG_DATA_HOME:-}" "$HOME/.local/share"
}

config_home() {
	absolute_or_default "${XDG_CONFIG_HOME:-}" "$HOME/.config"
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

write_output_of() {
	local target="$1" directory name
	shift
	directory="$(dirname -- "$target")"
	name="${target##*/}"
	mkdir -p -- "$directory" || return 1
	find "$directory/" -maxdepth 1 -type f -name ".$name.new.??????" -mmin +60 -delete 2>/dev/null || true
	STAGED_FILE="$(mktemp "$directory/.$name.new.XXXXXX")" || return 1
	if ! { run_limited 60 "$@" >"$STAGED_FILE" && chmod 0644 "$STAGED_FILE" && mv -f -- "$STAGED_FILE" "$target"; }; then
		discard_staged_file
		step_problem "$CURRENT_STEP: $target was not written from $(shell_command "$@")"
		return 1
	fi
	STAGED_FILE=""
	log_line INFO "wrote $target"
}

zsh_completion_directory() {
	local brew_prefix=""
	if has_command brew; then
		brew_prefix="$(brew --prefix 2>/dev/null || true)"
	fi
	if [[ -n "$brew_prefix" && -w "$brew_prefix/share/zsh/site-functions" ]]; then
		printf '%s/share/zsh/site-functions\n' "$brew_prefix"
		return 0
	fi
	printf '%s/zsh/site-functions\n' "$(data_home)"
}

write_shell_help() {
	local zsh_directory
	write_output_of "$(data_home)/bash-completion/completions/ownserp" "$BINARY" completions bash || return 1
	if has_command zsh; then
		zsh_directory="$(zsh_completion_directory)"
		write_output_of "$zsh_directory/_ownserp" "$BINARY" completions zsh || return 1
		[[ "$zsh_directory" != "$(data_home)/zsh/site-functions" ]] ||
			log_line INFO "for zsh completions, add this line to ~/.zshrc before compinit: fpath=($(shell_command "$zsh_directory") \$fpath)"
	fi
	if has_command fish; then
		write_output_of "$(config_home)/fish/completions/ownserp.fish" "$BINARY" completions fish || return 1
	fi
	write_output_of "$(data_home)/man/man1/ownserp.1" "$BINARY" man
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

elapsed_secs() {
	local elapsed
	elapsed="$(ps -o etime= -p "$1" 2>/dev/null || true)"
	elapsed="${elapsed//[[:space:]]/}"
	[[ "$elapsed" =~ ^(([0-9]+)-)?(([0-9]+):)?([0-9]+):([0-9]+)$ ]] || return 1
	printf '%s\n' "$((10#${BASH_REMATCH[2]:-0} * 86400 + 10#${BASH_REMATCH[4]:-0} * 3600 + 10#${BASH_REMATCH[5]} * 60 + 10#${BASH_REMATCH[6]}))"
}

modified_secs() {
	local seconds
	seconds="$(stat -c %Y "$1" 2>/dev/null || true)"
	[[ "$seconds" =~ ^[0-9]+$ ]] || seconds="$(stat -f %m "$1" 2>/dev/null || true)"
	[[ "$seconds" =~ ^[0-9]+$ ]] || return 1
	printf '%s\n' "$seconds"
}

started_before_install() {
	local elapsed installed_at
	elapsed="$(elapsed_secs "$1")" || return 0
	installed_at="$(modified_secs "$BINARY")" || return 0
	(($(date +%s) - elapsed < installed_at))
}

runs_the_replaced_binary() {
	local process_id="$1" program
	if [[ -d "/proc/$process_id" ]]; then
		program="$(readlink "/proc/$process_id/exe" 2>/dev/null || true)"
		[[ "$program" == *" (deleted)" && "${program% (deleted)}" -ef "$BINARY" ]]
		return
	fi
	program="$(ps -o comm= -p "$process_id" 2>/dev/null || true)"
	[[ "$program" == /* && "$program" -ef "$BINARY" ]] && started_before_install "$process_id"
}

processes_on_the_replaced_binary() {
	local process_id
	while IFS= read -r process_id; do
		[[ -n "$process_id" ]] || continue
		if runs_the_replaced_binary "$process_id"; then
			printf '%s\n' "$process_id"
		fi
	done < <(pgrep -x ownserp || true)
}

report_running_servers() {
	local subject pronoun label listed
	has_command pgrep || return 0
	mapfile -t OLD_PROCESSES < <(processes_on_the_replaced_binary)
	((${#OLD_PROCESSES[@]})) || return 0
	subject="${#OLD_PROCESSES[@]} running ownserp processes still run the build they started with"
	pronoun="them"
	label="process IDs"
	if ((${#OLD_PROCESSES[@]} == 1)); then
		subject="1 running ownserp process still runs the build it started with"
		pronoun="it"
		label="process ID"
	fi
	listed="$(printf '%s, ' "${OLD_PROCESSES[@]}")"
	warn "$subject; reconnect or restart $pronoun to use this one ($label ${listed%, })"
}

is_own_server() {
	local arguments owner
	arguments="$(ps -o args= -p "$1" 2>/dev/null || true)"
	[[ "$arguments" =~ (^|/)ownserp[[:space:]]+serve([[:space:]]|$) ]] || return 1
	owner="$(ps -o uid= -p "$1" 2>/dev/null || true)"
	[[ "${owner//[[:space:]]/}" == "$EUID" ]]
}

stop_old_servers() {
	local process_id waited listed label
	local -a stopping=() running=() stopped=()
	for process_id in "${OLD_PROCESSES[@]}"; do
		is_own_server "$process_id" || continue
		kill -TERM "$process_id" 2>/dev/null && stopping+=("$process_id")
	done
	((${#stopping[@]})) || return 0
	for ((waited = 0; waited < SERVER_STOP_TRIES; waited++)); do
		running=()
		for process_id in "${stopping[@]}"; do
			kill -0 "$process_id" 2>/dev/null && running+=("$process_id")
		done
		((${#running[@]})) || break
		sleep 0.1 2>/dev/null || true
	done
	for process_id in "${stopping[@]}"; do
		[[ " ${running[*]} " == *" $process_id "* ]] || stopped+=("$process_id")
	done
	if ((${#stopped[@]})); then
		listed="$(printf '%s, ' "${stopped[@]}")"
		label="process IDs"
		((${#stopped[@]} == 1)) && label="process ID"
		log_line SUCCESS "stopped the old ownserp servers ($label ${listed%, }); a client starts this build on its next call, or after its session restarts when it does not start servers again"
	fi
	if ((${#running[@]})); then
		listed="$(printf '%s, ' "${running[@]}")"
		warn "these old ownserp servers did not stop within 5 seconds: ${listed%, }; stop them by hand"
	fi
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
	require_jq
	[[ -x "$BINARY" ]] || die "$BINARY is not an installed ownserp; run scripts/install.sh, or pass --binary"
	run_step "passage model" sync_passage_model
	run_step "shell help" write_shell_help
	run_step "AI tools" register_with_ai_tools
	report_running_servers
	stop_old_servers
	if ((${#FAILED_STEPS[@]})); then
		die "these steps did not finish: $(printf '%s, ' "${FAILED_STEPS[@]}" | sed 's/, $//'); fix what is listed above, then run: $(rerun_command)"
	fi
	log_line SUCCESS "this machine is set up"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
	main "$@"
fi
