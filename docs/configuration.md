# Configuration

OwnSERP reads each setting from a command line flag, an environment variable, the TOML profile, or a built-in default. `ownserp config show` prints every resolved value and where it came from, with the key masked. `ownserp doctor` adds every problem that would stop `serve --http` or close the tools of a stdio server.

## Edits while a server runs

A running server, over stdio or HTTP, reads a changed profile within a second. A call that runs keeps the settings it started with.

- These keys count at once: `allowed_tools`, `enable_batch`, `per_call_credit_ceiling`, `session_budget_credits`, `allowed_hosts`, `pack`, `usd_per_1k`, `default_freshness`, and `auto_resolve_links`.
- These keys need a restart, because the server builds its listener, its client, its cache, and its files from them: `http`, `bind`, `token_store`, `ledger_dir`, `cache_ttl_secs`, `cache_max_bytes`, and `request_timeout_secs`.
- A flag or a variable still wins over the profile, and changing one needs a restart.
- A profile that is broken or gone keeps its last good version in force, so an edit never opens a tool by mistake. The log, `ownserp doctor`, and `problems` in the next answer say so. Only a default `profile.toml` that you delete goes back to the defaults. A start on a broken profile never uses the defaults in its place, because they would open every tool and count in another ledger: `serve --http` and every command refuse it, and a stdio server that a client started opens only `usage` and `status` until the profile is correct. `docs/operations.md` covers a start with a fault.
- The token store, the token file, and `callers.json` are read again too. See `docs/operations.md`.

## Precedence

- A flag wins. Next comes the environment, for the eight names that have a variable: `SERPER_API_KEY`, `OWNSERP_PROFILE`, `OWNSERP_BIND`, `OWNSERP_LEDGER_DIR`, `OWNSERP_TOKEN_STORE`, `OWNSERP_BEARER_TOKENS`, `OWNSERP_BEARER_TOKEN_FILE`, and `OWNSERP_ALLOWED_HOSTS`. Then the profile, then the default.
- `SERPER_API_KEY` wins over the OS keychain. No flag takes the key.
- A token file, from `--bearer-token-file` or `OWNSERP_BEARER_TOKEN_FILE`, wins over `OWNSERP_BEARER_TOKENS`. `config show` notes that the variable is ignored.
- A variable that is set but empty counts as unset.
- An `OWNSERP_*` variable, `SERPER_API_KEY`, `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `APPDATA`, or `LOCALAPPDATA` that holds bytes that are not UTF-8 is refused by name with `ownserp.config_error`.
- `serve --http`, `config show`, and every tool command refuse a bad value with `ownserp.config_error`. A stdio server that a client started goes on with the default and names it. `ownserp doctor` lists the problem and shows the default in its place.
- A list loads without its bad entries: a bearer token, an `allowed_hosts` entry, or an `allowed_tools` name that cannot be used is skipped, and the log and `ownserp doctor` name it. The error stays only when `allowed_hosts` or `allowed_tools` has no good entry left.

## The profile file

- The profile is `profile.toml` in the config folder. That folder is `$XDG_CONFIG_HOME/ownserp`, else `$HOME/.config/ownserp`, and on Windows with no `HOME`, `%APPDATA%\ownserp`. A relative value is ignored.
- `--profile` or `OWNSERP_PROFILE` names another file. A missing default profile is fine. A missing profile that you named is refused.
- Every key is optional. An unknown key is refused, so a typing mistake shows. `version = 1` is optional. The file may be at most 64 KiB.
- A profile with any other `version` loads too. Its known keys are used, and the unknown ones are named in one warning, in the log of `serve` and the tool commands, in `ownserp doctor`, and in the notes of `ownserp config show`.
- A new version brings the profile up to date by itself. The section "Upkeep of the profile" says how.
- `rate_limit_per_minute` does nothing any more, because ownserp does not limit requests. When the upkeep cannot remove it, such as from a read-only file, the profile loads, and one warning in the log and in `ownserp doctor` says to delete it.
- In a profile of version 1 that the upkeep did not change, any other removed key (`qps`, `http_qps`, and the two below) is refused with `ownserp.config_error`, and the message says to delete the key:
  - `trusted_proxies`: the server reads each client address from its own TCP connection.
  - `require_token`: `serve --http` requires a bearer token on every bind. Delete the key, run `ownserp token create <name>`, and give the token to each HTTP client, or connect the client over stdio, which needs no token. `OWNSERP_REQUIRE_TOKEN` is removed with no replacement too, and a set value is named in the removed-variables warning.
- On Linux and macOS, a profile that the group or other users can write gets mode 600 when this user owns it, with a warning in the log, so a file made under Ubuntu's umask 002 works. It is refused when its owner is neither the user that runs ownserp nor root, or when root owns it and others can write it. Mode `644` and `600` both stay as they are. A symbolic link is followed, and the file it points at is checked. Windows skips these checks.
- The API key and the bearer tokens never go in the profile.

```toml
version = 1
pack = "standard"
cache_ttl_secs = 600
per_call_credit_ceiling = 10
session_budget_credits = 5000
http = true
bind = "127.0.0.1:8777"
default_freshness = "month"
```

## Upkeep of the profile

The first start of a new version, by a server or by any command that reads the settings, looks at the profile once and brings it up to date. Nothing has to be edited by hand.

- A key that no longer exists is removed: `qps`, `http_qps`, `trusted_proxies`, `require_token`, and `rate_limit_per_minute`.
- A value that only wrote down how an earlier release worked is removed, so today's default counts: `cache_ttl_secs = 0`, the default until 6.0.0, and `cache_ttl_secs = 900`, which turned the cache on while it was off by default. Both are removed only from a file that was last changed before 6.0.0, of December 22, 2026. In a newer file each is your choice, and it stays.
- Every other line stays byte for byte, with its comments. A setting that opens or closes access, or that names a folder or a file, is never removed because it equals an old default. So `enable_batch = false` keeps `batch` closed.
- A line that you write again after that stays, in this version and in later ones. Only a key that no longer exists is removed again.
- The old file is kept beside the new one for 30 days, as `profile.<date>.toml`, readable for you only. The new one takes its place in one step, with the same mode and group. A link stays a link.
- One line says what was changed and why: in the log of the server, in the next answer (`settings.updated` in `problems`), and in `ownserp doctor`.
- A profile that cannot be parsed, has a `version` other than 1, is read-only, or belongs to another user is not touched, and neither is one that a newer ownserp looked at.
- `settings-upkeep.json` in the data folder remembers which version looked at which file. Without a data folder there is no upkeep.
- `callers.json`, the token store, the token file, and `skill-auto-install` need no upkeep: today's version knows every key they ever had. The settings of other programs, such as `~/.claude.json`, are not touched.

## Settings

Each entry starts with the profile key. A flag or a variable is listed only when one exists.

### Server and access

- `http`: serve Streamable HTTP instead of stdio.
  - Flag: `--http`, or `--no-http` to serve stdio when the profile says `http = true`.
  - Default: `false`.
- `bind`: the listen address in HTTP mode.
  - Flag: `--bind`. Variable: `OWNSERP_BIND`.
  - Default: `127.0.0.1:8777`.
  - `serve --http` always needs a usable bearer token, on every bind, loopback included. The stdio transport needs no token.
- `token_store`: the file of token hashes that `ownserp token create` writes.
  - Flag: `--token-store`, on `serve`, `doctor`, and every `token` command. Variable: `OWNSERP_TOKEN_STORE`.
  - Default: `tokens.json` in the config folder.
  - Bounds: an absolute path.
- `allowed_hosts`: the `Host` header values the HTTP server accepts, as a list of strings.
  - Variable: `OWNSERP_ALLOWED_HOSTS`, a comma list.
  - Default: every local address and local name, plus the bind host, the bind address, and the bind host with port 443. Local means loopback, private, link-local, and 100.64.0.0/10 addresses, names without a dot, and names under `.localhost`, `.local`, `.lan`, `.home`, `.home.arpa`, `.internal`, `.corp`, and `.localdomain`. Set the list for a public host name, or to accept fewer hosts.
  - Bounds: each entry is a host name, an IPv4 address, or an IPv6 address in brackets, with an optional port. An entry with a scheme, a path, or a wildcard is skipped. The list replaces the default, so name the local hosts you want to keep.

### Costs and reference numbers

- `pack`: the Serper credit pack, used only for dollar figures.
  - Flag: `--pack`.
  - Default: `starter`.
  - Values: `starter` ($1.00 per 1,000 credits), `standard` ($0.75), `scale` ($0.50), `ultimate` ($0.30), and `custom` (no rate).
- `usd_per_1k`: the dollar price of 1,000 credits, in place of the pack rate.
  - Default: unset.
  - Bounds: a finite number of 0 or more.
- `cache_ttl_secs`: how many seconds the response cache keeps an answer.
  - Flag: `--cache-ttl`.
  - Default: `21600`, which is 6 hours. `0` turns the cache off.
  - A repeat of the same search within that time costs 0 credits, and its `cost` says `cacheHit` and `cachedAgeSecs`. `batch` reads and fills the same answers for each of its queries. A call or a batch query that sends `tbs` is always answered live. `scrape` without `offset`, `lens`, `reviews`, `status`, and `usage` are never answered from this cache.
- `cache_max_bytes`: the most memory the response cache uses.
  - Default: `16777216` (16 MiB).
  - Bounds: at most `1073741824` (1 GiB).
- `ledger_dir`: the folder that holds the ledger, which is the record of every call and its credits, and the arguments key.
  - Flag: `--ledger-dir`. Variable: `OWNSERP_LEDGER_DIR`.
  - Default: `ledger` in the data folder. That folder is `$XDG_DATA_HOME/ownserp`, else `$HOME/.local/share/ownserp`, and on Windows with no `HOME`, `%LOCALAPPDATA%\ownserp`.
  - Bounds: an absolute path.
- `per_call_credit_ceiling`: the credits one call should cost at most, for reference. A call that costs more runs, and its answer carries one `number_passed` note.
  - Default: unset, and nothing is said about it.
  - `research` compares the whole cost of its run.
- `session_budget_credits`: the credits the current ledger chain should cost at most, for reference. Once all callers together spent more, every call still runs, and its answer carries one `number_passed` note. A caller with `powerCredits` in `callers.json` gets that number in its place.
  - Default: unset, and nothing is said about it.
  - `usage`, `ownserp doctor`, and `/metrics` show both numbers with what was used. A running server reads a changed number within a second.
  - Neither number stops a start. A value that is not a whole number of 0 or more is left out, and the log and `ownserp doctor` name it.

### Tools

- `enable_batch`: serve the `batch` tool.
  - Flag: `--enable-batch`, or `--no-batch` to turn it off.
  - Default: `true`.
- `allowed_tools`: the only tools the server lists and runs, as a list of names.
  - Flag: `--allowed-tools` on `serve`, a comma list such as `search,usage`.
  - Default: unset, so every tool the other settings turn on is served.
  - Bounds: each entry is a tool name. An unknown name is skipped. A call to a tool left out gets `ownserp.tool_disabled`.
- `request_timeout_secs`: the seconds one upstream attempt may take.
  - Default: `30`.
  - Bounds: 1 to 600. `resolve` waits at least 90 seconds.
- `default_freshness`: the time window `search`, `images`, and `videos` use when a call sets no `tbs`.
  - Default: `year`.
  - Values: `hour`, `day`, `week`, `month`, `year`, or `all`, which sends no window.
- `auto_resolve_links`: resolve the `https://www.google.com/goto` links in search results before the answer returns.
  - Default: `true`. A call can still send `resolveLinks: false`. An answer waits at most 10 seconds for its links, and 3 seconds from the moment Serper says that its quota is used up, because from then on it gives about one address in 8 seconds. The first results come first. `research` waits up to 20 seconds more for the pages that it is about to read.

### Settings with no profile key

- The profile path.
  - Flag: `--profile`. Variable: `OWNSERP_PROFILE`.
  - Default: `profile.toml` in the config folder.
- The API key.
  - Variable: `SERPER_API_KEY`.
  - Default: the key that `ownserp config set-api-key` stores in the OS keychain. A running server reads it again when it has no key or Serper refuses the one it uses, so a new key needs no restart. A changed variable does.
  - Bounds: at most 512 ASCII characters, with no whitespace and no control character.
- The bearer token file.
  - Flag: `--bearer-token-file`. Variable: `OWNSERP_BEARER_TOKEN_FILE`.
  - Default: none.
  - On Linux and macOS the file must be a regular file of at most 64 KiB, owned by the user that runs ownserp. When the group or other users can read or write it, its mode is set to 600. A file that cannot be read gives no token, and the server starts when another token is usable.
- The static bearer tokens.
  - Variable: `OWNSERP_BEARER_TOKENS`, a comma list of `name:token` entries. The token file holds the same entries, one per line or separated by commas.
  - Default: none.
  - Bounds: a name is 1 to 32 characters of `a` to `z`, `0` to `9`, `_`, and `-`. A token is at least 32 printable ASCII characters, with at least 10 distinct ones.

`docs/operations.md` covers the token commands, the ledger files, and `callers.json`.

## The agent skill switch

While the switch is on, `ownserp serve` installs the built-in agent skill into the skills folder of each client it finds under the home folder. The switch is the file `skill-auto-install` in the config folder. It holds `on` or `off`, and a missing or unreadable file means on. A copy that differs is replaced, also one that you edited, and a symbolic link is followed and stays a link.

```sh
ownserp skill auto-install status
ownserp skill auto-install off
ownserp skill auto-install on
```

## Logging

- Logs go to standard error. `ownserp serve` logs at level `info` by default, and every other command at `warn`, so a tool command prints its result or its error and no log line.
- `-v` or `--verbose` logs at `debug`. `-q` or `--quiet` logs only errors. `--log-level <LEVEL>` takes `error`, `warn`, `info`, `debug`, or `trace`. `RUST_LOG` wins over all three.
- `OWNSERP_LOG_FORMAT` takes `text`, the default, or `json`. Any other value falls back to text with a warning.
- `--color auto|always|never` sets the color of the output, the help, the errors, and the text logs. With `auto`, the default, a `NO_COLOR` that is not empty turns color off, then a `CLICOLOR_FORCE` that is neither empty nor `0` turns it on, then a terminal gets color unless `TERM` is `dumb`. JSON, the manual page, the completions, and the skill never carry color.
- Text wraps to the width of the terminal, at 100 columns for sentences. `COLUMNS` counts only on a terminal that reports no size. In a pipe nothing is wrapped.

## Other variables

- `OWNSERP_IN_CONTAINER`, set to `1`, tells `ownserp update` that it runs in a container, so it prints the `docker pull` command. The image sets it.
- `OWNSERP_BEARER_TOKEN` is not read by the server. `ownserp mcp-config --url <URL>` writes it into a client entry as the place where the client keeps its token.
- `SOURCE_DATE_EPOCH`, in whole seconds, sets the timestamp `ownserp sbom` writes.
- `RTEN_NUM_THREADS` sets how many threads the passage model uses.
- `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, and `NO_PROXY`, in upper or lower case, name the proxy of this machine. Every request goes out directly first: to Serper, to GitHub for `ownserp update`, and to huggingface.co for the passage model. Only when no direct connection can be made is the request sent once through that proxy. A request that may have reached its server is never sent again. With a proxy set, the direct try waits at most 3 seconds. The process then uses the proxy for 10 minutes before it tries a direct connection again. `ALL_PROXY` may name a SOCKS proxy. The proxy settings of macOS and Windows are not read. A login in the proxy address never reaches a log or an answer.
- The scripts under `scripts/` read two variables of their own: `OWNSERP_PROTOCOL_VERSION` (`scripts/smoke.sh`) and `OWNSERP_ALLOW_PARTIAL` (`scripts/rehearse.sh`). Their other options are flags: `--strict` on `scripts/verify.sh`, and after a `--`, `--dir` on `scripts/install.sh`, `scripts/install.sh reinstall`, and `scripts/install.sh archive`, and `--stale-days` on the first two.

## Removed variables

The variables that a profile key replaced, and `OWNSERP_TRUSTED_PROXIES`, are not read. When one is set, every command that reads settings prints one warning that names each one with its profile key, or says it has no replacement. `ownserp doctor` prints the same warning.
