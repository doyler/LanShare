# CI workflows

What each workflow runs and when, and the rules for changing one. Read this before adding or
changing a workflow.

LanShare is a public repo, so GitHub-hosted runners are free. The workflows were trimmed while it
was private (macOS only weekly, a small run after a merge) and those triggers are unchanged. The
reasons that still hold are run time and runner capacity. The old cost model is in git history: the
minute multipliers and the monthly credit (6c01f02), and the self-hosted Linux runner used when the
credit ran out (0982765). It applies again only if the repo goes private.

## What runs when

| Trigger | `CI` | `E2E` |
|---|---|---|
| Pull request | rustfmt, test (Linux, Windows), MSRV | the browser suite in Chromium, if `assets/`, `src/`, `e2e/` or the Cargo files changed |
| Merge to `main` | test (Linux), coverage | nothing |
| Weekly (Mon 04:00 UTC) | every job, including macOS | the browser suite in Chromium, and in Firefox and WebKit (one Linux job) |
| On demand | every job; macOS only with `-f macos=true` | the browser suite in Chromium, Firefox and WebKit |

`Slow tests` (ZIP64) runs weekly and on demand only. A change that touches only docs (the paths in
`paths-ignore` in `ci.yml`) starts no `CI` run.

`Release` runs on a `v*` tag push and on demand. It builds Linux (x86_64, and aarch64 on an ARM
runner), Windows and a macOS universal archive (two builds), so a release takes longer than any CI
run. A manual run is a dry run: it builds every leg and publishes nothing (see the last rule below).

The aarch64 Linux leg (#133) builds natively on `ubuntu-24.04-arm`, which is free on a public repo,
rather than cross-compiling with `cargo zigbuild`. That keeps zig out of CI and lets the smoke test
run the real binary. If the repo goes private, check the ARM runner's rate before keeping the leg.

If the weekly macOS leg fails with "The job was not acquired by Runner of type hosted", GitHub
had no macOS runner for it (this happened on 2026-12-07). No step ran. Re-run it with
`gh workflow run ci.yml --ref main -f macos=true` and check that it passes before a release.

## Rules for changing a workflow

- Add a Windows or macOS job only when something needs that OS, and say what in a comment. They are
  slower than Linux and macOS runners are scarce.
- Don't run macOS on a PR or a merge: a PR would wait on the scarcest runner. Don't add `labeled`
  to the `pull_request` types as an opt-in: every label would start a run. Use `workflow_dispatch`.
- Don't point a job at a self-hosted runner. The repo is public, so a PR's code would run on it.
- Don't ignore `*.md` wholesale in `paths-ignore`: `tests/changelog.rs` reads `CHANGELOG.md`.
- Every `Swatinem/rust-cache` step saves only from `main` (`save-if`). A cache saved on a PR ref
  is readable only from that PR. The caches PRs restore come from merges and the weekly run, so
  check the restore after a change to a job's cache key. Total cache size is capped at 10 GB.
  `release.yml` saves nothing for the same reason: a tag ref's caches are unreadable from any
  other ref. After a change to caching, `gh cache list` should show no `v0-rust-*` entries on
  `refs/pull/*` or `refs/tags/*`. The pip cache from `setup-python` does save on a PR ref, and that
  is fine.
- Don't add a Playwright browser cache to `e2e.yml`. #98 tried one: restoring 293 MB took 4-7 s
  and saved about 4 s in total. The pip cache from `setup-python` stays.
- A `release.yml` dry run (`gh workflow run release.yml --ref <branch>`) builds every leg. The
  macOS leg is two `cargo build --release` runs. Do a dry run when the pipeline changes, not as a
  routine check.

## Checking

`gh run list --workflow ci.yml --event schedule --limit 3` shows whether the weekly run, which
covers macOS, is passing. Run `gh run list --workflow e2e.yml --event schedule --limit 3` for the
Firefox and WebKit job, which no pull request runs.
