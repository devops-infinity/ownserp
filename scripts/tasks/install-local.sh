#!/usr/bin/env bash
set -Eeuo pipefail

CALLER_DIR="$PWD"
REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$REPO/scripts/tasks/lib.sh"
INSTALL_PROGRAM="ownserp"
RELEASES_URL="https://github.com/devops-infinity/ownserp/releases"
source "$REPO/scripts/tasks/install-lib.sh"
use_newer_bash "${BASH_SOURCE[0]}" "$@"
require_bash 4.4
shopt -s inherit_errexit

INSTALL_DIR="${HOME:+$HOME/.local/bin}"
STALE_DAYS=7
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
RELEASE_FOLDER=""
ORIGINAL_ARGUMENTS=()

usage() {
	cat <<'USAGE'
Usage: scripts/install.sh [-- options]

Install OwnSERP on this machine. The system, the CPU, and the C library are
detected. With Rust, a C compiler, cargo-auditable, and jq, the dist profile is
built from this checkout, as a release does it. Without one of them, the
released file for this machine is downloaded, checked against its signature and
checksum, and installed. Linux and macOS are supported; on Windows the script
names the command that installs OwnSERP there. The script never publishes,
never pushes, never starts a hosted pipeline, and never uses sudo.

  --dir <path>      install into this directory (default ~/.local/bin); a
                    relative path starts from the project folder
  --gate            run the gate, scripts/verify.sh, before building
  --keep-brew       keep an existing Homebrew ownserp formula on macOS and Linux
  --skip-setup      install the binary and the agent skill only; leave out
                    scripts/setup.sh machine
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
scripts/tasks/reinstall.sh --dist. The new program must start before it replaces
the old one, and the old one comes back when it does not. An existing Homebrew
ownserp formula is removed next, without a question, only after the new binary is
installed, so a failed build keeps the formula. The agent skill is installed into every client folder under
the home folder, unless ownserp skill auto-install off turned that off.
scripts/setup.sh machine then downloads the passage model, writes the shell
completions and the manual page, and adds the MCP entry to the AI tools that
miss it. No running server is stopped: the script names each one that still runs
the old program, and how to load the new one. ownserp doctor runs last, and a
missing API key is a warning, because a first install has none. A setup that
cannot finish is a warning, and the last line repeats the command that finishes
it.

Example:
  scripts/install.sh -- --gate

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
	shell_command "$REPO/scripts/setup.sh" machine -- --binary "$INSTALL_DIR/ownserp"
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
	local -a rerun=("$REPO/scripts/install.sh")
	((${#ORIGINAL_ARGUMENTS[@]} == 0)) || rerun+=(-- "${ORIGINAL_ARGUMENTS[@]}")
	printf 'interrupted during: %s; the install did not finish; run: %s\n' "$INSTALL_STAGE" "$(shell_command "${rerun[@]}")"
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
	build | download)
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
	discard_staged_binary
	[[ -z "$RELEASE_FOLDER" ]] || rm -rf -- "$RELEASE_FOLDER"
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
	# Without this, Homebrew leaves a usage report running in the background, which outlives a short check.
	if command -v brew >/dev/null 2>&1 && HOMEBREW_NO_ANALYTICS=1 brew list --formula ownserp >/dev/null 2>&1; then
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
	local action="build and install" gate="skipped" setup="scripts/setup.sh machine" toolchain
	[[ $RUN_SETUP -eq 1 && $PRUNE_ONLY -eq 0 ]] || setup="skipped"
	if [[ $PRUNE_ONLY -eq 1 ]]; then
		action="prune stale build data only"
	elif [[ "$INSTALL_WAY" == release ]]; then
		action="download and install $INSTALL_VERSION for $INSTALL_TARGET"
	elif [[ $RUN_GATE -eq 1 ]]; then
		gate="scripts/verify.sh"
	fi
	toolchain="$(RUSTUP_AUTO_INSTALL=0 host_target 2>/dev/null)" || toolchain="missing"
	printf 'platform: %s\narchitecture: %s\nlibc: %s\ntoolchain: %s\nprofile: dist\ninstalled: %s\ninstall_dir: %s\naction: %s\ngate: %s\nsetup: %s\nbrew: %s\nstale_days: %s\n' \
		"$MACHINE_SYSTEM" "$MACHINE_ARCH" "${MACHINE_LIBC:-none}${MACHINE_LIBC_VERSION:+ $MACHINE_LIBC_VERSION}" "$toolchain" \
		"${INSTALLED_VERSION:-none}" "$INSTALL_DIR" "$action" "$gate" "$setup" "$(brew_plan)" "$STALE_DAYS"
}

install_the_release() {
	[[ $RUN_GATE -eq 0 ]] || warn "nothing is built, so --gate does not run"
	RELEASE_FOLDER="$(mktemp -d "${DEVKIT_TMP:-${TMPDIR:-/tmp}}/ownserp-release.XXXXXX")" || die "could not make a temporary folder"
	install_released_file "$REPO" "$INSTALL_DIR" "$RELEASE_FOLDER"
}

install_this_checkout() {
	local -a reinstall=("$REPO/scripts/tasks/reinstall.sh" --dist --dir "$INSTALL_DIR" --stale-days "$STALE_DAYS" --build-limit-gb "$BUILD_LIMIT_GB")
	[[ $RUN_GATE -eq 1 ]] || reinstall+=(--skip-gate)
	[[ "$BUILD_RUST" != *"rustup installs first"* ]] || rustup toolchain install >&2 ||
		die "rustup could not install the Rust version that rust-toolchain.toml names, so $INSTALL_DIR/ownserp was left as it was; check the network, then run this again"
	"$BASH" "${reinstall[@]}"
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
	"$BASH" "$REPO/scripts/tasks/set-up-machine.sh" --binary "$INSTALL_DIR/ownserp" || {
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
	3) warn "$installed found no usable API key, missing or rejected (doctor exit 3); store one with: printf '%s' \"\$SERPER_API_KEY\" | $binary config set-api-key, or export SERPER_API_KEY, then run: $binary doctor" ;;
	5) die "$installed got no good answer from api.serper.dev (doctor exit 5); check the network, then run: $binary doctor" ;;
	124 | 137) die "$installed did not finish within 120 seconds; run: $binary doctor, and fix what it stops on" ;;
	*) die "$installed found problems (doctor exit $status); fix what it lists above, then run: $binary doctor" ;;
	esac
}

main() {
	ORIGINAL_ARGUMENTS=("$@")
	parse_args "$@"
	detect_machine
	if [[ "$MACHINE_SYSTEM" == windows ]]; then
		die "Windows is not supported by this script; install the released OwnSERP with: npm install -g @devops-infinity/ownserp, or in PowerShell with: irm $RELEASES_URL/latest/download/ownserp-installer.ps1 | iex"
	fi
	detect_brew_formula
	cd "$REPO"
	if [[ $PRUNE_ONLY -eq 1 && $CHECK_ONLY -eq 0 ]]; then
		[[ $RUN_GATE -eq 0 ]] || warn "--prune-only builds nothing, so --gate does not run; run scripts/verify.sh for the gate"
		INSTALL_STAGE="prune"
		"$BASH" "$REPO/scripts/tasks/reinstall.sh" --dist --dir "$INSTALL_DIR" --stale-days "$STALE_DAYS" --build-limit-gb "$BUILD_LIMIT_GB" --prune-only
		INSTALL_STAGE=""
		return 0
	fi
	find_build_problem "$REPO" cargo cc cargo-auditable jq
	[[ $PRUNE_ONLY -eq 1 ]] || plan_install "$REPO" "$INSTALL_DIR"
	if [[ $CHECK_ONLY -eq 1 ]]; then
		report_plan
		return 0
	fi
	INODE_BEFORE_BUILD="$(installed_inode)"
	if [[ "$INSTALL_WAY" == build ]]; then
		INSTALL_STAGE="build"
		install_this_checkout
	else
		INSTALL_STAGE="download"
		install_the_release
	fi
	INSTALL_STAGE="Homebrew removal"
	remove_brew_formula
	warn_unless_first_on_path "$INSTALL_DIR"
	INSTALL_STAGE="agent skill"
	install_agent_skill
	INSTALL_STAGE="machine setup"
	set_up_this_machine
	INSTALL_STAGE="doctor"
	list_servers_to_reconnect "$INSTALL_DIR"
	run_installed_doctor
	INSTALL_STAGE=""
	[[ $HAS_SETUP_FAILED -eq 1 ]] || log_line SUCCESS "the install finished"
}

trap repeat_unfinished_setup EXIT
trap 'on_signal 130' INT
trap 'on_signal 143' TERM

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
	main "$@"
fi
