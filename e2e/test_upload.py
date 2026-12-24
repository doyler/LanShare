"""Uploading: file picker, odd names, conflicts, folder upload, drag and drop."""

import re

from playwright.sync_api import expect

from conftest import (
    JAPANESE, NEEDS_HIDDEN_IN_PICK, TREE_FILES, WEIRD, files_under, make_project, open_app, row, toasts,
    wait_toast,
)


def test_empty_state(page, server):
    open_app(page, server)
    expect(page.locator("#empty")).to_be_visible()
    expect(page.locator("#empty-title")).to_have_text("Drop files here to upload")
    expect(page.locator("#footer-version")).to_have_text(f"LanShare v{server.info()['version']}")


def test_upload_weird_names(page, server, share, src):
    open_app(page, server)
    page.set_input_files("#file-input", [src / WEIRD, src / JAPANESE, src / "plain.txt"])
    wait_toast(page, r"^3 uploaded")
    expect(page.locator("#rows tr")).to_have_count(3)
    assert sorted(page.locator("#rows .name-link").all_inner_texts()) == sorted([WEIRD, JAPANESE, "plain.txt"])
    assert (share / WEIRD).read_text() == "weird content"
    assert (share / JAPANESE).read_bytes() == b"%PDF-1.4 fake"


def test_conflict_keep_both_applies_to_all(page, server, share, src):
    for name in (WEIRD, "plain.txt"):
        (share / name).write_text("old")
    open_app(page, server)
    page.set_input_files("#file-input", [src / WEIRD, src / "plain.txt"])
    dlg = page.locator("#conflict-dialog")
    expect(dlg).to_be_visible()
    expect(page.locator("#conflict-all-label")).to_contain_text("1 more")
    page.check("#conflict-all")
    dlg.locator("[data-choice=rename]").click()
    wait_toast(page, r"^2 uploaded")
    expect(dlg).to_be_hidden()
    assert (share / "plain (1).txt").read_text() == "plain"
    assert (share / "it's \"weird\" #1 & 100% (1).txt").read_text() == "weird content"
    assert (share / "plain.txt").read_text() == "old"


def test_conflict_skip_and_overwrite(page, server, share, src):
    (share / "plain.txt").write_text("old")
    open_app(page, server)
    dlg = page.locator("#conflict-dialog")

    page.set_input_files("#file-input", [src / "plain.txt"])
    expect(dlg).to_be_visible()
    dlg.locator("[data-choice=skip]").click()
    wait_toast(page, r"^0 uploaded, 1 skipped")
    assert (share / "plain.txt").read_text() == "old"

    page.set_input_files("#file-input", [src / "plain.txt"])
    expect(dlg).to_be_visible()
    dlg.locator("[data-choice=overwrite]").click()
    wait_toast(page, r"^1 uploaded")
    assert (share / "plain.txt").read_text() == "plain"
    # No partial is left; the replaced version is in the trash (#135).
    assert [f for f in files_under(share) if not f.startswith(".lanshare-trash/")] == ["plain.txt"]
    assert [p.read_text() for p in (share / ".lanshare-trash").glob("*/item")] == ["old"]


def test_folder_upload_keeps_structure(page, server, share, src):
    open_app(page, server)
    page.set_input_files("#folder-input", src / "tree")
    expect(page.locator("#transfers")).to_be_visible()
    wait_toast(page, rf"^{TREE_FILES} uploaded", timeout=120_000)
    assert files_under(share / "tree") == files_under(src / "tree")
    assert (share / "tree" / "sub03" / "deeper" / "f042.txt").read_text() == "3-42"
    expect(row(page, "tree")).to_be_visible()
    summaries = [t for t in toasts(page) if re.search(r"\d+ uploaded", t["text"])]
    assert len(summaries) == 1, summaries


KEPT = ["README.md", "pkg/m.py", "src/a.txt"]
IGNORED_SUMMARY = r"^3 uploaded, 4 ignored \(\.git, \.venv, __pycache__, node_modules\)$"


@NEEDS_HIDDEN_IN_PICK
def test_folder_pick_skips_ignored_folders(page, server, share, tmp_path):
    proj = make_project(tmp_path / "proj")
    open_app(page, server)
    page.set_input_files("#folder-input", proj)
    wait_toast(page, IGNORED_SUMMARY, timeout=30_000)
    assert files_under(share / "proj") == KEPT
    assert not [t for t in toasts(page) if "skipped" in t["text"]]


@NEEDS_HIDDEN_IN_PICK
def test_folder_pick_upload_anyway_adds_the_ignored(page, server, share, tmp_path):
    proj = make_project(tmp_path / "proj")
    open_app(page, server)
    page.set_input_files("#folder-input", proj)
    wait_toast(page, IGNORED_SUMMARY)
    page.get_by_role("button", name="Upload anyway").click()
    wait_toast(page, r"^5 uploaded")
    assert files_under(share / "proj") == files_under(proj)
    # The action is single-use: the button is gone once it has run.
    expect(page.get_by_role("button", name="Upload anyway")).to_have_count(0)


def test_folder_pick_of_an_ignored_folder_uploads_it_whole(page, server, share, tmp_path):
    proj = make_project(tmp_path / "proj")
    open_app(page, server)
    page.set_input_files("#folder-input", proj / "node_modules")
    wait_toast(page, r"^2 uploaded$")
    # Picked on purpose: nothing below it is pruned either, nested node_modules included.
    assert files_under(share / "node_modules") == ["x/index.js", "x/node_modules/y/index.js"]
    assert not [t for t in toasts(page) if "ignored" in t["text"]]


def test_folder_pick_with_only_ignored_content_says_so(page, server, share, tmp_path):
    only = tmp_path / "deps"
    (only / "node_modules").mkdir(parents=True)
    (only / "node_modules" / "a.js").write_text("a")
    open_app(page, server)
    page.set_input_files("#folder-input", only)
    wait_toast(page, r"^1 ignored \(node_modules\)$")
    assert files_under(share) == []
    assert not [t for t in toasts(page) if "empty" in t["text"]]
    page.get_by_role("button", name="Upload anyway").click()
    wait_toast(page, r"^1 uploaded")
    assert files_under(share) == ["deps/node_modules/a.js"]


def test_drop_files_onto_folder_row(page, server, share):
    (share / "target").mkdir()
    open_app(page, server)
    # This covers the plain-files path of handleDrop(): items without a
    # FileSystemEntry. Chromium and Firefox give synthetic Files none; WebKit gives
    # them entries whose file() fails, so take the entries away in every browser.
    # Folder drops need a real OS drag (test_drop.py).
    dt = page.evaluate_handle("""() => {
        DataTransferItem.prototype.webkitGetAsEntry = () => null;
        const dt = new DataTransfer();
        dt.items.add(new File(['one'], 'dropped 1.txt', { type: 'text/plain' }));
        dt.items.add(new File(['two'], 'dropped 2.txt', { type: 'text/plain' }));
        return dt;
    }""")
    target = row(page, "target")
    target.dispatch_event("dragenter", {"dataTransfer": dt})
    target.dispatch_event("dragover", {"dataTransfer": dt})
    expect(target).to_have_class(re.compile(r"\bdrop-into\b"))
    expect(page.locator("#drop-target")).to_have_text("“target”")
    target.dispatch_event("drop", {"dataTransfer": dt})
    wait_toast(page, r"^2 uploaded")
    assert (share / "target" / "dropped 1.txt").read_text() == "one"
    assert (share / "target" / "dropped 2.txt").read_text() == "two"
    expect(page.locator("#drop-overlay")).to_be_hidden()


DIST_SUMMARY = r"^3 uploaded, 5 ignored \(\.git, \.venv, __pycache__, dist, node_modules\)$"


@NEEDS_HIDDEN_IN_PICK
def test_ignore_flag_is_served_and_adds_to_the_defaults(page, start_server, share, tmp_path):
    server = start_server(share, "--ignore", "dist")
    assert server.info()["ignoreNames"] == ["node_modules", ".venv", "__pycache__", ".git", "dist"]
    proj = make_project(tmp_path / "proj", dist=True)
    open_app(page, server)
    page.set_input_files("#folder-input", proj)
    wait_toast(page, DIST_SUMMARY, timeout=30_000)
    assert files_under(share / "proj") == KEPT


@NEEDS_HIDDEN_IN_PICK
def test_no_default_ignore_uploads_node_modules(page, start_server, share, tmp_path):
    server = start_server(share, "--no-default-ignore")
    assert server.info()["ignoreNames"] == []
    proj = make_project(tmp_path / "proj")
    open_app(page, server)
    page.set_input_files("#folder-input", proj)
    wait_toast(page, r"^8 uploaded$", timeout=30_000)
    assert files_under(share / "proj") == files_under(proj)
    assert not [t for t in toasts(page) if "ignored" in t["text"]]


@NEEDS_HIDDEN_IN_PICK
def test_no_default_ignore_with_ignore_skips_only_the_named_folder(page, start_server, share, tmp_path):
    server = start_server(share, "--no-default-ignore", "--ignore", "dist")
    assert server.info()["ignoreNames"] == ["dist"]
    proj = make_project(tmp_path / "proj", dist=True)
    open_app(page, server)
    page.set_input_files("#folder-input", proj)
    wait_toast(page, r"^8 uploaded, 1 ignored \(dist\)$", timeout=30_000)
    assert "dist/bundle.js" not in files_under(share / "proj")
    assert ".git/HEAD" in files_under(share / "proj")
