# Releasing OwnSERP

Everything is prepared on this machine, and the release build runs on GitHub's native runners. Pushing a `v*` tag starts `.github/workflows/release.yml`, which builds every target and creates the GitHub release. `tools/release.sh` sets the version, packages the release locally as a check, and creates the tag; it never commits, pushes, or publishes.

## One-time setup

- Rust 1.100.1 or newer, which `rust-toolchain.toml` pins, plus the toolchain named by `rust-version` in `Cargo.toml` for the MSRV check: `rustup toolchain install 1.94`.
- The gate tools in [Gate tools](#gate-tools). The release runs the gate in strict mode, so a missing `bats`, `ruff`, `cargo-llvm-cov`, `cargo-semver-checks`, or MSRV toolchain, an unreachable crates.io, a crate with neither a crates.io release nor a `v*` tag, or a semver run that fails with `failed to update dependencies`, fails it instead of being skipped.
- cargo-dist 0.34.0, which builds the archives and installers: `cargo install --locked cargo-dist --version 0.34.0`.
- cargo-auditable, because `Cargo.toml` sets `cargo-auditable = true` and dist builds every binary with `cargo auditable`, locally and in the release workflow: `cargo install --locked cargo-auditable`. `tools/release.sh --package` stops when it is missing.
- minisign with the secret key at `~/.minisign/minisign.key`. The matching public key is `minisign.pub` at the repository root. The release workflow requires the `MINISIGN_KEY` secret of the `release` environment, which holds the same secret key and which [GitHub settings the release needs](#github-settings-the-release-needs) sets up: without it the signing step fails and nothing is published, and a key that does not match `minisign.pub` fails the run too. The local package signs `sha256.sum` when the key is present and warns otherwise, because it is only a check.
- A fork needs its own key pair. Create one without a password, because the workflow signs with no prompt: `minisign -G -W -p minisign.pub -s ~/.minisign/minisign.key`. Commit the new `minisign.pub`, store the content of the secret key file as the `MINISIGN_KEY` secret of the fork's `release` environment, and publish the new public key wherever the README names it.
- The cross targets: `rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-gnu aarch64-unknown-linux-musl x86_64-unknown-linux-musl x86_64-pc-windows-msvc`.
- The cross linkers for the local package: `cargo install --locked cargo-zigbuild`, plus `zig` and `zip` from Homebrew.
- `gh auth login` with push access to `devops-infinity/ownserp`, or `GITHUB_TOKEN` in the environment.
- `CARGO_REGISTRY_TOKEN` in the environment for crates.io.
- `MCP_GITHUB_TOKEN`, `GITHUB_PAT`, or `GITHUB_PERSONAL_ACCESS_TOKEN` with the `read:org` scope, so the MCP Registry login needs no browser.
- A git signing key, set up as [Signing key](#signing-key) shows. `--tag` refuses to make an unsigned tag unless you pass `--unsigned`.
- Local hooks, once per checkout: `tools/install-hooks.sh`. The pre-commit hook scans staged content for secrets, and the pre-push hook runs `tools/verify.sh` unless a gate pass is recorded for the same tree in the last 24 hours.

## Gate tools

The gate stops when one of these is missing or older than its floor:

- Bash 4.4 or later. macOS ships 3.2, so install a newer one with `brew install bash` and put it first on `PATH`.
- `cargo`, from https://rustup.rs. `rust-toolchain.toml` pins Rust 1.100.1 with `clippy`, `llvm-tools`, and `rustfmt`, so rustup installs the coverage tools with the toolchain.
- `jq` 1.6 or later.
- `python3` 3.11 or later, because `tools/check-suppressions.py` reads TOML with `tomllib`.
- `shellcheck` and `shfmt`.
- `cargo-audit`, `cargo-deny`, and `cargo-machete`: `cargo install --locked cargo-audit cargo-deny cargo-machete`.
- `gitleaks` 8.19.0 or later, the first release with the `dir` and `git` commands.

These are optional. A missing one is a skipped check, and `--strict` fails on it:

- `cargo-llvm-cov`, for the 80 percent line coverage floor: `cargo install --locked cargo-llvm-cov`.
- `cargo-semver-checks`, for the public API check of `ownserp-core`: `cargo install --locked cargo-semver-checks`.
- `bats`, for the shell tests: `brew install bats-core`, or `sudo apt install bats`.
- `ruff`, for the Python scripts under `tools/`: `brew install ruff`, or `uv tool install ruff`.
- The minimum Rust version, 1.94: `rustup toolchain install 1.94`.

`cargo-nextest` 0.9.150 or later runs the tests with the per-test time limit in `.config/nextest.toml`: `cargo install --locked cargo-nextest`. Without it the tests run through `cargo test`, and an installed copy below 0.9.150 stops the gate. `git` lets the gate record its passes and skip a slow step that nothing changed. `timeout` or `gtimeout` stops a command that hangs; on macOS `brew install coreutils` provides `gtimeout`.

A missing tool's error names the install command for this system: Homebrew on macOS, and `apt`, `dnf`, `pacman`, `zypper`, or `apk` on Linux.

## Signing key

`tools/release.sh --tag` signs the tag with `git tag -s` and checks it with `git tag -v`. Set the key once on the machine that creates tags. For an SSH key:

```sh
git config --global user.signingkey ~/.ssh/id_ed25519
git config --global gpg.format ssh
mkdir -p ~/.config/git
printf '%s %s\n' "$(git config user.email)" "$(cut -d' ' -f1,2 ~/.ssh/id_ed25519.pub)" >>~/.config/git/allowed_signers
git config --global gpg.ssh.allowedSignersFile ~/.config/git/allowed_signers
```

Use the path of your own key. `git tag -v` verifies an SSH signature only with an allowed signers file, so without one the script creates the tag and warns that it could not verify it. To verify a pushed tag on another machine, add the same line to that machine's allowed signers file. Without a signing key, `--tag` stops; pass `--unsigned` to make an annotated tag on purpose.

## GitHub settings the release needs

Two settings live in the repository's GitHub settings, not in a file, so set them by hand before the next tag push. The release job in `.github/workflows/release.yml` sets `environment: release` and reads `MINISIGN_KEY` from that environment.

1. Create the environment. Open Settings, then Environments, choose New environment, and name it `release`. Under Deployment protection rules, tick Required reviewers and add a maintainer. Under Deployment branches and tags, choose Selected branches and tags and add the tag rule `v*`, with no branch rule, so only a run started from a `v*` tag can enter the environment.
2. Move the signing key into it. Under the environment secrets of `release`, add `MINISIGN_KEY` with the content of `~/.minisign/minisign.key`. Then delete the `MINISIGN_KEY` repository secret under Settings, Secrets and variables, Actions, so no other job can read the key.

The `release` environment must exist with these rules before the next tag push. When a workflow names an environment that does not exist, GitHub creates it with no reviewers and no tag rule, so the release runs without the approval, and once the repository secret is gone it fails at signing. With the rules in place, the release job waits after the builds until a reviewer approves it on the run page. A run started by hand through `workflow_dispatch` must start from the tag (pick the tag under "Use workflow from"), because the tag rule checks the ref the run started from.

## Refresh the registry sessions

Run this once per shell session before publishing. It reads every credential from the environment and prints only the account name, so no registry asks for a browser login in the middle of a release.

```bash
tools/registry-auth.sh
```

It refreshes the GitHub CLI, npm, the MCP Registry, and the ghcr login, and it reports whether `CARGO_REGISTRY_TOKEN` is set. Nothing is written to the repository or to a command line. `docker login` and `mcp-publisher login` keep a session on this machine. When you are done publishing, clear them with `docker logout ghcr.io` and `mcp-publisher logout`.

## Cut a release

1. Prepare the version on a branch. The script refuses to run on a dirty tree and never commits.

```bash
git switch main && git pull
git switch -c prepare-x-y-z
tools/release.sh --prepare --patch
```

Use `--minor`, `--major`, or `--version X.Y.Z` instead of `--patch` as needed, and `--dry-run` to see the changes first. Give only one of them; two exit with code 2. It sets the version in `Cargo.toml`, the `ownserp-core` requirement, `Cargo.lock`, `server.json`, `mcpb/manifest.json`, the Dockerfile label, and the README install snippet, adds the `## [X.Y.Z] - DATE` heading to `CHANGELOG.md`, moves the notes under `[Unreleased]` below it, and adds the compare link. When a step fails partway, it puts back every file it touched. A run that was killed leaves `.stamp.prepare` or a `.stamp.*` or `.bak` file behind, and the next `--prepare` stops, names them, and prints the `git checkout` line that restores the stamped files.

2. Review the changelog entries under the new heading, then commit and merge.

```bash
git add -A && git commit -m "chore(release): prepare X.Y.Z"
git push -u origin prepare-x-y-z
gh pr create --fill --base main
```

3. Package the merged commit on macOS. This checks the install folder, runs the strict gate unless a strict pass is recorded for this exact tree in the last 24 hours, builds every target this host supports into a temporary folder, writes the archives, installers, Homebrew formula, npm package, `sha256.sum`, the CycloneDX SBOM `ownserp-X.Y.Z.cdx.json`, and the MCPB bundle, adds the lines that cargo-dist leaves out of `sha256.sum` (the shell and PowerShell installers, `ownserp.rb`, and `ownserp-npm-package.tar.gz`), lists the SBOM and the bundle there too, and then signs the list when the key is present, as the workflow does, swaps the result into `dist/` only when every step worked, writes `dist/COMMIT` with the commit it was built from, and installs the host binary into `~/.local/bin`. It stops when one of those installer files is missing. It also fails when the host binary does not answer `--version` within 30 seconds, and leaves the installed copy in place.

```bash
git switch main && git pull
OWNSERP_ALLOW_PARTIAL=1 tools/release.sh --package
```

A macOS host builds the Apple and Linux targets and skips the Windows one, which needs a Windows host, and a set that skips a target is refused unless `OWNSERP_ALLOW_PARTIAL=1` is set. The release workflow builds every target and its own SBOM on its own runners, so the local package serves as the check before the tag.

4. Create the tag with the script, then push it. `--tag` only runs after `--package`: it requires a clean tree on `main` equal to `origin/main` (the fetch gives up after 60 seconds and never asks for a password), changelog entries for the version, a `dist/` packaged for this version, `dist/COMMIT` equal to `HEAD`, no existing `vX.Y.Z` tag, and a signing key. An existing tag stops it with the next step for that tag: push it when origin lacks it, prepare a new version when origin has it, or take origin's copy when the two differ. It reuses the strict gate pass that `--package` recorded for the same tree, or runs the strict gate once; a gate run that moves `HEAD`, changes the tree, or records no strict pass tags nothing. Then it creates the signed tag `vX.Y.Z` at the commit it checked and verifies it with `git tag -v`. `--unsigned` makes an annotated tag when no signing key is set. It never pushes. The `release` environment must exist before this push; see [GitHub settings the release needs](#github-settings-the-release-needs).

```bash
tools/release.sh --tag
git push origin vX.Y.Z
```

The run is at https://github.com/devops-infinity/ownserp/actions/workflows/release.yml. Its first job checks the tag before anything builds: the tag must exist, must be an annotated tag, and must point at a commit on `main`, and the checkout must be that commit. A `workflow_dispatch` run whose `tag` input names a branch or a missing tag fails there. The build and release jobs then confirm that their own checkout is the same commit. After the builds, the release job waits for a reviewer to approve the `release` environment. It attaches one archive and checksum per target, the shell and PowerShell installers, `ownserp.rb`, `ownserp-npm-package.tar.gz`, `source.tar.gz`, the CycloneDX SBOM `ownserp-X.Y.Z.cdx.json`, the MCPB bundle with its `ownserp-X.Y.Z.mcpb.sha256` file, one `<target>-dist-manifest.json` file per target, `sha256.sum`, its signature `sha256.sum.minisig`, and `minisign.pub`. Each target builds on its own native runner (`macos-26`, `ubuntu-24.04`, `ubuntu-24.04-arm`, `windows-2025`) with `cargo auditable`, so no cross linker is involved and every binary carries its dependency list for `cargo audit bin`. The x86_64 Linux build leg (`x86_64-unknown-linux-gnu`) builds the SBOM from `Cargo.lock` with the binary it just built, with `SOURCE_DATE_EPOCH` set to the tagged commit time. The release job runs no built binary. It checks that the SBOM is a CycloneDX document with components and adds its checksum to `sha256.sum`, and it adds the lines for the shell and PowerShell installers, `ownserp.rb`, `ownserp-npm-package.tar.gz`, and the MCPB bundle before it signs, so the signed list covers all of them. It fails when one of those installer files is missing. The signing step fails when the `MINISIGN_KEY` secret is missing, so a release never ships unsigned checksums, and it writes the key file under `umask 077`, so the key is never readable by another user. The build jobs restore no dependency cache, so a cache written by another run never reaches a release binary, and only the step that runs `gh` gets the token that can write the release. The release notes are the `## [X.Y.Z]` section of `CHANGELOG.md`, and the job fails when that section is missing or empty.

The workflow uploads into a draft and publishes the draft only after every file is attached. A re-run deletes a draft left by a failed run and starts a new one. It refuses a release that is already published and replaces none of its files: to fix a published release, cut a new version.

5. Publish the other channels after the release exists, on your order.

```bash
gh release download vX.Y.Z --pattern 'ownserp-npm-package.tar.gz' --pattern 'sha256.sum' --pattern 'sha256.sum.minisig' --pattern 'ownserp.rb' --dir dist --clobber
tools/publish-npm.sh
gh release upload vX.Y.Z dist/ownserp-npm.sha256
cargo publish -p ownserp-core --locked
cargo publish -p ownserp --locked
mcp-publisher publish
```

- npm: `tools/publish-npm.sh` publishes from this machine, after the workflow has signed `sha256.sum`, so the npm tarball it packs cannot be in the signed list; the unmodified `ownserp-npm-package.tar.gz` is. The script takes the package from the signed archive `dist/ownserp-npm-package.tar.gz`: it verifies `dist/sha256.sum.minisig` against `minisign.pub`, checks the archive's SHA-256 against its line in `dist/sha256.sum`, and unpacks it into a fresh temp folder, never into `target/`. It stops and names the download command when the archive or the signed list is missing or does not match. It adds `mcpName`, then packs the package with `npm pack --ignore-scripts` and publishes it with `npm publish --ignore-scripts`, so no package script runs while the npm token is in reach. It prints the tarball's SHA-256 line before it publishes that exact tarball. When the publish succeeds, it writes the line to `dist/ownserp-npm.sha256` before it checks the registry, so a failed check does not lose the hash. Attach that file to the release with `gh release upload vX.Y.Z dist/ownserp-npm.sha256` and add the printed line to the release notes with `gh release edit vX.Y.Z --notes-file`, so a user can check the tarball from `npm pack @devops-infinity/ownserp@X.Y.Z`.
- Homebrew: copy `dist/ownserp.rb` into `devops-infinity/homebrew-tap` under `Formula/ownserp.rb`, run `brew audit --strict devops-infinity/tap/ownserp`, then commit and push the tap. The generated formula needs two fixes first: drop the `version` line, because the URL already carries the version, and give `test` a real assertion, because the generated one is empty. `brew audit --strict` fails on both.
- crates.io: `cargo publish -p ownserp-core --locked`, then `cargo publish -p ownserp --locked`. The core crate goes first, because the binary crate depends on it.
- MCP Registry: publish npm first, then `mcp-publisher publish`, which reads `server.json`. The listing names the npm package, so the registry checks `mcpName` inside the published package; `tools/publish-npm.sh` injects `mcpName` before packing. A published npm version cannot be changed afterward, so a version published without `mcpName` cannot be listed. To list the MCPB bundle instead, point `server.json` at the release URL and copy `fileSha256` from `ownserp-X.Y.Z.mcpb.sha256`, because each build of the bundle differs; the workflow pins timestamps and drops extra zip attributes, so the hash for a version holds still once built.
- Container:

```bash
docker buildx build --platform linux/amd64 \
  -t ghcr.io/devops-infinity/ownserp:X.Y.Z \
  -t ghcr.io/devops-infinity/ownserp:latest --push .
```

The image is amd64 only. An arm64 image means a second platform under emulation, which compiles the whole Rust release profile on this machine.

## Roll back a release

A published version cannot be replaced in place on crates.io or npm, so a bad release is withdrawn on each channel and followed by a fixed release with a higher version. Act on every channel the bad version reached.

- GitHub: mark the release as a pre-release or delete it with `gh release delete vX.Y.Z --yes`, so `releases/latest` and the installers point at the previous release again. Keep the tag unless it points at the wrong commit; delete a wrong tag with `git push origin :refs/tags/vX.Y.Z` and `git tag -d vX.Y.Z`.
- crates.io: `cargo yank --version X.Y.Z ownserp`, then `cargo yank --version X.Y.Z ownserp-core`. A yanked version stays downloadable for existing lockfiles but is no longer picked for new ones.
- npm: `npm deprecate @devops-infinity/ownserp@X.Y.Z "broken release, use X.Y.W"`, naming the version to use. Move the `latest` dist-tag back with `npm dist-tag add @devops-infinity/ownserp@<previous> latest`.
- Homebrew: revert the formula commit in `devops-infinity/homebrew-tap` with `git revert <commit>` and push the tap.
- Container: point `latest` back at the previous image with `docker buildx imagetools create -t ghcr.io/devops-infinity/ownserp:latest ghcr.io/devops-infinity/ownserp:<previous>`.
- MCP Registry: publish a corrected `server.json` with `mcp-publisher publish`, naming the previous version or the fixed one.

Then record the problem under `[Unreleased]` in `CHANGELOG.md` and cut the fixed release with the steps above.

## npm without one-time codes

npm asks for a one-time code on every publish when the account has two-factor authentication and the stored credential is an interactive login. Replace that once with a granular token that bypasses it:

1. Open https://www.npmjs.com/settings/<your-user>/tokens, choose Generate New Token, then Granular Access Token.
2. Allow read and write for the `@devops-infinity/ownserp` package only, set the shortest expiry that covers the release, and tick "Bypass two-factor authentication".
3. Run `tools/npm-auth-setup.sh` and paste the token. It is read with echo off, written to your user npmrc with owner-only permissions, and never printed.

After that, `tools/publish-npm.sh` publishes the cargo-dist package from the signed `dist/ownserp-npm-package.tar.gz` and verifies that the registry answers with the same version. It asks 24 times, 10 seconds apart; `PUBLISH_POLL_ATTEMPTS` and `PUBLISH_POLL_DELAY` change both. When the registry never answers with the version, it keeps the packed tarball and prints its folder. It refuses when the generated package and the workspace disagree on the version, and it names the fix when npm still answers with EOTP.

## Install or reinstall locally

```bash
tools/install-local.sh --check   # print the platform and the plan, change nothing
tools/install-local.sh --gate    # gate, dist build, install, agent skill, machine setup, doctor
tools/set-up-machine.sh          # passage model, shell help, MCP entries; safe to run again
tools/reinstall.sh               # gate, release build, install to ~/.local/bin
tools/reinstall.sh --debug       # debug build, faster to iterate
tools/reinstall.sh --dry-run     # show what the prune would drop and what would be built
tools/reinstall.sh --skip-gate --dir /usr/local/bin
```

`tools/install-local.sh` gets a real build onto this machine without the GitHub release workflow. It builds the host target only, with the `dist` profile and `cargo auditable`, and writes no archive, installer, checksum, or signature; `tools/release.sh --package` does that.

### Test a build on other machines before a release

Each test machine builds its own binary from the same commit, so nothing is published and no registry is touched. On each machine:

```bash
git clone https://github.com/devops-infinity/ownserp.git   # once
cd ownserp
git fetch origin
git switch --detach <commit or branch to test>
tools/install-local.sh
command -v ownserp && ownserp --version && ownserp doctor
```

[From a checkout](README.md#from-a-checkout) lists what each machine needs and what the installer does. Restart a running `ownserp serve` after the install. To return a machine to `main`, run `git switch main`, `git pull --ff-only`, and `tools/install-local.sh` again.

## The gate by hand

`tools/verify.sh` is the gate the release runs, in strict mode: shell syntax, ShellCheck, the bats shell tests four files at a time, shfmt over the scripts and the Bats files, ruff, `cargo fmt --check`, the version stamps, suppression recheck dates, `cargo machete`, a `gitleaks` scan of the tree and of the commit history, `cargo audit` with the three reasoned suppressions, `cargo deny check`, clippy with warnings denied, one test run through `cargo llvm-cov nextest` under the 80 percent line coverage floor, the MSRV build, the semver check of `ownserp-core`, doc tests, and docs. Without `cargo-llvm-cov` the tests run alone through `cargo-nextest` or `cargo test`. Without `--strict` or `OWNSERP_STRICT_GATE=1` it skips the bats tests, ruff, the MSRV build, the semver check, or coverage when their tool is missing, and says so. It also skips the semver check when crates.io cannot be reached, when there is neither a crates.io release nor a `v*` tag to compare against, or when `cargo semver-checks` fails with `failed to update dependencies`. That last one is a resolution failure in the tool's scratch project, not an API break. A failing step keeps its full output in `target/verify-failed.log`. Run it before any push.

A slow step is not run again when nothing it reads has changed since it passed in the last 24 hours; `--fresh` runs every step. A run with no skipped check, a clean tree, and no change during the run records its tree in `.git/ownserp-gate-passed`, which `--package`, `--tag`, and the pre-push hook reuse. Build data over `--build-limit-gb` (default 200 GB) is emptied with `cargo clean` before the cargo steps.

The gate puts the toolchain pinned in `rust-toolchain.toml`, as installed through rustup, first on `PATH`. It runs the MSRV build with that version's own toolchain folder first on `PATH`. When the pinned toolchain is not installed through rustup, it warns and uses the `cargo` on `PATH`.

## Check the library API before a tag

`ownserp-core` is a published library, and the gate's semver step runs `cargo semver-checks check-release --package ownserp-core` against its latest crates.io release (the latest `v*` tag when the crate is not on crates.io). While `Cargo.toml` still carries the released version, the step adds `--release-type major` and prints a line saying so, because the unreleased work may break the API on purpose. Once `tools/release.sh --prepare` sets the next version, the step runs without the override, so the version you named decides what may change: a break in a minor or patch release fails the strict gate. Restore the public item, or name a major version and record the break in the changelog. When the tool fails with `failed to update dependencies`, the gate reports a skipped check, not an API break, because the tool could not resolve the dependencies of its scratch project. The strict gate fails on that skip, as it does on every other.

`cargo semver-checks` does not see every break. Before a tag, also read `git diff vPREVIOUS -- crates/ownserp-core/src/lib.rs` and the public items it exports for a changed function signature, a new required field, a changed trait bound, a removed `Default`, or a changed `#[non_exhaustive]`, and read the REST, MCP, and command-line surfaces for a changed error code, status, exit code, argument, or answer field. Each break needs a `**Breaking:**` line in the changelog and its steps in `UPGRADING.md`.

## Release candidate

The release tools accept only a plain `X.Y.Z` version, so there is no published candidate. A release with a breaking change, or one that changes the ledger or the reservation file, is tried first from its branch: install it on each machine that runs the server with the steps under [Test a build on other machines before a release](#test-a-build-on-other-machines-before-a-release), use it for at least two days, and then prepare the version.

## What a release does not do

- It does not run the release workflow. Pushing the tag does that.
- It does not commit, push, push a tag, or publish a release. Those are separate commands you run.
- It does not push the Homebrew formula. Copy `dist/ownserp.rb` into the tap and push it.
- It does not publish to crates.io, npm, the MCP Registry, or the container registry. Each stays a deliberate command after `tools/registry-auth.sh`, so a publish is never an accident.
