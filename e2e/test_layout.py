"""Themes, the phone layout and read-only mode."""

import re

from playwright.sync_api import expect

from conftest import open_app, row, row_action, wait_toast

BG_LUMINANCE = """() => {
    const [r, g, b] = getComputedStyle(document.body).backgroundColor.match(/\\d+/g).map(Number);
    return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
}"""


def test_light_and_dark_themes(page, server, share, make_context):
    (share / "a.txt").write_text("a")
    open_app(page, server)
    assert page.evaluate(BG_LUMINANCE) > 0.7

    dark = make_context(color_scheme="dark").new_page()
    open_app(dark, server)
    expect(row(dark, "a.txt")).to_be_visible()
    assert dark.evaluate(BG_LUMINANCE) < 0.3


def test_phone_layout_and_overflow_menu(server, share, make_context):
    (share / "tree").mkdir()
    (share / "a.txt").write_text("a")
    phone = make_context(viewport={"width": 390, "height": 844}, is_mobile=True,
                         has_touch=True, device_scale_factor=2).new_page()
    open_app(phone, server)
    assert phone.evaluate("document.documentElement.scrollWidth <= window.innerWidth"), "horizontal overflow"

    tree = row(phone, "tree")
    expect(tree.locator(".row-actions")).to_be_hidden()
    more = tree.locator(".more-btn")
    expect(more).to_be_visible()
    more.tap()
    menu = phone.locator("#menu")
    expect(menu).to_be_visible()
    expect(menu.locator("button")).to_have_text(["Open", "Download as zip", "Select", "Rename", "Delete"])
    menu.locator("button", has_text="Open").tap()
    expect(phone).to_have_url(server.url + "#/tree")
    expect(menu).to_be_hidden()


def test_read_only_mode(page, start_server, share, src):
    (share / "a.txt").write_text("a")
    (share / "empty").mkdir()
    server = start_server(share, "--read-only")
    open_app(page, server)

    for btn in ("#btn-upload", "#btn-upload-folder", "#btn-mkdir", "#btn-delete"):
        expect(page.locator(btn)).to_be_hidden()
    expect(page.locator("#btn-refresh")).to_be_visible()
    expect(page.locator("#btn-download")).to_be_visible()
    expect(page.locator("#footer-space")).to_contain_text("read-only")
    expect(row_action(page, "a.txt", "Download")).to_be_visible()
    expect(row(page, "a.txt").locator("button[title=Rename], button[title=Delete]")).to_have_count(0)

    row(page, "a.txt").locator("input[type=checkbox]").check()
    page.keyboard.press("Delete")
    expect(page.locator("#confirm-dialog")).to_be_hidden()

    page.set_input_files("#file-input", [src / "plain.txt"])
    wait_toast(page, re.escape("The server is in read-only mode."))
    assert sorted(p.name for p in share.iterdir()) == ["a.txt", "empty"]

    page.goto(server.url + "#/empty")
    expect(page.locator("#empty-title")).to_have_text("This folder is empty")
