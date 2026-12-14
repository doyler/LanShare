# Development

Requires Rust 1.88 or newer (stable). There are no C dependencies, so `cargo build --release`
works natively on Linux, macOS and Windows.

## Checks

The checks CI gates on (rustfmt, clippy, `cargo test`, and the browser suite when the UI or the
server changes) are listed in [AGENTS.md](../AGENTS.md). Two more run less often:

```sh
# slow ZIP64 tests (4 GiB boundaries, a 4.5 GB sparse file, 70k entries)
cargo test --release --test zip64 -- --ignored --test-threads=1

# coverage (once: rustup component add llvm-tools-preview && cargo install cargo-llvm-cov)
cargo llvm-cov --open                                         # HTML report in the browser
cargo llvm-cov --all-targets --lcov --output-path lcov.info   # what CI uploads
```

- The ZIP64 tests cross-check each archive with Python `zipfile` and Info-ZIP `unzip`, so
  `python3` and `unzip` must be installed (set `LANSHARE_ZIPCHECK_PYTHON` to choose the Python).
  Each case writes an archive of 4+ GB, so run them one at a time. The header of `tests/zip64.rs`
  has the details.
- Coverage measures `cargo test` only, so the ZIP64 tests, the Windows-only tests and the browser
  suite aren't counted. It reports lines, regions and functions, because branch coverage needs
  nightly Rust. CI reports it and enforces no threshold.

## CI

Every change reaches `main` through a pull request, and the PR run is the gate. What each workflow
runs on which trigger, what it costs, and the rules for changing one are in
[ci-costs.md](ci-costs.md). Releases are in [releasing.md](releasing.md).

## Browser tests

`e2e/` is a [pytest-playwright](https://playwright.dev/python/) suite that drives the real web UI
in headless Chromium. It needs Python 3.10+ and runs on Linux and macOS.

```sh
python -m venv .venv && source .venv/bin/activate
pip install -r e2e/requirements.txt
playwright install chromium        # on Linux, add --with-deps if system libraries are missing
pytest e2e
```

- Each test starts `target/release/lanshare` on a free port with an empty temp share, and stops
  it afterwards. The suite runs `cargo build --release` first, which does nothing when the binary
  is up to date. Set `LANSHARE_BIN` to test a different binary.
- Server output goes to a log file. When a test fails, that log and a screenshot land in
  `e2e/test-results/<test>/`.
- Any console error, uncaught exception or CSP violation fails the test, unless the test expects
  it, e.g. the 403 from a deliberate permission failure.
- Perf budgets (`-m perf`) can be scaled for slow machines with `LANSHARE_E2E_PERF_SCALE=2`.
- Where `playwright install` has no browser build (e.g. macOS 13 with current Playwright), point
  `LANSHARE_E2E_BROWSER_PATH` at a Chromium or Chrome executable instead.
- Only Chromium is covered so far. Firefox and WebKit are tracked in #44.

Debugging a failing test:

```sh
pytest e2e -k keyboard                       # one test (or a few) by name
pytest e2e -m "not perf"                     # skip the 10,000-file perf check
pytest e2e -k keyboard --headed --slowmo 300 # watch it in a visible browser
PWDEBUG=1 pytest e2e -k keyboard             # step through with the Playwright inspector
pytest e2e --tracing retain-on-failure       # keep a trace of each failed test …
playwright show-trace e2e/test-results/<test>/trace.zip   # … and replay it
```

CI runs with `--tracing retain-on-failure`. A failed run uploads the traces, the failure
screenshots and the server logs as the `e2e-test-results` artifact.

## Cross-compiling

```sh
# Windows (from macOS/Linux, using the GNU toolchain + mingw-w64)
rustup target add x86_64-pc-windows-gnu
brew install mingw-w64            # or: apt install gcc-mingw-w64-x86-64
cargo build --release --target x86_64-pc-windows-gnu

# Linux (static musl binary; easiest with cargo-zigbuild)
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
cargo install cargo-zigbuild      # needs `zig` installed
cargo zigbuild --release --target x86_64-unknown-linux-musl
cargo zigbuild --release --target aarch64-unknown-linux-musl   # Raspberry Pi 64-bit etc.

# macOS (on a Mac): Intel + Apple Silicon universal binary
rustup target add x86_64-apple-darwin aarch64-apple-darwin
cargo build --release --target x86_64-apple-darwin
cargo build --release --target aarch64-apple-darwin
lipo -create -output lanshare \
  target/x86_64-apple-darwin/release/lanshare \
  target/aarch64-apple-darwin/release/lanshare
codesign --force -s - lanshare    # lipo can invalidate the arm64 ad-hoc signature
```
