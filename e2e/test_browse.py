"""Browsing: navigation and history, breadcrumbs, filter, sort."""

from playwright.sync_api import expect

from conftest import make_tree, open_app, row, wait_toast


def row_names(page):
    return page.locator("#rows tr").evaluate_all("rs => rs.map((r) => r.dataset.name)")


def test_navigation_history_and_reload(page, server, share):
    make_tree(share / "tree")
    (share / "top.txt").write_text("x")
    open_app(page, server)
    expect(page.locator("#rows tr")).to_have_count(2)

    row(page, "tree").locator(".name-link").click()
    expect(page).to_have_url(server.url + "#/tree")
    expect(page.locator("#rows tr")).to_have_count(13)
    row(page, "sub03").locator(".name-link").click()
    expect(page).to_have_url(server.url + "#/tree/sub03")
    expect(page.locator("#crumbs a")).to_have_count(2)
    expect(page.locator("#crumbs .cur")).to_have_text("sub03")
    expect(page).to_have_title("sub03 — LanShare")

    page.go_back()
    expect(page).to_have_url(server.url + "#/tree")
    expect(page.locator("#rows tr")).to_have_count(13)
    page.reload()
    expect(page.locator("#rows tr")).to_have_count(13)
    expect(page.locator("#footer-count")).to_contain_text("12 folders, 1 file")

    page.keyboard.press("Backspace")
    expect(page).to_have_url(server.url + "#/")
    expect(page.locator("#rows tr")).to_have_count(2)

    page.goto(server.url + "#/tree/sub03/deeper")
    page.locator("#crumbs a", has_text="tree").click()
    expect(page).to_have_url(server.url + "#/tree")
    page.locator("#crumbs a", has_text="Home").click()
    expect(page).to_have_url(server.url + "#/")


def test_hash_with_spaces_and_unicode(page, server, share):
    (share / "My Folder" / "日本").mkdir(parents=True)
    (share / "My Folder" / "日本" / "x.txt").write_text("x")
    open_app(page, server, "My%20Folder")
    expect(page.locator("#crumbs .cur")).to_have_text("My Folder")
    row(page, "日本").locator(".name-link").click()
    expect(page).to_have_url(server.url + "#/My%20Folder/%E6%97%A5%E6%9C%AC")
    expect(row(page, "x.txt")).to_be_visible()


def test_missing_folder_falls_back_to_parent(page, server, share, console_errors):
    (share / "real").mkdir()
    console_errors.allow(r"status of 404", count=1)
    page.goto(server.url + "#/real/nope")
    wait_toast(page, r"^Folder “real/nope” is not available")
    expect(page).to_have_url(server.url + "#/real")


def test_filter(page, server, share):
    for name in ("alpha.txt", "beta.txt", "Alphabet soup.md"):
        (share / name).write_text(name)
    (share / "alps").mkdir()
    open_app(page, server)

    page.fill("#filter", "ALP")
    expect(page.locator("#rows tr")).to_have_count(3)
    assert set(row_names(page)) == {"alps", "alpha.txt", "Alphabet soup.md"}

    page.fill("#filter", "zzz")
    expect(page.locator("#rows tr")).to_have_count(0)
    expect(page.locator("#empty-title")).to_have_text("No matches")

    page.keyboard.press("Escape")
    expect(page.locator("#filter")).to_have_value("")
    expect(page.locator("#rows tr")).to_have_count(4)
    expect(page.locator("#filter")).not_to_be_focused()
    page.keyboard.press("/")
    expect(page.locator("#filter")).to_be_focused()


def test_sort_keeps_folders_first(page, server, share):
    (share / "big.txt").write_bytes(b"x" * 3000)
    (share / "mid.txt").write_bytes(b"x" * 500)
    (share / "small.txt").write_bytes(b"x" * 10)
    (share / "zdir").mkdir()
    (share / "adir").mkdir()
    open_app(page, server)
    expect(page.locator("#rows tr")).to_have_count(5)
    assert row_names(page) == ["adir", "zdir", "big.txt", "mid.txt", "small.txt"]

    size = page.locator("button.sort[data-sort=size]")
    size.click()
    expect(size.locator(".sort-ind")).to_have_text("▼")
    assert row_names(page) == ["zdir", "adir", "big.txt", "mid.txt", "small.txt"]
    size.click()
    expect(size.locator(".sort-ind")).to_have_text("▲")
    assert row_names(page) == ["adir", "zdir", "small.txt", "mid.txt", "big.txt"]

    name = page.locator("button.sort[data-sort=name]")
    name.click()
    expect(name.locator(".sort-ind")).to_have_text("▲")
    expect(size.locator(".sort-ind")).to_have_text("")
    assert row_names(page) == ["adir", "zdir", "big.txt", "mid.txt", "small.txt"]
