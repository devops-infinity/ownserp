#!/usr/bin/env bats

load helpers

setup() {
	common_setup
	mkdir -p "$BATS_TEST_TMPDIR/tmp"
	command -v python3 >/dev/null || skip "python3 is not installed"
	command -v curl >/dev/null || skip "curl is not installed"
	SERVER_PID=""
}

teardown() {
	if [[ -n "$SERVER_PID" ]]; then
		kill "$SERVER_PID" 2>/dev/null || true
		wait "$SERVER_PID" 2>/dev/null || true
	fi
}

start_server() {
	local mode="$1"
	cat >"$BATS_TEST_TMPDIR/server.py" <<'PYSERVER'
import http.server
import json
import sys

MODE = sys.argv[2]


class StubRequestHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send_body(self, status, body, content_type="application/json"):
        encoded_body = body.encode()
        self.send_response(status)
        self.send_header("content-type", content_type)
        self.send_header("content-length", str(len(encoded_body)))
        self.end_headers()
        self.wfile.write(encoded_body)

    def authorized(self):
        return self.headers.get("authorization") == "Bearer secret"

    def do_GET(self):
        if self.path in ("/healthz", "/startupz", "/readyz"):
            self.send_body(200, "ok", "text/plain")
        elif self.path == "/v1/usage" and MODE == "nousage":
            self.send_body(404, "{}")
        elif self.path == "/v1/capabilities" and MODE == "nocapabilities":
            self.send_body(404, "{}")
        elif self.path == "/v1/skill" and MODE == "noskill":
            self.send_body(404, "{}")
        elif self.path.startswith("/v1/tasks/") and self.authorized():
            if MODE == "taskfound":
                self.send_body(200, json.dumps({"taskId": self.path.rsplit("/", 1)[-1], "status": "working"}))
            else:
                self.send_body(404, json.dumps({"status": 404, "code": "ownserp.bad_request", "remedy": "start the call again"}))
        elif self.path in ("/metrics", "/v1/tools", "/v1/usage", "/v1/openapi.json", "/v1/capabilities", "/v1/skill"):
            if self.authorized():
                self.send_body(200, "ok", "text/plain")
            else:
                self.send_body(401, json.dumps({"remedy": "send the bearer token from your token file" + "Q" * 600}))
        else:
            self.send_body(404, "{}")

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))))
        if not self.authorized():
            self.send_body(401, "{}")
        elif self.path == "/v1/status":
            if request != {}:
                self.send_body(400, json.dumps({"code": "ownserp.bad_request"}))
            elif MODE == "statusrefused":
                self.send_body(502, json.dumps({"code": "ownserp.upstream_failed", "remedy": "retry later"}))
            elif MODE == "statusbroken":
                self.send_body(400, json.dumps({"code": "ownserp.bad_request", "remedy": "the status route refused the call"}))
            elif MODE == "statusnotjson":
                self.send_body(200, "ok", "text/plain")
            else:
                self.send_body(200, json.dumps({"status": "operational", "cost": {"credits": 0}}))
        elif request.get("method") == "initialize":
            self.send_body(
                200,
                json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"serverInfo": {"name": "stub", "version": "9.9.9"}}}),
            )
        elif MODE == "empty":
            self.send_body(200, json.dumps({"jsonrpc": "2.0", "id": 2, "result": {"tools": []}}))
        else:
            self.send_body(200, json.dumps({"jsonrpc": "2.0", "id": 2, "result": {"tools": [{"name": "search"}]}}))


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), StubRequestHandler)
with open(sys.argv[1], "w") as handle:
    handle.write(str(server.server_address[1]))
server.serve_forever()
PYSERVER
	python3 "$BATS_TEST_TMPDIR/server.py" "$BATS_TEST_TMPDIR/port" "$mode" >/dev/null 2>&1 3>&- &
	SERVER_PID=$!
	local _
	for _ in {1..50}; do
		[[ -s "$BATS_TEST_TMPDIR/port" ]] && break
		sleep 0.1
	done
	[[ -s "$BATS_TEST_TMPDIR/port" ]] || {
		printf 'the stub server did not write its port\n' >&2
		return 1
	}
	BASE_URL="http://127.0.0.1:$(cat "$BATS_TEST_TMPDIR/port")"
}

@test "smoke help exits zero and documents the token handling and the exit codes" {
	run "$REPO/scripts/tasks/smoke.sh" --help
	[ "$status" -eq 0 ]
	[[ "$output" == *"Usage: scripts/smoke.sh [-- BASE_URL]"* ]]
	[[ "$output" == *"OWNSERP_BEARER_TOKENS"* ]]
	[[ "$output" == *"OWNSERP_BEARER_TOKEN_FILE"* ]]
	[[ "$output" == *"OWNSERP_BEARER_TOKEN "* ]]
	[[ "$output" == *"ownserp token create"* ]]
	[[ "$output" == *"first 400 bytes"* ]]
	[[ "$output" == *"POST to /v1/status"* ]]
	[[ "$output" == *"ownserp.upstream_failed"* ]]
	[[ "$output" == *"over plain http to every local address and local name"* ]]
	[[ "$output" == *"/v1/tasks/<random id>"* ]]
	[[ "$output" == *"exits 2 before it probes anything"* ]]
	[[ "$output" == *"Exit codes:"* ]]
}

# shellcheck disable=SC2016 # the pattern names a variable of the script
@test "smoke asks only for routes the server has" {
	local core="$REPO/crates/ownserp-core/src" path tool probed=0
	while IFS= read -r path; do
		path="${path#\$BASE}"
		path="${path/\$TASK_ID/\{taskId\}}"
		probed=$((probed + 1))
		[[ "$path" != / ]] || continue
		tool="${path#/v1/}"
		grep -qF "_PATH: &str = \"$path\";" "$core/server/rest.rs" || grep -qE "(name:|_TOOL: &str =) \"$tool\"[,;]" "$core/tools/specs.rs" || {
			printf 'no route of the server is %s\n' "$path" >&2
			return 1
		}
	done < <(grep -oE '\$BASE/[^" ]*' "$REPO/scripts/tasks/smoke.sh")
	[ "$probed" -ge 12 ]
}

@test "smoke usage errors exit 2" {
	run "$REPO/scripts/tasks/smoke.sh" --nonsense
	[ "$status" -eq 2 ]
	[[ "$output" == *"unknown option: --nonsense"* ]]
	run "$REPO/scripts/tasks/smoke.sh" http://127.0.0.1:1 http://127.0.0.1:2
	[ "$status" -eq 2 ]
	[[ "$output" == *"only one base URL"* ]]
	OWNSERP_PROTOCOL_VERSION=latest run "$REPO/scripts/tasks/smoke.sh" http://127.0.0.1:1
	[ "$status" -eq 2 ]
	[[ "$output" == *"OWNSERP_PROTOCOL_VERSION must look like"* ]]
}

@test "smoke refuses a base URL that is not a bare http or https origin" {
	local url
	for url in ftp://example.test http://127.0.0.1:8777/mcp "http://user:pass@127.0.0.1:8777" "http://" "127.0.0.1:8777"; do
		run "$REPO/scripts/tasks/smoke.sh" "$url"
		[ "$status" -eq 2 ]
		[[ "$output" == *"the base URL must look like http://host:port"* ]]
	done
}

@test "smoke refuses to send a token over plain http to another host" {
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" http://example.test:8777
	[ "$status" -eq 1 ]
	[[ "$output" == *"refusing to send a bearer token over plain http"* ]]
}

fake_unreachable_curl() {
	cat >"$BATS_TEST_TMPDIR/fake/curl" <<'CURL'
#!/bin/sh
echo "curl: (7) fake curl reached no host" >&2
exit 7
CURL
	chmod +x "$BATS_TEST_TMPDIR/fake/curl"
}

@test "smoke sends a token over plain http to every local address and local name" {
	fake_unreachable_curl
	local url
	for url in http://127.0.0.1:8777 http://localhost:8777 "http://[::1]:8777" \
		http://10.0.0.5:8777 http://10.255.255.255 http://192.168.1.2 http://192.168.0.1:8777 \
		http://172.16.0.1 http://172.31.255.254:8777 http://169.254.1.1 \
		"http://[fd00::1]:8777" "http://[FD00::1]" "http://[fc00::1]" "http://[fe80::1]:8777" \
		"http://[febf::1]" "http://[fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]" "http://[fd00:0:0:0:0:0:0:1]" \
		"http://[fd00:1:2:3:4:5:6::]" "http://[::ffff:10.0.0.1]" "http://[fd00::10.0.0.1]" \
		http://127.0.0.2:8777 http://100.64.0.1:8777 http://192.168.1.5:8777 http://nas.lan:8777 http://NAS.LAN \
		http://nas:8777 http://app.localhost:3000 http://localhost.localdomain:8777 http://ownserp.local:8777 \
		http://ownserp.internal:8777 http://ownserp.home.arpa https://search.example.test; do
		PATH="$BATS_TEST_TMPDIR/fake:$PATH" OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$url"
		[ "$status" -eq 1 ]
		[[ "$output" != *"refusing to send a bearer token"* ]]
		[[ "$output" == *"healthz failed against $url"* ]]
	done
}

@test "smoke refuses a token over plain http to a public host or a malformed one" {
	fake_unreachable_curl
	local url
	for url in http://172.32.0.1 http://172.15.255.255 http://192.169.1.2 http://11.0.0.1 http://8.8.8.8 \
		http://0.0.0.0:8777 http://example.com http://10.0.0.1.evil.com http://0x08080808 http://134744072 http://010.0.0.1 \
		http://10.0.0.01 http://10.1 http://10.0.0.256 http://10.0.0.5:8777:1 http://10.0.0.5: \
		http://10.0.0.5:123456 http://10.0.0.5:80a http://nas.lan:80a http://nas.lan.example.com \
		'http://nas\.example.com' http://example。com "http://[nas.lan]" "http://[2001:db8::1]" "http://[::ffff:8.8.8.8]" \
		"http://[fe80::1%25en0]:8777" "http://[fe80::1%en0]" "http://[0fd00::1]" "http://[fd00::1" \
		"http://[fd00::1]evil.com" "http://[::1]evil.com" "http://[fec0::1]" "http://[fd00:::1]" \
		"http://[fd00::1::2]" "http://[:fd00::1]" "http://[fd00::1:]" "http://[fd00:1:2:3:4:5:6:7:8]" \
		"http://[fd00:1:2:3:4:5:6:7::]" "http://[::]"; do
		PATH="$BATS_TEST_TMPDIR/fake:$PATH" OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$url"
		[ "$status" -eq 1 ]
		[[ "$output" == *"refusing to send a bearer token over plain http to $url; use https://, or a local address or a local name"* ]]
	done
}

@test "smoke refuses a lookalike of a loopback host for a token over http" {
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" http://localhost.example.test:8777
	[ "$status" -eq 1 ]
	[[ "$output" == *"refusing to send a bearer token over plain http"* ]]
}

@test "smoke refuses a token that holds a control character" {
	OWNSERP_BEARER_TOKENS=$'smoke:a\nb' run "$REPO/scripts/tasks/smoke.sh" http://127.0.0.1:1
	[ "$status" -eq 1 ]
	[[ "$output" == *"control character"* ]]
}

@test "smoke says which probe failed when nothing listens" {
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" http://127.0.0.1:1
	[ "$status" -eq 1 ]
	[[ "$output" == *"healthz failed against http://127.0.0.1:1"* ]]
}

@test "smoke keeps the first line of the curl error in the failure message" {
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" http://127.0.0.1:1
	[ "$status" -eq 1 ]
	[[ "$output" == *"healthz failed against http://127.0.0.1:1: curl: ("* ]]
	start_server ok
	OWNSERP_BEARER_TOKENS=smoke:wrong run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"metrics failed against $BASE_URL: curl: (22) "*"401"* ]]
}

@test "smoke passes against a server that accepts the token" {
	start_server ok
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"mcp handshake and tools/list"* ]]
	[[ "$output" == *"readyz"* ]]
	[[ "$output" == *"rest usage"* ]]
	[[ "$output" == *"rest tool list, usage report, and openapi document"* ]]
	[[ "$output" == *"smoke test passed against $BASE_URL"* ]]
}

@test "smoke sends OWNSERP_BEARER_TOKEN as it is and prefers it over the other sources" {
	start_server ok
	printf 'smoke:wrong\n' >"$BATS_TEST_TMPDIR/tokens"
	chmod 600 "$BATS_TEST_TMPDIR/tokens"
	OWNSERP_BEARER_TOKEN=" secret " OWNSERP_BEARER_TOKEN_FILE="$BATS_TEST_TMPDIR/tokens" OWNSERP_BEARER_TOKENS=smoke:wrong run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	OWNSERP_BEARER_TOKEN=secret run "$REPO/scripts/tasks/smoke.sh" http://example.test:8777
	[ "$status" -eq 1 ]
	[[ "$output" == *"refusing to send a bearer token over plain http"* ]]
}

@test "smoke sends only the first token of a list and trims it" {
	start_server ok
	OWNSERP_BEARER_TOKENS=" smoke:secret ,other:other-token" run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
}

@test "smoke exits 2 before any probe when no token is set and names the command that creates one" {
	start_server ok
	run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 2 ]
	[[ "$output" == *"no bearer token is set"* ]]
	[[ "$output" == *"ownserp token create <name>"* ]]
	[[ "$output" != *"healthz"* ]]
	OWNSERP_BEARER_TOKEN=" " run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"OWNSERP_BEARER_TOKEN holds an empty token"* ]]
}

@test "smoke fails at metrics when the server refuses the token" {
	start_server ok
	OWNSERP_BEARER_TOKENS=smoke:wrong run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"[SUCCESS] readyz"* ]]
	[[ "$output" == *"metrics failed against $BASE_URL"* ]]
	[[ "$output" != *"readyz failed"* ]]
}

@test "smoke prints the first 400 bytes of the body of a failed probe" {
	start_server ok
	OWNSERP_BEARER_TOKENS=smoke:wrong run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the server answered: {\"remedy\": \"send the bearer token from your token file"* ]]
	local filler
	filler="$(grep -o 'Q' <<<"$output" | wc -l)"
	[ "$filler" -gt 300 ]
	[ "$filler" -lt 400 ]
}

@test "smoke reports the usage probe when the REST usage route is missing" {
	start_server nousage
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"rest usage failed against $BASE_URL"* ]]
}

@test "smoke probes the capabilities and skill routes" {
	start_server ok
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"[SUCCESS] rest capabilities"* ]]
	[[ "$output" == *"[SUCCESS] agent skill"* ]]
}

@test "smoke reports the capabilities probe when the route is missing" {
	start_server nocapabilities
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"rest capabilities failed against $BASE_URL"* ]]
}

@test "smoke reports the skill probe when the route is missing" {
	start_server noskill
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"agent skill failed against $BASE_URL"* ]]
}

@test "smoke reads the first entry of OWNSERP_BEARER_TOKEN_FILE and skips comments and blank lines" {
	start_server ok
	printf '# smoke token\n\n  \nsmoke:secret\nother:other-token\n' >"$BATS_TEST_TMPDIR/tokens"
	chmod 600 "$BATS_TEST_TMPDIR/tokens"
	OWNSERP_BEARER_TOKEN_FILE="$BATS_TEST_TMPDIR/tokens" run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"smoke test passed against $BASE_URL"* ]]
}

@test "smoke prefers the token file over OWNSERP_BEARER_TOKENS" {
	start_server ok
	printf 'smoke:secret\n' >"$BATS_TEST_TMPDIR/tokens"
	OWNSERP_BEARER_TOKEN_FILE="$BATS_TEST_TMPDIR/tokens" OWNSERP_BEARER_TOKENS=smoke:wrong run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
}

@test "smoke refuses a token file that is missing or holds no entry" {
	OWNSERP_BEARER_TOKEN_FILE="$BATS_TEST_TMPDIR/absent" run "$REPO/scripts/tasks/smoke.sh" http://127.0.0.1:1
	[ "$status" -eq 1 ]
	[[ "$output" == *"OWNSERP_BEARER_TOKEN_FILE is not a readable file"* ]]
	printf '# only a comment\n\n' >"$BATS_TEST_TMPDIR/tokens"
	OWNSERP_BEARER_TOKEN_FILE="$BATS_TEST_TMPDIR/tokens" run "$REPO/scripts/tasks/smoke.sh" http://127.0.0.1:1
	[ "$status" -eq 1 ]
	[[ "$output" == *"OWNSERP_BEARER_TOKEN_FILE holds no name:token line"* ]]
	printf 'bare-token-without-name\n' >"$BATS_TEST_TMPDIR/tokens"
	OWNSERP_BEARER_TOKEN_FILE="$BATS_TEST_TMPDIR/tokens" run "$REPO/scripts/tasks/smoke.sh" http://127.0.0.1:1
	[ "$status" -eq 1 ]
	[[ "$output" == *"OWNSERP_BEARER_TOKEN_FILE must hold name:token entries"* ]]
}

@test "smoke keeps a file token off the curl command line" {
	start_server ok
	printf 'smoke:secret\n' >"$BATS_TEST_TMPDIR/tokens"
	cat >"$BATS_TEST_TMPDIR/fake/curl" <<CURL
#!/bin/sh
echo "\$*" >>"$BATS_TEST_TMPDIR/curl-arguments"
exec "$(command -v curl)" "\$@"
CURL
	chmod +x "$BATS_TEST_TMPDIR/fake/curl"
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" OWNSERP_BEARER_TOKEN_FILE="$BATS_TEST_TMPDIR/tokens" run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	run grep -q 'secret' "$BATS_TEST_TMPDIR/curl-arguments"
	[ "$status" -ne 0 ]
}

@test "smoke fails when tools/list answers with no tools" {
	start_server empty
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the MCP answers are not a handshake and a tool list"* ]]
	[[ "$output" != *"smoke test passed"* ]]
}

@test "smoke keeps the token off the curl command line" {
	start_server ok
	cat >"$BATS_TEST_TMPDIR/fake/curl" <<CURL
#!/bin/sh
echo "\$*" >>"$BATS_TEST_TMPDIR/curl-arguments"
exec "$(command -v curl)" "\$@"
CURL
	chmod +x "$BATS_TEST_TMPDIR/fake/curl"
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	[ -s "$BATS_TEST_TMPDIR/curl-arguments" ]
	run grep -q 'secret' "$BATS_TEST_TMPDIR/curl-arguments"
	[ "$status" -ne 0 ]
	grep -q -- '--config' "$BATS_TEST_TMPDIR/curl-arguments"
}

@test "smoke ignores proxy variables and ~/.curlrc for a loopback server" {
	start_server ok
	printf 'proxy = "http://127.0.0.1:1"\nfail-with-body\n' >"$HOME/.curlrc"
	http_proxy=http://127.0.0.1:1 HTTP_PROXY=http://127.0.0.1:1 ALL_PROXY=http://127.0.0.1:1 all_proxy=http://127.0.0.1:1 \
		no_proxy= NO_PROXY= OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
}

@test "smoke gives its Python child none of the bearer token variables" {
	start_server ok
	printf 'smoke:secret\n' >"$BATS_TEST_TMPDIR/tokens"
	cat >"$BATS_TEST_TMPDIR/fake/python3" <<PYTHON
#!/bin/sh
env | sed -n 's/^\(OWNSERP_BEARER[A-Z_]*\)=.*/\1/p' >"$BATS_TEST_TMPDIR/python-token-variables"
exec "$(command -v python3)" "\$@"
PYTHON
	chmod +x "$BATS_TEST_TMPDIR/fake/python3"
	PATH="$BATS_TEST_TMPDIR/fake:$PATH" OWNSERP_BEARER_TOKEN=secret OWNSERP_BEARER_TOKEN_FILE="$BATS_TEST_TMPDIR/tokens" \
		OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	[ -f "$BATS_TEST_TMPDIR/python-token-variables" ]
	[ ! -s "$BATS_TEST_TMPDIR/python-token-variables" ]
}

@test "smoke leaves no temp file and writes the token to no file" {
	start_server ok
	TMPDIR="$BATS_TEST_TMPDIR/tmp" OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	[ -z "$(ls -A "$BATS_TEST_TMPDIR/tmp")" ]
}

@test "smoke posts an empty object to /v1/status and passes on HTTP 200" {
	start_server ok
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"[SUCCESS] rest status"* ]]
	[[ "$output" != *"its call to Serper was refused"* ]]
}

@test "smoke passes the status probe on an upstream refusal and says Serper refused the call" {
	start_server statusrefused
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"status: HTTP 502 ownserp.upstream_failed"* ]]
	[[ "$output" == *"[WARNING] rest status reached the server, but its call to Serper was refused"* ]]
	[[ "$output" == *"[SUCCESS] rest status"* ]]
	[[ "$output" == *"smoke test passed against $BASE_URL"* ]]
}

@test "smoke fails the status probe on any other refusal and prints the body" {
	start_server statusbroken
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the status answer is HTTP 400 ownserp.bad_request"* ]]
	[[ "$output" == *"the server answered: {\"code\": \"ownserp.bad_request\", \"remedy\": \"the status route refused the call\"}"* ]]
	[[ "$output" == *"rest status answered HTTP 400 with neither a status nor an upstream refusal from $BASE_URL"* ]]
	[[ "$output" != *"smoke test passed"* ]]
}

@test "smoke fails the status probe when the answer is not JSON" {
	start_server statusnotjson
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the status answer is not JSON"* ]]
	[[ "$output" != *"smoke test passed"* ]]
}

@test "smoke reads a random task id and passes on the unknown-task problem" {
	start_server ok
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 0 ]
	[[ "$output" == *"[SUCCESS] unknown task"* ]]
}

@test "smoke fails the task probe when an unknown task does not answer the 404 problem" {
	start_server taskfound
	OWNSERP_BEARER_TOKENS=smoke:secret run "$REPO/scripts/tasks/smoke.sh" "$BASE_URL"
	[ "$status" -eq 1 ]
	[[ "$output" == *"the unknown task answer is HTTP 200"* ]]
	[[ "$output" == *"an unknown task answered HTTP 200, not a 404 problem with ownserp.bad_request, from $BASE_URL"* ]]
	[[ "$output" != *"smoke test passed"* ]]
}
