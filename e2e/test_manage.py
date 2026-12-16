"""Managing files: new folder, rename, delete, keyboard shortcuts."""

import json
import os
import re

from playwright.sync_api import expect

from conftest import JAPANESE, TREE_FILES, files_under, make_tree, open_app, row, row_action, wait_toast

LIVE_TIMEOUT = 5_000  # the README promises "within about a second"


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
    expect(page.locator("#confirm-text")).to_contain_text("It stays in the trash for 30 days.")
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


def test_delete_then_undo_restores_the_item_everywhere(page, server, share):
    """#130: Undo brings back the same bytes and mtime, and other viewers follow."""
    (share / "a.txt").write_text("precious")
    stamp = 1_500_000_000
    os.utime(share / "a.txt", (stamp, stamp))
    other = page.context.new_page()
    open_app(other, server)
    open_app(page, server)

    row_action(page, "a.txt", "Delete").click()
    page.click("#confirm-ok")
    wait_toast(page, r"^Deleted “a.txt”")
    expect(row(page, "a.txt")).to_have_count(0)
    expect(row(other, "a.txt")).to_have_count(0, timeout=LIVE_TIMEOUT)
    assert not (share / "a.txt").exists()

    page.locator("#toasts .toast button.action", has_text="Undo").click()
    wait_toast(page, r"^Restored “a.txt”")
    expect(row(page, "a.txt")).to_be_visible()
    expect(row(other, "a.txt")).to_be_visible(timeout=LIVE_TIMEOUT)
    assert (share / "a.txt").read_text() == "precious"
    assert int((share / "a.txt").stat().st_mtime) == stamp


def test_undo_restores_a_whole_selection(page, server, share):
    for n in ("a.txt", "b.txt"):
        (share / n).write_text(n)
    open_app(page, server)
    page.keyboard.press("ControlOrMeta+a")
    page.keyboard.press("Delete")
    expect(page.locator("#confirm-title")).to_have_text("Delete 2 items?")
    page.click("#confirm-ok")
    wait_toast(page, r"^Deleted 2 items")
    expect(page.locator("#rows tr")).to_have_count(0)

    page.locator("#toasts .toast button.action", has_text="Undo").click()
    wait_toast(page, r"^Restored 2 items")
    expect(row(page, "a.txt")).to_be_visible()
    expect(row(page, "b.txt")).to_be_visible()


def test_trash_view_restores_and_deletes_permanently(page, server, share):
    (share / "d").mkdir()
    (share / "d" / "in.txt").write_text("in")
    (share / "b.txt").write_text("b")
    open_app(page, server)
    for name in ("d", "b.txt"):
        row_action(page, name, "Delete").click()
        page.click("#confirm-ok")
        wait_toast(page, rf"^Deleted “{re.escape(name)}”")
        expect(row(page, name)).to_have_count(0)

    page.click("#btn-trash")
    dlg = page.locator("#trash-dialog")
    expect(dlg).to_be_visible()
    items = page.locator("#trash-list li[data-id]")
    expect(items).to_have_count(2)

    items.filter(has_text="b.txt").get_by_role("button", name="Restore").click()
    wait_toast(page, r"^Restored “b.txt”")
    expect(items).to_have_count(1)
    expect(row(page, "b.txt")).to_be_visible()
    assert (share / "b.txt").read_text() == "b"

    items.filter(has_text="d").get_by_role("button", name=re.compile("permanently")).click()
    expect(page.locator("#confirm-title")).to_have_text("Delete “d” permanently?")
    expect(page.locator("#confirm-text")).to_contain_text("cannot be undone")
    page.click("#confirm-ok")
    expect(page.locator("#trash-list")).to_contain_text("The trash is empty.")
    assert not (share / "d").exists()
    assert not any((share / ".lanshare-trash").iterdir())

    page.click("#trash-close")
    expect(dlg).to_be_hidden()
    expect(row(page, "d")).to_have_count(0)


def test_trash_days_zero_deletes_for_good(page, start_server, share):
    (share / "a.txt").write_text("a")
    server = start_server(share, "--trash-days", "0")
    open_app(page, server)
    expect(page.locator("#btn-trash")).to_be_hidden()

    row_action(page, "a.txt", "Delete").click()
    expect(page.locator("#confirm-text")).to_contain_text("This cannot be undone.")
    page.click("#confirm-ok")
    wait_toast(page, r"^Deleted “a.txt”")
    expect(page.locator("#toasts .toast button.action")).to_have_count(0)
    expect(row(page, "a.txt")).to_have_count(0)
    assert not (share / "a.txt").exists()
    assert not (share / ".lanshare-trash").exists()


def test_trash_days_zero_still_reaches_what_was_trashed_before(page, start_server, share):
    # An earlier run with the default --trash-days left these behind.
    for n, name in enumerate(("old.txt", "older.txt")):
        entry = share / ".lanshare-trash" / f"{n + 1}-0"
        entry.mkdir(parents=True)
        (entry / "item").write_text(name)
        (entry / "meta.json").write_text(
            json.dumps({"path": name, "name": name, "isDir": False, "deletedAt": 1_700_000_000 + n})
        )
    server = start_server(share, "--trash-days", "0")
    open_app(page, server)
    expect(page.locator("#btn-trash")).to_be_visible()

    page.click("#btn-trash")
    dlg = page.locator("#trash-dialog")
    expect(dlg).to_be_visible()
    expect(page.locator("#trash-note")).to_contain_text("new deletes are permanent")
    items = page.locator("#trash-list li[data-id]")
    expect(items).to_have_count(2)

    items.filter(has_text="older.txt").get_by_role("button", name="Restore").click()
    wait_toast(page, r"^Restored “older.txt”")
    assert (share / "older.txt").read_text() == "older.txt"
    expect(items).to_have_count(1)
    expect(page.locator("#btn-trash")).to_be_visible()

    items.get_by_role("button", name=re.compile("permanently")).click()
    page.click("#confirm-ok")
    expect(page.locator("#trash-list")).to_contain_text("The trash is empty.")
    page.click("#trash-close")
    expect(dlg).to_be_hidden()
    expect(page.locator("#btn-trash")).to_be_hidden()
    assert not (share / "old.txt").exists()
