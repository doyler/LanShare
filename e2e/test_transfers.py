"""The transfer queue: speed/ETA, cancel, retry, and failures that don't stall it."""

import re

from playwright.sync_api import expect

from conftest import (
    MIB, chromium_only, files_under, open_app, posix_only, throttle_upload, wait_toast, wait_until,
)


@chromium_only
def test_cancel_leaves_no_partial_then_retry(page, server, share, src):
    open_app(page, server)
    cdp = throttle_upload(page, 4 * MIB)
    page.set_input_files("#file-input", [src / "big.bin"])
    item = page.locator(".tr-item.uploading")
    expect(item).to_be_visible()
    stats = page.locator("#tr-stats")
    expect(stats).to_contain_text("/s")
    expect(stats).to_contain_text("left")
    wait_until(lambda: any(f.endswith(".lanshare-partial") for f in files_under(share)),
               message="the partial file to appear")

    item.locator("button[title=Cancel]").click()
    wait_toast(page, r"^0 uploaded, 1 cancelled")
    wait_until(lambda: files_under(share) == [], message="the partial file to be removed")

    cdp.send("Network.emulateNetworkConditions", {
        "offline": False, "latency": 0, "downloadThroughput": -1, "uploadThroughput": -1})
    page.locator(".tr-item.cancelled button[title=Retry]").click()
    wait_toast(page, r"^1 uploaded")
    assert files_under(share) == ["big.bin"]
    assert (share / "big.bin").stat().st_size == 32 * MIB


@posix_only
def test_failure_does_not_stall_queue_and_retry_all(page, server, share, tmp_path, console_errors):
    batch = tmp_path / "upload" / "batch"
    (batch / "ok").mkdir(parents=True)
    (batch / "ok" / "a.txt").write_text("a")
    (batch / "ok" / "b.txt").write_text("b")
    (batch / "locked").mkdir()
    (batch / "locked" / "c.txt").write_text("c")
    locked = share / "batch" / "locked"
    locked.mkdir(parents=True)
    locked.chmod(0o555)
    console_errors.allow(r"status of 403", count=1)
    try:
        open_app(page, server)
        page.set_input_files("#folder-input", batch)
        wait_toast(page, r"^2 uploaded, 1 failed")
        failed = page.locator(".tr-item.failed")
        expect(failed).to_have_count(1)
        expect(failed.locator(".tr-name")).to_have_text("batch/locked/c.txt")
        expect(failed.locator(".tr-error")).to_contain_text(re.compile("permission denied", re.I))
        expect(page.locator("#tr-title")).to_have_text("Uploads finished — 1 failed")
        expect(page.locator("#tr-retry-all")).to_be_visible()
        assert files_under(share / "batch") == ["ok/a.txt", "ok/b.txt"]

        locked.chmod(0o755)
        page.click("#tr-retry-all")
        wait_toast(page, r"^1 uploaded$")
        assert (locked / "c.txt").read_text() == "c"
        expect(page.locator("#tr-retry-all")).to_be_hidden()
        expect(page.locator("#btn-upload")).to_be_enabled()
    finally:
        locked.chmod(0o755)
