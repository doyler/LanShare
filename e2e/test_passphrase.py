"""``--passphrase``: write controls stay hidden until the passphrase is given."""

import re

from playwright.sync_api import expect

from conftest import files_under, open_app, row, wait_toast

PASS = "family pass"
WRITE_BUTTONS = ("#btn-upload", "#btn-upload-folder", "#btn-mkdir", "#btn-newfile", "#btn-delete")


def unlock(page, passphrase):
    page.click("#btn-unlock")
    page.fill("#unlock-input", passphrase)
    page.keyboard.press("Enter")


def test_locked_until_the_passphrase_is_given(page, start_server, share, src):
    (share / "a.txt").write_text("a")
    server = start_server(share, "--passphrase", PASS)
    open_app(page, server)

    # Browsing and downloading are open; writing is hidden and says why.
    for btn in WRITE_BUTTONS:
        expect(page.locator(btn)).to_be_hidden()
    expect(page.locator("#btn-unlock")).to_be_visible()
    expect(page.locator("#footer-space")).to_contain_text("locked")
    expect(page.locator("#btn-download")).to_be_visible()
    expect(row(page, "a.txt")).to_be_visible()
    page.set_input_files("#file-input", [src / "plain.txt"])
    wait_toast(page, re.escape("Unlock to make changes."))
    assert files_under(share) == ["a.txt"]

    # A wrong passphrase keeps it locked and asks again.
    unlock(page, "not it")
    expect(page.locator("#unlock-error")).to_have_text("Wrong passphrase.")
    expect(page.locator("#unlock-dialog")).to_be_visible()
    assert page.evaluate("localStorage.getItem('lanshare.passphrase')") is None

    # The right one unlocks, and writes work.
    page.fill("#unlock-input", PASS)
    page.keyboard.press("Enter")
    expect(page.locator("#unlock-dialog")).to_be_hidden()
    expect(page.locator("#btn-unlock")).to_be_hidden()
    for btn in ("#btn-upload", "#btn-mkdir", "#btn-newfile"):
        expect(page.locator(btn)).to_be_visible()
    page.set_input_files("#file-input", [src / "plain.txt"])
    expect(row(page, "plain.txt")).to_be_visible()
    assert files_under(share) == ["a.txt", "plain.txt"]


def test_unlocked_browser_stays_unlocked_after_a_reload(page, start_server, share):
    server = start_server(share, "--passphrase", PASS)
    open_app(page, server)
    unlock(page, PASS)
    expect(page.locator("#btn-mkdir")).to_be_visible()

    open_app(page, server)
    expect(page.locator("#btn-mkdir")).to_be_visible()
    expect(page.locator("#btn-unlock")).to_be_hidden()
    page.click("#btn-mkdir")
    page.fill("#prompt-input", "made")
    page.keyboard.press("Enter")
    expect(row(page, "made")).to_be_visible()
    assert (share / "made").is_dir()


def test_a_stale_passphrase_locks_the_page_again(page, start_server, share, console_errors):
    server = start_server(share, "--passphrase", PASS)
    open_app(page, server)
    unlock(page, PASS)
    expect(page.locator("#btn-mkdir")).to_be_visible()

    # The server was restarted with another passphrase, say.
    page.evaluate("localStorage.setItem('lanshare.passphrase', 'old one')")
    console_errors.allow_http_error(401)
    page.click("#btn-mkdir")
    page.fill("#prompt-input", "nope")
    page.keyboard.press("Enter")
    wait_toast(page, re.escape("Enter the passphrase to make changes."))
    expect(page.locator("#btn-unlock")).to_be_visible()
    expect(page.locator("#btn-mkdir")).to_be_hidden()
    assert page.evaluate("localStorage.getItem('lanshare.passphrase')") is None
    assert not (share / "nope").exists()


def test_without_a_passphrase_there_is_no_unlock(page, server):
    open_app(page, server)
    expect(page.locator("#btn-unlock")).to_be_hidden()
    expect(page.locator("#btn-mkdir")).to_be_visible()
