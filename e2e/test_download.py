"""Downloading: streamed zips, UTF-8 file names, inline previews."""

import re
import shutil
import subprocess
import zipfile

from playwright.sync_api import expect

from conftest import TREE_FILES, WEIRD, make_tree, open_app, row, row_action, saved_names


def test_multi_select_zip_is_valid(page, server, share, tmp_path):
    make_tree(share / "tree")
    (share / "My Folder").mkdir()
    (share / "My Folder" / "x.txt").write_text("x")
    (share / "not selected.txt").write_text("-")
    open_app(page, server)

    expect(page.locator("#btn-download")).to_be_disabled()
    row(page, "tree").locator("input[type=checkbox]").check()
    row(page, "My Folder").locator("input[type=checkbox]").check()
    expect(page.locator("#btn-download")).to_be_enabled()
    with page.expect_download() as info:
        page.click("#btn-download")
    dl = info.value
    assert re.fullmatch(r"lanshare-.+\.zip", dl.suggested_filename), dl.suggested_filename
    zpath = tmp_path / "dl.zip"
    dl.save_as(zpath)

    with zipfile.ZipFile(zpath) as z:
        assert z.testzip() is None
        files = [n for n in z.namelist() if not n.endswith("/")]
        assert len(files) == TREE_FILES + 1
        assert "not selected.txt" not in files
        assert z.read("tree/sub03/deeper/f042.txt") == b"3-42"
        assert z.read("My Folder/x.txt") == b"x"
    if shutil.which("unzip"):
        r = subprocess.run(["unzip", "-tq", str(zpath)], capture_output=True, text=True)
        assert r.returncode == 0, r.stdout + r.stderr


def test_folder_row_downloads_named_zip(page, server, share):
    (share / "photos").mkdir()
    (share / "photos" / "a.jpg").write_bytes(b"jpg")
    open_app(page, server)
    with page.expect_download() as info:
        row_action(page, "photos", "Download as zip").click()
    assert info.value.suggested_filename == "photos.zip"


def test_single_file_keeps_utf8_name(page, server, share, tmp_path, browser_name):
    (share / WEIRD).write_text("weird content")
    open_app(page, server)
    with page.expect_download() as info:
        row_action(page, WEIRD, "Download").click()
    # Browsers replace a few characters in saved file names; everything else must survive.
    assert info.value.suggested_filename in saved_names(WEIRD, browser_name)
    info.value.save_as(tmp_path / "out.txt")
    assert (tmp_path / "out.txt").read_text() == "weird content"


def test_text_preview_opens_inline(page, server, share):
    (share / WEIRD).write_text("weird content")
    open_app(page, server)
    with page.context.expect_page() as info:
        row(page, WEIRD).locator(".name-link").click()
    preview = info.value
    preview.wait_for_load_state()
    expect(preview.locator("body")).to_have_text("weird content")


def test_html_preview_is_inert(page, server, share):
    (share / "evil.html").write_text("<script>console.error('xss ran')</script><b>bold</b>")
    open_app(page, server)
    with page.context.expect_page() as info:
        row(page, "evil.html").locator(".name-link").click()
    preview = info.value
    preview.wait_for_load_state()
    # Served as text/plain: the markup is shown, not run (the console guard
    # would also catch the script's console.error).
    expect(preview.locator("body")).to_contain_text("<script>")
    assert preview.locator("b").count() == 0
