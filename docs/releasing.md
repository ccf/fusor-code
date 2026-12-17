# Releasing Fusor

## Before the first release

The npm scope is `@fusor-code` (set in `npm/stage.js`) and the Homebrew tap
is `ccf/homebrew-fusor` (set as `TAP` in the tap job of
`.github/workflows/release.yml`). Create the tap repository with a default
branch before the first release. Keep the README install commands in sync.

The repository owner creates a GitHub Actions environment named `release`.
Under **Deployment branches and tags**, allow only tags matching `v*.*.*`
and no branches. Add the owner as a required reviewer, so every live
publish waits for approval. Add a tag ruleset for `v*` so only the owner can
create, update or delete release tags.

Store the two tokens below as **environment secrets** in `release`.
Remove any repository-level copies. Each token enables its own publishing
steps. Leave a token unset to skip those steps.

| Secret | Access |
| --- | --- |
| `CARGO_REGISTRY_TOKEN` | Publish all the crates below, including new names on the first release |
| `TAP_GITHUB_TOKEN` | Write contents and open pull requests in the tap repository only |

npm uses trusted publishing, so no npm token is stored. Each of the four
packages, `fusor-code` and `@fusor-code/{darwin-arm64,linux-x64,linux-arm64}`,
has a trusted publisher on npmjs.com: GitHub Actions, user `ccf`, repository
`fusor-code`, workflow file `release.yml`, environment `release`. Keep the
workflow file name and the environment name unchanged, or npm refuses the
publish. npm expires a trusted publisher that has not completed a publish
within 48 hours of its creation; recreate it if the first release comes later.
Set the repository **variable** `NPM_PUBLISH` to `true` to enable
the npm job; leave it unset to skip npm. The job needs npm 11.5.1 or later
and pins Node.js 24.24.0, which ships npm 11.21.3.

The placeholder versions `0.0.0` and `0.0.0-stage` already exist for all
four packages, and `npm/stage.js` refuses to stage either version.

Releases after 0.1.0 have no Intel macOS build. The release has three
archives: `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu` and
`aarch64-unknown-linux-gnu`. Version 0.1.0 also published
`x86_64-apple-darwin` and `@fusor-code/darwin-x64`. Both stay published;
nothing publishes to `@fusor-code/darwin-x64` again.

npm adds provenance only when the source repository is public. A live run
from a private repository with `NPM_PUBLISH` set still publishes, without
provenance, and the release job warns about it before anything is published.
The release job uses the built-in GitHub token to upload the archives.

Allow about 70 minutes for the first crates.io upload. After five new crates,
the limit is one new crate every ten minutes. Alternatively, ask
help@crates.io to raise the new-crate limit before the first release.

## Prepare and check a version

1. Choose a version such as `0.1.0`. In the root `Cargo.toml`, update
   `workspace.package.version` and every local dependency version to match.
2. Run `cargo build --workspace --tests` to refresh `Cargo.lock`. Run
   `node npm/stage.js 0.1.0` to refresh the four manifests. In
   `docs/assets/fusor-startup.svg`, the README's startup picture, change the
   version in the one line that holds `Fusor Code` (its `textLength` is 8.4
   for each character of the version, the `v` included). Review the diff
   and land the changes through a pull request.
3. In **Actions → Release → Run workflow**, select the release branch and
   leave **dry-run** checked. A branch can only run a dry run. A tag must
   match the workspace version even in a dry run.
4. Check the run artifacts. Download the three archives and `SHA256SUMS`
   into one directory. Run `shasum -a 256 -c SHA256SUMS`. Inspect the npm
   packages and the rendered formula. A dry run stops here.

The workflow tests on native runners: macOS on arm64, and Linux on arm64
and x64.
It builds with `--release --locked`. Each `fusor-<version>-<target>.tar.gz`
contains `fusor`, `LICENSE` and `NOTICE`. The Linux builds run on Ubuntu
22.04 and check that the binary requires at most glibc 2.35.
The `crate-source` job packages and verifies all twelve public crates directly
from the checkout, including Cargo's revision metadata, `LICENSE` and `NOTICE`.

## Release

From the tested commit, replace the example version and push the tag.
Pushing a matching tag starts a live release.

```sh
git tag -a v0.1.0 -m "Fusor 0.1.0"
git push origin v0.1.0
```

The workflow creates a GitHub release with the three archives and checksums.
The three enabled jobs can then run independently.

- `packaging/publish-crates.py` publishes one crate at a time from the tag
  checkout, retrying HTTP 429 for up to eleven minutes per crate. The order is
  `fusor-protocol`, `fusor-config`, `fusor-secrets`, `fusor-git`,
  `fusor-policy`, `fusor-provider`, `fusor-store`, `fusor-tools`,
  `fusor-agent`, `fusor-supervisor`, `fusor-tui`, `fusor-code`.
  `fusor-eval` and `fusor-sandbox` stay private.
- npm publishes the three binaries, then the launcher, with provenance
  when the repository is public.
- The tap job opens a pull request. Review the URLs and checksums, run
  `brew test fusor-code` with the proposed formula installed, then merge it.

After a partial failure, fix the cause and select **Re-run failed jobs**.
The Cargo and npm steps skip versions already published. The tap job reuses
the branch and pull request for the tag. Re-running the release job replaces
the assets on the existing GitHub release.

## Withdraw a release

- Run `cargo yank --version 0.1.0 fusor-code`. Yank any affected library
  versions in reverse order. Existing lockfiles can still use them.
  Use `cargo yank --undo --version 0.1.0 fusor-code` to reverse a mistake.
- Run `npm deprecate fusor-code@0.1.0 "Use the fixed release"` and repeat
  for each name in that release's `npm/package.json` under
  `optionalDependencies`. For 0.1.0 that includes `@fusor-code/darwin-x64`.
  Point each affected `latest` tag at a working version with
  `npm dist-tag add NAME@VERSION latest`.
- Close the tap pull request or revert it through a new pull request.
  Mark the GitHub release as withdrawn and explain the issue. Ship the
  fix under a new version and tag.
