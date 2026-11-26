"""Managing files: new folder, rename, delete, keyboard shortcuts."""

import re

from playwright.sync_api import expect

from conftest import JAPANESE, TREE_FILES, files_under, make_tree, open_app, row, row_action, wait_toast


def test_new_folder(page, server, share):
    open_app(page, server)
    page.click("#btn-mkdir")
    page.fill("#prompt-input", "a/b")
    page.click("#prompt-ok")
    expect(page.locator("#prompt-error")).to_have_text("Names cannot contain / or \\.")
    expect(page.locator("#prompt-dialog")).to_be_visible()

    page.fill("#prompt-input", "My Folder")
    page.keyboard.press("Enter")
    expect(row(page, "My Folder")).to_be_visible()
    expect(row(page, "My Folder")).to_have_class(re.compile(r"\bcursor\b"))
    assert (share / "My Folder").is_dir()

    page.click("#btn-mkdir")
    page.fill("#prompt-input", "Cancelled")
    page.keyboard.press("Escape")
    expect(page.locator("#prompt-dialog")).to_be_hidden()
    assert not (share / "Cancelled").exists()


def test_rename_via_row_action_and_f2(page, server, share):
    (share / "plain.txt").write_text("plain")
    open_app(page, server)
    new_name = JAPANESE.replace(".pdf", " renamed.txt")

    row_action(page, "plain.txt", "Rename").click()
    expect(page.locator("#prompt-input")).to_have_value("plain.txt")
    page.fill("#prompt-input", new_name)
    page.click("#prompt-ok")
    wait_toast(page, f"^Renamed to “{re.escape(new_name)}”")
    expect(row(page, new_name)).to_be_visible()
    assert files_under(share) == [new_name]

    row(page, new_name).locator(".c-size").click()  # sets the cursor
    page.keyboard.press("F2")
    expect(page.locator("#prompt-dialog")).to_be_visible()
    page.fill("#prompt-input", "again.txt")
    page.keyboard.press("Enter")
    expect(row(page, "again.txt")).to_be_visible()
    assert (share / "again.txt").read_text() == "plain"


def test_delete_folder_confirmation_counts(page, server, share):
    make_tree(share / "tree")
    open_app(page, server)
    dlg = page.locator("#confirm-dialog")

    row_action(page, "tree", "Delete").click()
    expect(dlg).to_be_visible()
    expect(page.locator("#confirm-title")).to_have_text("Delete folder “tree”?")
    expect(page.locator("#confirm-text")).to_contain_text(f"{TREE_FILES:,} files in 24 subfolders")
    dlg.locator("[data-choice=cancel]").click()
    expect(dlg).to_be_hidden()
    assert (share / "tree").is_dir()

    row_action(page, "tree", "Delete").click()
    page.click("#confirm-ok")
    wait_toast(page, r"^Deleted “tree”")
    expect(row(page, "tree")).to_have_count(0)
    assert not (share / "tree").exists()


def test_keyboard_shortcuts(page, server, share):
    (share / "d").mkdir()
    for n in ("a.txt", "b.txt", "c.txt"):
        (share / n).write_text(n)
    open_app(page, server)
    info = page.locator("#selection-info")
    dlg = page.locator("#confirm-dialog")

    page.keyboard.press("ControlOrMeta+a")
    expect(info).to_have_text("4 selected")
    expect(page.locator("#select-all")).to_be_checked()
    page.keyboard.press("Escape")
    expect(info).to_have_text("")

    page.keyboard.press("ArrowDown")
    expect(row(page, "d")).to_have_class(re.compile(r"\bcursor\b"))
    page.keyboard.press("ArrowDown")
    page.keyboard.press("Space")
    expect(info).to_have_text("1 selected")
    page.keyboard.press("ArrowDown")
    page.keyboard.press("ArrowDown")
    page.keyboard.press("Shift+Space")  # range from a.txt to c.txt
    expect(info).to_have_text("3 selected")

    page.keyboard.press("Delete")
    expect(dlg).to_be_visible()
    expect(page.locator("#confirm-title")).to_have_text("Delete 3 items?")
    page.keyboard.press("Escape")
    expect(dlg).to_be_hidden()
    # Focus is back on the page, so shortcuts still work.
    page.keyboard.press("Escape")
    expect(info).to_have_text("")
    assert sorted(p.name for p in share.iterdir()) == ["a.txt", "b.txt", "c.txt", "d"]

    row(page, "b.txt").locator("input[type=checkbox]").check()
    page.keyboard.press("Delete")
    page.click("#confirm-ok")
    wait_toast(page, r"^Deleted “b.txt”")
    expect(row(page, "b.txt")).to_have_count(0)

    page.keyboard.press("ArrowDown")
    expect(row(page, "d")).to_have_class(re.compile(r"\bcursor\b"))
    page.keyboard.press("Enter")
    expect(page).to_have_url(server.url + "#/d")
