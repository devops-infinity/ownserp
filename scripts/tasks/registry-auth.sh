#!/usr/bin/env bash
set -Eeuo pipefail

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"
source "$REPO/scripts/tasks/lib.sh"
require_bash 4.4

usage() {
	cat <<'USAGE'
Usage: scripts/setup.sh registries

Refresh the registry sessions used by the release steps, taking every
credential from the environment. Nothing is printed except the account name.

  GitHub CLI        GITHUB_TOKEN, read by gh
  MCP Registry      MCP_GITHUB_TOKEN, else GITHUB_PAT, else
                    GITHUB_PERSONAL_ACCESS_TOKEN
  npm               the token already stored in the user npmrc
  crates.io         CARGO_REGISTRY_TOKEN
  ghcr              GITHUB_TOKEN, through gh auth token

Run it once per shell session before publishing. It never writes a secret to
the repository, a command line, or the terminal.

docker login and mcp-publisher login keep a session on this machine. When you
are done publishing, clear them with docker logout ghcr.io and
mcp-publisher logout.
USAGE
}

no_arguments "$@"

github_login() {
	gh api user --jq .login 2>/dev/null
}

if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
	log_line SUCCESS "GitHub CLI is authenticated as $(github_login || echo an account)"
else
	warn "GitHub CLI is not authenticated; set GITHUB_TOKEN or run gh auth login"
fi

if command -v npm >/dev/null 2>&1; then
	if who="$(npm whoami 2>/dev/null)"; then
		log_line SUCCESS "npm is authenticated as $who"
	else
		warn "npm is not authenticated; run bash scripts/tasks/npm-auth-setup.sh once"
	fi
fi

if [[ -n "${CARGO_REGISTRY_TOKEN:-}" ]]; then
	log_line SUCCESS "CARGO_REGISTRY_TOKEN is set for crates.io"
else
	warn "CARGO_REGISTRY_TOKEN is not set; cargo publish will refuse"
fi

if command -v mcp-publisher >/dev/null 2>&1; then
	source_variable=""
	for candidate in MCP_GITHUB_TOKEN GITHUB_PAT GITHUB_PERSONAL_ACCESS_TOKEN; do
		if [[ -n "${!candidate:-}" ]]; then
			source_variable="$candidate"
			break
		fi
	done
	if [[ -n "$source_variable" ]]; then
		if MCP_GITHUB_TOKEN="${!source_variable}" mcp-publisher login github >/dev/null 2>&1; then
			log_line SUCCESS "MCP Registry session refreshed from $source_variable"
		else
			warn "MCP Registry login failed with $source_variable; the token needs the read:org scope"
		fi
	else
		warn "no GitHub PAT in the environment for the MCP Registry"
	fi
fi

if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
	login="$(github_login || true)"
	if [[ -n "$login" ]] && gh auth token 2>/dev/null | docker login ghcr.io -u "$login" --password-stdin >/dev/null 2>&1; then
		log_line SUCCESS "ghcr login refreshed from GITHUB_TOKEN"
	else
		warn "ghcr login was not refreshed; pushes will need docker login"
	fi
fi

log_line INFO "docker login and mcp-publisher login store sessions on this machine; clear them with: docker logout ghcr.io and mcp-publisher logout"
