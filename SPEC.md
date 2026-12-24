# LanShare — Spec
_Last updated: 2026-12-24. Owner: doyler. Keep this under 2 pages._

## Problem & user
A technical person on a home network keeps moving files between their own laptop, desktop and phone, and wants the rest of the household (who will never open a terminal) to do the same just by opening a URL. Existing options fall short. `python -m http.server` only serves files: there are no uploads, no folder downloads and no progress. SMB/AFP shares need OS setup, accounts and permissions, and are awkward or impossible to use from a phone. Cloud drives send every byte out to the internet and back, which is slow for multi-GB files, needs accounts, and puts private files on someone else's servers. LanShare is one binary that the tinkerer runs on a folder. Anyone on the LAN then uses that folder from a browser, at full network speed.

## Core flows (v1 = 1.0)
1. **Start and connect.** The tinkerer runs `lanshare --dir ~/Shared` and sees a LAN URL and a QR code. Anyone on the network opens the URL or scans the code and sees the folder.
2. **Upload.** The user drags or picks files or folders, anywhere on the page or onto a folder row. A queue shows per-file and overall progress, speed and ETA, with cancel and retry. A name that already exists asks Overwrite / Skip / Keep both. Folder structure is kept. Dependency folders (`node_modules`, `.git`, …) are skipped, with an *Upload anyway* button.
3. **Download.** Clicking a file starts the browser's own resumable download, or opens a preview for media, PDF and text. Selecting a folder or several items downloads one streamed `.zip`.
4. **Manage, with trash and live refresh.** The user can create a folder, rename or move an item, and delete with a confirmation. Delete moves items to a trash. An *Undo* toast restores them at once, a *Trash* view lists them with *Restore*, and items older than 30 days are purged automatically (`--trash-days`). The old copy of a file replaced by an upload or an editor save goes there too. Changes made from another device or directly on disk appear within about a second.
5. **Edit text.** *Edit* opens a UTF-8 text file of up to 2 MiB in the page, *New file* creates one, and Ctrl/⌘+S saves. Line endings, a BOM and a missing final newline are kept. If the file changed since it was opened, Save asks before overwriting.

## Non-goals (v1)
- No user accounts, TLS or internet exposure. LanShare doesn't defend availability against hostile hosts on the LAN. The only access controls are `--read-only` and an optional `--passphrase` that write actions need. The passphrase is a guard against mistakes, not security: it crosses the LAN in plain text, with no rate limit.
- No sync, file versioning or backup. The trash keeps the previous copy of a file that an upload or an editor save replaces, as it keeps a deleted one, but there is no version history.
- No media extras: no thumbnails, galleries, transcoding or search index. Files open in the browser's own viewers.
- No discovery or install tooling: no mDNS, tray app, service installer, Docker image, multiple shares or config file. LanShare is one binary configured with flags.
- The editor isn't extended: no autosave, co-editing, files over 2 MiB or non-UTF-8 files. Its only colouring is syntax highlighting for common formats (below), done with a small built-in tokenizer and no library. Its only diff is the line-based *Compare and merge* offered when a save finds the file changed (no side-by-side editing, no history).

Ideas deferred past 1.0 are tracked as unscheduled GitHub issues.

## Acceptance examples
- Given `lanshare --dir ~/Shared` on a host at 192.168.1.23, when it starts, then it prints `http://192.168.1.23:8080/` and a QR code, and a phone on the LAN that opens the URL sees the folder's listing.
- Given a dropped folder `proj/` containing `src/a.rs`, an empty `docs/` and `node_modules/`, when the upload finishes, then `proj/src/a.rs` and `proj/docs/` exist, `proj/node_modules` doesn't, and the summary offers *Upload anyway*.
- Given `report.pdf` exists, when the user uploads another `report.pdf` and picks Keep both, then `report.pdf` and `report (1).pdf` both exist and the original is unchanged.
- Given an upload cancelled halfway, when the server responds, then no `.lanshare-partial` file is left in the folder and the listing is unchanged.
- Given a 5 GiB file, when its download is interrupted and resumed, then the saved file's SHA-256 matches the original, and server RSS stays under 50 MB throughout.
- Given a folder `Photos/` and a file `Notes.txt` selected, when the user presses Download, then a single `.zip` streams with an exact `Content-Length` and contains both, with UTF-8 names.
- Given two browsers on the same folder, when one deletes `old.txt`, then it disappears from the other within 1 s. When the first then presses *Undo*, `old.txt` comes back in both with the same content and modification time.
- Given one item deleted 31 days ago and another deleted 29 days ago, when the purge runs, then the first is gone for good and the second can still be restored from *Trash*. Trashed items never appear in listings, zips or delete counts.
- Given `notes.md` is open in the editor in browser A and is then saved from browser B, when A presses Save, then A is asked before overwriting, and B's version stays unless A confirms.
- Given `notes.md` is open in browser A and B saves a change to another line, when A saves and chooses *Compare and merge*, then both changes are in A's editor. If both touched the same lines, those lines are marked for A to resolve. Saving the merge is again conditional on the version just merged, so a third save in between still gets a 412. If `notes.md` was deleted instead, only the plain choices are offered.
- Given `x.py`, `x.json` or `x.md` is open in the editor, when it is shown, then keywords, strings, comments and numbers are coloured in both the light and the dark theme. Markdown, JSON, YAML, TOML, Python, JavaScript/TypeScript, Rust and shell are covered; other extensions stay plain. The colours are drawn over the text and never change it, so the saved bytes are the same as without them. Highlighting adds little to the cost of typing in a 2 MiB file.
- Given `notes.md` is saved again from the editor, or uploaded with Overwrite, when the user opens *Trash*, then the previous version is listed and *Restore* puts it back as `notes (1).md` beside the current file. The name never stops resolving to a file meanwhile, except on a filesystem without hard links.
- Given `--passphrase family`, when a browser opens the UI, then it can list and download, the write controls are hidden behind *Unlock*, and every PUT/POST/DELETE without the passphrase gets 401. After it enters `family` once, the controls show and stay after a reload.
- Given `--read-only`, when anyone opens the UI, then Upload, New folder, Edit, Rename, Delete and Trash are hidden, and the matching API calls return 403.

## Constraints & stack
- **Language/framework:** Rust (MSRV 1.88) with axum and tokio. The web UI is plain HTML/CSS/JS embedded in the binary.
- **Storage:** plain files in the shared folder. The trash is a hidden folder inside the share. There is no database.
- **Deploy:** prebuilt binaries on GitHub Releases for x86_64 and aarch64 Linux (static musl), x86_64 Windows and universal macOS.
- **Clients:** current Chrome, Firefox and Safari, on desktop, iOS and Android.
- **Hard constraints:**
  - **Speed and memory:** transfers saturate gigabit (about 110 MB/s). Server RSS stays under 50 MB with multi-GB files and zips.
  - **Offline:** one self-contained binary, with no CDN, runtime or C dependencies. It works with no internet connection.
  - **Scale:** a 10,000-entry folder opens, sorts and filters in under 1 s. A 10,000-file upload doesn't slow the page.
  - **Data safety:** a failed or cancelled upload leaves no partial file. Uploads and renames never replace an existing item unless the user chose Overwrite. Nothing outside the share can be read or written, including through symlinks.
  - **Contract:** from 1.0, the CLI flags, the `/api/*` endpoints, the `LanShare v<version>` string and the release archive names follow semver (docs/releasing.md).
