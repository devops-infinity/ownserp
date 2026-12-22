#!/usr/bin/env bash

# The dev kit reads [WARNING] and [HINT] only at the start of a line, so a step prints no time.
log_line() {
	if [[ -n "${DEVKIT_VERB:-}" ]]; then
		printf '[%s] %s\n' "$1" "$2" >&2
	else
		printf '%s [%s] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" "$2" >&2
	fi
}
warn() { log_line WARNING "$1"; }
die() {
	log_line FAILED "$1"
	exit 1
}

usage_error() {
	[[ $# -eq 0 ]] || log_line FAILED "$*"
	if declare -F usage >/dev/null; then
		usage >&2
	fi
	exit 2
}

no_arguments() {
	case "${1:-}" in
	-h | --help)
		usage
		exit 0
		;;
	"") ;;
	*)
		usage_error "unknown option: $1"
		;;
	esac
}

TEMP_FILES=()
remove_temp_files() {
	if ((${#TEMP_FILES[@]})); then
		rm -f -- "${TEMP_FILES[@]}"
	fi
}

readonly DEFAULT_BUILD_LIMIT_GB=200
readonly GATE_PASS_MAX_AGE_SECS=86400
readonly VERSION_STAMPED_FILES=(Cargo.toml crates/ownserp/Cargo.toml Cargo.lock README.md server.json mcpb/manifest.json Dockerfile SECURITY.md UPGRADING.md)

minimum_version() {
	case "$1" in
	python3) printf '3.11\n' ;;
	jq) printf '1.6\n' ;;
	gitleaks) printf '8.19.0\n' ;;
	cargo-nextest) printf '0.9.150\n' ;;
	*) return 1 ;;
	esac
}

file_mode() {
	stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"
}

replace_file() {
	local mode=644
	if [[ -e "$2" ]]; then
		mode="$(file_mode "$2")" || die "could not read the mode of $2"
	fi
	chmod "$mode" "$1"
	mv "$1" "$2"
}

trim() {
	local text="$1"
	text="${text#"${text%%[![:space:]]*}"}"
	printf '%s' "${text%"${text##*[![:space:]]}"}"
}

require_clean_tree() {
	local changes
	changes="$(git status --porcelain)" || die "git status failed, so the working tree could not be checked"
	[[ -z "$changes" ]] || die "${1:-the working tree is not clean; commit or stash first}"
}

version_at_least() {
	local have="$1" want="$2" index left right
	local -a have_parts=() want_parts=()
	[[ "$have" =~ ^[0-9]+(\.[0-9]+)*$ && "$want" =~ ^[0-9]+(\.[0-9]+)*$ ]] || return 1
	IFS=. read -r -a have_parts <<<"$have"
	IFS=. read -r -a want_parts <<<"$want"
	for index in 0 1 2; do
		left="${have_parts[index]:-0}"
		right="${want_parts[index]:-0}"
		if ((10#$left > 10#$right)); then
			return 0
		fi
		if ((10#$left < 10#$right)); then
			return 1
		fi
	done
	return 0
}

require_bash() {
	if version_at_least "${BASH_VERSINFO[0]}.${BASH_VERSINFO[1]}" "$1"; then
		return 0
	fi
	die "bash $1 or newer is required, but this shell is $BASH_VERSION; $(install_hint bash), then put it first on PATH"
}

require_tool() {
	local tool="$1" hint="${2:-}"
	command -v "$tool" >/dev/null 2>&1 && return 0
	[[ -n "$hint" ]] || hint="$(install_hint "$tool")"
	die "$tool is not installed; $hint"
}

require_version() {
	local tool="$1" minimum="$2" reported="$3" found=""
	if [[ "$reported" =~ [0-9]+\.[0-9]+(\.[0-9]+)? ]]; then
		found="${BASH_REMATCH[0]}"
	fi
	version_at_least "$found" "$minimum" ||
		die "$tool $minimum or newer is required, found ${found:-no version number}; $(install_hint "$tool")"
}

require_minimum_version() {
	local tool="$1" reported="$2" minimum
	minimum="$(minimum_version "$tool")" || die "no minimum version is set for $tool"
	require_version "$tool" "$minimum" "$reported"
}

require_cargo() {
	require_tool cargo
}

require_jq() {
	require_tool jq
}

require_stale_days() {
	[[ "$1" =~ ^[0-9]+$ ]] || usage_error "stale days must be a whole number, got: $1"
}

require_build_limit() {
	[[ "$1" == off || "$1" =~ ^[0-9]{1,6}$ ]] || usage_error "--build-limit-gb must be a whole number of gigabytes or off (default $DEFAULT_BUILD_LIMIT_GB), got: $1"
}

system_package_installer() {
	if [[ "${1:-$(uname -s)}" == Darwin ]]; then
		printf 'brew\n'
		return 0
	fi
	local installer
	for installer in apt-get dnf pacman zypper apk; do
		if command -v "$installer" >/dev/null 2>&1; then
			printf '%s\n' "${installer/apt-get/apt}"
			return 0
		fi
	done
	printf 'none\n'
}

package_name() {
	case "$1:$2" in
	brew:bats) printf 'bats-core\n' ;;
	brew:python3 | pacman:python3) printf 'python\n' ;;
	dnf:shellcheck | zypper:shellcheck) printf 'ShellCheck\n' ;;
	*) printf '%s\n' "$2" ;;
	esac
}

install_hint() {
	local tool="$1" system="${2:-$(uname -s)}" installer package
	case "$tool" in
	cargo | rustup)
		printf 'install Rust from https://rustup.rs\n'
		return 0
		;;
	cargo-*)
		printf 'run: cargo install --locked %s\n' "$tool"
		return 0
		;;
	ruff)
		printf 'run: brew install ruff, or: uv tool install ruff\n'
		return 0
		;;
	gitleaks)
		if [[ "$system" != Darwin ]]; then
			printf 'install a release from https://github.com/gitleaks/gitleaks/releases\n'
			return 0
		fi
		;;
	esac
	installer="$(system_package_installer "$system")"
	package="$(package_name "$installer" "$tool")"
	case "$installer" in
	brew) homebrew_hint "$package" ;;
	apt) printf 'run: sudo apt install %s\n' "$package" ;;
	dnf) printf 'run: sudo dnf install %s\n' "$package" ;;
	pacman) printf 'run: sudo pacman -S %s\n' "$package" ;;
	zypper) printf 'run: sudo zypper install %s\n' "$package" ;;
	apk) printf 'run: sudo apk add %s\n' "$package" ;;
	*) printf 'install %s with your package manager or from its website\n' "$tool" ;;
	esac
}

homebrew_hint() {
	if command -v brew >/dev/null 2>&1; then
		printf 'run: brew install %s\n' "$1"
		return 0
	fi
	printf 'install Homebrew from https://brew.sh, then run: brew install %s\n' "$1"
}

gate_record_path() {
	local root="$1" path
	path="$(git -C "$root" rev-parse --git-path ownserp-gate-passed 2>/dev/null)" || return 1
	[[ -n "$path" ]] || return 1
	absolute_path "$path" "$root"
}

gate_record_verdict() {
	local start_tree="$1" start_status="$2" end_tree="$3" end_status="$4"
	if [[ -z "$end_tree" || "$end_tree" != "$start_tree" || "$end_status" != "$start_status" ]]; then
		printf 'changed\n'
	elif [[ -n "$end_status" ]]; then
		printf 'uncommitted\n'
	else
		printf 'record\n'
	fi
}

gate_pass_recorded() {
	local root="$1" record tree passed_tree="" passed_at="" passed_mode="" now mode
	shift
	record="$(gate_record_path "$root")" || return 1
	[[ -f "$record" ]] || return 1
	read -r passed_tree passed_at passed_mode <"$record" || true
	tree="$(git -C "$root" rev-parse 'HEAD^{tree}' 2>/dev/null)" || return 1
	now="$(date +%s)"
	[[ -n "$tree" && "$passed_tree" == "$tree" && "$passed_at" =~ ^[0-9]+$ ]] || return 1
	((passed_at <= now && now - passed_at < GATE_PASS_MAX_AGE_SECS)) || return 1
	for mode in "$@"; do
		[[ "$passed_mode" != "$mode" ]] || return 0
	done
	return 1
}

gate_reads_path() {
	case "$1" in
	skills/* | scripts/* | crates/* | README.md | docs/configuration.md | docs/tools.md | docs/troubleshooting.md) return 0 ;;
	*.md) return 1 ;;
	esac
}

working_tree_id() {
	local repository="$1" scratch_index="$2" index
	index="$(git -C "$repository" rev-parse --path-format=absolute --git-path index)" || return 1
	[[ -n "$index" ]] || return 1
	rm -f -- "$scratch_index"
	[[ ! -f "$index" ]] || cp -p -- "$index" "$scratch_index" || return 1
	GIT_INDEX_FILE="$scratch_index" git -C "$repository" add -A >/dev/null 2>&1 || return 1
	GIT_INDEX_FILE="$scratch_index" git -C "$repository" write-tree
}

gate_inputs_key() {
	local repository="$1" scratch_index="$2" tree entry
	shift 2
	tree="$(working_tree_id "$repository" "$scratch_index")" || return 1
	[[ -n "$tree" ]] || return 1
	{
		printf '%s\n' "$@"
		git -C "$repository" ls-tree -r --full-tree "$tree" | while IFS= read -r entry; do
			if gate_reads_path "${entry#*$'\t'}"; then
				printf '%s\n' "$entry"
			fi
		done
	} | git -C "$repository" hash-object --stdin
}

step_already_passed() {
	local record="$1" key="$2" saved_key="" saved_epoch="" now
	[[ -n "$key" && -f "$record" ]] || return 1
	read -r saved_key saved_epoch <"$record" || return 1
	[[ "$saved_key" == "$key" && "$saved_epoch" =~ ^[0-9]+$ ]] || return 1
	now="$(date +%s)"
	((saved_epoch <= now && now - saved_epoch <= GATE_PASS_MAX_AGE_SECS))
}

record_step_pass() {
	local record="$1" key="$2"
	[[ -n "$key" ]] || return 1
	mkdir -p -- "${record%/*}" 2>/dev/null || return 1
	printf '%s %s\n' "$key" "$(date +%s)" 2>/dev/null >"$record"
}

existing_tag_advice() {
	local tag="$1" tag_commit="$2" head_commit="$3" origin_state="$4" place="elsewhere" found
	found="tag $tag already exists at ${tag_commit:0:12}"
	if [[ "$tag_commit" == "$head_commit" ]]; then
		place="head"
	fi
	case "$origin_state:$place" in
	same:head)
		printf '%s, which is HEAD, and is on origin, so it is released; the release workflow publishes it, or prepare a new version with scripts/release.sh prepare\n' "$found"
		;;
	same:elsewhere)
		printf '%s: that version is already released; run git pull, or prepare a new version with scripts/release.sh prepare\n' "$found"
		;;
	absent:head)
		printf '%s, which is HEAD, and is not on origin; push it with: git push origin %s (to redo it on purpose, run: git tag -d %s)\n' "$found" "$tag" "$tag"
		;;
	absent:elsewhere)
		printf '%s, which is not HEAD, and is not on origin; prepare a new version, or to redo this unpushed tag on purpose, run: git tag -d %s\n' "$found" "$tag"
		;;
	different:*)
		printf '%s here, and origin holds a different %s; take the tag from origin with: git tag -d %s && git fetch --tags, then prepare a new version\n' "$found" "$tag" "$tag"
		;;
	*)
		printf '%s, and origin could not be asked about it; check with: git ls-remote --tags origin %s. If that shows nothing, the tag is unpushed: push it, or redo it with: git tag -d %s\n' "$found" "$tag" "$tag"
		;;
	esac
}

STAGED_BINARY=""

discard_staged_binary() {
	[[ -z "$STAGED_BINARY" ]] || rm -f -- "$STAGED_BINARY"
	STAGED_BINARY=""
}

require_install_directory() {
	local directory="$1" hint="${2:-pass --dir with a folder you own}" existing="$1"
	while [[ ! -e "$existing" && "$existing" != / ]]; do
		existing="$(dirname -- "$existing")"
	done
	[[ -d "$existing" && -w "$existing" ]] || die "cannot write to $directory; $hint"
	[[ ! -d "$directory/ownserp" ]] || die "$directory/ownserp is a folder, so no binary can be installed there; move that folder away, or $hint"
}

install_binary() {
	local binary="$1" directory="$2" version version_status=0
	[[ -x "$binary" ]] || die "the build did not produce $binary; if cargo wrote it to target/TRIPLE/PROFILE because CARGO_BUILD_TARGET or build.target in .cargo/config.toml is set, unset that setting and run this again"
	require_install_directory "$directory"
	mkdir -p -- "$directory" || die "cannot create $directory; pass --dir with a folder you own"
	find "$directory" -maxdepth 1 -type f -name '.ownserp.new.*' -mmin +60 -exec rm -f -- {} + 2>/dev/null || true
	find_timeout_runner
	STAGED_BINARY="$(mktemp "$directory/.ownserp.new.XXXXXX")" || die "cannot stage the binary in $directory"
	install -m 0755 -- "$binary" "$STAGED_BINARY" || {
		discard_staged_binary
		die "could not copy $binary into $directory"
	}
	version="$(with_timeout 30 "$STAGED_BINARY" --version 2>&1)" || version_status=$?
	if [[ $version_status -ne 0 ]]; then
		discard_staged_binary
		if command_timed_out "$version_status"; then
			die "the new binary did not answer --version within 30 seconds, so $directory/ownserp was left as it was; run $(shell_command "$binary" --version) by hand to see why"
		fi
		die "the new binary does not run, so $directory/ownserp was left as it was: ${version:-no output}"
	fi
	mv -f -- "$STAGED_BINARY" "$directory/ownserp" || {
		discard_staged_binary
		die "could not replace $directory/ownserp"
	}
	STAGED_BINARY=""
	log_line SUCCESS "installed $version to $directory/ownserp"
}

warn_unless_first_on_path() {
	local directory="$1" path_binary
	case ":$PATH:" in
	*":$directory:"*) ;;
	*) warn "$directory is not on PATH; add this line to your shell profile: export PATH=\"$directory:\$PATH\"" ;;
	esac
	path_binary="$(command -v ownserp 2>/dev/null || true)"
	if [[ -n "$path_binary" && ! "$path_binary" -ef "$directory/ownserp" ]]; then
		warn "the shell runs $path_binary, not $directory/ownserp; remove that copy, or put $directory first on PATH"
	fi
}

cargo_running() {
	pgrep -x cargo >/dev/null 2>&1
}

dir_kb() {
	if [[ ! -d "$1" ]]; then
		printf '0\n'
		return 0
	fi
	du -sk "$1" 2>/dev/null | awk 'NR == 1 { print $1 + 0 }' || true
}

build_data_directories() {
	local repository="$1" metadata build_directory target_directory resolved_repository
	[[ -z "${CARGO_TARGET_DIR:-}${CARGO_BUILD_TARGET_DIR:-}" ]] || return 1
	command -v cargo >/dev/null 2>&1 && command -v jq >/dev/null 2>&1 || return 1
	resolved_repository="$(cd -- "$repository" && pwd -P)" || return 1
	metadata="$(cd -- "$repository" && cargo metadata --format-version 1 --no-deps 2>/dev/null)" || return 1
	build_directory="$(jq -r '.build_directory // empty' <<<"$metadata" 2>/dev/null)" || return 1
	target_directory="$(jq -r '.target_directory // empty' <<<"$metadata" 2>/dev/null)" || return 1
	[[ -n "$build_directory" && -n "$target_directory" ]] || return 1
	case "$target_directory/" in
	"$repository"/* | "$resolved_repository"/*) ;;
	*) return 1 ;;
	esac
	case "$build_directory/" in
	"$repository"/* | "$resolved_repository"/*) ;;
	*)
		case "${CARGO_BUILD_BUILD_DIR:-}" in
		*"{workspace-path-hash}"* | *"{workspace-root}"*) ;;
		*)
			warn "the build folder $build_directory may be shared with other projects, so it is left alone; clean it by hand"
			return 1
			;;
		esac
		;;
	esac
	printf '%s\n%s\n' "$build_directory" "$target_directory"
}

build_data_kb() {
	local build_directory="$1" target_directory="$2" build_kb target_kb
	if [[ "$target_directory/" == "$build_directory"/* ]]; then
		build_kb="$(dir_kb "$build_directory")"
		printf '%s\n' "${build_kb:-0}"
	elif [[ "$build_directory/" == "$target_directory"/* ]]; then
		target_kb="$(dir_kb "$target_directory")"
		printf '%s\n' "${target_kb:-0}"
	else
		build_kb="$(dir_kb "$build_directory")"
		target_kb="$(dir_kb "$target_directory")"
		printf '%s\n' "$((${build_kb:-0} + ${target_kb:-0}))"
	fi
}

trim_build_artifacts() {
	local repository="$1" limit_gb="$2" dry_run="${3:-0}" directories build_directory target_directory used_kb
	[[ "$limit_gb" != off ]] || return 0
	directories="$(build_data_directories "$repository")" || return 0
	build_directory="${directories%%$'\n'*}"
	target_directory="${directories#*$'\n'}"
	used_kb="$(build_data_kb "$build_directory" "$target_directory")"
	((used_kb > limit_gb * 1048576)) || return 0
	if cargo_running; then
		warn "a cargo process is running, so the build data is left alone this time"
		return 0
	fi
	if [[ "$dry_run" -eq 1 ]]; then
		log_line INFO "would run cargo clean: the build data holds $((used_kb / 1048576)) GB, over the $limit_gb GB limit"
		return 0
	fi
	log_line INFO "the build data holds $((used_kb / 1048576)) GB, over the $limit_gb GB limit; emptying $build_directory and $target_directory with cargo clean"
	(cd -- "$repository" && cargo clean --color=never) || warn "cargo clean did not finish"
}

# rustup run leaves a cargo and rustc installed outside rustup first on PATH, so use the toolchain folder itself
toolchain_bin() {
	local cargo_path
	cargo_path="$(rustup which --toolchain "$1" cargo 2>/dev/null)" || return 1
	[[ "$cargo_path" == */cargo ]] || return 1
	printf '%s\n' "${cargo_path%/cargo}"
}

use_pinned_toolchain() {
	local manifest="$1/rust-toolchain.toml" purpose="$2" pinned pinned_bin
	[[ -f "$manifest" ]] || return 0
	pinned="$(sed -n 's/^channel = "\([^"]*\)"$/\1/p' "$manifest")"
	[[ -n "$pinned" ]] || die "could not read the channel from rust-toolchain.toml"
	if pinned_bin="$(toolchain_bin "$pinned")"; then
		export PATH="$pinned_bin:$PATH"
	else
		warn "Rust $pinned from rust-toolchain.toml is not installed through rustup, so the cargo on PATH $purpose; run: rustup toolchain install $pinned"
	fi
}

host_platform() {
	local system
	system="$(uname -s)"
	case "$system" in
	Linux) printf 'linux\n' ;;
	Darwin) printf 'macos\n' ;;
	MINGW* | MSYS* | CYGWIN* | Windows_NT)
		die "Windows is not supported; this script installs on Linux and macOS only"
		;;
	*)
		die "unknown platform: $system; this script installs on Linux and macOS only"
		;;
	esac
}

host_arch() {
	local machine system
	machine="$(uname -m)"
	system="$(uname -s)"
	if [[ "$system" == Darwin && "$machine" == x86_64 && "$(sysctl -in sysctl.proc_translated 2>/dev/null || true)" == 1 ]]; then
		printf 'aarch64\n'
		return 0
	fi
	case "$machine" in
	x86_64 | amd64) printf 'x86_64\n' ;;
	arm64 | aarch64) printf 'aarch64\n' ;;
	*) die "unknown architecture: $machine; supported: x86_64 and aarch64" ;;
	esac
}

workspace_field() {
	local key="$1" manifest="$2/Cargo.toml" field_value
	field_value="$(awk -v key="$key" '
		/^\[/ { is_in_package = ($0 == "[workspace.package]") }
		is_in_package && $1 == key && $2 == "=" {
			gsub(/[",]/, "", $3)
			print $3
			exit
		}
	' "$manifest")"
	[[ -n "$field_value" ]] || die "could not read $key from [workspace.package] in $manifest"
	printf '%s\n' "$field_value"
}

workspace_version() {
	workspace_field version "$1"
}

workspace_rust_version() {
	workspace_field rust-version "$1"
}

sha256_of() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | awk '{print $1}'
	else
		shasum -a 256 "$1" | awk '{print $1}'
	fi
}

sha256_line_of() {
	local file="$1" hash
	hash="$(sha256_of "$file")" || die "could not hash $file"
	printf '%s  %s\n' "$hash" "$(basename "$file")"
}

list_installer_checksums() {
	local dir="$1" sums="$1/sha256.sum" name
	[[ -f "$sums" ]] || die "missing $sums; dist did not produce the installer checksums"
	# dist ends its list with an empty line, which sha256sum reports as malformed once lines follow it
	sed -i.bak '/^[[:space:]]*$/d' "$sums"
	rm -f "$sums.bak"
	# cargo-dist gives its installers no checksum, so its sha256.sum leaves them out
	for name in ownserp-installer.sh ownserp-installer.ps1 ownserp.rb ownserp-npm-package.tar.gz; do
		[[ -f "$dir/$name" ]] || die "missing $dir/$name; dist did not produce every installer"
		if ! awk -v name="$name" '$2 == name || $2 == "*" name { found = 1 } END { exit !found }' "$sums"; then
			sha256_line_of "$dir/$name" >>"$sums"
		fi
	done
}

set_manifest_version() {
	local file="$1" version="$2" stamped_copy
	[[ -f "$file" ]] || die "missing $file"
	require_jq
	stamped_copy="$(mktemp "$(dirname -- "$file")/.stamp.XXXXXX")"
	TEMP_FILES+=("$stamped_copy")
	jq --arg version "$version" '.version = $version | (.packages[]?.version) = $version' "$file" >"$stamped_copy" || {
		rm -f "$stamped_copy"
		die "could not rewrite $file"
	}
	replace_file "$stamped_copy" "$file"
}

version_stamp_kind() {
	case "$1" in
	*.json) printf 'json\n' ;;
	Cargo.lock) printf 'lockfile\n' ;;
	*) printf 'text\n' ;;
	esac
}

version_stamped_files() {
	local kind="$1" file
	for file in "${VERSION_STAMPED_FILES[@]}"; do
		[[ "$kind" == all || "$(version_stamp_kind "$file")" == "$kind" ]] || continue
		printf '%s\n' "$file"
	done
}

stamp_text_file() {
	local path="$1" file="$2" from="$3" to="$4" expression
	case "$file" in
	Cargo.toml) expression="s/^version = \"${from//./\\.}\"$/version = \"$to\"/" ;;
	crates/ownserp/Cargo.toml) expression="s|(ownserp-core = \{ path = \"\.\./ownserp-core\", version = \")[0-9][0-9.]*(\" \})|\1$to\2|" ;;
	README.md) expression="s|^VERSION=[0-9][0-9.]*$|VERSION=$to|" ;;
	Dockerfile) expression="s/org.opencontainers.image.version=\"[0-9.]*\"/org.opencontainers.image.version=\"$to\"/" ;;
	SECURITY.md) expression="s/^- [0-9]+\.[0-9]+\.x: receives/- ${to%.*}.x: receives/" ;;
	UPGRADING.md) expression="s/\[Unreleased\]/$to/g" ;;
	*) die "no version stamp is defined for $file" ;;
	esac
	sed -i.bak -E "$expression" "$path"
	rm -f "$path.bak"
}

stamp_version() {
	local root="$1" from="$2" to="$3" file
	[[ -f "$root/Cargo.toml" ]] || die "missing $root/Cargo.toml"
	while IFS= read -r file; do
		TEMP_FILES+=("$root/$file.bak")
	done < <(version_stamped_files text)
	for file in "${VERSION_STAMPED_FILES[@]}"; do
		[[ -f "$root/$file" ]] || continue
		case "$(version_stamp_kind "$file")" in
		json) set_manifest_version "$root/$file" "$to" ;;
		text) stamp_text_file "$root/$file" "$file" "$from" "$to" ;;
		esac
	done
}

verify_version_stamps() {
	local root="$1" want="$2" mismatch=0 file found_version package
	found_version="$(workspace_version "$root")"
	if [[ "$found_version" != "$want" ]]; then
		warn "Cargo.toml reports $found_version"
		mismatch=1
	fi
	while IFS= read -r file; do
		[[ -f "$root/$file" ]] || continue
		found_version="$(jq -r .version "$root/$file")"
		if [[ "$found_version" != "$want" ]]; then
			warn "$file reports $found_version"
			mismatch=1
		fi
	done < <(version_stamped_files json)
	if [[ -f "$root/Dockerfile" ]] && ! grep -q "org.opencontainers.image.version=\"$want\"" "$root/Dockerfile"; then
		warn "Dockerfile does not label $want"
		mismatch=1
	fi
	local dependency="$root/crates/ownserp/Cargo.toml"
	if [[ -f "$dependency" ]] && ! grep -qF "ownserp-core = { path = \"../ownserp-core\", version = \"$want\" }" "$dependency"; then
		warn "crates/ownserp/Cargo.toml does not require ownserp-core $want"
		mismatch=1
	fi
	if [[ -f "$root/README.md" ]] && ! grep -qF "VERSION=$want" "$root/README.md"; then
		warn "README.md does not show VERSION=$want"
		mismatch=1
	fi
	if [[ -f "$root/SECURITY.md" ]] && ! grep -qF -- "- ${want%.*}.x: receives" "$root/SECURITY.md"; then
		warn "SECURITY.md does not name ${want%.*}.x as the supported line"
		mismatch=1
	fi
	if [[ -f "$root/Cargo.lock" ]]; then
		for package in ownserp ownserp-core; do
			if ! grep -A1 -F "name = \"$package\"" "$root/Cargo.lock" | grep -qF "version = \"$want\""; then
				warn "Cargo.lock does not report $want for $package"
				mismatch=1
			fi
		done
	fi
	[[ "$mismatch" -eq 0 ]] || die "the version stamp did not reach every file for $want"
}

insert_changelog_heading() {
	local root="$1" version="$2" date="$3" stamped_copy heading
	local changelog="$root/CHANGELOG.md"
	heading="## [$version] - $date"
	stamped_copy="$(mktemp "$root/.stamp.XXXXXX")"
	TEMP_FILES+=("$stamped_copy")
	awk -v heading="$heading" '
		!done && /^## \[Unreleased\]/ {
			print "## [Unreleased]"
			print ""
			print heading
			done=1
			next
		}
		!done && /^## \[[0-9]/ { print heading; print ""; done=1 }
		{ print }
		END { if (!done) { print ""; print heading; print "" } }
	' "$changelog" >"$stamped_copy" || {
		rm -f "$stamped_copy"
		die "could not rewrite CHANGELOG.md"
	}
	replace_file "$stamped_copy" "$changelog"
}

add_changelog_link() {
	local root="$1" new="$2" previous="$3" base stamped_copy
	local changelog="$root/CHANGELOG.md"
	base="$(workspace_field repository "$root")/compare"
	if grep -qF "[$new]: $base/v$previous...v$new" "$changelog"; then
		return 0
	fi
	if ! grep -q '^\[Unreleased\]: ' "$changelog"; then
		printf '\n[%s]: %s/v%s...v%s\n' "$new" "$base" "$previous" "$new" >>"$changelog"
		return 0
	fi
	stamped_copy="$(mktemp "$root/.stamp.XXXXXX")"
	TEMP_FILES+=("$stamped_copy")
	awk -v new="$new" -v previous="$previous" -v base="$base" '
		!done && /^\[Unreleased\]: / {
			print "[Unreleased]: " base "/v" new "...HEAD"
			print "[" new "]: " base "/v" previous "...v" new
			done=1
			next
		}
		{ print }
	' "$changelog" >"$stamped_copy" || {
		rm -f "$stamped_copy"
		die "could not rewrite the CHANGELOG.md links"
	}
	replace_file "$stamped_copy" "$changelog"
}

keep_log() {
	local source_log="$1" kept_log="$2"
	if mkdir -p "${kept_log%/*}" && cp -f "$source_log" "$kept_log"; then
		log_line INFO "full output: $kept_log"
	fi
}

check_shell_syntax() {
	local file
	for file in "$@"; do
		"$BASH" -n "$file" || die "syntax error in $file"
	done
}

require_packaged_dist() {
	local version="$1" dir="$2"
	[[ -f "$dir/sha256.sum" ]] || die "missing $dir/sha256.sum; run scripts/rehearse.sh first"
	[[ -f "$dir/ownserp-$version.mcpb" ]] || die "missing $dir/ownserp-$version.mcpb; the packaged files do not belong to $version"
}

require_dist_commit_at_head() {
	local dir="$1" head packaged
	[[ -f "$dir/COMMIT" ]] || die "missing $dir/COMMIT; run scripts/rehearse.sh again"
	head="$(git rev-parse HEAD)"
	packaged="$(<"$dir/COMMIT")"
	[[ "$packaged" == "$head" ]] || die "${dir##*/}/ was packaged from ${packaged:-an unknown commit}, but HEAD is $head; run scripts/rehearse.sh again"
}

host_target() {
	rustc -vV | awk '/^host:/{print $2}'
}

sbom_file_name() {
	printf 'ownserp-%s.cdx.json\n' "$1"
}

TIMEOUT_RUNNER=""
TIMEOUT_RUNNER_CHECKED=0
TIMED_COMMAND_PID=""

find_timeout_runner() {
	local candidate
	[[ $TIMEOUT_RUNNER_CHECKED -eq 0 ]] || return 0
	TIMEOUT_RUNNER_CHECKED=1
	for candidate in timeout gtimeout; do
		if command -v "$candidate" >/dev/null 2>&1; then
			TIMEOUT_RUNNER="$candidate"
			return 0
		fi
	done
	warn "neither timeout nor gtimeout is installed, so a command that hangs is never stopped; $(install_hint coreutils)"
}

wait_for_timed_command() {
	local status=0
	if ((BASH_SUBSHELL > 0)); then
		trap 'stop_timed_command; exit 130' INT
		trap 'stop_timed_command; exit 143' TERM
	fi
	"$@" <&0 &
	TIMED_COMMAND_PID=$!
	wait "$TIMED_COMMAND_PID" || status=$?
	TIMED_COMMAND_PID=""
	return "$status"
}

with_timeout() {
	local seconds="$1"
	shift
	find_timeout_runner
	if [[ -z "$TIMEOUT_RUNNER" ]]; then
		"$@"
		return
	fi
	wait_for_timed_command "$TIMEOUT_RUNNER" --kill-after=10s "${seconds}s" "$@"
}

stop_timed_command() {
	[[ -n "$TIMED_COMMAND_PID" ]] || return 0
	kill -TERM "$TIMED_COMMAND_PID" 2>/dev/null || true
	wait "$TIMED_COMMAND_PID" 2>/dev/null || true
	TIMED_COMMAND_PID=""
}

command_timed_out() {
	[[ "$1" -eq 124 || "$1" -eq 137 ]]
}

shell_command() {
	local line
	printf -v line '%q ' "$@"
	printf '%s\n' "${line% }"
}

absolute_path() {
	local path="$1" base="${2:-$PWD}"
	case "$path" in
	/*) ;;
	*) path="${base%/}/${path#./}" ;;
	esac
	[[ "$path" == / ]] || path="${path%/}"
	printf '%s\n' "$path"
}
