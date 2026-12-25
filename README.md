# OwnSERP

<!-- mcp-name: io.github.devops-infinity/ownserp -->

An MCP server and REST API for the Serper.dev search API, over stdio and HTTP.

## Contents

- [What it is](#what-it-is)
- [Status](#status)
- [Prerequisites](#prerequisites)
- [Install](#install)
- [Quick start](#quick-start)
- [Settings](#settings)
- [Tools](#tools)
- [Commands](#commands)
- [HTTP server and REST API](#http-server-and-rest-api)
- [Uninstall](#uninstall)
- [Documentation](#documentation)
- [Help](#help)
- [Contributing](#contributing)
- [License](#license)

## What it is

OwnSERP runs Google searches through the Serper.dev API and keeps count of what each call costs. It works three ways: as an MCP server for agent clients such as Claude Code, Codex, Cursor, and VS Code, as a REST API under `/v1`, and as a command line tool. All three share one tool list and one local ledger, the file that records every paid call and its credits.

It is for anyone who hands an agent a paid search key and wants to see the spend. Each tool description states its price. Each result carries a `cost` object. A hash-chained ledger on disk records every paid call, and it stores a keyed hash of the arguments, never the query text. You can set credit and call numbers for reference: an answer says when one is passed, and no call is refused for it.

OwnSERP is one binary with no language runtime. The server sends queries only to Serper, over TLS, and sends no telemetry. Every request goes out directly, and through the proxy that `HTTPS_PROXY`, `HTTP_PROXY`, or `ALL_PROXY` names only when no direct connection can be made.

## Status

Stable, with one maintainer. Releases follow semantic versioning for the command line, the profile schema, the ledger format, the tool result shape, and the public Rust API of the `ownserp-core` crate. [CHANGELOG.md](CHANGELOG.md) lists every change, and [UPGRADING.md](UPGRADING.md) gives the steps for each breaking one.

## Prerequisites

- A Serper.dev account and an API key from https://serper.dev/api-keys.
- An MCP client that starts a stdio server, or any HTTP client for the REST API.
- For a prebuilt binary, nothing else. Builds cover macOS (ARM64 and x86_64), Linux (x86_64 and ARM64, with glibc or static musl), and Windows (x86_64).
- For a source build, Rust 1.94 or later.
- About 132 MB of disk for the passage model that `research` uses to rank passages. The first `research` that reads pages downloads it in the background.

## Install

Pick one channel. Each one gives you the same `ownserp` command. `ownserp update` checks GitHub for a later release and prints the upgrade command for the channel you used; it upgrades nothing itself. The MCP Registry lists the server as `io.github.devops-infinity/ownserp`.

### Homebrew

```sh
brew install devops-infinity/tap/ownserp
```

### npm

```sh
npm install -g @devops-infinity/ownserp
```

The package downloads the binary for your platform. `npx @devops-infinity/ownserp serve` runs it without a global install.

### Shell installer

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/devops-infinity/ownserp/releases/latest/download/ownserp-installer.sh | sh
```

On Windows, in PowerShell:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/devops-infinity/ownserp/releases/latest/download/ownserp-installer.ps1 | iex"
```

### crates.io

```sh
cargo install --locked ownserp
```

### Release archive

```sh
VERSION=10.0.0
BASE="https://github.com/devops-infinity/ownserp/releases/download/v$VERSION"
TARGET=x86_64-unknown-linux-gnu
curl -LO "$BASE/ownserp-$TARGET.tar.gz"
curl -LO "$BASE/ownserp-$TARGET.tar.gz.sha256"
sha256sum -c "ownserp-$TARGET.tar.gz.sha256"
tar -xzf "ownserp-$TARGET.tar.gz"
install -m 0755 "ownserp-$TARGET/ownserp" ~/.local/bin/ownserp
```

Set `TARGET` to the build for your machine:

- macOS: `aarch64-apple-darwin` or `x86_64-apple-darwin`.
- Linux with glibc: `x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu`.
- Linux with static musl: `x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl`.
- Windows: `x86_64-pc-windows-msvc`, as a `.zip` file.

Each release signs its checksum list, `sha256.sum`, with minisign. To check the list against the public key in `minisign.pub`:

```sh
curl -LO "$BASE/sha256.sum"
curl -LO "$BASE/sha256.sum.minisig"
minisign -Vm sha256.sum -P RWSPyQWAsXwP5vjgAFI/PAAtbFAd5tA4BlhyFrT+MCPNmE2J+jgT26kC
```

### Container

```sh
docker pull ghcr.io/devops-infinity/ownserp:latest
```

The image is built for `linux/amd64` and runs `ownserp serve --http` on port 8777. It refuses to start without a bearer token. [docs/operations.md](docs/operations.md#run-in-a-container) gives the full `docker run` steps.

### MCPB bundle

Download `ownserp-<version>.mcpb` from the release page and open it in a client that supports MCP Bundles. The client asks for the API key and keeps it in the OS keychain. The bundle carries the Linux x86_64 binary only.

### From this folder

One command installs OwnSERP from a checkout on macOS or Linux.

```sh
git clone https://github.com/devops-infinity/ownserp.git
cd ownserp
scripts/install.sh
```

The script detects the system, the CPU, and on Linux the C library. With Rust, a C compiler, `cargo-auditable`, and `jq`, it builds this checkout, any branch or commit. Without one of them, it downloads the released file for the machine and checks its signature and checksum. It installs the program into `~/.local/bin` once the new one starts, installs the agent skill, downloads the passage model, writes the shell completions and the manual page, and adds an `ownserp` entry to Claude Code, Codex, and Command Code where one is missing. It stops no running server. It names each one that still runs the old program: an open AI session loads the new one with `/mcp` or a new session, and for a system service it prints the restart command. It runs `ownserp doctor` last. `scripts/install.sh -v -- --check` shows what it found and what it would do, and changes nothing. `scripts/install.sh -v -- --help` lists its options, which stand after `--`. It needs `python3` 3.11 and bash 4.4 or later, and never `sudo`. On Windows, use the npm package or the PowerShell installer.

## Quick start

1. Give OwnSERP your API key for this shell.

   ```sh
   export SERPER_API_KEY="your key"
   ```

   To keep the key in the OS keychain instead, run `ownserp config set-api-key`. It asks for the key and shows none of it. It also reads the key from a pipe, and on Windows it reads it only from there.

2. Check the setup. `doctor` checks the settings, the key and its balance, the ledger, and the agent skill, and names the fix for each problem.

   ```sh
   ownserp doctor
   ```

3. Run one search. On a terminal the command prints a page to read, with the credits it cost. In a pipe, or with `--json`, it prints the JSON result with its `cost` object. Add `--summary` for one line instead.

   ```sh
   ownserp search "rust async"
   ```

4. Connect an MCP client. This prints the entry for Claude Code:

   ```sh
   ownserp mcp-config --client claude-code
   ```

   The other clients are `claude-desktop`, `codex`, `cursor`, `vscode`, `windsurf`, `zed`, and `command-code`. `--write` merges the entry into the client's config file for `codex`, `command-code`, `claude-desktop`, `cursor`, and `claude-code` with `--scope project`. With `--scope project`, it refuses a config path that passes through a symbolic link, so the write stays inside the project, and it keeps only the `OWNSERP_*` and `SERPER_API_KEY` variables of an existing entry, dropping its other `env` values, an `envFile`, and a Codex `env` table. `skill install` follows a linked folder instead: the link stays, and the skill lands in the folder it points to. The client then starts `ownserp serve` over stdio.

## Settings

Each setting comes from the first of these that sets it: a command line flag, an environment variable, the profile file, then the built-in default. `ownserp config show` prints each value and where it came from.

Only the values the process needs to start have an environment variable:

- `SERPER_API_KEY`: the Serper API key. It wins over the key in the OS keychain.
- `OWNSERP_PROFILE`: the path of the profile file.
- `OWNSERP_BIND`: the HTTP listen address, `127.0.0.1:8777` by default.
- `OWNSERP_LEDGER_DIR`: the ledger folder.
- `OWNSERP_TOKEN_STORE`: the bearer token store file.
- `OWNSERP_BEARER_TOKENS` and `OWNSERP_BEARER_TOKEN_FILE`: static bearer tokens, as a list or as a file.
- `OWNSERP_ALLOWED_HOSTS`: the Host names the HTTP server accepts. Without it, every local address and local name works, and a public name has to be listed.

Every other setting comes from a flag or a key in the profile, a TOML file at `~/.config/ownserp/profile.toml` on Linux and macOS. That covers the credit numbers for reference, the cache, the credit pack, and the tool list. For example, to get a note on the answers once 500 credits are spent, or when one call costs more than 10:

```toml
session_budget_credits = 500
per_call_credit_ceiling = 10
```

`RUST_LOG` sets the log filter, and `OWNSERP_LOG_FORMAT=json` writes each log line as one JSON object. [docs/configuration.md](docs/configuration.md) lists every setting with its default and bounds.

A new version brings the profile up to date by itself at its first start: it removes what earlier releases left in it, keeps the old file beside it for 30 days, and says in one line what it changed. A running server reads an edited profile within a second. [docs/configuration.md](docs/configuration.md#edits-while-a-server-runs) lists the keys that count at once and the ones that need a restart.

## Tools

OwnSERP has 19 tools:

- Google results: `search`, `images`, `news`, `videos`, `shopping`, `scholar`, `patents`, and `autocomplete`.
- Local places: `places`, `maps`, and `reviews`.
- Reverse image search: `lens`.
- Page reading: `scrape`.
- Research: `research`, which answers one question in a bounded run with numbered sources.
- Bulk: `batch`, up to 100 queries in one call. Each query costs its single price, or nothing when its answer is still in the cache. `enable_batch = false` in the profile turns it off.
- Free helpers: `locations`, `resolve`, `status`, and `usage`.

Most paid tools cost 1 credit. `shopping` costs 2, `maps` and `lens` cost 3, `scrape` costs 2, 6, or 10 by page difficulty, and `images` costs 2 above 10 results. A `research` run costs the sum of its searches and page reads. [docs/tools.md](docs/tools.md) gives each tool's arguments, price, and result shape.

## Commands

Each tool also runs as a command, such as `ownserp search "rust async"`. The other commands:

- `serve`: serve the tools over stdio, or over HTTP with `--http`.
- `tools`: list every enabled tool with its price. `--json` adds the arguments, the REST route, and the input schema.
- `doctor`: check the setup, name the fix for each problem, list the recorded problems of OwnSERP itself, and probe the Serper API.
- `config`: show every setting with its source, or store or remove the Serper API key.
- `token`: create, list, revoke, or remove the bearer tokens the HTTP server accepts.
- `audit`: verify, rotate, or remove the call ledger, or clear its reservation file.
- `eval`: score search quality against a file of queries and expected results. Each case is a paid call.
- `mcp-config`: print the MCP server entry for a client, in that client's config format.
- `skill`: print or install the agent skill file.
- `passage-model`: download or check the local model that `research` uses to pick passages.
- `update`: check for a later release and print the command that upgrades this install.
- `completions` and `man`: print shell completions or the manual page.
- `sbom`: write a CycloneDX bill of materials from `Cargo.lock`.

`ownserp <command> -h` prints a summary with examples. `ownserp <command> --help` and `ownserp man <command>` give every flag in full, with the exit codes. Commands that report or change something take `--json`, and `--color auto|always|never` sets the color of every command.

## HTTP server and REST API

The HTTP server needs a bearer token on every bind, loopback included. Create one, then start the server:

```sh
ownserp token create laptop
ownserp serve --http
```

`token create` prints the token once, and the store keeps only its hash. The server listens on `127.0.0.1:8777` and answers MCP over Streamable HTTP and the REST API on the same port. A client sends the token as `Authorization: Bearer <token>`.

```sh
curl -sS -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{"q":"rust async"}' http://127.0.0.1:8777/v1/search
```

`GET /v1/openapi.json` describes every REST route, and `/healthz` and `/readyz` answer without a token. The server speaks plain HTTP with no TLS, so keep it on loopback or on a private network that only trusted clients reach. [docs/operations.md](docs/operations.md) covers the routes, the limits, the ledger, and shutdown.

## Uninstall

1. Run `ownserp skill auto-install off` and `ownserp config delete-api-key` while the binary is still installed.
2. Remove the `ownserp` entry from each AI client: `claude mcp remove ownserp --scope user` for Claude Code, and the `ownserp` entry in `~/.codex/config.toml` for Codex and in `~/.commandcode/mcp.json` for Command Code.
3. Delete the skill folders `~/.claude/skills/ownserp`, `~/.agents/skills/ownserp`, and `~/.commandcode/skills/ownserp`, and any project copy made with `ownserp skill install --scope project`.
4. Delete the config folder (`$XDG_CONFIG_HOME/ownserp`, or `~/.config/ownserp`), which holds the profile, the token store, and the caller policy.
5. Delete the data folder (`$XDG_DATA_HOME/ownserp`, or `~/.local/share/ownserp`), which holds the passage model and, by default, the ledger. Deleting the ledger removes the spend history. `ownserp config show` names the ledger folder when it lives elsewhere.
6. Delete the binary, the copy `command -v ownserp` names.

## Documentation

The [documentation index](docs/README.md) lists every reference page: configuration, tools, operations, and troubleshooting. [ARCHITECTURE.md](ARCHITECTURE.md) maps the crates and modules.

## Help

When a part of OwnSERP fails, loses something, or is cut off, such as a paid call of a killed process, the next answer says so once in `problems`, and `ownserp usage` and `ownserp doctor` list it with the fix. [docs/operations.md](docs/operations.md#problems-of-ownserp-itself) explains each one. For a setup problem, run `ownserp doctor` first, then look up the error code in [docs/troubleshooting.md](docs/troubleshooting.md). Ask a question or report a bug at https://github.com/devops-infinity/ownserp/issues. Report a security problem through the private channel in [SECURITY.md](SECURITY.md), never in a public issue.

## Contributing

Contributions are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) explains the setup and the pull request flow. A change lands once `scripts/verify.sh`, the local gate, passes. [RELEASING.md](RELEASING.md) holds the release steps.

## License

Licensed under MIT OR Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).
