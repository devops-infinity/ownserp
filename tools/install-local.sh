#!/usr/bin/env bash
set -Eeuo pipefail

CALLER_DIR="$PWD"
REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
source "$REPO/tools/lib.sh"
require_bash 4.4
shopt -s inherit_errexit

INSTALL_DIR="${OWNSERP_INSTALL_DIR:-${HOME:+$HOME/.local/bin}}"
STALE_DAYS="${OWNSERP_STALE_DAYS:-7}"
CHECK_ONLY=0
PRUNE_ONLY=0
RUN_GATE=0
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
  --check           print the detected platform and the plan, then exit
  --dry-run         same as --check
  --prune-only      drop stale build data and exit without building
  --stale-days <n>  drop build data untouched for this many days (default 7)
  -h, --help        show this
  -V, --version     show the repository commit this script will build

The build, the pruning of stale data from target/, and the copy are done by
tools/reinstall.sh --dist. The agent skill is installed next with ownserp skill
install, which keeps a skill file that holds other content, and ownserp doctor
runs last.

Environment:
  OWNSERP_INSTALL_DIR   same as --dir
  OWNSERP_STALE_DAYS    same as --stale-days

Example:
  tools/install-local.sh --gate

Exit codes:
  0    the install finished
  1    a tool, the gate, the build, or the install failed, or doctor found
       problems after the install
  2    the command line was wrong
  130  the run was interrupted
  143  the run was stopped by a termination signal
USAGE
}

on_signal() {
	log_line WARNING "interrupted"
	trap - INT TERM
	kill -s "$1" "$$"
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
	[[ -n "$INSTALL_DIR" ]] || usage_error "the install directory is empty; HOME is unset, so pass --dir"
	case "$INSTALL_DIR" in
	/*) ;;
	*) INSTALL_DIR="$CALLER_DIR/$INSTALL_DIR" ;;
	esac
}

repository_version() {
	git -C "$REPO" describe --tags --always --dirty 2>/dev/null || printf 'unknown\n'
}

report_plan() {
	local action="build and install" gate="skipped" toolchain
	if [[ $PRUNE_ONLY -eq 1 ]]; then
		action="prune stale build data only"
	elif [[ $RUN_GATE -eq 1 ]]; then
		gate="tools/verify.sh"
	fi
	toolchain="$(host_target 2>/dev/null)" || toolchain="missing"
	printf 'platform: %s\narchitecture: %s\ntoolchain: %s\nprofile: dist\ninstall_dir: %s\naction: %s\ngate: %s\nstale_days: %s\n' \
		"$PLATFORM" "$ARCH" "$toolchain" "$INSTALL_DIR" "$action" "$gate" "$STALE_DAYS"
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

install_agent_skill() {
	local binary="$INSTALL_DIR/ownserp" status=0
	"$binary" skill install || status=$?
	[[ $status -ne 0 ]] || return 0
	warn "the binary is installed at $binary, but the agent skill was not installed (exit $status); read the reason above. To replace a skill file that holds other content, run: $binary skill install --force"
}

run_installed_doctor() {
	local binary="$INSTALL_DIR/ownserp" status=0 runner
	local -a doctor=("$binary" doctor)
	for runner in timeout gtimeout; do
		if command -v "$runner" >/dev/null 2>&1; then
			doctor=("$runner" --kill-after=10s 120s "${doctor[@]}")
			break
		fi
	done
	"${doctor[@]}" || status=$?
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
	parse_args "$@"
	PLATFORM="$(host_platform)"
	ARCH="$(host_arch)"
	cd "$REPO"
	use_pinned_toolchain "$REPO" "builds"
	if [[ $CHECK_ONLY -eq 1 ]]; then
		report_plan
		warn_toolchain_mismatch
		return 0
	fi

	local -a reinstall=("$REPO/tools/reinstall.sh" --dist --dir "$INSTALL_DIR" --stale-days "$STALE_DAYS")
	if [[ $PRUNE_ONLY -eq 1 ]]; then
		[[ $RUN_GATE -eq 0 ]] || warn "--prune-only builds nothing, so --gate does not run; run tools/verify.sh for the gate"
		"${reinstall[@]}" --prune-only
		return 0
	fi
	[[ $RUN_GATE -eq 1 ]] || reinstall+=(--skip-gate)
	warn_toolchain_mismatch
	"${reinstall[@]}"
	install_agent_skill
	run_installed_doctor
	log_line SUCCESS "install-local.sh finished"
}

trap 'on_signal INT' INT
trap 'on_signal TERM' TERM

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
	main "$@"
fi
