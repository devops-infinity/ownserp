# Releasing OwnSERP

The maintainer cuts every release from this machine. `tools/release.sh` sets the version, builds a local package as a check, and creates the tag. It never commits, pushes, or publishes. Pushing the tag starts `.github/workflows/release.yml`, which builds every target and publishes the GitHub release.

## Prerequisites

- The tools `tools/verify.sh` needs, as `CONTRIBUTING.md` lists them. The release runs the gate in strict mode, so `bats`, `ruff`, `cargo-llvm-cov`, `cargo-semver-checks`, and the Rust 1.94 toolchain are required too.
- cargo-dist, which builds the archives and installers: `cargo install --locked cargo-dist --version 0.34.0`.
- cargo-auditable: `cargo install --locked cargo-auditable`.
- The cross targets: `rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-gnu aarch64-unknown-linux-musl x86_64-unknown-linux-musl x86_64-pc-windows-msvc`.
- The cross linkers: `cargo install --locked cargo-zigbuild`, plus `zig` and `zip`.
- minisign, with the secret key at `~/.minisign/minisign.key`. It must match `minisign.pub` at the repository root.
- A git signing key, as [Signing key](#signing-key) shows.
- `gh auth login` with push access to `devops-infinity/ownserp`.
- For publishing: `CARGO_REGISTRY_TOKEN`, an npm token stored with `tools/npm-auth-setup.sh`, and `MCP_GITHUB_TOKEN` with the `read:org` scope. Run `tools/registry-auth.sh` once per shell to check them and refresh each login.
- A GitHub environment named `release`, set up once under Settings, then Environments. Give it a required reviewer, a tag rule of `v*` with no branch rule, and the `MINISIGN_KEY` secret, which holds the content of `~/.minisign/minisign.key`. Keep no `MINISIGN_KEY` repository secret.

## Signing key

`tools/release.sh --tag` signs the tag with `git tag -s` and checks it against `allowed_signers` at the repository root. The release workflow runs the same check and refuses a tag that no key in that file signed. Set the key once on the machine that creates tags. For an SSH key:

```sh
git config --global user.signingkey ~/.ssh/id_ed25519
git config --global gpg.format ssh
mkdir -p ~/.config/git
printf '%s %s\n' "$(git config user.email)" "$(cut -d' ' -f1,2 ~/.ssh/id_ed25519.pub)" >>~/.config/git/allowed_signers
git config --global gpg.ssh.allowedSignersFile ~/.config/git/allowed_signers
```

Use the path of your own key. Without a signing key, `--tag` stops. A key that `allowed_signers` does not list makes `--tag` stop after it signs, and it names the `git tag -d` that removes the tag. To sign with a new key, add a line `<email> namespaces="git" <public key>` to `allowed_signers` and merge it into `main` before you tag.

## Cut a release

1. Prepare the version on a branch. The script refuses a dirty tree.

   ```sh
   git switch main && git pull
   git switch -c prepare-x-y-z
   tools/release.sh --prepare --patch
   ```

   Use `--minor`, `--major`, or `--version X.Y.Z` in place of `--patch`, and add `--dry-run` to preview. The script stamps the version into the manifests, moves the `[Unreleased]` notes under a `## [X.Y.Z] - DATE` heading in `CHANGELOG.md`, and adds the compare link. If it fails partway, it restores every file it touched.

2. Read the changelog entries under the heading. Then commit, open a pull request, and merge it.

   ```sh
   git add -A && git commit -m "chore(release): prepare X.Y.Z"
   git push -u origin prepare-x-y-z
   gh pr create --fill --base main
   ```

3. Package the merged commit on macOS.

   ```sh
   git switch main && git pull
   OWNSERP_ALLOW_PARTIAL=1 tools/release.sh --package
   ```

   This runs the strict gate, builds every target the host supports into `dist/`, writes the checksums, SBOM, and MCPB bundle, signs `sha256.sum` when the key is present, and installs the host binary into `~/.local/bin`. A Mac can't build the Windows target, so `OWNSERP_ALLOW_PARTIAL=1` lets the package skip it. The workflow builds every target on its own.

4. Create the tag and push it.

   ```sh
   tools/release.sh --tag
   git push origin vX.Y.Z
   ```

   `--tag` needs a clean `main` equal to `origin/main`, changelog entries for the version, a `dist/` packaged from `HEAD`, no tag for the version yet, and a signing key. It reuses the strict gate pass from `--package`, or runs the gate once.

5. Open the run at https://github.com/devops-infinity/ownserp/actions/workflows/release.yml and approve the `release` environment once the builds finish.

6. Publish the other channels after the GitHub release exists, from a clean checkout of the signed tag, because `cargo publish`, `mcp-publisher publish`, and `docker buildx build` read the working tree. Switch to the tag, then run the guard line: it must print `vX.Y.Z`. Stop if it prints anything else or fails.

   ```sh
   git switch --detach vX.Y.Z
   test -z "$(git status --porcelain)" && git describe --exact-match --tags HEAD
   ```

   Then publish, and switch back to `main` when every channel is done.

   ```sh
   gh release download vX.Y.Z --pattern 'ownserp-npm-package.tar.gz' --pattern 'sha256.sum' --pattern 'sha256.sum.minisig' --pattern 'ownserp.rb' --dir dist --clobber
   tools/publish-npm.sh
   gh release upload vX.Y.Z dist/ownserp-npm.sha256
   cargo publish -p ownserp-core --locked
   cargo publish -p ownserp --locked
   mcp-publisher publish
   docker buildx build --platform linux/amd64 -t ghcr.io/devops-infinity/ownserp:X.Y.Z -t ghcr.io/devops-infinity/ownserp:latest --push .
   git switch main
   ```

   - npm goes before the MCP Registry, because the registry checks `mcpName` in the published npm package. `tools/publish-npm.sh` checks the signature and hash of the downloaded archive before it publishes.
   - `ownserp-core` goes before `ownserp` on crates.io, because the binary crate depends on it.
   - For Homebrew, copy `dist/ownserp.rb` to `Formula/ownserp.rb` in `devops-infinity/homebrew-tap`. Drop its `version` line, give `test` a real assertion, run `brew audit --strict devops-infinity/tap/ownserp`, then push the tap.

## What the workflow does

- `verify-tag` fails the run unless the tag is `vX.Y.Z`, annotated, and on a commit in `main`.
- `build` builds each target on its own native runner with `cargo auditable`. The x86_64 Linux job also writes the CycloneDX SBOM.
- `release` waits for a reviewer, then builds the installers and the MCPB bundle, lists every file in `sha256.sum`, and signs it with `MINISIGN_KEY`. It fails when the key or the changelog section for the version is missing.
- The release notes are the `## [X.Y.Z]` section of `CHANGELOG.md`. The job uploads into a draft and publishes it only once every file is attached. It never replaces a published release, so fix a bad one with a higher version.

## Verify a release

1. Check the tag signature: `git fetch --tags && git -c gpg.ssh.allowedSignersFile=allowed_signers tag -v vX.Y.Z`.
2. Download `sha256.sum` and `sha256.sum.minisig` from the release, then verify them against the repository key: `minisign -Vm sha256.sum -p minisign.pub`.
3. Check one archive against the list: `grep "ownserp-x86_64-unknown-linux-gnu.tar.gz" sha256.sum | sha256sum --check`.
4. Install through one channel, then run `ownserp --version` and `ownserp doctor`.
