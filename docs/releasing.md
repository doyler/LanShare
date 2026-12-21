# Versioning and releases

## Where the version lives

- `version` in `Cargo.toml` is the source of truth. `Cargo.lock` carries it too, and CI builds
  with `--locked`, so commit the lock file change with the bump.
- `lanshare --version`, the startup banner and the web UI footer print `LanShare v<version>`,
  taken from `Cargo.toml` at build time.
- `README.md` has two version examples (the download example and the startup banner). Update them
  in the release PR.
- Each release is an annotated `vX.Y.Z` tag on its merge commit on `main`, and has a section in
  `CHANGELOG.md`. The tag message is `LanShare vX.Y.Z`. (`v0.1.0` says `LanShare 0.1.0`. It is
  published, so leave it.)
- The MSRV is `rust-version` in `Cargo.toml`, and CI's `msrv` job pins the same version
  (`dtolnay/rust-toolchain@1.88`). Raise it deliberately: change both together and add a Changed
  entry.
- Nothing is published to crates.io. A release is the GitHub Release page and its archives.

## What a version number promises

LanShare follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html). What a script or
client can depend on is:

- the command-line flags and their defaults;
- the `/api/*` endpoints, their parameters and response shapes, including the
  `{ "error": "…" }` body on every failure;
- the `LanShare v<version>` string;
- the release archive names (`lanshare-vX.Y.Z-<platform>.tar.gz` or `.zip`, plus `.sha256`). The
  platforms are `x86_64-linux`, `aarch64-linux`, `x86_64-windows` and `universal-macos`.

The web UI itself (layout, shortcuts, toasts) is not part of that list. It can change in any
release, but a change people will notice still gets a changelog entry.

Below 1.0:

- **Minor** (`0.1.2` → `0.2.0`): a new feature, a new flag or API parameter, or a deliberate
  change to behaviour that existing users rely on (for example, what a folder drop uploads by
  default). A breaking change to the list above is always a minor, and its changelog entry says
  what users have to change.
- **Patch** (`0.1.2` → `0.1.3`): fixes, including a change that replaces accidental behaviour
  with the documented one. Tests, CI and docs changes ride along without an entry of their own.
  A fix that changes a response or a default still gets a Changed entry that says so.

`v0.1.1` and `v0.1.2` each carried a small behaviour change as a patch, before this rule was
written down.

One exception, on purpose: a pipeline change that adds a release archive ships as a patch in a
release of its own (see "Changing the release pipeline"), so that a broken new leg holds back
nothing else. `v0.1.4` did this for the macOS archive (#42), and the `aarch64-linux` archive (#133)
is the same kind of change.

Tag once per theme, not once per issue. Don't hold a fix back for a feature. Don't hold a feature
back for a test-only issue.

1.0.0 is a decision that the list above stays stable, not a date. Before it:

- the core flows and acceptance examples in [SPEC.md](../SPEC.md) hold, and the `v1.0.0`
  milestone has no open issues;
- the browser suite passes beyond Chromium (#44);
- no issue labelled `bug` is open;
- the list above has had a freeze review.

From then on, a breaking change needs a major bump.

## Recording changes

A change users see gets a line under `## [Unreleased]` in `CHANGELOG.md`, in the PR that makes it.
Sort the lines under Added, Changed or Fixed, and end each with `([#N])`. Add the matching
`[#N]: https://github.com/doyler/LanShare/issues/N` line (or `/pull/N` for a PR) to the link list
at the bottom, in numeric order. Tests, CI and docs changes need no entry.

Entries may be wrapped at about 80 columns. GitHub shows every newline in a Release as a line
break, so `.github/scripts/changelog-section.sh` joins wrapped lines when it builds the notes.

## Planning

Every planned release, patches included, gets a GitHub milestone named `vX.Y.Z`. Its description
says the theme and any ordering or decision that isn't in the issues themselves.

- Put an issue in the milestone of the release it must ship in. An issue is in one milestone only, so
  an issue that gates 1.0.0 goes in `v1.0.0` until it is scheduled earlier.
- An issue with no milestone is unscheduled. Tests-only issues never gate a release and get none.
- A patch milestone lists the fixes and pipeline changes it is meant to carry, and is created when
  there is something to track, for example a pipeline change that must ship alone (`v0.1.4`). A
  patch still ships whatever has merged: a patch with nothing to track needs no milestone.
- No due dates. A milestone closes when its release is tagged.

## Before cutting a release

- If the release has a milestone, it has no open issues. Move leftovers to the next milestone, or
  clear theirs.
- `main` is green: `CI` on the latest commit, and `E2E` if `assets/`, `src/` or `e2e/` changed
  since the last release.
- macOS tests don't run on a PR or a merge. The weekly `CI` run covers
  them, on arm64 while the dev machine is x86_64: `gh run list --workflow ci.yml --event schedule
  --limit 3`. To check a branch on macOS, run `gh workflow run ci.yml --ref <branch> -f macos=true`;
  without the flag a manual run skips macOS. If the latest weekly run's macOS leg never started
  (GitHub sometimes can't supply a macOS runner: "The job was not acquired by Runner of type
  hosted"), dispatch it with `macos=true` before tagging.
- The most recent weekly `Slow tests` run (ZIP64, 4.5 GB) passed. It never runs on a PR, and
  `release.yml` runs no tests at all, so nothing else stands between a bad commit and a release.
  Check with `gh run list --workflow slow.yml --limit 3`.
- The `-m perf` timing budgets are checked only when the release is about performance.
- Every `Unreleased` entry cites an issue or PR and has its link definition.

## Cutting a release

1. Branch `chore/release-X.Y.Z` from `main`. In one commit:
   - set `version` in `Cargo.toml`;
   - rename `## [Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD` and add a fresh, empty
     `## [Unreleased]` above it;
   - update the compare links at the bottom: `[Unreleased]` compares `vX.Y.Z...HEAD`, and add
     `[X.Y.Z]` comparing the previous tag to `vX.Y.Z`;
   - update the two version examples in `README.md`;
   - run `cargo build --release` so `Cargo.lock` picks up the version.
2. Run the checks: `cargo fmt --all --check`, `cargo clippy --all-targets --locked -- -D warnings`
   and `cargo test --locked`. Then check that `target/release/lanshare --version` prints
   `LanShare vX.Y.Z`. The browser suite isn't needed, because a release commit touches only the
   version and docs.
3. Stage `Cargo.toml`, `Cargo.lock`, `CHANGELOG.md` and `README.md` by path and commit with the
   subject `Release vX.Y.Z`. Push the branch, open the PR and merge it.
4. Tag the merge commit and push the tag:

   ```bash
   git switch main && git pull --ff-only
   git tag -a vX.Y.Z -m "LanShare vX.Y.Z"
   git push origin vX.Y.Z
   ```

5. `.github/workflows/release.yml` runs on the tag push:
   - `guard` fails unless the tag matches `Cargo.toml` and `CHANGELOG.md` has a `## [X.Y.Z]`
     section, before any build starts. It extracts that section with
     `.github/scripts/changelog-section.sh` and hands it to `publish` as the `release-notes`
     artifact (not part of `dist/`, so it isn't a release asset);
   - `build` makes an `x86_64-unknown-linux-musl` `.tar.gz`, an `aarch64-unknown-linux-musl`
     `.tar.gz` (built natively on an ARM runner), an `x86_64-pc-windows-msvc` `.zip` and
     a universal macOS `.tar.gz` (`x86_64-apple-darwin` plus `aarch64-apple-darwin`, joined with
     `lipo` and signed again ad hoc), each with a `.sha256`. It checks `--version` equals
     `LanShare v<version>` first (for macOS, on both slices), and packages the binary,
     `README.md` and both licenses;
   - `publish` creates the Release titled `LanShare vX.Y.Z`, with the changelog section as its
     notes (plus the link definitions it uses, so `[#N]` renders as a link).

6. Check the Release page: the four archives and their four `.sha256` files are there (and
   nothing else), and the notes read well. To preview them before tagging, run
   `.github/scripts/changelog-section.sh X.Y.Z`; `cargo test` already checks that the current
   `Cargo.toml` version has a section.
7. Close the release's milestone, if it has one.

If the workflow fails before the Release is created, fix the problem on `main`, then move the tag
(`git tag -d vX.Y.Z`, `git push origin :refs/tags/vX.Y.Z`) and push it again. Once a Release has
been published, never move its tag; cut a patch release instead.

## Changing the release pipeline

`release.yml` runs only on a `v*` tag push, so a PR's CI never exercises it, and a mistake shows up
after you tag.

- Run `actionlint .github/workflows/release.yml` before merging.
- A new build leg needs a dry run first. `release.yml` has a `workflow_dispatch` trigger for this:
  push the branch, then run `gh workflow run release.yml --ref <branch>`. It names the archives
  after the `Cargo.toml` version, skips the tag check and skips `publish`. Check that every leg is
  green and look at the uploaded `lanshare-*` artifacts. `publish` needs every leg, so one broken
  leg fails the whole Release.
- A dry run builds every leg, including the macOS one (two builds). See [CI workflows](ci-costs.md).
- Land pipeline changes in a patch release of their own, before a feature release, so a failure
  holds back a small release and not a feature.
- Note in the PR that the real check is the next tag, and look at that run's annotations.
