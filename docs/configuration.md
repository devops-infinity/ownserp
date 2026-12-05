# Configuration

OwnSERP reads its settings from four places: command line flags, environment variables, a TOML profile file, and built-in defaults. The API key can also come from the OS keychain. `ownserp doctor` and `ownserp config show` print every resolved value and where it came from, with the key masked.

## Precedence

- A flag wins over an environment variable.
- An environment variable wins over the profile.
- The profile wins over the default.
- The API key has its own order: `SERPER_API_KEY` wins over the OS keychain. No flag takes the key.
- The bearer tokens have their own order: a token file (from `--bearer-token-file`, then `OWNSERP_BEARER_TOKEN_FILE`) wins over `OWNSERP_BEARER_TOKENS`. When both are set, the variable is ignored and `config show` adds a note that says so.
- An environment variable that is set but empty counts as unset.
- An `OWNSERP_*` variable, `SERPER_API_KEY`, or one of the location variables `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `APPDATA`, and `LOCALAPPDATA` that holds bytes that are not UTF-8 is refused with `ownserp.config_error`. The message names each such variable, never its value: `<name> holds bytes that are not UTF-8, so ownserp cannot read it; set it again as UTF-8 text or unset it`. Every command that reads settings refuses it, `doctor` and the `audit` commands included.

`serve`, `config show`, and every tool command refuse a bad value with `ownserp.config_error`, and the message names the setting. `ownserp doctor` reads the same values in tolerant mode: it lists each problem and shows the default in its place, with the source `default, after a problem`.

## Settings

Each entry lists the environment variable, the profile key, the flag, the default, and the bounds. A dash means that source does not exist for the setting.

- profile: the path of the TOML profile file.
  - Environment variable: `OWNSERP_PROFILE`. Profile key: none. Flag: `--profile`.
  - Default: `profile.toml` in the config folder (see Files and directories). A missing default profile is fine. A missing profile named by the flag or the variable is refused.
- api_key: the Serper API key.
  - Environment variable: `SERPER_API_KEY`. Profile key: none. Flag: none.
  - Default: the key stored in the OS keychain by `ownserp config set-api-key`, under the service `ownserp` and the user `serper-api-key`.
  - Bounds: at most 512 ASCII characters, with no whitespace and no control character. A keychain key is trimmed, and a blank one counts as missing.
- http: serve Streamable HTTP instead of stdio.
  - Environment variable: none. Profile key: `http`. Flag: `--http`, or `--no-http` to serve stdio when the profile says `http = true`.
  - Default: `false`.
- bind: the listen address in HTTP mode.
  - Environment variable: `OWNSERP_BIND`. Profile key: `bind`. Flag: `--bind`.
  - Default: `127.0.0.1:8777`.
  - Bounds: a host and a port. A bind that is not loopback needs a bearer token and `session_budget_credits`. So does a loopback bind when an `allowed_hosts` entry is not a loopback name, because callers beyond this machine then reach the server. In stdio mode `--bind` is ignored with a warning.
- bearer_token_file: a file that holds the bearer tokens.
  - Environment variable: `OWNSERP_BEARER_TOKEN_FILE`. Profile key: none. Flag: `--bearer-token-file`.
  - Default: none.
- bearer_tokens: the bearer tokens as a list.
  - Environment variable: `OWNSERP_BEARER_TOKENS`. Profile key: none. Flag: none.
  - Default: none. See Bearer tokens below.
- require_token: refuse to serve HTTP without a usable bearer token, on every bind.
  - Environment variable: `OWNSERP_REQUIRE_TOKEN`. Profile key: `require_token`. Flag: none.
  - Default: `true`. The variable takes `true` or `false`. `false` is the only way to run a loopback HTTP server without a token; see Bearer tokens below.
- token_store: the file that holds the hashes of the tokens `ownserp token create` made.
  - Environment variable: `OWNSERP_TOKEN_STORE`. Profile key: `token_store`. Flag: `--token-store`, on `serve`, `doctor`, and every `token` command.
  - Default: `tokens.json` in the config folder. It must be an absolute path. With no config folder and no setting there is no store, and `ownserp token create` refuses to run.
- allowed_hosts: the `Host` header values the HTTP server accepts.
  - Environment variable: `OWNSERP_ALLOWED_HOSTS`, a comma list. Profile key: `allowed_hosts`, a list of strings. Flag: none.
  - Default: built from the bind address. See Allowed hosts below.
  - Bounds: each entry is a host or `host:port`. See Allowed hosts below.
  - An entry that is not a loopback name (`localhost`, an address in `127.0.0.0/8`, or `[::1]`) makes `serve --http` need a bearer token and `session_budget_credits`, even on a loopback bind.
- rate_limit_per_minute: how many requests one HTTP caller may send a minute.
  - Environment variable: `OWNSERP_RATE_LIMIT_PER_MINUTE`. Profile key: `rate_limit_per_minute`. Flag: none.
  - Default: `600`. Bounds: 0 to 100000, where `0` turns the limit off.
  - The caller is the bearer token name, or the client address when no token is set. A caller may send one tenth of the rate at once, at least 10, before the rate applies. A request over the rate is refused with `429` and `ownserp.rate_limited`, plus `Retry-After`. It covers REST and MCP over HTTP, not the open probes, `/metrics`, or stdio. A client that sends more than 10 requests a second, such as a tight loop over `usage`, can meet it; raise the value or set `0` for such a client.
- pack: the Serper credit pack, used only for dollar figures.
  - Environment variable: `OWNSERP_PACK`. Profile key: `pack`. Flag: `--pack`.
  - Default: `starter`.
  - Values: `starter` ($1.00 per 1,000 credits), `standard` ($0.75), `scale` ($0.50), `ultimate` ($0.30), and `custom` (no rate; set `usd_per_1k`).
- usd_per_1k: the dollar price of 1,000 credits, which replaces the pack rate.
  - Environment variable: `OWNSERP_USD_PER_1K`. Profile key: `usd_per_1k`. Flag: none.
  - Default: unset, so the pack rate applies. With `custom` and no rate, dollar figures are left out.
  - Bounds: a finite number of 0 or more.
- cache_ttl_secs: how long the response cache keeps an answer.
  - Environment variable: `OWNSERP_CACHE_TTL_SECS`. Profile key: `cache_ttl_secs`. Flag: `--cache-ttl <SECONDS>`.
  - Default: `0`, which turns the cache off.
- cache_max_bytes: the most memory the response cache uses.
  - Environment variable: `OWNSERP_CACHE_MAX_BYTES`. Profile key: `cache_max_bytes`. Flag: none.
  - Default: `16777216` (16 MiB). Bounds: at most `1073741824` (1 GiB).
- ledger_dir: the folder that holds the call ledger and the arguments key.
  - Environment variable: `OWNSERP_LEDGER_DIR`. Profile key: `ledger_dir`. Flag: `--ledger-dir`.
  - Default: `ledger` in the data folder (see Files and directories). Bounds: an absolute path.
- per_call_credit_ceiling: the most credits one call may cost.
  - Environment variable: `OWNSERP_PER_CALL_CREDIT_CEILING`. Profile key: `per_call_credit_ceiling`. Flag: none.
  - Default: unset, so there is no ceiling. A call whose reservation is above the ceiling is refused with `ownserp.budget_refused` before anything is sent. The reservation is the worst price, so a `scrape` is checked at 10 credits although it usually costs 2.
  - It caps one call only, so it does not count as a spending cap: with no `session_budget_credits`, the uncapped warning below still appears.
  - It stays optional on every bind. When `serve --http` would reach beyond this machine (a bind beyond loopback or an outside allowed host) with `session_budget_credits` set and no ceiling, `ownserp doctor --http` lists a warning such as `bind <address> reaches beyond this machine and per_call_credit_ceiling is not set, so one call may spend the whole session budget`. The warning does not change the exit code.
- session_budget_credits: the most credits the current ledger chain may hold.
  - Environment variable: `OWNSERP_SESSION_BUDGET_CREDITS`. Profile key: `session_budget_credits`. Flag: none.
  - Default: unset, so there is no budget. `docs/tools.md` explains how the budget counts.
  - Required for `serve --http` on a bind beyond loopback, the container image included, and on a loopback bind with an `allowed_hosts` entry that is not a loopback name. Without it the server refuses to start with `ownserp.config_error`, and `ownserp doctor --http` lists the same refusal as a problem and exits 1.
  - Elsewhere it stays optional. When it is not set, `ownserp doctor` lists the warning `spending is not capped; set session_budget_credits to cap what all callers spend together, because per_call_credit_ceiling alone caps only one call`, and `serve --http` logs it at startup. A `per_call_credit_ceiling` alone does not silence it. The warning does not change the exit code.
- enable_batch: turn on the `batch` tool.
  - Environment variable: `OWNSERP_ENABLE_BATCH`. Profile key: `enable_batch`. Flag: `--enable-batch`, or `--no-batch` to turn it off when the profile turns it on.
  - Default: `false`. The variable takes `true` or `false`.
- allowed_tools: the only tools the server lists and runs.
  - Environment variable: `OWNSERP_ALLOWED_TOOLS`, a comma list such as `search,usage`. Profile key: `allowed_tools`, a list of strings. Flag: `--allowed-tools`, on `serve`.
  - Default: unset, so every tool the other settings turn on is served.
  - Bounds: each entry is a tool name, matched exactly. Spaces around a name and repeated names are dropped. An unknown name, or a list with no name, is refused with `ownserp.config_error`.
  - A tool left out is missing from `tools/list`, `GET /v1/tools`, the OpenAPI document, the server instructions, and `ownserp tools`, and a call to it is refused with `ownserp.tool_disabled`, naming `allowed_tools`. `batch` still needs `enable_batch` too.
- request_timeout_secs: the time one upstream attempt may take.
  - Environment variable: `OWNSERP_REQUEST_TIMEOUT_SECS`. Profile key: `request_timeout_secs`. Flag: none.
  - Default: `30`. Bounds: 1 to 600. The `resolve` tool waits at least 90 seconds per attempt.
- default_freshness: the time window `search`, `images`, and `videos` use when a call sets no `tbs`.
  - Environment variable: `OWNSERP_DEFAULT_FRESHNESS`. Profile key: `default_freshness`. Flag: none.
  - Default: `year`. Values: `hour`, `day`, `week`, `month`, `year`, or `all`, which sends no window.
- auto_resolve_links: resolve the `https://www.google.com/goto` links in search results before the answer.
  - Environment variable: `OWNSERP_AUTO_RESOLVE_LINKS`. Profile key: `auto_resolve_links`. Flag: none.
  - Default: `true`. The variable takes `true` or `false`. A call can still send `resolveLinks: false`.
  - `batch` does not apply it: batch results keep Google redirect links, and `resolve` turns them into destinations.

A boolean variable takes exactly `true` or `false`. Any other text, such as `1` or `TRUE`, is refused with `ownserp.config_error`.

## The profile file

The profile is TOML. Every key is optional, and an unknown key is refused. A removed key is refused with a message that names it and says to delete it. `version = 1` is optional; a higher version is refused with a message to upgrade. The file may be at most 64 KiB.

On Linux and macOS the profile sets the budget, the token rule, and the bind, so it is refused with `ownserp.config_error` when the group or other users can write it, or when its owner is neither the user that runs ownserp nor root. Others may read it: mode `644`, `600`, and `444` all pass. A symbolic link is followed, and the file it points at is checked. On Windows these checks do not run.

```toml
version = 1
pack = "standard"
cache_ttl_secs = 600
per_call_credit_ceiling = 10
session_budget_credits = 5000
http = true
bind = "127.0.0.1:8777"
require_token = true
token_store = "/home/ops/.config/ownserp/tokens.json"
allowed_hosts = ["serp.example.com", "127.0.0.1"]
rate_limit_per_minute = 600
default_freshness = "month"
```

The API key and the bearer tokens never go in the profile. `token_store` names only the file that holds token hashes.

## Files and directories

- The config folder is `$XDG_CONFIG_HOME/ownserp`. Without `XDG_CONFIG_HOME` it is `$HOME/.config/ownserp`. On Windows with no `HOME`, it is `%APPDATA%\ownserp`. The profile is `profile.toml` in that folder.
- The data folder is `$XDG_DATA_HOME/ownserp`. Without `XDG_DATA_HOME` it is `$HOME/.local/share/ownserp`. On Windows with no `HOME`, it is `%LOCALAPPDATA%\ownserp`. The default ledger folder is `ledger` inside it, and the passage model that `research` uses lives in `passage-model` inside it. `--ledger-dir` and `OWNSERP_LEDGER_DIR` move the ledger only. `docs/operations.md` covers the passage model.
- A relative `XDG_*` or `HOME` value is ignored. A `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `APPDATA`, or `LOCALAPPDATA` value that is not UTF-8 is refused by name. When no absolute base is left, the ledger folder cannot be resolved; set `OWNSERP_LEDGER_DIR` or pass `--ledger-dir`.
- The ledger folder holds:
  - `calls.jsonl`, the live ledger.
  - `calls-<unix seconds>.jsonl`, each archive that `ownserp audit rotate` made.
  - `calls.reservations.jsonl`, the credits each running process has reserved but not yet recorded, so the session budget holds across processes. `calls.reservations.jsonl.tmp` exists only while it is rewritten; a link or a folder at that path counts as a damaged reservation file. `ownserp audit clear-reservations --yes` and `ownserp audit remove --yes` delete both. `ownserp audit rotate` records the expired claims in the chain it archives and keeps the live ones, so calls still in flight keep counting against the fresh chain.
  - `args.key`, the 32 byte key behind the hash of each call's arguments. It is created at mode `0600` on first use. While it is written, a temporary file named `args.key.<pid>-<16 hex digits>` sits beside it, and such a file is swept after 60 seconds. That file is hard linked into place. On a file system without hard links it is renamed into place while `args.key.lock` is locked. The lock file is removed once the key exists, and one left by a crash is removed at the next start. Apart from `args.key.lock`, any other file that starts with `args.key.`, such as `args.key.old`, is left alone. Removing the key does not start a new ledger chain: the chain goes on, and only the argument hashes of older rows stop matching new calls. On FAT or exFAT the mount must show the key as owned by the user that runs ownserp, with no group or other access (on Linux, `uid=` and `umask=077`), or it is refused.
- On Linux and macOS the arguments key is checked before use. The ledger folder must not be writable by its group or by other users. The key must be a regular file of exactly 32 bytes, owned by the user that runs ownserp, that the group and other users cannot read or write. A failed check is refused with `ownserp.config_error`, and the message names the fix.
- A ledger folder under the default data folder is set to mode `0700` on Linux and macOS.
- The token store is `tokens.json` in the config folder unless `token_store` names another file. `ownserp token create` makes the folder at mode `0700` when it is missing and writes the store at mode `0600`. Each write takes the lock file `tokens.json.lock` beside it, writes `.tokens.json.<pid>.<nanoseconds>.tmp`, syncs it, renames it over the store, and syncs the folder. See Bearer tokens.
- The token file is any path you name. See Bearer tokens.
- `callers.json` sits beside the token store and holds the caller policy of the HTTP server: the tools and the call and credit limits of each bearer token name. It must be owner-only, owned by the user that runs ownserp, not a link, and at most 64 KiB. `docs/operations.md` describes its fields.
- `skill-auto-install` in the config folder is the switch that lets `serve` install the agent skill. It holds `on` or `off`. A missing file means on, and a file that cannot be read or holds anything else also means on, with a warning. See The agent skill, below.

## The agent skill

`ownserp skill install` writes the built-in skill as `ownserp/SKILL.md` into a client's skills folder.

- `--tool` picks the client: `claude-code` (the default) for `.claude/skills`, `codex` for `.agents/skills`, or `command-code` for `.commandcode/skills`.
- `--scope` picks the folder under the home folder (`user`, the default) or under the current folder (`project`).
- `--to <PATH>` writes into that skills folder instead, and `--to auto` writes into the user skills folder of every client whose folder exists under the home folder: `.claude`, `.agents` or `.codex`, and `.commandcode`. `--to` cannot go with `--tool` or `--scope`.
- `--dry-run` prints what would be written and writes nothing.
- `--if-enabled` writes nothing while the switch below is off, as `serve` does. `tools/install-local.sh` installs with `--to auto --if-enabled`.
- `--force` replaces a `SKILL.md` that holds other content. Without it a named install refuses such a file and exits 2. `--to auto` refuses `--force`.
- The install creates the folder at mode `0700` and writes the file owner-only through a temporary file and a rename. It never writes through a symbolic link: a named install refuses a `SKILL.md` that is a link and exits 2, and `--to auto` and `serve` leave the link alone and say so.
- An install into a client folder records the build that wrote it in `.ownserp-skill-build` in the skills folder. An older build never replaces a copy a newer build wrote: `--to auto` keeps it, and a named install refuses it unless `--force` is given.

`ownserp serve` runs the same install as `--to auto` at startup, over stdio and HTTP, while the switch is on. It installs a missing copy, replaces a copy that differs, keeps a copy a newer build wrote, leaves a copy that is a symbolic link alone, and logs a warning for a failure, which never stops the server. When it cannot write a skills folder, the warning says to fix the folder permissions or to run `ownserp skill auto-install off`. It also checks the project copies in the folder it starts in and warns about one that differs from this build, naming `ownserp skill install --tool <client> --scope project --force`. It never writes a project copy.

```sh
ownserp skill auto-install status
ownserp skill auto-install off
ownserp skill auto-install on
```

`status` prints the switch and the path of its file, and `status --json` prints it as JSON. `off` and `on` write the file. `ownserp doctor` shows the switch and the state of each user copy: missing, current, written by a newer build, different from this build, a symbolic link that ownserp leaves alone, or unreadable, with the step for each. When the current folder is not the home folder, it also lists each project copy there as `<client> (project)` and names `ownserp skill install --tool <client> --scope project --force` for one that differs. In `--json` the skill object gains `projectCopies`, and a copy's `state` can be `link`. A copy that cannot be read is a problem.

When the switch file is a folder, or a file sits where the config folder belongs, every message that names `ownserp skill auto-install on` or `off` first says to move that folder or file away.

## Bearer tokens

The HTTP server checks a bearer token on every route except `/healthz`, `/startupz`, and `/readyz`. It accepts a token from the token store or a static token from `OWNSERP_BEARER_TOKENS` or the token file.

### Token store

- `ownserp token create <name>` makes a token of the form `ownserp_<id>_<secret>`, where `<id>` is 8 lowercase hex characters and `<secret>` is 32 bytes from the OS random source in base64url without padding (43 characters). It prints the token once on standard output, and a line on standard error says it cannot be shown again. `--expires-in-days <DAYS>` takes 1 to 3650; without it the token never expires. `--json` prints `id`, `name`, `status`, `createdAt`, `expiresAt`, `revokedAt`, and `token`. `--bearer-token-file <PATH>` names a static token file whose names the new token may not repeat. It must match the server's `serve --bearer-token-file`.
- The store keeps, for each token, its id, name, the SHA-256 hash of the whole token in hex, and `createdAt`, `expiresAt`, and `revokedAt` as UTC times such as `2026-12-03T10:00:00Z`. The secret is never stored. The file is JSON with `"version": 1`.
- The name follows the static token rule, and no other store token or static token may use it. `token create` refuses a taken name with exit code 2.
- `ownserp token list` prints the id, name, status (`active`, `expired`, or `revoked`), creation time, and expiry of each token, never the token or its hash. `ownserp token revoke <id-or-name>` sets `revokedAt`; a second revoke keeps the first time. `ownserp token remove <id-or-name> --yes` deletes the entry; without `--yes` it shows the entry and exits 2. An unknown id or name exits 2.
- The server reads the store at startup. After that, a request, or a `/readyz` check, looks at the store file at most once a second: its length and modification time, and on Linux and macOS also its inode, change time, and folder owner and mode. It reads the file again when one of them changed, or when the last read failed. A new or revoked token therefore takes effect within about one second, with no restart. A file that fails to load keeps the last good copy in use for up to 60 seconds and logs a warning at most once a minute. After 60 seconds of failed loads the server refuses every store token with the same `401`, until the file loads again; static tokens keep working. `/metrics` shows the state under `auth.tokenStore`. A missing file is an empty store.
- A store token is accepted when its id is in the store and the SHA-256 hash of the presented token matches in constant time. An unknown or malformed id still costs the same hash and a compare against a dummy, so the answer time does not tell which ids exist. An expired or revoked token gets the same `401` as a wrong one. The log names its id and status, and `/metrics` counts it under `auth.expiredTokens` or `auth.revokedTokens`.
- On Linux and macOS the store is refused when it is a symbolic link or not a regular file, when the group or other users can read or write it, when another user owns it, when it is larger than 1 MiB, or when its folder is owned by a user other than the one that runs ownserp or root, or is writable by the group or other users. The folder check runs before the first write too, so `ownserp token create` refuses such a folder instead of writing a store the server would refuse. A change that would grow the store past 1 MiB is refused and writes nothing; `ownserp token revoke` and `ownserp token remove` read a store up to 4 MiB, so `remove` can shrink an oversized store.

### Static tokens

- `OWNSERP_BEARER_TOKENS` is a comma list of `name:token` entries, such as `ci:<token>,laptop:<token>`.
- A name is 1 to 32 characters of `a` to `z`, `0` to `9`, `_`, and `-`.
- A token is at least 32 characters, every one a printable ASCII character from `0x21` to `0x7E`, with at least 10 distinct characters. It may not be one block repeated, such as a 10 character block written four times, and it may not hold a run of 8 or more characters that count up or down by one, such as `abcdefgh` or `87654321`. Each of these is refused as easy to guess. `openssl rand -base64 48` makes a token that passes.
- Two entries with the same name, or two names with the same token, are refused.
- A client sends only the token part, as `Authorization: Bearer <token>`.
- The name shows in the logs, the audit line, and `/metrics`. The token never does.

The token file holds the same entries, one per line or separated by commas. A blank line and a line that starts with `#` are skipped. On Linux and macOS the file is refused when:

- it is a symbolic link or not a regular file,
- the group or other users can read or write it (run `chmod 600` on it),
- a user other than the one that runs ownserp owns it,
- or it is larger than 64 KiB.

On Windows the permissions and the owner are not checked, and a warning says so. Keep the file in a folder only you can read.

### When a token is required

`require_token` is `true` by default, so `serve --http` refuses to start on any bind, loopback included, when no token is usable: no active store token and no static token. The refusal reads:

```text
configuration: require_token is on by default and no usable bearer token is configured; create one with ownserp token create <name>, or set OWNSERP_BEARER_TOKENS, OWNSERP_BEARER_TOKEN_FILE, or serve --bearer-token-file; to serve HTTP without a token on purpose, set OWNSERP_REQUIRE_TOKEN=false or require_token = false in the profile; the stdio transport needs no token
```

When `OWNSERP_REQUIRE_TOKEN` or the profile set the value, the message starts with `OWNSERP_REQUIRE_TOKEN turns require_token on` or `require_token turns require_token on` instead.

`OWNSERP_REQUIRE_TOKEN=false` or `require_token = false` is the only way to serve HTTP without a token. With it and no token, a loopback server runs open and logs `require_token is off and no bearer token is configured, so the HTTP server runs open; anything that can reach this port can spend credits`, and `ownserp doctor` warns too. As soon as a static token is set or the store holds any entry, the server checks tokens again, and it keeps checking them for as long as it runs, even after the store empties again. A store that holds only revoked or expired entries counts as an entry, so the server refuses every request instead of running open. A store file that exists but cannot be read also makes the server require a token, and it keeps requiring one until it restarts, even after the file is fixed or removed. A bind beyond loopback, or a loopback bind with an outside `allowed_hosts` entry, needs a token on every request even with `require_token = false`, also after the last store token is removed. The stdio transport never needs a token.

## Allowed hosts

The HTTP server refuses a request whose `Host` header is not on its list, with `ownserp.host_refused`. The health routes skip this check.

- With no `allowed_hosts`, the list is built from the bind address: the bind host, the full bind address, and the bind host with port 443. A loopback bind also adds `localhost`, `127.0.0.1`, and `[::1]`.
- A bind on `0.0.0.0` or `::` builds entries for that address only, which no client sends, so requests are refused until `OWNSERP_ALLOWED_HOSTS` names the host clients send. The server logs a warning at startup.
- `allowed_hosts` replaces the built list. It does not add to it.
- Each entry is a host name or an IPv4 address, or an IPv6 address in brackets such as `[::1]`, with an optional port, such as `api.example.com:443`. A name holds ASCII letters, digits, `-`, `.`, and `_`. A scheme, a path, a wildcard, a user name, a bad port, or an IPv6 address without brackets is refused with `ownserp.config_error` by `serve` (over stdio too), `config show`, and the tool commands.
- An entry without a port matches any port. An entry with a port matches only that port.
- Entries are compared in lowercase.

The list guards against DNS rebinding: it names the hosts and addresses clients use to reach the server directly. When clients use a hostname that resolves to a private address, name it, such as `OWNSERP_ALLOWED_HOSTS=serp.internal.example,10.0.0.5`. Add `127.0.0.1` too when you run `tools/smoke.sh` on the same machine.

## Client address

The client address is always the TCP peer address of the connection, with an IPv6 address masked to its /64. No request header changes it. It keys the failed-login lockout, the rate limit for a caller without a token, and the per-address connection cap, and it appears in the request log.

## Outbound requests

- Search calls go to `https://google.serper.dev`, page reads to `https://scrape.serper.dev`, and `locations` and `status` to `https://api.serper.dev`.
- The key is sent as `X-API-KEY`, only to those three hosts or to loopback.
- A connection must open within 5 seconds. One attempt may take `request_timeout_secs`.
- A failed connection is retried, up to 3 attempts. A `5xx` answer is retried only for a `GET`, never for a paid `POST`, because Serper may already have billed it. A `429` is never retried.
- Redirects are not followed.
- `ownserp passage-model sync` downloads the passage model from `https://huggingface.co` at a pinned revision, follows at most 5 redirects, and saves a file only when its pinned size and SHA-256 match. The server never makes this request.
- Every outbound connection, to Serper, to GitHub for `ownserp update`, and to huggingface.co for `ownserp passage-model sync`, is direct. The client never uses a proxy: `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`, their lowercase forms, and the system proxy settings are ignored.

## Logging

All logs go to standard error.

- The default level is `info`.
- `-v` or `--verbose` logs at `debug`. `-q` or `--quiet` logs only errors. `--log-level <LEVEL>` takes `error`, `warn`, `info`, `debug`, or `trace`. The three flags work on every command and conflict with each other.
- `RUST_LOG` wins over all three flags. A `RUST_LOG` that does not parse is ignored with a warning, and the flag level applies.
- `OWNSERP_LOG_FORMAT` takes `text`, the default, or `json`. Any other value falls back to text with a warning.
- Text logs use color only when standard error is a terminal.
- A non-empty `NO_COLOR` turns color off, and it wins over everything else. An empty `NO_COLOR` counts as unset.
- `CLICOLOR_FORCE` turns color on even off a terminal, unless it is empty or `0`.
- Every tool call writes one audit line at `info` under the target `ownserp::audit`. `docs/operations.md` lists its fields.

## Other variables

- `OWNSERP_IN_CONTAINER`, set to `1`, tells `ownserp update` that the binary runs in a container, so it prints the `docker pull` command. A `/.dockerenv` or `/run/.containerenv` file has the same effect. The image sets it.
- `SOURCE_DATE_EPOCH` takes whole seconds since 1970. `ownserp sbom` writes it as the timestamp of the bill of materials, so a repeat run writes the same file. A value that is not whole seconds, or that falls after the year 9999, is refused with exit code 2. Without it, or when it is empty, the current time is used.
- `RTEN_NUM_THREADS` sets how many threads the passage model uses, from 1 to the number of logical cores. Without it, the model uses one thread per physical core. The `rten` library reads it once per process.
- `OWNSERP_BEARER_TOKEN` is not read by the server. `ownserp mcp-config --url <URL>` writes it into a client entry as the place where the client keeps its token.
- The old `OWN_SERPER_*` names, `SERPER_USD_PER_1K`, and every other removed variable are not read. When one is set, `serve`, the tool commands, `config`, `audit`, `token`, and `doctor` print one warning that names it and its new `OWNSERP_*` name, or says it was removed with no replacement. `SERPER_USD_PER_1K` is now `OWNSERP_USD_PER_1K`. The other old names are `OWN_SERPER_PROFILE`, `OWN_SERPER_BIND`, `OWN_SERPER_BEARER_TOKENS`, `OWN_SERPER_ALLOWED_HOSTS`, `OWN_SERPER_CACHE_TTL_SECS`, `OWN_SERPER_LEDGER_DIR`, `OWN_SERPER_PER_CALL_CREDIT_CEILING`, `OWN_SERPER_SESSION_BUDGET_CREDITS`, `OWN_SERPER_DEFAULT_FRESHNESS`, `OWN_SERPER_AUTO_RESOLVE_LINKS`, `OWN_SERPER_LOG_FORMAT`, and `OWN_SERPER_IN_CONTAINER`.
- The scripts under `tools/` read their own variables: `OWNSERP_STRICT_GATE` (`tools/verify.sh`), `OWNSERP_INSTALL_DIR` and `OWNSERP_STALE_DAYS` (`tools/reinstall.sh` and `tools/install-local.sh`; `tools/release.sh` reads `OWNSERP_INSTALL_DIR` too), `OWNSERP_PROTOCOL_VERSION` (`tools/smoke.sh`), and `OWNSERP_ALLOW_PARTIAL` (`tools/release.sh`).

## Check the resolved values

```sh
ownserp config show
ownserp config show --json
ownserp doctor
ownserp doctor --http --bind 0.0.0.0:8777
```

`config show` prints each setting with its value and source. `doctor` adds every problem `serve` would refuse, the ledger state, the reservation file, the arguments key check, the token store, and a probe of the Serper API. For the store it notes the path and the count of active, expired, and revoked tokens, warns about each token that expires within 7 days, and warns when `require_token` is off and no token is configured. When it cannot read the store, it also says what a running server does: it keeps the last good copy for 60 seconds, then refuses store tokens, and with `require_token` off it requires a token from the first failed read until it restarts. For the arguments key, `doctor` reports a key that another user owns, and a ledger folder that the group or other users can write; a folder under the default data folder is not reported for its mode, because `serve` makes it owner-only first. For a ledger that is not the default one, its next-step `ownserp audit` commands name it with `--ledger-file <path>`. `doctor --http` checks the settings as `serve --http` would, and `--bind` implies `--http`. For a bind beyond loopback, such as `0.0.0.0:8777` above, or a loopback bind with an outside allowed host, it lists a missing bearer token and a missing `session_budget_credits` as problems and exits 1, and it warns when the budget is set but `per_call_credit_ceiling` is not.
