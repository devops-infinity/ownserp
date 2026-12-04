#!/usr/bin/env bash

log_line() { printf '%s [%s] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" "$2" >&2; }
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

remove_stale_install_temps() {
	[[ -d "$1" ]] || return 0
	find "$1" -maxdepth 1 -type f -name '.ownserp.new.*' -mmin +60 -exec rm -f -- {} +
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
	die "bash $1 or newer is required, but this shell is $BASH_VERSION"
}

require_tool() {
	local tool="$1" hint="$2"
	command -v "$tool" >/dev/null 2>&1 && return 0
	die "$tool is not installed; $hint"
}

require_cargo() {
	require_tool cargo "install Rust from https://rustup.rs"
}

require_jq() {
	require_tool jq "run: brew install jq"
}

require_stale_days() {
	[[ "$1" =~ ^[0-9]+$ ]] || usage_error "stale days must be a whole number, got: $1"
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
	local file="$1" version="$2" tmp
	[[ -f "$file" ]] || die "missing $file"
	require_jq
	tmp="$(mktemp "$(dirname -- "$file")/.stamp.XXXXXX")"
	TEMP_FILES+=("$tmp")
	jq --arg version "$version" '.version = $version | (.packages[]?.version) = $version' "$file" >"$tmp" || {
		rm -f "$tmp"
		die "could not rewrite $file"
	}
	replace_file "$tmp" "$file"
}

stamp_version() {
	local root="$1" from="$2" to="$3"
	local manifest="$root/Cargo.toml"
	[[ -f "$manifest" ]] || die "missing $manifest"
	TEMP_FILES+=("$manifest.bak" "$root/crates/ownserp/Cargo.toml.bak" "$root/README.md.bak" "$root/Dockerfile.bak")
	sed -i.bak "s/^version = \"${from//./\\.}\"$/version = \"$to\"/" "$manifest"
	rm -f "$manifest.bak"
	local dependency="$root/crates/ownserp/Cargo.toml"
	if [[ -f "$dependency" ]]; then
		sed -i.bak -E "s|(ownserp-core = \{ path = \"\.\./ownserp-core\", version = \")[0-9][0-9.]*(\" \})|\1$to\2|" "$dependency"
		rm -f "$dependency.bak"
	fi
	local readme="$root/README.md"
	if [[ -f "$readme" ]]; then
		sed -i.bak -E "s|^VERSION=[0-9][0-9.]*$|VERSION=$to|" "$readme"
		rm -f "$readme.bak"
	fi
	local manifest_file
	for manifest_file in server.json mcpb/manifest.json; do
		if [[ -f "$root/$manifest_file" ]]; then
			set_manifest_version "$root/$manifest_file" "$to"
		fi
	done
	local dockerfile="$root/Dockerfile"
	if [[ -f "$dockerfile" ]]; then
		sed -i.bak "s/org.opencontainers.image.version=\"[0-9.]*\"/org.opencontainers.image.version=\"$to\"/" "$dockerfile"
		rm -f "$dockerfile.bak"
	fi
}

verify_version_stamps() {
	local root="$1" want="$2" mismatch=0 file actual package
	actual="$(workspace_version "$root")"
	if [[ "$actual" != "$want" ]]; then
		warn "Cargo.toml reports $actual"
		mismatch=1
	fi
	for file in server.json mcpb/manifest.json; do
		[[ -f "$root/$file" ]] || continue
		actual="$(jq -r .version "$root/$file")"
		if [[ "$actual" != "$want" ]]; then
			warn "$file reports $actual"
			mismatch=1
		fi
	done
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
	local root="$1" version="$2" date="$3" tmp heading
	local changelog="$root/CHANGELOG.md"
	heading="## [$version] - $date"
	tmp="$(mktemp "$root/.stamp.XXXXXX")"
	TEMP_FILES+=("$tmp")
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
	' "$changelog" >"$tmp" || {
		rm -f "$tmp"
		die "could not rewrite CHANGELOG.md"
	}
	replace_file "$tmp" "$changelog"
}

add_changelog_link() {
	local root="$1" new="$2" previous="$3" base tmp
	local changelog="$root/CHANGELOG.md"
	base="$(workspace_field repository "$root")/compare"
	if grep -qF "[$new]: $base/v$previous...v$new" "$changelog"; then
		return 0
	fi
	if ! grep -q '^\[Unreleased\]: ' "$changelog"; then
		printf '\n[%s]: %s/v%s...v%s\n' "$new" "$base" "$previous" "$new" >>"$changelog"
		return 0
	fi
	tmp="$(mktemp "$root/.stamp.XXXXXX")"
	TEMP_FILES+=("$tmp")
	awk -v new="$new" -v previous="$previous" -v base="$base" '
		!done && /^\[Unreleased\]: / {
			print "[Unreleased]: " base "/v" new "...HEAD"
			print "[" new "]: " base "/v" previous "...v" new
			done=1
			next
		}
		{ print }
	' "$changelog" >"$tmp" || {
		rm -f "$tmp"
		die "could not rewrite the CHANGELOG.md links"
	}
	replace_file "$tmp" "$changelog"
}

keep_log() {
	local source_log="$1" kept_log="$2"
	if mkdir -p "${kept_log%/*}" && cp -f "$source_log" "$kept_log"; then
		log_line INFO "full output: $kept_log"
	fi
}

gitleaks_has_dir_command() {
	grep -Eq '^[[:space:]]+dir[[:space:]]' <<<"$(gitleaks --help 2>&1 || true)"
}

check_shell_syntax() {
	local file
	for file in "$@"; do
		"$BASH" -n "$file" || die "syntax error in $file"
	done
}

require_packaged_dist() {
	local version="$1" dir="$2"
	[[ -f "$dir/sha256.sum" ]] || die "missing $dir/sha256.sum; run tools/release.sh --package first"
	[[ -f "$dir/ownserp-$version.mcpb" ]] || die "missing $dir/ownserp-$version.mcpb; the packaged files do not belong to $version"
}

require_dist_commit_at_head() {
	local dir="$1" head packaged
	[[ -f "$dir/COMMIT" ]] || die "missing $dir/COMMIT; run tools/release.sh --package again"
	head="$(git rev-parse HEAD)"
	packaged="$(<"$dir/COMMIT")"
	[[ "$packaged" == "$head" ]] || die "${dir##*/}/ was packaged from ${packaged:-an unknown commit}, but HEAD is $head; run tools/release.sh --package again"
}

host_target() {
	rustc -vV | awk '/^host:/{print $2}'
}

sbom_file_name() {
	printf 'ownserp-%s.cdx.json\n' "$1"
}
