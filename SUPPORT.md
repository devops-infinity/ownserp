# Support

Ask a question, report a bug, or request a feature in an issue at https://github.com/devops-infinity/ownserp/issues. Include the version from `ownserp --version`, the command or tool you called, and the output you got.

## Before you write

- Run `ownserp doctor`. It prints every resolved setting and where it came from, with the key masked. It lists every problem `serve` would refuse, checks the ledger and its arguments key, and probes the Serper API.
- Read `docs/troubleshooting.md`. It holds the fix for every error code and every exit code. A failed call names its own code and remedy in the answer.
- Read `docs/operations.md` for a running HTTP server: the routes, the limits, the ledger commands, and the deployment checks.
- Search the open issues for the same problem.

## A bug or a question

- A bug is behavior that differs from `README.md` or the pages under `docs/`. Open an issue with the smallest case that shows it.
- A question about your setup is an issue too. Say how the server runs: stdio, HTTP, the container, or the MCPB bundle.
- A proposal for a change follows `CONTRIBUTING.md`.

## Security

Do not report a vulnerability in a public issue. `SECURITY.md` holds the private channel and what a report contains.

## Supported versions

Only the latest release gets fixes. Upgrade to it before you report a problem. `ownserp update` names the latest release and the command that upgrades your install. `UPGRADING.md` holds the steps a breaking change needs.

## Where to read next

- `README.md`: the product, the install channels, and the quick start.
- `docs/README.md`: the index of the reference pages.
- `ARCHITECTURE.md`: the codemap and the boundaries a change must respect.
- `CONTRIBUTING.md`: setup, the gate, and the rules for a patch.
