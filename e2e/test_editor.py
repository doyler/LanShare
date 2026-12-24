"""The built-in text editor: new file, edit, save, conflicts and limits (#29)."""

import os
import re
import time

from playwright.sync_api import expect

from conftest import open_app, row, row_action, wait_toast, wait_until

EDITOR = "#editor-dialog"
TEXT = "#editor-text"
STATUS = "#editor-status"


def save(page):
    page.locator(TEXT).press("ControlOrMeta+s")


def editing(page, value):
    """Wait until the editor is open on a file with ``value``. Opening fetches
    the file first, so the dialog appears a moment after the click."""
    expect(page.locator(EDITOR)).to_be_visible()
    expect(page.locator(TEXT)).to_have_value(value)


def wait_saved(page):
    expect(page.locator(STATUS)).to_have_text(re.compile(r"^Saved at "))


def test_new_file_and_live_listing(page, server, share, make_context):
    other = make_context().new_page()
    open_app(other, server)
    open_app(page, server)

    page.click("#btn-newfile")
    page.fill("#prompt-input", "notes")
    page.keyboard.press("Enter")
    expect(page.locator(EDITOR)).to_be_visible()
    expect(page.locator("#editor-title")).to_have_text("notes.txt")  # .txt added
    expect(page.locator(TEXT)).to_be_focused()
    page.keyboard.type("first line\nsecond line\n")
    save(page)
    wait_saved(page)
    assert (share / "notes.txt").read_bytes() == b"first line\nsecond line\n"
    expect(row(other, "notes.txt")).to_be_visible()  # live in another browser

    # Further saves overwrite the file just created.
    page.keyboard.type("third\n")
    page.click("#editor-save")
    wait_saved(page)
    assert (share / "notes.txt").read_text() == "first line\nsecond line\nthird\n"
    page.click("#editor-close")
    expect(page.locator(EDITOR)).to_be_hidden()
    expect(row(page, "notes.txt")).to_be_visible()


def test_new_file_name_taken(page, server, share, console_errors):
    (share / "taken.md").write_text("keep")
    open_app(page, server)
    page.click("#btn-newfile")
    page.fill("#prompt-input", "taken.md")
    page.keyboard.press("Enter")
    wait_toast(page, re.escape("Could not create file: “taken.md” already exists"))
    expect(page.locator(EDITOR)).to_be_hidden()

    # Created by someone else while the new file is open: the save is refused.
    page.click("#btn-newfile")
    page.fill("#prompt-input", "late.md")
    page.keyboard.press("Enter")
    expect(page.locator(EDITOR)).to_be_visible()
    (share / "late.md").write_text("theirs")
    page.keyboard.type("mine")
    console_errors.allow_http_error(409, count=1)
    save(page)
    expect(page.locator(STATUS)).to_have_text("Not saved: 'late.md' already exists")
    assert (share / "late.md").read_text() == "theirs"
    assert (share / "taken.md").read_text() == "keep"
    expect(page.locator(TEXT)).to_have_value("mine")


def test_edit_round_trip_row_action_and_shortcut(page, server, share, console_errors):
    (share / "config.yaml").write_text("a: 1\nb: 2\n")
    open_app(page, server)

    row_action(page, "config.yaml", "Edit").click()
    editing(page, "a: 1\nb: 2\n")
    page.locator(TEXT).fill("a: 1\nb: 3\n")
    save(page)
    wait_saved(page)
    assert (share / "config.yaml").read_bytes() == b"a: 1\nb: 3\n"
    page.click("#editor-close")

    # E on the cursor row; list shortcuts are inert while the editor is open.
    row(page, "config.yaml").locator(".c-size").click()
    page.keyboard.press("e")
    editing(page, "a: 1\nb: 3\n")
    page.locator(TEXT).press("End")
    page.keyboard.press("Tab")
    page.keyboard.press("F2")
    expect(page.locator("#prompt-dialog")).to_be_hidden()
    save(page)
    wait_saved(page)
    assert (share / "config.yaml").read_bytes() == b"a: 1\t\nb: 3\n"
    expect(page.locator(EDITOR)).to_be_visible()

    # The download returns exactly the saved bytes.
    r = page.request.get(server.url + "api/download?path=config.yaml")
    assert r.body() == b"a: 1\t\nb: 3\n"


def test_saving_keeps_the_old_version_in_the_trash(page, server, share, console_errors):
    """#135: a save replaces the file; the previous bytes can be restored."""
    f = share / "plan.txt"
    f.write_text("v1\n")
    old_mtime = 1_500_000_000
    os.utime(f, (old_mtime, old_mtime))
    open_app(page, server)
    row_action(page, "plan.txt", "Edit").click()
    editing(page, "v1\n")
    page.locator(TEXT).fill("v2\n")
    save(page)
    wait_saved(page)
    assert f.read_text() == "v2\n"
    page.click("#editor-close")
    expect(page.locator(EDITOR)).to_be_hidden()

    page.click("#btn-trash")
    items = page.locator("#trash-list li[data-id]")
    expect(items).to_have_count(1)
    expect(items.first).to_contain_text("plan.txt")
    items.first.get_by_role("button", name="Restore").click()
    wait_toast(page, r"^Restored “plan \(1\).txt”")
    page.click("#trash-close")
    expect(row(page, "plan (1).txt")).to_be_visible()
    assert (share / "plan (1).txt").read_text() == "v1\n"
    assert int((share / "plan (1).txt").stat().st_mtime) == old_mtime
    assert f.read_text() == "v2\n"


def test_tab_inserts_a_tab_and_undo_removes_it(page, server, share, console_errors):
    """#170: Tab logs no CSP violation (the console guard checks) and Ctrl+Z undoes it."""
    (share / "t.txt").write_text("abc")
    open_app(page, server)
    row_action(page, "t.txt", "Edit").click()
    editing(page, "abc")
    text = page.locator(TEXT)

    text.press("End")
    page.keyboard.press("Tab")
    expect(text).to_have_value("abc\t")
    text.press("ControlOrMeta+z")
    expect(text).to_have_value("abc")

    # A selection is replaced by the tab, and undo brings it back.
    text.press("Shift+ArrowLeft")
    text.press("Shift+ArrowLeft")
    page.keyboard.press("Tab")
    expect(text).to_have_value("a\t")
    text.press("ControlOrMeta+z")
    expect(text).to_have_value("abc")


def test_unchanged_save_is_byte_identical(page, server, share):
    files = {
        "crlf.txt": b"a\r\nb",  # CRLF, no trailing newline
        "bom.csv": b"\xef\xbb\xbfx,y\r\n1,2\r\n",  # BOM + CRLF
        "mixed.log": b"one\r\ntwo\nthree\rfour",  # mixed line breaks
    }
    for name, data in files.items():
        (share / name).write_bytes(data)
    open_app(page, server)
    for name, data in files.items():
        before = (share / name).stat().st_mtime_ns
        row_action(page, name, "Edit").click()
        expect(page.locator(EDITOR)).to_be_visible()
        save(page)
        wait_saved(page)
        assert (share / name).read_bytes() == data, name
        assert (share / name).stat().st_mtime_ns != before, f"{name} was not written"
        page.click("#editor-close")
        expect(page.locator(EDITOR)).to_be_hidden()
        expect(page.locator(TEXT)).to_have_value("")  # nothing left over for the next file

    # An edit keeps CRLF and the BOM.
    row_action(page, "bom.csv", "Edit").click()
    editing(page, "x,y\n1,2\n")
    page.locator(TEXT).fill("x,y\n1,2\n3,4\n")
    save(page)
    wait_saved(page)
    assert (share / "bom.csv").read_bytes() == b"\xef\xbb\xbfx,y\r\n1,2\r\n3,4\r\n"


def test_refuses_binary_and_large_files(page, server, share):
    # A small binary: /bin/ls is over the size cap on some systems.
    (share / "ls.txt").write_bytes(bytes(range(256)) * 16)
    (share / "nul.txt").write_bytes(b"text\0more")
    (share / "big.log").write_bytes(b"x" * (3 * 1024 * 1024))
    before = {p.name: p.read_bytes() for p in share.iterdir()}
    open_app(page, server)

    row_action(page, "ls.txt", "Edit").click()
    wait_toast(page, re.escape("Can’t edit “ls.txt”: “ls.txt” is not a UTF-8 text file"))
    row_action(page, "nul.txt", "Edit").click()
    wait_toast(page, re.escape("Can’t edit “nul.txt”: “nul.txt” is not a UTF-8 text file"))
    row_action(page, "big.log", "Edit").click()
    wait_toast(page, re.escape("is too large to edit in the browser (over 2.0 MB); download it instead."))
    expect(page.locator(EDITOR)).to_be_hidden()
    assert {p.name: p.read_bytes() for p in share.iterdir()} == before
    # Files without a text extension get no Edit action at all.
    (share / "photo.jpg").write_bytes(b"\xff\xd8")
    expect(row(page, "photo.jpg")).to_be_visible()
    expect(row(page, "photo.jpg").locator("button[title=Edit]")).to_have_count(0)


def test_stale_save_prompts_then_overwrites(page, server, share, console_errors):
    f = share / "notes.txt"
    f.write_text("v1\n")
    open_app(page, server)
    row_action(page, "notes.txt", "Edit").click()
    editing(page, "v1\n")

    time.sleep(0.05)
    with f.open("a") as fh:  # the host appends meanwhile
        fh.write("extra\n")
    expect(page.locator(STATUS)).to_have_text("This file changed on disk since you opened it.")
    page.locator(TEXT).fill("mine\n")
    console_errors.allow_http_error(412, count=3)
    save(page)
    stale = page.locator("#stale-dialog")
    expect(stale).to_be_visible()
    expect(stale.locator("[data-choice=merge]")).to_be_visible()  # the file still exists
    assert f.read_text() == "v1\nextra\n"

    stale.locator("[data-choice=cancel]").click()
    expect(stale).to_be_hidden()
    expect(page.locator(STATUS)).to_have_text("Not saved: the file changed on disk.")

    # Download my copy saves the buffer without touching the share.
    save(page)
    with page.expect_download() as dl:
        stale.locator("[data-choice=download]").click()
    assert dl.value.suggested_filename == "notes.txt"
    assert open(dl.value.path(), "rb").read() == b"mine\n"
    assert f.read_text() == "v1\nextra\n"

    # Overwrite from the dialog writes it.
    page.locator(TEXT).fill("mine again\n")
    save(page)
    expect(stale).to_be_visible()
    stale.locator("[data-choice=overwrite]").click()
    wait_saved(page)
    assert f.read_text() == "mine again\n"


def test_stale_save_reload(page, server, share, console_errors):
    f = share / "notes.txt"
    f.write_text("v1\n")
    open_app(page, server)
    row_action(page, "notes.txt", "Edit").click()
    editing(page, "v1\n")
    time.sleep(0.05)
    f.write_text("theirs\n")
    page.locator(TEXT).fill("mine\n")
    console_errors.allow_http_error(412, count=1)
    save(page)
    expect(page.locator("#stale-dialog [data-choice=merge]")).to_be_visible()
    page.locator("#stale-dialog [data-choice=reload]").click()
    expect(page.locator(TEXT)).to_have_value("theirs\n")
    expect(page.locator(STATUS)).to_have_text("Reloaded the current version.")
    page.locator(TEXT).fill("merged\n")
    save(page)
    wait_saved(page)
    assert f.read_text() == "merged\n"


def stale_open(page, server, f, base, theirs, mine, console_errors):
    """Open ``f`` (holding ``base``), let the host change it to ``theirs``, type
    ``mine`` and save: the stale dialog is up on return."""
    f.write_bytes(base)
    open_app(page, server)
    row_action(page, f.name, "Edit").click()
    expect(page.locator(EDITOR)).to_be_visible()
    expect(page.locator(TEXT)).not_to_have_value("")
    time.sleep(0.05)
    f.write_bytes(theirs)
    page.locator(TEXT).fill(mine)
    console_errors.allow_http_error(412)
    save(page)
    expect(page.locator("#stale-dialog")).to_be_visible()


def test_stale_save_merge_clean(page, server, share, console_errors):
    f = share / "notes.txt"
    stale_open(page, server, f, b"a\nb\nc\nd\ne\n", b"A\nb\nc\nd\ne\n", "a\nb\nc\nd\nE\n", console_errors)
    page.locator("#stale-dialog [data-choice=merge]").click()
    merge = page.locator("#merge-dialog")
    expect(merge).to_be_visible()
    # Their change and yours are both shown, line by line.
    expect(merge.locator(".diff-add.side-theirs .diff-line")).to_have_text("A")
    expect(merge.locator(".diff-add.side-yours .diff-line")).to_have_text("E")
    expect(page.locator("#merge-summary")).to_have_text("Merge cleanly: 2. Overlapping: 0.")
    assert f.read_bytes() == b"A\nb\nc\nd\ne\n"

    merge.locator("[data-choice=cancel]").click()  # back to the stale dialog
    expect(page.locator("#stale-dialog")).to_be_visible()
    page.locator("#stale-dialog [data-choice=merge]").click()
    merge.locator("[data-choice=apply]").click()
    expect(merge).to_be_hidden()
    expect(page.locator(TEXT)).to_have_value("A\nb\nc\nd\nE\n")
    expect(page.locator(STATUS)).to_contain_text("Merged")
    save(page)
    wait_saved(page)
    assert f.read_bytes() == b"A\nb\nc\nd\nE\n"


def test_stale_save_merge_conflict(page, server, share, console_errors):
    f = share / "notes.txt"
    stale_open(page, server, f, b"one\ntwo\nthree\n", b"one\nTWO host\nthree\n", "one\ntwo mine\nthree\n", console_errors)
    page.locator("#stale-dialog [data-choice=merge]").click()
    expect(page.locator("#merge-summary")).to_have_text("Merge cleanly: 0. Overlapping: 1.")
    expect(page.locator("#merge-dialog .diff-row.side-conflict").first).to_be_visible()
    page.locator("#merge-dialog [data-choice=apply]").click()
    marked = "one\n<<<<<<< yours\ntwo mine\n=======\nTWO host\n>>>>>>> theirs\nthree\n"
    expect(page.locator(TEXT)).to_have_value(marked)
    expect(page.locator(STATUS)).to_have_text("Merged. 1 overlapping change is marked for you to resolve.")

    # Saving with the markers still in asks first.
    save(page)
    expect(page.locator("#confirm-title")).to_have_text("Unresolved conflicts")
    page.click("#confirm-dialog [data-choice=cancel]")
    expect(page.locator(EDITOR)).to_be_visible()
    assert f.read_bytes() == b"one\nTWO host\nthree\n"

    page.locator(TEXT).fill("one\nboth\nthree\n")
    save(page)
    wait_saved(page)
    assert f.read_bytes() == b"one\nboth\nthree\n"


def test_stale_save_merge_third_writer_still_gets_412(page, server, share, console_errors):
    f = share / "notes.txt"
    stale_open(page, server, f, b"a\nb\nc\n", b"A\nb\nc\n", "a\nb\nC\n", console_errors)
    page.locator("#stale-dialog [data-choice=merge]").click()
    page.locator("#merge-dialog [data-choice=apply]").click()
    expect(page.locator(TEXT)).to_have_value("A\nb\nC\n")

    time.sleep(0.05)
    f.write_bytes(b"third writer\n")
    save(page)
    expect(page.locator("#stale-dialog")).to_be_visible()
    assert f.read_bytes() == b"third writer\n"


def test_stale_save_merge_keeps_crlf_bom_and_missing_final_newline(page, server, share, console_errors):
    f = share / "win.txt"
    bom = b"\xef\xbb\xbf"
    stale_open(
        page, server, f, bom + b"a\r\nb\r\nc\r\nd", bom + b"A\r\nb\r\nc\r\nd", "a\nb\nc\nD", console_errors,
    )
    page.locator("#stale-dialog [data-choice=merge]").click()
    page.locator("#merge-dialog [data-choice=apply]").click()
    expect(page.locator(TEXT)).to_have_value("A\nb\nc\nD")
    save(page)
    wait_saved(page)
    assert f.read_bytes() == bom + b"A\r\nb\r\nc\r\nD"


def test_deleted_while_open_keeps_buffer(page, server, share, console_errors):
    f = share / "gone.txt"
    f.write_text("v1\n")
    open_app(page, server)
    row_action(page, "gone.txt", "Edit").click()
    editing(page, "v1\n")
    page.locator(TEXT).fill("keep me\n")
    os.remove(f)
    expect(page.locator(STATUS)).to_contain_text("This file was deleted or renamed. Your text is kept")
    expect(page.locator(EDITOR)).to_be_visible()
    console_errors.allow_http_error(412, count=1)
    save(page)
    # Nothing to merge with: today's dialog, without Compare and merge.
    expect(page.locator("#stale-dialog")).to_be_visible()
    expect(page.locator("#stale-dialog [data-choice=merge]")).to_be_hidden()
    page.locator("#stale-dialog [data-choice=overwrite]").click()
    wait_saved(page)
    assert f.read_text() == "keep me\n"


def test_unsaved_changes_prompt(page, server, share):
    (share / "a.md").write_text("# A\n")
    open_app(page, server)
    row_action(page, "a.md", "Edit").click()
    editing(page, "# A\n")

    # No changes: Esc closes straight away.
    page.keyboard.press("Escape")
    expect(page.locator(EDITOR)).to_be_hidden()

    row_action(page, "a.md", "Edit").click()
    editing(page, "# A\n")
    page.locator(TEXT).press("End")
    page.keyboard.type("more")
    page.keyboard.press("Escape")
    confirm = page.locator("#confirm-dialog")
    expect(confirm).to_be_visible()
    expect(page.locator("#confirm-title")).to_have_text("Discard changes?")
    page.click("#confirm-dialog [data-choice=cancel]")
    expect(page.locator(EDITOR)).to_be_visible()
    expect(page.locator(TEXT)).to_have_value("# Amore\n")

    # Leaving the page asks too.
    assert page.evaluate("""() => {
      const e = new Event('beforeunload', { cancelable: true });
      window.dispatchEvent(e);
      return e.defaultPrevented;
    }""")

    page.click("#editor-close")
    page.click("#confirm-ok")
    expect(page.locator(EDITOR)).to_be_hidden()
    assert (share / "a.md").read_text() == "# A\n"
    assert not page.evaluate("""() => {
      const e = new Event('beforeunload', { cancelable: true });
      window.dispatchEvent(e);
      return e.defaultPrevented;
    }""")


def test_read_only_has_no_editor(page, start_server, share):
    (share / "a.txt").write_text("a")
    server = start_server(share, "--read-only")
    open_app(page, server)
    expect(page.locator("#btn-newfile")).to_be_hidden()
    expect(row_action(page, "a.txt", "Download")).to_be_visible()
    expect(row(page, "a.txt").locator("button[title=Edit]")).to_have_count(0)
    row(page, "a.txt").locator(".c-size").click()
    page.keyboard.press("e")
    expect(page.locator(EDITOR)).to_be_hidden()

    modified = page.request.get(server.url + "api/list?path=").json()["entries"][0]["modified"]
    r = page.request.put(
        server.url + f"api/upload?path=a.txt&conflict=overwrite&ifModified={modified}&ifSize=1",
        headers={"X-LanShare": "1"}, data=b"b",
    )
    assert r.status == 403
    assert (share / "a.txt").read_text() == "a"


def test_phone_editor(server, share, make_phone):
    (share / "a.txt").write_text("hello\n")
    phone = make_phone()
    open_app(phone, server)
    row(phone, "a.txt").locator(".more-btn").tap()
    menu = phone.locator("#menu")
    expect(menu.locator("button")).to_have_text(["Open in new tab", "Download", "Select", "Edit", "Rename", "Delete"])
    menu.locator("button", has_text="Edit").tap()
    editing(phone, "hello\n")
    for sel in (TEXT, "#editor-save", "#editor-close"):
        expect(phone.locator(sel)).to_be_in_viewport()
    box = phone.locator(TEXT).bounding_box()
    assert box["height"] > 400 and box["width"] > 340, box
    phone.locator(TEXT).fill("hi\n")
    phone.locator("#editor-save").tap()
    wait_until(lambda: (share / "a.txt").read_text() == "hi\n", message="saved")
