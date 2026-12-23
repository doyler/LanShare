"""Live refresh over SSE: changes on disk and from other clients show up."""

import re
import statistics
import time

from playwright.sync_api import expect

from conftest import MIB, open_app, row, set_visibility, toasts, wait_toast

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
    console_errors.allow_http_error(404)  # the viewer probes for the folders that are gone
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
    console_errors.allow_http_error(404)  # the viewer probes for the folders that are gone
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
    console_errors.allow_http_error(404)  # the viewer probes for the folders that are gone
    (share / "a" / "b" / "c").mkdir(parents=True)
    other = page.context.new_page()
    open_app(other, server, "a/b/c")
    open_app(page, server)

    res = page.request.delete(server.url + "api/item?path=a/b", headers={"X-LanShare": "1"})
    assert res.ok, res.status

    expect(other).to_have_url(server.url + "#/a", timeout=GONE_TIMEOUT)
    other.wait_for_timeout(1_000)
    assert len(_not_available_toasts(other)) == 1, toasts(other)


PAUSE_TIMEOUT = 15_000  # the grace period is a few seconds
IDLE_SAMPLES = 5  # loads of a new tab, before and during the uploads, that the test compares
BUSY_SAMPLES = 3


def _wait_paused(page):
    expect(page.locator("#live")).to_have_attribute("title", re.compile("paused"), timeout=PAUSE_TIMEOUT)


def test_hidden_tabs_do_not_starve_a_new_tab_during_uploads(page, start_server, share, tmp_path):
    """#18: browsers allow 6 connections per host across all tabs. Hidden tabs must let
    go of their SSE connection, or 4 tabs plus 3 uploads leave nothing for a 5th tab."""
    (share / "already-here.txt").write_text("x")
    big = tmp_path / "upload"
    big.mkdir()
    for i in range(3):
        with open(big / f"big{i}.bin", "wb") as f:
            f.truncate(32 * MIB)

    server = start_server(share, throttle=True)
    open_app(page, server)
    # One idle sample is too noisy on a busy machine (#196): use the median of a few.
    idle = [_time_to_list(page.context.new_page(), server, close=True) for _ in range(IDLE_SAMPLES)]
    baseline = statistics.median(idle)
    hidden = []
    for _ in range(3):
        tab = page.context.new_page()
        open_app(tab, server)
        set_visibility(tab, "hidden")
        hidden.append(tab)
    for tab in hidden:
        _wait_paused(tab)

    server.limit_upload(1 * MIB)
    page.set_input_files("#file-input", [big / f"big{i}.bin" for i in range(3)])
    expect(page.locator(".tr-item.uploading")).to_have_count(3)

    # Starved, a 5th tab would wait for an upload to finish (about 30s), and so would
    # every further tab. Compare the best of a few loads with the idle median, because a
    # fresh tab's own load time differs by browser and one slow load is only noise (#196).
    busy = [_time_to_list(page.context.new_page(), server, close=True) for _ in range(BUSY_SAMPLES)]
    elapsed = min(busy)
    assert elapsed < baseline + 1.0, (
        f"a new tab took at best {elapsed:.1f}s to list while 3 files were uploading "
        f"({baseline:.1f}s when idle); loads while uploading: {busy}, idle: {idle}")


def _time_to_list(tab, server, close=False) -> float:
    start = time.monotonic()
    tab.goto(server.url)
    expect(row(tab, "already-here.txt")).to_be_visible(timeout=10_000)
    elapsed = time.monotonic() - start
    if close:
        tab.close()
    return elapsed


def test_hidden_tab_catches_up_when_shown_again(page, server, share):
    """#18: a paused tab reconnects and refreshes as soon as it is visible."""
    open_app(page, server)
    set_visibility(page, "hidden")
    _wait_paused(page)

    (share / "while-hidden.txt").write_text("x")
    page.wait_for_timeout(1_500)
    expect(row(page, "while-hidden.txt")).to_have_count(0)  # no connection, no live update

    set_visibility(page, "visible")
    expect(row(page, "while-hidden.txt")).to_be_visible(timeout=LIVE_TIMEOUT)
    expect(page.locator("#live.on")).to_be_visible()

    (share / "after-visible.txt").write_text("x")
    expect(row(page, "after-visible.txt")).to_be_visible(timeout=LIVE_TIMEOUT)
