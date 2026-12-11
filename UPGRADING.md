# Upgrading OwnSERP

This page holds the steps to move from 3.0.0 to the next release. `CHANGELOG.md` lists every change, including the ones that need no step.

On 2.x? Follow the [UPGRADING.md of the v3.0.0 release](https://github.com/devops-infinity/ownserp/blob/v3.0.0/UPGRADING.md) first, then come back here.

## Who is affected

- High impact: anyone who sets a tuning setting, such as a spending cap, through an `OWNSERP_*` environment variable. That covers shell profiles, MCP client entries, service units, Compose files, and container run commands.
- Low impact: anyone who passes `OWNSERP_INSTALL_DIR`, `OWNSERP_STALE_DAYS`, or `OWNSERP_STRICT_GATE` to the scripts under `tools/`.

The move takes a few minutes per machine.

## Before you start

- Install the release through the channel you used before. `ownserp update` prints the command for your install.
- Stop every running `ownserp serve`, and start it again after the install. A running process keeps the version it started with.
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
- `OWNSERP_REQUIRE_TOKEN`: the `require_token` profile key.

A process that still sets one of them prints one warning line, such as `ignored removed variables: OWNSERP_CACHE_TTL_SECS is now the cache_ttl_secs profile key`, and the value has no effect. A spending cap set through the environment stops applying. A reachable HTTP server then refuses to start until the profile sets `session_budget_credits`, and a loopback server runs with no cap. A server kept open with `OWNSERP_REQUIRE_TOKEN=false` refuses to start until the profile sets `require_token = false`.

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

## Verify the upgrade

1. Run `ownserp --version` and confirm the version you installed.
2. Run `ownserp doctor`. Confirm it prints `problems: none`, names no removed variable under warnings, and shows the `profile` source for each setting you moved.
3. For an HTTP server that callers beyond this machine reach, run `ownserp doctor --http --bind <your bind>` and confirm it prints `problems: none`.

## Roll back

Stop `ownserp serve`, install 3.0.0 through the same channel, and start it again. 3.0.0 reads the same profile keys, so the profile needs no change. The ledger needs no step either.
