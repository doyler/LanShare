"""Regression cases for fixed frontend bugs, one section per issue.

Each case encodes the issue's acceptance criteria and runs as a plain test.

A new open UI bug gets a case here marked with ``known_bug(issue, what)``,
which is ``xfail(strict=True)``: it is reported as xfailed while the bug
exists. ``e2e/pytest.ini`` sets ``xfail_strict = true``, so once a fix makes
the case pass the run fails (XPASS(strict)) until the fix's PR removes the
marker.
"""

import re
import time

import pytest
from axe_playwright_python.sync_playwright import Axe
from playwright.sync_api import expect

from conftest import (
    CDP_DRAG, JAPANESE, MIB, NEEDS_HIDDEN_IN_PICK, PERF_SCALE, TREE_FILES, WEIRD, files_under, only_in,
    open_app, posix_only, row, row_action, toasts, wait_js, wait_toast, wait_until,
)
from test_drop import drop_from_os


def known_bug(issue: str, what: str):
    return pytest.mark.xfail(strict=True, reason=f"{issue}: {what} (remove this marker when fixed)")


# ------------------------------------------------------------------ #13 L8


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


def test_l8_shift_click_with_anchor_filtered_out(page, server, share):
    for name in ("a.txt", "b.txt", "c.txt"):
        (share / name).write_text("x")
    open_app(page, server)
    row(page, "a.txt").locator("input[type=checkbox]").check()  # anchor
    page.fill("#filter", "c")
    expect(row(page, "a.txt")).to_have_count(0)
    row(page, "c.txt").locator("input[type=checkbox]").click(modifiers=["Shift"])
    expect(row(page, "c.txt").locator("input[type=checkbox]")).to_be_checked(timeout=2_000)


# ------------------------------------------------------------------ #11 L6


def test_l6_overlapping_batches_each_get_speed_and_summary(page, start_server, share, src, tmp_path):
    first = tmp_path / "first.txt"
    first.write_text("first")
    server = start_server(share, throttle=True)
    open_app(page, server)

    # Hold only the first matching request; later ones pass through. The routes
    # stay registered for the whole test: unregistering one while batch 2's
    # `big.bin` PUT is being sent can leave that PUT stuck (#194).
    def hold_first(held):
        return lambda route: route.continue_() if held else held.append(route)

    # Batch 1: hold its PUT so it is still running when batch 2 starts.
    held_put = []
    page.route(re.compile(r"/api/upload\?path=first\.txt"), hold_first(held_put))
    page.set_input_files("#file-input", [first])
    wait_until(lambda: held_put, page=page, message="batch 1's upload request")

    # Batch 2: hold its /api/exists pre-check, then let batch 1 finish meanwhile.
    held_exists = []
    page.route("**/api/exists", hold_first(held_exists))
    server.limit_upload(4 * MIB)
    page.set_input_files("#file-input", [src / "big.bin"])
    wait_until(lambda: held_exists, page=page, message="batch 2's pre-check")
    held_put[0].continue_()
    wait_toast(page, r"^1 uploaded")
    held_exists[0].continue_()

    # Batch 2 must have its own session: live speed, then one summary toast.
    expect(page.locator("#tr-stats")).to_contain_text("/s", timeout=5_000)
    page.wait_for_function(
        "() => window.__toasts.filter((t) => /\\d+ uploaded/.test(t.text)).length >= 2", timeout=30_000)
    page.wait_for_timeout(500)
    summaries = [t["text"] for t in toasts(page) if re.search(r"\d+ uploaded", t["text"])]
    assert len(summaries) == 2, summaries
    assert (share / "big.bin").stat().st_size == 32 * MIB


# ------------------------------------------------------------------ #15 L10


@posix_only
def test_l10_all_failed_batch_stats(page, server, share, src, console_errors):
    locked = share / "locked"
    locked.mkdir()
    locked.chmod(0o555)
    console_errors.allow_http_error(403)
    try:
        open_app(page, server, "locked")
        page.set_input_files("#file-input", [src / WEIRD, src / JAPANESE, src / "plain.txt"])
        wait_toast(page, r"^0 uploaded, 3 failed")
        stats = page.locator("#tr-stats").inner_text()
        assert "3 failed" in stats, stats
        assert "100%" not in stats, stats
    finally:
        locked.chmod(0o755)


def test_l10_oversize_file_fails_without_sending(page, start_server, share, src, console_errors):
    server = start_server(share, "--max-upload", "1M")
    puts = []
    page.on("request", lambda r: puts.append(r.url) if r.method == "PUT" else None)
    open_app(page, server)
    page.set_input_files("#file-input", [src / "two-mib.bin"])
    err = page.locator(".tr-item.failed .tr-error")
    expect(err).to_contain_text("upload limit", timeout=3_000)
    assert puts == [], puts
    assert files_under(share) == []


def test_l10_mixed_batch_stats(page, start_server, share, src):
    server = start_server(share, "--max-upload", "1M")
    puts = []
    page.on("request", lambda r: puts.append(r.url) if r.method == "PUT" else None)
    open_app(page, server)
    page.set_input_files("#file-input", [src / "two-mib.bin", src / "plain.txt"])
    wait_toast(page, r"^1 uploaded, 1 failed")
    expect(page.locator(".tr-item.failed .tr-error")).to_contain_text("upload limit")
    stats = page.locator("#tr-stats").inner_text()
    assert "1 of 2 files" in stats and "1 failed" in stats, stats
    assert "%" not in stats, stats
    assert len(puts) == 1 and "plain.txt" in puts[0], puts
    assert files_under(share) == ["plain.txt"]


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


# Visible area of the table body: below the sticky header, inside the scroller.
IN_VIEW = """(name) => {
    const tr = [...document.querySelectorAll('#rows tr[data-name]')].find((r) => r.dataset.name === name);
    if (!tr) return false;
    const main = document.getElementById('main').getBoundingClientRect();
    const head = document.querySelector('#files thead').getBoundingClientRect();
    const r = tr.getBoundingClientRect();
    return r.top >= head.bottom - 1 && r.bottom <= main.bottom + 1;
}"""

SCROLL_BOTTOM = "() => { const m = document.getElementById('main'); m.scrollTop = m.scrollHeight; }"


def test_m4_unchanged_live_refresh_rebuilds_nothing(page, server, big_folder):
    """#5: an SSE-driven refresh of an unchanged 10k listing costs <= 50 ms and touches no rows."""
    open_big(page, server)
    page.evaluate(SETTLE)
    # Time only the app's own work after the listing response arrived (the fetch is the server's ~94 ms).
    page.evaluate("""() => {
        window.__rowMutations = 0;
        new MutationObserver((m) => { window.__rowMutations += m.length; })
            .observe(document.getElementById('rows'), { childList: true, subtree: true, attributes: true });
        const orig = window.fetch;
        window.fetch = async (...args) => {
            const res = await orig(...args);
            if (String(args[0]).startsWith('/api/list')) window.__afterFetch = performance.now();
            return res;
        };
    }""")
    cost = page.evaluate("""async () => {
        document.getElementById('btn-refresh').click();
        while (!window.__afterFetch) await new Promise((r) => setTimeout(r, 1));
        // Parsing, diffing and rendering are queued before this frame callback.
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r)));
        return performance.now() - window.__afterFetch;
    }""")
    page.evaluate(SETTLE)
    assert page.evaluate("window.__rowMutations") == 0, "an unchanged refresh touched the rows"
    assert cost <= 50 * PERF_SCALE, f"unchanged refresh took {cost:.0f} ms"


def test_m4_live_refresh_with_a_change_keeps_working(page, server, share, big_folder):
    """A real change in the 10k folder shows up and keeps the cursor and selection."""
    open_big(page, server)
    row(page, "f2.txt").locator("input[type=checkbox]").check()
    (big_folder / "f0.txt").write_text("new")
    wait_js(page, "document.querySelector('#rows tr[data-name]')?.dataset.name === 'f0.txt'", timeout=20)
    assert page.locator("#footer-count").inner_text() == "0 folders, 10001 files (3 B)"
    assert page.locator("#selection-info").inner_text() == "1 selected"
    assert row(page, "f2.txt").locator("input[type=checkbox]").is_checked()


def test_m4_virtualized_list_behaves_like_a_full_one(page, server, big_folder):
    """#5: only visible rows exist, yet keyboard, selection and scrolling cover all 10,000."""
    open_big(page, server)
    in_dom = page.evaluate("document.querySelectorAll('#rows tr[data-name]').length")
    assert 0 < in_dom < 200, in_dom
    # The scroll height is that of the whole list (header + 10,000 rows).
    row_h = page.evaluate("document.querySelector('#rows tr[data-name]').getBoundingClientRect().height")
    total = page.evaluate("document.getElementById('files').getBoundingClientRect().height")
    assert abs(total - (38 + BIG * row_h)) < 50, (total, row_h)

    # Keyboard: the cursor moves past the rendered window and stays in view.
    page.click("body", position={"x": 2, "y": 2})
    for _ in range(80):
        page.keyboard.press("ArrowDown")
    assert page.evaluate("document.querySelector('#rows tr.cursor')?.dataset.name") == "f80.txt"
    wait_js(page, f"({IN_VIEW})('f80.txt')")
    page.keyboard.press("Space")
    assert page.locator("#selection-info").inner_text() == "1 selected"
    assert row(page, "f80.txt").locator("input[type=checkbox]").is_checked()

    # Shift-range across a scroll jump to the very end.
    page.evaluate(SCROLL_BOTTOM)
    wait_js(page, f"({IN_VIEW})('f{BIG}.txt')")
    row(page, f"f{BIG}.txt").locator("input[type=checkbox]").click(modifiers=["Shift"])
    assert page.locator("#selection-info").inner_text() == f"{BIG - 80 + 1} selected"

    # Select all, then clear again.
    page.click("#select-all")
    assert page.locator("#selection-info").inner_text() == f"{BIG} selected"
    assert row(page, f"f{BIG}.txt").locator("input[type=checkbox]").is_checked()
    page.click("#select-all")
    assert page.locator("#selection-info").inner_text() == ""

    # A filter shows its few matches at the top, even from a scrolled-down list.
    page.evaluate(SCROLL_BOTTOM)
    page.fill("#filter", "f999")
    wait_js(page, "document.querySelectorAll('#rows tr[data-name]').length === 11")
    assert page.evaluate("document.getElementById('main').scrollTop") == 0
    assert page.evaluate("document.querySelectorAll('#rows tr:not([data-name])').length") == 0
    page.fill("#filter", "no-such-file")
    expect(page.locator("#empty-title")).to_have_text("No matches")


@pytest.mark.perf
def test_m4_folder_upload_into_big_folder_is_not_slower(page, server, share, src, big_folder):
    """#5: uploading a folder into the 10k folder takes about as long as into an empty one."""
    (share / "empty").mkdir()

    def upload_into(folder: str) -> float:
        open_app(page, server, folder)
        started = time.monotonic()
        page.set_input_files("#folder-input", src / "tree")
        wait_toast(page, rf"^{TREE_FILES} uploaded", timeout=120_000)
        return time.monotonic() - started

    into_empty = upload_into("empty")
    into_big = upload_into("big")
    assert into_big <= (into_empty * 1.5 + 1) * PERF_SCALE, (
        f"{TREE_FILES} files took {into_big:.1f}s into the 10k folder vs {into_empty:.1f}s into an empty one")


# ----------------------------------------------------------------- #17 L12


def test_l12_cursor_moves_real_focus_and_aria_selected(page, server, share):
    for name in ("a.txt", "b.txt", "c.txt"):
        (share / name).write_text(name)
    open_app(page, server)
    expect(row(page, "a.txt")).to_be_visible()
    stops = page.locator("#rows tr[tabindex='0']")
    expect(stops).to_have_count(1)  # reachable with Tab before any key press

    page.keyboard.press("ArrowDown")
    expect(row(page, "a.txt")).to_be_focused()
    page.keyboard.press("ArrowDown")
    expect(row(page, "b.txt")).to_be_focused()
    expect(stops).to_have_count(1)
    expect(row(page, "b.txt")).to_have_attribute("tabindex", "0")
    expect(row(page, "a.txt")).to_have_attribute("tabindex", "-1")

    page.keyboard.press("Space")
    expect(row(page, "b.txt")).to_have_attribute("aria-selected", "true")
    expect(row(page, "a.txt")).to_have_attribute("aria-selected", "false")
    page.keyboard.press("ArrowUp")
    expect(row(page, "a.txt")).to_be_focused()
    expect(row(page, "b.txt")).to_have_attribute("aria-selected", "true")

    # A live refresh that changes the row list must not throw focus away.
    (share / "d.txt").write_text("d")
    expect(row(page, "d.txt")).to_be_visible()
    expect(row(page, "a.txt")).to_be_focused()

    page.keyboard.press("Escape")
    expect(row(page, "b.txt")).to_have_attribute("aria-selected", "false")


def test_l12_batch_start_and_finish_are_announced_once(page, start_server, share, src):
    server = start_server(share, throttle=True)
    open_app(page, server)
    page.evaluate("""() => {
        window.__live = [];
        new MutationObserver(() => {
            const text = document.getElementById('tr-live').textContent;
            if (text) window.__live.push(text);
        }).observe(document.getElementById('tr-live'), { childList: true, characterData: true, subtree: true });
    }""")
    live = page.locator("#tr-live")
    expect(live).to_have_attribute("aria-live", "polite")
    assert page.evaluate("!document.getElementById('transfers').closest('[aria-live]')"), (
        "the transfer panel itself must not be a live region: progress would be read out")

    server.limit_upload(4 * MIB)
    page.set_input_files("#file-input", [src / "big.bin"])
    expect(live).to_have_text("Uploading 1 file")
    expect(page.locator("#tr-stats")).to_contain_text("/s")
    page.wait_for_timeout(1_500)  # several progress ticks
    assert page.evaluate("window.__live") == ["Uploading 1 file"]

    page.locator(".tr-item.uploading button[title=Cancel]").click()
    expect(live).to_have_text("0 uploaded, 1 cancelled")
    assert page.evaluate("window.__live") == ["Uploading 1 file", "0 uploaded, 1 cancelled"]
    # The visual toast stays, but is hidden from assistive tech: the region already said it.
    toast = page.locator(".toast", has_text="0 uploaded, 1 cancelled")
    expect(toast).to_have_attribute("aria-hidden", "true")


def test_l12_reduced_motion_disables_transitions_and_animations(server, share, src, make_context):
    page = make_context(reduced_motion="reduce").new_page()
    open_app(page, server)
    page.set_input_files("#file-input", [src / "plain.txt"])
    toast = page.locator(".toast").first
    expect(toast).to_be_visible()
    assert toast.evaluate("t => getComputedStyle(t).animationName") == "none"
    assert page.evaluate("getComputedStyle(document.getElementById('tr-bar')).transitionDuration") == "0s"
    assert page.evaluate("getComputedStyle(document.querySelector('.btn')).transitionDuration") == "0s"

    default = make_context(reduced_motion="no-preference").new_page()
    open_app(default, server)
    assert default.evaluate("getComputedStyle(document.getElementById('tr-bar')).transitionDuration") != "0s"


def serious_violations(page) -> list[str]:
    # Let transitions and animations finish first: a button that was just enabled
    # fades in from opacity .45 and a toast fades in with `toast-in`, and axe
    # would measure their contrast halfway. The progress bar's width transition
    # is restarted by every tick, so it never settles during an upload (waiting
    # for it would wait for the upload to finish) and doesn't affect contrast.
    page.wait_for_function(
        "() => !document.getAnimations().some((a) => "
        "(a instanceof CSSTransition || a instanceof CSSAnimation) && a.playState === 'running' "
        "&& a.transitionProperty !== 'width')")
    results = Axe().run(page, options={"resultTypes": ["violations"]})
    return [
        f"{v['id']} ({v['impact']}): {v['help']} -> {[n['target'] for n in v['nodes']][:3]}"
        for v in results.response["violations"]
        if v["impact"] in ("serious", "critical")
    ]


def test_l12_axe_finds_no_serious_violations(start_server, share, src, make_context):
    (share / "folder").mkdir()
    for name in ("a.txt", "b.txt"):
        (share / name).write_text(name)
    server = start_server(share, throttle=True)
    # axe is injected as a script, which the app's CSP would block.
    page = make_context(bypass_csp=True).new_page()
    open_app(page, server)
    expect(row(page, "a.txt")).to_be_visible()
    page.keyboard.press("ArrowDown")
    page.keyboard.press("Space")
    assert serious_violations(page) == [], "main view"

    page.keyboard.press("Delete")
    expect(page.locator("#confirm-dialog")).to_be_visible()
    assert serious_violations(page) == [], "confirm dialog"
    page.locator("#confirm-dialog [data-choice=cancel]").click()
    expect(page.locator("#confirm-dialog")).to_be_hidden()

    server.limit_upload(4 * MIB)
    page.set_input_files("#file-input", [src / "big.bin"])
    expect(page.locator(".tr-item.uploading")).to_be_visible()
    expect(page.locator("#tr-stats")).to_contain_text("/s")
    assert serious_violations(page) == [], "transfer panel"
    page.locator(".tr-item.uploading button[title=Cancel]").click()


# ------------------------------------------------------------------ #187


def test_dark_status_fills_meet_contrast(start_server, share, make_context, console_errors):
    # Text on the filled toasts and buttons: white on the light dark-theme --ok,
    # --danger and --accent is under 4.5:1. The variables are also used as text,
    # so the fix is the text colour on the fill.
    console_errors.allow_http_error(409, count=1)  # the rename onto a taken name
    (share / "a.txt").write_text("a")
    (share / "b.txt").write_text("b")
    server = start_server(share)
    page = make_context(color_scheme="dark", bypass_csp=True).new_page()
    open_app(page, server)

    def rename(old: str, new: str) -> None:
        row_action(page, old, "Rename").click()
        page.fill("#prompt-input", new)
        page.click("#prompt-ok")

    rename("a.txt", "c.txt")
    wait_toast(page, "^Renamed to “c.txt”")
    expect(page.locator(".toast.success")).to_be_visible()
    assert serious_violations(page) == [], "success toast"

    rename("c.txt", "b.txt")
    wait_toast(page, "^Rename failed")
    expect(page.locator(".toast.error")).to_be_visible()
    assert serious_violations(page) == [], "error toast"

    row_action(page, "b.txt", "Delete").click()
    expect(page.locator("#confirm-dialog")).to_be_visible()
    assert serious_violations(page) == [], "danger-solid button"


# ------------------------------------------------------------------ #169


def test_l12_silent_toast_holds_no_focusable_element(start_server, share, src, make_context):
    (share / "a.txt").write_text("a")
    server = start_server(share)
    page = make_context(bypass_csp=True).new_page()
    open_app(page, server)

    # A finished batch always leaves the silent summary toast on screen.
    page.set_input_files("#file-input", [src / "plain.txt"])
    silent = page.locator(".toast[aria-hidden=true]", has_text="1 uploaded")
    expect(silent).to_be_visible()
    assert silent.locator("button, [tabindex]").count() == 0, "a hidden toast must not hold a control"
    assert serious_violations(page) == []

    # A toast that is announced keeps a Dismiss button the keyboard can reach.
    row(page, "a.txt").locator("input[type=checkbox]").check()
    page.keyboard.press("Delete")
    page.locator("#confirm-dialog [data-choice=ok]").click()
    live = page.locator(".toast[role=status]", has_text="Deleted")
    expect(live).to_be_visible()
    dismiss = live.get_by_role("button", name="Dismiss")
    expect(dismiss).to_have_count(1)
    assert dismiss.get_attribute("tabindex") is None


# ---------------------------------------------------------------------- #114


def two_folders(share):
    for d in ("A", "B"):
        (share / d).mkdir()
        (share / d / "x.txt").write_text(d)
    return share / "A", share / "B"


def switch_folder(page, name):
    """What a hash change or the SSE `gone` event does while a dialog is open."""
    page.evaluate(f"location.hash = '#/{name}'")
    expect(page).to_have_title(f"{name} — LanShare")
    expect(page.locator("#live.on")).to_be_visible()


def test_114_delete_acts_on_the_folder_it_was_asked_in(page, server, share):
    a, b = two_folders(share)
    open_app(page, server, "A")
    row_action(page, "x.txt", "Delete").click()
    expect(page.locator("#confirm-dialog")).to_be_visible()
    switch_folder(page, "B")
    page.click("#confirm-ok")
    wait_toast(page, r"^Deleted “x\.txt”")
    assert not (a / "x.txt").exists()
    assert (b / "x.txt").read_text() == "B"


def test_114_delete_folder_acts_on_the_folder_it_was_asked_in(page, server, share):
    a, b = two_folders(share)
    (a / "sub").mkdir()
    (b / "sub").mkdir()
    open_app(page, server, "A")
    # The /api/count await comes before the dialog; hold it so the change lands inside it.
    held = []
    page.route("**/api/count*", lambda route: held.append(route))
    row_action(page, "sub", "Delete").click()
    wait_until(lambda: held, page=page, message="the /api/count request")
    switch_folder(page, "B")
    held[0].continue_()
    page.unroute("**/api/count*")
    expect(page.locator("#confirm-dialog")).to_be_visible()
    page.click("#confirm-ok")
    wait_toast(page, r"^Deleted “sub”")
    assert not (a / "sub").exists()
    assert (b / "sub").is_dir()


def test_114_rename_acts_on_the_folder_it_was_asked_in(page, server, share):
    a, b = two_folders(share)
    open_app(page, server, "A")
    row_action(page, "x.txt", "Rename").click()
    expect(page.locator("#prompt-dialog")).to_be_visible()
    switch_folder(page, "B")
    page.fill("#prompt-input", "y.txt")
    page.click("#prompt-ok")
    wait_toast(page, r"^Renamed to “y\.txt”")
    assert (a / "y.txt").read_text() == "A" and not (a / "x.txt").exists()
    assert (b / "x.txt").read_text() == "B" and not (b / "y.txt").exists()
    expect(row(page, "x.txt")).to_be_visible()  # B's listing is untouched


def test_114_new_folder_is_created_in_the_folder_it_was_asked_in(page, server, share):
    a, b = two_folders(share)
    open_app(page, server, "A")
    page.click("#btn-mkdir")
    expect(page.locator("#prompt-dialog")).to_be_visible()
    switch_folder(page, "B")
    page.fill("#prompt-input", "made")
    page.click("#prompt-ok")
    wait_until(lambda: (a / "made").is_dir(), page=page, message="the new folder in A")
    assert not (b / "made").exists()


def test_114_row_menu_closes_when_the_folder_changes(server, share, make_phone):
    a, b = two_folders(share)
    phone = make_phone()
    open_app(phone, server, "A")
    row(phone, "x.txt").locator(".more-btn").tap()
    menu = phone.locator("#menu")
    expect(menu).to_be_visible()
    switch_folder(phone, "B")
    expect(menu).to_be_hidden()
    assert (a / "x.txt").exists() and (b / "x.txt").exists()


# ------------------------------------------------------------------ #140


def test_140_new_file_is_created_in_the_folder_it_was_asked_in(page, server, share):
    a, b = two_folders(share)
    open_app(page, server, "A")
    page.click("#btn-newfile")
    expect(page.locator("#prompt-dialog")).to_be_visible()
    switch_folder(page, "B")
    page.fill("#prompt-input", "new.txt")
    page.keyboard.press("Enter")
    expect(page.locator("#editor-dialog")).to_be_visible()
    page.keyboard.type("hello")
    page.locator("#editor-text").press("ControlOrMeta+s")
    expect(page.locator("#editor-status")).to_have_text(re.compile(r"^Saved at "))
    assert (a / "new.txt").read_text() == "hello"
    assert not (b / "new.txt").exists()


def test_140_edit_does_not_move_the_cursor_into_another_folder(page, server, share):
    a, b = two_folders(share)
    open_app(page, server, "A")
    # Hold the editor's listing of A so the change lands while the file loads.
    held = []

    def hold_first_listing_of_a(route):
        if not held and "path=A" in route.request.url:
            held.append(route)
        else:
            route.continue_()

    page.route("**/api/list*", hold_first_listing_of_a)
    row_action(page, "x.txt", "Edit").click()
    wait_until(lambda: held, page=page, message="the editor's /api/list request")
    switch_folder(page, "B")
    held[0].continue_()
    page.unroute("**/api/list*")
    expect(page.locator("#editor-dialog")).to_be_visible()
    expect(page.locator("#editor-text")).to_have_value("A")  # still A's file
    page.click("#editor-close")
    expect(page.locator("#editor-dialog")).to_be_hidden()
    # Closing hands focus back to the cursor row; B has none.
    expect(row(page, "x.txt")).not_to_be_focused()
    expect(row(page, "x.txt")).not_to_have_class(re.compile(r"\bcursor\b"))


# ------------------------------------------------------------------ #143


def make_files_named_like_ignored(dest):
    """``keep.txt``, two *files* named like ignored folders, and one real ``node_modules`` folder."""
    for rel, text in {
        "keep.txt": "k",
        "a/node_modules": "a file, not a folder",
        "sub/.git": "gitdir: ../.git/modules/sub",
        "b/node_modules/dep.js": "d",
    }.items():
        f = dest / rel
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(text)
    return dest


KEPT_143 = ["a/node_modules", "keep.txt", "sub/.git"]
SUMMARY_143 = r"^3 uploaded, 1 ignored \(node_modules\)$"


@only_in("chromium", reason=CDP_DRAG)
def test_143_drop_skips_only_folders_with_an_ignored_name(page, server, share, tmp_path):
    proj = make_files_named_like_ignored(tmp_path / "proj")
    open_app(page, server)
    drop_from_os(page, [proj], 300, 300)
    wait_toast(page, SUMMARY_143, timeout=5_000)
    assert files_under(share / "proj") == KEPT_143
    page.get_by_role("button", name="Upload anyway").click()
    wait_toast(page, r"^1 uploaded")
    assert files_under(share / "proj") == files_under(proj)


@NEEDS_HIDDEN_IN_PICK
def test_143_folder_pick_skips_only_folders_with_an_ignored_name(page, server, share, tmp_path):
    proj = make_files_named_like_ignored(tmp_path / "proj")
    open_app(page, server)
    page.set_input_files("#folder-input", proj)
    wait_toast(page, SUMMARY_143, timeout=5_000)
    assert files_under(share / "proj") == KEPT_143
    page.get_by_role("button", name="Upload anyway").click()
    wait_toast(page, r"^1 uploaded")
    assert files_under(share / "proj") == files_under(proj)
