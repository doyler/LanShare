"""Regression cases for open frontend bugs from the 2026-11-07 review.

Each case encodes the issue's acceptance criteria and is marked
``xfail(strict=True)``: it is reported as xfailed while the bug exists, and
once a fix makes it pass the run fails (XPASS(strict)) until the fix's PR
removes the marker.
"""

import re

import pytest
from playwright.sync_api import expect

from conftest import (
    JAPANESE, MIB, PERF_SCALE, WEIRD, chromium_only, files_under, open_app, posix_only, row,
    throttle_upload, toasts, wait_js, wait_toast, wait_until,
)


def known_bug(issue: str, what: str):
    return pytest.mark.xfail(strict=True, reason=f"{issue}: {what} (remove this marker when fixed)")


# ------------------------------------------------------------------ #13 L8


@known_bug("#13 L8", "shift-click does nothing after changing folders")
def test_l8_shift_click_after_changing_folder(page, server, share):
    (share / "A").mkdir()
    (share / "A" / "a1.txt").write_text("a")
    (share / "B").mkdir()
    (share / "B" / "b1.txt").write_text("b")
    (share / "B" / "b2.txt").write_text("b")
    open_app(page, server, "A")
    row(page, "a1.txt").locator("input[type=checkbox]").check()
    expect(page.locator("#selection-info")).to_have_text("1 selected")

    page.evaluate("location.hash = '#/B'")
    expect(row(page, "b1.txt")).to_be_visible()
    expect(page.locator("#selection-info")).to_have_text("")
    row(page, "b2.txt").locator("input[type=checkbox]").click(modifiers=["Shift"])
    expect(row(page, "b2.txt").locator("input[type=checkbox]")).to_be_checked(timeout=2_000)
    expect(page.locator("#selection-info")).to_have_text("1 selected")


# ------------------------------------------------------------------ #11 L6


@chromium_only
@known_bug("#11 L6", "a batch enqueued while the previous one finishes gets no session")
def test_l6_overlapping_batches_each_get_speed_and_summary(page, server, share, src, tmp_path):
    first = tmp_path / "first.txt"
    first.write_text("first")
    open_app(page, server)

    # Batch 1: hold its PUT so it is still running when batch 2 starts.
    held_put = []
    put_pattern = re.compile(r"/api/upload\?path=first\.txt")
    page.route(put_pattern, lambda route: held_put.append(route))
    page.set_input_files("#file-input", [first])
    wait_until(lambda: held_put, page=page, message="batch 1's upload request")

    # Batch 2: hold its /api/exists pre-check, then let batch 1 finish meanwhile.
    held_exists = []
    page.route("**/api/exists", lambda route: held_exists.append(route))
    throttle_upload(page, 4 * MIB)
    page.set_input_files("#file-input", [src / "big.bin"])
    wait_until(lambda: held_exists, page=page, message="batch 2's pre-check")
    held_put[0].continue_()
    wait_toast(page, r"^1 uploaded")
    held_exists[0].continue_()
    page.unroute(put_pattern)
    page.unroute("**/api/exists")

    # Batch 2 must have its own session: live speed, then one summary toast.
    expect(page.locator("#tr-stats")).to_contain_text("/s", timeout=5_000)
    page.wait_for_function(
        "window.__toasts.filter((t) => /\\d+ uploaded/.test(t.text)).length >= 2", timeout=30_000)
    page.wait_for_timeout(500)
    summaries = [t["text"] for t in toasts(page) if re.search(r"\d+ uploaded", t["text"])]
    assert len(summaries) == 2, summaries
    assert (share / "big.bin").stat().st_size == 32 * MIB


# ------------------------------------------------------------------ #15 L10


@posix_only
@known_bug("#15 L10", "an all-failed batch reads '0 B of 0 B · 100%'")
def test_l10_all_failed_batch_stats(page, server, share, src, console_errors):
    locked = share / "locked"
    locked.mkdir()
    locked.chmod(0o555)
    console_errors.allow(r"status of 403")
    try:
        open_app(page, server, "locked")
        page.set_input_files("#file-input", [src / WEIRD, src / JAPANESE, src / "plain.txt"])
        wait_toast(page, r"^0 uploaded, 3 failed")
        stats = page.locator("#tr-stats").inner_text()
        assert "3 failed" in stats, stats
        assert "100%" not in stats, stats
    finally:
        locked.chmod(0o755)


@known_bug("#15 L10", "--max-upload is not checked before sending")
def test_l10_oversize_file_fails_without_sending(page, start_server, share, src, console_errors):
    server = start_server(share, "--max-upload", "1M")
    console_errors.allow(r"status of 413")  # today's server-side rejection
    puts = []
    page.on("request", lambda r: puts.append(r.url) if r.method == "PUT" else None)
    open_app(page, server)
    page.set_input_files("#file-input", [src / "two-mib.bin"])
    err = page.locator(".tr-item.failed .tr-error")
    expect(err).to_contain_text("upload limit", timeout=3_000)
    assert puts == [], puts
    assert files_under(share) == []


# ------------------------------------------------------------------- #5 M4

BIG = 10_000

SETTLE = "() => new Promise((r) => requestAnimationFrame(() => setTimeout(r)))"

MEASURE = {
    # Navigation from the root until the new folder's rows are painted.
    "navigate": """async () => {
        const rows = document.getElementById('rows');
        const t0 = performance.now();
        location.hash = '#/big';
        await new Promise((resolve) => {
            const check = () => (rows.querySelector('tr[data-name="f1.txt"]') ? resolve() : requestAnimationFrame(check));
            check();
        });
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r)));
        return performance.now() - t0;
    }""",
    "sort": """async () => {
        const t0 = performance.now();
        document.querySelector('button.sort[data-sort=size]').click();
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r)));
        return performance.now() - t0;
    }""",
    # Includes the filter's input debounce, as the budget does.
    "filter": """async () => {
        const f = document.getElementById('filter');
        const rows = document.getElementById('rows');
        const t0 = performance.now();
        f.value = 'f999';
        f.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((resolve) => {
            const check = () => (rows.querySelectorAll('tr[data-name]').length === 11 ? resolve() : setTimeout(check, 1));
            check();
        });
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r)));
        return performance.now() - t0;
    }""",
    "select_all": """async () => {
        const t0 = performance.now();
        document.getElementById('select-all').click();
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r)));
        return performance.now() - t0;
    }""",
}

BUDGET_MS = {"navigate": 500, "sort": 200, "filter": 100, "select_all": 100}


@pytest.fixture
def big_folder(share):
    d = share / "big"
    d.mkdir()
    for i in range(1, BIG + 1):
        (d / f"f{i}.txt").touch()
    return d


def open_big(page, server):
    page.goto(server.url + "#/big")
    wait_js(page, LISTED)


# "The 10k listing is rendered and live updates are on."
LISTED = ("document.getElementById('live').classList.contains('on')"
          " && document.querySelector('#rows tr')?.dataset.name === 'f1.txt'")


def test_m4_big_folder_lists_and_sorts(page, server, big_folder):
    """No budget: the 10k folder must simply work (keeps the perf cases honest)."""
    open_big(page, server)
    assert page.locator("#footer-count").inner_text() == "0 folders, 10000 files (0 B)"
    page.click("button.sort[data-sort=name]")
    wait_js(page, f"document.querySelector('#rows tr')?.dataset.name === 'f{BIG}.txt'")
    page.fill("#filter", "f999")
    wait_js(page, "document.querySelectorAll('#rows tr[data-name]').length === 11")


@pytest.mark.perf
@known_bug("#5 M4", "a 10,000-entry folder takes seconds to render, sort and filter")
def test_m4_perf_budgets(page, server, big_folder):
    """All four budgets from #5, measured in-page on one 10k listing."""
    open_app(page, server)
    took = {"navigate": page.evaluate(MEASURE["navigate"])}
    wait_js(page, LISTED)
    page.evaluate(SETTLE)
    # select_all before filter: it should act on all 10,000 rows.
    for metric in ("sort", "select_all", "filter"):
        took[metric] = page.evaluate(MEASURE[metric])
        page.evaluate(SETTLE)
    over = {m: f"{t:.0f} ms > {BUDGET_MS[m] * PERF_SCALE:.0f} ms"
            for m, t in took.items() if t > BUDGET_MS[m] * PERF_SCALE}
    assert not over, f"over budget: {over} (all: { {m: round(t) for m, t in took.items()} })"
