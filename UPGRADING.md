# Upgrading OwnSERP

This page holds the steps to move from 3.0.0 to the next release. `CHANGELOG.md` lists every change, including the ones that need no step.

On 2.x? Follow the [UPGRADING.md of the v3.0.0 release](https://github.com/devops-infinity/ownserp/blob/v3.0.0/UPGRADING.md) first, then come back here.

## Who is affected

- High impact: anyone who sets a tuning setting, such as a spending cap, through an `OWNSERP_*` environment variable. That covers shell profiles, MCP client entries, service units, Compose files, and container run commands.
- High impact: anyone who runs `serve --http` without a bearer token, or with `require_token` in the profile.
- High impact: anyone who runs several ownserp processes on one ledger folder, or sets `callsPerDay` or `creditsPerDay` in `callers.json`.
- Medium impact: a REST client that reads the status of a reused `runOnceKey` or of describing a tool its caller policy refuses.
- Medium impact: several HTTP clients that share one address and use static bearer tokens.
- Low impact: anyone who keeps extra `env` values in a project-scope ownserp MCP entry and runs `ownserp mcp-config --write --scope project`.
- Low impact: a client whose bearer token has an entry in `callers.json` and reads ledger-wide totals or the account balance from `usage`. It now sees only its own rows.
- Medium impact: anyone who sets `allowed_tools` in the profile, or `tools` in `callers.json`, and calls `batch`.
- Low impact: anyone who passes `OWNSERP_INSTALL_DIR`, `OWNSERP_STALE_DAYS`, or `OWNSERP_STRICT_GATE` to the scripts under `tools/`.

The move takes a few minutes per machine.

## Before you start

- Install the release through the channel you used before. `ownserp update` prints the command for your install.
- Stop every running `ownserp serve` and every other ownserp process that uses the same ledger folder, and start them again after the install. A running process keeps the version it started with, and an older process reads the new ledger rows as a broken chain. `tools/install-local.sh` stops the old `ownserp serve` processes for you, and `ownserp doctor` names any older ownserp process that still runs.
- Run `ownserp doctor` with your usual environment. Its warnings section names every removed variable that is still set, and its problems section names anything `serve` would refuse.
- This release doesn't name a variable from before 3.0.0 in any warning. Such a variable has no effect, so rename it as the v3.0.0 guide says before you install.

## Settings that only the profile sets

This change is breaking.

Before: 13 settings could come from an `OWNSERP_*` environment variable.

After: the binary ignores those variables. Each setting comes from its profile key, or from its flag where one exists:

- `OWNSERP_PACK`: the `pack` profile key, or `--pack`.
- `OWNSERP_USD_PER_1K`: the `usd_per_1k` profile key.
- `OWNSERP_CACHE_TTL_SECS`: the `cache_ttl_secs` profile key, or `--cache-ttl`.
- `OWNSERP_CACHE_MAX_BYTES`: the `cache_max_bytes` profile key.
- `OWNSERP_PER_CALL_CREDIT_CEILING`: the `per_call_credit_ceiling` profile key.
- `OWNSERP_SESSION_BUDGET_CREDITS`: the `session_budget_credits` profile key.
- `OWNSERP_RATE_LIMIT_PER_MINUTE`: the `rate_limit_per_minute` profile key.
- `OWNSERP_ENABLE_BATCH`: the `enable_batch` profile key, or `--enable-batch` and `--no-batch`.
- `OWNSERP_ALLOWED_TOOLS`: the `allowed_tools` profile key, a list of strings, or `--allowed-tools`.
- `OWNSERP_DEFAULT_FRESHNESS`: the `default_freshness` profile key.
- `OWNSERP_AUTO_RESOLVE_LINKS`: the `auto_resolve_links` profile key.
- `OWNSERP_REQUEST_TIMEOUT_SECS`: the `request_timeout_secs` profile key.
- `OWNSERP_REQUIRE_TOKEN`: removed with no replacement.

A process that still sets one of them prints one warning line, such as `ignored removed variables: OWNSERP_CACHE_TTL_SECS is now the cache_ttl_secs profile key`, and the value has no effect. A spending cap set through the environment stops applying. A reachable HTTP server then refuses to start until the profile sets `session_budget_credits`, and a loopback server runs with no cap. `serve --http` requires a bearer token on every bind, loopback included, and a profile that sets `require_token` is refused. Delete the key, run `ownserp token create <name>`, and give the token to each HTTP client, or connect the client over stdio.

The environment keeps `SERPER_API_KEY`, `OWNSERP_PROFILE`, `OWNSERP_BIND`, `OWNSERP_LEDGER_DIR`, `OWNSERP_TOKEN_STORE`, `OWNSERP_BEARER_TOKENS`, `OWNSERP_BEARER_TOKEN_FILE`, `OWNSERP_ALLOWED_HOSTS`, `OWNSERP_IN_CONTAINER`, and `OWNSERP_LOG_FORMAT`. A setting resolves in this order: the flag, then the environment for those names, then the profile, then the default.

Fix: move each value into the profile file, which is `profile.toml` in the config folder or the file `OWNSERP_PROFILE` names. Then delete the variable from every place that sets it.

```toml
session_budget_credits = 5000
per_call_credit_ceiling = 100
```

On Linux and macOS, the profile must belong to the user that runs ownserp or to root, and its group and other users must not be able to write it.

### Containers

Write the profile onto the data volume:

```sh
docker run --rm -v ownserp-data:/var/lib/ownserp --entrypoint sh \
  ghcr.io/devops-infinity/ownserp:latest \
  -c 'printf "session_budget_credits = 5000\nper_call_credit_ceiling = 100\n" > /var/lib/ownserp/profile.toml'
```

Then add `-e OWNSERP_PROFILE=/var/lib/ownserp/profile.toml` to the server's `docker run`, in place of the removed variables.

### Scripts under tools

The scripts under `tools/` take flags in place of three variables:

- `OWNSERP_INSTALL_DIR=<path>`: pass `--dir <path>` to `tools/install-local.sh`, `tools/reinstall.sh`, or `tools/release.sh --package`.
- `OWNSERP_STALE_DAYS=<n>`: pass `--stale-days <n>` to `tools/install-local.sh` or `tools/reinstall.sh`.
- `OWNSERP_STRICT_GATE=1`: run `tools/verify.sh --strict`.

Fix: use the flag in every script, alias, or note that set one of these variables.

## HTTP always needs a bearer token

Before: a loopback server with `require_token = false` in the profile served requests with no token.

After: `serve --http` needs a usable bearer token on every bind, loopback included, for MCP at `/mcp` and REST at `/v1`. A profile that sets `require_token` is refused, and `OWNSERP_REQUIRE_TOKEN` is named in the removed-variables warning with no replacement. stdio needs no token.

Fix:

1. Delete `require_token` from the profile.
2. Run `ownserp token create <name>`. Add `--token-store <path>` when the server reads a store other than the default.
3. Give the token to each HTTP client. `ownserp mcp-config --client <client> --url <URL> --write` writes an entry that reads it from `OWNSERP_BEARER_TOKEN`.
4. Or connect the client over stdio with `ownserp serve`, which needs no token.

## Shared ledgers hold caller limits and the budget across processes

Before: each process counted `callsPerDay` and `creditsPerDay` in its own memory, a restart reset them, and each process applied its own `session_budget_credits` to the shared ledger.

After: ledger rows and claims carry the caller name, and claims carry the process budget. `callsPerDay` and `creditsPerDay` count the caller's ledger rows of the last 24 hours plus its calls in flight in every process on the ledger, across restarts. A call is one recorded request, so each research angle and page read counts toward `callsPerDay`. Processes on one ledger are held to the lowest live `session_budget_credits`. Rows written before the upgrade carry no caller and count for no caller.

Fix:

1. Set the same `session_budget_credits` in every process that shares a ledger folder.
2. Raise `callsPerDay` for a caller that runs `research`, which records one row per angle and per page read.
3. To let one token spend past the shared budget, set `powerCredits` for it in `callers.json`.

## REST status changes

- A `runOnceKey` sent again with other arguments answers `422` with `ownserp.run_once_key_reused`, in place of `409`. A key whose first call still runs keeps `409` with `ownserp.run_once_in_flight`.
- `GET /v1/tools/{name}` for a tool the caller policy refuses answers `403` with the refusal, in place of `404`.

Fix: update any client that branches on these status codes.

## Static tokens wait out a lockout

When five failed tokens lock an address for 30 seconds, a static token from `OWNSERP_BEARER_TOKENS` or a token file is now refused from that address until the lock ends. Before, a correct static token passed during the lock. Store tokens still pass.

Fix: give clients that share one address, such as those behind one NAT or proxy, store tokens from `ownserp token create`.

## Batch follows the tool allow lists

`batch` now refuses a `kind` whose tool the server's `allowed_tools` or the caller's `tools` in `callers.json` leaves out. It answers that tool's error, `ownserp.tool_disabled` or `ownserp.caller_refused`, and sends nothing. Before, `batch` ran every `kind` once `batch` itself was allowed.

Fix: add each search family that callers run through `batch`, such as `search` or `news`, to `allowed_tools` and to the caller's `tools`. Leave a family out to keep it turned off.

## Project MCP entries keep only ownserp variables

`ownserp mcp-config --write --scope project` now drops the `env` values of an existing ownserp entry other than `OWNSERP_*` and `SERPER_API_KEY`, its `envFile`, and a Codex `[mcp_servers.<name>.env]` table. User scope is unchanged.

Fix: set any other variable the server needs in the user-scope entry or the shell that starts the client, not in a project config file.

## Verify the upgrade

1. Run `ownserp --version` and confirm the version you installed.
2. Run `ownserp doctor`. Confirm it prints `problems: none`, names no removed variable under warnings, and shows the `profile` source for each setting you moved.
3. For an HTTP server that callers beyond this machine reach, run `ownserp doctor --http --bind <your bind>` and confirm it prints `problems: none`.

## Roll back

Stop every ownserp process on the ledger. Run `ownserp audit rotate` with this release, so 3.0.0 starts a fresh chain instead of reading rows that carry a caller, then install 3.0.0 through the same channel and start it again. The rotated file keeps the spend history, and the session budget starts again at zero. Put back `require_token = false` only if you need an open loopback server again, and delete the `run-once.jsonl`, `run-once.lock`, and `run-once` entries from the ledger folder, which 3.0.0 does not read.
