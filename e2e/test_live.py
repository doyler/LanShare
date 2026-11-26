"""Live refresh over SSE: changes on disk and from other clients show up."""

from playwright.sync_api import expect

from conftest import open_app, row, wait_toast

LIVE_TIMEOUT = 5_000  # the README promises "within about a second"


def test_live_refresh_in_subfolder(page, server, share, src):
    (share / "My Folder").mkdir()
    other = page.context.new_page()
    open_app(other, server, "My%20Folder")
    expect(other.locator("#empty")).to_be_visible()

    (share / "My Folder" / "from-disk.txt").write_text("external change")
    expect(row(other, "from-disk.txt")).to_be_visible(timeout=LIVE_TIMEOUT)

    open_app(page, server, "My%20Folder")
    page.set_input_files("#file-input", [src / "plain.txt"])
    wait_toast(page, r"^1 uploaded")
    expect(row(other, "plain.txt")).to_be_visible(timeout=LIVE_TIMEOUT)


def test_live_refresh_in_root(page, server, share):
    open_app(page, server)
    expect(page.locator("#live")).to_have_attribute("title", "Live updates: connected")
    (share / "root-external.txt").write_text("x")
    expect(row(page, "root-external.txt")).to_be_visible(timeout=LIVE_TIMEOUT)
    (share / "root-external.txt").unlink()
    expect(row(page, "root-external.txt")).to_have_count(0, timeout=LIVE_TIMEOUT)
