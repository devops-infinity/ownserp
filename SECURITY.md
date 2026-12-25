# Security Policy

## Scope

This policy covers the `ownserp` binary and crates in this repository, the container image built from the `Dockerfile`, the release workflow, and the install scripts in `scripts/`.

The binary reads the Serper API key from `SERPER_API_KEY` or the OS keychain, never from a flag. Every display shows only the key's last four characters, and an upstream error that echoes it gets `[redacted]` in its place. `ownserp token create` stores only the SHA-256 hash of each bearer token. A bad token entry is skipped and lets nobody in. The HTTP server refuses to start without a usable token on every bind, loopback included, and refuses every request to `/mcp`, `/v1`, and `/metrics` that lacks an active token. Those routes also refuse a `Host` header with a public name the operator did not list and an `Origin` header from a public web page, so no public page can reach the server through the browser of a user. Local addresses and names pass by default. The ledger keeps an HMAC of the call arguments, never the query text. A recorded problem holds no arguments, results, tokens, or folder paths, a caller sees no problem of another caller, and `/readyz`, which needs no token, names only codes and levels. Nothing of this is sent anywhere. The container runs as the unprivileged user 10001.

Outgoing requests go to Serper, to GitHub for `ownserp update`, and to huggingface.co for the passage model, whose files are checked against pinned SHA-256 digests. None of them names this tool or its version. A request goes out directly, and through the proxy that the environment names only when no direct connection can be made. The TLS connection then still ends at the server, so an HTTP or SOCKS proxy sees the host name and not the API key, and a login in the proxy address is never logged or shown.

Every string from Serper passes a sanitizer that drops control and invisible characters, and the server tells the client that result text is data, never an instruction. No setting of ownserp caps the spend: `per_call_credit_ceiling` and `session_budget_credits` in the profile, and the call and credit numbers in `callers.json`, are for reference and refuse nothing.

## What is protected, and from whom

- The Serper API key, from result text, logs, and callers: it is read from the environment or the OS keychain, sent only to Serper hosts, and masked or redacted in every output.
- The credits of the account, from callers of the HTTP server: a bearer token on every route but the health routes, a lock after five wrong tokens, and the tool list per caller in `callers.json`. A caller with a valid token can spend every credit of the account. ownserp itself does not limit requests, so a public server puts such a limit in its reverse proxy (Caddy).
- The server, from a web page in the browser of a user: the `Origin` and `Host` checks run before the token check.
- The model that reads a result, from the open web: the sanitizers in `text.rs`, and the statement that result text is data.
- The tool list and the tokens, from a broken edit: a token file, token store, `callers.json`, or profile that cannot be read keeps its last good version, and an entry that cannot be read never allows more than before. The price is that a token removed only in a broken file still works until the file is fixed, so revoke with `ownserp token revoke`, which writes the whole file or nothing. A stdio server whose list of allowed tools is not known at its start, also after a misspelled `--allowed-tools`, opens only `usage` and `status`, and an HTTP server does not start.
- The files on disk, from other users of the machine: private folders, mode 600, no followed links for ownserp's own files, and an owner check before a profile, a token file, or a key is trusted.
- The passage model and the releases, from a changed download: pinned SHA-256 digests, a signed tag, and signed checksums.

A user who can already act as the account that runs ownserp is outside these limits.

## Supported versions

- 10.0.x: receives security fixes, shipped on crates.io as `ownserp`, on npm as `@devops-infinity/ownserp`, on GitHub releases, and as `ghcr.io/devops-infinity/ownserp`.
- Every earlier release line, and pre-release builds: no fixes. Upgrade before you report a problem.

## Report a vulnerability

Email sazzad@devops.bd with "ownserp security" in the subject.

Never report a vulnerability in a public issue, pull request, or discussion.

## What a report contains

- The affected version, from `ownserp --version`.
- The operating system and how the server runs: stdio, Streamable HTTP, container, or a bundle.
- The steps that reproduce the problem, with the arguments and configuration that matter.
- The impact you saw, such as a leaked credential, a bypassed authorization check, or a crash.
- Any proof of concept, with secrets removed.

## Response

The report gets a reply on its private thread within 3 days. Severity is rated with CVSS. A confirmed critical problem gets a fixed release within 7 days, and a high one within 30 days, counted from the confirmation. A lower one ships in the next planned release. A GitHub security advisory goes out with the fix, with a CVE ID requested through GitHub. When a fix needs more time, the thread says why and gives a later date.

Dependencies move to their most recent releases at least once a month, and at once when an advisory names one.

## Out of scope

The Serper.dev service, the MCP client and its model, the OS keychain, and flaws in a third-party dependency follow their own security processes. Revoke a Serper API key that leaked outside this server at https://serper.dev/api-keys.

These documented limits are not vulnerabilities: five wrong tokens lock an address for 30 seconds, also the address of a reverse proxy that all clients share, while a correct token still passes; the HTTP server has no TLS, so it belongs on loopback or a trusted private network; a caller with a valid token can spend all credits of the account, a token with no entry in `callers.json` can read every caller's counts in `/metrics` and `usage`, and `cost.sessionCredits` on every result shows the shared total; a local user who can write the ledger folder can rewrite its unkeyed hash chain; and look-alike letters or plain persuasion in a result still reach the model.

## Verifying releases

Every GitHub release signs `sha256.sum` with minisign as `sha256.sum.minisig`, and `minisign.pub` holds the public key. That list covers the archives, installers, Homebrew formula, npm package archive, CycloneDX SBOM `ownserp-X.Y.Z.cdx.json`, and the MCPB bundle. The tarball on npm is packed after signing, so it sits outside the list. The README section "Release archive" shows the check. Advisories appear at https://github.com/devops-infinity/ownserp/security/advisories.
