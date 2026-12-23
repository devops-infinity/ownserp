#!/usr/bin/env bash
set -Eeuo pipefail

CALLER_DIR="$PWD"
REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"
source "$REPO/scripts/tasks/lib.sh"
INSTALL_PROGRAM="ownserp"
source "$REPO/scripts/tasks/install-lib.sh"
require_bash 4.4
shopt -s inherit_errexit

PROFILE="release"
INSTALL_DIR="${HOME:+$HOME/.local/bin}"
SKIP_GATE=0
RUN_DOCTOR=0
FULL_CLEAN=0
KEEP_BUILD=0
PRUNE_ONLY=0
DRY_RUN=0
STALE_DAYS=7
BUILD_LIMIT_GB="$DEFAULT_BUILD_LIMIT_GB"
TARGET_DIR=""

usage() {
	cat <<'USAGE'
Usage: scripts/install.sh reinstall [-- options]

Build OwnSERP and install the binary into your own bin directory.

  --debug           build the debug profile instead of release
  --dist            build the dist profile with cargo auditable, as a release
                    does; scripts/install.sh uses it
  --dir <path>      install into this directory (default ~/.local/bin); a
                    relative path starts from the project folder
  --skip-gate       install without running the gate, scripts/verify.sh, first
  --doctor          run the installed binary's doctor command afterwards
  --full-clean      empty target/ first, so the next build starts cold
  --keep-build      leave target/ alone this run, in the gate too
  --stale-days <n>  drop build data unused for this many days (default 7)
  --build-limit-gb <n|off>
                    then drop the oldest builds until target/ is this many GB
                    (default 60, off to disable)
  --prune-only      drop old build data and exit without building
  --dry-run         show what would be dropped and what would be built, and
                    change nothing
  -h, --help        show this

Every run first drops what target/ no longer needs and says how much that gave
back, unless --keep-build is given: raw coverage files, files of versions older
than the newest release tag, builds that a newer one replaced, builds unused for
--stale-days, and then the oldest builds over the limit. What the next build
reuses is kept, the MSRV build included, so a rebuild stays fast. Nothing is
dropped while cargo works in this project, and it needs neither cargo nor jq. Use
--full-clean to reclaim all of it and pay for one cold build; it wins over
--keep-build. A target folder outside target/ is left alone.

The install folder is checked before the gate and the build. The new binary
is staged beside the old one and must answer --version within 30 seconds
before it replaces the old one. No running server is stopped. The script names
each one that still runs the old program, and with --dist scripts/install.sh
does that.

Environment:
  CARGO_BUILD_TARGET    must be unset, so the binary lands where this looks

Exit codes:
  0    the install or the prune finished
  1    a tool, the gate, the build, or the install failed
  2    the command line was wrong
  130  interrupted
  143  stopped by a termination signal
USAGE
}

parse_args() {
	while [[ $# -gt 0 ]]; do
		case "$1" in
		--debug)
			[[ "$PROFILE" != "dist" ]] || usage_error "choose one of --debug or --dist"
			PROFILE="debug"
			shift
			;;
		--dist)
			[[ "$PROFILE" != "debug" ]] || usage_error "choose one of --debug or --dist"
			PROFILE="dist"
			shift
			;;
		--dir)
			[[ $# -ge 2 ]] || usage_error "--dir needs a path"
			INSTALL_DIR="$2"
			shift 2
			;;
		--skip-gate)
			SKIP_GATE=1
			shift
			;;
		--doctor)
			RUN_DOCTOR=1
			shift
			;;
		--full-clean)
			FULL_CLEAN=1
			shift
			;;
		--keep-build)
			KEEP_BUILD=1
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
		--prune-only)
			PRUNE_ONLY=1
			shift
			;;
		--dry-run)
			DRY_RUN=1
			shift
			;;
		-h | --help)
			usage
			exit 0
			;;
		*)
			usage_error "unknown option: $1"
			;;
		esac
	done
	require_stale_days "$STALE_DAYS"
	STALE_DAYS=$((10#$STALE_DAYS))
	require_build_limit "$BUILD_LIMIT_GB"
	if [[ $FULL_CLEAN -eq 1 && $KEEP_BUILD -eq 1 ]]; then
		warn "--full-clean and --keep-build were both given; --full-clean wins"
	fi
	[[ -n "$INSTALL_DIR" ]] || usage_error "the install directory is empty"
	INSTALL_DIR="$(absolute_path "$INSTALL_DIR" "$CALLER_DIR")"
}

resolve_target_dir() {
	local metadata
	metadata="$(cargo metadata --no-deps --format-version 1)" || die "cargo metadata failed; run it by hand to see why"
	TARGET_DIR="$(jq -r .target_directory <<<"$metadata")" || die "could not read target_directory from the cargo metadata"
	[[ "$TARGET_DIR" == /* ]] || die "cargo reported no usable target directory, got: ${TARGET_DIR:-nothing}"
}

main() {
	local binary gate_build_limit_gb
	local -a clean_flags=()
	parse_args "$@"
	trap 'stop_timed_command; exit 130' INT
	trap 'stop_timed_command; exit 143' TERM
	trap discard_staged_binary EXIT
	if [[ $PRUNE_ONLY -eq 0 ]]; then
		use_pinned_toolchain "$REPO" "builds"
		require_cargo
		require_jq
		if [[ "$PROFILE" == "dist" ]]; then
			require_tool cargo-auditable "run: cargo install --locked cargo-auditable; Cargo.toml sets cargo-auditable = true, so a release builds with cargo auditable"
		fi
		[[ -z "${CARGO_BUILD_TARGET:-}" ]] || die "CARGO_BUILD_TARGET is set, so the binary would not land where this script looks; unset it for a native install"
	fi

	gate_build_limit_gb="$BUILD_LIMIT_GB"
	[[ $DRY_RUN -eq 0 ]] || clean_flags+=(--dry-run)
	if [[ $FULL_CLEAN -eq 1 ]]; then
		clean_build_data "$REPO" --everything "${clean_flags[@]}"
	elif [[ $KEEP_BUILD -eq 0 ]]; then
		clean_build_data "$REPO" --stale-days "$STALE_DAYS" --limit-gb "$BUILD_LIMIT_GB" "${clean_flags[@]}"
	else
		gate_build_limit_gb=off
		log_line INFO "leaving the build directory alone"
	fi

	if [[ $PRUNE_ONLY -eq 1 ]]; then
		[[ $RUN_DOCTOR -eq 0 ]] || warn "--prune-only installs nothing, so --doctor does not run"
		return 0
	fi

	if [[ $DRY_RUN -eq 1 ]]; then
		if [[ "$SKIP_GATE" -eq 0 ]]; then
			log_line INFO "dry run: would run scripts/verify.sh -- --build-limit-gb $gate_build_limit_gb"
		fi
		log_line INFO "dry run: would build the $PROFILE binary and install it into $INSTALL_DIR/ownserp"
		return 0
	fi
	require_install_directory "$INSTALL_DIR"
	resolve_target_dir

	if [[ "$SKIP_GATE" -eq 0 ]]; then
		log_line INFO "running the verification gate"
		"$REPO/scripts/tasks/verify.sh" --build-limit-gb "$gate_build_limit_gb"
	fi

	log_line INFO "building the $PROFILE binary"
	local -a build
	case "$PROFILE" in
	release) build=(cargo build --release --locked --bin ownserp) ;;
	dist) build=(cargo auditable build --profile dist --locked --bin ownserp) ;;
	*) build=(cargo build --locked --bin ownserp) ;;
	esac
	"${build[@]}" || die "the build failed, so $INSTALL_DIR/ownserp was not replaced"
	binary="$TARGET_DIR/$PROFILE/ownserp"

	install_binary "$binary" "$INSTALL_DIR"
	if [[ "$PROFILE" != dist ]]; then
		warn_unless_first_on_path "$INSTALL_DIR"
		list_servers_to_reconnect "$INSTALL_DIR"
	fi

	if [[ "$RUN_DOCTOR" -eq 1 ]]; then
		"$INSTALL_DIR/ownserp" doctor
	fi
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
	main "$@"
fi
