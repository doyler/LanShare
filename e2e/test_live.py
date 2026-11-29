"""Live refresh over SSE: changes on disk and from other clients show up."""

from playwright.sync_api import expect

from conftest import open_app, row, toasts, wait_toast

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


GONE_TIMEOUT = 2_000  # the viewer must be moved "within about 2 s"


def _not_available_toasts(page):
    return [t for t in toasts(page) if "not available" in t["text"]]


def test_viewer_in_deleted_folder_goes_straight_to_the_nearest_ancestor(page, server, share, console_errors):
    """#12: deleting `a` moves a viewer of `a/b` home, with one toast."""
    console_errors.allow(r"status of 404")  # the viewer probes for the folders that are gone
    (share / "a" / "b").mkdir(parents=True)
    other = page.context.new_page()
    open_app(other, server, "a/b")
    open_app(page, server)

    res = page.request.delete(server.url + "api/item?path=a", headers={"X-LanShare": "1"})
    assert res.ok, res.status

    expect(other).to_have_url(server.url + "#/", timeout=GONE_TIMEOUT)
    other.wait_for_timeout(1_000)  # a second, stray toast would show up by now
    assert len(_not_available_toasts(other)) == 1, toasts(other)


def test_viewer_in_renamed_folder_lands_in_the_nearest_existing_ancestor(page, server, share, console_errors):
    """#12: renaming `a` moves a viewer of `a/b/c` to the root, with one toast."""
    console_errors.allow(r"status of 404")  # the viewer probes for the folders that are gone
    (share / "a" / "b" / "c").mkdir(parents=True)
    other = page.context.new_page()
    open_app(other, server, "a/b/c")
    open_app(page, server)

    res = page.request.post(
        server.url + "api/rename", data={"from": "a", "to": "x"}, headers={"X-LanShare": "1"})
    assert res.ok, res.status

    expect(other).to_have_url(server.url + "#/", timeout=GONE_TIMEOUT)
    other.wait_for_timeout(1_000)
    assert len(_not_available_toasts(other)) == 1, toasts(other)


def test_viewer_stops_at_the_deepest_folder_that_still_exists(page, server, share, console_errors):
    """#12: deleting `a/b` leaves a viewer of `a/b/c` in `a`, not at the root."""
    console_errors.allow(r"status of 404")  # the viewer probes for the folders that are gone
    (share / "a" / "b" / "c").mkdir(parents=True)
    other = page.context.new_page()
    open_app(other, server, "a/b/c")
    open_app(page, server)

    res = page.request.delete(server.url + "api/item?path=a/b", headers={"X-LanShare": "1"})
    assert res.ok, res.status

    expect(other).to_have_url(server.url + "#/a", timeout=GONE_TIMEOUT)
    other.wait_for_timeout(1_000)
    assert len(_not_available_toasts(other)) == 1, toasts(other)
