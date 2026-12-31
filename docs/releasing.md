# Releasing TARS

Releases are built and published by [.github/workflows/release.yml](../.github/workflows/release.yml) when a SemVer tag matching `v*` is pushed.

## Versioning and channels

- Tags must follow strict SemVer 2.0.0 without build metadata (`vMAJOR.MINOR.PATCH` or `vMAJOR.MINOR.PATCH-<prerelease>`, e.g. `v0.4.0` or `v0.4.0-rc.1`).
- `Cargo.toml` (`[workspace.package].version`), `Cargo.lock` (`tars-cli`), and the git tag must match exactly.
- **Stable releases** (`vX.Y.Z`) require a non-empty `## [X.Y.Z]` section in [CHANGELOG.md](../CHANGELOG.md) and update GitHub's `latest` endpoint (used by `install.sh`, `install.ps1`, and `tars update`).
- **Pre-releases** (`vX.Y.Z-<prerelease>`) accept a non-empty `## [X.Y.Z-<prerelease>]` section or fall back to a non-empty `## [Unreleased]` section in [CHANGELOG.md](../CHANGELOG.md). They are published with `--prerelease --latest=false` and include explicit opt-in install commands at the top of the release notes.
- The `verify` job validates SemVer format, `Cargo.toml` / `Cargo.lock` parity, and non-empty release notes before starting the five platform builds (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`).

## Pre-release workflow

The website resolves its displayed version from the highest stable `vX.Y.Z` git tag (ignoring pre-release tags) and redeploys automatically after a stable `Release` workflow succeeds (see [website/astro.config.mjs](../website/astro.config.mjs) and [.github/workflows/website.yml](../.github/workflows/website.yml)). Pre-releases can therefore be cut directly from `main` (or from a short-lived release branch if you want `Cargo.toml` on `main` to stay on a stable version string):

1. Confirm `main` CI is green. (Optionally create a branch such as `git switch -c release/v0.4.0-rc.1`.)
2. Bump `[workspace.package].version` in `Cargo.toml` to `0.4.0-rc.1`, refresh `Cargo.lock` (`cargo check --workspace --locked` after `cargo update -p tars-cli` or updating the lockfile with `cargo metadata --format-version 1 >/dev/null`), and ensure [CHANGELOG.md](../CHANGELOG.md) has non-empty release notes under `## [0.4.0-rc.1]` or `## [Unreleased]`.
3. Commit, push, optionally run a dry-run with `validate_notes=true`, then tag and push:

   ```sh
   git commit -am "chore(release): prepare v0.4.0-rc.1"
   git push
   # Optional dry-run (does not publish a GitHub Release):
   gh workflow run release.yml --ref main -f validate_notes=true
   # Publish the GitHub pre-release:
   git tag -a v0.4.0-rc.1 -m "TARS v0.4.0-rc.1"
   git push origin v0.4.0-rc.1
   ```

4. Verify the published pre-release explicitly (does not affect `latest`):

   ```sh
   curl -fsSL https://tars.inceptae.com/install.sh | sh -s -- --version v0.4.0-rc.1
   ```

   ```powershell
   $env:TARS_VERSION='v0.4.0-rc.1'; irm https://tars.inceptae.com/install.ps1 | iex
   ```

   On Windows, verify installation, `Path` update, `tars --version`, `tars tools status`, `tars tools install rg`, and (on Windows 11 24H2 / Server 2025 build 26100+) MXC `ProcessContainer` sandboxing and PowerShell `run_command`. Note that `x86_64-pc-windows-msvc` binaries are not yet Authenticode signed.

## Stable release workflow

1. On `main` (via PR or direct commit), bump `[workspace.package].version` in `Cargo.toml` to `X.Y.Z`, update `Cargo.lock`, and promote notes into a dated `## [X.Y.Z] - YYYY-MM-DD` section in [CHANGELOG.md](../CHANGELOG.md).
2. Wait for `main` CI to finish green.
3. Tag and push:

   ```sh
   git tag -a vX.Y.Z -m "TARS vX.Y.Z"
   git push origin vX.Y.Z
   ```

4. Confirm [.github/workflows/release.yml](../.github/workflows/release.yml) publishes all five archives, `SHA256SUMS.txt`, and build provenance attestations, and delete any superseded `release/vX.Y.Z-rc.*` branch.

## Dry-run without publishing

Trigger `workflow_dispatch` on any branch to build all five targets and upload `release-bundle-dry-run` without creating a tag or GitHub Release:

```sh
gh workflow run release.yml --ref main
gh workflow run release.yml --ref release/v0.4.0-rc.1 -f validate_notes=true
```
