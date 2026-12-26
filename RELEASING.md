# Releasing OwnSERP

The maintainer cuts every release from this machine. `scripts/release.sh prepare` sets the version, `scripts/rehearse.sh` builds the release files and tests them, and `scripts/release.sh tag` creates the tag. None of them commits, pushes, or publishes. Pushing the tag starts `.github/workflows/release.yml`, which builds every target and publishes the GitHub release.

## Prerequisites

- The tools `scripts/verify.sh` needs, as `CONTRIBUTING.md` lists them. The release runs the gate in strict mode, so `bats`, `ruff`, `cargo-llvm-cov`, `cargo-semver-checks`, and the Rust 1.94 toolchain are required too.
- cargo-dist, which builds the archives and installers: `cargo install --locked cargo-dist --version 0.34.0`.
- cargo-auditable: `cargo install --locked cargo-auditable`.
- The cross targets: `rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-gnu aarch64-unknown-linux-musl x86_64-unknown-linux-musl x86_64-pc-windows-msvc`.
- The cross linkers: `cargo install --locked cargo-zigbuild`, plus `zig` and `zip`.
- minisign, with the secret key at `~/.minisign/minisign.key`. It must match `minisign.pub` at the repository root.
- A git signing key, as [Signing key](#signing-key) shows.
- `gh auth login` with push access to `devops-infinity/ownserp`.
- For publishing: `CARGO_REGISTRY_TOKEN`, `NPM_TOKEN`, and `MCP_GITHUB_TOKEN` with the `read:org` scope. Run `scripts/setup.sh registries` once per shell to check them and refresh each login.
- The npm token lives in one place, the variable `NPM_TOKEN` that your shell profile exports. The `_authToken` line of [npm's user settings](https://docs.npmjs.com/cli/configuring-npm/npmrc) names that variable and holds no token, so npm reads it from the shell that starts it. Run the release from a shell that has loaded the profile. For the token, create a Granular Access Token on npmjs.com with read and write access to `@devops-infinity/ownserp` alone and "Bypass two-factor authentication" ticked, so `npm publish` asks for no one-time code. A new token is a change of the profile and of nothing else.
- A GitHub environment named `release`, set up once under Settings, then Environments. Give it a tag rule of `v*` with no branch rule, and the `MINISIGN_KEY` secret, which holds the content of `~/.minisign/minisign.key`. Set no required reviewer, because the release would then wait for an approval. Keep no `MINISIGN_KEY` repository secret.

## Signing key

`scripts/release.sh tag` signs the tag with `git tag -s` and checks it against `allowed_signers` at the repository root. The release workflow runs the same check and refuses a tag that no key in that file signed. Set the key once on the machine that creates tags. For an SSH key:

```sh
git config --global user.signingkey ~/.ssh/id_ed25519
git config --global gpg.format ssh
mkdir -p ~/.config/git
printf '%s %s\n' "$(git config user.email)" "$(cut -d' ' -f1,2 ~/.ssh/id_ed25519.pub)" >>~/.config/git/allowed_signers
git config --global gpg.ssh.allowedSignersFile ~/.config/git/allowed_signers
```

Use the path of your own key. Without a signing key, `tag` stops. A key that `allowed_signers` does not list makes `tag` stop after it signs, and it names the `git tag -d` that removes the tag. To sign with a new key, add a line `<email> namespaces="git" <public key>` to `allowed_signers` and merge it into `main` before you tag.

## Cut a release

1. Prepare the version on a branch. The script refuses a dirty tree.

   ```sh
   git switch main && git pull
   git switch -c prepare-x-y-z
   scripts/release.sh prepare -- --patch
   ```

   Use `--minor`, `--major`, or `--version X.Y.Z` in place of `--patch`, and add `--dry-run` to preview. The script stamps the version into the manifests, the README, the supported line of `SECURITY.md`, and every `[Unreleased]` of `UPGRADING.md`, moves the `[Unreleased]` notes under a `## [X.Y.Z] - DATE` heading in `CHANGELOG.md`, and adds the compare link. If it fails partway, it restores every file it touched.

2. Read the changelog entries under the heading. When the profile lost or renamed a key, or a default changed, check that `config/upkeep/table.rs` has its entry with the version and the date of this release, so no user has to edit a file by hand. A test compares the table with every key and default that a release ever had. Then commit, open a pull request, and merge it.

   ```sh
   git add -A && git commit -m "chore(release): prepare X.Y.Z"
   git push -u origin prepare-x-y-z
   gh pr create --fill --base main
   ```

3. Run the strict gate on the merged commit, then build and test its release files, on macOS.

   ```sh
   git switch main && git pull
   scripts/verify.sh --strict -- --fresh
   scripts/verify.sh --strict
   OWNSERP_ALLOW_PARTIAL=1 scripts/rehearse.sh
   ```

   The second run takes about a minute, because it reuses what the first one passed. `scripts/release.sh tag` needs it: the dev kit records no pass for a run with words after `--`.

   The rehearsal builds every target the host supports into `dist/`, writes the checksums, SBOM, and MCPB bundle, and signs `sha256.sum` when the key is present. Then it checks each file against its checksum, runs the host binary in an empty home folder, and reads the version out of the npm package and the bundle. It refuses a tree without a strict gate pass from the last 24 hours. After a rehearsal that built the files, `scripts/install.sh archive` installs the host binary from `dist/` into `~/.local/bin`; at the tag of a published release `dist/` holds only a part of the files, so run plain `scripts/install.sh` there. A Mac can't build the Windows target, so `OWNSERP_ALLOW_PARTIAL=1` lets the build skip it. The workflow builds every target on its own.

4. Create the tag and push it.

   ```sh
   scripts/release.sh tag
   git push origin vX.Y.Z
   ```

   `tag` needs a clean `main` equal to `origin/main`, changelog entries for the version, a `dist/` packaged from `HEAD`, no tag for the version yet, a signing key, and the strict gate pass of step 3. A pass is good for 24 hours; after that, run both gate commands of step 3 again.

5. Open the run at https://github.com/devops-infinity/ownserp/actions/workflows/release.yml and wait until it is done. It publishes the GitHub release by itself, with no approval, so the pushed tag is the last step you can hold back.

6. Publish the other channels after the GitHub release exists, from a clean checkout of the signed tag, because `cargo publish`, `mcp-publisher publish`, and `docker buildx build` read the working tree. Switch to the tag, then run the guard line: it must print `vX.Y.Z`. Stop if it prints anything else or fails.

   ```sh
   git switch --detach vX.Y.Z
   test -z "$(git status --porcelain)" && git describe --exact-match --tags HEAD
   ```

   Then publish, and switch back to `main` when every channel is done.

   ```sh
   scripts/verify.sh
   scripts/rehearse.sh
   scripts/publish.sh npm-preview
   scripts/publish.sh npm --dry-run
   scripts/publish.sh npm --approve ID
   gh release upload vX.Y.Z dist/ownserp-npm.sha256
   cargo publish -p ownserp-core --locked
   cargo publish -p ownserp --locked
   mcp-publisher publish
   docker buildx build --platform linux/amd64 --build-arg OWNSERP_BUILD_COMMIT="$(git rev-parse --short=12 HEAD)" --build-arg SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)" -t ghcr.io/devops-infinity/ownserp:X.Y.Z -t ghcr.io/devops-infinity/ownserp:latest --push .
   git switch main
   ```

   - At the tag of a published release, `scripts/rehearse.sh` builds nothing. It takes the signed files of the release from GitHub into `dist/` and tests them. `--dry-run` prints the plan and its `ID`, which is good for one run within one hour. `scripts/publish.sh npm` sends only the archive that was rehearsed, and checks its signature and hash again first.
   - npm goes before the MCP Registry, because the registry checks `mcpName` in the published npm package.
   - `ownserp-core` goes before `ownserp` on crates.io, because the binary crate depends on it.
   - For Homebrew, copy `dist/ownserp.rb` to `Formula/ownserp.rb` in `devops-infinity/homebrew-tap`. Drop its `version` line, give `test` a real assertion, run `brew audit --strict devops-infinity/tap/ownserp`, then push the tap.

## What the workflow does

- `verify-tag` fails the run unless the tag is `vX.Y.Z`, annotated, and on a commit in `main`.
- `build` builds each target in its own job with `cargo auditable`: Linux and Windows on a machine of the same architecture, and both macOS targets on an Intel Mac, which cross-builds the Apple Silicon binary. No step runs a macOS binary, so run the installed one on a Mac after the release. The Apple Silicon job checks the signature of its binary with `codesign`, because such a Mac refuses a binary without a good one. The x86_64 Linux job also writes the CycloneDX SBOM.
- `release` starts by itself once every build passed. It builds the installers and the MCPB bundle, lists every file in `sha256.sum`, and signs it with `MINISIGN_KEY`. It fails when the key or the changelog section for the version is missing.
- The release notes are the `## [X.Y.Z]` section of `CHANGELOG.md`. The job uploads into a draft and publishes it only once every file is attached. It never replaces a published release, so fix a bad one with a higher version.

## Withdraw a release

A published version is never replaced or deleted, because lockfiles and checksums name it. Publish a fixed higher version first. Then withdraw the bad one only when it leaks a secret, loses data, spends credits it should not, has an open security problem, or does not build:

```sh
cargo yank --version X.Y.Z ownserp
cargo yank --version X.Y.Z ownserp-core
npm deprecate @devops-infinity/ownserp@X.Y.Z "Use the next version: <reason>"
```

Say so in one line at the top of the GitHub release and under the version in `CHANGELOG.md`. A yank stops new installs only: it hides no content, so revoke a leaked secret first. Every other fault is fixed by the next version alone. A tag that was pushed and never published stays as it is, and the next version takes a new number.

## Verify a release

1. Check the tag signature: `git fetch --tags && git -c gpg.ssh.allowedSignersFile=allowed_signers tag -v vX.Y.Z`.
2. Download `sha256.sum` and `sha256.sum.minisig` from the release, then verify them against the repository key: `minisign -Vm sha256.sum -p minisign.pub`.
3. Check one archive against the list: `grep "ownserp-x86_64-unknown-linux-gnu.tar.gz" sha256.sum | sha256sum --check`.
4. Install through one channel, then run `ownserp --version` and `ownserp doctor`.
