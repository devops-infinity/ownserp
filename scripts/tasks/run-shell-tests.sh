#!/usr/bin/env bash
set -Eeuo pipefail

jobs="$1"
shift

if ! command -v xargs >/dev/null 2>&1; then
	jobs=1
fi

log_directory="$(mktemp -d)"
trap 'rm -rf -- "$log_directory"' EXIT

run_file() {
	bats "$2" >"$1/${2##*/}.log" 2>&1 || : >"$1/${2##*/}.failed"
}

if [[ $jobs -gt 1 ]]; then
	export -f run_file
	# shellcheck disable=SC2016
	printf '%s\0' "$@" | xargs -0 -n 1 -P "$jobs" "$BASH" -c 'run_file "$1" "$2"' _ "$log_directory"
else
	for file in "$@"; do
		run_file "$log_directory" "$file"
	done
fi

status=0
for file in "$@"; do
	log="$log_directory/${file##*/}.log"
	cat -- "$log"
	mark=""
	if [[ -e "$log_directory/${file##*/}.failed" || ! -e "$log" ]]; then
		status=1
		mark="-"
	elif grep -q '# skip' "$log"; then
		mark="?"
	fi
	[[ -z "${GATE_PASSED_FILE:-}" ]] || printf '%s%s\n' "$mark" "$file" >>"$GATE_PASSED_FILE"
done
exit "$status"
