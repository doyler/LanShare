# Changelog

All notable changes to LanShare are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.5.0] - 2026-12-24

### Added

- The built-in editor now highlights syntax for Markdown, JSON, YAML, TOML,
  Python, JavaScript/TypeScript, Rust and shell files, in the light and
  dark themes. It uses a small hand-written tokenizer (no library, no CDN)
  and colours a layer drawn over the text, so what is saved is unchanged.
  Other file types stay plain. The release binary grows by about 16 KB
  ([#131]).
- A new `--passphrase <TEXT>` flag (or `LANSHARE_PASSPHRASE`) asks for a
  passphrase before any change: upload, new folder, new file, edit,
  rename, delete and restoring from the trash. Browsing and downloading
  stay open. Without it, every write request is refused with a 401
  `{ "error": … }` before the body is read, and the web UI hides the write
  controls behind an *Unlock* button that asks once per browser. It is a
  guard against accidental changes, not security: there is still no TLS,
  so it crosses the network in plain text, and guesses are not limited.
  The passphrase goes in an `X-LanShare-Passphrase` header, so the
  cross-site checks are unchanged. `/api/info` reports `passphrase` and
  `unlocked`. It can't be combined with `--read-only`. ([#134])
- When an editor save finds the file changed since it was opened, the
  dialog now offers *Compare and merge* (unless the file was removed). It
  shows their changes and yours line by line and does a three-way merge:
  edits to different lines combine, and lines both sides changed are marked
  with conflict markers in the editor for you to resolve. Saving the merge is
  conditional on the version just merged, so a third writer in between still
  gets a 412, and the file's line endings, byte-order mark and missing final
  newline are kept. ([#132])
- When an upload with Overwrite, or an editor save, replaces a file, the
  previous version now goes to the trash instead of being lost. It shows in
  *Trash* with its original bytes and modification time, and *Restore* puts
  it back as `name (1)` beside the current file, never over it. The old file
  is kept by a hard link before the new one is renamed over it, so the name
  never disappears for a download or a listing. A filesystem without hard
  links (FAT/exFAT, some network shares) moves it instead, which leaves a
  short window with no file by that name. If the old version can't be kept
  (for example it is on another drive), the overwrite is refused with a 409
  and nothing is replaced. With `--trash-days 0` nothing is kept, as before.
  ([#135])

### Fixed

- Counting or zipping a folder tree cost time and memory that grew with the
  square of its depth, so a chain of tens of thousands of nested folders
  (which repeated renames can build) kept the server busy for minutes. A
  count or zip that reaches a folder more than 1024 levels below the one it
  started at is now refused with a 400 before the totals are sent or the
  archive starts. It is never cut short, so the totals and archives that do
  come back are complete. ([#190])

## [0.4.0] - 2026-12-22

### Added

- Each release now includes a static `aarch64-linux` archive for 64-bit ARM
  Linux, such as a Raspberry Pi, with its `.sha256`. ([#133])
- Deleting an item now moves it to a hidden trash in the share instead of
  removing it for good. The *Undo* in the toast puts it back with the same
  content and modification time, and other open browsers see it go and
  return. A new *Trash* view lists what was deleted, with *Restore* and
  *Delete permanently*. Items are purged after `--trash-days` days (default
  30; `0` turns the trash off and deletes permanently, and keeps what is
  already in it until it is restored or deleted). New endpoints:
  `GET /api/trash`, `POST /api/trash/restore` and `DELETE /api/trash/item`.
  `/api/info` reports `trashCount`. ([#130], [#164])

### Changed

- The delete confirmation says how long the item stays in the trash instead
  of "This cannot be undone." The `.lanshare-trash` name is now reserved at
  any depth, ignoring case. ([#130])

### Fixed

- One mkdir, upload, move or restore request with a path of a million
  one-character folders could use up all the server's memory (it grew with
  the square of the number of folders) and leave the folders made so far on
  disk. A path to create or move to is now limited to 4096 bytes: a longer
  one is refused with a 400 before anything is created, and a restore of an
  item whose old path is that long fails with that error and leaves the item
  in the trash. Browsing and downloading are not limited. ([#189])
- Renaming a file that another program holds open without delete sharing
  (Word does this with a `.docx`) now fails with an error on Windows. It
  used to answer success and leave the file under both names. ([#161])
- The trash is no longer watched, polled or swept. On Linux every trashed
  folder used to take an inotify watch for as long as `--trash-days`, so
  deleting a huge tree (`node_modules`) could exhaust
  `fs.inotify.max_user_watches` and push live refresh onto the slower
  polling fallback, which also rescanned the whole trash every 3 s. The
  startup cleanup of stale uploads skips the trash as well. ([#165])
- The summary toast after an upload batch is hidden from screen readers
  (the live region already announces it) but still had a Dismiss button, so
  keyboard users could tab onto a control that assistive technology could not
  see. That toast no longer has the button and goes away on its own after a
  few seconds. The green of the success toast and of a finished transfer's
  status was also too light for its text in the light theme (4.4:1); it is
  now darker (5.4:1). ([#169])
- Pressing Tab in the text editor no longer logs a Content Security Policy
  violation in Safari and other WebKit browsers. They set an inline style
  when asked to insert a tab, which the policy blocks, so the editor now
  inserts the tab itself there and Ctrl+Z / ⌘Z still takes it out again. The
  policy is unchanged. ([#170])
- An upload or a new folder that is refused, for instance because a name is
  too long, no longer leaves behind the empty parent folders the request had
  just created. They are removed again, and a folder that existed before, or
  that a parallel request has since put something in, is kept. ([#177])
- In the dark theme the text of the success and error toasts, of the
  *Delete* button in the confirmation dialog and of the primary buttons such
  as *Upload* was white on a light green, red or blue, which is under the
  4.5:1 contrast WCAG AA asks for (2.3:1, 3.0:1 and 3.2:1). The text on those
  is now dark. The light theme and the colours used for text are unchanged.
  ([#187])

## [0.3.3] - 2026-12-14

### Fixed

- A rejected upload no longer leaves behind the folders it created. An
  upload to `new/deep/file.bin` creates the missing `new/` and `new/deep/`
  and tells viewers about them, and when the file was then refused (not
  enough disk space, over `--max-upload`, a body cut off, or the server
  shutting down) they stayed on disk, empty. They are now removed before
  the response is sent, and viewers are told. A folder that existed before,
  or that another upload has put something in meanwhile, is kept
  ([#148]).
- An upload with a huge `mtime` (such as `i64::MAX`) now succeeds on
  Windows. The server added the time to the Unix epoch before checking it
  was not far ahead, and a Windows `SystemTime` overflowed, so it panicked
  and the client got a 500 after the whole file had been received. A time
  too large to represent is now ignored like any far-future time, and the
  file is stored with the server's time ([#147]).
- The debug log line "open-file limit raised from X to Y" now shows the
  limit the kernel actually set. On macOS, where `kern.maxfilesperproc` can
  be below the 10240 that was asked for, it showed the requested value
  ([#144]).
- Dropping or picking a folder now skips only *folders* named like an
  ignored name, as the README says. A file called `dist` (with
  `--ignore dist`), or a `.git` file such as a submodule or worktree
  pointer, was left out and listed as ignored along with the folders. It
  is now uploaded ([#143]).
- A case-only rename is allowed again when the request spells the parent
  folder with different case, such as `Docs/a.txt` to `docs/A.txt` on
  macOS or Windows. It answered 409 `'A.txt' already exists`, because the
  check for "the same folder" compared the two spellings byte for byte. It
  now treats a spelling that differs only by case as the same folder, as
  the check for moving a folder into itself already did. The web UI always
  sent the same spelling, so only API clients were affected ([#142]).
- The startup sweep of stale `.lanshare-partial` files no longer follows a
  folder that was swapped for a symlink. It re-opened each subfolder by path
  after listing its parent, so a client that renamed a folder the sweep had
  queued and put a link to an outside folder in its place made the sweep
  delete old partial files there. It now opens every folder from the share
  handle without following links, and removes files through that handle
  ([#141]).
- New file and Edit now act on the folder they were started in. If the view
  moved to another folder while the New file prompt was open (a hash change
  or the folder being removed), the exists check and the editor's save path
  used the new folder, so the file was created there. If it moved while Edit
  was loading, the cursor was set in the new folder, highlighting an
  unrelated row and taking focus back to it when the editor closed. Delete,
  Rename and New folder were already pinned to their folder ([#114]); these
  two were missed ([#140]).
- Saving a file with a precondition (`ifModified`/`ifSize`) is now atomic
  against a plain `conflict=overwrite` of the same file. Only conditional
  saves used to take the lock around the check and the rename, so an
  unconditional overwrite could land in between and be replaced with no 412.
  The `modified` in the response is now read from the uploaded file before
  it is moved into place, instead of by name afterwards, where it could be
  another writer's time next to this save's size and let the next save
  replace that writer's file ([#139]).

## [0.3.2] - 2026-12-07

### Changed

- On Linux and macOS the server raises its open-file limit at startup, to the
  hard limit or 65,536 (10,240 on macOS) if that is lower, so a host that
  opens many idle connections, event streams or stalled zip downloads has to
  open far more of them to make `accept` fail for everyone (macOS starts at
  256). The README's Security section now says plainly that `--read-only`
  limits changes, not availability, and that LanShare does not defend
  against hosts on the LAN that hold connections open ([#118]).

### Fixed

- Folder listings, downloads, counts, the upload conflict check and zips no
  longer follow a symlink that is swapped into the path while a request is
  running. Each one used to check a path and then open it again by name, so a
  client that renamed a folder at the right moment could make the server read
  an outside folder through a link that had been inside it. A slow
  `/api/zip` download made the window as long as the client liked, so it could
  be used to read any file the server's user could. The server now opens the
  share folder once at startup and opens every path below it one step at a
  time from that handle, refusing links; a zip stops at a swapped-in link
  instead of carrying the file. As a result, renaming or repointing the share
  folder itself while the server runs no longer redirects reads; restart the
  server after moving it ([#116]).
- Uploads, new folders, renames and deletes no longer follow a symlink that
  is swapped into the path while a request is running. Each one used to check
  a path and then act on it by name, so a client that renamed a folder at the
  right moment could make the server create a file in, overwrite a file in,
  move a file into or out of, or delete from a folder outside the share, for
  example `/home/alice` through a link that had been inside it. A request
  that lost the race could simply be repeated. Each write now opens the
  folder that holds its target from the share folder handle, one step at a
  time and refusing links, and then acts on the last name through that
  handle; an upload opens the folder again for each step instead of keeping
  it open while the file arrives. Uploads, renames and folder moves still
  never replace an existing item. An upload into a folder that is renamed or
  replaced while the file is arriving now fails instead of being stored
  somewhere else ([#117]).

## [0.3.1] - 2026-12-03

### Fixed

- The startup write check no longer follows a symlink planted at its probe
  name. It used to open `.lanshare-write-test-<pid>` with truncation, so
  someone who could write into the share could get a file outside it emptied.
  It now creates a randomly named probe and refuses any path that already
  exists ([#113]).
- Delete, Rename and New folder in the web UI now act on the folder you were
  in when you started them. If the view moved to another folder while the
  dialog was open (a URL change, or the folder being removed by someone else),
  they used to act on the folder now shown, so a delete could remove the wrong
  file. A touch row menu left open is now closed when the folder changes. The
  page is also served with `Cross-Origin-Opener-Policy: same-origin`, so a
  cross-origin page that opened it keeps no handle to it ([#114]).
- `/api/zip` and `/api/count` no longer let one request, or a few, tie up the
  server. Selecting the same folder many times (`?path=` repeated up to 10,000
  times) used to walk the whole share once per repeat; each distinct folder is
  now walked once. A walk now stops soon after its client disconnects, where
  before it ran to the end on a thread the rest of the server shares, and at
  most four walks run at once while the rest wait. A folder selected again
  under another spelling (for example `Photos` and `photos` on a
  case-insensitive disk) is zipped once ([#115]).

## [0.3.0] - 2026-12-03

### Added

- `PUT /api/upload` with `conflict=overwrite` accepts `ifModified=<ms>` and
  `ifSize=<bytes>` (the `modified` and `size` from `/api/list`). The overwrite
  then only happens if the file is still that version; otherwise the server
  answers 412 and keeps the file. Of several saves made from the same version,
  exactly one is stored. The upload response now also returns the stored
  file's `modified` time ([#107]).
- A built-in text editor in the web UI. Text and code files get an *Edit*
  action (row button, ⋯ menu, `E`) and a *New file* button creates one, so a
  small change no longer means download, edit and upload again. `Ctrl/⌘+S`
  saves. UTF-8 files up to 2 MiB open; line endings, a BOM and a missing final
  newline are kept. If the file changed since it was opened, saving asks before
  overwriting. Read-only servers show neither control ([#29]).

## [0.2.0] - 2026-12-02

### Added

- Dropping or picking a folder in the web UI now skips `node_modules`, `.venv`,
  `__pycache__` and `.git` below the folder you chose, so a project folder no
  longer sends thousands of regenerable files. The summary says what was
  skipped (separately from files skipped on a name conflict) and has an
  "Upload anyway" button. Dropping or picking one of those folders itself still
  uploads it whole. API and `curl` uploads are unchanged ([#49]).
- `--ignore <NAME>` (repeatable) adds folder names to that skip list, and
  `--no-default-ignore` clears the defaults so only the `--ignore` names apply.
  A name is a single folder name, not a path or glob; `--ignore a/b` is
  rejected at startup. `GET /api/info` now returns the list as `ignoreNames`,
  and the web UI uses it. The server still never filters: API and `curl`
  uploads are unchanged ([#50]).

### Changed

- A download with a multi-range `Range` header (`bytes=0-1,5-6`) now gets the
  whole file with `200` and no `Content-Range`, where it used to get `416`.
  HTTP lets a server ignore `Range`, and `416` is for ranges that miss the file.
  A single range is unchanged: `206`, or `416` if it misses the file. There is
  no `multipart/byteranges` reply ([#74]).

## [0.1.4] - 2026-12-01

### Added

- Each release now includes a macOS archive, `lanshare-vX.Y.Z-universal-macos.tar.gz`,
  with a `.sha256` file. It holds one binary for both Intel and Apple Silicon
  Macs. The binary is not signed by an Apple developer, so the README's
  Download section says how to clear the Gatekeeper quarantine flag ([#42]).

## [0.1.3] - 2026-11-30

### Fixed

- An upload that failed while its body was being received (a broken request
  body, or an error writing to disk) got its error response while the
  half-written `.lanshare-partial` file was still on disk; it was deleted a
  moment later in the background. The file is now deleted before the response
  is sent, like every other upload that isn't stored ([#73]).

## [0.1.2] - 2026-11-30

### Fixed

- A chunked upload (no `Content-Length`) that went over `--max-upload` got its
  `413` while the half-written `.lanshare-partial` file was still on disk; it
  was deleted a moment later in the background. The file is now deleted before
  the response is sent, like every other upload that isn't stored ([#25]).
- On Linux, deleting or moving a folder inside the share could print
  `unable to remove watch descriptor from inotify: … Invalid argument` at the
  default log level. It is a harmless race inside the `notify` crate, but it
  looked like a LanShare failure. Records from other crates are now limited to
  warnings and above, with or without `--verbose`; LanShare's own `INFO` lines
  and real watcher warnings are unchanged ([#28]).
- Several LanShare tabs open at once could stall page loads and uploads. Every
  tab held a live-update connection, and browsers allow only about six
  connections per host across all tabs, so with four tabs and an upload a new
  tab could wait until the upload finished. A hidden tab now closes its
  live-update connection after 5 seconds and reconnects, with a refresh, when
  it is shown again ([#18]).
- The file list was not usable with a screen reader. The keyboard cursor was
  only a colour, so arrow keys announced nothing. Arrow keys now move real
  focus to the row (Tab enters the list at one row), the list is a labelled
  multi-select grid, and selected rows are marked `aria-selected`. Batch start
  and finish ("Uploading 3 files", "3 uploaded") are announced once through a
  polite live region, without per-tick progress, and the finish toast is no
  longer read out a second time. Transitions and animations are turned off
  under `prefers-reduced-motion: reduce`, and the dialogs have accessible
  names. An axe-core check on the main view, a dialog and the transfer panel
  is part of the browser suite ([#17]).
- The upload panel's totals were wrong when files failed: a batch where every
  file failed read "0 B of 0 B · 100%", and the percentage jumped whenever a
  file failed mid-batch. Failed files now count as done for the progress bar
  but not for the byte counter, and a finished batch with failures shows file
  counts (for example "0 of 3 files · 3 failed") instead of a percentage.
  Files larger than the server's `--max-upload` limit now fail immediately with
  "Larger than the server's upload limit (X)" instead of starting an upload
  that the server rejects with 413 ([#15]).
- Moving a folder into itself using different letter case (`photos` to
  `PHOTOS/x`) on a case-insensitive filesystem, such as the macOS default,
  passed the self-move check and failed with "Server I/O error
  (InvalidInput)". The check now compares resolved paths component by
  component, so it gets the same clear "A folder cannot be moved into itself"
  error as the exact-case move ([#14]).
- Shift-clicking a checkbox did nothing after changing folders, because the
  range anchor from the previous folder was kept and isn't in the new listing.
  The anchor is now cleared when the folder changes, and a shift-click with no
  anchor in the current view selects just the clicked item ([#13]).
- Deleting or renaming a folder didn't directly tell anyone viewing it or a
  folder inside it: deleting only notified the parent, and live updates match
  exact folders, so viewers of nested folders never heard. They found out only
  if the filesystem watcher happened to fire, and then bounced up one level at
  a time with a "not available" toast at each. The server now sends a `gone`
  event to viewers of the removed folder and everything below it (ordinary
  `change` events still match one folder only), and the page goes straight to
  the nearest folder that still exists, with a single toast. Folders that
  disappear any other way get the same single-toast landing ([#12]).
- Starting an upload batch while the previous one was finishing could leave
  the new batch with no live speed or ETA and no summary toast. The session
  was started before the "already exists" pre-check, and the previous batch
  could end it during that wait. It now starts just before the new items are
  queued, so every batch is counted in a session ([#11]).
- When the filesystem watcher couldn't be set up (on Linux, usually because
  `fs.inotify.max_user_watches` was too low for the shared tree), live refresh
  silently showed only changes made through LanShare, and the log gave no hint
  why. LanShare now falls back to polling the tree every 3 seconds, so changes
  made on disk appear within about 5 seconds, and the warning in the log names
  the sysctl to raise ([#10]).
- A FIFO, socket or device file in the shared folder was listed as a file, and
  downloading or zipping it hung forever, tying up a server thread. These
  special files are now skipped by the listing, the count and zips (a zip of
  just one is empty), and `/api/download` and `/api/count` of one return 400
  at once ([#9]).
- When the server refused a request before reading its body (a JSON body over
  2 MB, or an upload that was rejected at once), it closed the connection while
  the client was still sending. That reset the connection: the client's write
  failed, and on Windows the reset also discarded the server's error response,
  so the client saw "connection aborted" instead of the error. The server now
  finishes the response and keeps discarding what the client still sends, for
  up to 5 seconds or 128 MiB, before closing ([#53]).
- Stopping the server with Ctrl+C or SIGTERM while a file was uploading left a
  `.lanshare-partial` file behind until the next start. SIGINT and SIGTERM now
  shut down gracefully: in-flight uploads are cancelled and their partial files
  deleted before the process exits, and open live-refresh streams are closed so
  they can't hold the exit up for more than about 2 seconds ([#8]).
- Some error responses weren't JSON and some skipped the security headers. A
  malformed or oversized JSON body (400, 413), a missing field (422), a wrong
  content type (415) and a wrong method (405) now return `{ "error": "…" }`
  like every other failure, instead of axum's plain text or an empty body. The
  `403`s for a bad Host, missing `X-LanShare`, bad Origin and read-only mode now
  carry `X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options` and the
  default CSP ([#6]).
- A folder with 10,000 entries took many seconds to open, sort or filter in the
  web UI, and every live refresh rebuilt the whole list. The list now renders
  only the rows in view (scrolling, keyboard navigation, selection and
  drag-and-drop work as before), sorting by name is a one-time numbering, and a
  live refresh that finds nothing new does no work. Measured in headless
  Chromium: open 12–17 s → ~0.35 s, sort 18–27 s → ~45 ms, select all
  0.5 s → ~15 ms, filter 1.1 s → ~60 ms ([#5]).

### Changed

- `lanshare --version` and the web UI footer now read `LanShare v<version>`,
  matching the startup banner, the release title and the tag message. It used
  to print `lanshare <version>` (no `v`).

## [0.1.1] - 2026-11-25

### Fixed

- Concurrent uploads or renames could silently overwrite files, including
  "Keep both". Finalizing an upload or rename now never replaces an existing
  file ([#2], [#35]).
  - `/api/rename` returns 409 instead of replacing a file or an empty folder.
  - With `conflict=skip`, a name taken while the upload was in flight returns
    200 with `skipped: true` instead of 409.
- "Keep both" failed when a folder had the uploaded file's name. The file is now
  saved as `x (1)`. Overwrite is disabled against a folder, and `/api/exists`
  gains a `kinds` array so the UI knows what is in the way ([#7], [#36]).
- Names like `A: note.txt` were listed but unusable on macOS and Linux. Only an
  exact `<letter>:` is rejected now. Names containing a backslash or control
  character can never be addressed, so they are hidden from listings and delete
  counts ([#3], [#37]).
- `If-Range` is honoured. Resuming a download of a file that changed now gets
  the full body instead of old and new bytes spliced together ([#4], [#38]).

### Changed

- Zipping the share root puts everything under a top-level `lanshare/` folder,
  so extracting it no longer scatters files into the current directory ([#32]).
- The release binary is smaller (4.1 MB to 2.7 MB on macOS) thanks to thin LTO
  and stripping ([#32]).
- MIT and Apache-2.0 license files are included, and shipped in the release
  archives ([#32]).

## [0.1.0] - 2026-11-24

Initial release.

[Unreleased]: https://github.com/doyler/LanShare/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/doyler/LanShare/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/doyler/LanShare/compare/v0.3.3...v0.4.0
[0.3.3]: https://github.com/doyler/LanShare/compare/v0.3.2...v0.3.3
[0.3.2]: https://github.com/doyler/LanShare/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/doyler/LanShare/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/doyler/LanShare/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/doyler/LanShare/compare/v0.1.4...v0.2.0
[0.1.4]: https://github.com/doyler/LanShare/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/doyler/LanShare/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/doyler/LanShare/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/doyler/LanShare/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/doyler/LanShare/releases/tag/v0.1.0
[#2]: https://github.com/doyler/LanShare/issues/2
[#3]: https://github.com/doyler/LanShare/issues/3
[#4]: https://github.com/doyler/LanShare/issues/4
[#5]: https://github.com/doyler/LanShare/issues/5
[#6]: https://github.com/doyler/LanShare/issues/6
[#7]: https://github.com/doyler/LanShare/issues/7
[#8]: https://github.com/doyler/LanShare/issues/8
[#9]: https://github.com/doyler/LanShare/issues/9
[#10]: https://github.com/doyler/LanShare/issues/10
[#11]: https://github.com/doyler/LanShare/issues/11
[#12]: https://github.com/doyler/LanShare/issues/12
[#13]: https://github.com/doyler/LanShare/issues/13
[#14]: https://github.com/doyler/LanShare/issues/14
[#15]: https://github.com/doyler/LanShare/issues/15
[#17]: https://github.com/doyler/LanShare/issues/17
[#18]: https://github.com/doyler/LanShare/issues/18
[#25]: https://github.com/doyler/LanShare/issues/25
[#28]: https://github.com/doyler/LanShare/issues/28
[#29]: https://github.com/doyler/LanShare/issues/29
[#32]: https://github.com/doyler/LanShare/pull/32
[#35]: https://github.com/doyler/LanShare/pull/35
[#36]: https://github.com/doyler/LanShare/pull/36
[#37]: https://github.com/doyler/LanShare/pull/37
[#38]: https://github.com/doyler/LanShare/pull/38
[#42]: https://github.com/doyler/LanShare/issues/42
[#49]: https://github.com/doyler/LanShare/issues/49
[#50]: https://github.com/doyler/LanShare/issues/50
[#53]: https://github.com/doyler/LanShare/issues/53
[#73]: https://github.com/doyler/LanShare/issues/73
[#74]: https://github.com/doyler/LanShare/issues/74
[#107]: https://github.com/doyler/LanShare/issues/107
[#113]: https://github.com/doyler/LanShare/issues/113
[#114]: https://github.com/doyler/LanShare/issues/114
[#115]: https://github.com/doyler/LanShare/issues/115
[#116]: https://github.com/doyler/LanShare/issues/116
[#117]: https://github.com/doyler/LanShare/issues/117
[#118]: https://github.com/doyler/LanShare/issues/118
[#130]: https://github.com/doyler/LanShare/issues/130
[#131]: https://github.com/doyler/LanShare/issues/131
[#132]: https://github.com/doyler/LanShare/issues/132
[#133]: https://github.com/doyler/LanShare/issues/133
[#134]: https://github.com/doyler/LanShare/issues/134
[#135]: https://github.com/doyler/LanShare/issues/135
[#139]: https://github.com/doyler/LanShare/issues/139
[#140]: https://github.com/doyler/LanShare/issues/140
[#141]: https://github.com/doyler/LanShare/issues/141
[#142]: https://github.com/doyler/LanShare/issues/142
[#143]: https://github.com/doyler/LanShare/issues/143
[#144]: https://github.com/doyler/LanShare/issues/144
[#147]: https://github.com/doyler/LanShare/issues/147
[#148]: https://github.com/doyler/LanShare/issues/148
[#161]: https://github.com/doyler/LanShare/issues/161
[#164]: https://github.com/doyler/LanShare/issues/164
[#165]: https://github.com/doyler/LanShare/issues/165
[#169]: https://github.com/doyler/LanShare/issues/169
[#170]: https://github.com/doyler/LanShare/issues/170
[#177]: https://github.com/doyler/LanShare/issues/177
[#187]: https://github.com/doyler/LanShare/issues/187
[#189]: https://github.com/doyler/LanShare/issues/189
[#190]: https://github.com/doyler/LanShare/issues/190
