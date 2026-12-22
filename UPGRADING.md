# Upgrading OwnSERP

This page holds the steps to move from 5.0.0 to [Unreleased], and from 4.0.0 to 5.0.0. `CHANGELOG.md` lists every change, including the ones that need no step.

6.0.0 was tagged and never published, and [Unreleased] carries its changes, so there is one step from 5.0.0.

On 4.0.0? Do the steps of both parts, and skip the two that changed again: they say so.

On 3.x? Follow the [UPGRADING.md of the v4.0.0 release](https://github.com/devops-infinity/ownserp/blob/v4.0.0/UPGRADING.md) first, then come back here.

## From 5.0.0 to [Unreleased]

Three changes need a look, and nothing here needs a new setting.

### A start no longer stops at a bad entry or a missing budget

This change is breaking for an operator who counts on a refused start as a check.

Before: one bad bearer token, host, or tool name stopped every command, an entry in `callers.json` for a name without a token stopped `serve --http`, and a bind beyond loopback needed `session_budget_credits`.

After: a bad entry is skipped and named in the log and in `ownserp doctor`, and lets nobody in. The server starts on every bind with one usable token, and warns when no budget caps the spending.

Fix: read the warnings of `ownserp doctor --http` in place of the exit code of a start, and set `session_budget_credits` when callers beyond this machine must not spend without a cap.

### The agent skill install always writes

This change is breaking for a script that passes `--force`, and for anyone who edits the installed skill.

Before: `ownserp skill install` refused a copy that differed unless `--force` was given, `ownserp serve` kept a copy that you had changed, and a symbolic link stopped every write.

After: both replace the copy, and the old text is not kept. A symbolic link stays, and the skill lands in the place it points to. An older build still leaves the copy of a newer build alone at startup.

Fix: drop `--force` from every script, and copy your own text out of the skill folder before you upgrade. To keep your own text in the skill folder, run `ownserp skill auto-install off`, or put your text in a skill of its own under another name. A script that reads `--json` no longer meets the outcomes `keptEdited` and `left`, or the state `link`: a linked copy carries its real path in `realFile`.

### Local addresses are sent to Serper

This change is breaking for a client that counts on `ownserp.bad_request` for a local URL.

Before: `scrape` and `lens` refused a URL on a local address or name before anything was sent.

After: the URL is sent. Serper cannot reach such an address, so the read normally fails there, and the `remedy` names `ownsearch fetch URL`, which reads it from your own machine. The call can cost credits when Serper bills it.

Fix: read a local page with `ownsearch fetch URL`.

### Changes that need no step

- A client on the same network reaches the HTTP server by its local address or local name with no `OWNSERP_ALLOWED_HOSTS`. A list that you set stays exact: remove it when it held only local hosts.
- A profile with a `version` other than 1 loads again.
- `batch` is served by default. An operator who does not want it sets `enable_batch = false`.
- A repeated search within 6 hours comes from memory at 0 credits. A client that needs a live answer each time sends `tbs`, or the operator sets `cache_ttl_secs = 0`.
- The passage model, about 132 MB, is downloaded by the first `research` call that reads pages.
- Requests to Serper and GitHub no longer carry `ownserp/VERSION` as the user agent.
- A damaged ledger, reservation file, run-once store, or `args.key` is moved aside in the ledger folder and stays there. Delete the `*damaged*` files when nobody needs them, or run `ownserp audit remove`, which deletes all ledger files.
- A script that reads the `state` of the reservation file meets `repairable` where it met `damaged`, and `ownserp audit verify` exits `0` for it.
- A key stored with `ownserp config set-api-key` reaches a running server without a restart.
- Your own profile, token file, and other files with mode 664, and your own folders with mode 775, work as they are. ownserp closes them to other users and names each one in the log.

### Rust API of ownserp-core

- `stop_signal` is gone. Make a `ShutdownSignals` with `register` before the work starts, and wait with `next` for each signal.
- `SkillCopy::Link` is gone. `linked_skill_file` returns the real file of a linked copy.
- `is_edited` of `SkillCopy::Differs` is true when no build record vouches for the text, also when there is no record.
- `ReservationState` has the new variant `Repairable`, `LedgerState::DamagedChain` is usable, and `rotate_damaged` carries each caller's last 24 hours.

## Who is affected by 5.0.0

- High impact: a client that sends `runOnceKey` and repeats a failed call with the same key.
- High impact: anyone who runs several ownserp processes on one ledger folder.
- Medium impact: a script that reads the text of `doctor`, `tools`, `token`, `audit`, `config`, `skill`, `passage-model`, `update`, or `eval`, or that searches standard error for `ownserp:`.
- Medium impact: a script that counts on exit code 0 from `ownserp eval` or `ownserp batch` after failed calls.
- Medium impact: anyone who links the agent skill folder, the skills folder, or a client folder such as `~/.claude`, or who edits the installed skill.
- Low impact: a script that reads the tool call log line from the standard error of a tool command.
- Low impact: a profile with a `version` other than 1, and a `scrape` or `lens` call to a name on a private network.
- Low impact: anyone who installs or releases from a checkout with the scripts of `tools/`.
- Low impact: Rust code that uses `ownserp-core`.

The move takes a few minutes per machine.

## Before you start

- Install the release through the channel you used before. `ownserp update` prints the command for your install.
- Stop every running `ownserp serve` and every other ownserp process that uses the same ledger folder, and start them again after the install. The new release writes `run-once.jsonl` in store format 2, and an older process then refuses every keyed call with `ownserp.ledger_fault`. `ownserp doctor` names any older ownserp process that still runs.

## A run-once key is held after an uncertain failure

This change is breaking.

Before: every failed call freed its `runOnceKey`, so a repeat with the same key ran again, and paid again when the first call had been billed.

After: only a call that is known to be unbilled frees its key, such as one with a refused connection, a `429`, or a budget refusal. After a lost connection, a timeout, a cancel, a `502` or `504` from Serper, an answer that could not be stored, or a process that died, the key is held for the rest of its 24 hours. A repeat gets the new code `ownserp.run_once_unknown`, `409` over REST and exit code 4 on the command line, and nothing is sent.

Fix: on `ownserp.run_once_unknown`, call `usage`, and send a new `runOnceKey` when you accept to pay for the call again. The first keyed call of the new release moves the store to format 2 by itself.

## Text output has a new shape

This change is breaking for a script that reads text. The JSON documents of the commands and of the tools keep their fields.

Before: each command printed lines of its own form, and every message on standard error started with `ownserp:`.

After:

- A tool command prints a page to read on a terminal. In a pipe it prints the same JSON as before, and `--json` gives the JSON on a terminal too.
- Errors start with `error:` and warnings with `warning:`, with the cause, the fix, and the code on lines of their own.
- `doctor` prints checks, numbered problems, and a `Result:` line. The setting values moved to `ownserp config show`.
- A failed tool command writes only its error to standard error. The `tool call` and `tool call failed` log lines need `-v`, `--log-level`, or `RUST_LOG`.

Fix: pass `--json` in every script that reads the output of a command. These commands take it now too: `audit rotate`, `audit remove`, `token remove`, `config set-api-key`, `config delete-api-key`, `skill install`, `skill auto-install on` and `off`, `passage-model status` and `sync`, and `mcp-config --write`.

## Failed calls change the exit code of eval and batch

Before: `ownserp eval` exited 0 when some calls failed, and `ownserp batch` exited 0 when every query failed.

After: `eval` exits with the code of the first failed call, and `batch` exits 5 when every query failed. The report and the document stay on standard output.

Fix: update a script that reads these exit codes.

## The agent skill install leaves more copies alone

Skip this step when you go to [Unreleased], which replaces every copy and follows links.

Before: `ownserp serve` replaced any copy that differed, and wrote through a linked folder.

After: it keeps a copy that you changed, with a warning, and it leaves a copy alone when the file, the skill folder, the skills folder, or the client folder is a symbolic link, also with `--force`.

Fix: to get the built-in text back, run the command that `ownserp doctor` names, such as `ownserp skill install --tool claude-code --force`. To let ownserp keep a copy behind a link current, replace the link with a real folder.

## Stricter checks

Skip this step when you go to [Unreleased], which loads every profile version and sends local addresses.

- A profile with a `version` other than 1 is refused. Set `version = 1` or delete the line.
- `scrape` and `lens` refuse 100.64.0.0/10, all of 0.0.0.0/8, host names without a dot, and names under `.lan`, `.corp`, `.home`, and `.localdomain`, before any credit is spent. Serper cannot reach such an address, so pass a public URL.

## The local scripts moved to scripts/

This change is breaking for a checkout. The options of a script stand after `--`, as in `scripts/install.sh -- --gate`.

- `tools/verify.sh` is `scripts/verify.sh`. `--strict` stays in front, and `--fresh` and `--build-limit-gb` go after `--`.
- `tools/install-local.sh` is `scripts/install.sh`, and `tools/reinstall.sh` is `scripts/install.sh reinstall`.
- `tools/install-hooks.sh` is `scripts/setup.sh`, `tools/set-up-machine.sh` is `scripts/setup.sh machine`, and `tools/registry-auth.sh` is `scripts/setup.sh registries`.
- `tools/smoke.sh URL` is `scripts/smoke.sh -- URL`.
- `tools/npm-auth-setup.sh` is `bash scripts/tasks/npm-auth-setup.sh`.
- `tools/release.sh --prepare` is `scripts/release.sh prepare`, and `--tag` is `scripts/release.sh tag`. `--package` is `scripts/verify.sh --strict`, then `scripts/rehearse.sh`, and `scripts/install.sh archive` when you want its binary installed.
- `tools/publish-npm.sh --dry-run` is `scripts/publish.sh npm-preview`. The publish itself is `scripts/publish.sh npm --dry-run`, then the command it prints with `--approve`.

Fix: in a checkout that has the git hooks on, pull and go on, because git reads them from `.githooks`.

## Rust API of ownserp-core

- `SkillCopy::Link` carries the linked path, and `SkillCopy::Differs` carries `is_edited`.
- `sync_passage_model` takes a second argument, which is called before each download. Pass `|_| {}` to ignore it.

## Verify the upgrade

1. Run `ownserp --version` and confirm the version you installed. The line also names the commit and the build date.
2. Run `ownserp doctor`. Confirm that its last line starts with `Result: ok.`, or read the numbered problems above it.
3. For an HTTP server that callers beyond this machine reach, run `ownserp doctor --http --bind <your bind>` and confirm the same.

## Roll back

From [Unreleased] to 5.0.0, set `version = 1` in a profile that holds another version, then install 5.0.0 through the same channel. No stored file changed its format. A server on a bind beyond this machine needs `session_budget_credits` again.

From 5.0.0 to 4.0.0, stop every ownserp process on the ledger folder, delete `run-once.jsonl`, `run-once.lock`, and the `run-once` folder from it, because 4.0.0 cannot read them, then install 4.0.0 through the same channel and start it again. Deleting them forgets the stored answers, so a repeat of a keyed call pays again.
