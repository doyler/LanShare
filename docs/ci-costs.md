# CI cost

LanShare is a private repo, so GitHub Actions minutes are billed against the monthly compute credit
that comes with the account. When it runs out, jobs stop or bill. Read this before adding or
changing a workflow. The current credit and rates are on GitHub's billing pages; they change, so
this page doesn't quote them.

## Minutes aren't equal

Each job's minutes are rounded up and multiplied by the runner's rate:

| Runner | Multiplier |
|---|---|
| Linux | 1x |
| Windows | 2x |
| macOS | 10x |

A one-minute macOS job costs as much as ten Linux minutes. Before the savings in #91–#94, macOS was
about half of the monthly spend for about a minute of wall time per run.

## What runs when

| Trigger | `CI` | `E2E` |
|---|---|---|
| Pull request | rustfmt, test (Linux, Windows), MSRV | the browser suite in Chromium, if `assets/`, `src/`, `e2e/` or the Cargo files changed |
| Merge to `main` | test (Linux), coverage | nothing |
| Weekly (Mon 04:00 UTC) | every job, including macOS | the browser suite in Chromium, and in Firefox and WebKit (one Linux job) |
| On demand | every job; macOS only with `-f macos=true` | the browser suite in Chromium, Firefox and WebKit |

`Slow tests` (ZIP64) runs weekly and on demand only. A change that touches only docs (the paths in
`paths-ignore` in `ci.yml`) starts no `CI` run.

`Release` runs on a `v*` tag push and on demand. It builds Linux, Windows (2x) and a macOS
universal archive (10x, two builds), so a release costs more than any CI run. A manual run is a
dry run: it builds every leg and publishes nothing (see the last rule below).

If the weekly macOS leg fails with "The job was not acquired by Runner of type hosted", GitHub
had no macOS runner for it (this happened on 2026-12-07). No step ran. Re-run it with
`gh workflow run ci.yml --ref main -f macos=true` and check that it passes before a release.

## Rules for changing a workflow

- Add a Windows or macOS job only when something needs that OS, and say what in a comment.
- Don't run macOS on a PR or a merge. Don't add `labeled` to the `pull_request` types as an
  opt-in: every label would start a run. Use `workflow_dispatch`.
- Don't ignore `*.md` wholesale in `paths-ignore`: `tests/changelog.rs` reads `CHANGELOG.md`.
- Every `Swatinem/rust-cache` step saves only from `main` (`save-if`). A cache saved on a PR ref
  is readable only from that PR. The caches PRs restore come from merges and the weekly run, so
  check the restore after a change to a job's cache key. Total cache size is capped at 10 GB.
  `release.yml` saves nothing for the same reason: a tag ref's caches are unreadable from any
  other ref. After a change to caching, `gh cache list` should show no `refs/pull/*` or
  `refs/tags/*` entries.
- Don't add a Playwright browser cache to `e2e.yml`. #98 tried one: restoring 293 MB took 4-7 s
  and saved about 4 s in total. The pip cache from `setup-python` stays.
- A `release.yml` dry run (`gh workflow run release.yml --ref <branch>`) builds every leg. The
  macOS leg is two `cargo build --release` runs on a 10x runner. Do a dry run when the pipeline
  changes, not as a routine check.

## Spending limit

Keep a $0 stop limit on Actions (Settings → Billing and plans → Budgets and alerts), so that a
runaway workflow stops instead of billing once the included credit is gone.

## Measuring

- Settings → Billing and plans → Usage, filtered to Actions, shows the credit used this month. It
  resets on the first of the month.
- Actions → Usage metrics (the Workflows and Runtime OS tabs) shows minutes and job runs by
  workflow and OS. Weight the minutes with the table above to compare two periods.
- `scripts/ci-billed-minutes.py START END` does that weighting from the jobs API (it needs `gh`),
  per workflow, event and OS. Use windows of the same length. It won't match the Usage page
  exactly.
- `gh run list --workflow ci.yml --event schedule --limit 3` shows whether the weekly run, which
  covers macOS, is passing.
