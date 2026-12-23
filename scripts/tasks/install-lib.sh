#!/usr/bin/env bash
: "Shared task of the standardizing-dev-scripts kit. Change it there, then run kit.py sync."

INSTALL_PROGRAM="${INSTALL_PROGRAM:-}"
MACHINE_SYSTEM="" MACHINE_ARCH="" MACHINE_LIBC="" MACHINE_LIBC_VERSION="" MACHINE_NAME=""
BUILD_RUST="" BUILD_PROBLEM=""
INSTALL_WAY="" INSTALL_VERSION="" INSTALL_TARGET="" INSTALLED_VERSION=""
STAGED_BINARY="" KEPT_BINARY="" KEPT_TARGET="" STAGED_FILE=""

declare -F log_line >/dev/null || log_line() { printf '[%s] %s\n' "$1" "$2" >&2; }

declare -F with_timeout >/dev/null || with_timeout() {
	local seconds="$1" runner
	shift
	for runner in timeout gtimeout; do
		if command -v "$runner" >/dev/null 2>&1; then
			"$runner" --kill-after=10s "${seconds}s" "$@"
			return
		fi
	done
	"$@"
}

declare -F step_problem >/dev/null || step_problem() { log_line WARNING "$1"; }

declare -F run_help_command >/dev/null || run_help_command() { with_timeout 60 "$@"; }

stop_install() {
	log_line FAILED "$1"
	exit 1
}

use_newer_bash() {
	local candidate
	((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] < 404)) || return 0
	for candidate in /opt/homebrew/bin/bash /usr/local/bin/bash /home/linuxbrew/.linuxbrew/bin/bash; do
		[[ -x "$candidate" ]] || continue
		if "$candidate" -c '((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404))'; then
			exec "$candidate" "$@"
		fi
	done
}

detect_libc() {
	local answer first
	answer="$(ldd --version 2>&1 || true)"
	first="${answer%%$'\n'*}"
	if [[ "$answer" == *musl* ]]; then
		MACHINE_LIBC=musl
		[[ ! "$answer" =~ Version[[:space:]]+([0-9.]+) ]] || MACHINE_LIBC_VERSION="${BASH_REMATCH[1]}"
		return 0
	fi
	if [[ ! "$first" =~ ^ldd\ .*[[:space:]]([0-9]+\.[0-9]+)[0-9.]*$ ]]; then
		first="$(getconf GNU_LIBC_VERSION 2>/dev/null || true)"
		[[ "$first" =~ ^glibc[[:space:]]+([0-9]+\.[0-9]+) ]] || return 0
	fi
	MACHINE_LIBC=glibc
	MACHINE_LIBC_VERSION="${BASH_REMATCH[1]}"
}

detect_machine() {
	local system machine shown note=""
	system="$(uname -s)"
	machine="$(uname -m)"
	MACHINE_LIBC=""
	MACHINE_LIBC_VERSION=""
	case "$system" in
	Linux) MACHINE_SYSTEM=linux shown=Linux ;;
	Darwin) MACHINE_SYSTEM=macos shown=macOS ;;
	MINGW* | MSYS* | CYGWIN* | Windows_NT) MACHINE_SYSTEM=windows shown=Windows ;;
	*) stop_install "unknown platform: $system; this script installs on Linux and macOS only" ;;
	esac
	case "$machine" in
	x86_64 | amd64) MACHINE_ARCH=x86_64 ;;
	arm64 | aarch64) MACHINE_ARCH=aarch64 ;;
	*) stop_install "unknown architecture: $machine; supported: x86_64 and aarch64" ;;
	esac
	if [[ "$MACHINE_SYSTEM:$MACHINE_ARCH" == macos:x86_64 && "$(sysctl -in sysctl.proc_translated 2>/dev/null || true)" == 1 ]]; then
		MACHINE_ARCH=aarch64
		note=" (this shell runs under Rosetta)"
	elif [[ "$MACHINE_SYSTEM" == windows && ("$system" == *-ARM64* || "${PROCESSOR_IDENTIFIER:-}" == ARM*) ]]; then
		MACHINE_ARCH=aarch64
	elif [[ "$MACHINE_SYSTEM" == linux ]]; then
		detect_libc
		note=" with ${MACHINE_LIBC:-an unknown C library}${MACHINE_LIBC_VERSION:+ $MACHINE_LIBC_VERSION}"
	fi
	MACHINE_NAME="$shown on ${MACHINE_ARCH/aarch64/arm64}$note"
}

manifest_value() {
	awk -v key="$1" '
		/^\[/ { is_in_package = ($0 == "[workspace.package]" || $0 == "[package]") }
		is_in_package && $1 == key && $2 == "=" { gsub(/[",]/, "", $3); print $3; exit }
	' "$2/Cargo.toml"
}

published_targets() {
	awk '
		/^\[/ { is_in_dist = ($0 == "[workspace.metadata.dist]") }
		is_in_dist && $1 == "targets" { is_in_list = 1 }
		is_in_list {
			line = $0
			while (match(line, /"[^"]+"/)) {
				print substr(line, RSTART + 1, RLENGTH - 2)
				line = substr(line, RSTART + RLENGTH)
			}
			if ($0 ~ /\]/) exit
		}
	' "$1/Cargo.toml"
}

machine_targets() {
	local target published
	local -a candidates=()
	case "$MACHINE_SYSTEM:$MACHINE_LIBC" in
	linux:glibc) candidates=("$MACHINE_ARCH-unknown-linux-gnu" "$MACHINE_ARCH-unknown-linux-musl") ;;
	linux:*) candidates=("$MACHINE_ARCH-unknown-linux-musl") ;;
	macos:*) candidates=("$MACHINE_ARCH-apple-darwin") ;;
	esac
	published="$(published_targets "$1")"
	for target in "${candidates[@]}"; do
		[[ $'\n'"$published"$'\n' != *$'\n'"$target"$'\n'* ]] || printf '%s\n' "$target"
	done
}

version_order() {
	local left="${1%%+*}" right="${2%%+*}" index a b
	local -a left_parts right_parts
	IFS=. read -r -a left_parts <<<"${left%%-*}"
	IFS=. read -r -a right_parts <<<"${right%%-*}"
	for index in 0 1 2; do
		a="${left_parts[index]:-0}"
		b="${right_parts[index]:-0}"
		if ((10#$a != 10#$b)); then
			((10#$a > 10#$b)) && printf 'newer\n' || printf 'older\n'
			return 0
		fi
	done
	if [[ "$left" == "$right" ]]; then
		printf 'same\n'
	elif [[ "$left" != *-* ]]; then
		printf 'newer\n'
	elif [[ "$right" != *-* || "$left" < "$right" ]]; then
		printf 'older\n'
	else
		printf 'newer\n'
	fi
}

version_in() {
	[[ "$1" =~ [0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)? ]] || return 0
	printf '%s\n' "${BASH_REMATCH[0]}"
}

program_version() {
	local answer
	[[ -f "$1" && -x "$1" ]] || return 0
	answer="$(with_timeout 30 "$1" --version 2>/dev/null)" || return 0
	version_in "$answer"
}

has_any_file() {
	local file
	for file in "$@"; do
		[[ ! -e "$file" ]] || return 0
	done
	return 1
}

has_libclang() {
	local folder
	[[ "$MACHINE_SYSTEM" != macos && -z "${LIBCLANG_PATH:-}" ]] || return 0
	folder="$(llvm-config --libdir 2>/dev/null || true)"
	if [[ -n "$folder" ]] && has_any_file "$folder"/libclang*.so* && has_any_file "$folder"/clang/*/include/stdbool.h; then
		return 0
	fi
	has_any_file /usr/lib/llvm*/lib/clang/*/include/stdbool.h /usr/lib*/clang/*/include/stdbool.h || return 1
	has_any_file /usr/lib*/libclang*.so* /usr/lib/llvm*/lib/libclang*.so* /usr/lib/*-linux-*/libclang*.so* /usr/local/lib/libclang*.so*
}

has_build_tool() {
	case "$1:$MACHINE_SYSTEM" in
	cc:macos) xcode-select -p >/dev/null 2>&1 ;;
	cc:linux) command -v cc >/dev/null 2>&1 ;;
	cc:* | libclang:windows) return 0 ;;
	libclang:*) has_libclang ;;
	*) command -v "$1" >/dev/null 2>&1 ;;
	esac
}

missing_build_tools() {
	local tool
	for tool in "$@"; do
		has_build_tool "$tool" || printf '%s\n' "$tool"
	done
}

find_rust() {
	local repository="$1" minimum="$2" answer version="" host="" pinned expected line
	if ! command -v cargo >/dev/null 2>&1 && [[ -x "${CARGO_HOME:-$HOME/.cargo}/bin/cargo" ]]; then
		export PATH="$PATH:${CARGO_HOME:-$HOME/.cargo}/bin"
	fi
	if ! command -v cargo >/dev/null 2>&1; then
		BUILD_PROBLEM="it has no Rust toolchain"
		return 0
	fi
	answer="$(cd -- "$repository" && RUSTUP_AUTO_INSTALL=0 rustc -vV 2>/dev/null)" || answer=""
	if [[ -z "$answer" ]]; then
		pinned="$(sed -n 's/^channel = "\([^"]*\)"$/\1/p' "$repository/rust-toolchain.toml" 2>/dev/null || true)"
		if [[ -n "$pinned" ]] && rustup --version >/dev/null 2>&1; then
			BUILD_RUST="Rust $pinned, which rustup installs first"
		else
			BUILD_PROBLEM="its Rust toolchain does not start"
		fi
		return 0
	fi
	while IFS= read -r line; do
		case "$line" in
		"host: "*) host="${line#host: }" ;;
		"release: "*) version="${line#release: }" ;;
		esac
	done <<<"$answer"
	case "$MACHINE_SYSTEM" in
	macos) expected="^$MACHINE_ARCH-apple-darwin" ;;
	windows) expected="^$MACHINE_ARCH-.*windows" ;;
	*) expected="^$MACHINE_ARCH-.*linux" ;;
	esac
	if [[ -n "$host" && ! "$host" =~ $expected ]]; then
		BUILD_PROBLEM="its Rust toolchain builds for $host"
	elif [[ -n "$version" && -n "$minimum" && "$(version_order "$version" "$minimum")" == older ]]; then
		BUILD_PROBLEM="its Rust $version is older than $minimum, which the build needs"
	else
		BUILD_RUST="Rust${version:+ $version}"
	fi
}

find_build_problem() {
	local repository="$1" missing
	shift
	BUILD_RUST=""
	BUILD_PROBLEM=""
	find_rust "$repository" "$(manifest_value rust-version "$repository")"
	[[ -z "$BUILD_PROBLEM" ]] || return 0
	missing="$(missing_build_tools "$@")"
	[[ -n "$missing" ]] || return 0
	missing="${missing//$'\n'/, }"
	missing="${missing/cc/a C compiler}"
	missing="${missing/libclang/libclang with its headers}"
	BUILD_PROBLEM="it lacks what the build needs: $missing"
}

find_released_file() {
	local repository="$1" target answer
	local -a command_line=(find --releases "$RELEASES_URL" --program "$INSTALL_PROGRAM" --version "$INSTALL_VERSION" --glibc "$MACHINE_LIBC_VERSION")
	while IFS= read -r target; do
		[[ -z "$target" ]] || command_line+=(--target "$target")
	done <<<"$(machine_targets "$repository")"
	[[ " ${command_line[*]} " == *" --target "* ]] ||
		stop_install "this machine is $MACHINE_NAME, and $BUILD_PROBLEM; no release holds a file for it, so install what the build needs, then run this again"
	answer="$(python3 "$repository/scripts/tasks/fetch-release.py" "${command_line[@]}")" ||
		stop_install "this machine is $MACHINE_NAME, and $BUILD_PROBLEM; the released file could not be found either, so check the network, then run this again"
	INSTALL_VERSION="${answer%% *}"
	INSTALL_TARGET="${answer#* }"
}

plan_install() {
	local repository="$1" directory="$2" installed="$2/$INSTALL_PROGRAM" place is_step_back=0
	INSTALL_VERSION="$(manifest_value version "$repository")"
	INSTALLED_VERSION="$(program_version "$installed")"
	INSTALL_WAY=build
	if [[ -n "$BUILD_PROBLEM" && -n "${RELEASES_URL:-}" ]]; then
		INSTALL_WAY=release
		find_released_file "$repository"
	fi
	place="in $directory"
	if [[ -n "$INSTALLED_VERSION" ]]; then
		case "$(version_order "$INSTALL_VERSION" "$INSTALLED_VERSION")" in
		same) place+=", in place of the same version" ;;
		newer) place+=", in place of $INSTALLED_VERSION" ;;
		older)
			place+=", in place of $INSTALLED_VERSION, which is newer, so this is a step back"
			is_step_back=1
			;;
		esac
	elif [[ -e "$installed" ]]; then
		place+=", in place of a copy that does not start"
	fi
	if [[ "$INSTALL_WAY" == build ]]; then
		log_line PLAN "this machine is $MACHINE_NAME, with ${BUILD_RUST:-Rust}; building $INSTALL_PROGRAM $INSTALL_VERSION from this checkout and installing it $place"
	else
		log_line PLAN "this machine is $MACHINE_NAME, and $BUILD_PROBLEM; installing the released $INSTALL_PROGRAM $INSTALL_VERSION for $INSTALL_TARGET $place"
	fi
	[[ $is_step_back -eq 0 ]] || log_line WARNING "$INSTALL_PROGRAM $INSTALLED_VERSION is installed, and the older $INSTALL_VERSION takes its place"
}

install_released_file() {
	local repository="$1" directory="$2" folder="$3" binary
	require_install_directory "$directory"
	binary="$(python3 "$repository/scripts/tasks/fetch-release.py" get --releases "$RELEASES_URL" --program "$INSTALL_PROGRAM" \
		--version "$INSTALL_VERSION" --target "$INSTALL_TARGET" --public-key "$repository/minisign.pub" --folder "$folder")" ||
		stop_install "the released file was not installed, so $directory/$INSTALL_PROGRAM was left as it was"
	install_binary "$binary" "$directory" "$INSTALL_VERSION"
}

require_install_directory() {
	local directory="$1" hint="${2:-pass --dir with a folder you own}" existing="$1"
	while [[ ! -e "$existing" && "$existing" != / ]]; do
		existing="$(dirname -- "$existing")"
	done
	[[ -d "$existing" && -w "$existing" ]] || stop_install "cannot write to $directory; $hint"
	[[ ! -d "$directory/$INSTALL_PROGRAM" ]] || stop_install "$directory/$INSTALL_PROGRAM is a folder, so no binary can be installed there; move that folder away, or $hint"
}

put_kept_binary_back() {
	if [[ -n "$KEPT_BINARY" ]]; then
		[[ ! -e "$KEPT_BINARY" ]] || mv -f -- "$KEPT_BINARY" "$KEPT_TARGET"
	else
		rm -f -- "$KEPT_TARGET"
	fi
	KEPT_BINARY=""
	KEPT_TARGET=""
}

discard_staged_binary() {
	[[ -z "$STAGED_BINARY" ]] || rm -f -- "$STAGED_BINARY"
	STAGED_BINARY=""
	[[ -z "$KEPT_TARGET" ]] || put_kept_binary_back
	[[ -z "$KEPT_BINARY" ]] || rm -f -- "$KEPT_BINARY" 2>/dev/null ||
		log_line INFO "a running program still uses $KEPT_BINARY; an install after that program ended removes the file"
	KEPT_BINARY=""
}

keep_old_binary() {
	local target="$1"
	[[ -e "$target" || -L "$target" ]] || return 0
	KEPT_BINARY="$(mktemp "${target%/*}/.$INSTALL_PROGRAM.old.XXXXXX")" || return 1
	if [[ "$MACHINE_SYSTEM" == windows ]]; then
		rm -f -- "$KEPT_BINARY" && KEPT_TARGET="$target" && mv -- "$target" "$KEPT_BINARY"
	elif [[ -L "$target" ]]; then
		rm -f -- "$KEPT_BINARY" && cp -pP -- "$target" "$KEPT_BINARY"
	else
		ln -f -- "$target" "$KEPT_BINARY" 2>/dev/null || cp -p -- "$target" "$KEPT_BINARY"
	fi
}

install_binary() {
	local binary="$1" directory="$2" wanted="${3:-}" target="$2/$INSTALL_PROGRAM" version status=0
	[[ -x "$binary" ]] || stop_install "the build did not produce $binary; if cargo wrote it to target/TRIPLE/PROFILE because CARGO_BUILD_TARGET or build.target in .cargo/config.toml is set, unset that setting and run this again"
	require_install_directory "$directory"
	mkdir -p -- "$directory" || stop_install "cannot create $directory; pass --dir with a folder you own"
	find "$directory" -maxdepth 1 \( -name ".$INSTALL_PROGRAM.new.*" -o -name ".$INSTALL_PROGRAM.old.*" \) ! -type d -mmin +60 -exec rm -f -- {} + 2>/dev/null || true
	! declare -F find_timeout_runner >/dev/null || find_timeout_runner
	if cmp -s -- "$binary" "$target" 2>/dev/null && version="$(with_timeout 30 "$target" --version 2>/dev/null)"; then
		log_line SUCCESS "$version is already at $target, so that file was left as it is"
		return 0
	fi
	STAGED_BINARY="$(mktemp "$directory/.$INSTALL_PROGRAM.new.XXXXXX")" || stop_install "cannot stage the binary in $directory"
	if ! { cp -- "$binary" "$STAGED_BINARY" && chmod 0755 "$STAGED_BINARY"; }; then
		discard_staged_binary
		stop_install "could not copy $binary into $directory"
	fi
	[[ -n "$INSTALLED_VERSION" ]] || INSTALLED_VERSION="$(program_version "$target")"
	version="$(with_timeout 30 "$STAGED_BINARY" --version 2>&1)" || status=$?
	if [[ $status -ne 0 ]]; then
		discard_staged_binary
		if [[ $status -eq 124 || $status -eq 137 ]]; then
			stop_install "the new binary did not answer --version within 30 seconds, so $target was left as it was; run $(printf '%q' "$binary") --version by hand to see why"
		fi
		stop_install "the new binary does not run, so $target was left as it was: ${version:-no output}"
	fi
	if [[ -n "$wanted" && "$(version_in "$version")" != "$wanted" ]]; then
		discard_staged_binary
		stop_install "the new binary says it is $version and not $wanted, so $target was left as it was"
	fi
	keep_old_binary "$target" || {
		discard_staged_binary
		stop_install "could not keep a copy of the old $target, so it was not replaced"
	}
	mv -f -- "$STAGED_BINARY" "$target" || {
		discard_staged_binary
		stop_install "could not replace $target; stop the program that uses it, then run this again"
	}
	STAGED_BINARY=""
	KEPT_TARGET="$target"
	with_timeout 30 "$target" --version >/dev/null 2>&1 || {
		status="the new binary does not start as $target, so it was removed"
		[[ -z "$KEPT_BINARY" ]] || status="the new binary does not start as $target, so the old one is back"
		discard_staged_binary
		stop_install "$status"
	}
	KEPT_TARGET=""
	discard_staged_binary
	log_line SUCCESS "installed $version to $target"
}

path_line() {
	local directory="$1" profile="your shell profile"
	case "${SHELL##*/}" in
	fish)
		printf 'run this once: fish_add_path %q\n' "$directory"
		return 0
		;;
	zsh) profile="$HOME/.zshrc" ;;
	bash) [[ "$(uname -s)" == Darwin ]] && profile="$HOME/.bash_profile" || profile="$HOME/.bashrc" ;;
	esac
	printf "add this line to %s: export PATH=\"%s:\$PATH\"\n" "$profile" "$directory"
}

warn_unless_first_on_path() {
	local directory="$1" installed="$1/$INSTALL_PROGRAM" copy first="" others=""
	case ":$PATH:" in
	*":$directory:"*) ;;
	*) log_line WARNING "$directory is not on PATH; $(path_line "$directory")" ;;
	esac
	while IFS= read -r copy; do
		[[ -n "$copy" && ! "$copy" -ef "$installed" ]] || break
		[[ -n "$first" ]] && others+=", and $copy" || first="$copy"
	done <<<"$(type -aP "$INSTALL_PROGRAM" 2>/dev/null || true)"
	[[ -z "$first" ]] || log_line WARNING "the shell runs $first, not $installed; remove that copy$others, or put $directory first on PATH"
}

process_facts() {
	LC_ALL=C ps -o "$1=" -p "$2" 2>/dev/null || true
}

started_before() {
	local elapsed installed_at
	elapsed="$(process_facts etime "$1")"
	[[ "${elapsed//[[:space:]]/}" =~ ^(([0-9]+)-)?(([0-9]+):)?([0-9]+):([0-9]+)$ ]] || return 1
	elapsed=$((10#${BASH_REMATCH[2]:-0} * 86400 + 10#${BASH_REMATCH[4]:-0} * 3600 + 10#${BASH_REMATCH[5]} * 60 + 10#${BASH_REMATCH[6]}))
	installed_at="$(stat -c %Y "$2" 2>/dev/null || true)"
	[[ "$installed_at" =~ ^[0-9]+$ ]] || installed_at="$(stat -f %m "$2" 2>/dev/null || true)"
	[[ "$installed_at" =~ ^[0-9]+$ ]] || return 1
	(($(date +%s) - elapsed < installed_at))
}

runs_the_replaced_program() {
	local process="$1" target="$2" program
	if [[ -d "/proc/$process" ]]; then
		program="$(readlink "/proc/$process/exe" 2>/dev/null || true)"
		[[ "$program" == */"${target##*/} (deleted)" && "${program%/*}" -ef "${target%/*}" ]]
		return
	fi
	program="$(process_facts comm "$process")"
	[[ "$program" == /* && "$program" -ef "$target" ]] && started_before "$process" "$target"
}

serves_clients() {
	local words
	words="$(process_facts args "$1")"
	[[ "$words" =~ ^[^[:space:]]*$INSTALL_PROGRAM([[:space:]]+-.*)?[[:space:]]*$ || " $words " == *" serve "* ]]
}

version_of_process() {
	local version=""
	if [[ -d "/proc/$1" ]]; then
		version="$(with_timeout 10 "/proc/$1/exe" --version 2>/dev/null </dev/null || true)"
		version="$(version_in "$version")"
	elif [[ -n "$INSTALLED_VERSION" ]]; then
		version="$INSTALLED_VERSION or older"
	fi
	printf '%s\n' "${version:-of an unknown version}"
}

start_of_process() {
	local months=JanFebMarAprMayJunJulAugSepOctNovDec month day clock year before
	read -r _ month day clock year <<<"$(process_facts lstart "$1")"
	before="${months%%"${month:-none}"*}"
	if [[ "$before" == "$months" || ! "${day:-}" =~ ^[0-9]+$ ]]; then
		printf 'an unknown time\n'
		return 0
	fi
	printf '%s-%02d-%02d %s\n' "$year" "$((${#before} / 3 + 1))" "$((10#$day))" "${clock%:*}"
}

service_restart_command() {
	local process="$1" group unit label
	local -a manager=(systemctl)
	if [[ -r "/proc/$process/cgroup" ]]; then
		group="$(tail -n 1 "/proc/$process/cgroup" 2>/dev/null || true)"
		unit="${group##*/}"
		[[ "$unit" == *.service ]] || return 0
		[[ "$group" != */user@*.service/* ]] || manager+=(--user)
		[[ "$("${manager[@]}" show -p MainPID --value "$unit" 2>/dev/null || true)" == "$process" ]] || return 0
		[[ ${#manager[@]} -gt 1 ]] || manager=(sudo systemctl)
		printf '%s restart %s\n' "${manager[*]}" "$unit"
	elif command -v launchctl >/dev/null 2>&1; then
		label="$(launchctl list 2>/dev/null | awk -v process="$process" '$1 == process { print $3 }' || true)"
		[[ -z "$label" ]] || printf 'launchctl kickstart -k gui/%s/%s\n' "$EUID" "$label"
	fi
}

list_old_servers() {
	local target="$1/$INSTALL_PROGRAM" process words way restart has_session=0 restarts=""
	local loads="each open session loads the new $INSTALL_PROGRAM with /mcp, or by starting a new session"
	if ! command -v pgrep >/dev/null 2>&1; then
		log_line HINT "a server that runs already goes on with the old $INSTALL_PROGRAM, and without pgrep this script cannot list them; $loads"
		return 0
	fi
	while IFS= read -r process; do
		[[ "$process" =~ ^[0-9]+$ ]] || continue
		runs_the_replaced_program "$process" "$target" || continue
		serves_clients "$process" || continue
		words=" $(process_facts args "$process") "
		restart="$(service_restart_command "$process")"
		way="over stdio"
		if [[ -n "$restart" ]]; then
			way="as a service"
			restarts+="process $process is a service, and this command loads the new $INSTALL_PROGRAM: $restart"$'\n'
		elif [[ "$words" == *" --http "* ]]; then
			way="over HTTP"
			restarts+="process $process serves HTTP and belongs to no service; stop it and start it again to load the new $INSTALL_PROGRAM"$'\n'
		else
			has_session=1
		fi
		log_line WARNING "process $process still serves with the old $INSTALL_PROGRAM $(version_of_process "$process"), $way, since $(start_of_process "$process"); it was not stopped"
	done <<<"$(pgrep -u "$EUID" -x "$INSTALL_PROGRAM" 2>/dev/null || true)"
	[[ $has_session -eq 0 ]] || log_line HINT "$loads"
	while IFS= read -r restart; do
		[[ -z "$restart" ]] || log_line HINT "$restart"
	done <<<"$restarts"
	[[ $has_session -eq 1 || -n "$restarts" ]] || log_line INFO "no running server uses an old $INSTALL_PROGRAM"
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

discard_staged_file() {
	[[ -z "$STAGED_FILE" ]] || rm -f -- "$STAGED_FILE"
	STAGED_FILE=""
}

write_output_of() {
	local target="$1" directory name line
	shift
	directory="$(dirname -- "$target")"
	name="${target##*/}"
	mkdir -p -- "$directory" || return 1
	find "$directory/" -maxdepth 1 -type f -name ".$name.new.??????" -mmin +60 -delete 2>/dev/null || true
	STAGED_FILE="$(mktemp "$directory/.$name.new.XXXXXX")" || return 1
	if ! { run_help_command "$@" >"$STAGED_FILE" && chmod 0644 "$STAGED_FILE" && mv -f -- "$STAGED_FILE" "$target"; }; then
		discard_staged_file
		printf -v line '%q ' "$@"
		step_problem "${CURRENT_STEP:-shell help}: $target was not written from ${line% }"
		return 1
	fi
	STAGED_FILE=""
	log_line INFO "wrote $target"
}

zsh_completion_directory() {
	local brew_prefix=""
	if command -v brew >/dev/null 2>&1; then
		brew_prefix="$(brew --prefix 2>/dev/null || true)"
	fi
	if [[ -n "$brew_prefix" && -w "$brew_prefix/share/zsh/site-functions" ]]; then
		printf '%s/share/zsh/site-functions\n' "$brew_prefix"
		return 0
	fi
	printf '%s/zsh/site-functions\n' "$(data_home)"
}

write_shell_help() {
	local zsh_directory name="${INSTALL_PROGRAM%.exe}"
	write_output_of "$(data_home)/bash-completion/completions/$name" "$@" completions bash || return 1
	if command -v zsh >/dev/null 2>&1; then
		zsh_directory="$(zsh_completion_directory)"
		write_output_of "$zsh_directory/_$name" "$@" completions zsh || return 1
		[[ "$zsh_directory" != "$(data_home)/zsh/site-functions" ]] ||
			log_line INFO "for zsh completions, add this line to ~/.zshrc before compinit: fpath=($(printf '%q' "$zsh_directory") \$fpath)"
	fi
	if command -v fish >/dev/null 2>&1; then
		write_output_of "$(config_home)/fish/completions/$name.fish" "$@" completions fish || return 1
	fi
	write_output_of "$(data_home)/man/man1/$name.1" "$@" man
}
