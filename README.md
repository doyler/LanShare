# LanShare

[![CI](https://github.com/doyler/LanShare/actions/workflows/ci.yml/badge.svg)](https://github.com/doyler/LanShare/actions/workflows/ci.yml)

A fast, simple file server for your home network. Run one binary on one computer, then open it in a browser on any other computer or phone on the same LAN. You can browse folders and upload or download files and whole folders, with clear progress, at full network speed.

- **One self-contained executable.** The web UI is embedded and there are no CDN assets, so it works fully offline.
- **Streaming everywhere.**
  - Uploads go straight to disk without being spooled to a temp file.
  - Downloads support HTTP Range, so resume and media seeking work.
  - Folders and multi-selections download as a ZIP that is generated on the fly with ZIP64 support.
- **Drag and drop files or whole folders** anywhere on the page. The folder structure is preserved, including empty folders where the browser exposes them. `node_modules`, `.venv`, `__pycache__` and `.git` inside a dropped or picked folder are skipped (add names with `--ignore`, or turn the list off with `--no-default-ignore`), with an *Upload anyway* button; the API and `curl` are not affected.
- **Transfer queue.** It shows per-file and overall progress, a smoothed speed and an ETA. Each item can be cancelled or retried, and conflicts can be resolved with Overwrite / Skip / Keep both.
- **Live refresh.** Changes made from another machine, or directly on disk, show up within about a second.
- Light and dark themes, works on phones, and has keyboard shortcuts.

> **LAN only.** LanShare has no authentication and no TLS by design. Anyone who can reach the port can read and change the shared folder. Never expose it to the internet. Use `--read-only` if other people on the network shouldn't be able to change anything.

## Download

Prebuilt binaries are attached to each [GitHub Release](https://github.com/doyler/LanShare/releases). They are built by CI when a `v*` tag is pushed:

- `lanshare-<version>-x86_64-linux.tar.gz`: a static (musl) binary that runs on any x86_64 Linux distribution.
- `lanshare-<version>-x86_64-windows.zip`: `lanshare.exe`, which needs no Visual C++ runtime.
- `lanshare-<version>-universal-macos.tar.gz`: one binary for Intel and Apple Silicon Macs.

Each archive has a `.sha256` file next to it.

```sh
tar xzf lanshare-v0.3.2-x86_64-linux.tar.gz
./lanshare-v0.3.2-x86_64-linux/lanshare --dir ~/Shared
```

**macOS:** the binary is not signed by an Apple developer, so Gatekeeper blocks it when the archive was downloaded in a browser. Remove the quarantine flag once, then run it as above:

```sh
tar xzf lanshare-v0.3.2-universal-macos.tar.gz
xattr -dr com.apple.quarantine lanshare-v0.3.2-universal-macos
./lanshare-v0.3.2-universal-macos/lanshare --dir ~/Shared
```

Downloading with `curl` doesn't set the flag, so the `xattr` step does nothing there.

To cut a release, follow [docs/releasing.md](docs/releasing.md). In short: set `version` in `Cargo.toml` and add a `## [X.Y.Z]` section to `CHANGELOG.md` (it becomes the Release notes, and the release fails without it), merge to `main`, then `git tag -a vX.Y.Z -m "LanShare vX.Y.Z" && git push origin vX.Y.Z`. The release workflow refuses a tag that doesn't match `Cargo.toml` or has no changelog section.

## Build

Requires Rust 1.88 or newer (stable).

```sh
cargo build --release
# binary: target/release/lanshare   (lanshare.exe on Windows)
```

## Run

```sh
./target/release/lanshare --dir ~/Shared
```

On startup it prints a URL for every LAN IPv4 interface, plus a QR code for your phone:

```
  LanShare v0.3.2 — sharing /Users/me/Shared

  Open on any device on your network:
    http://192.168.1.23:8080/
    http://localhost:8080/  (this computer)
```

Your OS firewall may ask whether to allow incoming connections the first time.

### CLI flags

| Flag | Default | Description |
|---|---|---|
| `--dir <PATH>` | `./shared` | Folder to share. Created if missing. |
| `--port <PORT>` | `8080` | TCP port. |
| `--bind <ADDR>` | `0.0.0.0` | Address to listen on (e.g. `127.0.0.1` for this machine only). |
| `--read-only` | off | Disable upload, new folder, new file, editing, rename and delete. The UI hides those controls. |
| `--max-upload <SIZE>` | unlimited | Per-file upload limit, e.g. `500M`, `10G`, `1.5T` (binary units). |
| `--allow-host <NAME>` | – | Extra `Host` name to accept (repeatable), e.g. `nas.lan`. See [Security](#security). |
| `--ignore <NAME>` | – | Also skip folders with this exact name (repeatable), e.g. `dist`, when a folder is dropped or picked in the web UI. A single name, not a path or glob. |
| `--no-default-ignore` | off | Don't skip `node_modules`, `.venv`, `__pycache__` and `.git`; only names given with `--ignore` apply. |
| `--no-qr` | off | Don't print the QR code. |
| `-v`, `--verbose` | off | Log every upload, not just warnings. This adds LanShare's own `DEBUG` lines only; other crates (`notify`, `hyper`, …) always log at `WARN` and above. |

LanShare exits with a clear message if the port is in use or the folder isn't writable.

## Using it

- **Upload:** use *Upload files*, *Upload folder*, or drag files or folders anywhere onto the page. Dropping onto a folder row uploads into that folder. A folder upload skips `node_modules`, `.venv`, `__pycache__` and `.git` (plus any `--ignore` names) below the folder you chose; the summary lists them and *Upload anyway* sends them.
- **Download:** click a file (or its ⤓ button). Select several items, or a folder, and press *Download* to get a streamed `.zip`. Images, video, audio, PDF and text open in a new tab instead.
- **Manage:** use *New folder*, the row actions (✎ rename, 🗑 delete), or checkboxes for bulk actions. On touch devices the row actions are in the ⋯ menu.
- **Edit text files:** text and code files (`txt`, `md`, `json`, `yaml`, `py`, …) have an *Edit* action that opens them in the page. *New file* creates one in the current folder; a name without an extension gets `.txt`, so it can be edited again later. Only UTF-8 files up to 2 MiB open in the editor. Line endings (LF or CRLF), a byte-order mark and a missing final newline are kept, and saving without changes writes the same bytes. If the file changed on disk since you opened it, *Save* asks before overwriting it (or lets you reload it or download your copy). A new file never replaces an existing one. Opening a file (click, `Enter`) still shows it in a new tab.
- **Keyboard:**

  | Key | Action |
  |---|---|
  | `↑` / `↓` | Move the cursor |
  | `Enter` | Open |
  | `Backspace` | Go up a folder |
  | `Delete` (`⌘⌫` on a Mac) | Delete the selection |
  | `Ctrl/⌘+A` | Select all |
  | `Space` | Toggle selection |
  | `F2` | Rename |
  | `E` | Edit a text file |
  | `Ctrl/⌘+S` | Save (in the editor) |
  | `/` | Filter |
  | `Esc` | Clear selection |

## Cross-compiling

Release builds for other platforms:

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

Building natively on each OS (`cargo build --release`) always works too. There are no C dependencies.

## Security

LanShare's threat model is "trusted home LAN, untrusted websites in your browser":

- **Path safety.** Every endpoint validates client paths with a single resolver, `src/paths.rs`, and opens them through `src/confined.rs`.
  - Both `/` and `\` are treated as separators.
  - It rejects `..`, absolute paths, drive specs (`C:`, `C:\x`) and UNC prefixes, NUL and control characters, and empty components. On Windows it also rejects reserved device names, trailing dots and spaces, and `<>:"|?*`.
  - Symlinks are never followed, listed or served.
  - Every read (list, download, count, exists and zip) and every write (upload, new folder, rename and delete) goes through a directory handle on the share root that the server opens at startup (`src/confined.rs`). Each one opens its path one component at a time from that handle without following a symlink, so a folder swapped for a link while a request is running is refused rather than followed. A write opens the folder that holds its target and then acts on the last name through that handle (`openat`, `renameat2`, `unlinkat`), and an upload opens it again for each step instead of holding it while the file arrives. The handle is also why renaming or repointing the share folder itself while the server runs does not redirect anything. On Windows the final rename or hard link still goes through the folder's current path (the OS has no handle-relative rename), so the window there is a few instructions wide.
- **Cross-site protection.** These measures stop a random website from driving your browser against the server.
  - Every mutating request (PUT/POST/DELETE) must carry `X-LanShare: 1`. Browsers can't add that header cross-origin without a CORS preflight, and LanShare never answers preflights or sends CORS headers.
  - A mutating request's `Origin`, when present, must match `Host`.
- **DNS rebinding.** The `Host` header must be an IP literal, `localhost`, this machine's hostname or `hostname.local`, or a name given with `--allow-host`. If you reach the server through some other DNS name, add it with `--allow-host`.
- **No XSS.**
  - The UI builds all DOM with `textContent`/`createElement`.
  - A strict Content-Security-Policy allows no inline script or style.
  - Previews of active content (HTML, SVG, JS, …) are served as `text/plain`, and downloads carry `CSP: sandbox`, so an uploaded HTML file can't run script in LanShare's origin.
- **Availability is not defended.** `--read-only` limits what a peer can change, not whether the service stays up. Any host that can reach the port can hold connections open (idle TCP connections, `/api/events` streams, a zip download it stops reading) until the server runs out of file descriptors and stops accepting anyone. LanShare raises its open-file limit at startup on Linux and macOS to make this harder to do by accident, but it sets no connection caps or timeouts, because those would cut off legitimate clients (several browsers behind one address, a paused download). Restart it if that happens, and don't share it on a network with hosts you don't trust.
- **Errors** are JSON `{ "error": "…" }` with proper status codes and never include absolute server paths.

## How it works (performance notes)

- **Uploads** are `PUT /api/upload?path=…` with the raw file as the body.
  - The body is streamed through a 1 MiB buffer into a hidden `.<name>.<id>.lanshare-partial` file in the destination folder, which is then renamed into place.
  - If the client cancels or disconnects, or anything fails, the partial file is deleted. Stale partial files left by a crash are swept on startup.
  - The body-size limit is disabled on this route. `--max-upload` is enforced before reading, using `Content-Length`, and again while streaming. A too-small disk is rejected early with 507.
- **The browser uploads 3 files concurrently** (`UPLOAD_CONCURRENCY` in `assets/app.js`).
  - Before sending any data it checks which targets already exist (`POST /api/exists`), so conflicts are resolved up front.
  - The transfer panel keeps only a bounded window of rows in the DOM, so a 10,000-file upload doesn't slow the page.
- **The file list is virtualized.** Folders longer than 200 entries render only the rows in view (plus a few spare ones) with spacer rows standing in for the rest, so a 10,000-entry folder opens, sorts and filters in well under a second.
- **Downloads** use the browser's native download manager, so progress, pause and resume come from the browser and memory stays flat. They go through tower-http's `ServeFile`, which handles Range and HEAD.
  - `ServeFile` ignores `If-Range`, so the download route applies it: a `Range` request is honoured only if `If-Range` is a date exactly equal to the file's `Last-Modified`. Anything else (an entity-tag, which never matches because no `ETag` is sent, or a different date) gets the whole file with `200`, so a resumed download of a changed file can't splice old and new bytes.
  - Only a single range is supported. A multi-range request (`bytes=0-1,5-6`) is ignored and gets the whole file with `200` and no `Content-Range` (HTTP lets a server ignore `Range`); a single range that misses the file still gets `416`.
- **ZIP** archives use the STORE method with data descriptors, ZIP64 (only where needed) and UTF-8 names.
  - They are produced by a background task through a small bounded channel.
  - Because sizes are known up front, the response has an exact `Content-Length`, so the browser shows a real ETA.
- **Listings** read a whole folder in one blocking task. 10,000 entries list in a few milliseconds.
- **Live refresh** works through Server-Sent Events (`/api/events?path=`), fed by a `notify` filesystem watcher and by LanShare's own write operations. A hidden tab closes its SSE connection after 5 seconds (browsers allow about six connections per host across all tabs, so idle tabs would otherwise starve uploads) and reconnects and refreshes when shown again.
  - On Linux the watcher uses inotify, which needs one watch per folder. If the limit is too low for the shared tree (`fs.inotify.max_user_watches`, or `max_user_instances`), LanShare logs a warning with the fix and falls back to polling the tree every 3 seconds, so changes made on disk still appear, within about 5 seconds instead of one.
  - To restore instant updates, raise the limit: `sudo sysctl fs.inotify.max_user_watches=524288`, and put `fs.inotify.max_user_watches=524288` in a file under `/etc/sysctl.d/` to keep it after a reboot.
  - Polling rescans the whole tree each time, so on a very large tree it costs more CPU and disk reads than inotify. That is why it is only a fallback.

Measured on loopback on an Intel Mac, with a 5 GiB random file: **upload ~650 MB/s, download ~620 MB/s, zip ~1.4 GB/s**, with server RSS under 20 MB throughout. Real transfers are limited by your network: about 110 MB/s on gigabit.

## API

All paths are relative to the share root (`""` is the root). They are passed as URL-encoded query parameters, encoded exactly once, with no leading `/`. Mutating requests require the `X-LanShare: 1` header.

| Method | Endpoint | Description |
|---|---|---|
| GET | `/api/list?path=` | `{ path, entries: [{ name, kind: "file"\|"dir", size, modified }] }` (`modified` in ms since epoch) |
| GET | `/api/download?path=[&inline=1]` | File, with Range and `If-Range` support (single range; a multi-range request gets the whole file) |
| GET | `/api/zip?path=a&path=b…` | Streamed zip, named after the folder, or `lanshare-<timestamp>.zip` for a multi-selection. The whole share (`path=`) is `lanshare.zip`, with everything under a top-level `lanshare/` folder. |
| PUT | `/api/upload?path=<dir/rel/file>&conflict=ask\|overwrite\|skip\|rename[&mtime=ms][&ifModified=ms][&ifSize=bytes]` | Streamed body. Returns `{ name, path, size, modified, skipped }`. `ask` returns 409 if the file exists. `ifModified` / `ifSize` (only with `overwrite`) make the overwrite conditional: 412 if the file's current `modified` or `size` differs, or it no longer exists. |
| POST | `/api/mkdir` `{ path, existOk? }` | Create a folder (parents are created as needed) |
| POST | `/api/rename` `{ from, to }` | Rename or move. 409 if the target exists. |
| DELETE | `/api/item?path=` | Delete a file or folder (recursively) |
| GET | `/api/info` | `{ readOnly, freeBytes, totalBytes, version, maxUpload }` |
| GET | `/api/count?path=` | `{ files, dirs, bytes }`, used by the delete confirmation |
| POST | `/api/exists` `{ paths: [...] }` | `{ exists: [bool...], kinds: ["file", "dir", null...] }`, used for conflict pre-checks (a folder clash disables Overwrite) |
| GET | `/api/events?path=` | SSE: `ready`, then `change` whenever that folder's listing changes, or `gone` when that folder or one above it was deleted or renamed |

Example with curl:

```sh
curl -T movie.mkv -H 'X-LanShare: 1' 'http://192.168.1.23:8080/api/upload?path=videos/movie.mkv&conflict=rename'
curl -OJ 'http://192.168.1.23:8080/api/zip?path=videos'
```

## Tests

```sh
cargo test                                   # unit + integration tests
cargo test --release --test zip64 -- --ignored --test-threads=1  # slow ZIP64 tests (4 GiB boundaries, 4.5 GB sparse file, 70k entries)
cargo clippy --all-targets -- -D warnings

# coverage (once: rustup component add llvm-tools-preview)
cargo install cargo-llvm-cov && cargo llvm-cov --open   # HTML report in the browser
cargo llvm-cov --all-targets --lcov --output-path lcov.info   # what CI uploads
```

CI (`.github/workflows/ci.yml`) runs a different set of jobs per trigger. Every change reaches `main` through a pull request, so the PR run is the gate. A merge only re-runs a part of it, and the full set runs weekly (Mondays 04:00 UTC). It also runs on demand (Actions → CI → Run workflow). Changes that touch only docs (`docs/`, `README.md`, `CLAUDE.md`, the licences, `e2e/`, `.github/dependabot.yml`) start no CI run. What each workflow costs, and the rules for changing one, are in [docs/ci-costs.md](docs/ci-costs.md).

- Pull requests: rustfmt, clippy + test on Linux and Windows, and the MSRV build.
- Push to `main`: test on Linux, and coverage.
- Weekly: all of the jobs, with the tests also on macOS (Apple Silicon).
- On demand: all of the jobs except macOS. Tick `macos`, or run `gh workflow run ci.yml --ref <branch> -f macos=true`, to add it. macOS minutes bill at 10x, so it never runs on a PR or a merge.

The jobs:

- `cargo clippy --all-targets -- -D warnings` and `cargo test` on Linux, Windows and (weekly or on demand) macOS. On Windows this includes the Windows-only tests (`tests/windows.rs` and the runtime path-rule test in `src/paths.rs`).
- `cargo fmt --check`.
- A build with the MSRV, Rust 1.88.
- A **coverage** job that runs `cargo llvm-cov` on Linux, after a merge and weekly but not on pull requests. It prints the per-file table in the run's summary and uploads `lcov.info` as the `lcov` artifact. It only reports and enforces no threshold. It measures `cargo test`, so the ignored ZIP64 tests, the Windows-only tests and the browser suite are not counted. Stable Rust can't measure branch coverage (that needs nightly's `--branch`), so the numbers are lines, regions and functions.

The **Slow tests** workflow runs the ZIP64 tests weekly and on demand (Actions → Slow tests → Run workflow). They read every entry in full so the `zip` crate checks its CRC, cover entry sizes of 2^32 − 1, 2^32 and 2^32 + 1 bytes and a 70,001-entry archive, and cross-check each archive with Python `zipfile` (`scripts/zipcheck.py`) and `unzip -tq`, so `python3` and Info-ZIP `unzip` must be installed (set `LANSHARE_ZIPCHECK_PYTHON` to choose the Python). Each case writes an archive of 4+ GB, so run them one at a time. Info-ZIP 6.0 misreports an entry of exactly 2^32 − 1 bytes that is followed by another entry (an `unzip` bug; Python, 7z and bsdtar read it fine), so `unzip` is skipped for that one case. The **E2E** workflow runs the browser suite (below) on Linux with Chromium for pull requests that touch `assets/`, `src/`, `e2e/` or the Cargo files, weekly, and on demand (not again after a merge). When it fails, failure screenshots and server logs are uploaded as the `e2e-test-results` artifact.

- The **unit tests** cover:
  - the path resolver, against a large table of hostile inputs (`..`, `%2e%2e`, absolute paths, `C:\`, UNC paths, NUL, reserved names, symlink escapes)
  - the confined read and write layer: a symlink at any component, a folder swapped for a link after a handle was opened, and a repointed share root
  - `Host` validation
  - Content-Disposition encoding
  - inline-preview rules
  - the zip writer
- The **integration tests** (`tests/api.rs`) start a real server on an ephemeral port and cover:
  - an upload/download round-trip with a SHA-256 check
  - Range requests, `If-Range` validators and multi-range handling
  - every conflict mode, including concurrent uploads and renames of the same name
  - partial-file cleanup after an aborted upload and after a chunked upload that goes over the limit
  - `HEAD` downloads, and a zip of a file that shrinks or grows while it is being streamed
  - a folder zip with nested and Unicode names
  - 403 without `X-LanShare`
  - rejection of a bad `Host` header
  - traversal attempts on every endpoint
  - symlinks, read-only mode, the upload limit, and SSE

### End-to-end tests (browser)

`e2e/` is a [pytest-playwright](https://playwright.dev/python/) suite that drives the real web UI in headless Chromium. It needs Python 3.10+ and runs on Linux and macOS.

```sh
python -m venv .venv && source .venv/bin/activate
pip install -r e2e/requirements.txt
playwright install chromium        # on Linux, add --with-deps if system libraries are missing
pytest e2e
```

- Each test starts `target/release/lanshare` on a free port with an empty temp share, and stops it afterwards. The suite runs `cargo build --release` first, which does nothing when the binary is up to date. Set `LANSHARE_BIN` to test a different binary.
- Server output goes to a log file. When a test fails, that log and a screenshot land in `e2e/test-results/<test>/`.
- Any console error, uncaught exception or CSP violation fails the test, unless the test expects it, e.g. the 403 from a deliberate permission failure.
- It covers uploads (odd names, conflicts, a 1,201-file folder, dropping files onto a folder, dropping a whole folder with nested and empty subfolders and more than 100 entries, skipping dependency and cache folders on drop and pick, including `--ignore` and `--no-default-ignore`), the transfer queue (speed/ETA, cancel, retry, failures), navigation and history, filter, sort, new folder, rename, delete, the text editor (new file, save, line endings and BOM, stale-save conflicts, refused binary and large files), keyboard shortcuts, zip and file downloads, previews, live refresh (including hidden tabs releasing their connection, #18), the dark theme, the phone layout and read-only mode.
- `e2e/test_regressions.py` holds cases for open UI bugs (#11, #13, #15), the regression and perf checks for the fixed 10,000-entry folder bug (#5), and the accessibility checks from #17 (focus and `aria-selected` on the cursor row, the live-region announcements, reduced motion, and an axe-core scan of the main view, a dialog and the transfer panel). They are marked `xfail(strict=True)`, so they show as *xfailed*. A fix that makes one pass turns the run red until its PR removes the marker.
- Perf budgets (`-m perf`) can be scaled for slow machines with `LANSHARE_E2E_PERF_SCALE=2`.
- Where `playwright install` has no browser build (e.g. macOS 13 with current Playwright), point `LANSHARE_E2E_BROWSER_PATH` at a Chromium or Chrome executable instead.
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

CI runs with `--tracing retain-on-failure`, so the `e2e-test-results` artifact of a failed run has the trace too.

## Design decisions

These are places where the spec left room, and the simplest option that meets the requirements was chosen:

- **The transfer panel tracks uploads.** Downloads use the browser's own download manager, which gives resume and flat memory for multi-GB files for free.
- **All symlinks are hidden and refused**, even ones that point inside the share. There is no flag to follow them.
- **Inline previews of active content are downgraded to plain text** to prevent XSS. PDFs and media are shown natively.
- **Two endpoints beyond the suggested API:** `/api/count` for the delete confirmation and `/api/exists` for conflict pre-checks. A 409 sent mid-upload can make the browser report a network error instead.
- **Uploaded files keep their original modification time** (`mtime` query parameter).
- **Zip entry times are UTC.** An extended-timestamp field carries the exact Unix time.
- **A zip of the whole share has one top-level folder, `lanshare/`.** Extracting it never scatters files into the current directory. This is also what *Select all* + *Download* at the root produces. A folder's zip already starts with that folder's name. A multi-selection keeps each item at the top level, and most unzip tools put it in its own folder anyway.
- **Uploads and renames never replace an existing item**, except an upload with `conflict=overwrite`. Two clients that upload or rename to the same name at the same instant can't clobber each other: with `rename` both files are kept, with `ask`/`skip` exactly one is stored, and `/api/rename` returns 409. The final move uses `renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on macOS, and otherwise a hard link (Windows/NTFS and other systems).
  - **Remaining race:** on filesystems that support none of these (FAT/exFAT, some network shares), and when renaming a folder on Windows, the server falls back to check-then-rename. There, two clients acting at the same instant can still overwrite one another.
- **Conditional overwrites can't lose an update made through LanShare.** With `ifModified`/`ifSize`, the server checks the file's version before reading the body and again right before the final rename, and it serializes that last check-and-rename. Of several saves made from the same version, exactly one wins and the rest get 412. A change made directly on the host can still land in the tiny gap between that check and the rename.
- **Some names are hidden.** A listing only shows what every operation can address.
  - On Linux and macOS, names containing `\` (it's a path separator everywhere) and names with control characters are left out of listings, delete counts and zips.
  - Names that aren't valid UTF-8 aren't listed at all.
  - A name like `A: note.txt` or a folder `B: dir` works on Linux and macOS, at any depth. Only an exact drive spec (`C:`, as in `C:\Windows` or `c:/x`) is rejected, on every OS. On Windows, `:` is never allowed in a name.
- **Chrome replaces `"` in saved file names** with `_` on every OS. The server sends the exact name (RFC 5987 `filename*`).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
