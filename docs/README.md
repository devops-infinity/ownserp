# Documentation

Reference pages for configuring, calling, and running OwnSERP. `README.md` at the repository root covers the install and a first search.

- [Configuration](configuration.md): every setting with its environment variable, profile key, flag, default, and bounds; the precedence order; the files and directories; the token rules; the client address; outbound requests; and logging.
- [Tools](tools.md): one surface three ways (MCP, REST, and the command line), the 18 tools with their prices and key arguments, the result shape and `fields`, the time window and link resolving, the budget rules, the prompts, and the skill.
- [Operations](operations.md): running over stdio, HTTP, the container, and the MCPB bundle; the routes and authentication; request limits and lockout; the audit line; `/metrics`; readiness and shutdown; the ledger, its reservation file, and the ledger commands; the bill of materials; direct access; and checking a deployment.
- [Troubleshooting](troubleshooting.md): every error code with its cause and fix, every exit code, and the common symptoms.
- [Threat model](threat-model.md): what the server defends against and what it leaves to the operator.

Project documents sit at the repository root:

- [README.md](../README.md): the product, the install channels, and the quick start.
- [ARCHITECTURE.md](../ARCHITECTURE.md): the codemap, the boundaries, and the cross-cutting rules.
- [CONTRIBUTING.md](../CONTRIBUTING.md): setup, the gate, and the rules for a patch.
- [SUPPORT.md](../SUPPORT.md): where to ask and what to include.
- [SECURITY.md](../SECURITY.md): how to report a vulnerability.
- [RELEASING.md](../RELEASING.md): the release procedure.
- [UPGRADING.md](../UPGRADING.md): the steps a breaking change needs.
- [CHANGELOG.md](../CHANGELOG.md): what changed in each release.
