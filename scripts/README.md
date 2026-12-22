# Scripts

Stack: rust, docker. This file is generated from `devkit.toml`, so change that file and run the kit sync.

Lifecycle order: setup, doctor, dev, verify, install, smoke, rehearse, release, publish.

- `scripts/setup.sh`
  - `hooks`: `bash scripts/tasks/install-hooks.sh`
  - `machine` (manual): `bash scripts/tasks/set-up-machine.sh`
  - `registries` (manual): `bash scripts/tasks/registry-auth.sh`
- `scripts/doctor.sh`
  - checks the tools, services, and files
- `scripts/verify.sh`
  - `gate`: `bash scripts/tasks/verify.sh`
- `scripts/install.sh`
  - `local`: `bash scripts/tasks/install-local.sh`
  - `reinstall` (manual): `bash scripts/tasks/reinstall.sh`
  - `archive` (manual): `bash scripts/tasks/install-archive.sh`
- `scripts/smoke.sh`
  - `server`: `bash scripts/tasks/smoke.sh`
- `scripts/rehearse.sh`
  - `artifacts`: `bash scripts/tasks/build-artifacts.sh`
  - `artifact-tests`: `bash scripts/tasks/test-artifacts.sh`
- `scripts/release.sh`
  - `prepare` (manual): `bash scripts/tasks/release-prepare.sh`
  - `tag` (manual): `bash scripts/tasks/release-tag.sh`
- `scripts/publish.sh`
  - `npm-preview` (manual): `bash scripts/tasks/npm-preview.sh`
  - `npm` (manual, remote): `bash scripts/tasks/publish-npm.sh`

Every script takes `--dry-run`, `--json`, `--list`, `--last`, `--schema`, `--keep-going`, `--strict`, `--skip STEP`, `--yes`, `--approve ID`, `-v`, and step names. `verify` also takes `--changed` and `--parallel`.

A destructive step runs with `--yes`. A remote step runs with `--approve ID`, and `--dry-run` prints that id.

`--last` prints the last result of a script, and says so when that run was cut off.

Exit codes: 0 ok, 1 step failed, 2 usage, 3 missing tool, 4 service down, 5 config, 6 port busy, 7 refused, 8 timeout, 130 interrupted, 143 terminated.
