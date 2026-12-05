#!/usr/bin/env bash
set -Eeuo pipefail

CALLER_DIR="$PWD"
REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
source "$REPO/tools/lib.sh"
require_bash 4.4
shopt -s inherit_errexit

INSTALL_DIR="${OWNSERP_INSTALL_DIR:-${HOME:+$HOME/.local/bin}}"
STALE_DAYS="${OWNSERP_STALE_DAYS:-7}"
BUILD_LIMIT_GB="$DEFAULT_BUILD_LIMIT_GB"
CHECK_ONLY=0
PRUNE_ONLY=0
RUN_GATE=0
RUN_SETUP=1
KEEP_BREW=0
HAS_BREW_FORMULA=0
HAS_SETUP_FAILED=0
INSTALL_STAGE=""
INODE_BEFORE_BUILD=""
ORIGINAL_ARGUMENTS=()
PLATFORM=""
ARCH=""

usage() {
	cat <<'USAGE'
Usage: tools/install-local.sh [options]

Build the dist profile from this checkout, as a release does, and install it on
this machine. The platform and the architecture are detected, so a Mac builds
for the Mac and a Linux host builds for Linux. Linux and macOS are supported;
Windows is refused. The script never publishes, never pushes, never starts a
hosted pipeline, and never uses sudo.

  --dir <path>      install into this directory (default ~/.local/bin); a
                    relative path starts from the folder you ran this in
  --gate            run tools/verify.sh before building
  --keep-brew       keep an existing Homebrew ownserp formula on macOS and Linux
  --skip-setup      install the binary and the agent skill only; leave out
                    tools/set-up-machine.sh
  --check           print the detected platform and the plan, then exit
  --dry-run         same as --check
  --prune-only      drop stale build data and exit without building
  --stale-days <n>  drop build data untouched for this many days (default 7)
  --build-limit-gb <n|off>
                    empty the build data with cargo clean when it passes this
                    many GB (default 200, off to disable)
  -h, --help        show this
  -V, --version     show the repository commit this script will build

The build, the pruning of stale data from target/, and the copy are done by
tools/reinstall.sh --dist. An existing Homebrew ownserp formula is removed next,
without a question, only after the new binary is installed, so a failed build
keeps the formula. The agent skill is installed into every client folder under
the home folder, unless ownserp skill auto-install off turned that off.
tools/set-up-machine.sh then downloads the passage model, writes the shell
completions and the manual page, and adds the MCP entry to the AI tools that
miss it. A process started before the install keeps the old build, so restart
it. ownserp doctor runs last. A setup that cannot finish is a warning, and the
last line repeats the command that finishes it.

Environment:
  OWNSERP_INSTALL_DIR   same as --dir
  OWNSERP_STALE_DAYS    same as --stale-days

Example:
  tools/install-local.sh --gate

Exit codes:
  0    the binary is installed; a machine setup that did not finish is a warning
  1    a tool, the gate, the build, or the install failed, or doctor found
       problems after the install
  2    the command line was wrong
  130  the run was interrupted
  143  the run was stopped by a termination signal
USAGE
}

skill_command() {
	shell_command "$INSTALL_DIR/ownserp" skill install --to auto --if-enabled
}

setup_command() {
	shell_command "$REPO/tools/set-up-machine.sh" --binary "$INSTALL_DIR/ownserp"
}

doctor_command() {
	shell_command "$INSTALL_DIR/ownserp" doctor
}

finishing_steps() {
	local steps
	steps="$(skill_command)"
	[[ $RUN_SETUP -eq 0 ]] || steps+=", then $(setup_command)"
	printf '%s, then %s\n' "$steps" "$(doctor_command)"
}

installed_inode() {
	local listing inode
	listing="$(ls -di -- "$INSTALL_DIR/ownserp" 2>/dev/null)" || return 0
	read -r inode _ <<<"$listing"
	printf '%s\n' "$inode"
}

binary_was_replaced() {
	[[ -e "$INSTALL_DIR/ownserp" && "$(installed_inode)" != "$INODE_BEFORE_BUILD" ]]
}

unfinished_install_report() {
	printf 'interrupted during: %s; the install did not finish; run: %s\n' "$INSTALL_STAGE" "$(shell_command "$REPO/tools/install-local.sh" "${ORIGINAL_ARGUMENTS[@]}")"
}

interruption_report() {
	local remaining
	case "$INSTALL_STAGE" in
	"")
		printf 'interrupted\n'
		return 0
		;;
	prune)
		unfinished_install_report
		return 0
		;;
	build)
		if ! binary_was_replaced; then
			unfinished_install_report
			return 0
		fi
		remaining="$(finishing_steps)"
		[[ "$(brew_plan)" != remove ]] || remaining="brew uninstall ownserp, then $remaining"
		;;
	"Homebrew removal") remaining="brew uninstall ownserp, then $(finishing_steps)" ;;
	"agent skill") remaining="$(finishing_steps)" ;;
	"machine setup") remaining="$(setup_command), then $(doctor_command)" ;;
	*)
		remaining="$(doctor_command)"
		[[ $HAS_SETUP_FAILED -eq 0 ]] || remaining="$(setup_command), then $remaining"
		;;
	esac
	printf 'interrupted during: %s; the binary is installed at %s, but the install did not finish; run: %s\n' "$INSTALL_STAGE" "$INSTALL_DIR/ownserp" "$remaining"
}

on_signal() {
	stop_timed_command
	log_line WARNING "$(interruption_report)"
	exit "$1"
}

repeat_unfinished_setup() {
	[[ $HAS_SETUP_FAILED -eq 0 ]] || warn "the binary is installed, but the machine setup did not finish; run: $(setup_command)"
}

parse_args() {
	while [[ $# -gt 0 ]]; do
		case "$1" in
		--dir)
			[[ $# -ge 2 && -n "$2" ]] || usage_error "--dir needs a path"
			INSTALL_DIR="$2"
			shift 2
			;;
		--gate)
			RUN_GATE=1
			shift
			;;
		--keep-brew)
			KEEP_BREW=1
			shift
			;;
		--skip-setup)
			RUN_SETUP=0
			shift
			;;
		--check | --dry-run)
			CHECK_ONLY=1
			shift
			;;
		--prune-only)
			PRUNE_ONLY=1
			shift
			;;
		--stale-days)
			[[ $# -ge 2 ]] || usage_error "--stale-days needs a day count"
			STALE_DAYS="$2"
			shift 2
			;;
		--build-limit-gb)
			[[ $# -ge 2 ]] || usage_error "--build-limit-gb needs a whole number of gigabytes or off"
			BUILD_LIMIT_GB="$2"
			shift 2
			;;
		-h | --help)
			usage
			exit 0
			;;
		-V | --version)
			printf 'install-local.sh (OwnSERP %s)\n' "$(repository_version)"
			exit 0
			;;
		*)
			usage_error "unknown option: $1"
			;;
		esac
	done
	require_stale_days "$STALE_DAYS"
	require_build_limit "$BUILD_LIMIT_GB"
	[[ -n "$INSTALL_DIR" ]] || usage_error "the install directory is empty; HOME is unset, so pass --dir"
	INSTALL_DIR="$(absolute_path "$INSTALL_DIR" "$CALLER_DIR")"
}

repository_version() {
	git -C "$REPO" describe --tags --always --dirty 2>/dev/null || printf 'unknown\n'
}

detect_brew_formula() {
	if command -v brew >/dev/null 2>&1 && brew list --formula ownserp >/dev/null 2>&1; then
		HAS_BREW_FORMULA=1
	fi
}

brew_plan() {
	if [[ $PRUNE_ONLY -eq 1 || $HAS_BREW_FORMULA -eq 0 ]]; then
		printf 'none\n'
	elif [[ $KEEP_BREW -eq 1 ]]; then
		printf 'keep\n'
	else
		printf 'remove\n'
	fi
}

report_plan() {
	local action="build and install" gate="skipped" setup="tools/set-up-machine.sh" toolchain
	[[ $RUN_SETUP -eq 1 && $PRUNE_ONLY -eq 0 ]] || setup="skipped"
	if [[ $PRUNE_ONLY -eq 1 ]]; then
		action="prune stale build data only"
	elif [[ $RUN_GATE -eq 1 ]]; then
		gate="tools/verify.sh"
	fi
	toolchain="$(host_target 2>/dev/null)" || toolchain="missing"
	printf 'platform: %s\narchitecture: %s\ntoolchain: %s\nprofile: dist\ninstall_dir: %s\naction: %s\ngate: %s\nsetup: %s\nbrew: %s\nstale_days: %s\n' \
		"$PLATFORM" "$ARCH" "$toolchain" "$INSTALL_DIR" "$action" "$gate" "$setup" "$(brew_plan)" "$STALE_DAYS"
}

warn_toolchain_mismatch() {
	local host expected_os
	host="$(host_target 2>/dev/null)" || return 0
	[[ -n "$host" ]] || return 0
	case "$PLATFORM" in
	macos) expected_os="apple-darwin" ;;
	*) expected_os="linux" ;;
	esac
	if [[ "$host" != "$ARCH"-*"$expected_os"* ]]; then
		warn "the Rust toolchain builds for $host, but this machine is $PLATFORM ($ARCH); install the native toolchain with rustup to build a native binary"
	fi
}

remove_brew_formula() {
	local brew_status=0 next_steps
	next_steps="$(finishing_steps)"
	case "$(brew_plan)" in
	none) return 0 ;;
	keep)
		log_line INFO "keeping the Homebrew ownserp formula"
		return 0
		;;
	esac
	log_line INFO "removing the Homebrew ownserp formula"
	with_timeout 300 brew uninstall ownserp || brew_status=$?
	if command_timed_out "$brew_status"; then
		die "the binary is installed at $INSTALL_DIR/ownserp, but brew uninstall ownserp did not finish within 300 seconds; run brew uninstall ownserp by hand, then run: $next_steps"
	fi
	[[ $brew_status -eq 0 ]] ||
		die "the binary is installed at $INSTALL_DIR/ownserp, but Homebrew could not remove its ownserp formula; run brew uninstall ownserp, then run: $next_steps"
	hash -r
}

install_agent_skill() {
	local status=0
	"$INSTALL_DIR/ownserp" skill install --to auto --if-enabled || status=$?
	[[ $status -ne 0 ]] || return 0
	warn "the binary is installed at $INSTALL_DIR/ownserp, but the agent skill was not installed for every client (exit $status); fix what is listed above, then run: $(skill_command)"
}

set_up_this_machine() {
	if [[ $RUN_SETUP -eq 0 ]]; then
		log_line INFO "--skip-setup was given; set the machine up later with: $(setup_command)"
		return 0
	fi
	"$REPO/tools/set-up-machine.sh" --binary "$INSTALL_DIR/ownserp" || {
		HAS_SETUP_FAILED=1
		warn "the binary is installed, but the machine setup did not finish; fix what is listed above, then run: $(setup_command)"
	}
}

run_installed_doctor() {
	local binary="$INSTALL_DIR/ownserp" status=0
	with_timeout 120 "$binary" doctor || status=$?
	local installed="the install succeeded and the binary is at $binary, but ownserp doctor"
	case "$status" in
	0) return 0 ;;
	3) die "$installed found no usable API key, missing or rejected (doctor exit 3); store one with: printf '%s' \"\$SERPER_API_KEY\" | $binary config set-api-key, or export SERPER_API_KEY, then run: $binary doctor" ;;
	5) die "$installed got no good answer from api.serper.dev (doctor exit 5); check the network, then run: $binary doctor" ;;
	124 | 137) die "$installed did not finish within 120 seconds; run: $binary doctor, and fix what it stops on" ;;
	*) die "$installed found problems (doctor exit $status); fix what it lists above, then run: $binary doctor" ;;
	esac
}

main() {
	ORIGINAL_ARGUMENTS=("$@")
	parse_args "$@"
	PLATFORM="$(host_platform)"
	ARCH="$(host_arch)"
	detect_brew_formula
	cd "$REPO"
	use_pinned_toolchain "$REPO" "builds"
	if [[ $CHECK_ONLY -eq 1 ]]; then
		report_plan
		warn_toolchain_mismatch
		return 0
	fi

	local -a reinstall=("$REPO/tools/reinstall.sh" --dist --dir "$INSTALL_DIR" --stale-days "$STALE_DAYS" --build-limit-gb "$BUILD_LIMIT_GB")
	if [[ $PRUNE_ONLY -eq 1 ]]; then
		[[ $RUN_GATE -eq 0 ]] || warn "--prune-only builds nothing, so --gate does not run; run tools/verify.sh for the gate"
		INSTALL_STAGE="prune"
		"${reinstall[@]}" --prune-only
		INSTALL_STAGE=""
		return 0
	fi
	[[ $RUN_GATE -eq 1 ]] || reinstall+=(--skip-gate)
	warn_toolchain_mismatch
	INODE_BEFORE_BUILD="$(installed_inode)"
	INSTALL_STAGE="build"
	"${reinstall[@]}"
	INSTALL_STAGE="Homebrew removal"
	remove_brew_formula
	warn_unless_first_on_path "$INSTALL_DIR"
	INSTALL_STAGE="agent skill"
	install_agent_skill
	INSTALL_STAGE="machine setup"
	set_up_this_machine
	INSTALL_STAGE="doctor"
	run_installed_doctor
	INSTALL_STAGE=""
	[[ $HAS_SETUP_FAILED -eq 1 ]] || log_line SUCCESS "install-local.sh finished"
}

trap repeat_unfinished_setup EXIT
trap 'on_signal 130' INT
trap 'on_signal 143' TERM

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
	main "$@"
fi
