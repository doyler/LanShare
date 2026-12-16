# LanShare

## Checks (what CI gates on)
- `cargo fmt --all --check`
- `cargo clippy --all-targets --locked -- -D warnings`
- `cargo test --locked`
- When `assets/`, `src/` or `e2e/` change, also run the browser suite: `cargo build --release && .venv/bin/python -m pytest e2e` (setup: docs/development.md).
- Leave to CI: the ZIP64 tests (`--ignored`, 4.5 GB), the `-m perf` timing budgets, and the MSRV build. Run perf yourself only when the task is about performance.

## Docs (read when the task touches them)
- `SPEC.md`: 1.0 scope and non-goals. Check it before adding a feature. Update it in the PR that changes scope.
- `docs/ci-costs.md`: before changing anything under `.github/workflows/`.
- `docs/releasing.md`: before a version bump, tag or milestone change.
- `docs/development.md`: e2e setup and debugging, slow tests, cross-compiling.

## Constraints
- MSRV is Rust 1.88. Don't use std APIs or language features stabilised after it.
- On macOS, `cfg(target_os = "linux")` code (`renameat2` in `src/util.rs`, inotify) and `cfg(windows)` code (`tests/windows.rs`) only run in CI. Check those CI jobs, and say what you couldn't verify locally.

## Tests
- Integration tests go in `tests/api.rs` and use the helpers in `tests/common/`. Don't start a server by hand. The exception is a test of what the real binary does to its own process at startup, which an in-process server can't show: `tests/fdlimit.rs` spawns `lanshare` under a lowered open-file limit, because changing the limit inside the test runner would affect every other test.
- Races: `race_*` tests hold back each request's last body byte and release them all together (`race_raw`). Check for leftover files immediately after the response. A race can pass 50 local runs and still fail on CI, so looping proves nothing.
- To prove a timing diagnosis, inject a temporary delay (e.g. a 300 ms sleep in a `Drop` impl). Show that the old code fails and the fix passes, then remove the delay.
- Invariant: when an upload isn't stored (skip, ask or error), its `.lanshare-partial` file is deleted before the response is sent. The guard is only a fallback for aborted transfers.
- Open UI bugs are `xfail(strict=True)` cases in `e2e/test_regressions.py`. When you fix one, that case is the red test; the fix removes its marker.

## Issues
- Set the milestone (`vX.Y.Z`) when a new issue has a known release. Otherwise leave it empty, which means unscheduled (docs/releasing.md → Planning).

## Changelog
- Each user-visible change gets an entry under `## [Unreleased]` in CHANGELOG.md (Added / Changed / Fixed), citing `([#N])`. Add `[#N]: https://github.com/doyler/LanShare/issues/N` to the link list at the bottom, in numeric order.
- Entries may be wrapped at about 80 columns: `.github/scripts/changelog-section.sh` joins them for the GitHub Release.

## Commits and PRs
- Wrap commit message bodies at 72 columns (the git convention; GitHub shows them as written).
- Write PR descriptions, issue bodies and release notes as one line per paragraph or list item, never hard-wrapped. GitHub turns every newline in them into a line break, so wrapped text looks ragged. `gh pr create --fill` copies the wrapped commit body, so give the PR its own text with `--body-file`.
