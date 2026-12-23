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
KEEP_INCREMENTAL=8
TARGET_DIR=""
BUILD_DIR=""
STALE_HASHES=""
REMOVED_COUNT=0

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
  --stale-days <n>  drop unused build data older than this (default 7)
  --build-limit-gb <n|off>
                    empty the build data with cargo clean when it passes this
                    many GB (default 200, off to disable)
  --prune-only      drop stale build data and exit without building
  --dry-run         show what would be dropped and what would be built, and
                    change nothing
  -h, --help        show this

Every run drops stale and orphaned build data from the cargo target directory
and says how much it reclaimed, unless --keep-build is given. The caches the next build
reuses are kept, so a rebuild stays fast. A toolchain counts as stale only when none of
its build data changed within --stale-days, so the MSRV build the gate needs is kept.
The prune is skipped while a cargo process runs, and it needs neither cargo nor jq. Use
--full-clean to reclaim all of it and pay for one cold build; it wins over --keep-build.

When the build data in the repository, target/ plus a build folder set with
CARGO_BUILD_BUILD_DIR, passes the --build-limit-gb limit, it is emptied with
cargo clean first. A build folder outside the repository is only cleaned when
CARGO_BUILD_BUILD_DIR holds {workspace-path-hash} or {workspace-root}.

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

if [[ "$(stat -f '%m' . 2>/dev/null)" =~ ^[0-9]+$ ]]; then
	mtimes() { stat -f '%Fm %N' "$@"; }
elif [[ "$(stat -c '%.9Y' . 2>/dev/null)" =~ ^[0-9] ]]; then
	mtimes() { stat -c '%.9Y %n' "$@"; }
else
	mtimes() { stat -c '%Y %n' "$@"; }
fi

human_kb() {
	awk -v kb="${1:-0}" 'BEGIN {
		split("KB MB GB TB", unit, " ")
		i = 1
		while (kb >= 1024 && i < 4) {
			kb /= 1024
			i++
		}
		if (i == 1) {
			printf "%d %s\n", kb, unit[i]
		} else {
			printf "%.1f %s\n", kb, unit[i]
		}
	}'
}

prune_target_dir() {
	absolute_path "${CARGO_TARGET_DIR:-${CARGO_BUILD_TARGET_DIR:-$REPO/target}}" "$REPO"
}

resolve_target_dir() {
	local metadata
	metadata="$(cargo metadata --no-deps --format-version 1)" || die "cargo metadata failed; run it by hand to see why"
	TARGET_DIR="$(jq -r .target_directory <<<"$metadata")" || die "could not read target_directory from the cargo metadata"
	[[ "$TARGET_DIR" == /* ]] || die "cargo reported no usable target directory, got: ${TARGET_DIR:-nothing}"
}

resolve_build_dir() {
	local resolved_repository
	[[ -d "$TARGET_DIR" ]] || return 1
	if [[ -L "$TARGET_DIR" ]]; then
		warn "the target directory is a link, so it is left alone"
		return 1
	fi
	resolved_repository="$(cd -- "$REPO" && pwd -P)" || return 1
	BUILD_DIR="$(cd -- "$TARGET_DIR" && pwd -P)" || return 1
	case "$BUILD_DIR" in
	"$resolved_repository"/*) return 0 ;;
	esac
	warn "the build directory sits outside $REPO, so it is left alone"
	BUILD_DIR=""
	return 1
}

inside_build_dir() {
	local path="$1" resolved_path
	[[ -n "$BUILD_DIR" && "$path" == /* ]] || return 1
	[[ -d "$path" && ! -L "$path" ]] || return 1
	resolved_path="$(cd -- "$path" 2>/dev/null && pwd -P)" || return 1
	case "$resolved_path" in
	"$BUILD_DIR" | "$BUILD_DIR"/*) return 0 ;;
	esac
	return 1
}

remove_path() {
	local path="$1"
	[[ -n "$path" ]] || return 0
	if [[ "$path" != /* || "$path" == *..* ]]; then
		warn "refused to remove $path"
		return 0
	fi
	[[ -e "$path" || -L "$path" ]] || return 0
	if ! inside_build_dir "$(dirname -- "$path")"; then
		warn "refused to remove $path"
		return 0
	fi
	REMOVED_COUNT=$((REMOVED_COUNT + 1))
	if [[ $DRY_RUN -eq 1 ]]; then
		log_line INFO "would remove ${path#"$BUILD_DIR"/}"
		return 0
	fi
	rm -rf -- "$path" || warn "could not remove $path"
}

newest_mtime() {
	local dir="$1" newest=0 stamp line
	while IFS= read -r line; do
		stamp="${line%% *}"
		stamp="${stamp%%.*}"
		[[ "$stamp" =~ ^[0-9]+$ ]] || continue
		if [[ $stamp -gt $newest ]]; then
			newest=$stamp
		fi
	done < <(mtimes "$dir" "$dir"/* 2>/dev/null)
	printf '%s\n' "$newest"
}

add_stale_hashes() {
	[[ -n "$1" ]] || return 0
	STALE_HASHES="$(printf '%s\n%s\n' "$STALE_HASHES" "$1")"
}

prune_stale_dirs() {
	local active="$BUILD_DIR/$PROFILE" cutoff entry touched
	cutoff=$(($(date +%s) - STALE_DAYS * 86400))
	while IFS= read -r entry; do
		if [[ "$entry" == "$active" ]]; then
			continue
		fi
		if [[ "$entry" == "$BUILD_DIR/tmp" ]]; then
			remove_path "$entry"
			continue
		fi
		touched="$(newest_mtime "$entry")"
		if [[ $touched -gt 0 && $touched -lt $cutoff ]]; then
			log_line INFO "dropping ${entry#"$BUILD_DIR"/}; nothing has touched it for $STALE_DAYS days"
			remove_path "$entry"
		fi
	done < <(find "$BUILD_DIR" -mindepth 1 -maxdepth 1 -type d 2>/dev/null)
}

fingerprint_hashes() {
	sed -n 's|.*-\([0-9a-f]\{16\}\)/[^/]*$|\1|p' | sort -u
}

stale_hashes_by_toolchain() {
	local fingerprints="$1" recent_ids recent_pattern stamped recent stale
	recent_ids="$(find "$fingerprints" -mindepth 2 -maxdepth 2 -name '*.json' -mtime "-$STALE_DAYS" \
		-exec grep -h -o '"rustc":[0-9]*' {} + 2>/dev/null | sed 's/.*://' | sort -u)" || true
	[[ -n "$recent_ids" ]] || return 0
	recent_pattern="\"rustc\":($(printf '%s\n' "$recent_ids" | paste -sd'|' -)),"
	stamped="$(find "$fingerprints" -mindepth 2 -maxdepth 2 -name '*.json' \
		-exec grep -l -F '"rustc":' {} + 2>/dev/null | fingerprint_hashes)" || true
	recent="$(find "$fingerprints" -mindepth 2 -maxdepth 2 -name '*.json' \
		-exec grep -l -E "$recent_pattern" {} + 2>/dev/null | fingerprint_hashes)" || true
	[[ -n "$stamped" && -n "$recent" ]] || return 0
	stale="$(comm -23 <(printf '%s\n' "$stamped") <(printf '%s\n' "$recent"))" || true
	if [[ -n "$stale" ]]; then
		log_line INFO "dropping build data from toolchains not used for $STALE_DAYS days"
		printf '%s\n' "$stale"
	fi
}

unlocked_dependency_files() {
	awk -v lock="$REPO/Cargo.lock" '
		BEGIN {
			name = ""
			while ((getline line < lock) > 0) {
				if (split(line, field, "\"") < 2) {
					continue
				}
				if (line ~ /^name = /) {
					name = field[2]
				} else if (line ~ /^version = / && name != "") {
					known[name "-" field[2]] = 1
					name = ""
				}
			}
		}
		{
			at = index($0, ":registry/src/")
			if (at == 0) {
				next
			}
			parts = split(substr($0, at + 1), piece, "/")
			if (!(piece[parts - 1] in known)) {
				print substr($0, 1, at - 1)
			}
		}
	'
}

stale_hashes_by_lockfile() {
	local dir="$1"
	[[ -f "$REPO/Cargo.lock" && -d "$dir/deps" ]] || return 0
	grep -o -H -E 'registry/src/[^/ ]+/[^/ ]+/' "$dir"/deps/*.d 2>/dev/null |
		unlocked_dependency_files |
		sed -n 's|.*-\([0-9a-f]\{16\}\)\.d$|\1|p' | sort -u || true
}

stale_hashes_orphaned() {
	local dir="$1" live="$2"
	if [[ -d "$dir/deps" ]]; then
		find "$dir/deps" -mindepth 1 -maxdepth 1 2>/dev/null |
			sed -n 's|.*/[^/]*-\([0-9a-f]\{16\}\)\(\..*\)\{0,1\}$|\1|p' | sort -u |
			comm -23 - <(printf '%s\n' "$live" | sort -u) || true
	fi
	if [[ -d "$dir/build" ]]; then
		find "$dir/build" -mindepth 1 -maxdepth 1 -type d 2>/dev/null |
			sed -n 's|.*-\([0-9a-f]\{16\}\)$|\1|p' | sort -u |
			comm -23 - <(printf '%s\n' "$live" | sort -u) || true
	fi
}

prune_units() {
	local dir="$1"
	local fingerprints="$dir/.fingerprint"
	local live hash entry
	[[ -d "$fingerprints" ]] || return 0

	live="$(find "$fingerprints" -mindepth 1 -maxdepth 1 -type d 2>/dev/null |
		sed -n 's|.*-\([0-9a-f]\{16\}\)$|\1|p' | sort -u)" || true
	[[ -n "$live" ]] || return 0

	STALE_HASHES=""
	add_stale_hashes "$(stale_hashes_by_toolchain "$fingerprints")"
	add_stale_hashes "$(stale_hashes_by_lockfile "$dir")"
	add_stale_hashes "$(stale_hashes_orphaned "$dir" "$live")"

	[[ -n "$STALE_HASHES" ]] || return 0
	while IFS= read -r hash; do
		[[ -n "$hash" ]] || continue
		for entry in \
			"$fingerprints"/*-"$hash" \
			"$dir"/deps/*-"$hash" \
			"$dir"/deps/*-"$hash".* \
			"$dir"/build/*-"$hash"; do
			if [[ -e "$entry" ]]; then
				remove_path "$entry"
			fi
		done
	done < <(printf '%s\n' "$STALE_HASHES" | sort -u)
	STALE_HASHES=""
}

prune_incremental() {
	local dir="$1/incremental" line entry
	local caches=()
	[[ -d "$dir" ]] || return 0
	while IFS= read -r line; do
		caches+=("$line")
	done < <(find "$dir" -mindepth 1 -maxdepth 1 -type d 2>/dev/null)
	[[ ${#caches[@]} -gt $KEEP_INCREMENTAL ]] || return 0
	while IFS= read -r line; do
		entry="${line#* }"
		remove_path "$entry"
	done < <(mtimes "${caches[@]}" 2>/dev/null | sort -rn | tail -n +$((KEEP_INCREMENTAL + 1)))
}

prune_objects() {
	local deps="$1/deps"
	inside_build_dir "$deps" || return 0
	[[ $DRY_RUN -eq 0 ]] || return 0
	find "$deps" -maxdepth 1 -type f -name '*.rcgu.o' -delete 2>/dev/null || true
}

clean_build_dir() {
	local before after reclaimed profile

	resolve_build_dir || return 0

	before="$(dir_kb "$BUILD_DIR")"
	log_line INFO "the build directory holds $(human_kb "$before")"

	if [[ $FULL_CLEAN -eq 1 ]]; then
		if [[ $DRY_RUN -eq 1 ]]; then
			log_line INFO "dry run: would empty $BUILD_DIR with cargo clean"
			return 0
		fi
		require_cargo
		cargo clean --target-dir "$BUILD_DIR" --color=never >/dev/null 2>&1 || warn "cargo clean did not finish"
	elif cargo_running; then
		warn "a cargo process is running, so the prune is skipped this time; run it again when cargo is idle"
		return 0
	else
		if command -v cargo-sweep >/dev/null 2>&1 && [[ $DRY_RUN -eq 0 ]]; then
			cargo sweep --installed "$BUILD_DIR" >/dev/null 2>&1 ||
				warn "cargo-sweep did not finish; the built-in clean still ran"
		fi
		prune_stale_dirs
		while IFS= read -r profile; do
			prune_units "$profile"
			prune_incremental "$profile"
			prune_objects "$profile"
		done < <(find "$BUILD_DIR" -maxdepth 3 -type d -name '.fingerprint' 2>/dev/null |
			sed 's|/\.fingerprint$||')
	fi

	if [[ $DRY_RUN -eq 1 ]]; then
		log_line INFO "dry run: $REMOVED_COUNT entries would be dropped from the build directory"
		return 0
	fi
	after="$(dir_kb "$BUILD_DIR")"
	reclaimed=$((before - after))
	if [[ $after -eq 0 ]]; then
		log_line SUCCESS "cleaned $(human_kb "$before"); the build directory is empty"
	elif [[ $reclaimed -gt 0 ]]; then
		log_line SUCCESS "cleaned $(human_kb "$reclaimed"); the build directory is now $(human_kb "$after")"
	else
		log_line INFO "nothing stale to clean; the build directory stays at $(human_kb "$after")"
	fi
}

main() {
	local binary gate_build_limit_gb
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
	if [[ $FULL_CLEAN -eq 1 || $KEEP_BUILD -eq 0 ]]; then
		[[ $FULL_CLEAN -eq 0 || "$BUILD_LIMIT_GB" == off ]] || BUILD_LIMIT_GB=0
		trim_build_artifacts "$REPO" "$BUILD_LIMIT_GB" "$DRY_RUN"
		TARGET_DIR="$(prune_target_dir)"
		clean_build_dir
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
