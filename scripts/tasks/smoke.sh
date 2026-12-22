#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$REPO/scripts/tasks/lib.sh"
require_bash 4.4
shopt -s inherit_errexit

usage() {
	cat <<'USAGE'
Usage: scripts/smoke.sh [-- BASE_URL]

Call a running OwnSERP server (default http://127.0.0.1:8777) and check its
health routes, its metrics route, the REST tool list, usage report, OpenAPI
document, capabilities, and agent skill, the MCP handshake, tools/list, a
POST to /v1/status, the free tool that reaches Serper, and a GET of
/v1/tasks/<random id>, which must answer a 404 problem with the code
ownserp.bad_request. The status probe passes on HTTP 200, or on an upstream
refusal (ownserp.upstream_failed, ownserp.deadline_exceeded, or
ownserp.rate_limited), because the server answered in its own shape and only
Serper failed. It starts no server. When a probe fails, the first 400 bytes of
the answer are printed, because the server puts its remedy there.

The server requires a bearer token on every route but the health routes, so
the script exits 2 before it probes anything when none of the token settings
below is set.

A bearer token goes over plain http only to a loopback host or a private IP
literal (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16, fc00::/7,
fe80::/10); every other host needs https. A hostname other than localhost
needs https too, because a name can resolve anywhere. Proxy settings and
~/.curlrc are ignored, redirects are not followed, and the token is handed to
curl through a file descriptor, never on its command line.

Environment:
  OWNSERP_BEARER_TOKEN      one bare token, such as the one ownserp token create
                            printed; it wins over the two settings below
  OWNSERP_BEARER_TOKEN_FILE a file of name:token lines, blank lines and # lines
                            skipped; the token of the first entry is sent to
                            every probe, and the file wins over the variable
                            below, as it does in the server
  OWNSERP_BEARER_TOKENS     comma-separated name:token entries; the token of
                            the first entry is sent to every probe
  OWNSERP_PROTOCOL_VERSION  MCP protocol version to announce, default 2025-11-25

Example:
  OWNSERP_BEARER_TOKEN="$(ownserp token create smoke)" scripts/smoke.sh -- http://127.0.0.1:8777

Exit codes:
  0  every check passed
  1  a check failed
  2  the command line was wrong
USAGE
}

BASE=""
while [[ $# -gt 0 ]]; do
	case "$1" in
	-h | --help)
		usage
		exit 0
		;;
	-*)
		usage_error "unknown option: $1"
		;;
	*)
		[[ -z "$BASE" ]] || usage_error "only one base URL is accepted"
		BASE="$1"
		shift
		;;
	esac
done
BASE="${BASE:-http://127.0.0.1:8777}"
BASE="${BASE%/}"
[[ "$BASE" =~ ^https?://[^[:space:]/@]+$ ]] || usage_error "the base URL must look like http://host:port, with no path and no credentials, got: $BASE"

PROTOCOL_VERSION="${OWNSERP_PROTOCOL_VERSION:-2025-11-25}"
[[ "$PROTOCOL_VERSION" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || usage_error "OWNSERP_PROTOCOL_VERSION must look like 2025-11-25, got: $PROTOCOL_VERSION"

require_tool curl "install curl to run the smoke test"
require_tool python3 "install python3 to run the smoke test"

is_private_ipv4() {
	local octet='(0|[1-9][0-9]{0,2})'
	[[ "$1" =~ ^$octet\.$octet\.$octet\.$octet$ ]] || return 1
	local first="${BASH_REMATCH[1]}" second="${BASH_REMATCH[2]}" third="${BASH_REMATCH[3]}" fourth="${BASH_REMATCH[4]}"
	((first <= 255 && second <= 255 && third <= 255 && fourth <= 255)) || return 1
	((first == 10 || (first == 172 && second >= 16 && second <= 31) || (first == 192 && second == 168) || (first == 169 && second == 254)))
}

is_ipv6_groups() {
	[[ -z "$1" || "$1" =~ ^[0-9A-Fa-f]{1,4}(:[0-9A-Fa-f]{1,4})*$ ]]
}

ipv6_group_count() {
	local colons="${1//[^:]/}"
	if [[ -z "$1" ]]; then
		printf '0'
	else
		printf '%d' "$((${#colons} + 1))"
	fi
}

is_private_ipv6() {
	local address="$1" head tail count first
	[[ "$address" =~ ^[0-9A-Fa-f:]+$ ]] || return 1
	if [[ "$address" == *::* ]]; then
		head="${address%%::*}"
		tail="${address#*::}"
		[[ "$tail" != *::* ]] || return 1
		is_ipv6_groups "$head" || return 1
		is_ipv6_groups "$tail" || return 1
		count=$(($(ipv6_group_count "$head") + $(ipv6_group_count "$tail")))
		((count <= 7)) || return 1
	else
		is_ipv6_groups "$address" || return 1
		(($(ipv6_group_count "$address") == 8)) || return 1
	fi
	[[ "$address" != ::* ]] || return 1
	first=$((16#${address%%:*}))
	(((first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80))
}

is_plain_http_origin() {
	local authority="${1#http://}" host port
	if [[ "$authority" == \[* ]]; then
		[[ "$authority" == *\]* ]] || return 1
		host="${authority%%\]*}"
		host="${host#\[}"
		port="${authority#*\]}"
	else
		host="${authority%%:*}"
		port="${authority#"$host"}"
	fi
	[[ "$port" =~ ^(:[0-9]{1,5})?$ ]] || return 1
	if [[ "$authority" == \[* ]]; then
		[[ "$host" == "::1" ]] || is_private_ipv6 "$host"
	else
		[[ "${host,,}" == "localhost" || "$host" == "127.0.0.1" ]] || is_private_ipv4 "$host"
	fi
}

PLAIN_HTTP_ALLOWED=0
if is_plain_http_origin "$BASE"; then
	PLAIN_HTTP_ALLOWED=1
fi

BEARER=""
TOKEN_ENTRY=""
TOKEN_SOURCE=""
if [[ -n "${OWNSERP_BEARER_TOKEN:-}" ]]; then
	TOKEN_SOURCE="OWNSERP_BEARER_TOKEN"
	TOKEN_ENTRY="bearer:$(trim "$OWNSERP_BEARER_TOKEN")"
elif [[ -n "${OWNSERP_BEARER_TOKEN_FILE:-}" ]]; then
	TOKEN_SOURCE="OWNSERP_BEARER_TOKEN_FILE"
	[[ -f "$OWNSERP_BEARER_TOKEN_FILE" && -r "$OWNSERP_BEARER_TOKEN_FILE" ]] || die "$TOKEN_SOURCE is not a readable file: $OWNSERP_BEARER_TOKEN_FILE"
	while IFS= read -r line || [[ -n "$line" ]]; do
		line="$(trim "$line")"
		if [[ -n "$line" && "$line" != \#* ]]; then
			TOKEN_ENTRY="$line"
			break
		fi
	done <"$OWNSERP_BEARER_TOKEN_FILE"
	[[ -n "$TOKEN_ENTRY" ]] || die "$TOKEN_SOURCE holds no name:token line"
elif [[ -n "${OWNSERP_BEARER_TOKENS:-}" ]]; then
	TOKEN_SOURCE="OWNSERP_BEARER_TOKENS"
	TOKEN_ENTRY="$OWNSERP_BEARER_TOKENS"
else
	log_line FAILED "no bearer token is set, and the server requires one on every route but the health routes; create one with ownserp token create <name>, then run OWNSERP_BEARER_TOKEN=<token> scripts/smoke.sh -- $BASE"
	exit 2
fi
BEARER="$(trim "${TOKEN_ENTRY%%,*}")"
[[ "$BEARER" == *:* ]] || die "$TOKEN_SOURCE must hold name:token entries"
BEARER="${BEARER#*:}"
[[ -n "$BEARER" ]] || die "$TOKEN_SOURCE holds an empty token"
[[ "$BEARER" != *[[:cntrl:]]* ]] || die "$TOKEN_SOURCE holds a control character"
if [[ "$BASE" == http://* && $PLAIN_HTTP_ALLOWED -eq 0 ]]; then
	die "refusing to send a bearer token over plain http to $BASE; use https://, a loopback address, or a private IP literal such as 10.0.0.5 or [fd00::1]"
fi
BEARER="${BEARER//\\/\\\\}"
BEARER="${BEARER//\"/\\\"}"

CURL_COMMAND=(curl -q -sS --connect-timeout 3 --max-time 30 --proto '=http,https' --noproxy '*')

curl_public() {
	"${CURL_COMMAND[@]}" --fail-with-body "$@"
}

curl_with_token() {
	"${CURL_COMMAND[@]}" --config <(printf 'header = "Authorization: Bearer %s"\n' "$BEARER") "$@"
}

curl_authorized() {
	curl_with_token --fail-with-body "$@"
}

body_excerpt() {
	head -c 400 | tr -c '[:print:]\n' '?'
}

check() {
	local name="$1" body curl_error
	shift
	if body="$("$@" 2>"$CURL_ERRORS")"; then
		log_line SUCCESS "$name"
	else
		if [[ -n "$body" ]]; then
			log_line INFO "the server answered: $(body_excerpt <<<"$body")"
		fi
		curl_error="$(head -n 1 "$CURL_ERRORS" | tr -c '[:print:]\n' '?')"
		die "$name failed against $BASE${curl_error:+: $curl_error}"
	fi
}

fail_with_body() {
	local file="$1" message="$2"
	if [[ -s "$file" ]]; then
		log_line INFO "the server answered: $(body_excerpt <"$file")"
	fi
	die "$message"
}

INITIALIZE_BODY="$(mktemp)"
TOOLS_BODY="$(mktemp)"
STATUS_BODY="$(mktemp)"
TASK_BODY="$(mktemp)"
CURL_ERRORS="$(mktemp)"
trap 'rm -f -- "$INITIALIZE_BODY" "$TOOLS_BODY" "$STATUS_BODY" "$TASK_BODY" "$CURL_ERRORS"' EXIT

check "healthz" curl_public "$BASE/healthz"
check "startupz" curl_public "$BASE/startupz"
check "readyz" curl_public "$BASE/readyz"
check "metrics" curl_authorized "$BASE/metrics"

curl_authorized -X POST "$BASE/" \
	-H 'content-type: application/json' \
	-H 'accept: application/json, text/event-stream' \
	-d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"$PROTOCOL_VERSION\",\"capabilities\":{},\"clientInfo\":{\"name\":\"ownserp-smoke\",\"version\":\"0\"}}}" \
	>"$INITIALIZE_BODY" || fail_with_body "$INITIALIZE_BODY" "the MCP initialize call failed against $BASE"

curl_authorized -X POST "$BASE/" \
	-H 'content-type: application/json' \
	-H 'accept: application/json, text/event-stream' \
	-H "MCP-Protocol-Version: $PROTOCOL_VERSION" \
	-d '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
	>"$TOOLS_BODY" || fail_with_body "$TOOLS_BODY" "the MCP tools/list call failed against $BASE"

env -u OWNSERP_BEARER_TOKEN -u OWNSERP_BEARER_TOKENS -u OWNSERP_BEARER_TOKEN_FILE python3 -I - "$INITIALIZE_BODY" "$TOOLS_BODY" <<'PYJSON' || die "the MCP answers are not a handshake and a tool list"
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    handshake = json.load(handle)
server = handshake.get("result", {}).get("serverInfo", {})
if not server.get("version"):
    raise SystemExit("initialize answered without a server version")

with open(sys.argv[2], encoding="utf-8") as handle:
    listing = json.load(handle)
tools = listing.get("result", {}).get("tools", [])
if not tools:
    raise SystemExit("tools/list answered with no tools")
print(f"server {server['version']}, {len(tools)} tools")
PYJSON
log_line SUCCESS "mcp handshake and tools/list"

check "rest tool list" curl_authorized "$BASE/v1/scripts/tasks"
check "rest usage" curl_authorized "$BASE/v1/usage"
check "openapi document" curl_authorized "$BASE/v1/openapi.json"
check "rest capabilities" curl_authorized "$BASE/v1/capabilities"
check "agent skill" curl_authorized "$BASE/v1/skill"
log_line SUCCESS "rest tool list, usage report, and openapi document"

STATUS_CODE="$(curl_with_token -o "$STATUS_BODY" -w '%{http_code}' -X POST \
	-H 'content-type: application/json' \
	-d '{}' \
	"$BASE/v1/status" 2>"$CURL_ERRORS")" || {
		curl_error="$(head -n 1 "$CURL_ERRORS" | tr -c '[:print:]\n' '?')"
		die "rest status failed against $BASE${curl_error:+: $curl_error}"
	}
STATUS_CHECK=0
env -u OWNSERP_BEARER_TOKEN -u OWNSERP_BEARER_TOKENS -u OWNSERP_BEARER_TOKEN_FILE python3 -I - "$STATUS_BODY" "$STATUS_CODE" <<'PYJSON' || STATUS_CHECK=$?
import json
import sys

UPSTREAM_REFUSALS = (
    "ownserp.upstream_failed",
    "ownserp.deadline_exceeded",
    "ownserp.rate_limited",
)

try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        body = json.load(handle)
except ValueError:
    raise SystemExit("the status answer is not JSON")
status = int(sys.argv[2])
if not isinstance(body, dict):
    raise SystemExit("the status answer is not a JSON object")
if status == 200:
    raise SystemExit(0)
code = body.get("code", "")
if code in UPSTREAM_REFUSALS:
    print(f"status: HTTP {status} {code}")
    raise SystemExit(10)
raise SystemExit(f"the status answer is HTTP {status} {code or 'with no code'}")
PYJSON
case "$STATUS_CHECK" in
0) ;;
10) log_line WARNING "rest status reached the server, but its call to Serper was refused; the server itself answered" ;;
*) fail_with_body "$STATUS_BODY" "rest status answered HTTP $STATUS_CODE with neither a status nor an upstream refusal from $BASE" ;;
esac
log_line SUCCESS "rest status"

TASK_ID="$(env -u OWNSERP_BEARER_TOKEN -u OWNSERP_BEARER_TOKENS -u OWNSERP_BEARER_TOKEN_FILE python3 -I -c 'import uuid; print(uuid.uuid4())')"
TASK_CODE="$(curl_with_token -o "$TASK_BODY" -w '%{http_code}' "$BASE/v1/tasks/$TASK_ID" 2>"$CURL_ERRORS")" || {
	curl_error="$(head -n 1 "$CURL_ERRORS" | tr -c '[:print:]\n' '?')"
	die "unknown task failed against $BASE${curl_error:+: $curl_error}"
}
env -u OWNSERP_BEARER_TOKEN -u OWNSERP_BEARER_TOKENS -u OWNSERP_BEARER_TOKEN_FILE python3 -I - "$TASK_BODY" "$TASK_CODE" <<'PYJSON' || fail_with_body "$TASK_BODY" "an unknown task answered HTTP $TASK_CODE, not a 404 problem with ownserp.bad_request, from $BASE"
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        body = json.load(handle)
except ValueError:
    raise SystemExit("the unknown task answer is not JSON")
if int(sys.argv[2]) != 404:
    raise SystemExit(f"the unknown task answer is HTTP {sys.argv[2]}")
if not isinstance(body, dict) or body.get("code") != "ownserp.bad_request":
    raise SystemExit("the unknown task answer names no ownserp.bad_request code")
PYJSON
log_line SUCCESS "unknown task"

log_line SUCCESS "smoke test passed against $BASE"
