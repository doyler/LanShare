"""Dropping whole folders: the FileSystemEntry path of handleDrop().

Two approaches, because neither covers everything:

* Real folders (Chromium only). CDP ``Input.dispatchDragEvent`` with ``files`` set
  to a directory path makes Chromium hand the page a real directory entry, so
  ``webkitGetAsEntry()``, ``readEntries()`` batching (about 100 per call) and
  ``file()`` are the browser's own. Playwright cannot drag from the OS, and this
  is the closest stand-in. It does not cover a drag that starts in Finder or
  Explorer (the OS drag source), or a drop that mixes entries with items that
  have none (handleDrop() then flattens the whole drop to bare file names).
* Fake entries, for what a real folder cannot produce on every platform: an
  entry whose ``file()`` fails. ``webkitGetAsEntry`` is patched on
  ``DataTransferItem.prototype`` to return objects that mimic the entry API, so
  these tests exercise the app's walk and error handling, not Chromium's.
"""

from pathlib import Path

from playwright.sync_api import Page, expect

from conftest import CDP_DRAG, files_under, make_project, only_in, open_app, row, toasts, wait_toast

BATCH = 100  # entries per readEntries() call in Chromium
MANY = 150  # more than one batch


def tree_under(root: Path) -> list[str]:
    """Every file and folder below ``root``, as sorted relative paths (folders end in ``/``)."""
    return sorted(
        p.relative_to(root).as_posix() + ("/" if p.is_dir() else "")
        for p in root.rglob("*")
    )


def make_drop_source(dest: Path) -> Path:
    """tree/ with nesting, an empty folder, a folder of 150 files and a file at the top."""
    tree = dest / "tree"
    (tree / "a" / "b").mkdir(parents=True)
    (tree / "a" / "b" / "c.txt").write_text("deep")
    (tree / "a" / "b" / "empty deeper").mkdir()
    (tree / "empty").mkdir()
    (tree / "many").mkdir()
    for i in range(MANY):
        (tree / "many" / f"f{i:03d}.txt").write_text(f"many-{i}")
    (tree / "top file.md").write_text("# top")
    return tree


def drop_from_os(page: Page, paths: list[Path], x: float, y: float) -> None:
    """Chromium only: drop real files or folders from ``paths`` at page position (x, y)."""
    cdp = page.context.new_cdp_session(page)
    data = {"items": [], "files": [str(p) for p in paths], "dragOperationsMask": 1}
    for kind in ("dragEnter", "dragOver", "drop"):
        cdp.send("Input.dispatchDragEvent", {"type": kind, "x": x, "y": y, "data": data})


def centre(page: Page, locator) -> tuple[float, float]:
    box = locator.bounding_box()
    assert box, "target is not visible"
    return box["x"] + box["width"] / 2, box["y"] + box["height"] / 2


@only_in("chromium", reason=CDP_DRAG)
def test_drop_folder_keeps_tree_and_empty_folders(page, server, share, tmp_path):
    src = make_drop_source(tmp_path / "src")
    files = len(files_under(src))
    assert files == MANY + 2
    open_app(page, server)
    drop_from_os(page, [src], 300, 300)
    wait_toast(page, rf"^{files} uploaded")
    assert tree_under(share / "tree") == tree_under(src)
    assert (share / "tree" / "a" / "b" / "c.txt").read_text() == "deep"
    assert (share / "tree" / "many" / f"f{MANY - 1:03d}.txt").read_text() == f"many-{MANY - 1}"
    for empty in ("empty", "a/b/empty deeper"):
        assert (share / "tree" / empty).is_dir() and not any((share / "tree" / empty).iterdir())
    expect(row(page, "tree")).to_be_visible()


@only_in("chromium", reason=CDP_DRAG)
def test_drop_only_an_empty_folder_creates_it(page, server, share, tmp_path):
    (share / "target").mkdir()
    (tmp_path / "just empty").mkdir()
    open_app(page, server)
    drop_from_os(page, [tmp_path / "just empty"], *centre(page, row(page, "target")))
    wait_toast(page, r"^Created 1 folder$")
    assert tree_under(share) == ["target/", "target/just empty/"]
    assert not [t for t in toasts(page) if "uploaded" in t["text"]]
    expect(page.locator("#transfers")).to_be_hidden()


@only_in("chromium", reason=CDP_DRAG)
def test_drop_folder_skips_ignored_folders(page, server, share, tmp_path):
    proj = make_project(tmp_path / "proj")
    open_app(page, server)
    drop_from_os(page, [proj], 300, 300)
    wait_toast(page, r"^3 uploaded, 4 ignored \(\.git, \.venv, __pycache__, node_modules\)$")
    assert files_under(share / "proj") == ["README.md", "pkg/m.py", "src/a.txt"]


@only_in("chromium", reason=CDP_DRAG)
def test_drop_upload_anyway_walks_the_skipped_folders(page, server, share, tmp_path):
    proj = make_project(tmp_path / "proj")
    open_app(page, server)
    drop_from_os(page, [proj], 300, 300)
    wait_toast(page, r"^3 uploaded, 4 ignored")
    page.get_by_role("button", name="Upload anyway").click()
    wait_toast(page, r"^5 uploaded")
    assert tree_under(share / "proj") == tree_under(proj)


@only_in("chromium", reason=CDP_DRAG)
def test_drop_of_an_ignored_folder_uploads_it_whole(page, server, share, tmp_path):
    proj = make_project(tmp_path / "proj")
    open_app(page, server)
    drop_from_os(page, [proj / "node_modules"], 300, 300)
    wait_toast(page, r"^2 uploaded$")
    assert files_under(share / "node_modules") == ["x/index.js", "x/node_modules/y/index.js"]
    assert not [t for t in toasts(page) if "ignored" in t["text"]]


def drop_fake_entries(page: Page, top: list[dict]) -> None:
    """Drop fake top-level entries onto the page.

    A spec is ``{"name", "children": [...]}`` for a folder, or ``{"name", "text"}``
    for a file; a file with ``"unreadable": message`` fails in ``file()``.
    Folders hand out their children in batches of BATCH, like Chromium.
    """
    dt = page.evaluate_handle(
        """({ top, batch }) => {
          const entryFor = (spec) => {
            if (spec.children) {
              return {
                isFile: false, isDirectory: true, name: spec.name,
                createReader() {
                  const rest = [...spec.children];
                  return { readEntries(ok) { window.__reads.push(spec.name); const b = rest.splice(0, batch).map(entryFor); setTimeout(() => ok(b), 0); } };
                },
              };
            }
            return {
              isFile: true, isDirectory: false, name: spec.name,
              file(ok, err) {
                setTimeout(() => (spec.unreadable ? err(new Error(spec.unreadable)) : ok(new File([spec.text], spec.name))), 0);
              },
            };
          };
          window.__reads = []; // names of the folders whose children were read
          const byName = new Map(top.map((spec) => [spec.name, entryFor(spec)]));
          DataTransferItem.prototype.webkitGetAsEntry = function () {
            return byName.get(this.getAsFile()?.name) ?? null;
          };
          const dt = new DataTransfer();
          for (const spec of top) dt.items.add(new File([], spec.name));
          return dt;
        }""",
        {"top": top, "batch": BATCH},
    )
    body = page.locator("body")
    for kind in ("dragenter", "dragover", "drop"):
        body.dispatch_event(kind, {"dataTransfer": dt})


def test_drop_unreadable_entry_reports_and_uploads_the_rest(page, server, share):
    open_app(page, server)
    drop_fake_entries(page, [{
        "name": "mixed",
        "children": [
            {"name": "ok1.txt", "text": "one"},
            {"name": "bad.txt", "unreadable": "permission denied"},
            {"name": "sub", "children": [{"name": "ok2.txt", "text": "two"}]},
        ],
    }])
    err = wait_toast(page, r"^Some items could not be read")
    assert err["type"] == "error"
    assert "mixed/bad.txt: permission denied" in err["text"], err
    wait_toast(page, r"^2 uploaded")
    assert tree_under(share) == ["mixed/", "mixed/ok1.txt", "mixed/sub/", "mixed/sub/ok2.txt"]
    assert (share / "mixed" / "sub" / "ok2.txt").read_text() == "two"


def test_drop_never_reads_inside_an_ignored_folder(page, server, share):
    open_app(page, server)
    drop_fake_entries(page, [{
        "name": "proj",
        "children": [
            {"name": "keep.txt", "text": "k"},
            {"name": "node_modules", "children": [{"name": "dep", "children": [{"name": "i.js", "text": "i"}]}]},
        ],
    }])
    wait_toast(page, r"^1 uploaded, 1 ignored \(node_modules\)$")
    assert files_under(share) == ["proj/keep.txt"]
    # Pruned by name before readEntries(): the walk never went inside.
    assert set(page.evaluate("window.__reads")) == {"proj"}


@only_in("chromium", reason=CDP_DRAG)
def test_drop_with_ignore_flag_skips_the_named_folder_too(page, start_server, share, tmp_path):
    server = start_server(share, "--ignore", "dist")
    proj = make_project(tmp_path / "proj", dist=True)
    open_app(page, server)
    drop_from_os(page, [proj], 300, 300)
    wait_toast(page, r"^3 uploaded, 5 ignored \(\.git, \.venv, __pycache__, dist, node_modules\)$")
    assert files_under(share / "proj") == ["README.md", "pkg/m.py", "src/a.txt"]


@only_in("chromium", reason=CDP_DRAG)
def test_drop_with_no_default_ignore_uploads_node_modules(page, start_server, share, tmp_path):
    server = start_server(share, "--no-default-ignore")
    proj = make_project(tmp_path / "proj")
    open_app(page, server)
    drop_from_os(page, [proj], 300, 300)
    wait_toast(page, r"^8 uploaded$")
    assert files_under(share / "proj") == files_under(proj)
    assert not [t for t in toasts(page) if "ignored" in t["text"]]
