# Releasing Fusor

## Before the first release

Confirm the crate names and the npm scope. Set the scope in `npm/stage.js`.
Create the tap repository with a default branch. Set `TAP` in the tap job
of `.github/workflows/release.yml`. Keep the README install command in sync.

Add these repository secrets in GitHub Actions. Each enables one job.
If a secret is absent, the workflow skips that job.

| Secret | Access |
| --- | --- |
| `CARGO_REGISTRY_TOKEN` | Publish all the crates below, including new names on the first release |
| `NPM_TOKEN` | Publish the public launcher and the four scoped packages |
| `TAP_GITHUB_TOKEN` | Write contents and open pull requests in the tap repository only |

The workflow uses the built-in GitHub token to create the release. The npm
job needs a public source repository and uses GitHub OIDC for provenance.

## Prepare and check a version

1. Choose a version such as `0.1.0`. In the root `Cargo.toml`, update
   `workspace.package.version` and every local dependency version to match.
2. Run `cargo build --workspace --tests` to refresh `Cargo.lock`. Run
   `node npm/stage.js 0.1.0` to refresh the five manifests. Review the diff
   and land the changes through a pull request.
3. In **Actions → Release → Run workflow**, select the release branch and
   leave **dry-run** checked. A branch can only run a dry run. A tag must
   match the workspace version even in a dry run.
4. Check the run artifacts. Download the four archives and `SHA256SUMS`
   into one directory. Run `shasum -a 256 -c SHA256SUMS`. Inspect the npm
   packages and the rendered formula. A dry run stops here.

The workflow tests on native macOS and Linux runners for arm64 and x64.
It builds with `--release --locked`. Each `fusor-<version>-<target>.tar.gz`
contains `fusor`, `LICENSE` and `NOTICE`. Linux binaries require glibc.

The `crate-source` job builds the crates from a temporary copy. It supplies
the missing `fusor-policy` description and makes test dependencies on the
crate itself local only. Otherwise Cargo looks for that version on the
registry before it exists. Use this job's source archive for manual retries.

## Release

From the tested commit, replace the example version and push the tag.
Pushing a matching tag starts a live release.

```sh
git tag -a v0.1.0 -m "Fusor 0.1.0"
git push origin v0.1.0
```

The workflow creates a GitHub release with the four archives and checksums.
The three enabled jobs can then run independently.

- Cargo publishes dependencies first. One valid order is
  `fusor-protocol`, `fusor-config`, `fusor-secrets`, `fusor-git`,
  `fusor-policy`, `fusor-provider`, `fusor-store`, `fusor-tools`,
  `fusor-agent`, `fusor-supervisor`, `fusor-tui`, `fusor-code`.
  `fusor-eval` and `fusor-sandbox` stay private.
- npm publishes the four binaries with provenance, then the launcher.
- The tap job opens a pull request. Review the URLs and checksums, run
  `brew test fusor-code` with the proposed formula installed, then merge it.

If a job fails, check which versions reached the registry before retrying.
For a partial Cargo upload, unpack the source archive and run
`cargo publish --locked -p NAME` for each missing crate in the order above.

## Withdraw a release

- Run `cargo yank --version 0.1.0 fusor-code`. Yank any affected library
  versions in reverse order. Existing lockfiles can still use them.
  Use `cargo yank --undo --version 0.1.0 fusor-code` to reverse a mistake.
- Run `npm deprecate fusor-code@0.1.0 "Use the fixed release"` and repeat
  for the four names in `npm/package.json` under `optionalDependencies`.
  Point each affected `latest` tag at a working version with
  `npm dist-tag add NAME@VERSION latest`.
- Close the tap pull request or revert it through a new pull request.
  Mark the GitHub release as withdrawn and explain the issue. Ship the
  fix under a new version and tag.
